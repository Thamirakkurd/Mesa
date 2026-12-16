//! Regression tests for the user Stop policy (see [`super::stop`]).
//!
//! Every test drives a fake runner that records exactly which commands reach
//! it, and pauses only at controlled points (a held shell slot, a command
//! that blocks until cancelled). Waits are bounded so a regression fails
//! instead of hanging.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use tempfile::TempDir;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

use super::{
    apps,
    bridge::start_pilot_bridge,
    input,
    mcp::PilotServer,
    rish::{self, RishFuture, RishOutput, RishRunner, DEFAULT_APP_ID},
    stop::{BRIDGE_BLOCKED, STOPPED_BY_USER},
    CallScope, HostRequestSink, PilotOwner, PilotService, PilotStatusUpdate, StatusSink,
};

/// Upper bound for every wait in these tests.
const WAIT: Duration = Duration::from_secs(5);

/// Fake `rish` that records every command it is handed.
struct RecordingRunner {
    commands: Mutex<Vec<String>>,
    entered: mpsc::UnboundedSender<String>,
    /// While set, a command blocks until its call token is cancelled.
    hold: AtomicBool,
    /// Commands that observed their cancellation while running.
    cancelled_in_flight: AtomicUsize,
}

impl RecordingRunner {
    fn commands(&self) -> Vec<String> {
        self.commands.lock().expect("commands").clone()
    }
}

impl RishRunner for RecordingRunner {
    fn run_shell<'a>(&'a self, cmd: &'a str, cancel: &'a CancellationToken) -> RishFuture<'a> {
        Box::pin(async move {
            self.commands.lock().expect("commands").push(cmd.to_owned());
            let _ = self.entered.send(cmd.to_owned());
            if self.hold.load(Ordering::SeqCst) {
                cancel.cancelled().await;
                self.cancelled_in_flight.fetch_add(1, Ordering::SeqCst);
                return Err(rish::CANCELLED.to_owned());
            }
            Ok(RishOutput {
                code: 0,
                stdout: b"ok".to_vec(),
                stderr: String::new(),
            })
        })
    }
}

struct Rig {
    _dir: TempDir,
    service: Arc<PilotService>,
    runner: Arc<RecordingRunner>,
    /// Receives each command the moment it reaches the runner.
    entered: mpsc::UnboundedReceiver<String>,
    /// Progress notifications published to the host.
    statuses: Arc<AtomicUsize>,
    /// Host requests (`pilot_overlay_hide` / `pilot_overlay_show`).
    host_requests: Arc<Mutex<Vec<String>>>,
}

fn rig() -> Rig {
    let dir = tempfile::tempdir().expect("tempdir");
    let (tx, rx) = mpsc::unbounded_channel();
    let runner = Arc::new(RecordingRunner {
        commands: Mutex::new(Vec::new()),
        entered: tx,
        hold: AtomicBool::new(false),
        cancelled_in_flight: AtomicUsize::new(0),
    });
    let service = Arc::new(PilotService::with_runner(
        dir.path(),
        DEFAULT_APP_ID,
        runner.clone(),
    ));
    let statuses = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&statuses);
    let sink: StatusSink = Arc::new(move |_update: PilotStatusUpdate| {
        counter.fetch_add(1, Ordering::SeqCst);
    });
    service.set_status_sink(Some(sink));
    let host_requests = Arc::new(Mutex::new(Vec::new()));
    let seen = Arc::clone(&host_requests);
    let host: HostRequestSink = Arc::new(move |kind: &str, _payload: &str| {
        seen.lock().expect("host requests").push(kind.to_owned());
    });
    service.set_host_request_sink(Some(host));
    Rig {
        _dir: dir,
        service,
        runner,
        entered: rx,
        statuses,
        host_requests,
    }
}

fn owner(tag: &str, generation: u64) -> (PilotOwner, CancellationToken) {
    let token = CancellationToken::new();
    (PilotOwner::new(tag, generation, token.clone()), token)
}

fn request_server(service: &Arc<PilotService>, owner: &PilotOwner) -> Arc<PilotServer> {
    Arc::new(PilotServer::new(Arc::clone(service)).with_owner(owner.clone()))
}

fn rpc_request(method: &str, params: &Value) -> String {
    json!({"jsonrpc": "2.0", "id": 7, "method": method, "params": params}).to_string()
}

async fn call(server: &PilotServer, name: &str, arguments: Value) -> Value {
    let request = rpc_request("tools/call", &json!({"name": name, "arguments": arguments}));
    let reply = tokio::time::timeout(WAIT, server.handle_line(&request))
        .await
        .expect("the call finishes in time")
        .expect("a call gets a response");
    serde_json::from_str(&reply).expect("response is JSON")
}

fn spawn_call(
    server: &Arc<PilotServer>,
    name: &'static str,
    arguments: Value,
) -> JoinHandle<Value> {
    let server = Arc::clone(server);
    tokio::spawn(async move { call(&server, name, arguments).await })
}

async fn join(handle: JoinHandle<Value>) -> Value {
    tokio::time::timeout(WAIT, handle)
        .await
        .expect("the task finishes in time")
        .expect("the task does not panic")
}

async fn wait_for(mut condition: impl FnMut() -> bool) {
    tokio::time::timeout(WAIT, async {
        while !condition() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the condition holds in time");
}

async fn next_entered(entered: &mut mpsc::UnboundedReceiver<String>) -> String {
    tokio::time::timeout(WAIT, entered.recv())
        .await
        .expect("a command reaches the runner in time")
        .expect("the runner channel is open")
}

fn is_error(response: &Value) -> bool {
    response["result"]["isError"].as_bool().expect("isError")
}

fn text(response: &Value) -> String {
    response["result"]["content"][0]["text"]
        .as_str()
        .expect("text content")
        .to_owned()
}

fn key(name: &str) -> Value {
    json!({"key": name})
}

fn key_command(name: &str) -> String {
    input::press_key_repeat_command(name, 1, None).expect("key command")
}

#[tokio::test]
async fn stop_between_calls_refuses_the_next_action_of_the_same_request() {
    let mut rig = rig();
    let (owner, token) = owner("msg-1", 1);
    let server = request_server(&rig.service, &owner);

    let first = call(&server, "press_key", key("BACK")).await;
    assert!(!is_error(&first), "{first}");
    assert_eq!(next_entered(&mut rig.entered).await, key_command("BACK"));
    assert!(!rig.service.is_active(), "no call is active between calls");
    let statuses_before = rig.statuses.load(Ordering::SeqCst);
    assert!(statuses_before >= 1, "the first action announced itself");

    assert!(rig.service.user_stop(), "an engaged request was stopped");
    assert!(token.is_cancelled());

    // A positional action would hide the overlay first: it must not even
    // get that far.
    let second = call(&server, "tap", json!({"x": 5, "y": 6})).await;
    assert!(is_error(&second));
    assert_eq!(text(&second), STOPPED_BY_USER);
    assert_eq!(rig.runner.commands(), vec![key_command("BACK")]);
    assert!(rig.entered.try_recv().is_err(), "nothing else was sent");
    assert_eq!(
        rig.statuses.load(Ordering::SeqCst),
        statuses_before,
        "no progress notification after Stop"
    );
    assert!(rig.host_requests.lock().expect("host").is_empty());
}

#[tokio::test]
async fn stop_marks_nothing_as_left_mesa_after_it() {
    let rig = rig();
    let (owner, _token) = owner("msg-1", 1);
    let server = request_server(&rig.service, &owner);
    let launch = apps::launch_app_command("com.example.app", None, None).expect("launch");

    let first = call(&server, "launch_app", json!({"package": "com.example.app"})).await;
    assert!(!is_error(&first), "{first}");
    assert_eq!(rig.runner.commands(), vec![launch.clone()]);
    assert!(rig.service.pilot_left_mesa_for(Some("msg-1")));

    assert!(rig.service.user_stop());
    assert!(
        !rig.service.pilot_left_mesa_for(Some("msg-1")),
        "Stop drops the pending automatic return"
    );

    let second = call(&server, "launch_app", json!({"package": "com.example.app"})).await;
    assert!(is_error(&second));
    assert_eq!(rig.runner.commands(), vec![launch]);
    assert!(
        !rig.service.pilot_left_mesa_for(Some("msg-1")),
        "a refused call must not re-arm a delayed return"
    );
}

#[tokio::test]
async fn stop_with_a_queued_call_never_sends_it_when_the_slot_frees() {
    let mut rig = rig();
    let (owner, _token) = owner("msg-1", 1);
    let server = request_server(&rig.service, &owner);

    // Hold the serialized shell slot, then queue an action behind it.
    let held = rig.service.rish_lock.lock().await;
    let queued = spawn_call(&server, "press_key", key("BACK"));
    wait_for(|| rig.service.live_call_count() == 1).await;
    let statuses_before = rig.statuses.load(Ordering::SeqCst);

    assert!(rig.service.user_stop());
    // The queued call gives up the moment Stop reaches it, slot still held.
    let result = join(queued).await;
    assert!(is_error(&result));
    assert_eq!(text(&result), rish::NOT_SENT);

    drop(held);
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(
        rig.runner.commands().is_empty(),
        "the queued action must never be sent: {:?}",
        rig.runner.commands()
    );
    assert!(rig.entered.try_recv().is_err());
    assert_eq!(rig.statuses.load(Ordering::SeqCst), statuses_before);
    assert!(!rig.service.is_active());
}

#[tokio::test]
async fn stop_during_an_active_command_cancels_it_and_the_rest_of_the_batch() {
    let mut rig = rig();
    let (owner, _token) = owner("msg-1", 1);
    let server = request_server(&rig.service, &owner);
    rig.runner.hold.store(true, Ordering::SeqCst);

    let batch = spawn_call(
        &server,
        "run_actions",
        json!({"actions": [{"press_key": "BACK"}, {"press_key": "HOME"}, {"press_key": "MENU"}]}),
    );
    assert_eq!(next_entered(&mut rig.entered).await, key_command("BACK"));
    assert!(rig.service.user_stop());

    let result = join(batch).await;
    assert!(is_error(&result));
    assert_eq!(
        rig.runner.cancelled_in_flight.load(Ordering::SeqCst),
        1,
        "the in-flight command saw the cancellation"
    );
    assert_eq!(
        rig.runner.commands(),
        vec![key_command("BACK")],
        "no later action of the batch reaches the runner"
    );
}

#[tokio::test]
async fn stop_during_a_batch_wait_never_sends_the_remaining_actions() {
    let mut rig = rig();
    let (owner, _token) = owner("msg-1", 1);
    let server = request_server(&rig.service, &owner);

    let started = Instant::now();
    let batch = spawn_call(
        &server,
        "run_actions",
        json!({"actions": [
            {"press_key": "BACK"}, {"wait": 2000}, {"press_key": "HOME"}, {"press_key": "MENU"}
        ]}),
    );
    assert_eq!(next_entered(&mut rig.entered).await, key_command("BACK"));
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(rig.service.user_stop());

    let result = join(batch).await;
    assert!(is_error(&result));
    assert!(text(&result).contains("stopped"), "{result}");
    assert!(
        started.elapsed() < Duration::from_millis(1800),
        "wait cut short"
    );
    assert_eq!(rig.runner.commands(), vec![key_command("BACK")]);
}

#[tokio::test]
async fn a_fresh_call_token_or_server_never_revives_a_stopped_request() {
    let rig = rig();
    let (owner, _token) = owner("msg-1", 1);
    let server = request_server(&rig.service, &owner);
    assert!(!is_error(&call(&server, "press_key", key("BACK")).await));
    assert!(rig.service.user_stop());

    // A brand-new server and a brand-new admission for the same request.
    let reconnected = request_server(&rig.service, &owner);
    let again = call(&reconnected, "press_key", key("HOME")).await;
    assert_eq!(text(&again), STOPPED_BY_USER);
    assert!(rig
        .service
        .admit(&CallScope::Request(owner.clone()))
        .is_err());
    assert_eq!(rig.runner.commands(), vec![key_command("BACK")]);

    // Ownerless work (status probes, Back to Mesa) is a different thing.
    assert!(rig.service.admit(&CallScope::Direct).is_ok());
}

#[tokio::test]
async fn a_new_request_works_after_stop_and_an_idle_request_is_untouched() {
    let rig = rig();
    let (stopped_owner, stopped_token) = owner("msg-1", 1);
    let (idle_owner, idle_token) = owner("msg-idle", 1);
    let stopped_server = request_server(&rig.service, &stopped_owner);
    assert!(!is_error(
        &call(&stopped_server, "press_key", key("BACK")).await
    ));
    assert!(rig.service.user_stop());
    assert!(stopped_token.is_cancelled());
    assert!(
        !idle_token.is_cancelled(),
        "a request that never used pilot is not automation"
    );

    let idle_server = request_server(&rig.service, &idle_owner);
    assert!(!is_error(
        &call(&idle_server, "press_key", key("HOME")).await
    ));

    // A fresh user-authorized run (new generation) is a new request.
    let (fresh_owner, _fresh_token) = owner("msg-2", 2);
    let fresh_server = request_server(&rig.service, &fresh_owner);
    assert!(!is_error(
        &call(&fresh_server, "press_key", key("MENU")).await
    ));
    assert_eq!(
        rig.runner.commands(),
        vec![
            key_command("BACK"),
            key_command("HOME"),
            key_command("MENU")
        ]
    );
}

#[tokio::test]
async fn a_replaced_generation_cannot_act_or_release_its_replacement() {
    let rig = rig();
    let (old, old_token) = owner("msg-1", 1);
    let (new, new_token) = owner("msg-1", 2);
    let _admitted = rig
        .service
        .admit(&CallScope::Request(new.clone()))
        .expect("the current generation acts");

    // The stale generation's token may not even be cancelled yet: the newer
    // owner of the same message id still wins.
    assert!(!old_token.is_cancelled());
    assert!(rig.service.admit(&CallScope::Request(old)).is_err());
    assert!(
        !rig.service.release_owner("msg-1", 1),
        "a stale release must not clear the replacement"
    );

    assert!(rig.service.user_stop());
    assert!(new_token.is_cancelled());
    assert!(!old_token.is_cancelled(), "Stop only reaches the owner");
    assert!(rig.service.release_owner("msg-1", 2), "reports the Stop");
    assert!(!rig.service.release_owner("msg-1", 2), "released once");
}

#[tokio::test]
async fn repeated_stop_is_harmless() {
    let rig = rig();
    assert!(!rig.service.user_stop(), "nothing to stop yet");
    let (owner, token) = owner("msg-1", 1);
    let server = request_server(&rig.service, &owner);
    assert!(!is_error(&call(&server, "press_key", key("BACK")).await));
    assert!(rig.service.user_stop());
    assert!(rig.service.user_stop(), "still pending finalization");
    assert!(token.is_cancelled());
    assert!(rig.service.release_owner("msg-1", 1));
    assert!(
        !rig.service.user_stop(),
        "finished requests are not re-stopped"
    );
    assert_eq!(rig.runner.commands(), vec![key_command("BACK")]);
}

#[tokio::test]
async fn stop_keeps_the_return_records_of_requests_it_did_not_stop() {
    let rig = rig();
    rig.service.mark_left_mesa_for(Some("other-turn"));
    rig.service.mark_left_mesa();
    let (owner, _token) = owner("msg-1", 1);
    let server = request_server(&rig.service, &owner);
    let launch = call(&server, "launch_app", json!({"package": "com.example.app"})).await;
    assert!(!is_error(&launch), "{launch}");
    assert!(rig.service.pilot_left_mesa_for(Some("msg-1")));

    assert!(rig.service.user_stop());
    assert!(!rig.service.pilot_left_mesa_for(Some("msg-1")));
    assert!(rig.service.pilot_left_mesa_for(Some("other-turn")));
    assert!(
        rig.service.pilot_left_mesa_for(None),
        "the bridge was never used, so its slot is not ours to clear"
    );
}

#[tokio::test]
async fn low_level_recovery_cancels_a_stuck_call_without_stopping_its_request() {
    let mut rig = rig();
    let (owner, token) = owner("msg-1", 1);
    let server = request_server(&rig.service, &owner);
    rig.runner.hold.store(true, Ordering::SeqCst);
    let stuck = spawn_call(&server, "press_key", key("BACK"));
    assert_eq!(next_entered(&mut rig.entered).await, key_command("BACK"));

    // The priority `return_to_mesa` path: cancel the holder, nothing more.
    assert!(rig.service.stop_active());
    let result = join(stuck).await;
    assert!(is_error(&result));
    assert!(!token.is_cancelled(), "recovery is not a user Stop");

    rig.runner.hold.store(false, Ordering::SeqCst);
    let later = call(&server, "press_key", key("HOME")).await;
    assert!(!is_error(&later), "{later}");
}

#[tokio::test]
async fn bridge_stop_blocks_old_connections_and_reconnects_until_rearmed() {
    let rig = rig();
    let port = start_pilot_bridge(Arc::clone(&rig.service))
        .await
        .expect("bridge port");
    let mut old = BridgeClient::connect(port).await;
    assert!(!is_error(&old.press("BACK").await));
    assert_eq!(rig.runner.commands(), vec![key_command("BACK")]);

    assert!(rig.service.user_stop(), "the bridge had been used");
    let blocked = old.press("HOME").await;
    assert!(is_error(&blocked));
    assert_eq!(text(&blocked), BRIDGE_BLOCKED);
    // Initialization and tool listing stay available.
    let init = old.rpc("initialize", json!({})).await;
    assert_eq!(init["result"]["serverInfo"]["name"], "mesa-pilot");
    let listed = old.rpc("tools/list", json!({})).await;
    assert!(!listed["result"]["tools"]
        .as_array()
        .expect("tools")
        .is_empty());

    // A reconnect while blocked is still ambiguous: blocked as well.
    let mut reconnect = BridgeClient::connect(port).await;
    assert_eq!(text(&reconnect.press("HOME").await), BRIDGE_BLOCKED);

    // An explicit user-authorized run re-arms the bridge for NEW connections
    // only: neither the old connection nor the blocked-window reconnect.
    rig.service.arm_bridge();
    assert_eq!(text(&old.press("HOME").await), BRIDGE_BLOCKED);
    assert_eq!(text(&reconnect.press("HOME").await), BRIDGE_BLOCKED);
    let mut fresh = BridgeClient::connect(port).await;
    assert!(!is_error(&fresh.press("HOME").await));
    assert_eq!(
        rig.runner.commands(),
        vec![key_command("BACK"), key_command("HOME")],
        "only the first call and the new run's call ever reached the runner"
    );

    // A second re-arm (another user message) must not kill the new run.
    rig.service.arm_bridge();
    assert!(!is_error(&fresh.press("MENU").await));
}

#[tokio::test]
async fn bridge_stop_without_bridge_use_blocks_nothing() {
    let rig = rig();
    assert!(!rig.service.user_stop());
    let port = start_pilot_bridge(Arc::clone(&rig.service))
        .await
        .expect("bridge port");
    let mut client = BridgeClient::connect(port).await;
    assert!(!is_error(&client.press("BACK").await));
}

#[tokio::test]
async fn bridge_stop_clears_the_untagged_return_record_but_not_other_owners() {
    let rig = rig();
    rig.service.mark_left_mesa_for(Some("other-turn"));
    let server =
        PilotServer::new(Arc::clone(&rig.service)).with_bridge_lease(rig.service.bridge_lease());
    let launch = call(&server, "launch_app", json!({"package": "com.example.app"})).await;
    assert!(!is_error(&launch), "{launch}");
    assert!(rig.service.pilot_left_mesa_for(None));

    assert!(rig.service.user_stop());
    assert!(!rig.service.pilot_left_mesa_for(None), "no delayed return");
    assert!(rig.service.pilot_left_mesa_for(Some("other-turn")));
    let after = call(&server, "launch_app", json!({"package": "com.example.app"})).await;
    assert_eq!(text(&after), BRIDGE_BLOCKED);
    assert!(!rig.service.pilot_left_mesa_for(None));
}

#[tokio::test]
async fn a_stopped_calls_overlay_guard_does_not_redisplay_the_pill() {
    let rig = rig();
    let shows = |rig: &Rig| {
        rig.host_requests
            .lock()
            .expect("host")
            .iter()
            .filter(|kind| *kind == "pilot_overlay_show")
            .count()
    };
    let guard = rig.service.capture_guard();
    let (owner, _token) = owner("msg-1", 1);
    let server = request_server(&rig.service, &owner);
    assert!(!is_error(&call(&server, "press_key", key("BACK")).await));
    assert!(rig.service.user_stop());
    drop(guard);
    assert_eq!(shows(&rig), 0, "a capture that Stop reached stays hidden");

    drop(rig.service.capture_guard());
    assert_eq!(shows(&rig), 1, "later captures restore the pill as usual");
}

#[tokio::test]
async fn cleanup_still_runs_for_a_stopped_call() {
    let rig = rig();
    let (owner, _token) = owner("msg-1", 1);
    let server = request_server(&rig.service, &owner);
    assert!(!is_error(&call(&server, "press_key", key("BACK")).await));
    assert!(rig.service.user_stop());
    rig.service
        .run_cleanup(
            "rm -f /data/local/tmp/mesa_pilot_x.mp4",
            Duration::from_secs(5),
        )
        .await;
    assert_eq!(
        rig.runner.commands(),
        vec![
            key_command("BACK"),
            "rm -f /data/local/tmp/mesa_pilot_x.mp4".to_owned()
        ],
        "cleanup of what a call created is not a new action"
    );
}

/// One loopback client of the bridge.
struct BridgeClient {
    reader: BufReader<TcpStream>,
}

impl BridgeClient {
    /// Connects and completes one round trip, so the connection was
    /// accepted (and its lease minted) before the caller acts further.
    async fn connect(port: u16) -> Self {
        let stream = TcpStream::connect(("127.0.0.1", port))
            .await
            .expect("connect");
        let mut client = Self {
            reader: BufReader::new(stream),
        };
        let init = client.rpc("initialize", json!({})).await;
        assert_eq!(init["id"], 7);
        client
    }

    async fn rpc(&mut self, method: &str, params: Value) -> Value {
        let line = format!("{}\n", rpc_request(method, &params));
        self.reader
            .get_mut()
            .write_all(line.as_bytes())
            .await
            .expect("write");
        let mut reply = String::new();
        tokio::time::timeout(WAIT, self.reader.read_line(&mut reply))
            .await
            .expect("reply in time")
            .expect("read");
        serde_json::from_str(&reply).expect("response is JSON")
    }

    async fn press(&mut self, name: &str) -> Value {
        self.rpc(
            "tools/call",
            json!({"name": "press_key", "arguments": {"key": name}}),
        )
        .await
    }
}

/// Fake `rish` with an explicit `warm_up` barrier for testing cancellation
/// during launch warm-up.
struct WarmupBarrierRunner {
    commands: Mutex<Vec<String>>,
    warm_entered: mpsc::UnboundedSender<()>,
    release_warm: Arc<(Mutex<bool>, Condvar)>,
}

impl RishRunner for WarmupBarrierRunner {
    fn run_shell<'a>(&'a self, cmd: &'a str, _cancel: &'a CancellationToken) -> RishFuture<'a> {
        Box::pin(async move {
            self.commands.lock().expect("commands").push(cmd.to_owned());
            Ok(RishOutput {
                code: 0,
                stdout: b"ok".to_vec(),
                stderr: String::new(),
            })
        })
    }

    fn warm_up<'a>(
        &'a self,
        cancel: &'a CancellationToken,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<u32, String>> + Send + 'a>> {
        Box::pin(async move {
            let _ = self.warm_entered.send(());
            tokio::select! {
                biased;
                _ = cancel.cancelled() => Err(rish::CANCELLED.to_owned()),
                _ = tokio::task::spawn_blocking({
                    let gate = Arc::clone(&self.release_warm);
                    move || {
                        let (lock, cvar) = &*gate;
                        let mut ready = lock.lock().expect("warm lock");
                        while !*ready {
                            ready = cvar.wait(ready).expect("warm wait");
                        }
                    }
                }) => Ok(2000),
            }
        })
    }
}

fn connected_status() -> mesa_proto::ShizukuStatus {
    mesa_proto::ShizukuStatus {
        state: mesa_proto::ShizukuState::Connected,
        uid: 2000,
        message: String::new(),
        rish_path: String::new(),
        dex_path: String::new(),
    }
}

#[tokio::test]
async fn agent_return_cancelled_while_waiting_never_runs_either_runner_and_manual_back_succeeds() {
    let rig = rig();
    rig.service.set_status(connected_status());
    let (owner, _token) = owner("msg-ret", 1);
    let server = request_server(&rig.service, &owner);

    // Hold the shell lock, admit an agent `return_to_mesa`, wait for the
    // deterministic lock-wait signal, Stop, then unlock.
    let held = rig.service.rish_lock.lock().await;
    let agent_return = spawn_call(&server, "return_to_mesa", json!({}));
    wait_for(|| rig.service.is_waiting_for_return_lock()).await;
    assert!(rig.service.user_stop());
    drop(held);

    let result = join(agent_return).await;
    assert!(is_error(&result), "{result}");
    assert!(
        !text(&result).contains("fallback"),
        "fallback runner must not run after Stop: {}",
        text(&result)
    );
    assert!(
        rig.runner.commands().is_empty(),
        "stopped agent return must not reach either runner: {:?}",
        rig.runner.commands()
    );

    // An explicit manual Back to Mesa action remains independent and succeeds once.
    let manual = rig
        .service
        .return_to_mesa(Duration::from_secs(5))
        .await
        .expect("manual return succeeds");
    assert_eq!(manual, "ok");
    assert_eq!(
        rig.runner.commands(),
        vec![apps::return_to_mesa_command(DEFAULT_APP_ID)]
    );
}

#[tokio::test]
async fn stop_during_launch_warmup_skips_rotation_read_and_launch() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (warm_tx, mut warm_rx) = mpsc::unbounded_channel();
    let release_warm = Arc::new((Mutex::new(false), Condvar::new()));
    let runner = Arc::new(WarmupBarrierRunner {
        commands: Mutex::new(Vec::new()),
        warm_entered: warm_tx,
        release_warm: Arc::clone(&release_warm),
    });
    let service = Arc::new(PilotService::with_runner(
        dir.path(),
        DEFAULT_APP_ID,
        runner.clone(),
    ));
    service.set_status(connected_status());
    let (owner, _token) = owner("msg-launch", 1);
    let server = request_server(&service, &owner);

    let launch = spawn_call(
        &server,
        "launch_app",
        json!({"package": "com.example.target"}),
    );
    tokio::time::timeout(WAIT, warm_rx.recv())
        .await
        .expect("warm_up entered in time")
        .expect("channel open");

    assert!(service.user_stop());
    {
        let (lock, cvar) = &*release_warm;
        *lock.lock().expect("warm lock") = true;
        cvar.notify_all();
    }

    let result = join(launch).await;
    assert!(is_error(&result), "{result}");
    assert!(
        runner.commands.lock().expect("commands").is_empty(),
        "no rotation read or launch command may run after warm-up Stop: {:?}",
        runner.commands.lock().expect("commands")
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn paused_progress_update_after_stop_is_suppressed_and_new_run_reports() {
    use std::sync::mpsc as std_mpsc;

    use mesa_proto::ClientBody;
    use tokio::sync::mpsc;

    use crate::session::Session;
    use crate::shared::Shared;
    use crate::transport::RecordingTransport;

    let dir = tempfile::tempdir().expect("tempdir");
    let transport = Arc::new(RecordingTransport::new());
    let runner = Arc::new(RecordingRunner {
        commands: Mutex::new(Vec::new()),
        entered: mpsc::unbounded_channel().0,
        hold: AtomicBool::new(false),
        cancelled_in_flight: AtomicUsize::new(0),
    });
    let pilot = Arc::new(PilotService::with_runner(
        dir.path(),
        DEFAULT_APP_ID,
        runner,
    ));
    let shared = Arc::new(Shared::with_pilot(
        transport.clone(),
        dir.path().to_path_buf(),
        Arc::clone(&pilot),
    ));
    let (writer_tx, writer_rx) = std_mpsc::channel();
    drop(writer_rx);
    let (outbound_tx, _outbound_rx) = mpsc::channel(64);
    let mut session = Session::new(shared, writer_tx, outbound_tx);

    // Run 1 starts and enters a progress update paused right before delivery.
    let (owner1, _tok1) = owner("msg-1", 1);
    let call1 = pilot
        .admit(&CallScope::Request(owner1))
        .expect("run 1 admitted");
    let guard1 = pilot.capture_guard();

    let (entered_tx, entered_rx) = std_mpsc::channel();
    let gate = Arc::new((Mutex::new(false), Condvar::new()));
    let hook_gate = Arc::clone(&gate);
    pilot.set_pre_status_hook(Some(Arc::new(move || {
        let _ = entered_tx.send(());
        let (lock, cvar) = &*hook_gate;
        let mut released = lock.lock().expect("hook lock");
        while !*released {
            released = cvar.wait(released).expect("hook wait");
        }
    })));

    let pilot_bg = Arc::clone(&pilot);
    let paused_task = tokio::task::spawn_blocking(move || {
        pilot_bg.emit_call_status(&call1, PilotStatusUpdate::active("Pilot: Tapping (stale)"));
        drop(call1);
    });
    entered_rx
        .recv_timeout(WAIT)
        .expect("stale progress paused before delivery");

    // Clear the pause hook so Stop and the new run proceed normally, then Stop.
    pilot.set_pre_status_hook(None);
    session.on_app_command(ClientBody::StopPilot).await;

    // Release the paused stale update AND drop the stale capture guard.
    {
        let (lock, cvar) = &*gate;
        *lock.lock().expect("hook lock") = true;
        cvar.notify_all();
    }
    tokio::time::timeout(WAIT, paused_task)
        .await
        .expect("paused task finishes")
        .expect("no panic");
    drop(guard1);

    // Start Run 2 and verify normal progress + overlay restore work.
    let (owner2, _tok2) = owner("msg-2", 2);
    let call2 = pilot
        .admit(&CallScope::Request(owner2))
        .expect("run 2 admitted");
    let guard2 = pilot.capture_guard();
    pilot.emit_call_status(&call2, PilotStatusUpdate::active("Pilot: Swiping (fresh)"));
    drop(guard2);
    drop(call2);

    let requests = transport.host_requests();
    let clear_pos = requests
        .iter()
        .position(|(kind, _)| kind == "pilot_clear")
        .expect("Stop sent pilot_clear");
    let after_clear = &requests[clear_pos + 1..];
    assert!(
        !after_clear
            .iter()
            .any(|(kind, payload)| kind == "pilot_status" && payload.contains("stale")),
        "stale active update appeared after clear: {requests:?}"
    );
    assert_eq!(
        requests
            .iter()
            .filter(|(kind, _)| kind == "pilot_overlay_show")
            .count(),
        1,
        "only Run 2's capture guard may show the overlay: {requests:?}"
    );
    assert!(
        after_clear
            .iter()
            .any(|(kind, payload)| kind == "pilot_status" && payload.contains("Swiping (fresh)")),
        "Run 2 progress must be delivered normally: {requests:?}"
    );
}

// ---------------------------------------------------------------------------
// CLI launch authorization: only a confirmed process start reopens the bridge.
// ---------------------------------------------------------------------------

/// A bridge that a Stop latched: client A used it, Stop cancelled A's harness
/// run, and A retired. Returns the rig, the bridge port and A's old socket.
async fn retired_stopped_bridge() -> (Rig, u16, BridgeClient) {
    let rig = rig();
    let port = start_pilot_bridge(Arc::clone(&rig.service))
        .await
        .expect("bridge port");
    let token_a = CancellationToken::new();
    rig.service
        .register_harness("cli-a", 1, token_a.clone(), true);
    let mut client_a = BridgeClient::connect(port).await;
    assert!(!is_error(&client_a.press("BACK").await));
    assert!(rig.service.user_stop(), "the bridge had been used");
    assert!(token_a.is_cancelled(), "Stop cancels the engaged CLI run");
    assert!(rig.service.release_harness("cli-a", 1), "A was stopped");
    assert_eq!(text(&client_a.press("HOME").await), BRIDGE_BLOCKED);
    (rig, port, client_a)
}

async fn assert_blocked(client: &mut BridgeClient) {
    let blocked = client.press("HOME").await;
    assert!(is_error(&blocked), "{blocked}");
    assert_eq!(text(&blocked), BRIDGE_BLOCKED);
}

#[tokio::test]
async fn a_launch_that_never_starts_keeps_the_bridge_blocked() {
    let (rig, port, mut client_a) = retired_stopped_bridge().await;

    // CLI B is explicitly requested and registered, but its process never
    // exists (command construction or spawn fails).
    rig.service
        .register_harness("cli-b", 2, CancellationToken::new(), true);
    let mut during = BridgeClient::connect(port).await;
    assert_blocked(&mut during).await;
    let listed = during.rpc("tools/list", json!({})).await;
    assert!(!listed["result"]["tools"]
        .as_array()
        .expect("tools")
        .is_empty());

    // Finalization retires the failed run; nothing ever confirmed it.
    assert!(!rig.service.release_harness("cli-b", 2));
    let mut after = BridgeClient::connect(port).await;
    assert_blocked(&mut after).await;
    assert_blocked(&mut during).await;
    assert_blocked(&mut client_a).await;

    // A late start signal for the retired run changes nothing either.
    assert!(!rig.service.confirm_harness_started("cli-b", 2));
    let mut late = BridgeClient::connect(port).await;
    assert_blocked(&mut late).await;
    assert_eq!(
        rig.runner.commands(),
        vec![key_command("BACK")],
        "no new runner command ever ran"
    );
}

#[tokio::test]
async fn stale_cancelled_superseded_and_unrequested_start_signals_never_reopen_the_bridge() {
    let (rig, port, mut old) = retired_stopped_bridge().await;
    let service = &rig.service;

    // A queue drain or retry carries no permission to reopen the bridge.
    service.register_harness("cli-q", 3, CancellationToken::new(), false);
    assert!(!service.confirm_harness_started("cli-q", 3));
    service.release_harness("cli-q", 3);

    // Cancelled before its start signal arrived.
    let token_b = CancellationToken::new();
    service.register_harness("cli-b", 4, token_b.clone(), true);
    token_b.cancel();
    assert!(!service.confirm_harness_started("cli-b", 4));
    service.release_harness("cli-b", 4);
    let mut after_cancel = BridgeClient::connect(port).await;
    assert_blocked(&mut after_cancel).await;

    // Wrong generation, unknown run, and a superseded generation.
    service.register_harness("cli-c", 5, CancellationToken::new(), true);
    assert!(!service.confirm_harness_started("cli-c", 4));
    assert!(!service.confirm_harness_started("cli-other", 5));
    service.release_harness("cli-c", 5);
    service.register_harness("cli-c", 6, CancellationToken::new(), true);
    assert!(!service.confirm_harness_started("cli-c", 5), "superseded");
    let mut startup = BridgeClient::connect(port).await;
    assert_blocked(&mut startup).await;
    assert_blocked(&mut after_cancel).await;

    // The matching, explicitly requested, live run opens it exactly once.
    assert!(service.confirm_harness_started("cli-c", 6));
    assert!(
        !service.confirm_harness_started("cli-c", 6),
        "a duplicate signal is spent"
    );
    // A client that connected during startup survives the confirmed start;
    // every earlier socket stays dead.
    assert!(!is_error(&startup.press("HOME").await));
    assert_blocked(&mut old).await;
    assert_blocked(&mut after_cancel).await;
    let mut fresh = BridgeClient::connect(port).await;
    assert!(!is_error(&fresh.press("MENU").await));
    assert_eq!(
        rig.runner.commands(),
        vec![
            key_command("BACK"),
            key_command("HOME"),
            key_command("MENU")
        ]
    );
}

#[tokio::test]
async fn a_start_signal_while_a_stopped_run_is_unretired_does_not_reopen() {
    let rig = rig();
    let port = start_pilot_bridge(Arc::clone(&rig.service))
        .await
        .expect("bridge port");
    rig.service
        .register_harness("cli-a", 1, CancellationToken::new(), true);
    let mut client_a = BridgeClient::connect(port).await;
    assert!(!is_error(&client_a.press("BACK").await));
    assert!(rig.service.user_stop());

    // B starts for real while stopped A is still unretired: no reopening.
    rig.service
        .register_harness("cli-b", 2, CancellationToken::new(), true);
    assert!(!rig.service.confirm_harness_started("cli-b", 2));
    assert!(rig.service.release_harness("cli-a", 1));
    assert!(
        !rig.service.confirm_harness_started("cli-b", 2),
        "the refused signal is spent; a later one cannot reopen"
    );
    let mut fresh = BridgeClient::connect(port).await;
    assert_blocked(&mut fresh).await;
    assert_eq!(rig.runner.commands(), vec![key_command("BACK")]);
}

#[tokio::test]
async fn stop_or_disabling_pilot_before_the_start_revokes_the_launch_permission() {
    let (rig, port, _old) = retired_stopped_bridge().await;
    let service = &rig.service;

    // Stop pressed after the request but before the process started.
    service.register_harness("cli-b", 2, CancellationToken::new(), true);
    assert!(!service.user_stop(), "nothing was engaged");
    assert!(!service.confirm_harness_started("cli-b", 2));
    service.release_harness("cli-b", 2);
    let mut after_stop = BridgeClient::connect(port).await;
    assert_blocked(&mut after_stop).await;

    // `mesa-pilot` disabled in MCP settings during startup.
    service.register_harness("cli-c", 3, CancellationToken::new(), true);
    service.latch_bridge_if_engaged();
    assert!(!service.confirm_harness_started("cli-c", 3));
    let mut after_disable = BridgeClient::connect(port).await;
    assert_blocked(&mut after_disable).await;
    assert_eq!(rig.runner.commands(), vec![key_command("BACK")]);
}

/// How the earlier of two overlapping requests ends.
#[derive(Clone, Copy)]
enum EarlierEnds {
    /// It fails to start and its finalizer arrives before the later confirms.
    Failed,
    /// It is cancelled and its finalizer arrives before the later confirms.
    Cancelled,
    /// The later request confirms first; the earlier finalizer arrives late.
    AfterLaterConfirms,
}

/// B registers, socket S connects during B's startup, C registers in another
/// chat while B is pending, B ends, C confirms. S and every socket accepted
/// while both were pending predate C's own start and must stay dead; only a
/// fresh connection acts, exactly once.
async fn overlapping_launches_never_share_a_startup_window(ends: EarlierEnds) {
    let (rig, port, mut old) = retired_stopped_bridge().await;
    let service = &rig.service;

    let token_b = CancellationToken::new();
    service.register_harness("cli-b", 2, token_b.clone(), true);
    let mut socket = BridgeClient::connect(port).await;
    assert_blocked(&mut socket).await;
    service.register_harness("cli-c", 3, CancellationToken::new(), true);
    let mut overlap = BridgeClient::connect(port).await;
    assert_blocked(&mut overlap).await;

    match ends {
        EarlierEnds::Failed => {
            assert!(!service.release_harness("cli-b", 2));
        }
        EarlierEnds::Cancelled => {
            token_b.cancel();
            assert!(!service.release_harness("cli-b", 2));
        }
        EarlierEnds::AfterLaterConfirms => {}
    }
    assert!(service.confirm_harness_started("cli-c", 3));
    let mut fresh = BridgeClient::connect(port).await;
    if matches!(ends, EarlierEnds::AfterLaterConfirms) {
        // The earlier request's stale finalizer must not invalidate the
        // working connection of the one that succeeded.
        token_b.cancel();
        assert!(!service.release_harness("cli-b", 2));
    }

    assert_blocked(&mut socket).await;
    assert_blocked(&mut overlap).await;
    assert_blocked(&mut old).await;
    assert!(!is_error(&fresh.press("MENU").await));
    assert_eq!(
        rig.runner.commands(),
        vec![key_command("BACK"), key_command("MENU")],
        "exactly one new command ran, from the fresh connection"
    );
}

#[tokio::test]
async fn a_failed_request_does_not_lend_its_startup_window_to_a_later_one() {
    overlapping_launches_never_share_a_startup_window(EarlierEnds::Failed).await;
}

#[tokio::test]
async fn a_cancelled_request_does_not_lend_its_startup_window_to_a_later_one() {
    overlapping_launches_never_share_a_startup_window(EarlierEnds::Cancelled).await;
}

#[tokio::test]
async fn a_stale_finalizer_after_the_later_request_confirmed_keeps_the_fresh_connection() {
    overlapping_launches_never_share_a_startup_window(EarlierEnds::AfterLaterConfirms).await;
}

#[tokio::test]
async fn a_replaced_launch_does_not_lend_its_startup_window_to_its_replacement() {
    let (rig, port, mut old) = retired_stopped_bridge().await;
    let service = &rig.service;

    service.register_harness("cli-b", 2, CancellationToken::new(), true);
    let mut startup_of_first = BridgeClient::connect(port).await;
    assert_blocked(&mut startup_of_first).await;
    // The same chat starts again before the first launch ever confirmed.
    service.register_harness("cli-b", 3, CancellationToken::new(), true);
    let mut startup_of_second = BridgeClient::connect(port).await;
    assert!(!service.confirm_harness_started("cli-b", 2), "superseded");
    assert!(service.confirm_harness_started("cli-b", 3));

    assert_blocked(&mut startup_of_first).await;
    assert_blocked(&mut old).await;
    // The replacement's own early socket keeps its lease.
    assert!(!is_error(&startup_of_second.press("MENU").await));
    assert_eq!(
        rig.runner.commands(),
        vec![key_command("BACK"), key_command("MENU")]
    );
}

// ---------------------------------------------------------------------------
// Agent `return_to_mesa` recovery: the waiter is never its own stuck holder.
// ---------------------------------------------------------------------------

/// Fake `rish` whose non-return commands model a stuck shell: they block
/// until cancelled and, when asked, unwind only after the test releases them.
struct StuckShellRunner {
    commands: Mutex<Vec<String>>,
    entered: mpsc::UnboundedSender<String>,
    /// Signalled once a stuck command observed its cancellation.
    holder_cancelled: mpsc::UnboundedSender<()>,
    /// Permits that let a cancelled stuck command unwind.
    release: tokio::sync::Semaphore,
    hold_after_cancel: AtomicBool,
    return_command: String,
}

impl StuckShellRunner {
    fn commands(&self) -> Vec<String> {
        self.commands.lock().expect("commands").clone()
    }
}

impl RishRunner for StuckShellRunner {
    fn run_shell<'a>(&'a self, cmd: &'a str, cancel: &'a CancellationToken) -> RishFuture<'a> {
        Box::pin(async move {
            self.commands.lock().expect("commands").push(cmd.to_owned());
            let _ = self.entered.send(cmd.to_owned());
            if cmd == self.return_command {
                return Ok(RishOutput {
                    code: 0,
                    stdout: b"ok".to_vec(),
                    stderr: String::new(),
                });
            }
            cancel.cancelled().await;
            let _ = self.holder_cancelled.send(());
            if self.hold_after_cancel.load(Ordering::SeqCst) {
                let _permit = self.release.acquire().await;
            }
            Err(rish::CANCELLED.to_owned())
        })
    }
}

struct StuckRig {
    _dir: TempDir,
    service: Arc<PilotService>,
    runner: Arc<StuckShellRunner>,
    entered: mpsc::UnboundedReceiver<String>,
    holder_cancelled: mpsc::UnboundedReceiver<()>,
}

const STUCK_COMMAND: &str = "stuck shell command";

fn stuck_rig() -> StuckRig {
    let dir = tempfile::tempdir().expect("tempdir");
    let (entered_tx, entered) = mpsc::unbounded_channel();
    let (cancelled_tx, holder_cancelled) = mpsc::unbounded_channel();
    let runner = Arc::new(StuckShellRunner {
        commands: Mutex::new(Vec::new()),
        entered: entered_tx,
        holder_cancelled: cancelled_tx,
        release: tokio::sync::Semaphore::new(0),
        hold_after_cancel: AtomicBool::new(false),
        return_command: apps::return_to_mesa_command(DEFAULT_APP_ID),
    });
    let service = Arc::new(PilotService::with_runner(
        dir.path(),
        DEFAULT_APP_ID,
        runner.clone(),
    ));
    service.set_status(connected_status());
    StuckRig {
        _dir: dir,
        service,
        runner,
        entered,
        holder_cancelled,
    }
}

type HolderTask = JoinHandle<Result<RishOutput, String>>;

/// Occupy the shell slot with a call that never ends on its own.
async fn occupy_shell(rig: &mut StuckRig) -> HolderTask {
    let holder_call = rig.service.begin_call();
    let service = Arc::clone(&rig.service);
    let holder = tokio::spawn(async move { service.run(&holder_call, STUCK_COMMAND).await });
    assert_eq!(next_entered(&mut rig.entered).await, STUCK_COMMAND);
    holder
}

async fn join_holder(holder: HolderTask) -> String {
    tokio::time::timeout(WAIT, holder)
        .await
        .expect("the holder finishes in time")
        .expect("the holder task does not panic")
        .expect_err("the stuck holder was cancelled")
}

/// An unrelated admitted call, like a CI watch that polls without holding the
/// shell: it waits for a mocked response unless its own call is cancelled.
struct Watch {
    token: CancellationToken,
    respond: tokio::sync::oneshot::Sender<()>,
    task: JoinHandle<Result<(), String>>,
}

fn spawn_watch(service: &Arc<PilotService>) -> Watch {
    let call = service.begin_call();
    let token = call.token.clone();
    let (respond, response) = tokio::sync::oneshot::channel::<()>();
    let task = tokio::spawn(async move {
        tokio::select! {
            biased;
            () = call.token.cancelled() => Err(rish::CANCELLED.to_owned()),
            _ = response => Ok(()),
        }
    });
    Watch {
        token,
        respond,
        task,
    }
}

async fn join_watch(task: JoinHandle<Result<(), String>>) -> Result<(), String> {
    tokio::time::timeout(WAIT, task)
        .await
        .expect("the watch finishes in time")
        .expect("the watch task does not panic")
}

#[tokio::test]
async fn agent_return_recovers_a_stuck_shell_without_a_user_stop() {
    let mut rig = stuck_rig();
    let (owner, token) = owner("msg-ret", 1);
    let server = request_server(&rig.service, &owner);
    let holder = occupy_shell(&mut rig).await;
    // An unrelated admitted call that never holds the shell.
    let watch = spawn_watch(&rig.service);

    // No Stop: the first lock wait simply expires, recovery cancels the
    // holder, and the freed slot serves the agent's own return.
    let agent_return = spawn_call(&server, "return_to_mesa", json!({}));
    tokio::time::timeout(WAIT, rig.holder_cancelled.recv())
        .await
        .expect("recovery cancels the holder in time")
        .expect("the runner channel is open");
    let result = join(agent_return).await;
    assert!(!is_error(&result), "{result}");
    assert!(text(&result).contains("ok"), "{}", text(&result));
    assert!(!text(&result).contains("fallback"), "{}", text(&result));
    assert!(!token.is_cancelled(), "recovery is not a user Stop");
    let holder_err = join_holder(holder).await;
    assert!(holder_err.contains("stopped"), "{holder_err}");

    // Only the holder was interrupted: the watch kept its state and still
    // finishes on its mocked response.
    assert!(!watch.token.is_cancelled(), "recovery spared the watch");
    watch.respond.send(()).expect("the watch is still waiting");
    assert_eq!(join_watch(watch.task).await, Ok(()));

    // One return, no extra fallback or repeat reached the fake service.
    assert_eq!(
        rig.runner.commands(),
        vec![
            STUCK_COMMAND.to_owned(),
            apps::return_to_mesa_command(DEFAULT_APP_ID)
        ]
    );
}

#[tokio::test]
async fn user_stop_during_recovery_sends_no_return_and_manual_back_still_works_once() {
    let mut rig = stuck_rig();
    rig.runner.hold_after_cancel.store(true, Ordering::SeqCst);
    let (owner, token) = owner("msg-ret", 1);
    let server = request_server(&rig.service, &owner);
    let holder = occupy_shell(&mut rig).await;
    let watch = spawn_watch(&rig.service);

    let agent_return = spawn_call(&server, "return_to_mesa", json!({}));
    // Recovery began: the holder was cancelled but still owns the slot, and
    // nothing else was cancelled with it.
    tokio::time::timeout(WAIT, rig.holder_cancelled.recv())
        .await
        .expect("recovery cancels the holder in time")
        .expect("the runner channel is open");
    assert!(!watch.token.is_cancelled(), "recovery spared the watch");
    assert!(rig.service.user_stop(), "the agent request is running");
    assert!(token.is_cancelled());
    rig.runner.release.add_permits(1);

    let result = join(agent_return).await;
    assert!(is_error(&result), "{result}");
    assert!(!text(&result).contains("fallback"), "{}", text(&result));
    let holder_err = join_holder(holder).await;
    assert!(holder_err.contains("stopped"), "{holder_err}");
    assert_eq!(
        rig.runner.commands(),
        vec![STUCK_COMMAND.to_owned()],
        "neither runner sent the stopped agent's return"
    );
    // A real Stop still reaches ownerless calls, unlike the recovery before it.
    assert!(watch.token.is_cancelled());
    assert!(join_watch(watch.task).await.is_err());

    // A separate manual Back to Mesa stays independent and works once.
    let manual = rig
        .service
        .return_to_mesa(Duration::from_secs(5))
        .await
        .expect("manual return succeeds");
    assert_eq!(manual, "ok");
    assert_eq!(
        rig.runner.commands(),
        vec![
            STUCK_COMMAND.to_owned(),
            apps::return_to_mesa_command(DEFAULT_APP_ID)
        ]
    );
}

#[tokio::test]
async fn recovery_cancels_input_queued_behind_the_stuck_holder_so_it_never_runs() {
    let mut rig = stuck_rig();
    let (agent_owner, token) = owner("msg-ret", 1);
    let server = request_server(&rig.service, &agent_owner);
    let (queued_owner, _queued_token) = owner("msg-ret", 1);
    let queued_server = request_server(&rig.service, &queued_owner);
    let holder = occupy_shell(&mut rig).await;
    let watch = spawn_watch(&rig.service);

    // An action queued behind the stuck holder, intended for the app that is
    // in front right now.
    let queued = spawn_call(&queued_server, "press_key", key("BACK"));
    wait_for(|| rig.service.shell_waiter_count() == 1).await;

    let agent_return = spawn_call(&server, "return_to_mesa", json!({}));
    let result = join(agent_return).await;
    assert!(!is_error(&result), "{result}");
    let queued_result = join(queued).await;
    assert!(is_error(&queued_result), "{queued_result}");
    assert_eq!(text(&queued_result), rish::NOT_SENT);
    let holder_err = join_holder(holder).await;
    assert!(holder_err.contains("stopped"), "{holder_err}");

    // The stale input never reached the runner; only the return did.
    assert_eq!(
        rig.runner.commands(),
        vec![
            STUCK_COMMAND.to_owned(),
            apps::return_to_mesa_command(DEFAULT_APP_ID)
        ]
    );
    assert!(!token.is_cancelled());
    assert!(!watch.token.is_cancelled(), "the watch is not shell input");
    watch.respond.send(()).expect("the watch is still waiting");
    assert_eq!(join_watch(watch.task).await, Ok(()));
    assert_eq!(rig.service.shell_waiter_count(), 0);
}

#[tokio::test]
async fn a_late_recovery_never_cancels_the_call_that_took_over_the_shell() {
    let mut rig = stuck_rig();

    // First holder: observed by a recovery attempt that then runs late.
    let first = rig.service.begin_call();
    let first_token = first.token.clone();
    let service = Arc::clone(&rig.service);
    let first_task = tokio::spawn(async move { service.run(&first, STUCK_COMMAND).await });
    assert_eq!(next_entered(&mut rig.entered).await, STUCK_COMMAND);
    let observed = rig.service.shell_holder_serial();
    assert!(observed.is_some(), "the running command holds the slot");

    // It ends on its own and a different call takes over the slot.
    first_token.cancel();
    first_task
        .await
        .expect("no panic")
        .expect_err("first cancelled");
    let second = rig.service.begin_call();
    let second_token = second.token.clone();
    let service = Arc::clone(&rig.service);
    let second_task = tokio::spawn(async move { service.run(&second, "second command").await });
    assert_eq!(next_entered(&mut rig.entered).await, "second command");

    assert!(
        !rig.service.recover_shell_holder(observed),
        "the late attempt names a holder that is gone"
    );
    assert!(!second_token.is_cancelled(), "the new holder is untouched");

    // A current observation does reach the stuck new holder.
    let current = rig.service.shell_holder_serial();
    assert_ne!(current, observed, "a new hold never reuses a serial");
    assert!(rig.service.recover_shell_holder(current));
    second_task
        .await
        .expect("no panic")
        .expect_err("second cancelled");
    assert_eq!(rig.service.shell_holder_serial(), None, "released on exit");
}

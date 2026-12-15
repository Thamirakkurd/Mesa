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
        pilot_bg.emit_call_status(
            &call1,
            PilotStatusUpdate::active("Pilot: Tapping (stale)"),
        );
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

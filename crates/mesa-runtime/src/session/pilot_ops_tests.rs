use std::sync::{mpsc as std_mpsc, Arc};

use mesa_proto::{ClientBody, MessageStatus};
use tokio::sync::mpsc;

use super::{keepalive_transition, should_take_untagged};
use crate::config::HOST_EVENT_PILOT_ACTIVE;
use crate::generation::{GenEvent, GenEventKind};
use crate::host::HostStatus;
use crate::pilot::{CallScope, PilotOwner};
use crate::session::Session;
use crate::shared::Shared;
use crate::shell::ShellLauncher;
use crate::transport::RecordingTransport;

#[test]
fn entered_foreground_only_on_background_resume() {
    let background = HostStatus {
        ui_foreground: false,
        ..HostStatus::default()
    };
    let foreground = HostStatus {
        ui_foreground: true,
        ..HostStatus::default()
    };
    assert!(Shared::entered_foreground(&background, &foreground));
    assert!(!Shared::entered_foreground(&foreground, &foreground));
    assert!(!Shared::entered_foreground(&foreground, &background));
    assert!(!Shared::entered_foreground(&background, &background));
}

#[tokio::test]
async fn host_status_report_mirrors_into_pilot_diagnostics() {
    use crate::pilot::framing::{PilotError, PilotPhase};

    let transport = Arc::new(RecordingTransport::new());
    let dir = tempfile::tempdir().expect("tempdir");
    let shared = Arc::new(Shared::new(transport.clone(), dir.path().to_path_buf()));
    let (writer_tx, writer_rx) = std_mpsc::channel();
    drop(writer_rx);
    let (outbound_tx, _outbound_rx) = mpsc::channel(64);
    let session = Session::new(shared.clone(), writer_tx, outbound_tx);
    assert_eq!(shared.pilot().host_state(), (None, None));

    // The report path mirrors immediately; the session tick re-asserts it.
    let previous = shared.set_host_status(HostStatus {
        ui_foreground: false,
        battery_exempt: true,
        fgs_active: true,
    });
    assert!(!previous.ui_foreground);
    assert_eq!(shared.pilot().host_state(), (Some(true), Some(false)));
    let health = session.build_health();
    assert!(health.fgs_active);
    assert!(!health.ui_foreground);
    assert_eq!(shared.pilot().host_state(), (Some(true), Some(false)));

    let rendered = shared.pilot().annotate(PilotError {
        phase: PilotPhase::CommandTimeout,
        elapsed_ms: 7,
        fgs_active: None,
        ui_foreground: None,
        stderr_tail: String::new(),
        detail: "command timed out".to_owned(),
    });
    assert!(rendered.contains("(fgs=on, mesa=background)"), "{rendered}");
}

#[tokio::test]
async fn background_finalize_posts_notification_except_on_cancel() {
    let notifications = |transport: &RecordingTransport| {
        transport
            .host_requests()
            .iter()
            .filter(|(kind, _)| kind == "notify")
            .count()
    };
    for (status, expect_notify) in [
        (MessageStatus::Complete, true),
        (MessageStatus::Error, true),
        (MessageStatus::Cancelled, false),
    ] {
        let transport = Arc::new(RecordingTransport::new());
        let dir = tempfile::tempdir().expect("tempdir");
        let shared = Arc::new(Shared::new(transport.clone(), dir.path().to_path_buf()));
        shared.set_host_status(HostStatus {
            ui_foreground: true,
            ..HostStatus::default()
        });
        let (writer_tx, writer_rx) = std_mpsc::channel();
        drop(writer_rx);
        let (outbound_tx, _outbound_rx) = mpsc::channel(64);
        let mut session = Session::new(shared, writer_tx, outbound_tx);
        let _token = session.insert_live_gen("msg-1", "ses-1", "anthropic", "claude-test");
        session.finalize_gen("msg-1", status, None).await;
        assert_eq!(notifications(&transport), 0, "foreground must stay silent");

        let transport = Arc::new(RecordingTransport::new());
        let dir = tempfile::tempdir().expect("tempdir");
        let shared = Arc::new(Shared::new(transport.clone(), dir.path().to_path_buf()));
        shared.set_host_status(HostStatus {
            ui_foreground: true,
            ..HostStatus::default()
        });
        shared.set_host_status(HostStatus {
            ui_foreground: false,
            ..HostStatus::default()
        });
        let (writer_tx, writer_rx) = std_mpsc::channel();
        drop(writer_rx);
        let (outbound_tx, _outbound_rx) = mpsc::channel(64);
        let mut session = Session::new(shared, writer_tx, outbound_tx);
        let _token = session.insert_live_gen("msg-2", "ses-1", "anthropic", "claude-test");
        session.finalize_gen("msg-2", status, None).await;
        assert_eq!(
            notifications(&transport),
            usize::from(expect_notify),
            "unexpected notification count for {status:?}"
        );
    }
}

fn pilot_clears(transport: &RecordingTransport) -> usize {
    transport
        .host_requests()
        .iter()
        .filter(|(kind, _)| kind == "pilot_clear")
        .count()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn finalize_auto_returns_exactly_once_and_clears_the_pilot_host_state() {
    let transport = Arc::new(RecordingTransport::new());
    let dir = tempfile::tempdir().expect("tempdir");
    let shared = Arc::new(Shared::new(transport.clone(), dir.path().to_path_buf()));
    let (writer_tx, writer_rx) = std_mpsc::channel();
    // No writer task: queued commands just log; nothing may hang.
    drop(writer_rx);
    let (outbound_tx, _outbound_rx) = mpsc::channel(64);
    let mut session = Session::new(shared, writer_tx, outbound_tx);

    // A turn whose pilot tool left Mesa finalizes with exactly one
    // `pilot_clear` host request (the return command itself is
    // asserted at the PilotService level with a mock runner; here
    // Shizuku is disconnected in the tempdir, so only the consume +
    // clear half runs).
    let _token = session.insert_live_gen("msg-1", "ses-1", "anthropic", "claude-test");
    if let Some(gen) = session.gens.get_mut("msg-1") {
        gen.pilot_left_mesa = true;
    }
    session
        .finalize_gen("msg-1", MessageStatus::Complete, None)
        .await;
    assert_eq!(pilot_clears(&transport), 1);

    // A later turn that never left Mesa still clears the host state
    // (a screenshot-only turn must not strand the Live Update), but
    // runs no return: the clear count rises, no record existed.
    let _token = session.insert_live_gen("msg-2", "ses-1", "anthropic", "claude-test");
    session
        .finalize_gen("msg-2", MessageStatus::Cancelled, None)
        .await;
    assert_eq!(pilot_clears(&transport), 2);

    // The harness/bridge path: only the untagged service slot marked.
    session.shared.pilot().mark_left_mesa_for(None);
    let _token = session.insert_live_gen("msg-3", "ses-1", "cli-agy", "default");
    session
        .finalize_gen("msg-3", MessageStatus::Error, None)
        .await;
    assert_eq!(pilot_clears(&transport), 3);
    assert!(!session.shared.pilot().pilot_left_mesa());

    // Another in-flight turn's tagged record is never stolen: this
    // finalize clears the host state but leaves `gen-x` pending.
    session.shared.pilot().mark_left_mesa_for(Some("gen-x"));
    let _token = session.insert_live_gen("msg-4", "ses-1", "anthropic", "claude-test");
    session
        .finalize_gen("msg-4", MessageStatus::Complete, None)
        .await;
    assert_eq!(pilot_clears(&transport), 4);
    assert!(session.shared.pilot().pilot_left_mesa_for(Some("gen-x")));
}

#[test]
fn untagged_slot_is_taken_only_by_its_owner_or_when_no_harness_is_live() {
    assert!(should_take_untagged(None, true));
    assert!(should_take_untagged(None, false));
    assert!(!should_take_untagged(Some("msg-api"), true));
    assert!(should_take_untagged(Some("msg-api"), false));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn api_turn_finishing_leaves_the_untagged_slot_for_a_live_harness_turn() {
    let transport = Arc::new(RecordingTransport::new());
    let dir = tempfile::tempdir().expect("tempdir");
    let shared = Arc::new(Shared::new(transport.clone(), dir.path().to_path_buf()));
    let (writer_tx, writer_rx) = std_mpsc::channel();
    drop(writer_rx);
    let (outbound_tx, _outbound_rx) = mpsc::channel(64);
    let mut session = Session::new(shared, writer_tx, outbound_tx);

    // A CLI harness turn is live (its bridge calls own the untagged
    // slot) alongside an API chat turn.
    let _token = session.insert_live_gen("msg-harness", "ses-1", "cli-agy", "default");
    let _token = session.insert_live_gen("msg-api", "ses-1", "anthropic", "claude-test");
    session.shared.pilot().mark_left_mesa_for(None);

    // The API turn finishes first: it must not steal the harness
    // turn's untagged left-Mesa record.
    session
        .finalize_gen("msg-api", MessageStatus::Complete, None)
        .await;
    assert!(session.shared.pilot().pilot_left_mesa_for(None));

    // The harness turn finishing consumes the slot exactly once.
    session
        .finalize_gen("msg-harness", MessageStatus::Complete, None)
        .await;
    assert!(!session.shared.pilot().pilot_left_mesa_for(None));
}

fn pilot_active_events(transport: &RecordingTransport) -> Vec<(u32, u32)> {
    transport
        .host_events()
        .into_iter()
        .filter(|(kind, _)| *kind == HOST_EVENT_PILOT_ACTIVE)
        .collect()
}

#[test]
fn keepalive_transition_reports_only_zero_crossing_edges() {
    assert_eq!(keepalive_transition(0, 1), Some(1));
    assert_eq!(keepalive_transition(0, 3), Some(1));
    assert_eq!(keepalive_transition(1, 0), Some(0));
    assert_eq!(keepalive_transition(4, 0), Some(0));
    assert_eq!(keepalive_transition(1, 2), None);
    assert_eq!(keepalive_transition(2, 1), None);
    assert_eq!(keepalive_transition(0, 0), None);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn generation_lifecycle_reports_pilot_active_edges() {
    let transport = Arc::new(RecordingTransport::new());
    let dir = tempfile::tempdir().expect("tempdir");
    let shared = Arc::new(Shared::new(transport.clone(), dir.path().to_path_buf()));
    let (writer_tx, writer_rx) = std_mpsc::channel();
    drop(writer_rx);
    let (outbound_tx, _outbound_rx) = mpsc::channel(64);
    let mut session = Session::new(shared, writer_tx, outbound_tx);
    let active = HOST_EVENT_PILOT_ACTIVE;

    // A completed generation posts `(id, 1)` at start and `(id, 0)` at
    // finalize, in that order.
    let _token = session.insert_live_gen("msg-1", "ses-1", "anthropic", "claude-test");
    assert_eq!(pilot_active_events(&transport), vec![(active, 1)]);
    session
        .finalize_gen("msg-1", MessageStatus::Complete, None)
        .await;
    assert_eq!(
        pilot_active_events(&transport),
        vec![(active, 1), (active, 0)]
    );

    // A cancelled generation releases its slot exactly the same way.
    let _token = session.insert_live_gen("msg-2", "ses-1", "anthropic", "claude-test");
    session
        .finalize_gen("msg-2", MessageStatus::Cancelled, None)
        .await;
    assert_eq!(
        pilot_active_events(&transport),
        vec![(active, 1), (active, 0), (active, 1), (active, 0)]
    );

    // Overlapping runs share one edge pair: the second start and the
    // first finalize are silent, the last finalize posts `(id, 0)`.
    let _token = session.insert_live_gen("msg-3", "ses-1", "cli-agy", "default");
    let _token = session.insert_live_gen("msg-4", "ses-1", "anthropic", "claude-test");
    assert_eq!(pilot_active_events(&transport).len(), 5);
    session
        .finalize_gen("msg-3", MessageStatus::Error, None)
        .await;
    assert_eq!(pilot_active_events(&transport).len(), 5);
    session
        .finalize_gen("msg-4", MessageStatus::Complete, None)
        .await;
    let events = pilot_active_events(&transport);
    assert_eq!(events.len(), 6);
    assert_eq!(events.last(), Some(&(active, 0)));

    // A repeated finalize of a gone generation neither underflows the
    // count nor posts a spurious edge.
    session
        .finalize_gen("msg-4", MessageStatus::Complete, None)
        .await;
    assert_eq!(pilot_active_events(&transport).len(), 6);
    assert_eq!(session.pilot.keepalive_count, 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn background_selftest_start_is_single_flight_and_releases_its_slot() {
    let transport = Arc::new(RecordingTransport::new());
    let dir = tempfile::tempdir().expect("tempdir");
    let shared = Arc::new(Shared::new(transport.clone(), dir.path().to_path_buf()));
    let (writer_tx, writer_rx) = std_mpsc::channel();
    drop(writer_rx);
    let (outbound_tx, _outbound_rx) = mpsc::channel(64);
    let mut session = Session::new(shared, writer_tx, outbound_tx);
    let active = HOST_EVENT_PILOT_ACTIVE;

    session.start_background_pilot_test().await;
    assert!(session.pilot.selftest_running);
    assert_eq!(session.pilot.keepalive_count, 1);
    assert_eq!(pilot_active_events(&transport), vec![(active, 1)]);

    // A duplicate start frame is rejected: same single slot, no
    // second edge, still running.
    session.start_background_pilot_test().await;
    assert!(session.pilot.selftest_running);
    assert_eq!(session.pilot.keepalive_count, 1);
    assert_eq!(pilot_active_events(&transport), vec![(active, 1)]);

    // The report landing clears the flag and releases the slot.
    session
        .on_pilot_selftest(mesa_proto::PilotSelfTestReport::default())
        .await;
    assert!(!session.pilot.selftest_running);
    assert_eq!(session.pilot.keepalive_count, 0);
    assert_eq!(
        pilot_active_events(&transport),
        vec![(active, 1), (active, 0)]
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn every_user_stop_entry_point_stops_only_the_owning_generation() {
    let transport = Arc::new(RecordingTransport::new());
    let dir = tempfile::tempdir().expect("tempdir");
    let shared = Arc::new(Shared::new(transport.clone(), dir.path().to_path_buf()));
    let (writer_tx, writer_rx) = std_mpsc::channel();
    drop(writer_rx);
    let (outbound_tx, _outbound_rx) = mpsc::channel(64);
    let mut session = Session::new(shared, writer_tx, outbound_tx);
    let pilot = session.shared.pilot();

    let owned = session.insert_live_gen("msg-1", "ses-1", "anthropic", "claude-test");
    let unrelated = session.insert_live_gen("msg-2", "ses-2", "anthropic", "claude-test");
    assert_eq!(session.pilot.keepalive_count, 2);
    let owner = PilotOwner::new("msg-1", owned.generation_id, owned.token.clone());
    let _call = pilot
        .admit(&CallScope::Request(owner))
        .expect("the request acts before Stop");
    pilot.mark_left_mesa_for(Some("msg-1"));
    pilot.mark_left_mesa_for(Some("msg-other"));

    // Host entry point (notification and overlay both forward "stop").
    session.on_pilot_action("stop".to_owned()).await;
    assert!(owned.token.is_cancelled(), "the owning generation stops");
    assert!(!unrelated.token.is_cancelled(), "an unrelated chat goes on");
    assert!(!pilot.pilot_left_mesa_for(Some("msg-1")));
    assert!(pilot.pilot_left_mesa_for(Some("msg-other")));
    assert_eq!(pilot_clears(&transport), 1);

    // Foreground entry point: same rule, and repeating it is harmless.
    session.on_app_command(ClientBody::StopPilot).await;
    session.on_pilot_action("stop".to_owned()).await;
    assert_eq!(pilot_clears(&transport), 3);
    assert!(!unrelated.token.is_cancelled());

    // Finalizing the stopped run releases exactly its own keep-alive
    // slot and its ownership; the unrelated run keeps its slot.
    session
        .finalize_gen("msg-1", MessageStatus::Cancelled, None)
        .await;
    assert_eq!(session.pilot.keepalive_count, 1);
    assert!(!pilot.release_owner("msg-1", owned.generation_id));
    assert!(!unrelated.token.is_cancelled());
    session
        .finalize_gen("msg-2", MessageStatus::Complete, None)
        .await;
    assert_eq!(session.pilot.keepalive_count, 0);

    // A fresh user-authorized run is a new request and works.
    let fresh = session.insert_live_gen("msg-3", "ses-1", "anthropic", "claude-test");
    let owner = PilotOwner::new("msg-3", fresh.generation_id, fresh.token.clone());
    assert!(pilot.admit(&CallScope::Request(owner)).is_ok());
    session
        .finalize_gen("msg-3", MessageStatus::Complete, None)
        .await;
    assert_eq!(session.pilot.keepalive_count, 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn host_stop_latches_the_cli_bridge_for_old_connections() {
    let transport = Arc::new(RecordingTransport::new());
    let dir = tempfile::tempdir().expect("tempdir");
    let shared = Arc::new(Shared::new(transport.clone(), dir.path().to_path_buf()));
    let (writer_tx, writer_rx) = std_mpsc::channel();
    drop(writer_rx);
    let (outbound_tx, _outbound_rx) = mpsc::channel(64);
    let mut session = Session::new(shared, writer_tx, outbound_tx);
    let pilot = session.shared.pilot();

    let lease = pilot.bridge_lease();
    let _call = pilot
        .admit(&CallScope::Bridge(lease))
        .expect("the bridge acts before Stop");
    session.on_pilot_action("stop".to_owned()).await;
    assert!(pilot.admit(&CallScope::Bridge(lease)).is_err());
    assert!(pilot
        .admit(&CallScope::Bridge(pilot.bridge_lease()))
        .is_err());
    pilot.arm_bridge();
    assert!(pilot.admit(&CallScope::Bridge(lease)).is_err());
    assert!(pilot
        .admit(&CallScope::Bridge(pilot.bridge_lease()))
        .is_ok());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_replaced_generation_keeps_one_slot_and_its_stale_events_are_ignored() {
    let transport = Arc::new(RecordingTransport::new());
    let dir = tempfile::tempdir().expect("tempdir");
    let shared = Arc::new(Shared::new(transport.clone(), dir.path().to_path_buf()));
    let (writer_tx, writer_rx) = std_mpsc::channel();
    drop(writer_rx);
    let (outbound_tx, _outbound_rx) = mpsc::channel(64);
    let mut session = Session::new(shared, writer_tx, outbound_tx);
    let pilot = session.shared.pilot();

    let first = session.insert_live_gen("msg-1", "ses-1", "anthropic", "claude-test");
    let second = session.insert_live_gen("msg-1", "ses-1", "anthropic", "claude-test");
    assert!(first.token.is_cancelled());
    assert!(!second.token.is_cancelled());
    assert_eq!(
        session.pilot.keepalive_count, 1,
        "replacement keeps one slot"
    );

    let stale = PilotOwner::new("msg-1", first.generation_id, first.token.clone());
    assert!(pilot.admit(&CallScope::Request(stale)).is_err());
    let current = PilotOwner::new("msg-1", second.generation_id, second.token.clone());
    let _call = pilot
        .admit(&CallScope::Request(current))
        .expect("the current generation acts");

    // The replaced task's late `Finished` must not end the replacement.
    session
        .on_gen_event(GenEvent {
            message_id: "msg-1".to_owned(),
            generation_id: first.generation_id,
            kind: GenEventKind::Finished {
                status: MessageStatus::Cancelled,
                error_text: None,
            },
        })
        .await;
    assert!(session.gens.contains_key("msg-1"));
    assert_eq!(session.pilot.keepalive_count, 1);

    session
        .finalize_gen("msg-1", MessageStatus::Cancelled, None)
        .await;
    assert_eq!(session.pilot.keepalive_count, 0, "slots balance exactly");
    assert!(!pilot.release_owner("msg-1", second.generation_id));
}

struct SessionRunner {
    commands: std::sync::Mutex<Vec<String>>,
}

impl crate::pilot::rish::RishRunner for SessionRunner {
    fn run_shell<'a>(
        &'a self,
        cmd: &'a str,
        _cancel: &'a tokio_util::sync::CancellationToken,
    ) -> crate::pilot::rish::RishFuture<'a> {
        Box::pin(async move {
            self.commands.lock().expect("commands").push(cmd.to_owned());
            Ok(crate::pilot::rish::RishOutput {
                code: 0,
                stdout: b"ok".to_vec(),
                stderr: String::new(),
            })
        })
    }
}

struct LoopbackClient {
    reader: tokio::io::BufReader<tokio::net::TcpStream>,
}

impl LoopbackClient {
    async fn connect(port: u16, token: &str) -> Self {
        let mut client = Self::connect_authed(port, token).await;
        let init = client.rpc("initialize", serde_json::json!({})).await;
        assert_eq!(init["result"]["serverInfo"]["name"], "mesa-pilot");
        client
    }

    /// Connect and present the bridge auth line, as the guest CLI does.
    async fn connect_authed(port: u16, token: &str) -> Self {
        let mut client = Self::connect_raw(port).await;
        client
            .send_raw(&format!("{{\"mesa_bridge_auth\":\"{token}\"}}"))
            .await;
        client
    }

    /// Connect without sending anything, so a test controls the first line.
    async fn connect_raw(port: u16) -> Self {
        let stream = tokio::net::TcpStream::connect(("127.0.0.1", port))
            .await
            .expect("connect");
        Self {
            reader: tokio::io::BufReader::new(stream),
        }
    }

    /// Write one line and do not wait for any reply.
    async fn send_raw(&mut self, line: &str) {
        use tokio::io::AsyncWriteExt;
        self.reader
            .get_mut()
            .write_all(format!("{line}\n").as_bytes())
            .await
            .expect("write");
    }

    async fn rpc(&mut self, method: &str, params: serde_json::Value) -> serde_json::Value {
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt};
        let line = format!(
            "{}\n",
            serde_json::json!({"jsonrpc": "2.0", "id": 7, "method": method, "params": params})
        );
        self.reader
            .get_mut()
            .write_all(line.as_bytes())
            .await
            .expect("write");
        let mut reply = String::new();
        tokio::time::timeout(
            std::time::Duration::from_secs(5),
            self.reader.read_line(&mut reply),
        )
        .await
        .expect("reply in time")
        .expect("read");
        serde_json::from_str(&reply).expect("json reply")
    }

    /// Read one reply line, or `None` when the peer closed the connection.
    async fn read_reply(&mut self) -> Option<String> {
        use tokio::io::AsyncBufReadExt;
        let mut reply = String::new();
        let n = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            self.reader.read_line(&mut reply),
        )
        .await
        .expect("reply in time")
        .expect("read");
        (n > 0).then_some(reply)
    }

    async fn press(&mut self, key: &str) -> serde_json::Value {
        self.rpc(
            "tools/call",
            serde_json::json!({"name": "press_key", "arguments": {"key": key}}),
        )
        .await
    }
}

fn drain_daemon_bodies(rx: &mut mpsc::Receiver<Vec<u8>>) -> Vec<mesa_proto::DaemonBody> {
    let mut out = Vec::new();
    while let Ok(bytes) = rx.try_recv() {
        if let Ok(frame) = mesa_proto::decode_daemon_frame(&bytes) {
            out.push(frame.body);
        }
    }
    out
}

fn latest_pilot_active_from_frames(bodies: &[mesa_proto::DaemonBody]) -> Option<bool> {
    bodies.iter().rev().find_map(|body| match body {
        mesa_proto::DaemonBody::PilotStatus(status) => Some(status.active),
        mesa_proto::DaemonBody::AppSnapshot(snap) => Some(snap.pilot_active),
        _ => None,
    })
}

fn latest_snapshot_pilot_active(bodies: &[mesa_proto::DaemonBody]) -> Option<bool> {
    bodies.iter().rev().find_map(|body| match body {
        mesa_proto::DaemonBody::AppSnapshot(snap) => Some(snap.pilot_active),
        _ => None,
    })
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stopped_cli_stays_blocked_until_retired_and_new_cli_starts() {
    use std::sync::Mutex;

    use mesa_core::SqliteStore;
    use mesa_proto::{HarnessState, ThinkingLevel};

    use crate::own_tasks::DeskPort;
    use crate::pilot::bridge::start_pilot_bridge;
    use crate::pilot::input::press_key_repeat_command;
    use crate::pilot::rish::DEFAULT_APP_ID;
    use crate::pilot::stop::BRIDGE_BLOCKED;
    use crate::pilot::PilotService;
    use crate::writer::{spawn_writer, WriterCmd};

    let dir = tempfile::tempdir().expect("tempdir");
    let db_path = dir.path().join("mesa.db");
    let store = SqliteStore::open(&db_path).expect("sqlite open");
    let (writer_tx, writer_handle) = spawn_writer(store, db_path).expect("spawn writer");
    let transport = Arc::new(RecordingTransport::new());
    let runner = Arc::new(SessionRunner {
        commands: Mutex::new(Vec::new()),
    });
    let pilot = Arc::new(PilotService::with_runner(
        dir.path(),
        DEFAULT_APP_ID,
        runner.clone(),
    ));
    let shared = Arc::new(Shared::with_pilot(
        transport,
        dir.path().to_path_buf(),
        Arc::clone(&pilot),
    ));
    shared.set_provider_key("anthropic", "sk-test");
    shared.set_launcher(ShellLauncher::Direct {
        program: std::path::PathBuf::from("/bin/sh"),
        args: vec!["-c".to_owned(), "sleep 30".to_owned()],
    });
    let (outbound_tx, mut outbound_rx) = mpsc::channel(256);
    let mut session = Session::new(shared, writer_tx.clone(), outbound_tx);
    session.harnesses[0].installed = true;
    session.harnesses[0].state = HarnessState::Ready;
    session
        .on_app_command(ClientBody::ToggleMcpServer {
            id: "builtin-mesa-pilot".to_owned(),
            enabled: true,
        })
        .await;

    let port = start_pilot_bridge(Arc::clone(&pilot), DeskPort::new().0, None)
        .await
        .expect("bridge port");
    let token = pilot.bridge_token();

    // An idle socket (initialize + tools/list only) must never light up Stop.
    let mut idle_client = LoopbackClient::connect(port, &token).await;
    let listed = idle_client.rpc("tools/list", serde_json::json!({})).await;
    assert!(!listed["result"]["tools"].as_array().unwrap().is_empty());
    session.sync_pilot_status().await;
    session.send_app_snapshot().await;
    let bodies = drain_daemon_bodies(&mut outbound_rx);
    assert_eq!(latest_snapshot_pilot_active(&bodies), Some(false));

    // Start CLI A through the real session command handler.
    session
        .on_app_command(ClientBody::SendUserMessage {
            session_id: String::new(),
            text: "Start CLI A".to_owned(),
            provider_id: "cli-agy".to_owned(),
            model_id: "default".to_owned(),
            thinking_level: ThinkingLevel::Off,
        })
        .await;
    let (cli_a_msg, cli_a_session) = session
        .gens
        .iter()
        .find(|(_, g)| g.provider_id == "cli-agy")
        .map(|(id, g)| (id.clone(), g.session_id.clone()))
        .expect("CLI A live gen");

    let mut client_a = LoopbackClient::connect(port, &token).await;
    let first = client_a.press("BACK").await;
    assert_eq!(first["result"]["isError"], false, "{first}");
    assert_eq!(
        runner.commands.lock().unwrap().clone(),
        vec![press_key_repeat_command("BACK", 1, None).unwrap()]
    );

    // Between calls, Stop must stay reachable in both live status and snapshot.
    session.sync_pilot_status().await;
    session.send_app_snapshot().await;
    let bodies = drain_daemon_bodies(&mut outbound_rx);
    assert_eq!(latest_pilot_active_from_frames(&bodies), Some(true));
    assert_eq!(latest_snapshot_pilot_active(&bodies), Some(true));

    // Queue a follow-up message while CLI A runs; it must NOT re-arm on Stop/drain.
    session
        .on_app_command(ClientBody::QueueUserMessage {
            session_id: cli_a_session.clone(),
            text: "Queued turn".to_owned(),
            provider_id: "cli-agy".to_owned(),
            model_id: "default".to_owned(),
            thinking_level: ThinkingLevel::Off,
            attachment_ids: Vec::new(),
        })
        .await;

    // Stop Pilot via the foreground command handler.
    session.on_app_command(ClientBody::StopPilot).await;
    assert!(
        session.gens.get(&cli_a_msg).unwrap().token.is_cancelled(),
        "Pilot Stop cancels the engaged CLI A run"
    );

    // Old socket A is blocked immediately; init/tools/list stay functional.
    let blocked_old = client_a.press("HOME").await;
    assert_eq!(blocked_old["result"]["isError"], true);
    assert_eq!(blocked_old["result"]["content"][0]["text"], BRIDGE_BLOCKED);
    let listed_after_stop = client_a.rpc("tools/list", serde_json::json!({})).await;
    assert!(!listed_after_stop["result"]["tools"]
        .as_array()
        .unwrap()
        .is_empty());

    // While stopped CLI A is still unretired, even starting CLI B in another
    // session must not unblock the shared bridge for still-running A.
    session
        .on_app_command(ClientBody::SendUserMessage {
            session_id: String::new(),
            text: "Too early".to_owned(),
            provider_id: "cli-agy".to_owned(),
            model_id: "default".to_owned(),
            thinking_level: ThinkingLevel::Off,
        })
        .await;
    let mut early_client = LoopbackClient::connect(port, &token).await;
    let blocked_early = early_client.press("HOME").await;
    assert_eq!(
        blocked_early["result"]["content"][0]["text"],
        BRIDGE_BLOCKED
    );
    if let Some(early_id) = session
        .gens
        .iter()
        .find(|(id, g)| *id != &cli_a_msg && g.provider_id == "cli-agy")
        .map(|(id, _)| id.clone())
    {
        session
            .finalize_gen(&early_id, MessageStatus::Cancelled, None)
            .await;
    }

    // Retire stopped CLI A cleanly (simulating the cancelled process finishing).
    session
        .finalize_gen(&cli_a_msg, MessageStatus::Cancelled, None)
        .await;
    // Drain may have started the queued message on cli_a_session; finalize it if present.
    if let Some(queued_id) = session
        .gens
        .iter()
        .find(|(_, g)| g.session_id == cli_a_session)
        .map(|(id, _)| id.clone())
    {
        // Queued message drained after Stop must NOT re-arm the bridge.
        let mut after_queue = LoopbackClient::connect(port, &token).await;
        assert_eq!(
            after_queue.press("HOME").await["result"]["content"][0]["text"],
            BRIDGE_BLOCKED
        );
        session
            .finalize_gen(&queued_id, MessageStatus::Complete, None)
            .await;
    }

    // Send an invalid (blank) turn, a failed harness launch (claude not installed),
    // an explicit QueueUserMessage, and an unrelated API turn, then reconnect A:
    // nothing reaches the runner.
    session
        .on_app_command(ClientBody::SendUserMessage {
            session_id: cli_a_session.clone(),
            text: "   ".to_owned(),
            provider_id: "cli-agy".to_owned(),
            model_id: "default".to_owned(),
            thinking_level: ThinkingLevel::Off,
        })
        .await;
    session
        .on_app_command(ClientBody::SendUserMessage {
            session_id: cli_a_session.clone(),
            text: "Fails install check".to_owned(),
            provider_id: "cli-claude".to_owned(),
            model_id: "default".to_owned(),
            thinking_level: ThinkingLevel::Off,
        })
        .await;
    session
        .on_app_command(ClientBody::QueueUserMessage {
            session_id: cli_a_session.clone(),
            text: "Queued while idle".to_owned(),
            provider_id: "cli-agy".to_owned(),
            model_id: "default".to_owned(),
            thinking_level: ThinkingLevel::Off,
            attachment_ids: Vec::new(),
        })
        .await;
    if let Some(idle_q_id) = session
        .gens
        .iter()
        .find(|(_, g)| g.session_id == cli_a_session)
        .map(|(id, _)| id.clone())
    {
        session
            .finalize_gen(&idle_q_id, MessageStatus::Complete, None)
            .await;
    }
    session
        .on_app_command(ClientBody::SendUserMessage {
            session_id: String::new(),
            text: "Plain API chat".to_owned(),
            provider_id: "anthropic".to_owned(),
            model_id: "claude-test".to_owned(),
            thinking_level: ThinkingLevel::Off,
        })
        .await;

    let mut reconnect_a = LoopbackClient::connect(port, &token).await;
    let blocked_reconnect = reconnect_a.press("HOME").await;
    assert_eq!(blocked_reconnect["result"]["isError"], true);
    assert_eq!(
        blocked_reconnect["result"]["content"][0]["text"],
        BRIDGE_BLOCKED
    );
    assert_eq!(runner.commands.lock().unwrap().len(), 1);

    // Now start an authorized CLI B run. Registration alone opens nothing:
    // a client that connects during startup is denied until B's process
    // is confirmed started.
    let mut gen_rx = session.gen_rx.take().expect("generation receiver");
    let live_before: std::collections::HashSet<String> = session.gens.keys().cloned().collect();
    session
        .on_app_command(ClientBody::SendUserMessage {
            session_id: String::new(),
            text: "Authorized CLI B".to_owned(),
            provider_id: "cli-agy".to_owned(),
            model_id: "default".to_owned(),
            thinking_level: ThinkingLevel::Off,
        })
        .await;
    let (cli_b_msg, cli_b_gen) = session
        .gens
        .iter()
        .find(|(id, g)| !live_before.contains(*id) && g.provider_id == "cli-agy")
        .map(|(id, g)| (id.clone(), g.generation_id))
        .expect("CLI B live gen");
    let mut startup_b = LoopbackClient::connect(port, &token).await;
    assert_eq!(
        startup_b.press("MENU").await["result"]["content"][0]["text"],
        BRIDGE_BLOCKED,
        "a pending launch never opens the bridge"
    );
    // Synchronize on the positive start signal for B's own generation.
    pump_gen_events(&mut session, &mut gen_rx, |ev| {
        ev.message_id == cli_b_msg
            && ev.generation_id == cli_b_gen
            && ev.kind == GenEventKind::Started
    })
    .await;

    // B acts: the socket that connected during startup and a fresh one.
    let b_res = startup_b.press("MENU").await;
    assert_eq!(b_res["result"]["isError"], false, "{b_res}");
    let mut client_b = LoopbackClient::connect(port, &token).await;
    let b_fresh = client_b.press("HOME").await;
    assert_eq!(b_fresh["result"]["isError"], false, "{b_fresh}");
    // Old/blocked-window sockets stay blocked.
    assert_eq!(
        client_a.press("HOME").await["result"]["content"][0]["text"],
        BRIDGE_BLOCKED
    );
    assert_eq!(
        reconnect_a.press("HOME").await["result"]["content"][0]["text"],
        BRIDGE_BLOCKED
    );
    assert_eq!(
        early_client.press("HOME").await["result"]["content"][0]["text"],
        BRIDGE_BLOCKED
    );
    assert_eq!(
        runner.commands.lock().unwrap().clone(),
        vec![
            press_key_repeat_command("BACK", 1, None).unwrap(),
            press_key_repeat_command("MENU", 1, None).unwrap(),
            press_key_repeat_command("HOME", 1, None).unwrap(),
        ]
    );

    session.finalize_all_generations_cancelled().await;
    let _ = writer_tx.send(WriterCmd::Shutdown);
    let _ = writer_handle.join();
}

/// Feed generation events to the session, in order, until `done` accepts
/// one (that event is fed too). Every wait is bounded.
async fn pump_gen_events(
    session: &mut Session,
    gen_rx: &mut mpsc::UnboundedReceiver<GenEvent>,
    mut done: impl FnMut(&GenEvent) -> bool,
) {
    loop {
        let ev = tokio::time::timeout(std::time::Duration::from_secs(10), gen_rx.recv())
            .await
            .expect("a generation event arrives in time")
            .expect("the generation channel is open");
        let last = done(&ev);
        session.on_gen_event(ev).await;
        if last {
            return;
        }
    }
}

/// Feed events until `matches` accepts one, and return that event
/// **unfed**, so a test decides what happens before the session sees it.
async fn next_gen_event(
    session: &mut Session,
    gen_rx: &mut mpsc::UnboundedReceiver<GenEvent>,
    matches: impl Fn(&GenEvent) -> bool,
) -> GenEvent {
    loop {
        let ev = tokio::time::timeout(std::time::Duration::from_secs(10), gen_rx.recv())
            .await
            .expect("a generation event arrives in time")
            .expect("the generation channel is open");
        if matches(&ev) {
            return ev;
        }
        session.on_gen_event(ev).await;
    }
}

/// A real session with a ready `agy` harness, the loopback bridge and a
/// recording runner. CLI children are `sleep` processes.
struct CliRig {
    session: Session,
    pilot: Arc<crate::pilot::PilotService>,
    runner: Arc<SessionRunner>,
    port: u16,
    token: String,
    gen_rx: mpsc::UnboundedReceiver<GenEvent>,
    dir: tempfile::TempDir,
    _outbound: mpsc::Receiver<Vec<u8>>,
    shutdown: Option<Box<dyn FnOnce()>>,
}

impl CliRig {
    async fn new() -> Self {
        use mesa_core::SqliteStore;
        use mesa_proto::HarnessState;

        use crate::own_tasks::DeskPort;
        use crate::pilot::bridge::start_pilot_bridge;
        use crate::pilot::rish::DEFAULT_APP_ID;
        use crate::pilot::PilotService;
        use crate::writer::{spawn_writer, WriterCmd};

        let dir = tempfile::tempdir().expect("tempdir");
        let db_path = dir.path().join("mesa.db");
        let store = SqliteStore::open(&db_path).expect("sqlite open");
        let (writer_tx, writer_handle) = spawn_writer(store, db_path).expect("spawn writer");
        let runner = Arc::new(SessionRunner {
            commands: std::sync::Mutex::new(Vec::new()),
        });
        let pilot = Arc::new(PilotService::with_runner(
            dir.path(),
            DEFAULT_APP_ID,
            runner.clone(),
        ));
        let shared = Arc::new(Shared::with_pilot(
            Arc::new(RecordingTransport::new()),
            dir.path().to_path_buf(),
            Arc::clone(&pilot),
        ));
        shared.set_launcher(ShellLauncher::Direct {
            program: std::path::PathBuf::from("/bin/sh"),
            args: vec!["-c".to_owned(), "sleep 30".to_owned()],
        });
        let (outbound_tx, outbound) = mpsc::channel(4096);
        let mut session = Session::new(shared, writer_tx.clone(), outbound_tx);
        session.harnesses[0].installed = true;
        session.harnesses[0].state = HarnessState::Ready;
        session
            .on_app_command(ClientBody::ToggleMcpServer {
                id: "builtin-mesa-pilot".to_owned(),
                enabled: true,
            })
            .await;
        let port = start_pilot_bridge(Arc::clone(&pilot), DeskPort::new().0, None)
            .await
            .expect("bridge port");
        let token = pilot.bridge_token();
        let gen_rx = session.gen_rx.take().expect("generation receiver");
        let shutdown: Box<dyn FnOnce()> = Box::new(move || {
            let _ = writer_tx.send(WriterCmd::Shutdown);
            let _ = writer_handle.join();
        });
        Self {
            session,
            pilot,
            runner,
            port,
            token,
            gen_rx,
            dir,
            _outbound: outbound,
            shutdown: Some(shutdown),
        }
    }

    /// Send one explicit CLI request through the real command handler and
    /// return the new live run's `(message id, generation id, session id)`.
    async fn start_cli(&mut self, text: &str) -> (String, u64, String) {
        let before: std::collections::HashSet<String> = self.session.gens.keys().cloned().collect();
        self.session
            .on_app_command(ClientBody::SendUserMessage {
                session_id: String::new(),
                text: text.to_owned(),
                provider_id: "cli-agy".to_owned(),
                model_id: "default".to_owned(),
                thinking_level: mesa_proto::ThinkingLevel::Off,
            })
            .await;
        self.session
            .gens
            .iter()
            .find(|(id, gen)| !before.contains(*id) && gen.provider_id == "cli-agy")
            .map(|(id, gen)| (id.clone(), gen.generation_id, gen.session_id.clone()))
            .expect("the CLI run is live")
    }

    /// Run CLI A, act once through its socket, Stop, and retire A. The
    /// bridge ends blocked with no unretired stopped run; A's old socket
    /// is returned (and stays blocked).
    async fn stop_and_retire_cli_a(&mut self) -> LoopbackClient {
        use crate::pilot::stop::BRIDGE_BLOCKED;

        let (a_id, a_gen, _) = self.start_cli("Start CLI A").await;
        pump_gen_events(&mut self.session, &mut self.gen_rx, |ev| {
            ev.message_id == a_id && ev.generation_id == a_gen && ev.kind == GenEventKind::Started
        })
        .await;
        let mut client_a = LoopbackClient::connect(self.port, &self.token).await;
        let first = client_a.press("BACK").await;
        assert_eq!(first["result"]["isError"], false, "{first}");
        self.session.on_app_command(ClientBody::StopPilot).await;
        assert!(self.session.gens[&a_id].token.is_cancelled());
        self.session
            .finalize_gen(&a_id, MessageStatus::Cancelled, None)
            .await;
        let blocked = client_a.press("HOME").await;
        assert_eq!(blocked["result"]["content"][0]["text"], BRIDGE_BLOCKED);
        client_a
    }

    fn commands(&self) -> Vec<String> {
        self.runner.commands.lock().unwrap().clone()
    }

    async fn finish(mut self) {
        self.session.finalize_all_generations_cancelled().await;
        if let Some(shutdown) = self.shutdown.take() {
            shutdown();
        }
    }
}

async fn assert_loopback_blocked(client: &mut LoopbackClient) {
    let blocked = client.press("HOME").await;
    assert_eq!(blocked["result"]["isError"], true, "{blocked}");
    assert_eq!(
        blocked["result"]["content"][0]["text"],
        crate::pilot::stop::BRIDGE_BLOCKED
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cli_that_fails_to_spawn_keeps_the_bridge_blocked_through_pause_and_cleanup() {
    use crate::harness::spawn_gate::SpawnGate;
    use crate::pilot::input::press_key_repeat_command;

    let mut rig = CliRig::new().await;
    let mut client_a = rig.stop_and_retire_cli_a().await;
    assert_eq!(
        rig.commands(),
        vec![press_key_repeat_command("BACK", 1, None).unwrap()]
    );

    // B passes the install and launcher checks, then its executable turns
    // out to be missing at the real spawn. The launch pauses just before.
    let missing = rig.dir.path().join("missing-cli-shell");
    let gate = SpawnGate::install(&missing);
    rig.session.shared.set_launcher(ShellLauncher::Direct {
        program: missing,
        args: Vec::new(),
    });
    let (b_id, b_gen, _) = rig.start_cli("Explicit CLI B").await;
    tokio::time::timeout(std::time::Duration::from_secs(5), gate.reached())
        .await
        .expect("B reached the pause right before its spawn");

    // A fresh connection during the pause is denied; init and listing work.
    let mut during = LoopbackClient::connect(rig.port, &rig.token).await;
    assert_loopback_blocked(&mut during).await;
    let listed = during.rpc("tools/list", serde_json::json!({})).await;
    assert!(!listed["result"]["tools"].as_array().unwrap().is_empty());

    // Release the real spawn: it fails, and the session cleans B up.
    gate.release();
    let mut saw_started = false;
    let mut failure = None;
    pump_gen_events(&mut rig.session, &mut rig.gen_rx, |ev| {
        if ev.message_id != b_id || ev.generation_id != b_gen {
            return false;
        }
        match &ev.kind {
            GenEventKind::Started => {
                saw_started = true;
                false
            }
            GenEventKind::Finished { status, error_text } => {
                failure = Some((*status, error_text.clone()));
                true
            }
            _ => false,
        }
    })
    .await;
    assert!(!saw_started, "a failed spawn never reports a start");
    let (status, error_text) = failure.expect("B finished");
    assert_eq!(status, MessageStatus::Error);
    assert!(
        error_text.unwrap_or_default().contains("CLI start failed"),
        "the real spawn failure is reported"
    );
    assert!(!rig.session.gens.contains_key(&b_id), "B was finalized");

    // After cleanup another fresh connection is still denied, and so are
    // the earlier ones. No new runner command ever ran.
    let mut after = LoopbackClient::connect(rig.port, &rig.token).await;
    assert_loopback_blocked(&mut after).await;
    assert_loopback_blocked(&mut during).await;
    assert_loopback_blocked(&mut client_a).await;
    assert!(!rig.pilot.is_stoppable());
    assert_eq!(
        rig.commands(),
        vec![press_key_repeat_command("BACK", 1, None).unwrap()]
    );
    rig.finish().await;
}

/// Feed every generation event that is already queued, without waiting.
/// Returns whether one of them was a start signal for `(id, generation)`.
async fn feed_queued_events(
    session: &mut Session,
    gen_rx: &mut mpsc::UnboundedReceiver<GenEvent>,
    id: &str,
    generation: u64,
) -> bool {
    let mut saw_started = false;
    while let Ok(ev) = gen_rx.try_recv() {
        let is_start = ev.message_id == id
            && ev.generation_id == generation
            && ev.kind == GenEventKind::Started;
        saw_started |= is_start;
        session.on_gen_event(ev).await;
    }
    saw_started
}

/// Feed every generation event that arrives within `window`, in order.
/// Returns whether one of them was a start signal for `(id, generation)`.
/// The window is a bound, not a pause the test depends on: it only gives a
/// wrongly reported start time to show up.
async fn feed_events_for(
    session: &mut Session,
    gen_rx: &mut mpsc::UnboundedReceiver<GenEvent>,
    window: std::time::Duration,
    id: &str,
    generation: u64,
) -> bool {
    let deadline = tokio::time::Instant::now() + window;
    let mut saw_started = false;
    while let Ok(Some(ev)) = tokio::time::timeout_at(deadline, gen_rx.recv()).await {
        saw_started |= ev.message_id == id
            && ev.generation_id == generation
            && ev.kind == GenEventKind::Started;
        session.on_gen_event(ev).await;
    }
    saw_started
}

/// Run an explicit CLI B whose guest program cannot start, through its
/// normal finalization, and assert nothing ever opened.
async fn guest_that_never_starts_keeps_the_bridge_blocked(
    cli: crate::harness::fake_guest::GuestCli,
    expected_error: &str,
) {
    use crate::harness::fake_guest::FakeGuest;
    use crate::pilot::input::press_key_repeat_command;

    let mut rig = CliRig::new().await;
    let mut client_a = rig.stop_and_retire_cli_a().await;

    // B passes the provider check and its outer launcher spawns fine, but
    // the guest program cannot execute.
    let guest = FakeGuest::new(rig.dir.path(), cli);
    rig.session.shared.set_launcher(guest.launcher.clone());
    let (b_id, b_gen, _) = rig.start_cli("Explicit CLI B").await;
    guest.outer_spawned().await;

    // The outer spawn alone authorizes nothing: after the available
    // session events a new client still cannot act, but may initialize
    // and list tools.
    let mut saw_started = feed_queued_events(&mut rig.session, &mut rig.gen_rx, &b_id, b_gen).await;
    let mut during = LoopbackClient::connect(rig.port, &rig.token).await;
    assert_loopback_blocked(&mut during).await;
    let listed = during.rpc("tools/list", serde_json::json!({})).await;
    assert!(!listed["result"]["tools"].as_array().unwrap().is_empty());

    // The guest fails and the session finalizes B normally. Every event
    // of B is observed up to and including its finalization.
    guest.run_guest();
    let mut failure = None;
    pump_gen_events(&mut rig.session, &mut rig.gen_rx, |ev| {
        if ev.message_id != b_id || ev.generation_id != b_gen {
            return false;
        }
        match &ev.kind {
            GenEventKind::Started => {
                saw_started = true;
                false
            }
            GenEventKind::Finished { status, error_text } => {
                failure = Some((*status, error_text.clone()));
                true
            }
            _ => false,
        }
    })
    .await;
    assert!(
        !saw_started,
        "a guest program that cannot start never reports a start"
    );
    let (status, error_text) = failure.expect("B finished");
    assert_eq!(status, MessageStatus::Error);
    let error_text = error_text.unwrap_or_default();
    assert!(
        error_text.contains(expected_error),
        "the launch error is visible: {error_text}"
    );
    assert!(!rig.session.gens.contains_key(&b_id), "B was finalized");

    // The original block holds for every socket, old, startup and new, and
    // the fake service never received another command. Initialization and
    // listing stay available.
    let mut after = LoopbackClient::connect(rig.port, &rig.token).await;
    assert_loopback_blocked(&mut after).await;
    assert_loopback_blocked(&mut during).await;
    assert_loopback_blocked(&mut client_a).await;
    let listed = after.rpc("tools/list", serde_json::json!({})).await;
    assert!(!listed["result"]["tools"].as_array().unwrap().is_empty());
    assert!(!rig.pilot.is_stoppable());
    assert_eq!(
        rig.commands(),
        vec![press_key_repeat_command("BACK", 1, None).unwrap()]
    );
    rig.finish().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cli_whose_guest_program_fails_after_its_launcher_spawned_never_reopens_the_bridge() {
    use crate::harness::fake_guest::GuestCli;

    // The guest has no `agy` at all: lookup fails.
    guest_that_never_starts_keeps_the_bridge_blocked(GuestCli::Missing, "command not found").await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cli_that_resolves_in_the_guest_but_cannot_execute_never_reopens_the_bridge() {
    use crate::harness::fake_guest::GuestCli;

    // Lookup succeeds (an executable `agy` is on the guest PATH) but its
    // interpreter line names a file that does not exist, so executing it
    // fails after the launcher spawned and the program resolved.
    guest_that_never_starts_keeps_the_bridge_blocked(
        GuestCli::BadInterpreter,
        "agy did not start inside the guest",
    )
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn guest_cli_that_runs_reopens_the_bridge_without_a_second_message() {
    use crate::harness::fake_guest::{FakeGuest, GuestCli};
    use crate::pilot::input::press_key_repeat_command;

    let mut rig = CliRig::new().await;
    let mut client_a = rig.stop_and_retire_cli_a().await;

    let guest = FakeGuest::new(rig.dir.path(), GuestCli::InitRecord);
    rig.session.shared.set_launcher(guest.launcher.clone());
    let (b_id, b_gen, _) = rig.start_cli("Explicit CLI B").await;
    guest.outer_spawned().await;

    // A socket that connects while the guest is still starting is denied.
    let started_early = feed_queued_events(&mut rig.session, &mut rig.gen_rx, &b_id, b_gen).await;
    assert!(!started_early, "the launcher spawning is not a start");
    let mut startup = LoopbackClient::connect(rig.port, &rig.token).await;
    assert_loopback_blocked(&mut startup).await;

    // The guest reaches its CLI and the CLI prints its own initialization
    // record: that evidence, and nothing else, reopens it.
    guest.run_guest();
    pump_gen_events(&mut rig.session, &mut rig.gen_rx, |ev| {
        ev.message_id == b_id && ev.generation_id == b_gen && ev.kind == GenEventKind::Started
    })
    .await;
    // Initialize, list tools and perform the first permitted action, all
    // on the same sockets and without a second user message.
    let listed = startup.rpc("tools/list", serde_json::json!({})).await;
    assert!(!listed["result"]["tools"].as_array().unwrap().is_empty());
    let acted = startup.press("MENU").await;
    assert_eq!(acted["result"]["isError"], false, "{acted}");
    let mut fresh = LoopbackClient::connect(rig.port, &rig.token).await;
    let fresh_res = fresh.press("HOME").await;
    assert_eq!(fresh_res["result"]["isError"], false, "{fresh_res}");
    assert_loopback_blocked(&mut client_a).await;
    assert_eq!(
        rig.commands(),
        vec![
            press_key_repeat_command("BACK", 1, None).unwrap(),
            press_key_repeat_command("MENU", 1, None).unwrap(),
            press_key_repeat_command("HOME", 1, None).unwrap(),
        ]
    );
    rig.finish().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn guest_cli_whose_mcp_child_presents_the_launch_token_reopens_the_bridge() {
    use crate::harness::fake_guest::{FakeGuest, GuestCli};
    use crate::pilot::input::press_key_repeat_command;

    let mut rig = CliRig::new().await;
    let mut client_a = rig.stop_and_retire_cli_a().await;

    // The guest CLI prints nothing: its only evidence is the real MCP shim
    // it starts as a child, which presents the token it inherited.
    let guest = FakeGuest::new(
        rig.dir.path(),
        GuestCli::ShimAck {
            port: rig.port,
            token: rig.pilot.bridge_token().to_owned(),
        },
    );
    rig.session.shared.set_launcher(guest.launcher.clone());
    let (b_id, b_gen, _) = rig.start_cli("Explicit CLI B").await;
    guest.outer_spawned().await;
    let mut startup = LoopbackClient::connect(rig.port, &rig.token).await;
    assert_loopback_blocked(&mut startup).await;

    guest.run_guest();
    pump_gen_events(&mut rig.session, &mut rig.gen_rx, |ev| {
        ev.message_id == b_id && ev.generation_id == b_gen && ev.kind == GenEventKind::Started
    })
    .await;
    let acted = startup.press("MENU").await;
    assert_eq!(acted["result"]["isError"], false, "{acted}");
    let mut fresh = LoopbackClient::connect(rig.port, &rig.token).await;
    assert_eq!(fresh.press("HOME").await["result"]["isError"], false);
    assert_loopback_blocked(&mut client_a).await;
    assert_eq!(
        rig.commands(),
        vec![
            press_key_repeat_command("BACK", 1, None).unwrap(),
            press_key_repeat_command("MENU", 1, None).unwrap(),
            press_key_repeat_command("HOME", 1, None).unwrap(),
        ]
    );
    rig.finish().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn running_guest_cli_without_evidence_is_never_opened_by_generic_connections() {
    use crate::harness::fake_guest::{FakeGuest, GuestCli};
    use crate::pilot::input::press_key_repeat_command;

    let mut rig = CliRig::new().await;
    let mut client_a = rig.stop_and_retire_cli_a().await;

    // The CLI really runs but produces no evidence of it. Connections,
    // initialization, listing, tool requests and a forged or misplaced
    // acknowledgement are all generic: none of them can own the run.
    let guest = FakeGuest::new(rig.dir.path(), GuestCli::Silent);
    rig.session.shared.set_launcher(guest.launcher.clone());
    let (b_id, b_gen, _) = rig.start_cli("Explicit CLI B").await;
    guest.outer_spawned().await;
    guest.run_guest();

    let mut generic = LoopbackClient::connect(rig.port, &rig.token).await;
    let listed = generic.rpc("tools/list", serde_json::json!({})).await;
    assert!(!listed["result"]["tools"].as_array().unwrap().is_empty());
    assert_loopback_blocked(&mut generic).await;
    // A first line that carries only a launch-ack, with no bridge auth, is
    // rejected outright: the socket is closed instead of being served.
    let mut forger = LoopbackClient::connect_raw(rig.port).await;
    forger
        .send_raw("{\"mesa_launch_ack\":\"00000000000000000000000000000000\"}")
        .await;
    assert!(
        forger.read_reply().await.is_none(),
        "unauth socket is closed"
    );

    // A forged acknowledgement *with* valid auth still cannot own the run.
    let mut authed_forger = LoopbackClient::connect_authed(rig.port, &rig.token).await;
    authed_forger
        .send_raw("{\"mesa_launch_ack\":\"00000000000000000000000000000000\"}")
        .await;
    let init = authed_forger.rpc("initialize", serde_json::json!({})).await;
    assert_eq!(init["result"]["serverInfo"]["name"], "mesa-pilot");
    assert_loopback_blocked(&mut authed_forger).await;

    let saw_started = feed_events_for(
        &mut rig.session,
        &mut rig.gen_rx,
        std::time::Duration::from_millis(400),
        &b_id,
        b_gen,
    )
    .await;
    assert!(!saw_started, "no evidence, no start");
    let mut fresh = LoopbackClient::connect(rig.port, &rig.token).await;
    assert_loopback_blocked(&mut fresh).await;
    assert_loopback_blocked(&mut generic).await;
    assert_loopback_blocked(&mut client_a).await;
    assert_eq!(
        rig.commands(),
        vec![press_key_repeat_command("BACK", 1, None).unwrap()]
    );
    rig.finish().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn start_evidence_arriving_after_stop_never_reopens_the_bridge() {
    use crate::harness::fake_guest::{FakeGuest, GuestCli};
    use crate::pilot::input::press_key_repeat_command;

    let mut rig = CliRig::new().await;
    let mut client_a = rig.stop_and_retire_cli_a().await;

    // B's CLI runs but withholds its initialization record. The user
    // stops Pilot first; the success signal arrives afterwards.
    let guest = FakeGuest::new(rig.dir.path(), GuestCli::Withheld);
    rig.session.shared.set_launcher(guest.launcher.clone());
    let (b_id, b_gen, _) = rig.start_cli("Explicit CLI B").await;
    guest.outer_spawned().await;
    guest.run_guest();
    rig.session.on_app_command(ClientBody::StopPilot).await;

    guest.release_evidence();
    let saw_started = feed_events_for(
        &mut rig.session,
        &mut rig.gen_rx,
        std::time::Duration::from_millis(600),
        &b_id,
        b_gen,
    )
    .await;
    assert!(saw_started, "the late success signal did arrive");

    // It changed nothing: the permission it would have used was revoked.
    let mut fresh = LoopbackClient::connect(rig.port, &rig.token).await;
    assert_loopback_blocked(&mut fresh).await;
    assert_loopback_blocked(&mut client_a).await;
    assert_eq!(
        rig.commands(),
        vec![press_key_repeat_command("BACK", 1, None).unwrap()]
    );
    rig.finish().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn first_attempt_failing_before_authorization_then_automatic_retry_authorizes_once() {
    use crate::harness::fake_guest::{FakeGuest, GuestCli};
    use crate::pilot::input::press_key_repeat_command;

    let mut rig = CliRig::new().await;
    let mut client_a = rig.stop_and_retire_cli_a().await;

    // Attempt 1 dies of a transient network error before it produced any
    // evidence; the run retries automatically and attempt 2 does.
    let guest = FakeGuest::new(rig.dir.path(), GuestCli::FlakyThenInitRecord);
    rig.session.shared.set_launcher(guest.launcher.clone());
    let (b_id, b_gen, _) = rig.start_cli("Explicit CLI B").await;
    guest.outer_spawned().await;
    // A socket accepted during attempt 1's startup belongs to the attempt
    // that is about to fail.
    let mut attempt_one = LoopbackClient::connect(rig.port, &rig.token).await;
    assert_loopback_blocked(&mut attempt_one).await;
    guest.run_guest();

    // Nothing authorizes during attempt 1 or the gap before the retry:
    // observe events until the retry's start signal arrives.
    let mut starts = 0;
    let mut finished = false;
    pump_gen_events(&mut rig.session, &mut rig.gen_rx, |ev| {
        if ev.message_id != b_id || ev.generation_id != b_gen {
            return false;
        }
        match &ev.kind {
            GenEventKind::Started => {
                starts += 1;
                true
            }
            GenEventKind::Finished { .. } => {
                finished = true;
                true
            }
            _ => false,
        }
    })
    .await;
    assert!(!finished, "the run was retried, not finished");
    assert_eq!(starts, 1, "exactly one start, from the retry");

    // Evidence of the retry authorizes it: the failed attempt's socket
    // stays dead and a fresh one acts.
    assert_loopback_blocked(&mut attempt_one).await;
    let mut fresh = LoopbackClient::connect(rig.port, &rig.token).await;
    assert_eq!(fresh.press("HOME").await["result"]["isError"], false);
    assert_loopback_blocked(&mut client_a).await;
    assert_eq!(
        rig.commands(),
        vec![
            press_key_repeat_command("BACK", 1, None).unwrap(),
            press_key_repeat_command("HOME", 1, None).unwrap(),
        ]
    );
    rig.finish().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stale_cancelled_or_replaced_cli_start_signals_cannot_reopen_but_a_live_start_does() {
    use crate::pilot::input::press_key_repeat_command;

    let mut rig = CliRig::new().await;
    let mut client_a = rig.stop_and_retire_cli_a().await;

    // C: explicit and eligible, but cancelled before its start signal
    // reaches the session.
    let (c_id, c_gen, c_session) = rig.start_cli("Cancelled before start").await;
    let started_c = next_gen_event(&mut rig.session, &mut rig.gen_rx, |ev| {
        ev.message_id == c_id && ev.generation_id == c_gen && ev.kind == GenEventKind::Started
    })
    .await;
    rig.session.on_cancel_generation(&c_session);
    rig.session.on_gen_event(started_c).await;
    let mut probe_c = LoopbackClient::connect(rig.port, &rig.token).await;
    assert_loopback_blocked(&mut probe_c).await;
    rig.session
        .finalize_gen(&c_id, MessageStatus::Cancelled, None)
        .await;

    // D: replaced by a newer generation before its start signal arrives.
    let (d_id, d_gen, d_session) = rig.start_cli("Replaced before start").await;
    let started_d = next_gen_event(&mut rig.session, &mut rig.gen_rx, |ev| {
        ev.message_id == d_id && ev.generation_id == d_gen && ev.kind == GenEventKind::Started
    })
    .await;
    let replacement = rig
        .session
        .insert_live_gen(&d_id, &d_session, "cli-agy", "default");
    assert_ne!(replacement.generation_id, d_gen);
    rig.session.on_gen_event(started_d).await;
    let mut probe_d = LoopbackClient::connect(rig.port, &rig.token).await;
    assert_loopback_blocked(&mut probe_d).await;
    rig.session
        .finalize_gen(&d_id, MessageStatus::Cancelled, None)
        .await;

    // E: an eligible new CLI. A socket that connects during startup is
    // denied until the positive start signal, then one fresh action works.
    let (e_id, e_gen, _) = rig.start_cli("Eligible CLI E").await;
    let mut startup_e = LoopbackClient::connect(rig.port, &rig.token).await;
    assert_loopback_blocked(&mut startup_e).await;
    pump_gen_events(&mut rig.session, &mut rig.gen_rx, |ev| {
        ev.message_id == e_id && ev.generation_id == e_gen && ev.kind == GenEventKind::Started
    })
    .await;
    let acted = startup_e.press("MENU").await;
    assert_eq!(acted["result"]["isError"], false, "{acted}");
    let mut fresh_e = LoopbackClient::connect(rig.port, &rig.token).await;
    let fresh = fresh_e.press("HOME").await;
    assert_eq!(fresh["result"]["isError"], false, "{fresh}");

    // Every earlier socket stays blocked.
    assert_loopback_blocked(&mut client_a).await;
    assert_loopback_blocked(&mut probe_c).await;
    assert_loopback_blocked(&mut probe_d).await;
    assert_eq!(
        rig.commands(),
        vec![
            press_key_repeat_command("BACK", 1, None).unwrap(),
            press_key_repeat_command("MENU", 1, None).unwrap(),
            press_key_repeat_command("HOME", 1, None).unwrap(),
        ]
    );
    rig.finish().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stop_stays_available_across_model_pause_and_clears_after_stop_or_finalize() {
    use std::sync::Mutex;

    use crate::pilot::input::press_key_repeat_command;
    use crate::pilot::rish::DEFAULT_APP_ID;
    use crate::pilot::stop::STOPPED_BY_USER;
    use crate::pilot::PilotService;

    for use_notification_stop in [false, true] {
        let transport = Arc::new(RecordingTransport::new());
        let dir = tempfile::tempdir().expect("tempdir");
        let runner = Arc::new(SessionRunner {
            commands: Mutex::new(Vec::new()),
        });
        let pilot = Arc::new(PilotService::with_runner(
            dir.path(),
            DEFAULT_APP_ID,
            runner.clone(),
        ));
        let shared = Arc::new(Shared::with_pilot(
            transport.clone(),
            dir.path().to_path_buf(),
            Arc::clone(&pilot),
        ));
        let (writer_tx, writer_rx) = std_mpsc::channel();
        drop(writer_rx);
        let (outbound_tx, mut outbound_rx) = mpsc::channel(64);
        let mut session = Session::new(shared, writer_tx, outbound_tx);

        // Ordinary chat never lights up Pilot Stop.
        let _idle = session.insert_live_gen("msg-idle", "ses-idle", "anthropic", "claude-test");
        session.sync_pilot_status().await;
        session.send_app_snapshot().await;
        let bodies = drain_daemon_bodies(&mut outbound_rx);
        assert_eq!(latest_snapshot_pilot_active(&bodies), Some(false));

        // Request 1 completes its first call (zero live calls while model thinks).
        let gen1 = session.insert_live_gen("msg-1", "ses-1", "anthropic", "claude-test");
        let owner1 = PilotOwner::new("msg-1", gen1.generation_id, gen1.token.clone());
        let call1 = pilot
            .admit(&CallScope::Request(owner1.clone()))
            .expect("first call admitted");
        assert!(pilot
            .run(&call1, &press_key_repeat_command("BACK", 1, None).unwrap())
            .await
            .is_ok());
        drop(call1);
        assert!(!pilot.is_active(), "live call count is zero during pause");

        // UI status and snapshot both keep Stop reachable during the gap.
        session.sync_pilot_status().await;
        session.send_app_snapshot().await;
        let bodies = drain_daemon_bodies(&mut outbound_rx);
        assert_eq!(latest_pilot_active_from_frames(&bodies), Some(true));
        assert_eq!(latest_snapshot_pilot_active(&bodies), Some(true));

        // Trigger Stop (foreground or notification) during the gap.
        if use_notification_stop {
            session.on_pilot_action("stop".to_owned()).await;
        } else {
            session.on_app_command(ClientBody::StopPilot).await;
        }
        assert!(gen1.token.is_cancelled());
        let bodies = drain_daemon_bodies(&mut outbound_rx);
        assert_eq!(latest_pilot_active_from_frames(&bodies), Some(false));
        session.send_app_snapshot().await;
        let bodies = drain_daemon_bodies(&mut outbound_rx);
        assert_eq!(latest_snapshot_pilot_active(&bodies), Some(false));

        // Second dispatch on the stopped request is refused.
        let refused = pilot.admit(&CallScope::Request(owner1));
        assert_eq!(refused.err().as_deref(), Some(STOPPED_BY_USER));
        assert_eq!(runner.commands.lock().unwrap().len(), 1);

        session
            .finalize_gen("msg-1", MessageStatus::Cancelled, None)
            .await;

        // Fresh run works and clears cleanly on normal finalization.
        let gen2 = session.insert_live_gen("msg-2", "ses-1", "anthropic", "claude-test");
        let owner2 = PilotOwner::new("msg-2", gen2.generation_id, gen2.token.clone());
        let call2 = pilot
            .admit(&CallScope::Request(owner2))
            .expect("fresh run acts");
        assert!(pilot
            .run(&call2, &press_key_repeat_command("HOME", 1, None).unwrap())
            .await
            .is_ok());
        drop(call2);
        session.sync_pilot_status().await;
        let bodies = drain_daemon_bodies(&mut outbound_rx);
        assert_eq!(latest_pilot_active_from_frames(&bodies), Some(true));

        session
            .finalize_gen("msg-2", MessageStatus::Complete, None)
            .await;
        let bodies = drain_daemon_bodies(&mut outbound_rx);
        assert_eq!(latest_pilot_active_from_frames(&bodies), Some(false));
        session.send_app_snapshot().await;
        let bodies = drain_daemon_bodies(&mut outbound_rx);
        assert_eq!(latest_snapshot_pilot_active(&bodies), Some(false));
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn two_pilot_chats_stop_conservatively_preserving_text_chat_and_stale_finalizers() {
    let transport = Arc::new(RecordingTransport::new());
    let dir = tempfile::tempdir().expect("tempdir");
    let shared = Arc::new(Shared::new(transport.clone(), dir.path().to_path_buf()));
    let (writer_tx, writer_rx) = std_mpsc::channel();
    drop(writer_rx);
    let (outbound_tx, mut outbound_rx) = mpsc::channel(64);
    let mut session = Session::new(shared, writer_tx, outbound_tx);
    let pilot = session.shared.pilot();

    // Two chats have both used Pilot; a third chat is plain text.
    let chat1 = session.insert_live_gen("msg-1", "ses-1", "anthropic", "claude-test");
    let chat2 = session.insert_live_gen("msg-2", "ses-2", "anthropic", "claude-test");
    let text_chat = session.insert_live_gen("msg-text", "ses-3", "anthropic", "claude-test");

    let owner1 = PilotOwner::new("msg-1", chat1.generation_id, chat1.token.clone());
    let owner2 = PilotOwner::new("msg-2", chat2.generation_id, chat2.token.clone());
    drop(
        pilot
            .admit(&CallScope::Request(owner1))
            .expect("chat1 pilot"),
    );
    drop(
        pilot
            .admit(&CallScope::Request(owner2))
            .expect("chat2 pilot"),
    );

    // Global Stop cancels both Pilot-using runs conservatively and preserves plain text.
    session.on_app_command(ClientBody::StopPilot).await;
    assert!(chat1.token.is_cancelled());
    assert!(chat2.token.is_cancelled());
    assert!(!text_chat.token.is_cancelled());

    // Start a newer Pilot run (`msg-new`) BEFORE the stopped older runs finalize:
    // stale finalizers for `msg-1` / `msg-2` must NOT clear `msg-new`'s controls.
    let newer = session.insert_live_gen("msg-new", "ses-1", "anthropic", "claude-test");
    let owner_new = PilotOwner::new("msg-new", newer.generation_id, newer.token.clone());
    drop(
        pilot
            .admit(&CallScope::Request(owner_new))
            .expect("newer pilot"),
    );
    session.sync_pilot_status().await;
    let _ = drain_daemon_bodies(&mut outbound_rx);
    let clears_before = pilot_clears(&transport);

    session
        .finalize_gen("msg-1", MessageStatus::Cancelled, None)
        .await;
    session
        .finalize_gen("msg-2", MessageStatus::Cancelled, None)
        .await;
    assert_eq!(
        pilot_clears(&transport),
        clears_before,
        "stale finalizers must not send pilot_clear while a newer Pilot run is active"
    );
    session.send_app_snapshot().await;
    let bodies = drain_daemon_bodies(&mut outbound_rx);
    assert_eq!(latest_snapshot_pilot_active(&bodies), Some(true));

    session
        .finalize_gen("msg-new", MessageStatus::Complete, None)
        .await;
    assert_eq!(pilot_clears(&transport), clears_before + 1);
    session.send_app_snapshot().await;
    let bodies = drain_daemon_bodies(&mut outbound_rx);
    assert_eq!(latest_snapshot_pilot_active(&bodies), Some(false));
}

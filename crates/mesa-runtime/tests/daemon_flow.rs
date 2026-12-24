//! Host-only end-to-end checks of the daemon, actor and epoch fencing.

use std::path::PathBuf;
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use mesa_daemon::{global, MesaDaemon, RecordingTransport, Transport};
use mesa_proto::{
    decode_daemon_frame, encode_client_frame, ClientBody, ClientFrame, DaemonBody, ThinkingLevel,
};

fn wait_for(condition: impl Fn() -> bool, timeout: Duration) -> bool {
    let started = Instant::now();
    while started.elapsed() < timeout {
        if condition() {
            return true;
        }
        thread::sleep(Duration::from_millis(10));
    }
    condition()
}

fn send(daemon: &MesaDaemon, epoch: u64, seq: u64, body: ClientBody) {
    let frame = ClientFrame {
        client_epoch: epoch,
        seq,
        body,
    };
    let bytes = encode_client_frame(&frame).unwrap();
    assert!(daemon.on_message(bytes));
}

fn bodies(transport: &RecordingTransport) -> Vec<DaemonBody> {
    transport
        .frames()
        .iter()
        .filter_map(|bytes| decode_daemon_frame(bytes).ok().map(|frame| frame.body))
        .collect()
}

/// Whether the page was told of a chat with this name.
fn has_chat(transport: &RecordingTransport, title: &str) -> bool {
    let is_it = |chat: &mesa_proto::SessionSummary| chat.title == title;
    bodies(transport).iter().any(|body| match body {
        DaemonBody::AppSnapshot(app) => app.sessions.iter().any(is_it),
        DaemonBody::AppPatch(mesa_proto::AppPatch::ActiveSession { session, .. }) => {
            session.as_ref().is_some_and(is_it)
        }
        _ => false,
    })
}

fn db(name: &str) -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(name);
    (dir, path)
}

#[test]
fn attach_bumps_epoch_and_replays_snapshot() {
    let transport = Arc::new(RecordingTransport::new());
    let (_dir, path) = db("attach.sqlite3");
    let daemon = MesaDaemon::start(&path, transport.clone()).unwrap();
    assert_eq!(daemon.epoch(), 0);
    assert_eq!(daemon.attach_client(), 1);
    assert_eq!(daemon.epoch(), 1);
    assert!(wait_for(
        || bodies(&transport)
            .iter()
            .any(|body| matches!(body, DaemonBody::AppSnapshot(_))),
        Duration::from_secs(3),
    ));
    daemon.shutdown();
}

#[test]
fn stale_epoch_frames_are_dropped_but_current_frames_flow() {
    let transport = Arc::new(RecordingTransport::new());
    let (_dir, path) = db("epoch.sqlite3");
    let daemon = MesaDaemon::start(&path, transport.clone()).unwrap();
    let epoch = daemon.attach_client();

    let chat = |title: &str| ClientBody::CreateSession {
        title: title.to_owned(),
        provider_id: String::new(),
        model_id: String::new(),
        thinking_level: ThinkingLevel::Off,
    };
    send(&daemon, 0, 1, chat("From before"));
    send(&daemon, epoch, 2, chat("From now"));
    assert!(wait_for(
        || has_chat(&transport, "From now"),
        Duration::from_secs(3),
    ));
    assert!(!has_chat(&transport, "From before"));
    daemon.shutdown();
}

#[test]
fn global_holder_is_idempotent_and_stop_clears_it() {
    let (_dir, path) = db("global.sqlite3");
    let transport: Arc<dyn Transport> = Arc::new(RecordingTransport::new());
    assert!(global::start(&path, transport.clone()).unwrap());
    assert!(!global::start(&path, transport.clone()).unwrap());
    assert!(global::current().is_some());
    global::stop();
    assert!(global::current().is_none());
}

//! Host-only end-to-end checks of the daemon, actor and epoch fencing.

use std::path::PathBuf;
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use mesa_daemon::config::PTY_CREDIT_WINDOW;
use mesa_daemon::{global, MesaDaemon, RecordingTransport, Transport};
use mesa_proto::{
    decode_daemon_frame, encode_client_frame, AckCredits, ClientBody, ClientFrame, DaemonBody,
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

fn pty_bytes(transport: &RecordingTransport) -> usize {
    bodies(transport)
        .iter()
        .filter_map(|body| match body {
            DaemonBody::PtyChunk(chunk) => Some(chunk.data.len()),
            _ => None,
        })
        .sum()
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
            .any(|body| matches!(body, DaemonBody::StateSnapshot(_))),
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

    send(
        &daemon,
        0,
        1,
        ClientBody::StartChatFlood {
            tokens_per_sec: 1000,
            max_tokens: 1000,
        },
    );
    thread::sleep(Duration::from_millis(300));
    assert!(!bodies(&transport)
        .iter()
        .any(|body| matches!(body, DaemonBody::ChatDeltaBatch(_))));

    send(
        &daemon,
        epoch,
        2,
        ClientBody::StartChatFlood {
            tokens_per_sec: 1000,
            max_tokens: 1000,
        },
    );
    assert!(wait_for(
        || bodies(&transport)
            .iter()
            .any(|body| matches!(body, DaemonBody::ChatDeltaBatch(_))),
        Duration::from_secs(3),
    ));
    daemon.shutdown();
}

#[test]
fn pty_credits_pause_and_resume_the_stream() {
    let transport = Arc::new(RecordingTransport::new());
    let (_dir, path) = db("pty.sqlite3");
    let daemon = MesaDaemon::start(&path, transport.clone()).unwrap();
    let epoch = daemon.attach_client();
    send(
        &daemon,
        epoch,
        1,
        ClientBody::StartPtyFlood { stream_id: 7 },
    );

    assert!(wait_for(
        || bodies(&transport).iter().any(|body| matches!(
            body,
            DaemonBody::StatsTick(tick) if tick.pty_pause_count > 0
        )),
        Duration::from_secs(4),
    ));
    let before = pty_bytes(&transport);
    assert!(before > 0);
    assert!(before <= PTY_CREDIT_WINDOW as usize);

    send(
        &daemon,
        epoch,
        2,
        ClientBody::AckCredits(AckCredits {
            stream_id: 7,
            bytes: PTY_CREDIT_WINDOW,
        }),
    );
    assert!(wait_for(
        || pty_bytes(&transport) > before,
        Duration::from_secs(3),
    ));
    assert!(pty_bytes(&transport) <= 2 * PTY_CREDIT_WINDOW as usize);
    daemon.shutdown();
}

#[test]
fn synthetic_crash_reaches_the_transport() {
    let transport = Arc::new(RecordingTransport::new());
    let (_dir, path) = db("crash.sqlite3");
    let daemon = MesaDaemon::start(&path, transport.clone()).unwrap();
    let epoch = daemon.attach_client();
    send(&daemon, epoch, 1, ClientBody::TriggerSyntheticCrash);
    assert!(wait_for(
        || transport.crash_requests() == 1,
        Duration::from_secs(3),
    ));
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

//! Host-only end-to-end checks of a real shell over the daemon's PTY lane.

#![cfg(target_os = "linux")]

use std::path::PathBuf;
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use mesa_daemon::shell::ShellLauncher;
use mesa_daemon::{MesaDaemon, RecordingTransport};
use mesa_proto::{
    decode_daemon_frame, encode_client_frame, lane, ClientBody, ClientFrame, DaemonBody, ProcHealth,
    SHELL_STREAM_ID,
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

fn db(name: &str) -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(name);
    (dir, path)
}

fn bodies(transport: &RecordingTransport) -> Vec<DaemonBody> {
    transport
        .frames()
        .iter()
        .filter_map(|bytes| decode_daemon_frame(bytes).ok().map(|frame| frame.body))
        .collect()
}

fn health_frames(transport: &RecordingTransport) -> Vec<ProcHealth> {
    bodies(transport)
        .into_iter()
        .filter_map(|body| match body {
            DaemonBody::ProcHealth(health) => Some(health),
            _ => None,
        })
        .collect()
}

/// Concatenate only lane-1 frames, exactly as the WebView terminal does.
fn pty_bytes(transport: &RecordingTransport) -> Vec<u8> {
    transport
        .frames()
        .iter()
        .filter(|bytes| bytes.first() == Some(&lane::PTY))
        .filter_map(|bytes| decode_daemon_frame(bytes).ok())
        .filter_map(|frame| match frame.body {
            DaemonBody::PtyChunk(chunk) => Some(chunk.data),
            _ => None,
        })
        .flatten()
        .collect()
}

#[test]
fn shell_echo_and_ordered_teardown() {
    let transport = Arc::new(RecordingTransport::new());
    let (_dir, path) = db("shell_flow.sqlite3");
    let daemon = MesaDaemon::start(&path, transport.clone()).unwrap();
    let epoch = daemon.attach_client();
    assert_eq!(epoch, 1);
    daemon.configure_shell(ShellLauncher::Direct {
        program: PathBuf::from("/bin/sh"),
        args: vec!["-i".to_owned()],
    });

    send(
        &daemon,
        epoch,
        1,
        ClientBody::SpawnShell {
            stream_id: SHELL_STREAM_ID,
            cols: 80,
            rows: 24,
            no_seccomp: true,
        },
    );
    assert!(wait_for(
        || health_frames(&transport)
            .iter()
            .any(|h| h.shell_alive && h.active_sessions == 1),
        Duration::from_secs(3),
    ));

    send(
        &daemon,
        epoch,
        2,
        ClientBody::PtyInput {
            stream_id: SHELL_STREAM_ID,
            data: b"echo mesa-$((6*7))\n".to_vec(),
        },
    );
    assert!(wait_for(
        || String::from_utf8_lossy(&pty_bytes(&transport)).contains("mesa-42"),
        Duration::from_secs(4),
    ));
    assert!(transport.host_events().contains(&(1, 1)));

    send(
        &daemon,
        epoch,
        3,
        ClientBody::KillShell {
            stream_id: SHELL_STREAM_ID,
        },
    );
    assert!(wait_for(
        || health_frames(&transport).iter().any(|h| {
            !h.shell_alive
                && !h.last_teardown.is_empty()
                && h.last_teardown.contains("0 survivors")
        }),
        Duration::from_secs(3),
    ));
    assert_eq!(transport.host_events().last(), Some(&(1, 0)));
    daemon.shutdown();
}

#[test]
fn spawn_without_launcher_reports_unconfigured() {
    let transport = Arc::new(RecordingTransport::new());
    let (_dir, path) = db("no_launcher.sqlite3");
    let daemon = MesaDaemon::start(&path, transport.clone()).unwrap();
    let epoch = daemon.attach_client();

    send(
        &daemon,
        epoch,
        1,
        ClientBody::SpawnShell {
            stream_id: SHELL_STREAM_ID,
            cols: 80,
            rows: 24,
            no_seccomp: false,
        },
    );
    assert!(wait_for(
        || health_frames(&transport).iter().any(|h| {
            !h.shell_ready && h.last_shell_exit == "launcher not configured"
        }),
        Duration::from_secs(3),
    ));
    daemon.shutdown();
}

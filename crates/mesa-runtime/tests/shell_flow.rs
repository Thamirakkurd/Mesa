//! Host-only end-to-end checks of a real shell over the daemon's PTY lane.

#![cfg(target_os = "linux")]

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use mesa_core::{ProcEventKind, SqliteStore, Store};
use mesa_daemon::shell::ShellLauncher;
use mesa_daemon::{HostStatus, MesaDaemon, OsExitReason, RecordingTransport};
use mesa_proto::{
    decode_daemon_frame, encode_client_frame, lane, ClientBody, ClientFrame, DaemonBody,
    ProcHealth, ShellSpawned, SHELL_STREAM_ID,
};

/// Both shell tests share one process and therefore one `/proc` descendant
/// tree; serialise them so a background child of one cannot skew the other.
static SHELL_TEST_LOCK: Mutex<()> = Mutex::new(());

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

/// Health frames from `start` onward; a post-kill check cannot match a stale
/// snapshot captured before the teardown was requested.
fn health_frames_since(transport: &RecordingTransport, start: usize) -> Vec<ProcHealth> {
    transport.frames()[start..]
        .iter()
        .filter_map(|bytes| decode_daemon_frame(bytes).ok().map(|frame| frame.body))
        .filter_map(|body| match body {
            DaemonBody::ProcHealth(health) => Some(health),
            _ => None,
        })
        .collect()
}

fn spawned_events(transport: &RecordingTransport) -> Vec<ShellSpawned> {
    bodies(transport)
        .into_iter()
        .filter_map(|body| match body {
            DaemonBody::ShellSpawned(ev) => Some(ev),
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
    let _guard = SHELL_TEST_LOCK.lock().unwrap();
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
            !h.shell_alive && !h.last_teardown.is_empty() && h.last_teardown.contains("0 survivors")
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
        || health_frames(&transport)
            .iter()
            .any(|h| !h.shell_ready && h.last_shell_exit == "launcher not configured"),
        Duration::from_secs(3),
    ));
    daemon.shutdown();
}

#[test]
fn setup_error_is_surfaced_in_shell_error() {
    let _guard = SHELL_TEST_LOCK.lock().unwrap();
    let transport = Arc::new(RecordingTransport::new());
    let (_dir, path) = db("shell_setup_error.sqlite3");
    let daemon = MesaDaemon::start(&path, transport.clone()).unwrap();
    let epoch = daemon.attach_client();
    daemon.report_shell_setup("rootfs extract error: boom".into());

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
            h.last_shell_exit == "launcher not configured: rootfs extract error: boom"
                && h.shell_setup == "rootfs extract error: boom"
        }),
        Duration::from_secs(3),
    ));
    daemon.shutdown();
}

#[test]
fn preflight_failure_reports_missing_proot() {
    let _guard = SHELL_TEST_LOCK.lock().unwrap();
    let transport = Arc::new(RecordingTransport::new());
    let (_dir, path) = db("shell_preflight.sqlite3");
    let daemon = MesaDaemon::start(&path, transport.clone()).unwrap();
    let epoch = daemon.attach_client();
    let root = tempfile::tempdir().unwrap();
    daemon.configure_shell(ShellLauncher::Proot {
        proot: root.path().join("libproot.so"),
        loader: root.path().join("libproot_loader.so"),
        vroot: None,
        rootfs: root.path().join("rootfs"),
        tmp_dir: root.path().join("proot-tmp"),
    });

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
        || health_frames(&transport)
            .iter()
            .any(|h| { h.last_shell_exit.starts_with("missing libproot.so") && !h.shell_alive }),
        Duration::from_secs(3),
    ));
    daemon.shutdown();
}

#[test]
fn descendant_scan_tracks_background_children_and_clean_teardown() {
    let _guard = SHELL_TEST_LOCK.lock().unwrap();
    let transport = Arc::new(RecordingTransport::new());
    let (_dir, path) = db("shell_descendants.sqlite3");
    let daemon = MesaDaemon::start(&path, transport.clone()).unwrap();
    let epoch = daemon.attach_client();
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
        || health_frames(&transport).iter().any(|h| h.shell_alive),
        Duration::from_secs(3),
    ));

    send(
        &daemon,
        epoch,
        2,
        ClientBody::PtyInput {
            stream_id: SHELL_STREAM_ID,
            data: b"for i in 1 2 3 4 5; do sleep 5 & done\n".to_vec(),
        },
    );
    assert!(wait_for(
        || health_frames(&transport)
            .iter()
            .any(|h| h.descendant_count >= 5 && h.peak_descendants >= 5),
        Duration::from_secs(5),
    ));

    let before_kill = transport.frames().len();
    send(
        &daemon,
        epoch,
        3,
        ClientBody::KillShell {
            stream_id: SHELL_STREAM_ID,
        },
    );
    assert!(wait_for(
        || health_frames_since(&transport, before_kill)
            .iter()
            .any(|h| !h.shell_alive && h.descendant_count == 0 && h.zombie_count == 0),
        Duration::from_secs(5),
    ));
    daemon.shutdown();
}

#[test]
fn os_exit_reason_is_seeded_and_only_newer_reports_are_persisted() {
    let transport = Arc::new(RecordingTransport::new());
    let (_dir, path) = db("os_exit_reason.sqlite3");
    let daemon = MesaDaemon::start(&path, transport.clone()).unwrap();
    daemon.attach_client();

    daemon.record_os_exit_reason(OsExitReason {
        reason: 9,
        status: 0,
        at_ms: 10,
        description: "first kill".to_owned(),
    });
    assert!(wait_for(
        || health_frames(&transport)
            .last()
            .is_some_and(|h| h.last_os_exit_reason == "first kill"),
        Duration::from_secs(3),
    ));

    // An older re-forwarded record updates the HUD but must not be persisted.
    daemon.record_os_exit_reason(OsExitReason {
        reason: 2,
        status: 0,
        at_ms: 5,
        description: "older report".to_owned(),
    });
    assert!(wait_for(
        || health_frames(&transport)
            .last()
            .is_some_and(|h| h.last_os_exit_reason == "older report"),
        Duration::from_secs(3),
    ));
    daemon.shutdown();

    let store = SqliteStore::open(&path).unwrap();
    let events: Vec<_> = store
        .recent_proc_events(16)
        .unwrap()
        .into_iter()
        .filter(|ev| ev.kind == ProcEventKind::OsExitReason)
        .collect();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].at_ms, 10);
    assert_eq!(events[0].code, 9);
    assert_eq!(events[0].detail, "first kill");

    // A cold start seeds the HUD from SQLite and dedupes the same record.
    let transport = Arc::new(RecordingTransport::new());
    let daemon = MesaDaemon::start(&path, transport.clone()).unwrap();
    daemon.attach_client();
    assert!(wait_for(
        || health_frames(&transport)
            .iter()
            .any(|h| h.last_os_exit_reason == "first kill"),
        Duration::from_secs(3),
    ));
    daemon.record_os_exit_reason(OsExitReason {
        reason: 9,
        status: 0,
        at_ms: 10,
        description: "first kill".to_owned(),
    });
    daemon.shutdown();

    let store = SqliteStore::open(&path).unwrap();
    let persisted = store
        .recent_proc_events(16)
        .unwrap()
        .iter()
        .filter(|ev| ev.kind == ProcEventKind::OsExitReason)
        .count();
    assert_eq!(persisted, 1);
}

fn spawn_sh(daemon: &MesaDaemon, epoch: u64, seq: u64) {
    send(
        daemon,
        epoch,
        seq,
        ClientBody::SpawnShell {
            stream_id: SHELL_STREAM_ID,
            cols: 80,
            rows: 24,
            no_seccomp: false,
        },
    );
}

#[test]
fn rapid_shell_restarts_preserve_newest_shell_state() {
    let _guard = SHELL_TEST_LOCK.lock().unwrap();
    let transport = Arc::new(RecordingTransport::new());
    let (_dir, path) = db("rapid_restart.sqlite3");
    let daemon = MesaDaemon::start(&path, transport.clone()).unwrap();
    let epoch = daemon.attach_client();
    daemon.configure_shell(ShellLauncher::Direct {
        program: PathBuf::from("/bin/sh"),
        args: vec!["-i".to_owned()],
    });

    // Spawn the initial shell, then fire 4 rapid back-to-back restarts.
    spawn_sh(&daemon, epoch, 1);
    assert!(wait_for(
        || health_frames(&transport)
            .iter()
            .any(|h| h.shell_alive && h.shell_generation == 1),
        Duration::from_secs(3),
    ));
    for seq in 2..=5u64 {
        spawn_sh(&daemon, epoch, seq);
    }
    assert!(wait_for(
        || health_frames(&transport)
            .iter()
            .any(|h| h.shell_alive && h.shell_generation == 5),
        Duration::from_secs(10),
    ));

    let spawned: Vec<u64> = spawned_events(&transport)
        .into_iter()
        .map(|ev| ev.generation)
        .collect();
    assert_eq!(spawned, vec![1, 2, 3, 4, 5]);
    let final_pid = health_frames(&transport)
        .iter()
        .rev()
        .find(|h| h.shell_generation == 5)
        .expect("gen 5 health")
        .shell_pid;
    assert_ne!(final_pid, 0);

    // Wait across multiple reap ticks; old reapers/EOFs must never clear gen 5.
    thread::sleep(Duration::from_millis(700));
    let after_wait = transport.frames().len();
    daemon.report_host_status(HostStatus {
        ui_foreground: true,
        fgs_active: true,
        battery_exempt: true,
    });
    assert!(wait_for(
        || health_frames_since(&transport, after_wait)
            .last()
            .is_some_and(|h| {
                h.shell_alive
                    && h.active_sessions == 1
                    && h.shell_generation == 5
                    && h.shell_pid == final_pid
                    && h.last_shell_exit.is_empty()
            }),
        Duration::from_secs(3),
    ));

    send(
        &daemon,
        epoch,
        6,
        ClientBody::PtyInput {
            stream_id: SHELL_STREAM_ID,
            data: b"echo restart-survivor-ok\n".to_vec(),
        },
    );
    assert!(wait_for(
        || String::from_utf8_lossy(&pty_bytes(&transport)).contains("restart-survivor-ok"),
        Duration::from_secs(4),
    ));

    let before_kill = transport.frames().len();
    send(
        &daemon,
        epoch,
        7,
        ClientBody::KillShell {
            stream_id: SHELL_STREAM_ID,
        },
    );
    assert!(wait_for(
        || health_frames_since(&transport, before_kill)
            .iter()
            .any(|h| {
                !h.shell_alive
                    && h.shell_generation == 0
                    && h.last_teardown.contains("0 survivors")
                    && h.descendant_count == 0
                    && h.zombie_count == 0
            }),
        Duration::from_secs(5),
    ));
    daemon.shutdown();
}

//! Host-only checks of real PTY echo, input, resize and group teardown.

#![cfg(target_os = "linux")]

use std::io;
use std::path::PathBuf;
use std::thread;
use std::time::{Duration, Instant};

use mesa_daemon::shell::reap::{reap, ExitKind, ExitRecord, ReapMode};
use mesa_daemon::shell::{LaunchOptions, ShellLauncher, ShellSession};

fn options() -> LaunchOptions {
    LaunchOptions {
        no_seccomp: false,
        cols: 80,
        rows: 24,
        workspace: None,
        guest_cwd: None,
        exec: None,
        extra_env: Vec::new(),
    }
}

fn direct(args: &[&str]) -> ShellLauncher {
    ShellLauncher::Direct {
        program: PathBuf::from("/bin/sh"),
        args: args.iter().map(|arg| (*arg).to_owned()).collect(),
    }
}

fn start(args: &[&str]) -> ShellSession {
    ShellSession::start(&direct(args), options()).expect("host shell starts")
}

fn wait_for_exit(pid: i32, timeout: Duration) -> Option<ExitRecord> {
    let started = Instant::now();
    loop {
        if let Some(record) = reap(ReapMode::TrackedOnly, &[pid]).into_iter().next() {
            return Some(record);
        }
        if started.elapsed() >= timeout {
            return None;
        }
        thread::sleep(Duration::from_millis(10));
    }
}

fn group_gone(pgid: i32) -> bool {
    // SAFETY: signal 0 probes group existence without delivering a signal.
    let rc = unsafe { libc::kill(-pgid, 0) };
    rc == -1 && io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH)
}

fn wait_for_group_gone(pgid: i32, timeout: Duration) -> bool {
    let started = Instant::now();
    while started.elapsed() < timeout {
        if group_gone(pgid) {
            return true;
        }
        thread::sleep(Duration::from_millis(10));
    }
    group_gone(pgid)
}

#[test]
fn echo_round_trip_and_exit_status() {
    let mut session = start(&["-c", "printf mesa-$((6*7)); exit 3"]);
    let pid = session.pid;

    let mut bytes = Vec::new();
    while let Some(chunk) = session.output_rx().blocking_recv() {
        bytes.extend_from_slice(&chunk);
    }
    let text = String::from_utf8_lossy(&bytes);
    assert!(text.contains("mesa-42"), "unexpected PTY output: {text}");

    let record = wait_for_exit(pid, Duration::from_secs(2)).expect("shell exit recorded");
    let expected = ExitRecord {
        pid,
        kind: ExitKind::Exited(3),
    };
    assert_eq!(record, expected);
}

#[test]
fn stdin_reaches_the_shell() {
    let mut session = start(&["-i"]);
    assert!(session.write_input(b"echo in-$((2+3))\n".to_vec()));

    let deadline = Instant::now() + Duration::from_secs(3);
    let mut bytes = Vec::new();
    while Instant::now() < deadline {
        while let Ok(chunk) = session.output_rx().try_recv() {
            bytes.extend_from_slice(&chunk);
        }
        if String::from_utf8_lossy(&bytes).contains("in-5") {
            break;
        }
        thread::sleep(Duration::from_millis(10));
    }
    assert!(
        String::from_utf8_lossy(&bytes).contains("in-5"),
        "stdin did not reach the shell"
    );
    let _ = session.terminate(ReapMode::TrackedOnly);
}

#[test]
fn teardown_kills_nested_jobs_and_reaps_the_leader() {
    let session = start(&["-c", "sleep 30 & sleep 30"]);
    let pid = session.pid;
    thread::sleep(Duration::from_millis(50));

    let report = session.terminate(ReapMode::TrackedOnly);
    assert_eq!(report.survivors, 0);
    assert!(report.signalled >= 1);
    assert!(
        report.elapsed_ms < 1500,
        "teardown took {} ms",
        report.elapsed_ms
    );

    assert!(
        wait_for_group_gone(pid, Duration::from_secs(1)),
        "process group {pid} survived teardown"
    );
}

#[test]
fn resize_applies_a_new_window_size() {
    let session = start(&["-i"]);
    assert!(session.resize(100, 30).is_ok());
    let _ = session.terminate(ReapMode::TrackedOnly);
}

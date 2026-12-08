//! Deterministic process-group teardown with staged signals and reaping.

use std::io;
use std::thread;
use std::time::Instant;

use crate::config::{TEARDOWN_POLL, TEARDOWN_STAGE_WAIT};
use crate::procmon::{session_members, ProcScanner};
use crate::shell::reap::{reap, ExitRecord, ReapMode};

/// What a teardown actually sent and observed.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TeardownReport {
    /// Number of stages that delivered at least one signal.
    pub signalled: u32,
    /// Live session members still present after the final `SIGKILL` stage.
    pub survivors: u32,
    pub elapsed_ms: u64,
    pub exits: Vec<ExitRecord>,
}

/// Tear down a session's full process group.
///
/// This blocks for up to `3 * TEARDOWN_STAGE_WAIT` plus scan overhead. Call it
/// from `tokio::task::block_in_place` or from a plain thread, never on the
/// daemon's async worker directly.
pub fn teardown(pid: i32, mode: ReapMode) -> TeardownReport {
    let started = Instant::now();
    let mut report = TeardownReport::default();
    for sig in [libc::SIGHUP, libc::SIGTERM, libc::SIGKILL] {
        let (all, _) = session_snapshot(pid);
        if signal_group(pid, sig, &all) {
            report.signalled += 1;
        }
        if wait_stage(pid, mode, &mut report) {
            break;
        }
    }
    report.survivors = session_snapshot(pid).1.len() as u32;
    report.elapsed_ms = started.elapsed().as_millis() as u64;
    report
}

/// Split a session snapshot into all members and the ones still alive.
///
/// Zombies cannot be signalled and are counted separately by the PPK monitor,
/// so they must not hold a teardown open until the parent gets to reap them.
fn session_snapshot(sid: i32) -> (Vec<u32>, Vec<u32>) {
    let mut scanner = ProcScanner::system();
    let stats = scanner.scan();
    let all = session_members(stats, sid);
    let live = stats
        .iter()
        .filter(|s| s.session == sid && s.state != b'Z')
        .map(|s| s.pid)
        .collect();
    (all, live)
}

fn signal_group(pgid: i32, sig: libc::c_int, members: &[u32]) -> bool {
    // SAFETY: killpg takes scalar arguments and touches no caller memory.
    let mut sent = unsafe { libc::killpg(pgid, sig) } == 0;
    for &member in members {
        // SAFETY: kill takes scalar pid/signal arguments only.
        if unsafe { libc::kill(member as libc::pid_t, sig) } == 0 {
            sent = true;
        }
    }
    sent
}

fn wait_stage(pid: i32, mode: ReapMode, report: &mut TeardownReport) -> bool {
    let deadline = Instant::now() + TEARDOWN_STAGE_WAIT;
    loop {
        let (all, live) = session_snapshot(pid);
        if group_gone(pid, &all, &live) {
            // The leader may have become a zombie between the previous reap and
            // this snapshot; collect it before declaring the stage finished.
            report.exits.extend(reap(mode, &[pid]));
            return true;
        }
        report.exits.extend(reap(mode, &[pid]));
        if Instant::now() >= deadline {
            return false;
        }
        thread::sleep(TEARDOWN_POLL);
    }
}

fn group_gone(pgid: i32, all: &[u32], live: &[u32]) -> bool {
    if !live.is_empty() {
        return false;
    }
    if all.len() != live.len() {
        // Only zombies remain: inert, and reaped by their own parent.
        return true;
    }
    // SAFETY: signal 0 probes existence/permissions and delivers no signal.
    let rc = unsafe { libc::kill(-pgid, 0) };
    rc == -1 && io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH)
}

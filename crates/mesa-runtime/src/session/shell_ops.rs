//! Real shell session handlers and Spike 2 health reporting for the actor.
//!
//! Every teardown here is blocking and runs through `block_in_place` on the
//! daemon's multi-thread runtime, never on an async worker directly.

use std::time::{Duration, Instant};

use mesa_core::{now_ms, ProcEvent, ProcEventKind};
use mesa_proto::{HostAction, SHELL_STREAM_ID};

use super::Session;
use crate::config::{
    HOST_EVENT_REQUEST_BATTERY_EXEMPTION, HOST_EVENT_SESSIONS, SECCOMP_FALLBACK_WINDOW,
};
use crate::shell::launch::prepare_launch;
use crate::shell::reap::{reap, ExitKind, ExitRecord, ReapMode};
use crate::shell::{LaunchOptions, ShellSession};
use crate::writer::WriterCmd;

/// HUD state not derived from a live `/proc` scan.
#[derive(Debug, Default)]
pub(super) struct HealthState {
    pub(super) peak_descendants: u32,
    pub(super) unexpected_sigkills: u32,
    pub(super) last_shell_exit: String,
    pub(super) last_teardown: String,
}

/// Await the next PTY chunk; park forever while no shell is attached.
pub(super) async fn next_shell_output(shell: &mut Option<ShellSession>) -> Option<Vec<u8>> {
    let Some(shell) = shell.as_mut() else {
        return std::future::pending().await;
    };
    shell.output_rx().recv().await
}

impl Session {
    /// Forward one decoded shell chunk into the credit-governed PTY ring.
    pub(super) async fn on_shell_output(&mut self, bytes: Vec<u8>) {
        self.pty.ring.write(&bytes);
        self.drain_pty().await;
    }

    /// Replace any live shell with a new one attached to `stream_id`.
    pub(super) async fn spawn_shell(
        &mut self,
        stream_id: u32,
        cols: u16,
        rows: u16,
        no_seccomp: bool,
    ) {
        let _ = self.stop_shell("restart").await;
        self.pty.running = false;
        self.pty.stream_id = stream_id;
        self.shell_stream_id = stream_id;
        self.shell_cols = cols;
        self.shell_rows = rows;

        let Some(launcher) = self.shared.launcher() else {
            let setup = self.shared.shell_setup();
            self.health.last_shell_exit = if setup.is_empty() {
                "launcher not configured".to_owned()
            } else {
                format!("launcher not configured: {setup}")
            };
            self.emit_health().await;
            return;
        };
        if let Err(reason) = prepare_launch(&launcher) {
            log::error!("shell preflight failed: {reason}");
            self.health.last_shell_exit = reason;
            self.emit_health().await;
            return;
        }
        let options = LaunchOptions {
            no_seccomp,
            cols,
            rows,
        };
        match ShellSession::start(&launcher, options) {
            Ok(shell) => self.on_shell_started(shell).await,
            Err(err) => {
                self.health.last_shell_exit = err.to_string();
                log::error!("shell start failed: {err}");
                self.emit_health().await;
            }
        }
    }

    async fn on_shell_started(&mut self, shell: ShellSession) {
        let pid = shell.pid;
        self.shell = Some(shell);
        self.write_proc_event(ProcEventKind::ShellSpawned, pid as u32, 0, "shell spawned");
        if let Err(err) = self.shared.transport.host_event(HOST_EVENT_SESSIONS, 1) {
            log::error!("session host event failed: {err}");
        }
        self.emit_health().await;
    }

    /// Tear down the full process group and reap it; returns the survivors.
    pub(super) async fn stop_shell(&mut self, reason: &str) -> u32 {
        let Some(shell) = self.shell.take() else {
            return 0;
        };
        let pid = shell.pid;
        let mode = self.reap_mode;
        let report = tokio::task::block_in_place(|| shell.terminate(mode));
        self.health.last_teardown = format!(
            "{reason}: {} signalled, {} survivors, {} ms",
            report.signalled, report.survivors, report.elapsed_ms
        );
        self.write_proc_event(
            ProcEventKind::Teardown,
            pid as u32,
            i64::from(report.survivors),
            reason,
        );
        self.note_sessions_stopped();
        report.survivors
    }

    /// The shell exited on its own: reap, persist the exit and update the HUD.
    pub(super) async fn on_shell_closed(&mut self) {
        let Some(shell) = self.shell.take() else {
            return;
        };
        let pid = shell.pid;
        let record = tokio::task::block_in_place(|| wait_for_exit(pid));
        self.finish_shell_exit(shell, record).await;
    }

    /// Shared exit path for EOF detection and for a shell reaped by a health tick.
    pub(super) async fn finish_shell_exit(
        &mut self,
        shell: ShellSession,
        record: Option<ExitRecord>,
    ) {
        let pid = shell.pid;
        let retry = is_seccomp_fallback(record, &shell);
        let (code, description) = exit_outcome(record);
        self.note_unexpected_sigkill(record.as_ref());
        // The leader is gone: close its pumps and disarm `Drop`'s killpg so a
        // clean exit never signals an already-reaped process group. If no exit
        // status was observed, keep the Drop fallback as a last-resort cleanup.
        if record.is_some() {
            shell.disarm();
        }
        let description = if retry {
            "SIGSYS under seccomp; respawned with PROOT_NO_SECCOMP=1".to_owned()
        } else {
            description
        };
        self.health.last_shell_exit = description.clone();
        self.write_proc_event(ProcEventKind::ShellExited, pid as u32, code, &description);
        self.note_sessions_stopped();
        if retry {
            let (stream_id, cols, rows) = (self.shell_stream_id, self.shell_cols, self.shell_rows);
            self.spawn_shell(stream_id, cols, rows, true).await;
        } else {
            self.emit_health().await;
        }
    }

    /// Account one unsolicited `SIGKILL`; teardown exits never reach this path.
    pub(super) fn note_unexpected_sigkill(&mut self, record: Option<&ExitRecord>) {
        let Some(record) = record else {
            return;
        };
        if !matches!(record.kind, ExitKind::Signaled(libc::SIGKILL)) {
            return;
        }
        self.health.unexpected_sigkills += 1;
        self.write_proc_event(
            ProcEventKind::UnexpectedSigkill,
            record.pid as u32,
            i64::from(libc::SIGKILL),
            "unexpected SIGKILL",
        );
    }

    fn note_sessions_stopped(&self) {
        if let Err(err) = self.shared.transport.host_event(HOST_EVENT_SESSIONS, 0) {
            log::error!("session host event failed: {err}");
        }
    }

    pub(super) fn write_proc_event(&self, kind: ProcEventKind, pid: u32, code: i64, detail: &str) {
        let _ = self.writer_tx.send(WriterCmd::ProcEvent(ProcEvent {
            kind,
            pid,
            code,
            detail: detail.to_owned(),
            at_ms: now_ms(),
        }));
    }

    /// Route keystrokes only to the default shell stream, never to the flood.
    pub(super) fn on_pty_input(&self, stream_id: u32, data: Vec<u8>) {
        if stream_id != SHELL_STREAM_ID {
            return;
        }
        let Some(shell) = self.shell.as_ref() else {
            return;
        };
        if !shell.write_input(data) {
            log::debug!("shell input queue is closed");
        }
    }

    /// Apply a resize request to the live shell's PTY master.
    pub(super) fn on_pty_resize(&mut self, stream_id: u32, cols: u16, rows: u16) {
        if stream_id != SHELL_STREAM_ID {
            return;
        }
        self.shell_cols = cols;
        self.shell_rows = rows;
        let Some(shell) = self.shell.as_ref() else {
            return;
        };
        if let Err(err) = shell.resize(cols, rows) {
            log::error!("shell resize failed: {err}");
        }
    }

    pub(super) async fn on_kill_shell(&mut self) {
        self.stop_shell("kill").await;
        self.emit_health().await;
    }

    pub(super) fn on_host_action(&self, action: HostAction) {
        match action {
            HostAction::RequestBatteryExemption => {
                if let Err(err) = self
                    .shared
                    .transport
                    .host_event(HOST_EVENT_REQUEST_BATTERY_EXEMPTION, 0)
                {
                    log::error!("battery exemption request failed: {err}");
                }
            }
        }
    }
}

/// A quick `SIGSYS` exit means Android's seccomp filter rejected a guest syscall.
fn is_seccomp_fallback(record: Option<ExitRecord>, shell: &ShellSession) -> bool {
    matches!(
        record,
        Some(ExitRecord {
            kind: ExitKind::Signaled(libc::SIGSYS),
            ..
        })
    ) && !shell.no_seccomp
        && shell.started.elapsed() < SECCOMP_FALLBACK_WINDOW
}

/// Poll `waitpid` for one specific child without blocking the Tokio worker.
///
/// Always uses `TrackedOnly`: the health tick owns `ReapMode::All` so it can see
/// every reaped tracee, and reaping `waitpid(-1)` here would steal their records.
fn wait_for_exit(pid: i32) -> Option<ExitRecord> {
    let started = Instant::now();
    loop {
        if let Some(record) = reap(ReapMode::TrackedOnly, &[pid]).into_iter().next() {
            return Some(record);
        }
        if started.elapsed() >= Duration::from_millis(200) {
            return None;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn exit_outcome(record: Option<ExitRecord>) -> (i64, String) {
    match record {
        Some(ExitRecord {
            kind: ExitKind::Exited(code),
            ..
        }) => (i64::from(code), format!("exit {code}")),
        Some(ExitRecord {
            kind: ExitKind::Signaled(sig),
            ..
        }) => (i64::from(sig), format!("signal {sig}")),
        None => (0, "exit unknown".to_owned()),
    }
}

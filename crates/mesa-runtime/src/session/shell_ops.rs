//! Real shell session handlers and Spike 2 health reporting for the actor.
//!
//! Every teardown here is blocking and runs through `block_in_place` on the
//! daemon's multi-thread runtime, never on an async worker directly.

use std::time::{Duration, Instant};

use mesa_core::{now_ms, ProcEvent, ProcEventKind};
use mesa_proto::{DaemonBody, HostAction, ProcHealth, SHELL_STREAM_ID};

use super::Session;
use crate::config::{HOST_EVENT_REQUEST_BATTERY_EXEMPTION, HOST_EVENT_SESSIONS};
use crate::procmon::{daemon_pid, host_page_size};
use crate::shell::reap::{reap, ExitKind, ExitRecord, ReapMode};
use crate::shell::{LaunchOptions, ShellSession};
use crate::writer::WriterCmd;

/// HUD state not derived from a live `/proc` scan (Section 7 fills the rest).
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

        let Some(launcher) = self.shared.launcher() else {
            self.health.last_shell_exit = "launcher not configured".to_owned();
            self.emit_health().await;
            return;
        };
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
        let mode = self.reap_mode;
        let record = tokio::task::block_in_place(|| wait_for_exit(mode, pid));
        let (code, description) = exit_outcome(record);
        self.health.last_shell_exit = description.clone();
        self.write_proc_event(ProcEventKind::ShellExited, pid as u32, code, &description);
        self.note_sessions_stopped();
        self.emit_health().await;
    }

    fn note_sessions_stopped(&self) {
        if let Err(err) = self.shared.transport.host_event(HOST_EVENT_SESSIONS, 0) {
            log::error!("session host event failed: {err}");
        }
    }

    fn write_proc_event(&self, kind: ProcEventKind, pid: u32, code: i64, detail: &str) {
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
    pub(super) fn on_pty_resize(&self, stream_id: u32, cols: u16, rows: u16) {
        if stream_id != SHELL_STREAM_ID {
            return;
        }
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

    /// Publish one compact HUD frame; live `/proc` counters are Section 7 work.
    pub(super) async fn emit_health(&self) {
        let host = self.shared.host_status();
        let os_reason = self.shared.last_os_exit();
        let shell = self.shell.as_ref();
        let health = ProcHealth {
            daemon_pid: daemon_pid(),
            shell_pid: shell.map_or(0, |s| s.pid as u32),
            shell_pgid: shell.map_or(0, |s| s.pgid() as u32),
            shell_alive: shell.is_some(),
            shell_ready: self.shared.launcher().is_some(),
            active_sessions: u32::from(shell.is_some()),
            descendant_count: 0,
            peak_descendants: self.health.peak_descendants,
            tracer_count: 0,
            tracee_count: 0,
            zombie_count: 0,
            unexpected_sigkills: self.health.unexpected_sigkills,
            bg_cpu_permille: 0,
            host_page_size: host_page_size(),
            no_seccomp: shell.is_some_and(|s| s.no_seccomp),
            ui_foreground: host.ui_foreground,
            fgs_active: host.fgs_active,
            battery_exempt: host.battery_exempt,
            last_shell_exit: self.health.last_shell_exit.clone(),
            last_teardown: self.health.last_teardown.clone(),
            last_os_exit_reason: os_reason
                .map(|reason| reason.description)
                .unwrap_or_default(),
        };
        self.emit(DaemonBody::ProcHealth(health)).await;
    }
}

/// Poll `waitpid` for up to 200 ms without blocking the Tokio worker directly.
fn wait_for_exit(mode: ReapMode, pid: i32) -> Option<ExitRecord> {
    let started = Instant::now();
    loop {
        if let Some(record) = reap(mode, &[pid]).into_iter().next() {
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

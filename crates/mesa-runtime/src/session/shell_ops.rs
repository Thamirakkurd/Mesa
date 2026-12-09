//! Real shell session handlers and Spike 2 health reporting for the actor.
//!
//! Every teardown here is blocking and runs through `block_in_place` on the
//! daemon's multi-thread runtime, never on an async worker directly.

use std::fs;
use std::time::{Duration, Instant};

use mesa_core::{now_ms, ProcEvent, ProcEventKind};
use mesa_proto::{DaemonBody, HostAction, ShellSpawned, SHELL_STREAM_ID};

use super::Session;
use crate::config::{
    HOST_EVENT_REQUEST_BATTERY_EXEMPTION, HOST_EVENT_SESSIONS, HOST_EVENT_START_GOOGLE_SIGN_IN,
    SECCOMP_FALLBACK_WINDOW,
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

/// Output or EOF tagged with the owning shell's generation and pid.
pub(super) struct ShellOutput {
    pub(super) generation: u64,
    pub(super) pid: i32,
    pub(super) bytes: Option<Vec<u8>>,
}

/// Await the next PTY chunk; park forever while no shell is attached.
pub(super) async fn next_shell_output(shell: &mut Option<ShellSession>) -> ShellOutput {
    let Some(shell) = shell.as_mut() else {
        return std::future::pending().await;
    };
    let generation = shell.generation;
    let pid = shell.pid;
    let bytes = shell.output_rx().recv().await;
    ShellOutput {
        generation,
        pid,
        bytes,
    }
}

impl Session {
    /// True only while the active shell matches both generation and pid.
    pub(super) fn matches_active_shell(&self, generation: u64, pid: i32) -> bool {
        self.shell
            .as_ref()
            .is_some_and(|shell| shell.generation == generation && shell.pid == pid)
    }

    /// Forward one decoded shell chunk into the credit-governed PTY ring.
    pub(super) async fn on_shell_output(&mut self, generation: u64, pid: i32, bytes: Vec<u8>) {
        if !self.matches_active_shell(generation, pid) {
            return;
        }
        self.pty.ring.write(&bytes);
        self.drain_pty().await;
    }

    /// Replace any live shell with a new one attached to `stream_id`.
    ///
    /// Serialised on the session actor so tearing down the old process group
    /// and updating `self.shell` cannot interleave with a concurrent restart.
    pub(super) async fn spawn_shell(
        &mut self,
        stream_id: u32,
        cols: u16,
        rows: u16,
        no_seccomp: bool,
    ) {
        if self.restarting_shell {
            log::debug!("ignoring re-entrant shell restart");
            return;
        }
        self.restarting_shell = true;
        self.spawn_shell_inner(stream_id, cols, rows, no_seccomp, true)
            .await;
        self.restarting_shell = false;
    }

    async fn spawn_shell_inner(
        &mut self,
        stream_id: u32,
        cols: u16,
        rows: u16,
        no_seccomp: bool,
        clear_exit: bool,
    ) {
        let _ = self.stop_shell("restart").await;
        self.pty.reset_for_shell(stream_id);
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
        let workspace_root = self.shared.workspace_root();
        let project_dir = self.active_project_dir().await;
        let guest_cwd = match &project_dir {
            Some(root) => format!("/workspace/{root}"),
            None => "/workspace".to_owned(),
        };
        let prepared = tokio::task::spawn_blocking({
            let root = workspace_root.clone();
            let dir = project_dir.clone();
            move || {
                fs::create_dir_all(&root)?;
                if let Some(dir) = dir {
                    fs::create_dir_all(root.join(dir))?;
                }
                Ok::<(), std::io::Error>(())
            }
        })
        .await;
        match prepared {
            Ok(Ok(())) => {}
            Ok(Err(err)) => log::error!("workspace prepare failed: {err}"),
            Err(err) => log::error!("workspace prepare failed: {err}"),
        }
        let options = LaunchOptions {
            no_seccomp,
            cols,
            rows,
            workspace: Some(workspace_root),
            guest_cwd: Some(guest_cwd),
        };
        match ShellSession::start(&launcher, options) {
            Ok(shell) => {
                self.shell_generation = self.shell_generation.saturating_add(1);
                let shell = shell.with_generation(self.shell_generation);
                if clear_exit {
                    self.health.last_shell_exit.clear();
                }
                self.on_shell_started(shell).await;
            }
            Err(err) => {
                self.health.last_shell_exit = err.to_string();
                log::error!("shell start failed: {err}");
                self.emit_health().await;
            }
        }
    }

    async fn on_shell_started(&mut self, shell: ShellSession) {
        let pid = shell.pid as u32;
        let generation = shell.generation;
        let stream_id = self.shell_stream_id;
        self.shell = Some(shell);
        self.write_proc_event(ProcEventKind::ShellSpawned, pid, 0, "shell spawned");
        if let Err(err) = self.shared.transport.host_event(HOST_EVENT_SESSIONS, 1) {
            log::error!("session host event failed: {err}");
        }
        // Emit ShellSpawned before returning to the select loop so the UI
        // resets and fits xterm.js strictly before the new shell's prompt bytes.
        self.emit(DaemonBody::ShellSpawned(ShellSpawned {
            stream_id,
            generation,
            pid,
        }))
        .await;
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

    /// The PTY reader hit EOF: only clear `self.shell` when both generation and
    /// pid still match the active session.
    pub(super) async fn on_shell_closed(&mut self, generation: u64, pid: i32) {
        if !self.matches_active_shell(generation, pid) {
            return;
        }
        let record = tokio::task::block_in_place(|| wait_for_exit(pid));
        self.handle_shell_exit(generation, pid, record).await;
    }

    /// Generation- and pid-fenced shell exit shared by EOF and reaper ticks.
    pub(super) async fn handle_shell_exit(
        &mut self,
        generation: u64,
        pid: i32,
        record: Option<ExitRecord>,
    ) {
        if !self.matches_active_shell(generation, pid) {
            return;
        }
        let Some(shell) = self.shell.take() else {
            return;
        };
        self.finish_shell_exit(shell, record).await;
    }

    /// Finalise an exited shell, tearing down orphans if EOF outran waitpid.
    async fn finish_shell_exit(&mut self, shell: ShellSession, mut record: Option<ExitRecord>) {
        let (pid, no_seccomp, started) = (shell.pid, shell.no_seccomp, shell.started);
        if record.is_some() {
            // The leader is gone: close its pumps and disarm `Drop`'s killpg so
            // a clean exit never signals an already-reaped process group.
            shell.disarm();
        } else {
            // EOF arrived without a reaped leader exit; tear down the full
            // session so no PRoot tracer/tracee pair can survive orphaned.
            let mode = self.reap_mode;
            let report = tokio::task::block_in_place(|| shell.terminate(mode));
            record = report.exits.into_iter().find(|r| r.pid == pid);
        }
        let retry = is_seccomp_fallback(record, no_seccomp, started);
        let (code, description) = exit_outcome(record);
        self.note_unexpected_sigkill(record.as_ref());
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
            self.restarting_shell = true;
            self.spawn_shell_inner(stream_id, cols, rows, true, false)
                .await;
            self.restarting_shell = false;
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
            HostAction::StartGoogleSignIn => {
                if let Err(err) = self
                    .shared
                    .transport
                    .host_event(HOST_EVENT_START_GOOGLE_SIGN_IN, 0)
                {
                    log::error!("Google sign-in request failed: {err}");
                }
            }
        }
    }
}

/// A quick `SIGSYS` exit means Android's seccomp filter rejected a guest syscall.
fn is_seccomp_fallback(record: Option<ExitRecord>, no_seccomp: bool, started: Instant) -> bool {
    matches!(
        record,
        Some(ExitRecord {
            kind: ExitKind::Signaled(libc::SIGSYS),
            ..
        })
    ) && !no_seccomp
        && started.elapsed() < SECCOMP_FALLBACK_WINDOW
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

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use std::path::PathBuf;
    use std::sync::{mpsc as std_mpsc, Arc};

    use mesa_proto::SHELL_STREAM_ID;
    use tokio::sync::mpsc;

    use crate::shared::Shared;
    use crate::shell::ShellLauncher;
    use crate::transport::RecordingTransport;

    use super::{ExitKind, ExitRecord, Session};

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn stale_generation_and_pid_never_clear_active_shell() {
        let transport = Arc::new(RecordingTransport::new());
        let dir = tempfile::tempdir().unwrap();
        let shared = Arc::new(Shared::new(transport, dir.path().to_path_buf()));
        shared.bump_epoch();
        shared.set_launcher(ShellLauncher::Direct {
            program: PathBuf::from("/bin/sh"),
            args: vec!["-i".to_owned()],
        });
        let (writer_tx, writer_rx) = std_mpsc::channel();
        // No writer task in this unit test: dropping the receiver makes queued
        // oneshot replies resolve immediately instead of hanging the actor.
        drop(writer_rx);
        let (outbound_tx, _outbound_rx) = mpsc::channel(64);
        let mut session = Session::new(shared, writer_tx, outbound_tx);

        session.spawn_shell(SHELL_STREAM_ID, 80, 24, false).await;
        let first_pid = session.shell.as_ref().expect("first shell").pid;
        session.spawn_shell(SHELL_STREAM_ID, 80, 24, false).await;
        let active_pid = session.shell.as_ref().expect("second shell").pid;
        assert_eq!(session.shell.as_ref().expect("second shell").generation, 2);

        // Stale EOFs and reaped exits from generation 1 or wrong pids must be
        // ignored and leave the newly spawned generation-2 shell intact.
        session.on_shell_closed(1, first_pid).await;
        session.on_shell_closed(1, active_pid).await;
        session.on_shell_closed(2, active_pid + 1).await;
        session
            .handle_shell_exit(
                1,
                active_pid,
                Some(ExitRecord {
                    pid: active_pid,
                    kind: ExitKind::Exited(0),
                }),
            )
            .await;

        let active = session.shell.as_ref().expect("active shell survived");
        assert_eq!(active.generation, 2);
        assert_eq!(active.pid, active_pid);
        assert!(session.health.last_shell_exit.is_empty());

        let survivors = session.stop_shell("test cleanup").await;
        assert_eq!(survivors, 0);
    }
}

//! PPK health loop: periodic `/proc` scans, child reaping and HUD publication.
//!
//! Both ticks run on the session actor's `biased` select behind the command and
//! inbound lanes, so control frames are never starved by telemetry work.

use mesa_proto::{DaemonBody, ProcHealth};
use tokio::time::Instant;

use super::Session;
use crate::procmon::{daemon_pid, host_page_size, summarize};
use crate::shell::reap::reap;

impl Session {
    /// Rescan `/proc`, refresh CPU/peak counters and publish one health frame.
    pub(super) async fn on_proc_tick(&mut self) {
        let elapsed = self.last_proc_at.elapsed();
        self.last_proc_at = Instant::now();

        let summary = summarize(self.scanner.scan(), daemon_pid());
        self.health.peak_descendants = self.health.peak_descendants.max(summary.descendants);
        let sample = self.cpu.sample(summary.cpu_ticks, elapsed);
        // Only backgrounded CPU is interesting for PPK telemetry; keep the last
        // foreground sample instead of overwriting it with UI-driven activity.
        if !self.shared.host_status().ui_foreground {
            self.bg_cpu_permille = sample;
        }
        self.last_summary = summary;
        self.emit_health().await;
    }

    /// Reap children and surface unsolicited `SIGKILL`s and shell exits.
    ///
    /// Exits consumed by `terminate` are already reported there, so a `SIGKILL`
    /// reaching this tick was not initiated by a clean teardown.
    pub(super) async fn on_reap_tick(&mut self) {
        let mut slot = [0i32; 1];
        let tracked: &[i32] = match self.shell.as_ref() {
            Some(shell) => {
                slot[0] = shell.pid;
                &slot
            }
            None => &[],
        };
        for record in reap(self.reap_mode, tracked) {
            let active = self.shell.as_ref().map(|s| (s.generation, s.pid));
            if let Some((generation, pid)) = active {
                if pid == record.pid {
                    self.handle_shell_exit(generation, pid, Some(record)).await;
                    continue;
                }
            }
            // Non-leader exits never reach `finish_shell_exit`; account
            // their SIGKILLs here so no reaped record is silently dropped.
            self.note_unexpected_sigkill(Some(&record));
        }
    }

    /// Build one compact HUD snapshot from the latest scan and host state.
    pub(super) fn build_health(&self) -> ProcHealth {
        self.sync_pilot_host_state();
        let host = self.shared.host_status();
        let os_reason = self.shared.last_os_exit();
        let shell = self.shell.as_ref();
        ProcHealth {
            daemon_pid: daemon_pid(),
            shell_generation: shell.map_or(0, |s| s.generation),
            shell_pid: shell.map_or(0, |s| s.pid as u32),
            shell_pgid: shell.map_or(0, |s| s.pgid() as u32),
            shell_alive: shell.is_some(),
            shell_ready: self.shared.launcher().is_some(),
            active_sessions: u32::from(shell.is_some()),
            descendant_count: self.last_summary.descendants,
            peak_descendants: self.health.peak_descendants,
            tracer_count: self.last_summary.tracers,
            tracee_count: self.last_summary.tracees,
            zombie_count: self.last_summary.zombies,
            unexpected_sigkills: self.health.unexpected_sigkills,
            bg_cpu_permille: self.bg_cpu_permille,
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
            shell_setup: self.shared.shell_setup(),
        }
    }

    /// Publish one compact HUD frame with the latest scan and host state.
    pub(super) async fn emit_health(&self) {
        self.emit(DaemonBody::ProcHealth(self.build_health())).await;
    }
}

//! Actor-side `mesa-pilot` commands and Shizuku status publication.
//!
//! The Shizuku probe and every MCP tool call run on Tokio worker threads; the
//! actor only applies their small, non-secret results and keeps the UI badges
//! in sync.

use mesa_proto::{ClientBody, DaemonBody, PilotStatus, ShizukuStatus};

use super::{AuxEvent, Session};

impl Session {
    /// Dispatch the two pilot control bodies; other commands are ignored.
    pub(super) async fn on_pilot_command(&mut self, body: ClientBody) {
        match body {
            ClientBody::CheckShizuku => self.check_shizuku(),
            ClientBody::StopPilot => self.stop_pilot().await,
            _ => {}
        }
    }

    /// Probe `rish` off the actor thread and report through [`AuxEvent`].
    fn check_shizuku(&self) {
        let pilot = self.shared.pilot();
        let tx = self.aux_tx.clone();
        tokio::spawn(async move {
            let status = pilot.refresh_status().await;
            let _ = tx.send(AuxEvent::ShizukuStatus(status));
        });
    }

    /// Foreground Stop: cancel in-flight tool calls and kill their children.
    async fn stop_pilot(&mut self) {
        let stopped = self.shared.pilot().stop_active();
        self.emit_pilot_status().await;
        if stopped {
            self.emit_notice("pilot", true, "Pilot automation stopped")
                .await;
        } else {
            self.emit_notice("pilot", true, "No pilot automation running")
                .await;
        }
    }

    /// Apply one background probe result and replay the app snapshot.
    pub(super) async fn on_shizuku_status(&mut self, status: ShizukuStatus) {
        self.shizuku = status;
        self.emit_pilot_status().await;
        self.send_app_snapshot().await;
    }

    /// Publish the cached bridge status plus the live in-flight flag.
    pub(super) async fn emit_pilot_status(&mut self) {
        let active = self.shared.pilot().is_active();
        self.pilot_active = active;
        let status = PilotStatus {
            shizuku: self.shizuku.clone(),
            active,
        };
        self.emit(DaemonBody::PilotStatus(status)).await;
    }

    /// Cheap diff beat: publish only when the bridge or active flag changed.
    pub(super) async fn sync_pilot_status(&mut self) {
        let pilot = self.shared.pilot();
        let active = pilot.is_active();
        let status = pilot.status();
        if active == self.pilot_active && status == self.shizuku {
            return;
        }
        self.pilot_active = active;
        self.shizuku = status;
        self.emit_pilot_status().await;
    }
}

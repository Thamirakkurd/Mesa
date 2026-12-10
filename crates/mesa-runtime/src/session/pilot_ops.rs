//! Actor-side `mesa-pilot` commands and Shizuku status publication.
//!
//! The Shizuku probe and every MCP tool call run on Tokio worker threads; the
//! actor only applies their small, non-secret results and keeps the UI badges
//! in sync.

use mesa_core::new_id;
use mesa_proto::{ClientBody, DaemonBody, PilotStatus, ShizukuStatus};

use super::{AuxEvent, Session};

impl Session {
    /// Dispatch the two pilot control bodies; other commands are ignored.
    pub(super) async fn on_pilot_command(&mut self, body: ClientBody) {
        match body {
            ClientBody::CheckShizuku => self.check_shizuku(),
            ClientBody::StopPilot => self.stop_pilot().await,
            ClientBody::ProvisionShizuku => self.provision_shizuku().await,
            ClientBody::ImportShizukuDex => self.request_shizuku_dex_import().await,
            _ => {}
        }
    }

    /// Provision `files/shizuku/` in Rust and publish every failure inline.
    async fn provision_shizuku(&mut self) {
        let pilot = self.shared.pilot();
        let client = self.http_client();
        let tx = self.aux_tx.clone();
        tokio::spawn(async move {
            let status = pilot.provision(&client).await;
            let _ = tx.send(AuxEvent::ShizukuStatus(status));
        });
        self.emit_notice("shizuku", true, "Installing Shizuku bridge…")
            .await;
    }

    /// Ask the host SAF for a `rish_shizuku.dex` (existing file-picker bridge).
    async fn request_shizuku_dex_import(&mut self) {
        let id = format!("shizuku-{}", new_id("pick"));
        self.pending_pick = Some((id.clone(), "shizuku".to_owned()));
        let _ = self.shared.transport.host_request("pick_file", &id);
        self.emit_notice("shizuku", true, "Waiting for the rish_shizuku.dex picker")
            .await;
    }

    /// Install an imported DEX (`chmod 400`, bound `rish`) and verify `uid`.
    pub(super) async fn on_shizuku_dex_picked(&mut self, path: &str) {
        let pilot = self.shared.pilot();
        let tx = self.aux_tx.clone();
        let source = std::path::PathBuf::from(path);
        tokio::spawn(async move {
            let status = pilot.import_dex(&source).await;
            let _ = tx.send(AuxEvent::ShizukuStatus(status));
        });
    }

    /// Probe `rish` off the actor thread and report through [`AuxEvent`].
    pub(super) fn check_shizuku(&self) {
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
    ///
    /// A first `Connected` result auto-enables `mesa-pilot` (unless the user
    /// switched it off explicitly) and rewrites both harness MCP configs.
    pub(super) async fn on_shizuku_status(&mut self, status: ShizukuStatus) {
        let became_connected = !self.shizuku.state.connected() && status.state.connected();
        self.shizuku = status;
        self.emit_pilot_status().await;
        if self.shizuku.state.connected() {
            let _ = self.on_connected(became_connected).await;
        }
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
        let became_connected = !self.shizuku.state.connected() && status.state.connected();
        self.pilot_active = active;
        self.shizuku = status;
        self.emit_pilot_status().await;
        if became_connected {
            let enabled = self.on_connected(true).await;
            if enabled {
                self.send_app_snapshot().await;
            }
        }
    }

    /// Shared connect hook: auto-enable the built-in server and rewrite configs.
    ///
    /// Returns whether the built-in row was flipped on this pass.
    async fn on_connected(&mut self, became_connected: bool) -> bool {
        let enabled = self.auto_enable_pilot().await;
        if became_connected || enabled {
            self.sync_mcp_configs().await;
        }
        enabled
    }
}

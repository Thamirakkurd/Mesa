//! Actor-side harness lifecycle, preferences and PTY command plumbing.

use std::fs;
use std::path::Path;

use mesa_core::HarnessPrefRow;
use mesa_proto::{HarnessId, HarnessInfo, HarnessLog, HarnessOp, HarnessState};
use serde::{Deserialize, Serialize};
use tokio::sync::oneshot;

use super::{AuxEvent, Session};
use crate::conv_writer::ConvCmd;
use crate::harness::{self, LoginCommand, AGY_BIN, CLAUDE_BIN};
use crate::ubuntu::{ubuntu_ready, ubuntu_rootfs_dir};

/// Legacy JSON prefs, read once on cold start to import settings written by
/// older builds. SQLite is now the source of truth for every subsequent write.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub(super) struct HarnessPref {
    pub permission_mode: String,
    pub model_override: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub(super) struct HarnessPrefs {
    pub agy: HarnessPref,
    pub claude: HarnessPref,
}

impl HarnessPrefs {
    pub(super) fn load(data_dir: &Path) -> Self {
        let path = data_dir.join("harness").join("prefs.json");
        fs::read_to_string(path)
            .ok()
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_default()
    }

    pub(super) fn get(&self, id: HarnessId) -> &HarnessPref {
        match id {
            HarnessId::Agy => &self.agy,
            HarnessId::Claude => &self.claude,
        }
    }

    fn get_mut(&mut self, id: HarnessId) -> &mut HarnessPref {
        match id {
            HarnessId::Agy => &mut self.agy,
            HarnessId::Claude => &mut self.claude,
        }
    }
}

/// Fresh, unprobed status for both harness rows.
pub(super) fn default_harnesses() -> [HarnessInfo; 2] {
    [
        HarnessInfo {
            id: HarnessId::Agy,
            ..HarnessInfo::default()
        },
        HarnessInfo {
            id: HarnessId::Claude,
            ..HarnessInfo::default()
        },
    ]
}

impl Session {
    pub(super) fn harness_installed(&self, id: HarnessId) -> bool {
        let data_dir = self.shared.data_dir();
        harness_installed_at(&ubuntu_rootfs_dir(data_dir), id)
    }

    pub(super) fn harness_info_mut(&mut self, id: HarnessId) -> &mut HarnessInfo {
        match id {
            HarnessId::Agy => &mut self.harnesses[0],
            HarnessId::Claude => &mut self.harnesses[1],
        }
    }

    /// Dispatch one UI action; every branch is non-blocking.
    pub(super) async fn harness_command(&mut self, id: HarnessId, op: HarnessOp) {
        match op {
            HarnessOp::Refresh => {
                self.refresh_harness_async(id).await;
                // A manual refresh also re-reads the CLI's own model table.
                self.spawn_harness_model_discovery(id);
            }
            HarnessOp::Install => self.install_harness(id),
            HarnessOp::StartLogin => self.start_harness_login(id),
            HarnessOp::OpenLoginUrl => self.open_harness_url(id).await,
            HarnessOp::SubmitCode { code } => {
                self.harness_input(id, LoginCommand::SubmitCode(code));
                self.harness_info_mut(id).awaiting_code = false;
            }
            HarnessOp::SendKey(key) => self.harness_input(id, LoginCommand::SendKey(key)),
            HarnessOp::CancelLogin => self.cancel_harness_login(id),
            HarnessOp::SignOut => self.harness_sign_out(id),
            HarnessOp::SetPrefs {
                permission_mode,
                model_override,
            } => self.set_harness_prefs(id, permission_mode, model_override),
        }
        self.emit_harnesses().await;
    }

    fn install_harness(&mut self, id: HarnessId) {
        if self.harness_info_mut(id).state == HarnessState::Installing {
            return;
        }
        let data_dir = self.shared.data_dir().to_path_buf();
        if !ubuntu_ready(&data_dir) {
            self.harness_info_mut(id).state = HarnessState::Error;
            self.harness_info_mut(id).message = "Install Ubuntu 24.04 first".to_owned();
            return;
        }
        let Some(launcher) = self.shared.launcher() else {
            self.harness_info_mut(id).state = HarnessState::Error;
            self.harness_info_mut(id).message = "Shell launcher unavailable".to_owned();
            return;
        };
        self.harness_info_mut(id).state = HarnessState::Installing;
        self.harness_info_mut(id).message = "Installing…".to_owned();
        let tx = self.aux_tx.clone();
        let shared_jobs = self.shared.guest_jobs();
        tokio::spawn(async move {
            if shared_jobs.is_busy() {
                let _ = tx.send(AuxEvent::HarnessLog(HarnessLog {
                    id,
                    line: "Waiting for another install to finish…".to_owned(),
                    screen: false,
                }));
            }
            let _guard = shared_jobs.lock().await;
            let _ = harness::install(id, &launcher, tx).await;
        });
    }

    fn start_harness_login(&mut self, id: HarnessId) {
        if self.harness_logins.contains_key(&id) {
            return;
        }
        if !self.harness_installed(id) {
            let info = self.harness_info_mut(id);
            info.state = HarnessState::NotInstalled;
            info.installed = false;
            info.message = "Install the CLI first".to_owned();
            return;
        }
        let data_dir = self.shared.data_dir().to_path_buf();
        let Some(launcher) = self.shared.launcher() else {
            self.harness_info_mut(id).state = HarnessState::Error;
            self.harness_info_mut(id).message = "Shell launcher unavailable".to_owned();
            return;
        };
        let rootfs = ubuntu_rootfs_dir(&data_dir);
        let tx = self.aux_tx.clone();
        match harness::start_login(id, &launcher, &rootfs, &data_dir, tx) {
            Ok(cmd) => {
                self.harness_logins.insert(id, cmd);
                self.harness_urls.remove(&id);
                let info = self.harness_info_mut(id);
                info.state = HarnessState::SigningIn;
                info.awaiting_code = false;
                info.login_url_ready = false;
                info.login_url.clear();
                info.message = "Starting login…".to_owned();
            }
            Err(err) => {
                let info = self.harness_info_mut(id);
                info.state = HarnessState::Error;
                info.message = format!("Login failed: {err}");
            }
        }
    }

    fn harness_input(&self, id: HarnessId, command: LoginCommand) {
        if let Some(cmd) = self.harness_logins.get(&id) {
            let _ = cmd.send(command);
        }
    }

    fn cancel_harness_login(&mut self, id: HarnessId) {
        self.harness_input(id, LoginCommand::Cancel);
        self.harness_logins.remove(&id);
        self.harness_urls.remove(&id);
        let info = self.harness_info_mut(id);
        info.state = HarnessState::SignedOut;
        info.awaiting_code = false;
        info.login_url_ready = false;
        info.login_url.clear();
        info.message = "Sign-in cancelled".to_owned();
    }

    fn harness_sign_out(&mut self, id: HarnessId) {
        self.cancel_harness_login(id);
        let data_dir = self.shared.data_dir();
        let rootfs = ubuntu_rootfs_dir(data_dir);
        match harness::sign_out(id, &rootfs, data_dir) {
            Ok(()) => {
                self.harness_info_mut(id).state = HarnessState::SignedOut;
                self.harness_info_mut(id).message = "Signed out locally".to_owned();
            }
            Err(err) => {
                self.harness_info_mut(id).state = HarnessState::Error;
                self.harness_info_mut(id).message = format!("Sign-out failed: {err}");
            }
        }
    }

    async fn open_harness_url(&self, id: HarnessId) {
        let Some(url) = self.harness_urls.get(&id).cloned() else {
            return;
        };
        if let Err(err) = self.shared.transport.host_request("open_url", &url) {
            self.emit_notice("harness", false, format!("Could not open browser: {err}"))
                .await;
        }
    }

    fn set_harness_prefs(
        &mut self,
        id: HarnessId,
        permission_mode: String,
        model_override: String,
    ) {
        let permission_mode = id.normalize_permission_mode(&permission_mode);
        let model_override = truncate(model_override.trim().to_owned(), 128);
        let pref = self.harness_prefs.get_mut(id);
        pref.permission_mode = permission_mode.clone();
        pref.model_override = model_override.clone();
        let info = self.harness_info_mut(id);
        info.permission_mode = permission_mode;
        info.model_override = model_override;
        self.persist_harness_pref(id);
    }

    /// Queue one FIFO write to the SQLite writer. A `LoadApp` sent afterwards
    /// observes the committed row, so the snapshot echoes the new value.
    fn persist_harness_pref(&self, id: HarnessId) {
        let pref = self.harness_prefs.get(id);
        self.conv(ConvCmd::SetHarnessPref(HarnessPrefRow {
            harness: id.as_str().to_owned(),
            permission_mode: pref.permission_mode.clone(),
            model_override: pref.model_override.clone(),
        }));
    }

    /// Load persisted prefs once on cold start, importing legacy JSON rows only
    /// when SQLite has none. `refresh_harness` then copies them into `HarnessInfo`.
    pub(super) async fn load_harness_prefs(&mut self) {
        let (reply, receiver) = oneshot::channel();
        self.conv(ConvCmd::LoadHarnessPrefs { reply });
        let rows = match receiver.await {
            Ok(Ok(rows)) => rows,
            Ok(Err(err)) => {
                log::error!("harness prefs load failed: {err}");
                return;
            }
            Err(_) => {
                log::error!("harness prefs receiver was dropped");
                return;
            }
        };
        if rows.is_empty() {
            for id in [HarnessId::Agy, HarnessId::Claude] {
                let pref = self.harness_prefs.get(id);
                if !pref.permission_mode.is_empty() || !pref.model_override.is_empty() {
                    self.persist_harness_pref(id);
                }
            }
            return;
        }
        for row in rows {
            let Some(id) = HarnessId::parse(&row.harness) else {
                continue;
            };
            let pref = self.harness_prefs.get_mut(id);
            pref.permission_mode = id.normalize_permission_mode(&row.permission_mode);
            pref.model_override = row.model_override;
        }
    }

    pub(super) async fn emit_harnesses(&self) {
        self.send_app_snapshot().await;
    }

    /// Load the cached CLI model discovery rows once on cold start.
    pub(super) async fn load_harness_models(&mut self) {
        for id in [HarnessId::Agy, HarnessId::Claude] {
            let (reply, receiver) = oneshot::channel();
            self.conv(ConvCmd::LoadHarnessModels {
                harness: id.as_str().to_owned(),
                reply,
            });
            match receiver.await {
                Ok(Ok(models)) => self.harness_info_mut(id).discovered_models = models,
                Ok(Err(err)) => log::error!("harness models load failed: {err}"),
                Err(_) => log::error!("harness models receiver was dropped"),
            }
        }
    }

    /// Startup sync: probe `agy models` once when the CLI is installed and
    /// signed in but the cached picker list is still empty.
    pub(super) fn spawn_agy_models_if_needed(&mut self) {
        let id = HarnessId::Agy;
        if !self.harness_installed(id) {
            return;
        }
        if !self.harness_info_mut(id).discovered_models.is_empty() {
            return;
        }
        let data_dir = self.shared.data_dir().to_path_buf();
        let rootfs = ubuntu_rootfs_dir(&data_dir);
        if !harness::is_signed_in(id, &rootfs, &data_dir) {
            return;
        }
        self.spawn_harness_model_discovery(id);
    }

    /// Re-discover the CLI's model list in the background.
    ///
    /// Runs quietly through `spawn_blocking`: no line is ever forwarded to the
    /// Setup log, so a missing or hung CLI cannot look like an install failure.
    pub(super) fn spawn_harness_model_discovery(&mut self, id: HarnessId) {
        if id != HarnessId::Agy || !self.harness_installed(id) {
            return;
        }
        let Some(launcher) = self.shared.launcher() else {
            return;
        };
        let tx = self.aux_tx.clone();
        tokio::spawn(async move {
            if let Some(models) = harness::probe_agy_models(&launcher).await {
                let _ = tx.send(AuxEvent::HarnessModelsDiscovered { id, models });
            }
        });
    }
}

pub(super) fn harness_bin(id: HarnessId) -> &'static str {
    match id {
        HarnessId::Agy => AGY_BIN,
        HarnessId::Claude => CLAUDE_BIN,
    }
}

pub(super) fn harness_installed_at(rootfs: &Path, id: HarnessId) -> bool {
    harness::guest_is_file(rootfs, &format!("/root/.local/bin/{}", harness_bin(id)))
}

fn truncate(text: String, limit: usize) -> String {
    text.chars().take(limit).collect()
}

#[cfg(test)]
mod tests {
    use super::{default_harnesses, harness_bin, harness_installed_at};
    use mesa_proto::HarnessId;

    #[test]
    fn default_rows_have_stable_ids() {
        let rows = default_harnesses();
        assert_eq!(rows[0].id, HarnessId::Agy);
        assert_eq!(rows[1].id, HarnessId::Claude);
        assert_eq!(harness_bin(HarnessId::Agy), "agy");
        assert_eq!(harness_bin(HarnessId::Claude), "claude");
    }

    #[test]
    fn install_probe_checks_the_persisted_local_bin() {
        let dir = tempfile::tempdir().unwrap();
        assert!(!harness_installed_at(dir.path(), HarnessId::Claude));
        let bin = dir.path().join("root/.local/bin/claude");
        std::fs::create_dir_all(bin.parent().unwrap()).unwrap();
        std::fs::write(&bin, b"binary").unwrap();
        assert!(harness_installed_at(dir.path(), HarnessId::Claude));
    }

    #[test]
    fn install_probe_follows_an_absolute_symlinked_binary() {
        let dir = tempfile::tempdir().unwrap();
        let real = dir.path().join("root/.local/share/claude/versions/1.0.0");
        std::fs::create_dir_all(real.parent().unwrap()).unwrap();
        std::fs::write(&real, b"binary").unwrap();
        let bin = dir.path().join("root/.local/bin/claude");
        std::fs::create_dir_all(bin.parent().unwrap()).unwrap();
        std::os::unix::fs::symlink("/root/.local/share/claude/versions/1.0.0", &bin).unwrap();
        assert!(harness_installed_at(dir.path(), HarnessId::Claude));
    }
}

//! Actor-side harness lifecycle, preferences and PTY command plumbing.

use std::fs;
use std::path::Path;

use mesa_core::{now_ms, HarnessPrefRow};
use mesa_proto::{
    HarnessId, HarnessInfo, HarnessLog, HarnessOp, HarnessState, LoginStep, PlanLimit, PlanUsage,
    DEEPSEEK_API_KEY_SLOT, DEEPSEEK_BASE_URL_SLOT,
};
use serde::{Deserialize, Serialize};
use tokio::sync::oneshot;

use super::harness_status::end_login;
use super::{AuxEvent, Session};
use crate::conv_writer::ConvCmd;
use crate::harness::{self, LoginCommand, AGY_BIN, CLAUDE_BIN, CODEX_BIN, DSH_BIN};
use crate::resources::storage::check_room;
use crate::ubuntu::{ubuntu_ready, ubuntu_rootfs_dir};

/// What a command-line assistant takes while it is installed, with Node.js if it needs that.
fn install_bytes(id: HarnessId) -> u64 {
    match id {
        // The archive lies beside what comes out of it for a while.
        HarnessId::Codex => 700_000_000,
        _ => 500_000_000,
    }
}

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
    pub deepseek: HarnessPref,
    pub codex: HarnessPref,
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
            HarnessId::Deepseek => &self.deepseek,
            HarnessId::Codex => &self.codex,
        }
    }

    fn get_mut(&mut self, id: HarnessId) -> &mut HarnessPref {
        match id {
            HarnessId::Agy => &mut self.agy,
            HarnessId::Claude => &mut self.claude,
            HarnessId::Deepseek => &mut self.deepseek,
            HarnessId::Codex => &mut self.codex,
        }
    }
}

/// Fresh, unprobed status for all harness rows.
pub(super) fn default_harnesses() -> [HarnessInfo; HarnessId::ALL.len()] {
    HarnessId::ALL.map(|id| HarnessInfo {
        id,
        ..HarnessInfo::default()
    })
}

impl Session {
    pub(super) fn harness_installed(&self, id: HarnessId) -> bool {
        let data_dir = self.shared.data_dir();
        harness_installed_at(&ubuntu_rootfs_dir(data_dir), id)
    }

    pub(super) fn harness_info_mut(&mut self, id: HarnessId) -> &mut HarnessInfo {
        &mut self.harnesses[id.index()]
    }

    /// Dispatch one UI action; every branch is non-blocking.
    pub(super) async fn harness_command(&mut self, id: HarnessId, op: HarnessOp) {
        match op {
            HarnessOp::Refresh => {
                if id == HarnessId::Deepseek {
                    self.apply_deepseek_credentials();
                }
                self.look_at_harness(id);
                // A manual refresh also re-reads the CLI's own model table.
                self.spawn_harness_model_discovery(id);
                // Non-blocking registry check behind the Update badge.
                self.spawn_update_available_check(id);
            }
            HarnessOp::ReadPlan => self.read_plan(id),
            HarnessOp::Install => self.install_harness(id),
            HarnessOp::Update => self.update_harness(id),
            HarnessOp::SetDeepseekKey { key, base_url } => {
                if id == HarnessId::Deepseek {
                    self.set_deepseek_key(&key, &base_url);
                }
            }
            HarnessOp::StartLogin => self.start_harness_login(id),
            HarnessOp::OpenLoginUrl => self.open_harness_url(id).await,
            HarnessOp::EnterCode => self.expect_login_code(id),
            HarnessOp::SubmitCode { code } => self.submit_login_code(id, &code),
            HarnessOp::PasteCode => {
                // Android gives the clipboard to the engine and never to the page: blocks of
                // foreign code run there, too.
                let host = &self.shared.transport;
                if let Err(err) = host.host_request("read_login_code", id.as_str()) {
                    log::warn!("the clipboard could not be asked: {err}");
                }
            }
            HarnessOp::SendKey(key) => self.harness_input(id, LoginCommand::SendKey(key)),
            HarnessOp::CancelLogin => {
                self.cancel_harness_login(id);
                // An older sign-in may still be good.
                self.look_at_harness(id);
            }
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
        if let Err(problem) = check_room(&data_dir, install_bytes(id)) {
            self.harness_info_mut(id).state = HarnessState::Error;
            self.harness_info_mut(id).message = problem;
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
            let _guard = shared_jobs.lock_for_install().await;
            let _ = harness::install(id, &launcher, tx).await;
        });
    }

    /// Update one installed harness in place behind the same guest-job lock
    /// as installs (the Developer Tools mutex), streaming to the Setup log.
    /// Completion rides the install-finished event, which re-probes
    /// `--version` and re-discovers models.
    fn update_harness(&mut self, id: HarnessId) {
        if self.harness_info_mut(id).state == HarnessState::Installing {
            return;
        }
        if !self.harness_installed(id) {
            let info = self.harness_info_mut(id);
            info.state = HarnessState::NotInstalled;
            info.message = "Install the CLI first".to_owned();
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
        if id == HarnessId::Deepseek {
            self.apply_deepseek_credentials();
        }
        let kind = harness::detect_install_kind(&ubuntu_rootfs_dir(&data_dir), id);
        self.close_open_cli(id);
        let info = self.harness_info_mut(id);
        info.state = HarnessState::Installing;
        info.message = "Updating…".to_owned();
        info.update_available = false;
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
            let _guard = shared_jobs.lock_for_install().await;
            let _ = harness::update(id, &launcher, tx, kind).await;
        });
    }

    /// Persist the DeepSeek key (+ optional base URL) in the AndroidKeyStore
    /// vault via the JNI bridge, mirror it into the guest's mode-0600
    /// `.credentials.yaml`, then republish the row. Values are never logged;
    /// an empty key clears both the vault slots and the guest file.
    fn set_deepseek_key(&mut self, key: &str, base_url: &str) {
        let key = key.trim().to_owned();
        let base_url = base_url.trim().to_owned();
        self.shared.set_provider_key(DEEPSEEK_API_KEY_SLOT, &key);
        if let Err(err) = self
            .shared
            .transport
            .persist_provider_key(DEEPSEEK_API_KEY_SLOT, &key)
        {
            log::error!("DeepSeek key persistence failed: {err}");
        }
        self.shared
            .set_provider_key(DEEPSEEK_BASE_URL_SLOT, &base_url);
        if let Err(err) = self
            .shared
            .transport
            .persist_provider_key(DEEPSEEK_BASE_URL_SLOT, &base_url)
        {
            log::error!("DeepSeek base URL persistence failed: {err}");
        }
        let data_dir = self.shared.data_dir().to_path_buf();
        let rootfs = ubuntu_rootfs_dir(&data_dir);
        if key.is_empty() {
            let _ = harness::clear_dsh_credentials(&rootfs);
            harness::clear_verified(&data_dir, HarnessId::Deepseek);
            self.harness_auth_failed.insert(HarnessId::Deepseek);
        } else {
            match harness::write_dsh_credentials(&rootfs, &key, &base_url) {
                Ok(true) => {
                    harness::mark_verified(&data_dir, HarnessId::Deepseek);
                    self.harness_auth_failed.remove(&HarnessId::Deepseek);
                }
                Ok(false) => {}
                Err(err) => log::error!("DeepSeek credentials write failed: {err}"),
            }
        }
        self.look_at_harness(HarnessId::Deepseek);
        if !key.is_empty() && !self.harness_info_mut(HarnessId::Deepseek).installed {
            self.harness_info_mut(HarnessId::Deepseek).message =
                "Key saved · install the DeepSeek CLI".to_owned();
        }
    }

    /// Rewrite the guest credentials file from the in-memory vault. Returns
    /// true when a key was present and written. Never logs the key.
    pub(super) fn apply_deepseek_credentials(&self) -> bool {
        let Some(key) = self.shared.provider_key(DEEPSEEK_API_KEY_SLOT) else {
            return false;
        };
        if key.trim().is_empty() {
            return false;
        }
        let base_url = self
            .shared
            .provider_key(DEEPSEEK_BASE_URL_SLOT)
            .unwrap_or_default();
        let rootfs = ubuntu_rootfs_dir(self.shared.data_dir());
        matches!(
            harness::write_dsh_credentials(&rootfs, &key, &base_url),
            Ok(true)
        )
    }

    fn start_harness_login(&mut self, id: HarnessId) {
        if id == HarnessId::Deepseek {
            // API-key auth only: saving the key (SetDeepseekKey) is sign-in.
            let saved = self.apply_deepseek_credentials();
            let info = self.harness_info_mut(id);
            if saved {
                info.message = "Key saved · credentials written to the guest".to_owned();
            } else {
                info.state = HarnessState::SignedOut;
                info.message = "Save your DeepSeek API key first".to_owned();
            }
            return;
        }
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
                end_login(info);
                info.message.clear();
            }
            Err(err) => {
                let info = self.harness_info_mut(id);
                info.state = HarnessState::Error;
                info.message = format!("Login failed: {err}");
            }
        }
    }

    pub(super) fn harness_input(&self, id: HarnessId, command: LoginCommand) {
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
        end_login(info);
        info.message.clear();
    }

    /// A CLI that waits for the next message would go on with the old version, or with the
    /// account that is signed out.
    fn close_open_cli(&mut self, id: HarnessId) {
        self.open_cli.take_if(|cli| cli.setup.harness == id);
    }

    fn harness_sign_out(&mut self, id: HarnessId) {
        self.close_open_cli(id);
        self.cancel_harness_login(id);
        if id == HarnessId::Deepseek {
            // Sign-out must clear the vault too, or the next Refresh would
            // rewrite `.credentials.yaml` and silently sign back in.
            self.shared.set_provider_key(DEEPSEEK_API_KEY_SLOT, "");
            let _ = self
                .shared
                .transport
                .persist_provider_key(DEEPSEEK_API_KEY_SLOT, "");
            self.harness_auth_failed.insert(id);
        }
        let data_dir = self.shared.data_dir();
        let rootfs = ubuntu_rootfs_dir(data_dir);
        match harness::sign_out(id, &rootfs, data_dir) {
            Ok(()) => {
                let _ = fs::remove_file(plan_file(self.shared.data_dir(), id));
                self.harness_info_mut(id).plan = PlanUsage::default();
                self.harness_info_mut(id).state = HarnessState::SignedOut;
                self.harness_info_mut(id).message = String::new();
            }
            Err(err) => {
                self.harness_info_mut(id).state = HarnessState::Error;
                self.harness_info_mut(id).message = format!("Sign-out failed: {err}");
            }
        }
    }

    /// Android's answer to [`HarnessOp::PasteCode`]: the CLI, a tab, and the clipboard.
    pub(super) async fn on_login_code(&mut self, answer: &str) {
        let Some((id, text)) = answer.split_once('\t') else {
            return;
        };
        if let Some(id) = HarnessId::parse(id) {
            self.submit_login_code(id, text);
            self.emit_harnesses().await;
        }
    }

    fn submit_login_code(&mut self, id: HarnessId, text: &str) {
        let Some(code) = login_code(text) else {
            let problem = "That is no code. Copy the code on the page first.";
            self.harness_info_mut(id).message = problem.to_owned();
            return;
        };
        self.harness_input(id, LoginCommand::SubmitCode(code));
        let info = self.harness_info_mut(id);
        info.login = LoginStep::Checking;
        info.question.clear();
        info.message.clear();
    }

    async fn open_harness_url(&mut self, id: HarnessId) {
        let Some(url) = self.harness_urls.get(&id).cloned() else {
            return;
        };
        if let Err(err) = self.shared.transport.host_request("open_url", &url) {
            self.emit_notice("harness", false, format!("Could not open browser: {err}"))
                .await;
            return;
        }
        self.expect_login_code(id);
    }

    fn expect_login_code(&mut self, id: HarnessId) {
        let info = self.harness_info_mut(id);
        info.login = LoginStep::Code;
        info.question.clear();
        info.message.clear();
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
            for id in HarnessId::ALL {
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

    pub(super) fn read_plan_if_older(&mut self, id: HarnessId, age_ms: u64) {
        if self.harness_info_mut(id).plan.at_ms + age_ms < now_ms() {
            self.read_plan(id);
        }
    }

    pub(super) fn read_plan(&mut self, id: HarnessId) {
        let ready = self.harness_info_mut(id).state == HarnessState::Ready;
        if !id.tells_plan() || !ready || self.harness_info_mut(id).plan.reading {
            return;
        }
        let Some(launcher) = self.shared.launcher() else {
            return;
        };
        let plan = &mut self.harness_info_mut(id).plan;
        plan.reading = true;
        plan.problem.clear();
        let tx = self.aux_tx.clone();
        tokio::spawn(async move {
            let answer = harness::read_plan(id, &launcher).await;
            let _ = tx.send(AuxEvent::HarnessPlan { id, answer });
        });
    }

    /// Show how much of the plan is used, and keep it for the next start of Mesa.
    /// An answer names all limits. A report during a turn can leave some out.
    pub(super) async fn keep_plan(&mut self, id: HarnessId, limits: Vec<PlanLimit>, all: bool) {
        let plan = &mut self.harness_info_mut(id).plan;
        let before = if all {
            Vec::new()
        } else {
            std::mem::take(&mut plan.limits)
        };
        let named = |old: &PlanLimit| {
            let same = |new: &PlanLimit| new.key == old.key && new.group == old.group;
            limits.iter().any(same)
        };
        let left_out: Vec<_> = before.into_iter().filter(|old| !named(old)).collect();
        plan.limits = limits.into_iter().chain(left_out).collect();
        plan.at_ms = now_ms();
        plan.reading = false;
        plan.problem.clear();
        let kept = serde_json::to_vec(&plan);
        let path = plan_file(self.shared.data_dir(), id);
        if let Ok(kept) = kept {
            if let Err(err) = fs::write(&path, kept) {
                log::warn!("the plan usage could not be kept: {err}");
            }
        }
        self.emit_harnesses().await;
    }

    pub(super) fn load_plans(&mut self) {
        for id in HarnessId::ALL {
            let kept = fs::read(plan_file(self.shared.data_dir(), id)).ok();
            if let Some(plan) = kept.and_then(|kept| serde_json::from_slice(&kept).ok()) {
                self.harness_info_mut(id).plan = plan;
            }
        }
    }

    /// Load the cached CLI model discovery rows once on cold start.
    pub(super) async fn load_harness_models(&mut self) {
        for id in HarnessId::ALL {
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

    /// Startup sync: ask `agy` and Codex for their models once when the CLI is
    /// installed but the cached picker list is still empty, and read `dsh`'s
    /// `settings.yaml` (or its shipped defaults) the same way. Sign-in state
    /// does not gate the probe: a signed-out CLI simply returns nothing
    /// parseable, and Refresh or a completed sign-in re-probes on top of this.
    pub(super) fn spawn_missing_models(&mut self) {
        for id in [HarnessId::Agy, HarnessId::Codex, HarnessId::Deepseek] {
            if !self.harness_installed(id) {
                continue;
            }
            if !self.harness_info_mut(id).discovered_models.is_empty() {
                continue;
            }
            self.spawn_harness_model_discovery(id);
        }
    }

    /// Re-discover the CLI's model list in the background.
    ///
    /// Runs quietly through `spawn_blocking`: no line is ever forwarded to the
    /// Setup log, so a missing or hung CLI cannot look like an install failure.
    /// `agy` and Codex are asked; `dsh` reads its host-side settings file;
    /// Claude keeps its curated picker list and discovers nothing.
    pub(super) fn spawn_harness_model_discovery(&mut self, id: HarnessId) {
        if !self.harness_installed(id) {
            return;
        }
        match id {
            HarnessId::Claude => {}
            HarnessId::Agy | HarnessId::Codex => {
                let Some(launcher) = self.shared.launcher() else {
                    return;
                };
                let tx = self.aux_tx.clone();
                tokio::spawn(async move {
                    let models = match id {
                        HarnessId::Codex => harness::codex_models(&launcher).await,
                        _ => harness::probe_agy_models(&launcher).await,
                    };
                    if let Some(models) = models {
                        let _ = tx.send(AuxEvent::HarnessModelsDiscovered { id, models });
                    }
                });
            }
            HarnessId::Deepseek => {
                let rootfs = ubuntu_rootfs_dir(self.shared.data_dir());
                let tx = self.aux_tx.clone();
                tokio::spawn(async move {
                    let joined =
                        tokio::task::spawn_blocking(move || harness::dsh_models_at(&rootfs)).await;
                    let models = joined.unwrap_or_default();
                    if !models.is_empty() {
                        let _ = tx.send(AuxEvent::HarnessModelsDiscovered { id, models });
                    }
                });
            }
        }
    }

    /// Non-blocking registry check behind the Update badge: compares the
    /// installed `--version` with the latest npm build off the actor thread.
    pub(super) fn spawn_update_available_check(&mut self, id: HarnessId) {
        if !self.harness_installed(id) {
            return;
        }
        let version = self.harness_info_mut(id).version.clone();
        if version.trim().is_empty() {
            return;
        }
        let Some(launcher) = self.shared.launcher() else {
            return;
        };
        let tx = self.aux_tx.clone();
        tokio::spawn(async move {
            if let Some(available) = harness::probe_update_available(&launcher, id, &version).await
            {
                let _ = tx.send(AuxEvent::HarnessUpdateAvailable { id, available });
            }
        });
    }
}

fn plan_file(data_dir: &Path, id: HarnessId) -> std::path::PathBuf {
    data_dir
        .join("harness")
        .join(format!("plan-{}.json", id.as_str()))
}

pub(super) fn harness_bin(id: HarnessId) -> &'static str {
    match id {
        HarnessId::Agy => AGY_BIN,
        HarnessId::Claude => CLAUDE_BIN,
        HarnessId::Deepseek => DSH_BIN,
        HarnessId::Codex => CODEX_BIN,
    }
}

pub(super) fn harness_installed_at(rootfs: &Path, id: HarnessId) -> bool {
    harness::guest_is_file(rootfs, &format!("/root/.local/bin/{}", harness_bin(id)))
}

/// A code from a sign-in page is one long word. What else can be on a clipboard, as the address
/// of the page itself, must not be typed into the CLI.
fn login_code(text: &str) -> Option<String> {
    let code = text.trim();
    let is_code = (4..=4_096).contains(&code.len())
        && !code.contains(char::is_whitespace)
        && !code.contains(char::is_control)
        && !code.contains("://");
    is_code.then(|| code.to_owned())
}

fn truncate(text: String, limit: usize) -> String {
    text.chars().take(limit).collect()
}

#[cfg(test)]
mod tests {
    use super::{default_harnesses, harness_bin, harness_installed_at, login_code};
    use mesa_proto::HarnessId;

    #[test]
    fn only_a_code_is_typed_into_a_cli() {
        assert_eq!(login_code(" 4/0Ab-c_D\n").as_deref(), Some("4/0Ab-c_D"));
        assert_eq!(login_code("abc#state").as_deref(), Some("abc#state"));
        for other in [
            "",
            "abc",
            "two words",
            "a\nb12",
            "https://claude.ai/x?code=1",
        ] {
            assert_eq!(login_code(other), None, "{other}");
        }
    }

    #[test]
    fn default_rows_have_stable_ids() {
        let rows = default_harnesses();
        assert_eq!(rows[0].id, HarnessId::Agy);
        assert_eq!(rows[1].id, HarnessId::Claude);
        assert_eq!(rows[2].id, HarnessId::Codex);
        assert_eq!(rows[3].id, HarnessId::Deepseek);
        for (place, row) in rows.iter().enumerate() {
            assert_eq!(row.id.index(), place);
        }
        assert_eq!(harness_bin(HarnessId::Agy), "agy");
        assert_eq!(harness_bin(HarnessId::Claude), "claude");
        assert_eq!(harness_bin(HarnessId::Deepseek), "dsh");
        assert_eq!(harness_bin(HarnessId::Codex), "codex");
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
        // Codex also has a link in the middle of the way: `current` is the newest version.
        let home = dir.path().join("root/.codex/packages");
        std::fs::create_dir_all(home.join("releases/2.0.0/bin")).unwrap();
        std::fs::write(home.join("releases/2.0.0/bin/codex"), b"binary").unwrap();
        let link = |to: &str, at: std::path::PathBuf| std::os::unix::fs::symlink(to, at).unwrap();
        link("/root/.codex/packages/releases/2.0.0", home.join("current"));
        link(
            "/root/.codex/packages/current/bin/codex",
            dir.path().join("root/.local/bin/codex"),
        );
        assert!(harness_installed_at(dir.path(), HarnessId::Codex));
    }
}

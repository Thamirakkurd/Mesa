//! Daemon-side harness status policy.
//!
//! Auth state is resolved from three independent signals — on-disk credentials,
//! the CLI's own status probe and in-memory auth failures from headless turns —
//! with one deterministic precedence. An installed harness is never hidden from
//! the model picker: without a positive signal it is merely `Unverified`.

use mesa_proto::{DaemonBody, HarnessId, HarnessState};

use super::harness_ops::{harness_bin, harness_installed_at};
use super::{AuxEvent, Session};
use crate::conv_writer::ConvCmd;
use crate::harness;
use crate::ubuntu::{ubuntu_ready, ubuntu_rootfs_dir};

/// Resolve the visible auth state from the available signals.
///
/// Precedence: an explicit positive probe wins, then a fresh auth failure, then
/// real on-disk credentials, then an explicit negative probe, and finally the
/// subtle "unverified" state for an installed-but-unconfirmed harness.
pub(super) fn resolve_auth(
    on_disk: bool,
    status: Option<bool>,
    auth_failed: bool,
) -> (HarnessState, &'static str) {
    if status == Some(true) {
        (HarnessState::Ready, "Ready · Signed in")
    } else if auth_failed {
        (
            HarnessState::SignedOut,
            "Sign-in required again · still selectable",
        )
    } else if on_disk {
        (HarnessState::Ready, "Ready · Signed in")
    } else if status == Some(false) {
        (
            HarnessState::SignedOut,
            "CLI reports signed out · still selectable",
        )
    } else {
        (
            HarnessState::Unverified,
            "Installed · sign-in not detected on disk (unverified)",
        )
    }
}

impl Session {
    /// Cheap existence/credential check at cold start; no version or CLI probe.
    pub(super) fn refresh_all_harnesses(&mut self) {
        for id in [HarnessId::Agy, HarnessId::Claude, HarnessId::Deepseek] {
            if id == HarnessId::Deepseek {
                self.apply_deepseek_credentials();
            }
            self.refresh_harness(id, None);
        }
    }

    /// Refresh one row; probe the wrapped `--version` command and, when disk
    /// state is inconclusive (or a turn just failed auth), the CLI status cmd.
    pub(super) async fn refresh_harness_async(&mut self, id: HarnessId) {
        let data_dir = self.shared.data_dir().to_path_buf();
        let rootfs = ubuntu_rootfs_dir(&data_dir);
        let mut status = None;
        if self.harness_installed(id) {
            if let Some(launcher) = self.shared.launcher() {
                if let Some(version) = harness::probe_version(&launcher, harness_bin(id)).await {
                    self.harness_info_mut(id).version = version;
                }
            }
            let on_disk = harness::is_signed_in(id, &rootfs, &data_dir);
            let auth_failed = self.harness_auth_failed.contains(&id);
            if !on_disk || auth_failed {
                if let Some(launcher) = self.shared.launcher() {
                    status = harness::probe_auth_status(&launcher, id).await;
                    if status == Some(true) {
                        harness::mark_verified(&data_dir, id);
                        self.harness_auth_failed.remove(&id);
                    }
                }
            }
        }
        self.refresh_harness(id, status);
    }

    /// Apply the resolved auth state to one installed harness row. Busy rows
    /// (`SigningIn` / `Installing`) are left alone so their setup text survives.
    fn refresh_harness(&mut self, id: HarnessId, status: Option<bool>) {
        let data_dir = self.shared.data_dir().to_path_buf();
        let rootfs = ubuntu_rootfs_dir(&data_dir);
        let pref = self.harness_prefs.get(id).clone();
        let auth_failed = self.harness_auth_failed.contains(&id);
        let info = self.harness_info_mut(id);
        info.permission_mode = pref.permission_mode;
        info.model_override = pref.model_override;
        if !ubuntu_ready(&data_dir) {
            info.installed = false;
            if info.state != HarnessState::Installing && info.state != HarnessState::SigningIn {
                info.state = HarnessState::NotInstalled;
                info.message = "Install Ubuntu 24.04 first".to_owned();
            }
            return;
        }
        let installed = harness_installed_at(&rootfs, id);
        info.installed = installed;
        if !installed {
            if info.state != HarnessState::Installing {
                info.state = HarnessState::NotInstalled;
                info.message = "CLI not installed".to_owned();
            }
            return;
        }
        if let Err(err) = harness::ensure_cli_symlink(&rootfs, harness_bin(id)) {
            log::warn!("cannot link {} into /usr/local/bin: {err}", harness_bin(id));
        }
        if info.state == HarnessState::SigningIn || info.state == HarnessState::Installing {
            return;
        }
        let on_disk = harness::is_signed_in(id, &rootfs, &data_dir);
        let (state, message) = resolve_auth(on_disk, status, auth_failed);
        info.state = state;
        info.message = message.to_owned();
    }

    /// A headless turn reported expired credentials: drop Ready, clear every
    /// verification marker and republish while keeping the row selectable.
    pub(super) async fn mark_harness_auth_required(&mut self, id: HarnessId) {
        self.harness_auth_failed.insert(id);
        let data_dir = self.shared.data_dir().to_path_buf();
        harness::clear_verified(&data_dir, id);
        let info = self.harness_info_mut(id);
        info.state = HarnessState::SignedOut;
        info.awaiting_code = false;
        info.login_url_ready = false;
        info.login_url.clear();
        info.message = "Sign-in required again · still selectable".to_owned();
        self.emit_harnesses().await;
    }

    /// A completed headless turn proved auth works: promote the row to Ready.
    pub(super) async fn mark_harness_verified(&mut self, id: HarnessId) {
        if matches!(
            self.harness_info_mut(id).state,
            HarnessState::SigningIn | HarnessState::Installing
        ) {
            return;
        }
        let data_dir = self.shared.data_dir().to_path_buf();
        harness::mark_verified(&data_dir, id);
        self.harness_auth_failed.remove(&id);
        let info = self.harness_info_mut(id);
        info.state = HarnessState::Ready;
        info.message = "Ready · Signed in".to_owned();
        self.emit_harnesses().await;
    }

    /// Apply one harness auxiliary event emitted by a background task.
    pub(super) async fn on_harness_aux(&mut self, event: AuxEvent) {
        match event {
            AuxEvent::HarnessLoginUrl { id, url } => {
                self.harness_urls.insert(id, url.clone());
                let info = self.harness_info_mut(id);
                info.login_url = url;
                info.login_url_ready = true;
                info.awaiting_code = true;
                info.message = "Open the sign-in page, then paste the confirmation code".to_owned();
                self.emit_harnesses().await;
            }
            AuxEvent::HarnessLog(log) => {
                self.emit(DaemonBody::HarnessLog(log)).await;
            }
            AuxEvent::HarnessInstallFinished { id, ok } => {
                if ok {
                    self.harness_info_mut(id).state = HarnessState::SignedOut;
                    self.harness_info_mut(id).installed = true;
                    self.harness_info_mut(id).update_available = false;
                    // Post-install/update: fresh `--version`, then models.
                    self.refresh_harness_async(id).await;
                    self.spawn_harness_model_discovery(id);
                } else {
                    let info = self.harness_info_mut(id);
                    info.state = HarnessState::Error;
                    info.message = "Install did not complete".to_owned();
                }
                self.emit_harnesses().await;
            }
            AuxEvent::HarnessLoginFinished { id, signed_in } => {
                self.harness_logins.remove(&id);
                self.harness_urls.remove(&id);
                if signed_in {
                    self.harness_auth_failed.remove(&id);
                }
                let info = self.harness_info_mut(id);
                info.login_url_ready = false;
                info.login_url.clear();
                info.awaiting_code = false;
                if signed_in {
                    info.state = HarnessState::Ready;
                    info.message = "Ready · Signed in".to_owned();
                } else {
                    info.state = HarnessState::SignedOut;
                    info.message = "Sign-in did not complete".to_owned();
                }
                // A completed sign-in unlocks the CLI's model table.
                if signed_in {
                    self.spawn_harness_model_discovery(id);
                    self.read_plan(id);
                }
                self.emit_harnesses().await;
            }
            AuxEvent::HarnessPlan { id, answer } => match answer {
                Ok(limits) => self.keep_plan(id, limits, true).await,
                Err(problem) => {
                    let plan = &mut self.harness_info_mut(id).plan;
                    plan.reading = false;
                    plan.problem = problem;
                    self.emit_harnesses().await;
                }
            },
            AuxEvent::HarnessUpdateAvailable { id, available } => {
                self.harness_info_mut(id).update_available = available;
                self.emit_harnesses().await;
            }
            AuxEvent::HarnessModelsDiscovered { id, models } => {
                if models.is_empty() {
                    return;
                }
                self.conv(ConvCmd::ReplaceHarnessModels {
                    harness: id.as_str().to_owned(),
                    models: models.clone(),
                });
                self.harness_info_mut(id).discovered_models = models;
                self.emit_harnesses().await;
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use mesa_proto::HarnessState;

    use super::resolve_auth;

    #[test]
    fn positive_status_wins_over_every_other_signal() {
        for (on_disk, auth_failed) in [(false, false), (false, true), (true, false), (true, true)] {
            let (state, message) = resolve_auth(on_disk, Some(true), auth_failed);
            assert_eq!(state, HarnessState::Ready);
            assert_eq!(message, "Ready · Signed in");
        }
    }

    #[test]
    fn auth_failure_beats_on_disk_and_negative_status() {
        for on_disk in [false, true] {
            for status in [None, Some(false)] {
                let (state, message) = resolve_auth(on_disk, status, true);
                assert_eq!(state, HarnessState::SignedOut);
                assert_eq!(message, "Sign-in required again · still selectable");
            }
        }
    }

    #[test]
    fn on_disk_credentials_sign_in_without_a_conflict() {
        for status in [None, Some(false)] {
            let (state, message) = resolve_auth(true, status, false);
            assert_eq!(state, HarnessState::Ready);
            assert_eq!(message, "Ready · Signed in");
        }
    }

    #[test]
    fn negative_status_is_signed_out_but_selectable() {
        let (state, message) = resolve_auth(false, Some(false), false);
        assert_eq!(state, HarnessState::SignedOut);
        assert_eq!(message, "CLI reports signed out · still selectable");
    }

    #[test]
    fn no_signal_is_unverified_but_installed() {
        let (state, message) = resolve_auth(false, None, false);
        assert_eq!(state, HarnessState::Unverified);
        assert_eq!(
            message,
            "Installed · sign-in not detected on disk (unverified)"
        );
    }
}

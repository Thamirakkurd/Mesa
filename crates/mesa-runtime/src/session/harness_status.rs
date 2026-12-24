//! Daemon-side harness status policy.
//!
//! Auth state is resolved from three independent signals — on-disk credentials,
//! the CLI's own status probe and in-memory auth failures from headless turns —
//! with one deterministic precedence. An installed harness is never hidden from
//! the model picker: without a positive signal it is merely `Unverified`.

use std::fs;
use std::path::{Path, PathBuf};

use mesa_proto::{DaemonBody, HarnessId, HarnessInfo, HarnessState, LoginStep};

use super::harness_ops::{harness_bin, harness_installed_at};
use super::{AuxEvent, Session};
use crate::conv_writer::ConvCmd;
use crate::harness::{self, LoginCommand};
use crate::ubuntu::{ubuntu_ready, ubuntu_rootfs_dir};

/// Where the version of a CLI is kept between two starts of Mesa.
fn version_file(data_dir: &Path, id: HarnessId) -> PathBuf {
    data_dir
        .join("harness")
        .join(format!("{}.version", id.as_str()))
}

/// Nothing of a sign-in stays behind.
pub(super) fn end_login(info: &mut HarnessInfo) {
    info.login = LoginStep::default();
    info.login_url.clear();
    info.question.clear();
}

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
        (HarnessState::SignedOut, "It asks for a new sign-in")
    } else if on_disk {
        (HarnessState::Ready, "Ready · Signed in")
    } else if status == Some(false) {
        (HarnessState::SignedOut, "")
    } else {
        (HarnessState::Unverified, "")
    }
}

impl Session {
    /// Cheap existence/credential check at cold start; no version or CLI probe.
    pub(super) fn refresh_all_harnesses(&mut self) {
        for id in HarnessId::ALL {
            if id == HarnessId::Deepseek {
                self.apply_deepseek_credentials();
            }
            // The version from the last look, until somebody looks again.
            let kept = fs::read_to_string(version_file(self.shared.data_dir(), id));
            self.harness_info_mut(id).version = kept.unwrap_or_default().trim().to_owned();
            self.refresh_harness(id, None);
        }
    }

    /// Look at one CLI again. What the disk says shows at once. The CLI itself is asked for its
    /// version, and for its sign-in when the disk does not prove one, beside the chats.
    pub(super) fn look_at_harness(&mut self, id: HarnessId) {
        // The user can sign in elsewhere, as in the terminal, while a sign-in is open here.
        self.harness_input(id, LoginCommand::Check);
        self.refresh_harness(id, None);
        let launcher = self
            .shared
            .launcher()
            .filter(|_| self.harness_installed(id));
        let Some(launcher) = launcher else {
            return;
        };
        let data_dir = self.shared.data_dir();
        let on_disk = harness::is_signed_in(id, &ubuntu_rootfs_dir(data_dir), data_dir);
        let ask = !on_disk || self.harness_auth_failed.contains(&id);
        let tx = self.aux_tx.clone();
        tokio::spawn(async move {
            let version = harness::probe_version(&launcher, harness_bin(id)).await;
            let signed_in = match ask {
                true => harness::probe_auth_status(&launcher, id).await,
                false => None,
            };
            let _ = tx.send(AuxEvent::HarnessProbed {
                id,
                version,
                signed_in,
            });
        });
    }

    fn on_harness_probed(
        &mut self,
        id: HarnessId,
        version: Option<String>,
        signed_in: Option<bool>,
    ) {
        if let Some(version) = version {
            let path = version_file(self.shared.data_dir(), id);
            let folder = path.parent().unwrap_or(&path);
            let kept = fs::create_dir_all(folder).and_then(|()| fs::write(&path, &version));
            if let Err(err) = kept {
                log::warn!("the version of a CLI could not be kept: {err}");
            }
            self.harness_info_mut(id).version = version;
        }
        if signed_in == Some(true) {
            harness::mark_verified(self.shared.data_dir(), id);
            self.harness_auth_failed.remove(&id);
        }
        self.refresh_harness(id, signed_in);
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
                info.message.clear();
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
        end_login(info);
        info.message = "It asks for a new sign-in".to_owned();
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
                info.login = LoginStep::Page;
                info.question.clear();
                info.message.clear();
                self.emit_harnesses().await;
            }
            AuxEvent::HarnessAsks { id, question } => {
                self.harness_info_mut(id).question = question;
                self.emit_harnesses().await;
            }
            AuxEvent::HarnessProbed {
                id,
                version,
                signed_in,
            } => {
                self.on_harness_probed(id, version, signed_in);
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
                    self.look_at_harness(id);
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
                end_login(info);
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
                Ok(limits) => {
                    // Numbers of an account prove the sign-in.
                    let proven = !limits.is_empty();
                    self.keep_plan(id, limits, true).await;
                    if proven && self.harness_info_mut(id).state != HarnessState::Ready {
                        self.mark_harness_verified(id).await;
                    }
                }
                Err(problem) => {
                    let plan = &mut self.harness_info_mut(id).plan;
                    plan.reading = false;
                    plan.problem = problem.text;
                    match problem.signed_out {
                        true => self.mark_harness_auth_required(id).await,
                        false => self.emit_harnesses().await,
                    }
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
    use std::sync::Arc;

    use mesa_proto::{HarnessId, HarnessState, PlanLimit};

    use super::resolve_auth;
    use crate::harness::PlanProblem;
    use crate::session::{AuxEvent, Session};
    use crate::shared::Shared;
    use crate::transport::RecordingTransport;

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
                assert_eq!(message, "It asks for a new sign-in");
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
        assert_eq!(message, "");
    }

    #[test]
    fn no_signal_is_unverified_but_installed() {
        let (state, message) = resolve_auth(false, None, false);
        assert_eq!(state, HarnessState::Unverified);
        assert_eq!(message, "");
    }

    /// Claude can be signed out while an old mark on the disk says something else.
    #[tokio::test]
    async fn a_cli_that_tells_no_usage_without_a_sign_in_asks_for_one() {
        let dir = tempfile::tempdir().expect("tempdir");
        let transport = Arc::new(RecordingTransport::new());
        let shared = Arc::new(Shared::new(transport, dir.path().to_path_buf()));
        let (writer, _) = std::sync::mpsc::channel();
        let (outbound, _kept) = tokio::sync::mpsc::channel(64);
        let mut session = Session::new(shared, writer, outbound);
        let id = HarnessId::Claude;
        session.harness_info_mut(id).installed = true;
        session.harness_info_mut(id).state = HarnessState::Ready;

        let answer = Err(PlanProblem {
            text: "Claude is signed out.".to_owned(),
            signed_out: true,
        });
        let event = AuxEvent::HarnessPlan { id, answer };
        session.on_harness_aux(event).await;
        let info = session.harness_info_mut(id);
        assert_eq!(info.state, HarnessState::SignedOut);
        assert_eq!(info.plan.problem, "Claude is signed out.");

        let answer = Ok(vec![PlanLimit::default()]);
        let event = AuxEvent::HarnessPlan { id, answer };
        session.on_harness_aux(event).await;
        let info = session.harness_info_mut(id);
        assert_eq!(info.state, HarnessState::Ready);
        assert!(info.plan.problem.is_empty());
    }
}

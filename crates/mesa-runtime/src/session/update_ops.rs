//! APK self-updater actor operations: check, download, verify and install.
//!
//! All network work runs in spawned tasks. Only non-secret status reaches the
//! UI; the GitHub PAT stays in the daemon vault and never enters a frame.

use std::path::PathBuf;

use mesa_proto::{DaemonBody, UpdateStage, UpdateStatus};

use super::{AuxEvent, Session};
use crate::config::{app_version_code, APP_VERSION_NAME, DAEMON_SHA};
use crate::update::{download_apk, fetch_latest, fetch_sums, is_newer, parse_sha256sums, verify};

const APK_NAME: &str = "mesa-arm64.apk";
const CHANGELOG_LIMIT: usize = 4000;

/// Build a status from the current snapshot with a new stage and message.
fn staged(base: &UpdateStatus, stage: UpdateStage, message: impl Into<String>) -> UpdateStatus {
    UpdateStatus {
        stage,
        message: message.into(),
        bytes_done: 0,
        bytes_total: 0,
        percent: 0,
        ..base.clone()
    }
}

/// Keep release notes bounded before they reach the control lane.
fn changelog(text: &str) -> String {
    let text = text.trim();
    let cut = text
        .char_indices()
        .nth(CHANGELOG_LIMIT)
        .map(|(index, _)| index)
        .unwrap_or(text.len());
    text[..cut].to_owned()
}

impl Session {
    /// One cold-start check; renderer reattach never re-runs it.
    pub(super) async fn check_for_update(&mut self) {
        if matches!(
            self.update.stage,
            UpdateStage::Checking
                | UpdateStage::Downloading
                | UpdateStage::Verifying
                | UpdateStage::Installing
        ) {
            return;
        }
        self.publish(UpdateStage::Checking, "Checking for updates")
            .await;
        let client = self.http_client();
        let tx = self.aux_tx.clone();
        let pat = self
            .shared
            .provider_key("git_pat")
            .filter(|value| !value.is_empty());
        let base = self.update.clone();
        tokio::spawn(async move {
            match fetch_latest(&client, pat.as_deref()).await {
                Ok(rel) => {
                    let newer = is_newer(base.current_version_code, &rel);
                    let stage = if newer {
                        UpdateStage::Available
                    } else {
                        UpdateStage::UpToDate
                    };
                    let message = if newer {
                        format!("{} is available", rel.tag)
                    } else {
                        "Mesa is up to date".to_owned()
                    };
                    let mut status = staged(&base, stage, message);
                    status.latest_tag = rel.tag.clone();
                    status.latest_version_code = rel.version_code.unwrap_or(0);
                    status.changelog = changelog(&rel.body);
                    let _ = tx.send(AuxEvent::Update(status));
                    let _ = tx.send(AuxEvent::UpdateRelease(Some(rel)));
                }
                Err(err) => {
                    let msg = format!("Update check failed: {err}");
                    let status = staged(&base, UpdateStage::Idle, msg);
                    let _ = tx.send(AuxEvent::Update(status));
                    let _ = tx.send(AuxEvent::UpdateRelease(None));
                }
            }
        });
    }

    /// Download the verified asset into the app-private updates directory.
    pub(super) async fn download_update(&mut self) {
        if !matches!(
            self.update.stage,
            UpdateStage::Available | UpdateStage::Error
        ) {
            return;
        }
        let Some(rel) = self.latest_release.clone() else {
            self.publish(UpdateStage::Error, "Check for updates first")
                .await;
            return;
        };
        if rel.apk_url.is_empty() || rel.sums_url.is_empty() {
            self.publish(
                UpdateStage::Error,
                "Release is missing its APK or checksums",
            )
            .await;
            return;
        }
        self.publish(UpdateStage::Verifying, "Verifying release checksums")
            .await;
        let client = self.http_client();
        let tx = self.aux_tx.clone();
        let dest = self.update_path();
        let base = self.update.clone();
        tokio::spawn(async move {
            let sums = match fetch_sums(&client, &rel.sums_url).await {
                Ok(text) => parse_sha256sums(&text, APK_NAME),
                Err(err) => {
                    let msg = format!("Checksum fetch failed: {err}");
                    send_status(&tx, &base, UpdateStage::Error, msg);
                    return;
                }
            };
            let Some(expected) = sums else {
                send_status(&tx, &base, UpdateStage::Error, "APK checksum not found");
                return;
            };
            let progress_tx = tx.clone();
            let progress_base = base.clone();
            let mut last = u8::MAX;
            let mut progress = move |done: u64, total: u64| {
                let percent = if total > 0 {
                    done.saturating_mul(100).div_ceil(total).min(100) as u8
                } else {
                    0
                };
                if percent != last {
                    last = percent;
                    let mut status = staged(
                        &progress_base,
                        UpdateStage::Downloading,
                        "Downloading update",
                    );
                    status.bytes_done = done;
                    status.bytes_total = total;
                    status.percent = percent;
                    let _ = progress_tx.send(AuxEvent::Update(status));
                }
            };
            if let Err(err) = download_apk(&client, &rel.apk_url, &dest, &mut progress).await {
                let msg = format!("Download failed: {err}");
                send_status(&tx, &base, UpdateStage::Error, msg);
                return;
            }
            match verify(&dest, &expected).await {
                Ok(()) => {
                    send_status(
                        &tx,
                        &base,
                        UpdateStage::Ready,
                        "Update verified — ready to install",
                    );
                }
                Err(err) => {
                    let msg = format!("Verification failed: {err}");
                    send_status(&tx, &base, UpdateStage::Error, msg);
                }
            }
        });
    }

    /// Hand the verified APK to the Android PackageInstaller flow.
    pub(super) async fn install_update(&mut self) {
        if self.update.stage != UpdateStage::Ready {
            return;
        }
        let path = self.update_path();
        if !path.exists() {
            self.publish(UpdateStage::Error, "Verified APK is missing")
                .await;
            return;
        }
        let payload = path.to_string_lossy().into_owned();
        if let Err(err) = self
            .shared
            .transport
            .host_request("install_update", &payload)
        {
            self.publish(UpdateStage::Error, format!("Install request failed: {err}"))
                .await;
            return;
        }
        self.publish(UpdateStage::Installing, "Installing update")
            .await;
    }

    /// Apply a host-reported action result; `update` also moves the stage.
    pub(super) async fn on_host_notice(&mut self, scope: &str, ok: bool, text: String) {
        if scope != "update" {
            self.emit_notice(scope, ok, text).await;
            return;
        }
        self.update.stage = if ok {
            UpdateStage::Idle
        } else {
            UpdateStage::Error
        };
        self.update.message = text;
        self.emit(DaemonBody::UpdateStatus(self.update.clone()))
            .await;
    }

    /// Absolute destination of the app-private update APK.
    fn update_path(&self) -> PathBuf {
        self.shared.data_dir().join("updates").join(APK_NAME)
    }

    /// Set a stage locally and publish it immediately.
    async fn publish(&mut self, stage: UpdateStage, message: impl Into<String>) {
        let status = staged(&self.update, stage, message);
        self.update = status.clone();
        self.emit(DaemonBody::UpdateStatus(status)).await;
    }
}

/// Send one background status event without touching any secret value.
fn send_status(
    tx: &tokio::sync::mpsc::UnboundedSender<AuxEvent>,
    base: &UpdateStatus,
    stage: UpdateStage,
    message: impl Into<String>,
) {
    let _ = tx.send(AuxEvent::Update(staged(base, stage, message)));
}

/// Seed the version fields before the first network check.
pub(super) fn seed_status() -> UpdateStatus {
    UpdateStatus {
        current_version_code: app_version_code(),
        current_version_name: APP_VERSION_NAME.to_owned(),
        current_sha: DAEMON_SHA.to_owned(),
        ..UpdateStatus::default()
    }
}

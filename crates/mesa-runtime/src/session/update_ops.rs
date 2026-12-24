//! APK self-updater actor operations: check, download, verify and install.
//!
//! All network work runs in spawned tasks. Only non-secret status reaches the
//! UI; the GitHub PAT stays in the daemon vault and never enters a frame.

use std::path::{Path, PathBuf};

use mesa_proto::{DaemonBody, UpdateStage, UpdateStatus};
use reqwest::Client;
use tokio::sync::mpsc::UnboundedSender;

use super::{AuxEvent, Session};
use crate::config::{app_version_code, APP_VERSION_NAME, DAEMON_SHA};
use crate::update::{
    apk_name_for, build_update_client, download_apk, fetch_release, fetch_sums, is_newer_for,
    parse_sha256sums, verify, ReleaseInfo, ReleaseLookup, REPO_API,
};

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

/// Translate a parsed release into the status shown in Diagnostics.
fn release_status(base: &UpdateStatus, rel: &ReleaseInfo, dev_flavor: bool) -> UpdateStatus {
    let newer = is_newer_for(base.current_version_code, rel, dev_flavor);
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
    let mut status = staged(base, stage, message);
    status.latest_tag = rel.tag.clone();
    status.latest_version_code = rel.version_code.unwrap_or(0);
    status.changelog = changelog(&rel.body);
    status
}

/// Prefer authenticated API asset URLs when a PAT is available; the APK is
/// the running package's: `mesa-arm64.apk`, or the legacy `mesa-dev-arm64.apk`
/// that only a retired `.dev` install and historical releases still use.
fn asset_urls(rel: &ReleaseInfo, use_api: bool, dev_flavor: bool) -> (String, String) {
    let sums = if use_api && !rel.sums_api_url.is_empty() {
        &rel.sums_api_url
    } else {
        &rel.sums_url
    };
    let api_apk = rel.apk_api_url_for(dev_flavor);
    let apk = if use_api && !api_apk.is_empty() {
        api_apk
    } else {
        rel.apk_browser_url(dev_flavor)
    };
    (sums.clone(), apk.to_owned())
}

/// Resolve the expected checksum; `Err(())` means an error status was sent.
///
/// Verification is mandatory: a release without a checksum manifest (or
/// without this APK's entry) is refused rather than installed unverified.
async fn fetch_expected(
    client: &Client,
    sums_url: &str,
    apk_name: &str,
    pat: Option<&str>,
    tx: &UnboundedSender<AuxEvent>,
    base: &UpdateStatus,
) -> Result<String, ()> {
    if sums_url.is_empty() {
        send_status(
            tx,
            base,
            UpdateStage::Error,
            "Release has no SHA256SUMS.txt — refusing unverified install",
        );
        return Err(());
    }
    match fetch_sums(client, sums_url, pat).await {
        Ok(text) => match parse_sha256sums(&text, apk_name) {
            Some(expected) => Ok(expected),
            None => {
                send_status(tx, base, UpdateStage::Error, "APK checksum not found");
                Err(())
            }
        },
        Err(err) => {
            let msg = format!("Checksum fetch failed: {err}");
            send_status(tx, base, UpdateStage::Error, msg);
            Err(())
        }
    }
}

/// Fetch checksums, download and verify the APK without touching any secret.
///
/// The checksum entry name is the destination file name, which
/// `update_path` already set to this flavor's APK asset name.
async fn download_job(
    client: &Client,
    sums_url: &str,
    apk_url: &str,
    pat: Option<&str>,
    dest: &Path,
    tx: &UnboundedSender<AuxEvent>,
    base: &UpdateStatus,
) {
    let apk_name = dest
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("");
    let expected = match fetch_expected(client, sums_url, apk_name, pat, tx, base).await {
        Ok(expected) => expected,
        Err(()) => return,
    };
    // A previously downloaded APK that still matches the published checksum
    // (e.g. after returning from the install-permission settings screen)
    // is reused instead of downloaded again. `verify` deletes mismatches.
    let reusable = dest.exists() && verify(dest, &expected).await.is_ok();
    if reusable {
        send_status(
            tx,
            base,
            UpdateStage::Ready,
            "Update verified — ready to install",
        );
        return;
    }
    let mut progress = progress_sender(tx, base);
    if let Err(err) = download_apk(client, apk_url, pat, dest, &mut progress).await {
        let msg = format!("Download failed: {err}");
        send_status(tx, base, UpdateStage::Error, msg);
        return;
    }
    send_status(tx, base, UpdateStage::Verifying, "Verifying SHA-256");
    match verify(dest, &expected).await {
        Ok(()) => send_status(
            tx,
            base,
            UpdateStage::Ready,
            "Update verified — ready to install",
        ),
        Err(err) => send_status(
            tx,
            base,
            UpdateStage::Error,
            format!("Verification failed: {err}"),
        ),
    }
}

/// `Downloading X / Y MB`, or a bare label while the total is unknown.
fn download_message(done: u64, total: u64) -> String {
    if total == 0 {
        "Downloading…".to_owned()
    } else {
        format!(
            "Downloading {:.1} / {:.1} MB",
            done as f64 / 1_048_576.0,
            total as f64 / 1_048_576.0,
        )
    }
}

/// Progress callback that only emits a status when the percentage changes.
fn progress_sender(
    tx: &UnboundedSender<AuxEvent>,
    base: &UpdateStatus,
) -> impl FnMut(u64, u64) + Send + 'static {
    let tx = tx.clone();
    let base = base.clone();
    let mut last = u8::MAX;
    move |done: u64, total: u64| {
        let percent = if total > 0 {
            done.saturating_mul(100).div_ceil(total).min(100) as u8
        } else {
            0
        };
        if percent != last {
            last = percent;
            let message = download_message(done, total);
            let mut status = staged(&base, UpdateStage::Downloading, message);
            status.bytes_done = done;
            status.bytes_total = total;
            status.percent = percent;
            let _ = tx.send(AuxEvent::Update(status));
        }
    }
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
        self.publish(UpdateStage::Checking, "Checking…").await;
        let client = build_update_client();
        let tx = self.aux_tx.clone();
        let pat = self
            .shared
            .provider_key("git_pat")
            .filter(|value| !value.is_empty());
        let dev_flavor = self.shared.is_dev_flavor();
        let base = self.update.clone();
        tokio::spawn(async move {
            match fetch_release(&client, REPO_API, pat.as_deref(), dev_flavor).await {
                Ok(ReleaseLookup::Found(rel)) => {
                    let status = release_status(&base, &rel, dev_flavor);
                    let _ = tx.send(AuxEvent::Update(status));
                    let _ = tx.send(AuxEvent::UpdateRelease(Some(rel)));
                }
                Ok(ReleaseLookup::NoReleases) => {
                    let status = staged(&base, UpdateStage::UpToDate, "No published releases yet");
                    let _ = tx.send(AuxEvent::Update(status));
                    let _ = tx.send(AuxEvent::UpdateRelease(None));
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
        let dev_flavor = self.shared.is_dev_flavor();
        if !rel.has_apk(dev_flavor) {
            self.publish(UpdateStage::Error, "Release is missing this flavor's APK")
                .await;
            return;
        }
        self.publish(UpdateStage::Downloading, "Downloading…").await;
        let client = build_update_client();
        let tx = self.aux_tx.clone();
        let dest = self.update_path();
        let base = self.update.clone();
        let pat = self
            .shared
            .provider_key("git_pat")
            .filter(|value| !value.is_empty());
        let (sums_url, apk_url) = asset_urls(&rel, pat.is_some(), dev_flavor);
        tokio::spawn(async move {
            download_job(
                &client,
                &sums_url,
                &apk_url,
                pat.as_deref(),
                &dest,
                &tx,
                &base,
            )
            .await;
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
        self.publish(UpdateStage::Installing, "Installing").await;
    }

    /// Apply a host-reported action result; `update` also moves the stage.
    pub(super) async fn on_host_notice(&mut self, scope: &str, ok: bool, text: String) {
        if scope == super::own_tasks_ops::SCOPE {
            self.on_own_tasks_ready().await;
            return;
        }
        if scope == super::build_ops::SCOPE {
            self.on_test_app_notice(ok, text).await;
            return;
        }
        if scope == super::build_ops::THERE {
            self.on_test_app_there(ok, &text).await;
            return;
        }
        if scope != "update" {
            self.emit_notice(scope, ok, text).await;
            return;
        }
        // Without words the user said no to Android's question.
        self.update.stage = if ok || text.is_empty() {
            UpdateStage::Idle
        } else {
            UpdateStage::Error
        };
        self.update.message = text;
        self.emit(DaemonBody::UpdateStatus(self.update.clone()))
            .await;
    }

    /// Absolute destination of the app-private update APK for this flavor.
    fn update_path(&self) -> PathBuf {
        self.shared
            .data_dir()
            .join("updates")
            .join(apk_name_for(self.shared.is_dev_flavor()))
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

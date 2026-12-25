//! APK self-updater actor operations: check, download, verify and install.
//!
//! All network work runs in spawned tasks. Only non-secret status reaches the
//! UI; the GitHub PAT stays in the daemon vault and never enters a frame.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use mesa_proto::{DaemonBody, UpdateStage, UpdateStatus};
use reqwest::Client;
use tokio::sync::mpsc::UnboundedSender;

use super::{AuxEvent, Session};
use crate::config::{app_version_code, app_version_name, DAEMON_SHA};
use crate::pilot::{apps, rish};
use crate::shared::Shared;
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

    /// Install the verified update APK via Shizuku when connected, else the Android installer.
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
        if let Err(err) = self.start_app_install("install_update", "update", "Download", path) {
            self.publish(UpdateStage::Error, format!("Install request failed: {err}"))
                .await;
            return;
        }
        self.publish(UpdateStage::Installing, "Installing").await;
    }

    /// Install an APK inside `data_dir/updates` using Shizuku when connected, falling back to
    /// the Android host installer when Shizuku is unavailable or fails.
    pub(super) fn start_app_install(
        &self,
        host_kind: &'static str,
        scope: &'static str,
        again: &'static str,
        path: PathBuf,
    ) -> Result<(), String> {
        if !self.shared.pilot().status().state.connected() {
            let payload = path.to_string_lossy().into_owned();
            return self
                .shared
                .transport
                .host_request(host_kind, &payload)
                .map_err(|err| err.to_string());
        }
        let shared = Arc::clone(&self.shared);
        let tx = self.aux_tx.clone();
        tokio::spawn(async move {
            install_via_shizuku_or_fallback(shared, tx, host_kind, scope, again, path).await;
        });
        Ok(())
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
        current_version_name: app_version_name(),
        current_sha: DAEMON_SHA.to_owned(),
        ..UpdateStatus::default()
    }
}

/// Check that `path` is a regular file inside `<data_dir>/updates`.
fn confined_apk(data_dir: &Path, path: &Path) -> Result<PathBuf, String> {
    let allowed = data_dir
        .join("updates")
        .canonicalize()
        .map_err(|err| err.to_string())?;
    let apk = path.canonicalize().map_err(|err| err.to_string())?;
    if !apk.starts_with(&allowed) || !apk.is_file() {
        return Err("The app is outside of Mesa's storage".to_owned());
    }
    Ok(apk)
}

async fn read_update_apk(data_dir: &Path, path: &Path) -> Result<Vec<u8>, String> {
    let apk = confined_apk(data_dir, path)?;
    let meta = tokio::fs::metadata(&apk)
        .await
        .map_err(|err| format!("APK is missing: {err}"))?;
    if meta.len() > apps::MAX_APK_BYTES {
        return Err("APK exceeds the 512 MiB install limit".to_owned());
    }
    let bytes = tokio::fs::read(&apk)
        .await
        .map_err(|err| format!("Cannot read APK: {err}"))?;
    if bytes.len() as u64 > apps::MAX_APK_BYTES {
        return Err("APK exceeds the 512 MiB install limit".to_owned());
    }
    Ok(bytes)
}

async fn install_via_shizuku_or_fallback(
    shared: Arc<Shared>,
    tx: UnboundedSender<AuxEvent>,
    host_kind: &'static str,
    scope: &'static str,
    again: &'static str,
    path: PathBuf,
) {
    let payload = path.to_string_lossy().into_owned();
    let bytes = match read_update_apk(shared.data_dir(), &path).await {
        Ok(bytes) => bytes,
        Err(text) => {
            let _ = tx.send(AuxEvent::InstallResult {
                scope,
                ok: false,
                text,
            });
            return;
        }
    };
    let pilot = shared.pilot();
    let call = pilot.begin_call();
    let result = pilot
        .run_stdin(
            &call,
            &apps::install_apk_stdin_command(),
            bytes,
            rish::INSTALL_TIMEOUT,
        )
        .await;
    match result {
        Ok(output) if output.ok() => {
            let _ = tx.send(AuxEvent::InstallResult {
                scope,
                ok: true,
                text: "Installed".to_owned(),
            });
            return;
        }
        Ok(output) if apps::is_update_incompatible(&output.combined()) => {
            let text = format!(
                "An older one from elsewhere is on the phone. Remove it, then tap {again} again"
            );
            let _ = tx.send(AuxEvent::InstallResult {
                scope,
                ok: false,
                text,
            });
            return;
        }
        Ok(output) => {
            log::warn!(
                "Shizuku install failed for {scope} (exit {}), falling back to Android installer",
                output.code
            );
        }
        Err(err) => {
            log::warn!(
                "Shizuku install unavailable for {scope} ({err}), falling back to Android installer"
            );
        }
    }
    if let Err(err) = shared.transport.host_request(host_kind, &payload) {
        let _ = tx.send(AuxEvent::InstallResult {
            scope,
            ok: false,
            text: format!("Install request failed: {err}"),
        });
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::PathBuf;
    use std::sync::Arc;
    use std::time::Duration;

    use mesa_proto::{ShizukuState, ShizukuStatus};
    use tokio::sync::mpsc;
    use tokio_util::sync::CancellationToken;

    use super::{confined_apk, install_via_shizuku_or_fallback};
    use crate::pilot::rish::{RishFuture, RishOutput, RishRunner, DEFAULT_APP_ID};
    use crate::pilot::PilotService;
    use crate::session::AuxEvent;
    use crate::shared::Shared;
    use crate::transport::RecordingTransport;

    struct FakeRish {
        result: Result<RishOutput, String>,
    }

    impl RishRunner for FakeRish {
        fn run_shell<'a>(
            &'a self,
            _cmd: &'a str,
            _cancel: &'a CancellationToken,
        ) -> RishFuture<'a> {
            Box::pin(async {
                Ok(RishOutput {
                    code: 0,
                    stdout: Vec::new(),
                    stderr: String::new(),
                })
            })
        }

        fn run_shell_stdin<'a>(
            &'a self,
            _cmd: &'a str,
            _stdin: Vec<u8>,
            _timeout: Duration,
            _cancel: &'a CancellationToken,
        ) -> RishFuture<'a> {
            let result = self.result.clone();
            Box::pin(async move { result })
        }
    }

    fn setup(
        result: Result<RishOutput, String>,
    ) -> (
        tempfile::TempDir,
        Arc<Shared>,
        Arc<RecordingTransport>,
        PathBuf,
    ) {
        let dir = tempfile::tempdir().unwrap();
        let updates = dir.path().join("updates");
        fs::create_dir_all(&updates).unwrap();
        let apk = updates.join("test-app.apk");
        fs::write(&apk, b"fake-apk").unwrap();
        let transport = Arc::new(RecordingTransport::new());
        let pilot = Arc::new(PilotService::with_runner(
            dir.path(),
            DEFAULT_APP_ID,
            Arc::new(FakeRish { result }),
        ));
        pilot.set_status(ShizukuStatus {
            state: ShizukuState::Connected,
            ..ShizukuStatus::default()
        });
        let shared = Arc::new(Shared::with_pilot(
            transport.clone(),
            dir.path().to_path_buf(),
            pilot,
        ));
        (dir, shared, transport, apk)
    }

    #[tokio::test]
    async fn shizuku_install_reports_success_without_host_request() {
        let (_dir, shared, transport, apk) = setup(Ok(RishOutput {
            code: 0,
            stdout: b"Success\n".to_vec(),
            stderr: String::new(),
        }));
        let (tx, mut rx) = mpsc::unbounded_channel();
        install_via_shizuku_or_fallback(shared, tx, "install_app", "test_app", "Install", apk)
            .await;
        assert!(transport.host_requests().is_empty());
        assert!(matches!(
            rx.recv().await,
            Some(AuxEvent::InstallResult {
                scope: "test_app",
                ok: true,
                text,
            }) if text == "Installed"
        ));
    }

    #[tokio::test]
    async fn shizuku_signature_mismatch_reports_conflict_without_fallback() {
        let (_dir, shared, transport, apk) = setup(Ok(RishOutput {
            code: 1,
            stdout: b"Failure [INSTALL_FAILED_UPDATE_INCOMPATIBLE]\n".to_vec(),
            stderr: String::new(),
        }));
        let (tx, mut rx) = mpsc::unbounded_channel();
        install_via_shizuku_or_fallback(shared, tx, "install_update", "update", "Download", apk)
            .await;
        assert!(transport.host_requests().is_empty());
        assert!(matches!(
            rx.recv().await,
            Some(AuxEvent::InstallResult {
                scope: "update",
                ok: false,
                text,
            }) if text.contains("tap Download again")
        ));
    }

    #[tokio::test]
    async fn shizuku_failure_falls_back_to_host_installer() {
        let (_dir, shared, transport, apk) = setup(Err("Shizuku stopped".to_owned()));
        let (tx, mut rx) = mpsc::unbounded_channel();
        let expected = apk.to_string_lossy().into_owned();
        install_via_shizuku_or_fallback(shared, tx, "install_app", "test_app", "Install", apk)
            .await;
        assert_eq!(
            transport.host_requests(),
            vec![("install_app".to_owned(), expected)]
        );
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn outside_apk_path_is_rejected() {
        let dir = tempfile::tempdir().unwrap();
        let updates = dir.path().join("updates");
        fs::create_dir_all(&updates).unwrap();
        let inside = updates.join("a.apk");
        let outside = dir.path().join("b.apk");
        fs::write(&inside, b"x").unwrap();
        fs::write(&outside, b"x").unwrap();
        assert!(confined_apk(dir.path(), &inside).is_ok());
        assert!(confined_apk(dir.path(), &outside).is_err());
    }
}

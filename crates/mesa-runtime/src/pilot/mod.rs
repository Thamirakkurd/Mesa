//! First-party `mesa-pilot` MCP server: Android control through Shizuku.
//!
//! Every command runs on the **Android host side** through `rish`. The guest
//! Ubuntu PRoot never touches raw Binder: it speaks newline-delimited JSON-RPC
//! to [`bridge`], which calls back into this module. [`PilotService`] also owns
//! the foreground-stop safeguard: one rotated [`CancellationToken`] plus a
//! live in-flight counter, so Mesa's Stop button (or the notification Stop
//! action) kills the running `rish` process group immediately.

pub mod apps;
pub mod bridge;
pub mod burst;
pub mod ci_tools;
pub mod input;
pub mod mcp;
pub mod paths;
pub mod rish;
pub mod ui_tree;
pub mod vision;

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use mesa_proto::ShizukuStatus;
use tokio_util::sync::CancellationToken;

use self::rish::{HostRishRunner, RishOutput, RishRunner};
use self::ui_tree::UiElement;

pub use self::rish::{CAPTURE_TIMEOUT, INSTALL_TIMEOUT};

/// App-private state for the Android host automation plane.
pub struct PilotService {
    data_dir: PathBuf,
    app_id: Mutex<String>,
    runner: Arc<dyn RishRunner>,
    /// Serializes every `rish` invocation so concurrent tool calls (or a
    /// burst capture plus a UI dump) can never collide on the host side.
    /// Provisioning/status probes bypass it on purpose.
    rish_lock: tokio::sync::Mutex<()>,
    /// Cancelled by [`PilotService::stop_active`] and rotated afterwards.
    cancel: Mutex<CancellationToken>,
    /// Number of MCP tool calls currently executing.
    active_calls: AtomicU32,
    /// Latest parsed `ui_snapshot`, used to resolve `tap(ref_id)`.
    snapshot: Mutex<Option<Vec<UiElement>>>,
    status: Mutex<ShizukuStatus>,
    /// Vault GitHub token mirrored here for the closed-loop CI tools.
    ///
    /// Pushed by the session whenever the `git_pat` vault entry is set,
    /// cleared or loaded at startup. Never logged, never framed to the UI:
    /// only [`Self::has_github_token`] is safe to surface as state.
    github_token: Mutex<String>,
    /// HTTP client for GitHub API/asset calls on the CI tools.
    ///
    /// Built with the updater redirect policy, so `Authorization` is dropped
    /// on cross-origin redirects to signed asset/log URLs.
    http: reqwest::Client,
    /// Active project's GitHub origin (`owner/repo` or URL), pushed by the
    /// session; the CI tools' default repository when none is passed.
    default_repo: Mutex<String>,
}

impl PilotService {
    /// Service with the real Android host runner under `data_dir`.
    pub fn new(data_dir: &Path, app_id: &str) -> Self {
        let runner: Arc<dyn RishRunner> = Arc::new(HostRishRunner::new(rish::rish_path(data_dir)));
        Self::with_runner(data_dir, app_id, runner)
    }

    /// Service with an injected runner (host tests use a mock).
    pub fn with_runner(data_dir: &Path, app_id: &str, runner: Arc<dyn RishRunner>) -> Self {
        if let Err(err) = rish::ensure_shizuku_files(data_dir, app_id) {
            log::warn!("could not prepare the Shizuku bridge: {err}");
        }
        let status = rish::initial_status(data_dir);
        Self {
            data_dir: data_dir.to_path_buf(),
            app_id: Mutex::new(app_id.to_owned()),
            runner,
            rish_lock: tokio::sync::Mutex::new(()),
            cancel: Mutex::new(CancellationToken::new()),
            active_calls: AtomicU32::new(0),
            snapshot: Mutex::new(None),
            status: Mutex::new(status),
            github_token: Mutex::new(String::new()),
            http: crate::update::build_update_client(),
            default_repo: Mutex::new(String::new()),
        }
    }

    /// App-private root shared with the daemon.
    pub fn data_dir(&self) -> &Path {
        &self.data_dir
    }

    /// Application id reported by the Android host (`com.thamir.mesa[.dev]`).
    pub fn app_id(&self) -> String {
        self.app_id
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Runner used by every tool call.
    pub fn runner(&self) -> Arc<dyn RishRunner> {
        Arc::clone(&self.runner)
    }

    /// Directory holding staged screenshots.
    pub fn screenshot_dir(&self) -> PathBuf {
        self.data_dir.join("pilot").join("screenshots")
    }

    /// Latest non-secret Shizuku bridge status.
    pub fn status(&self) -> ShizukuStatus {
        self.status
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Replace the cached bridge status.
    pub fn set_status(&self, status: ShizukuStatus) {
        *self.status.lock().unwrap_or_else(PoisonError::into_inner) = status;
    }

    /// Mirror the vault GitHub token for the CI tools (empty clears it).
    ///
    /// The value is trimmed and stored in memory only; callers must never
    /// log it or frame it to the UI. CI tool results pass through token
    /// redaction before leaving `pilot::ci_tools`.
    pub fn set_github_token(&self, token: &str) {
        *self.github_token.lock().unwrap_or_else(PoisonError::into_inner) =
            token.trim().to_owned();
    }

    /// Clone of the mirrored GitHub token for API-host requests only.
    pub fn github_token(&self) -> String {
        self.github_token
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Whether a GitHub token is mirrored, without exposing the value.
    pub fn has_github_token(&self) -> bool {
        !self.github_token().is_empty()
    }

    /// HTTP client used by the closed-loop CI tools.
    pub fn http_client(&self) -> &reqwest::Client {
        &self.http
    }

    /// Remember the active project's GitHub origin as the CI default repo.
    ///
    /// Empty clears the default (for example when General is selected).
    pub fn set_default_repo(&self, repo: &str) {
        *self.default_repo.lock().unwrap_or_else(PoisonError::into_inner) =
            repo.trim().to_owned();
    }

    /// The CI default repository (`owner/repo` or URL), possibly empty.
    pub fn default_repo(&self) -> String {
        self.default_repo
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Whether at least one tool call is running right now.
    pub fn is_active(&self) -> bool {
        self.active_calls.load(Ordering::SeqCst) > 0
    }

    /// Rewrite the generated `rish` script for a new application id.
    pub fn set_app_id(&self, app_id: &str) {
        if !rish::valid_app_id(app_id) {
            log::warn!("ignoring invalid application id from the host");
            return;
        }
        *self.app_id.lock().unwrap_or_else(PoisonError::into_inner) = app_id.to_owned();
        if let Err(err) = rish::ensure_rish_script(&rish::shizuku_dir(&self.data_dir), app_id) {
            log::warn!("could not rewrite the rish script: {err}");
        }
        self.set_status(rish::initial_status(&self.data_dir));
    }

    /// Cache the newest parsed UI snapshot for `tap(ref_id)` resolution.
    pub fn cache_snapshot(&self, elements: Vec<UiElement>) {
        *self.snapshot.lock().unwrap_or_else(PoisonError::into_inner) = Some(elements);
    }

    /// Latest cached UI snapshot, if `ui_snapshot` has run.
    pub fn cached_snapshot(&self) -> Option<Vec<UiElement>> {
        self.snapshot
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Hide the pilot progress overlay for the duration of a capture.
    ///
    /// Section 4 stub: the `TYPE_APPLICATION_OVERLAY` pill (Section 6) does
    /// not exist yet, so this is intentionally a no-op hook. `capture_burst`
    /// calls it so the real overlay hide/show lands behind the same seam.
    pub fn begin_capture(&self) {
        log::debug!("mesa-pilot capture starting (overlay hide stub)");
    }

    /// Show the pilot progress overlay again after a capture.
    pub fn end_capture(&self) {
        log::debug!("mesa-pilot capture finished (overlay show stub)");
    }

    /// Begin one cancellable tool call.
    pub fn begin_call(self: &Arc<Self>) -> PilotCall {
        self.active_calls.fetch_add(1, Ordering::SeqCst);
        let token = self
            .cancel
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        PilotCall {
            service: Arc::clone(self),
            token,
        }
    }

    /// Cancel every in-flight call and rotate the token for the next one.
    ///
    /// Returns whether anything was actually running, so the UI can decide
    /// between "stopped" and "nothing to stop".
    pub fn stop_active(&self) -> bool {
        let active = self.is_active();
        let mut guard = self.cancel.lock().unwrap_or_else(PoisonError::into_inner);
        guard.cancel();
        *guard = CancellationToken::new();
        active
    }

    /// Run one command through the host runner with the call's token.
    ///
    /// Every `rish` call made on behalf of a tool takes `rish_lock` for its
    /// whole lifetime, so two concurrent tool calls never overlap on the
    /// Android host. Provisioning and status probes call the runner directly
    /// (single-flight by construction) and bypass the lock.
    pub async fn run(&self, call: &PilotCall, command: &str) -> Result<RishOutput, String> {
        let _guard = self.rish_lock.lock().await;
        self.runner.run_shell(command, &call.token).await
    }

    /// Run one command with an explicit per-call timeout, serialized.
    pub async fn run_with_timeout(
        &self,
        call: &PilotCall,
        command: &str,
        timeout: Duration,
    ) -> Result<RishOutput, String> {
        let _guard = self.rish_lock.lock().await;
        self.runner
            .run_shell_timeout(command, timeout, &call.token)
            .await
    }

    /// Run one command with `stdin` bytes piped through, serialized.
    pub async fn run_stdin(
        &self,
        call: &PilotCall,
        command: &str,
        stdin: Vec<u8>,
        timeout: Duration,
    ) -> Result<RishOutput, String> {
        let _guard = self.rish_lock.lock().await;
        self.runner
            .run_shell_stdin(command, stdin, timeout, &call.token)
            .await
    }

    /// Provision the DEX in Rust (download when absent), then probe `uid`.
    pub async fn provision(self: &Arc<Self>, client: &reqwest::Client) -> ShizukuStatus {
        let call = self.begin_call();
        let client = client.clone();
        let status = rish::provision_shizuku(
            &client,
            self.runner.as_ref(),
            &call.token,
            &self.app_id(),
            &self.data_dir,
        )
        .await;
        self.set_status(status.clone());
        status
    }

    /// Import a picked DEX, then immediately verify `uid=2000`.
    pub async fn import_dex(self: &Arc<Self>, source: &Path) -> ShizukuStatus {
        let data_dir = self.data_dir.clone();
        let app_id = self.app_id();
        let source = source.to_path_buf();
        let installed =
            tokio::task::spawn_blocking(move || rish::import_dex_file(&data_dir, &app_id, &source))
                .await;
        match installed {
            Ok(Ok(_)) => self.refresh_status().await,
            Ok(Err(err)) => {
                let mut status = rish::initial_status(&self.data_dir);
                status.state = mesa_proto::ShizukuState::MissingDex;
                status.message = format!("Import rish_shizuku.dex: {err}");
                self.set_status(status.clone());
                status
            }
            Err(_) => {
                let mut status = rish::initial_status(&self.data_dir);
                status.message = "Import rish_shizuku.dex: install task failed".to_owned();
                self.set_status(status.clone());
                status
            }
        }
    }

    /// Re-probe Shizuku and cache the result.
    pub async fn refresh_status(self: &Arc<Self>) -> ShizukuStatus {
        let call = self.begin_call();
        let status = rish::check_shizuku_status(
            self.runner.as_ref(),
            &call.token,
            &self.app_id(),
            &self.data_dir,
        )
        .await;
        self.set_status(status.clone());
        status
    }
}

/// One in-flight MCP tool call; dropping it decrements the live counter.
pub struct PilotCall {
    service: Arc<PilotService>,
    pub token: CancellationToken,
}

impl PilotCall {
    /// Whether a foreground Stop already cancelled this call.
    pub fn is_cancelled(&self) -> bool {
        self.token.is_cancelled()
    }
}

impl Drop for PilotCall {
    fn drop(&mut self) {
        self.service.active_calls.fetch_sub(1, Ordering::SeqCst);
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;
    use std::time::Duration;

    use tempfile::tempdir;
    use tokio_util::sync::CancellationToken;

    use super::rish::{RishFuture, RishOutput, RishRunner, DEFAULT_APP_ID};
    use super::PilotService;

    struct SlowRunner;

    impl RishRunner for SlowRunner {
        fn run_shell<'a>(&'a self, _cmd: &'a str, cancel: &'a CancellationToken) -> RishFuture<'a> {
            Box::pin(async move {
                cancel.cancelled().await;
                Err("stopped".to_owned())
            })
        }
    }

    #[tokio::test]
    async fn stop_active_rotates_the_token_and_counts_calls() {
        let dir = tempdir().expect("tempdir");
        let service = Arc::new(PilotService::with_runner(
            dir.path(),
            DEFAULT_APP_ID,
            Arc::new(SlowRunner),
        ));
        assert!(!service.is_active());
        let call = service.begin_call();
        assert!(service.is_active());
        assert!(!call.is_cancelled());
        assert!(service.stop_active());
        assert!(call.is_cancelled());
        drop(call);
        assert!(!service.is_active());
        assert!(!service.stop_active());

        // The rotated token is fresh, so the next call is not pre-cancelled.
        let next = service.begin_call();
        assert!(!next.is_cancelled());
        assert!(!next.token.is_cancelled());
    }

    struct OverlapRunner {
        in_flight: AtomicBool,
        overlapped: AtomicBool,
    }

    impl RishRunner for OverlapRunner {
        fn run_shell<'a>(
            &'a self,
            _cmd: &'a str,
            _cancel: &'a CancellationToken,
        ) -> RishFuture<'a> {
            Box::pin(async move {
                if self.in_flight.swap(true, Ordering::SeqCst) {
                    self.overlapped.store(true, Ordering::SeqCst);
                }
                tokio::time::sleep(Duration::from_millis(60)).await;
                self.in_flight.store(false, Ordering::SeqCst);
                Ok(RishOutput {
                    code: 0,
                    stdout: b"ok".to_vec(),
                    stderr: String::new(),
                })
            })
        }
    }

    #[tokio::test]
    async fn concurrent_rish_calls_never_overlap() {
        let dir = tempdir().expect("tempdir");
        let runner = Arc::new(OverlapRunner {
            in_flight: AtomicBool::new(false),
            overlapped: AtomicBool::new(false),
        });
        let service = Arc::new(PilotService::with_runner(
            dir.path(),
            DEFAULT_APP_ID,
            runner.clone(),
        ));
        let first_call = service.begin_call();
        let second_call = service.begin_call();
        let first_service = Arc::clone(&service);
        let first = tokio::spawn(async move { first_service.run(&first_call, "first").await });
        let second_service = Arc::clone(&service);
        let second =
            tokio::spawn(async move { second_service.run(&second_call, "second").await });
        let first_output = first.await.expect("first task").expect("first call");
        let second_output = second.await.expect("second task").expect("second call");
        assert_eq!(first_output.stdout_text(), "ok");
        assert_eq!(second_output.stdout_text(), "ok");
        assert!(
            !runner.overlapped.load(Ordering::SeqCst),
            "two rish calls ran at the same time"
        );
        assert!(!runner.in_flight.load(Ordering::SeqCst));
    }

    #[tokio::test]
    async fn stdin_defaults_to_unsupported_for_plain_runners() {
        let dir = tempdir().expect("tempdir");
        let service = Arc::new(PilotService::with_runner(
            dir.path(),
            DEFAULT_APP_ID,
            Arc::new(SlowRunner),
        ));
        let call = service.begin_call();
        let err = service
            .run_stdin(&call, "cat", b"bytes".to_vec(), Duration::from_secs(5))
            .await
            .expect_err("plain runners cannot pipe stdin");
        assert_eq!(err, "stdin unsupported");
    }

    #[test]
    fn app_id_updates_and_snapshot_cache_round_trips() {
        let dir = tempdir().expect("tempdir");
        let service = PilotService::with_runner(dir.path(), DEFAULT_APP_ID, Arc::new(SlowRunner));
        assert_eq!(service.app_id(), DEFAULT_APP_ID);
        assert!(service.cached_snapshot().is_none());
        service.cache_snapshot(Vec::new());
        assert_eq!(service.cached_snapshot(), Some(Vec::new()));
        service.set_app_id("com.thamir.mesa.dev");
        assert_eq!(service.app_id(), "com.thamir.mesa.dev");
        let script =
            std::fs::read_to_string(super::rish::rish_path(dir.path())).expect("rish script");
        assert!(script.contains("RISH_APPLICATION_ID=com.thamir.mesa.dev"));
        service.set_app_id("bad id;rm");
        assert_eq!(service.app_id(), "com.thamir.mesa.dev");
        assert_eq!(
            service.screenshot_dir(),
            dir.path().join("pilot/screenshots")
        );
    }

    #[test]
    fn github_token_and_default_repo_round_trip_and_clear() {
        let dir = tempdir().expect("tempdir");
        let service = PilotService::with_runner(dir.path(), DEFAULT_APP_ID, Arc::new(SlowRunner));
        assert!(!service.has_github_token());
        assert_eq!(service.default_repo(), "");
        service.set_github_token("  ghp_secret  ");
        assert!(service.has_github_token());
        assert_eq!(service.github_token(), "ghp_secret");
        service.set_default_repo("https://github.com/o/r.git");
        assert_eq!(service.default_repo(), "https://github.com/o/r.git");
        service.set_github_token("");
        assert!(!service.has_github_token());
        service.set_default_repo("");
        assert_eq!(service.default_repo(), "");
    }

    #[tokio::test]
    async fn refresh_status_is_bounded_by_the_runner() {
        let dir = tempdir().expect("tempdir");
        struct Connected;
        impl RishRunner for Connected {
            fn run_shell<'a>(
                &'a self,
                _cmd: &'a str,
                _cancel: &'a CancellationToken,
            ) -> RishFuture<'a> {
                Box::pin(async {
                    Ok(RishOutput {
                        code: 0,
                        stdout: b"uid=2000(shell)".to_vec(),
                        stderr: String::new(),
                    })
                })
            }
        }
        // No DEX exists, so the probe reports MissingDex without running `id`.
        let service = Arc::new(PilotService::with_runner(
            dir.path(),
            DEFAULT_APP_ID,
            Arc::new(Connected),
        ));
        let status = service.refresh_status().await;
        assert_eq!(status.state, mesa_proto::ShizukuState::MissingDex);
        assert!(!service.is_active());
    }
}

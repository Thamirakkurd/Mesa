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
pub mod framing;
pub mod input;
pub mod mcp;
pub mod paths;
pub mod persistent;
pub mod rish;
pub mod status;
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
pub use self::status::{leaves_mesa, step_label, PilotStatusUpdate};

/// Callback the session installs so MCP dispatches can publish live pilot
/// progress to the Android host shims without the pilot plane knowing
/// about transports.
pub type StatusSink = Arc<dyn Fn(PilotStatusUpdate) + Send + Sync>;
/// Callback the session installs for direct host requests (`pilot_overlay_hide`
/// / `pilot_overlay_show`), forwarded verbatim to the transport.
pub type HostRequestSink = Arc<dyn Fn(&str, &str) + Send + Sync>;
/// How long `begin_capture` waits after asking the host to hide the pill,
/// so the hide lands before `screencap`/`screenrecord` starts.
pub const CAPTURE_HIDE_DELAY: Duration = Duration::from_millis(120);
/// Timeout for the best-effort automatic return-to-Mesa command.
pub const AUTO_RETURN_TIMEOUT: Duration = Duration::from_secs(5);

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
    /// Live-progress sink installed by the session; `None` in host tests
    /// and before the actor boots (updates are then simply dropped).
    status_sink: Mutex<Option<StatusSink>>,
    /// Direct host-request sink used for overlay hide/show around captures.
    host_sink: Mutex<Option<HostRequestSink>>,
    /// Records of dispatched tools that left Mesa for another app,
    /// tagged by the owning generation (assistant message id) when the
    /// caller knows it, plus one untagged slot for the harness/bridge
    /// path. The session consumes only its own turn's record at
    /// finalize, so concurrent turns cannot steal each other's return.
    left_mesa: Mutex<LeftMesaState>,
}

/// Left-Mesa records awaiting consumption by their owning turn.
#[derive(Default)]
struct LeftMesaState {
    /// Generation tags that left Mesa (API tool loop, tagged per turn).
    tagged: Vec<String>,
    /// Harness/bridge calls have no generation identity at dispatch.
    untagged: bool,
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
            status_sink: Mutex::new(None),
            host_sink: Mutex::new(None),
            left_mesa: Mutex::new(LeftMesaState::default()),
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
        *self
            .github_token
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = token.trim().to_owned();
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
        *self
            .default_repo
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = repo.trim().to_owned();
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

    /// Install the live-progress sink (the session forwards each update to
    /// the Android host as `pilot_status`). Passing `None` detaches it.
    pub fn set_status_sink(&self, sink: Option<StatusSink>) {
        *self
            .status_sink
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = sink;
    }

    /// Publish one live-progress update to the installed sink, if any.
    pub fn emit_status(&self, update: PilotStatusUpdate) {
        let sink = self
            .status_sink
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        if let Some(sink) = sink {
            sink(update);
        }
    }

    /// Install the direct host-request sink (overlay hide/show). Passing
    /// `None` detaches it.
    pub fn set_host_request_sink(&self, sink: Option<HostRequestSink>) {
        *self
            .host_sink
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = sink;
    }

    /// Forward one host request (`kind`, `payload`) to the installed sink.
    pub fn emit_host_request(&self, kind: &str, payload: &str) {
        let sink = self
            .host_sink
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        if let Some(sink) = sink {
            sink(kind, payload);
        }
    }

    /// Record that a dispatched tool left Mesa for another app.
    pub fn mark_left_mesa(&self) {
        self.mark_left_mesa_for(None);
    }

    /// Record a left-Mesa dispatch for `tag` (the owning generation);
    /// `None` takes the shared untagged slot used by the bridge path.
    pub fn mark_left_mesa_for(&self, tag: Option<&str>) {
        let mut state = self
            .left_mesa
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        match tag {
            Some(tag) => {
                if !state.tagged.iter().any(|held| held == tag) {
                    state.tagged.push(tag.to_owned());
                }
            }
            None => state.untagged = true,
        }
    }

    /// Forget the left-Mesa records without running the return command.
    pub fn clear_left_mesa(&self) {
        *self
            .left_mesa
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = LeftMesaState::default();
    }

    /// Forget only `tag`'s record (a successful `return_to_mesa` tool
    /// call makes the pending auto-return unnecessary for that turn).
    pub fn clear_left_mesa_for(&self, tag: Option<&str>) {
        let mut state = self
            .left_mesa
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        match tag {
            Some(tag) => state.tagged.retain(|held| held != tag),
            None => state.untagged = false,
        }
    }

    /// Whether any dispatched tool left Mesa and is not yet consumed.
    pub fn pilot_left_mesa(&self) -> bool {
        let state = self
            .left_mesa
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        state.untagged || !state.tagged.is_empty()
    }

    /// Whether `tag`'s turn left Mesa (peek, no consumption).
    pub fn pilot_left_mesa_for(&self, tag: Option<&str>) -> bool {
        let state = self
            .left_mesa
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        match tag {
            Some(tag) => state.tagged.iter().any(|held| held == tag),
            None => state.untagged,
        }
    }

    /// Consume `tag`'s record (or the untagged slot for `None`).
    pub fn take_left_mesa_for(&self, tag: Option<&str>) -> bool {
        let mut state = self
            .left_mesa
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        match tag {
            Some(tag) => {
                let before = state.tagged.len();
                state.tagged.retain(|held| held != tag);
                state.tagged.len() != before
            }
            None => std::mem::take(&mut state.untagged),
        }
    }

    /// Read and clear every left-Mesa record in one step.
    pub fn take_left_mesa(&self) -> bool {
        let mut state = self
            .left_mesa
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let any = state.untagged || !state.tagged.is_empty();
        *state = LeftMesaState::default();
        any
    }

    /// Best-effort `return_to_mesa` through `rish` (5s at the call site).
    ///
    /// Goes through the serialized runner like every other host command and
    /// reports whether the command ran to completion; failures are the
    /// caller's to log, never a reason to fail a turn.
    pub async fn return_to_mesa(self: &Arc<Self>, timeout: Duration) -> bool {
        if !self.status().state.connected() {
            return false;
        }
        let call = self.begin_call();
        let command = apps::return_to_mesa_command(&self.app_id());
        self.run_with_timeout(&call, &command, timeout)
            .await
            .is_ok()
    }

    /// Consume the left-Mesa record and run the return command exactly
    /// once for it. Returns whether a record was consumed. When Shizuku is
    /// not connected the record is still consumed (the session clears the
    /// host notification either way) but no command runs.
    pub async fn auto_return_to_mesa(self: &Arc<Self>, timeout: Duration) -> bool {
        if !self.take_left_mesa() {
            return false;
        }
        self.return_to_mesa(timeout).await;
        true
    }

    /// Hide the pilot progress overlay for the duration of a capture.
    ///
    /// Sends `pilot_overlay_hide` to the host (a no-op there when the pill
    /// is disabled) and waits [`CAPTURE_HIDE_DELAY`] so the pill is gone
    /// before `screencap`/`screenrecord` starts.
    pub async fn begin_capture(&self) {
        self.emit_host_request("pilot_overlay_hide", "");
        tokio::time::sleep(CAPTURE_HIDE_DELAY).await;
    }

    /// Show the pilot progress overlay again after a capture.
    pub fn end_capture(&self) {
        self.emit_host_request("pilot_overlay_show", "");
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
    use std::sync::{Arc, Mutex};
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
        let second = tokio::spawn(async move { second_service.run(&second_call, "second").await });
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

    #[derive(Default)]
    struct RecordingRunner {
        calls: Mutex<Vec<String>>,
    }

    impl RishRunner for RecordingRunner {
        fn run_shell<'a>(&'a self, cmd: &'a str, _cancel: &'a CancellationToken) -> RishFuture<'a> {
            Box::pin(async move {
                self.calls.lock().expect("calls").push(cmd.to_owned());
                Ok(RishOutput {
                    code: 0,
                    stdout: b"ok".to_vec(),
                    stderr: String::new(),
                })
            })
        }
    }

    fn connected_status() -> mesa_proto::ShizukuStatus {
        mesa_proto::ShizukuStatus {
            state: mesa_proto::ShizukuState::Connected,
            uid: 2000,
            message: String::new(),
            rish_path: String::new(),
            dex_path: String::new(),
        }
    }

    #[tokio::test]
    async fn capture_wraps_in_hide_then_show_through_the_host_sink() {
        let dir = tempdir().expect("tempdir");
        let service = Arc::new(PilotService::with_runner(
            dir.path(),
            DEFAULT_APP_ID,
            Arc::new(RecordingRunner::default()),
        ));
        let requests: Arc<Mutex<Vec<(String, String)>>> = Arc::new(Mutex::new(Vec::new()));
        let captured = Arc::clone(&requests);
        service.set_host_request_sink(Some(Arc::new(move |kind, payload| {
            captured
                .lock()
                .expect("requests")
                .push((kind.to_owned(), payload.to_owned()));
        })));
        let updates: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let captured_updates = Arc::clone(&updates);
        service.set_status_sink(Some(Arc::new(move |update| {
            captured_updates
                .lock()
                .expect("updates")
                .push(update.encode());
        })));
        service.emit_status(super::PilotStatusUpdate::active("Pilot: Tapping"));
        service.begin_capture().await;
        service.end_capture();
        assert_eq!(
            updates.lock().expect("updates").clone(),
            vec!["1\t-1\t-1\tPilot: Tapping".to_owned()]
        );
        assert_eq!(
            requests.lock().expect("requests").clone(),
            vec![
                ("pilot_overlay_hide".to_owned(), String::new()),
                ("pilot_overlay_show".to_owned(), String::new()),
            ]
        );
        // Detaching the sinks drops further traffic silently.
        service.set_status_sink(None);
        service.set_host_request_sink(None);
        service.emit_status(super::PilotStatusUpdate::cleared());
        service.end_capture();
        assert_eq!(requests.lock().expect("requests").len(), 2);
    }

    #[tokio::test]
    async fn auto_return_runs_the_command_exactly_once_per_left_record() {
        let dir = tempdir().expect("tempdir");
        let runner = Arc::new(RecordingRunner::default());
        let service = Arc::new(PilotService::with_runner(
            dir.path(),
            DEFAULT_APP_ID,
            runner.clone(),
        ));
        service.set_status(connected_status());
        let expected = super::apps::return_to_mesa_command(DEFAULT_APP_ID);

        // Nothing left Mesa: no command, nothing consumed.
        assert!(!service.auto_return_to_mesa(Duration::from_secs(5)).await);
        assert!(runner.calls.lock().expect("calls").is_empty());

        service.mark_left_mesa();
        assert!(service.pilot_left_mesa());
        assert!(service.auto_return_to_mesa(Duration::from_secs(5)).await);
        assert!(!service.pilot_left_mesa());
        // A second finalize (complete + cancelled races) must not re-run it.
        assert!(!service.auto_return_to_mesa(Duration::from_secs(5)).await);
        let calls = runner.calls.lock().expect("calls").clone();
        assert_eq!(calls, vec![expected]);

        // An explicit return (or Stop) clears the record beforehand.
        service.mark_left_mesa();
        service.clear_left_mesa();
        assert!(!service.auto_return_to_mesa(Duration::from_secs(5)).await);
        assert_eq!(runner.calls.lock().expect("calls").len(), 1);
    }

    #[tokio::test]
    async fn tagged_left_records_are_consumed_only_by_their_own_turn() {
        let dir = tempdir().expect("tempdir");
        let service = Arc::new(PilotService::with_runner(
            dir.path(),
            DEFAULT_APP_ID,
            Arc::new(RecordingRunner::default()),
        ));
        service.mark_left_mesa_for(Some("gen-a"));
        service.mark_left_mesa_for(Some("gen-a"));
        service.mark_left_mesa_for(Some("gen-b"));
        assert!(service.pilot_left_mesa_for(Some("gen-a")));
        assert!(service.pilot_left_mesa_for(Some("gen-b")));
        assert!(!service.pilot_left_mesa_for(None));
        // gen-b finishing first must not consume gen-a's return.
        assert!(service.take_left_mesa_for(Some("gen-b")));
        assert!(service.pilot_left_mesa_for(Some("gen-a")));
        assert!(!service.take_left_mesa_for(Some("gen-b")));
        service.clear_left_mesa_for(Some("gen-a"));
        assert!(!service.pilot_left_mesa());
    }

    #[tokio::test]
    async fn auto_return_without_a_connection_consumes_without_running() {
        let dir = tempdir().expect("tempdir");
        let runner = Arc::new(RecordingRunner::default());
        let service = Arc::new(PilotService::with_runner(
            dir.path(),
            DEFAULT_APP_ID,
            runner.clone(),
        ));
        // Fresh tempdir: the probe state is MissingDex, i.e. not connected.
        assert!(!service.status().state.connected());
        service.mark_left_mesa();
        assert!(service.auto_return_to_mesa(Duration::from_secs(5)).await);
        assert!(!service.pilot_left_mesa());
        assert!(runner.calls.lock().expect("calls").is_empty());
    }
}

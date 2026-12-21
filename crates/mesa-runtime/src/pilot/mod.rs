//! First-party `mesa-pilot` MCP server: Android control through Shizuku.
//!
//! Every command runs on the **Android host side** through `rish`. The guest
//! Ubuntu PRoot never touches raw Binder: it speaks newline-delimited JSON-RPC
//! to [`bridge`], which calls back into this module. [`PilotService`] also owns
//! the foreground-stop safeguard (see [`stop`]): a per-call token registry plus
//! a sticky per-request stop, so Mesa's Stop button (or the notification / pill
//! Stop action) kills the running `rish` process group immediately and the
//! stopped request can never start another device action.

pub mod a11y;
pub mod apps;
pub mod bridge;
pub mod burst;
pub mod ci_tools;
pub mod driver;
pub mod framing;
pub mod input;
pub mod mcp;
pub mod paths;
pub mod persistent;
pub mod rish;
pub mod selftest;
pub mod stage_server;
pub mod status;
pub mod stop;
pub mod ui_tree;
pub mod vision;

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use mesa_proto::{ShizukuState, ShizukuStatus};
use tokio_util::sync::CancellationToken;

use self::framing::PilotError;
use self::rish::{HostRishRunner, RishOutput, RishRunner};
use self::ui_tree::UiElement;
use self::vision::ScreenGeometry;

pub use self::rish::{CAPTURE_TIMEOUT, INSTALL_TIMEOUT};
pub use self::status::{leaves_mesa, step_label, PilotStatusUpdate};
pub use self::stop::{BridgeLease, CallScope, LaunchProof, PilotOwner};

/// Callback the session installs so MCP dispatches can publish live pilot
/// progress to the Android host shims without the pilot plane knowing
/// about transports.
pub type StatusSink = Arc<dyn Fn(PilotStatusUpdate) + Send + Sync>;
/// Callback the session installs for direct host requests (`pilot_overlay_hide`
/// / `pilot_overlay_show`), forwarded verbatim to the transport.
pub type HostRequestSink = Arc<dyn Fn(&str, &str) + Send + Sync>;
/// Test-only hook invoked right before acquiring `status_gate` on progress
/// and overlay restore paths.
#[cfg(test)]
pub(crate) type PreStatusHook = Arc<dyn Fn() + Send + Sync>;
/// How long `begin_capture` waits after asking the host to hide the pill,
/// so the hide lands before `screencap`/`screenrecord` starts.
pub const CAPTURE_HIDE_DELAY: Duration = Duration::from_millis(220);
/// Timeout for the best-effort automatic return-to-Mesa command.
pub const AUTO_RETURN_TIMEOUT: Duration = Duration::from_secs(5);
/// `return_to_mesa` fast path: how long it waits for a free `rish_lock`
/// before cancelling the stuck holder to claim priority.
const RETURN_LOCK_WAIT: Duration = Duration::from_millis(1500);
/// `return_to_mesa` after cancelling the holder: how long it then waits
/// for the lock before falling back to a fresh per-call runner.
const RETURN_LOCK_WAIT_AFTER_STOP: Duration = Duration::from_secs(3);
/// Cap on the share of the `return_to_mesa` budget reserved for the
/// fresh per-call fallback attempt (see [`return_budgets`]).
const RETURN_FALLBACK_RESERVE_CAP: Duration = Duration::from_secs(4);
/// How long a failed warm-up suppresses further warm attempts from
/// tool calls: with Shizuku down, each attempt costs full handshake
/// timeouts, so retries wait out this window. Explicit `warm_up`
/// calls (Check Shizuku, the self-test) always retry immediately.
const WARM_FAILURE_BACKOFF: Duration = Duration::from_secs(30);
/// Upper bound for one best-effort host cleanup command ([`PilotService::run_cleanup`]).
const CLEANUP_TIMEOUT: Duration = Duration::from_secs(5);

/// Phase budgets for one priority `return_to_mesa` call, scaled to the
/// caller's whole timeout so the phases always fit inside it: the two
/// lock waits are the old fixed caps scaled down to eighths/quarters
/// of small budgets, and the fallback keeps a reserved share instead
/// of whatever scraps the lock waits left behind.
struct ReturnBudgets {
    lock_wait: Duration,
    lock_wait_after_stop: Duration,
    fallback_reserve: Duration,
}

/// Split `timeout` into the [`ReturnBudgets`] phases.
fn return_budgets(timeout: Duration) -> ReturnBudgets {
    ReturnBudgets {
        lock_wait: (timeout / 8).min(RETURN_LOCK_WAIT),
        lock_wait_after_stop: (timeout / 4).min(RETURN_LOCK_WAIT_AFTER_STOP),
        fallback_reserve: (timeout / 4).min(RETURN_FALLBACK_RESERVE_CAP),
    }
}

/// App-private state for the Android host automation plane.
pub struct PilotService {
    data_dir: PathBuf,
    app_id: Mutex<String>,
    runner: Arc<dyn RishRunner>,
    /// Serializes every `rish` invocation so concurrent tool calls (or a
    /// burst capture plus a UI dump) can never collide on the host side.
    /// Provisioning/status probes bypass it on purpose.
    rish_lock: tokio::sync::Mutex<()>,
    /// Live calls, stopped requests and the CLI-bridge latch (see [`stop`]).
    stop: Mutex<stop::StopState>,
    /// Bumped by every user Stop; overlay guards and progress ticks compare it.
    stop_epoch: Arc<AtomicU64>,
    /// Serializes live progress delivery, `pilot_clear`, and overlay hide/show
    /// without holding `self.stop` across host callbacks or async waits.
    status_gate: Arc<Mutex<()>>,
    /// Test-only pause hook run before `status_gate` (never while holding locks).
    #[cfg(test)]
    pre_status_hook: Arc<Mutex<Option<PreStatusHook>>>,
    /// Test-only deterministic signal set while `return_priority` awaits `rish_lock`.
    #[cfg(test)]
    return_lock_waiting: AtomicBool,
    /// Whether the persistent shell has been warmed (`uid` verified).
    ///
    /// Set only by a successful warm-up; the first tool call retries
    /// warming while this stays false, and `launch_app` warms explicitly.
    warmed: AtomicBool,
    /// `uid` proven by the successful warm-up (valid once `warmed`).
    warmed_uid: AtomicU32,
    /// When the last warm-up attempt failed; tool-call warming backs
    /// off for [`WARM_FAILURE_BACKOFF`] after it (see
    /// [`Self::ensure_warmed`]).
    warm_failed_at: Mutex<Option<Instant>>,
    /// Latest parsed `ui_snapshot`, used to resolve `tap(ref_id)`.
    snapshot: Mutex<Option<Vec<UiElement>>>,
    /// Image→screen mapping of the latest `screenshot`, used to resolve
    /// `from_screenshot` coordinates.
    screen_geometry: Mutex<Option<ScreenGeometry>>,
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
    /// Mirror of the installed sink shared with the persistent runner's
    /// staged-APK upload progress cell (`set_status_sink` writes both).
    stage_progress: Arc<Mutex<Option<persistent::StageProgressSink>>>,
    /// Direct host-request sink used for overlay hide/show around captures.
    host_sink: Mutex<Option<HostRequestSink>>,
    /// Mirrored host lifecycle flags `(fgs_active, ui_foreground)`, each
    /// `None` until the first host report. Wrapped in `Arc` so the
    /// persistent runner's host-state getter closure (installed in
    /// [`Self::new`]) reads the same cell the session writes — that
    /// getter is how runner failures gain real values before `render()`,
    /// because the `RishRunner` trait reports errors as `String`s and
    /// changing that channel would touch every runner and mock.
    /// [`Self::annotate`] covers structured errors at this layer.
    host_state: Arc<Mutex<(Option<bool>, Option<bool>)>>,
    /// Records of dispatched tools that left Mesa for another app,
    /// tagged by the owning generation (assistant message id) when the
    /// caller knows it, plus one untagged slot for the harness/bridge
    /// path. The session consumes only its own turn's record at
    /// finalize, so concurrent turns cannot steal each other's return.
    left_mesa: Mutex<LeftMesaState>,
    /// User's system auto-rotate value (`accelerometer_rotation` +
    /// `user_rotation`) snapshotted before Pilot launches another app.
    /// Restored verbatim after Pilot returns the user to Mesa, so a
    /// portrait lock set before opening Mesa is never flipped back on.
    rotation_snapshot: Mutex<Option<String>>,
    /// True while a captured rotation value is pending restore.
    rotation_saved: Mutex<bool>,
    /// Live PRoot shell launcher mirrored from `SharedState` so loopback MCP
    /// callers (`agy`, `claude`, `dsh`) can extract `capture_burst` MP4 frames
    /// with guest `ffmpeg` at up to 24 FPS instead of falling back to screencap.
    guest_launcher: Mutex<Option<crate::shell::ShellLauncher>>,
    /// Per-boot secret the loopback bridge requires as its first line.
    ///
    /// Minted from `/dev/urandom` by [`bridge::start_pilot_bridge`], embedded
    /// in the `0700` guest script, compared in constant time, never logged.
    bridge_token: Mutex<String>,
    /// Persistent `app_process` helper (`com.thamir.mesa.driver.Main`) for
    /// ~13 ms `UiAutomation` tree reads, <5 ms taps, Unicode text and frames.
    driver: Arc<driver::DriverClient>,
}

/// [`PilotService::capture_guard`] handle: dropping it shows the
/// overlay pill again, even on future-drop paths.
pub struct CaptureGuard<'a> {
    service: &'a PilotService,
    /// User-stop counter when the capture began: a Stop in between keeps
    /// the pill hidden instead of redisplaying it for a stopped run.
    stop_epoch: u64,
}

impl Drop for CaptureGuard<'_> {
    fn drop(&mut self) {
        self.service.end_capture_if_epoch(self.stop_epoch);
    }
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
    ///
    /// The production runner is the persistent `rish` shell, so `launch_app`
    /// can warm it while Mesa is still foregrounded and every later command
    /// (including after Mesa backgrounds) reuses the connected shell.
    pub fn new(data_dir: &Path, app_id: &str) -> Self {
        let host_state = Arc::new(Mutex::new((None, None)));
        let stop_epoch = Arc::new(AtomicU64::new(0));
        let runner = Arc::new(persistent::PersistentRishRunner::new(rish::rish_path(
            data_dir,
        )));
        {
            let cell = Arc::clone(&host_state);
            runner.set_host_state_source(Arc::new(move || {
                *cell.lock().unwrap_or_else(PoisonError::into_inner)
            }));
        }
        runner.set_stop_epoch_source(Arc::clone(&stop_epoch));
        let stage_progress = runner.stage_progress_cell();
        Self::build(
            data_dir,
            app_id,
            runner,
            host_state,
            stage_progress,
            stop_epoch,
        )
    }

    /// Service with an injected runner (host tests use a mock).
    pub fn with_runner(data_dir: &Path, app_id: &str, runner: Arc<dyn RishRunner>) -> Self {
        Self::build(
            data_dir,
            app_id,
            runner,
            Arc::new(Mutex::new((None, None))),
            Arc::new(Mutex::new(None)),
            Arc::new(AtomicU64::new(0)),
        )
    }

    /// Shared constructor behind [`Self::new`] and [`Self::with_runner`].
    fn build(
        data_dir: &Path,
        app_id: &str,
        runner: Arc<dyn RishRunner>,
        host_state: Arc<Mutex<(Option<bool>, Option<bool>)>>,
        stage_progress: Arc<Mutex<Option<persistent::StageProgressSink>>>,
        stop_epoch: Arc<AtomicU64>,
    ) -> Self {
        if let Err(err) = rish::ensure_shizuku_files(data_dir, app_id) {
            log::warn!("could not prepare the Shizuku bridge: {err}");
        }
        let status = rish::initial_status(data_dir);
        let driver = Arc::new(driver::DriverClient::new(Arc::clone(&runner), app_id));
        Self {
            data_dir: data_dir.to_path_buf(),
            app_id: Mutex::new(app_id.to_owned()),
            runner,
            rish_lock: tokio::sync::Mutex::new(()),
            stop: Mutex::new(stop::StopState::default()),
            stop_epoch,
            status_gate: Arc::new(Mutex::new(())),
            #[cfg(test)]
            pre_status_hook: Arc::new(Mutex::new(None)),
            #[cfg(test)]
            return_lock_waiting: AtomicBool::new(false),
            warmed: AtomicBool::new(false),
            warmed_uid: AtomicU32::new(0),
            warm_failed_at: Mutex::new(None),
            snapshot: Mutex::new(None),
            screen_geometry: Mutex::new(None),
            status: Mutex::new(status),
            github_token: Mutex::new(String::new()),
            http: crate::update::build_update_client(),
            default_repo: Mutex::new(String::new()),
            status_sink: Mutex::new(None),
            stage_progress,
            host_sink: Mutex::new(None),
            host_state,
            left_mesa: Mutex::new(LeftMesaState::default()),
            rotation_snapshot: Mutex::new(None),
            rotation_saved: Mutex::new(false),
            guest_launcher: Mutex::new(None),
            bridge_token: Mutex::new(String::new()),
            driver,
        }
    }

    /// Shared handle to the persistent `mesa-driver` client.
    pub fn driver(&self) -> Arc<driver::DriverClient> {
        Arc::clone(&self.driver)
    }

    /// Whether the persistent driver is currently connected and warm.
    pub fn driver_available(&self) -> bool {
        self.driver.is_connected()
    }

    /// Start warming the persistent `mesa-driver` helper in the background when
    /// Shizuku is connected, without blocking the caller.
    pub fn warm_driver(&self) {
        if self.status().state == ShizukuState::Connected {
            self.driver.prewarm();
        }
    }

    /// Tear down the persistent `mesa-driver` helper cleanly if running.
    pub fn stop_driver(&self) {
        if !self.driver.is_connected() {
            return;
        }
        let drv = Arc::clone(&self.driver);
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            handle.spawn(async move {
                drv.stop().await;
            });
        }
    }

    /// Store the per-boot bridge token (called once by the bridge listener).
    pub fn set_bridge_token(&self, token: String) {
        *self
            .bridge_token
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = token;
    }

    /// The per-boot bridge token; empty until the bridge is started.
    pub fn bridge_token(&self) -> String {
        self.bridge_token
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Mirror the daemon's live PRoot launcher for guest `ffmpeg` extraction.
    pub fn set_guest_launcher(&self, launcher: crate::shell::ShellLauncher) {
        *self
            .guest_launcher
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(launcher);
    }

    /// Minimal workspace wrapping the live PRoot launcher for `ffmpeg` calls.
    pub fn guest_workspace(&self) -> Option<crate::provider::tools::ToolWorkspace> {
        let launcher = self
            .guest_launcher
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()?;
        Some(crate::provider::tools::ToolWorkspace {
            workspace: self.data_dir.join("workspace"),
            root_path: String::new(),
            launcher: Some(launcher),
            extra_env: Vec::new(),
        })
    }

    /// Mirror the latest host lifecycle flags for error diagnostics.
    ///
    /// Accepts plain booleans (the `HostStatus` fields) or `Option<bool>`
    /// (`None` marks the value unknown again).
    pub fn set_host_state(
        &self,
        fgs_active: impl Into<Option<bool>>,
        ui_foreground: impl Into<Option<bool>>,
    ) {
        *self
            .host_state
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = (fgs_active.into(), ui_foreground.into());
    }

    /// Current `(fgs_active, ui_foreground)` mirror; `None` = unreported.
    pub fn host_state(&self) -> (Option<bool>, Option<bool>) {
        *self
            .host_state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// Fill `err`'s unknown foreground flags from the mirror and render.
    ///
    /// Persistent-runner failures are already annotated at the runner
    /// (see the `host_state` field docs); this covers structured errors
    /// reaching the service layer directly.
    pub fn annotate(&self, err: PilotError) -> String {
        let (fgs, ui_fg) = self.host_state();
        err.with_host_state(fgs, ui_fg).render()
    }

    /// Fill still-unknown flags inside an already-rendered error text.
    fn fill_host_state_text(&self, rendered: String) -> String {
        let (fgs, ui_fg) = self.host_state();
        let mut out = rendered;
        if let Some(active) = fgs {
            out = out.replacen("fgs=unknown", if active { "fgs=on" } else { "fgs=off" }, 1);
        }
        if let Some(foreground) = ui_fg {
            out = out.replacen(
                "mesa=unknown",
                if foreground {
                    "mesa=foreground"
                } else {
                    "mesa=background"
                },
                1,
            );
        }
        out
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

    /// Rewrite the generated `rish` script for a new application id.
    ///
    /// A changed id also clears any warm-up proved under the old script
    /// and recycles the persistent shell, which was spawned with the old
    /// id baked into its environment.
    pub fn set_app_id(&self, app_id: &str) {
        if !rish::valid_app_id(app_id) {
            log::warn!("ignoring invalid application id from the host");
            return;
        }
        let changed = {
            let mut guard = self.app_id.lock().unwrap_or_else(PoisonError::into_inner);
            let changed = guard.as_str() != app_id;
            *guard = app_id.to_owned();
            changed
        };
        if let Err(err) = rish::ensure_rish_script(&rish::shizuku_dir(&self.data_dir), app_id) {
            log::warn!("could not rewrite the rish script: {err}");
        }
        if changed {
            // Only an actual id change invalidates a probed status. The host
            // re-sends the same id after `nativeStart` (and on reattach), so
            // resetting unconditionally would replace a verified `Connected`
            // with `Unknown` and make `return_to_mesa` skip itself again.
            self.set_status(rish::initial_status(&self.data_dir));
            self.warmed.store(false, Ordering::SeqCst);
            self.warmed_uid.store(0, Ordering::SeqCst);
            self.runner.reset();
        }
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

    /// Remember the latest screenshot's image→screen mapping.
    pub fn remember_screen_geometry(&self, geometry: ScreenGeometry) {
        *self
            .screen_geometry
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(geometry);
    }

    /// Image→screen mapping of the latest screenshot, if any was taken.
    pub fn screen_geometry(&self) -> Option<ScreenGeometry> {
        *self
            .screen_geometry
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// Install the live-progress sink (the session forwards each update to
    /// the Android host as `pilot_status`). Passing `None` detaches it.
    ///
    /// The sink is also mirrored into the persistent runner's staged-APK
    /// progress cell, so fast/fallback upload ticks (0%, mid, 100%) reach
    /// the host under the same `status_gate` ordering and cancellation/epoch
    /// check as tool calls.
    pub fn set_status_sink(&self, sink: Option<StatusSink>) {
        let stage_sink = sink.as_ref().map(|inner| {
            let inner = Arc::clone(inner);
            let epoch = Arc::clone(&self.stop_epoch);
            let gate = Arc::clone(&self.status_gate);
            #[cfg(test)]
            let hook_cell = Arc::clone(&self.pre_status_hook);
            let wrapped: persistent::StageProgressSink = Arc::new(
                move |cancel: &CancellationToken,
                      expected_epoch: u64,
                      update: PilotStatusUpdate| {
                    #[cfg(test)]
                    run_hook(&hook_cell);
                    let _gate = gate.lock().unwrap_or_else(PoisonError::into_inner);
                    if cancel.is_cancelled() || epoch.load(Ordering::SeqCst) != expected_epoch {
                        return;
                    }
                    inner(update);
                },
            );
            wrapped
        });
        *self
            .stage_progress
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = stage_sink;
        *self
            .status_sink
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = sink;
    }

    /// Publish one live-progress update to the installed sink under
    /// `status_gate`.
    pub fn emit_status(&self, update: PilotStatusUpdate) {
        let _gate = self
            .status_gate
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        self.emit_status_locked(update);
    }

    /// Publish while `status_gate` is already held (never holds `self.stop`).
    pub(super) fn emit_status_locked(&self, update: PilotStatusUpdate) {
        let sink = self
            .status_sink
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        if let Some(sink) = sink {
            sink(update);
        }
    }

    #[cfg(test)]
    pub(crate) fn set_pre_status_hook(&self, hook: Option<PreStatusHook>) {
        *self
            .pre_status_hook
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = hook;
    }

    #[cfg(test)]
    pub(super) fn run_pre_status_hook(&self) {
        run_hook(&self.pre_status_hook);
    }

    #[cfg(test)]
    pub(crate) fn is_waiting_for_return_lock(&self) -> bool {
        self.return_lock_waiting.load(Ordering::SeqCst)
    }

    /// Install the direct host-request sink (overlay hide/show). Passing
    /// `None` detaches it.
    pub fn set_host_request_sink(&self, sink: Option<HostRequestSink>) {
        *self
            .host_sink
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = sink;
    }

    /// Forward one host request (`kind`, `payload`) to the installed sink
    /// under `status_gate`.
    pub fn emit_host_request(&self, kind: &str, payload: &str) {
        let _gate = self
            .status_gate
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        self.emit_host_request_locked(kind, payload);
    }

    fn emit_host_request_locked(&self, kind: &str, payload: &str) {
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

    /// Priority `return_to_mesa`: bring Mesa back even when a stuck call
    /// holds the serialized slot, bounded by `timeout` end to end.
    ///
    /// Waits briefly for `rish_lock`; when it stays busy, cancels the
    /// stuck holder (the persistent runner kills and respawns its shell,
    /// releasing the lock) and waits again. This manual path has no request
    /// of its own and cancels every live call via [`Self::stop_active`];
    /// the agent tool path cancels only the actual holder (see
    /// [`Self::return_to_mesa_for_call`]).
    /// A still-failing persistent exec — or a lock that never frees —
    /// falls back once to a fresh per-call [`HostRishRunner`], which needs
    /// no slot at all. On success returns the command's rendered output;
    /// failures are the caller's to log, never a reason to fail a turn.
    ///
    /// Used by the manual Back to Mesa button and finalize auto-return;
    /// agent tool calls go through [`Self::return_to_mesa_for_call`].
    pub async fn return_to_mesa(self: &Arc<Self>, timeout: Duration) -> Result<String, String> {
        self.return_to_mesa_inner(timeout, None).await
    }

    /// Agent `return_to_mesa` tool path: carries `call`'s cancellation state
    /// through the lock wait, stuck-holder recovery wait, primary attempt,
    /// fresh fallback, and rotation restore so a Stop prevents any new action.
    ///
    /// The recovery step cancels only the call that actually holds the shell
    /// slot (and the input still queued behind it), never `call` itself and
    /// never an unrelated live call such as a CI watch: the waiting agent
    /// keeps its original cancellation state, so only a real user Stop or
    /// request cancellation can make it give up.
    pub async fn return_to_mesa_for_call(
        self: &Arc<Self>,
        call: &PilotCall,
        timeout: Duration,
    ) -> Result<String, String> {
        self.return_to_mesa_inner(timeout, Some(call)).await
    }

    async fn return_to_mesa_inner(
        self: &Arc<Self>,
        timeout: Duration,
        request: Option<&PilotCall>,
    ) -> Result<String, String> {
        let request_cancel = request.map(|call| &call.token);
        if request_cancel.is_some_and(CancellationToken::is_cancelled) {
            return Err(rish::NOT_SENT.to_owned());
        }
        if !self.status().state.connected() {
            return Err("mesa-pilot return_to_mesa skipped: Shizuku is not connected".to_owned());
        }
        let command = apps::return_to_mesa_command(&self.app_id());
        // The whole return is one foreground change: first wait, recovery,
        // primary attempt, fallback and rotation restore. While it lasts no
        // other shell input may dispatch, and the guard releases that state
        // on every exit (success, timeout, failure, cancellation).
        let change = self.begin_foreground_change();
        let priority = self.return_priority(&command, timeout, Instant::now(), request);
        let out = tokio::time::timeout(timeout, priority)
            .await
            .map_err(|_| {
                format!(
                    "mesa-pilot return_to_mesa timed out after {}ms",
                    timeout.as_millis()
                )
            })??;
        // Back in Mesa: put back the user's pre-Pilot auto-rotate lock
        // (unless Stop arrived right after the return command).
        self.restore_rotation_with_cancel(request_cancel, Some(&change))
            .await;
        drop(change);
        Ok(out)
    }

    /// The priority claim behind [`Self::return_to_mesa`], without the
    /// outer whole-call deadline (the caller applies it).
    ///
    /// Every phase draws from the one caller budget, scaled by
    /// [`return_budgets`]: the lock waits shrink for small budgets,
    /// the primary attempt gets what remains after reserving the
    /// fallback's share, and the fallback runs on the reserve (or
    /// whatever is left when the lock path ate less) — so the
    /// cold-start fallback is never squeezed to nothing by the very
    /// stuck-holder case this path exists for.
    async fn return_priority(
        self: &Arc<Self>,
        command: &str,
        timeout: Duration,
        started: Instant,
        request: Option<&PilotCall>,
    ) -> Result<String, String> {
        let request_cancel = request.map(|call| &call.token);
        let budgets = return_budgets(timeout);
        // One lock future serves the whole recovery, so this call keeps its
        // place in the queue: input queued ahead of it is cancelled below
        // rather than overtaking the return.
        let slot = self.rish_lock.lock();
        tokio::pin!(slot);
        // Whoever holds the slot as the wait begins. Only that same call,
        // still holding it when the wait expires, is considered stuck.
        let observed = self.shell_holder_serial();
        let lock_res = {
            #[cfg(test)]
            let _waiting = ResetFlag::set(&self.return_lock_waiting);
            match request_cancel {
                Some(cancel) => tokio::select! {
                    biased;
                    () = cancel.cancelled() => return Err(rish::NOT_SENT.to_owned()),
                    res = tokio::time::timeout(budgets.lock_wait, &mut slot) => res,
                },
                None => tokio::time::timeout(budgets.lock_wait, &mut slot).await,
            }
        };
        let held = match lock_res {
            Ok(guard) => Some(guard),
            Err(_) => {
                if request_cancel.is_some_and(CancellationToken::is_cancelled) {
                    return Err(rish::NOT_SENT.to_owned());
                }
                // Priority: free the stuck slot so its runner kills and
                // respawns the shell. An agent return cancels only the call
                // that actually holds the slot (and the input queued behind
                // it): it is itself live but is not the holder, and it keeps
                // its own cancellation state, so only a real Stop or request
                // cancellation may end it. The manual Back button has no
                // request of its own and cancels every live call.
                if request.is_some() {
                    self.recover_shell_holder(observed);
                } else {
                    self.stop_active();
                }
                match request_cancel {
                    Some(cancel) => tokio::select! {
                        biased;
                        () = cancel.cancelled() => return Err(rish::NOT_SENT.to_owned()),
                        res = tokio::time::timeout(
                            budgets.lock_wait_after_stop,
                            &mut slot,
                        ) => res.ok(),
                    },
                    None => tokio::time::timeout(budgets.lock_wait_after_stop, &mut slot)
                        .await
                        .ok(),
                }
            }
        };
        if request_cancel.is_some_and(CancellationToken::is_cancelled) {
            return Err(rish::NOT_SENT.to_owned());
        }
        // Begun only after any stop, so this call never inherits a
        // just-cancelled holder token, yet still inherits the agent request's
        // own cancellation token when invoked from an MCP tool call.
        let call = match request_cancel {
            Some(cancel) => self.begin_child_call(cancel),
            None => self.begin_call(),
        };
        call.ensure_live()?;
        if let Some(slot) = held {
            // The primary attempt runs on the remaining budget minus
            // the fallback reserve; the guard drops at the block end
            // so the fallback never queues other calls behind the lock.
            let guard = self.hold_shell(slot, &call.token, true);
            let remaining = timeout.saturating_sub(started.elapsed());
            let primary_budget = remaining.saturating_sub(budgets.fallback_reserve);
            let primary = if primary_budget.is_zero() {
                drop(guard);
                Err(
                    "mesa-pilot return_to_mesa: no budget left for the persistent attempt"
                        .to_owned(),
                )
            } else {
                let _guard = guard;
                self.runner
                    .run_shell_timeout(command, primary_budget, &call.token)
                    .await
            };
            return match primary {
                Ok(output) => Ok(render_return_output(&output)),
                Err(err) => {
                    if call.is_cancelled() {
                        return Err(rish::NOT_SENT.to_owned());
                    }
                    let mapped = self.map_runner_error(err);
                    self.return_within(command, timeout, started, &call.token, mapped)
                        .await
                }
            };
        }
        // The lock stayed busy even after cancelling the holder: the
        // fresh per-call runner needs no slot, so Mesa still comes back.
        self.return_within(
            command,
            timeout,
            started,
            &call.token,
            "mesa-pilot return_to_mesa: rish lock stayed busy after cancelling the active call"
                .to_owned(),
        )
        .await
    }

    /// The fresh per-call fallback on whatever budget remains.
    async fn return_within(
        &self,
        command: &str,
        timeout: Duration,
        started: Instant,
        token: &CancellationToken,
        primary_err: String,
    ) -> Result<String, String> {
        if token.is_cancelled() {
            return Err(rish::NOT_SENT.to_owned());
        }
        let remaining = timeout.saturating_sub(started.elapsed());
        if remaining.is_zero() {
            return Err(format!(
                "{primary_err}; fallback skipped: return budget exhausted"
            ));
        }
        self.return_fallback(command, remaining, token, primary_err)
            .await
    }

    /// One fresh per-call attempt at the return command (idempotent
    /// `am start`), used when the persistent slot cannot serve it.
    async fn return_fallback(
        &self,
        command: &str,
        timeout: Duration,
        token: &CancellationToken,
        primary_err: String,
    ) -> Result<String, String> {
        if token.is_cancelled() {
            return Err(rish::NOT_SENT.to_owned());
        }
        let fallback = HostRishRunner::new(rish::rish_path(&self.data_dir));
        match fallback.run_shell_timeout(command, timeout, token).await {
            Ok(output) => Ok(render_return_output(&output)),
            Err(fallback_err) => Err(format!("{primary_err}; fallback failed: {fallback_err}")),
        }
    }

    /// Consume the left-Mesa record and run the return command exactly
    /// once for it. Returns whether a record was consumed. When Shizuku is
    /// not connected the record is still consumed (the session clears the
    /// host notification either way) but no command runs; the failure is
    /// logged, never surfaced as a turn error.
    pub async fn auto_return_to_mesa(self: &Arc<Self>, timeout: Duration) -> bool {
        if !self.take_left_mesa() {
            return false;
        }
        if let Err(err) = self.return_to_mesa(timeout).await {
            log::warn!("auto return_to_mesa failed: {err}");
        }
        true
    }

    /// Snapshot the system's auto-rotate values before Pilot leaves Mesa,
    /// bound to `call`'s cancellation token.
    pub async fn capture_rotation_for(self: &Arc<Self>, call: &PilotCall) -> Result<(), String> {
        call.ensure_live()?;
        if *self.rotation_saved.lock().unwrap() {
            return Ok(());
        }
        if !self.status().state.connected() {
            return Ok(());
        }
        let out = match self
            .run_with_timeout(call, apps::ROTATION_GET_COMMAND, Duration::from_secs(8))
            .await
        {
            Ok(out) => out,
            Err(_) if call.is_cancelled() => return Err(rish::CANCELLED.to_owned()),
            Err(_) => return Ok(()),
        };
        if let Some((accel, rotation)) = apps::parse_rotation_snapshot(&out.stdout_text()) {
            *self.rotation_snapshot.lock().unwrap() = Some(format!("{accel}:{rotation}"));
            *self.rotation_saved.lock().unwrap() = true;
        }
        Ok(())
    }

    /// Snapshot the system's auto-rotate values before Pilot leaves Mesa.
    ///
    /// Best-effort: only a clean `0|1` / `0..3` pair is kept, and only once
    /// until restored — a later capture never overwrites the user's
    /// pre-Pilot setting with whatever a launched app left behind.
    pub async fn capture_rotation(self: &std::sync::Arc<Self>) {
        let call = self.begin_call();
        let _ = self.capture_rotation_for(&call).await;
    }

    /// Restore the captured auto-rotate values verbatim after the user is
    /// back in Mesa. Clears the snapshot either way so a failed restore
    /// never loops on the next return.
    pub async fn restore_rotation(self: &std::sync::Arc<Self>) {
        self.restore_rotation_with_cancel(None, None).await;
    }

    /// `change` is the foreground change this restore belongs to (the end of
    /// a return); its call is part of that change, not stale input.
    async fn restore_rotation_with_cancel(
        self: &Arc<Self>,
        request_cancel: Option<&CancellationToken>,
        change: Option<&stop::ForegroundChange<'_>>,
    ) {
        if request_cancel.is_some_and(CancellationToken::is_cancelled) {
            return;
        }
        let snapshot = self.rotation_snapshot.lock().unwrap().take();
        *self.rotation_saved.lock().unwrap() = false;
        let Some(snapshot) = snapshot else { return };
        let Some(command) = apps::rotation_restore_command(&snapshot) else {
            return;
        };
        if !self.status().state.connected() {
            return;
        }
        let call = match (request_cancel, change) {
            (_, Some(change)) => self.begin_change_call(request_cancel, change),
            (Some(cancel), None) => self.begin_child_call(cancel),
            (None, None) => self.begin_call(),
        };
        if call.is_cancelled() {
            return;
        }
        let _ = self
            .run_with_timeout(&call, &command, Duration::from_secs(8))
            .await;
    }

    /// Warm the persistent `rish` shell now, while Mesa is foregrounded,
    /// and return the verified `uid` (`2000` on device).
    ///
    /// Takes `rish_lock` so warming never overlaps a tool command. Call
    /// sites that already hold the lock use [`Self::warm_locked`]. A
    /// per-call runner that cannot warm reports `warm-up unsupported`;
    /// callers treat that as best-effort and run their command anyway.
    pub async fn warm_up(self: &Arc<Self>) -> Result<u32, String> {
        let call = self.begin_call();
        self.warm_up_for(&call).await
    }

    /// [`Self::warm_up`] bound to an existing `PilotCall` so Stop cancels
    /// both waiting for `rish_lock` and the warm-up handshake itself.
    pub async fn warm_up_for(self: &Arc<Self>, call: &PilotCall) -> Result<u32, String> {
        let _guard = self.lock_shell(call).await?;
        self.warm_locked(call).await
    }

    /// [`Self::warm_up`] with `rish_lock` already held by the caller.
    ///
    /// Records the failure time so [`Self::ensure_warmed`] can back
    /// off; an explicit [`Self::warm_up`] always attempts immediately.
    async fn warm_locked(&self, call: &PilotCall) -> Result<u32, String> {
        call.ensure_live()?;
        if self.warmed.load(Ordering::SeqCst) {
            return Ok(self.warmed_uid.load(Ordering::SeqCst));
        }
        match self.runner.warm_up(&call.token).await {
            Ok(uid) => {
                self.warmed_uid.store(uid, Ordering::SeqCst);
                self.warmed.store(true, Ordering::SeqCst);
                // A verified warm-up proves the bridge is connected; keep
                // the cached status in step so `return_to_mesa` never
                // skips itself on a stale pre-probe `Unknown`.
                if !self.status().state.connected() {
                    let mut status = self.status();
                    status.state = ShizukuState::Connected;
                    status.uid = uid;
                    status.message = format!("uid={uid}");
                    self.set_status(status);
                }
                Ok(uid)
            }
            Err(err) => {
                *self
                    .warm_failed_at
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner) = Some(Instant::now());
                Err(err)
            }
        }
    }

    /// Best-effort warming before a tool command: first call warms the
    /// shell under the already-held lock; later calls are a flag check.
    /// After a failure, attempts wait out [`WARM_FAILURE_BACKOFF`] so a
    /// down Shizuku costs one handshake per window, not one per tool
    /// call (the runner caches likewise, and the per-call fallback
    /// still runs the command). Warming failure never blocks the
    /// command itself, it is only logged.
    async fn ensure_warmed(&self, call: &PilotCall) {
        if self.warmed.load(Ordering::SeqCst) {
            return;
        }
        let failed_at = *self
            .warm_failed_at
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if let Some(at) = failed_at {
            if at.elapsed() < WARM_FAILURE_BACKOFF {
                log::debug!("mesa-pilot warm-up backing off after a recent failure");
                return;
            }
        }
        if let Err(err) = self.warm_locked(call).await {
            log::debug!("mesa-pilot warm-up skipped for now: {err}");
        }
    }

    /// Map a runner failure for tool results: a structured
    /// [`framing::PilotError::render`] text passes through (with any
    /// still-unknown foreground flags filled from the host mirror),
    /// otherwise the runner's latest rendered failure wins when known.
    fn map_runner_error(&self, err: String) -> String {
        if err.starts_with("mesa-pilot ") {
            return self.fill_host_state_text(err);
        }
        match self.runner.last_error() {
            Some(rendered) => self.fill_host_state_text(rendered),
            None => err,
        }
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

    /// Hide the overlay for `call` and return an RAII restore guard, aborting
    /// immediately without hiding/showing if Stop reached `call`.
    pub async fn begin_capture_for(&self, call: &PilotCall) -> Result<CaptureGuard<'_>, String> {
        call.ensure_live()?;
        {
            let _gate = self
                .status_gate
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            if call.is_cancelled() || call.stop_epoch != self.stop_epoch() {
                return Err(rish::NOT_SENT.to_owned());
            }
            self.emit_host_request_locked("pilot_overlay_hide", "");
        }
        let guard = CaptureGuard {
            service: self,
            stop_epoch: call.stop_epoch,
        };
        tokio::select! {
            biased;
            () = call.token.cancelled() => return Err(rish::CANCELLED.to_owned()),
            () = tokio::time::sleep(CAPTURE_HIDE_DELAY) => {}
        }
        call.ensure_live()?;
        Ok(guard)
    }

    /// Show the pilot progress overlay again after a capture.
    pub fn end_capture(&self) {
        self.emit_host_request("pilot_overlay_show", "");
    }

    /// Restore the overlay on [`CaptureGuard`] drop only if no user Stop
    /// bumped `stop_epoch` since the capture began (serialized under
    /// `status_gate`, never `self.stop`).
    pub(super) fn end_capture_if_epoch(&self, expected_stop_epoch: u64) {
        #[cfg(test)]
        self.run_pre_status_hook();
        let _gate = self
            .status_gate
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if self.stop_epoch() == expected_stop_epoch {
            self.emit_host_request_locked("pilot_overlay_show", "");
        }
    }

    /// RAII pair for [`Self::begin_capture`]: pair the awaited begin
    /// with `let _guard = service.capture_guard();` so the overlay is
    /// shown again on drop — including when an outer deadline drops
    /// the capture future mid-flight, where an explicit
    /// [`Self::end_capture`] call would never run.
    pub fn capture_guard(&self) -> CaptureGuard<'_> {
        CaptureGuard {
            service: self,
            stop_epoch: self.stop_epoch(),
        }
    }

    /// Run one command through the host runner with the call's token.
    ///
    /// Every `rish` call made on behalf of a tool takes `rish_lock` for its
    /// whole lifetime, so two concurrent tool calls never overlap on the
    /// Android host; the first such call also warms the persistent shell
    /// under the same lock. Provisioning and status probes call the runner
    /// directly (single-flight by construction) and bypass the lock.
    /// Runner failures map through [`Self::map_runner_error`] so tool
    /// results carry the structured `PilotError::render()` text unchanged.
    pub async fn run(&self, call: &PilotCall, command: &str) -> Result<RishOutput, String> {
        let _guard = self.lock_shell(call).await?;
        self.ensure_warmed(call).await;
        call.ensure_live()?;
        self.runner
            .run_shell(command, &call.token)
            .await
            .map_err(|err| self.map_runner_error(err))
    }

    /// Run one command with an explicit per-call timeout, serialized.
    pub async fn run_with_timeout(
        &self,
        call: &PilotCall,
        command: &str,
        timeout: Duration,
    ) -> Result<RishOutput, String> {
        let _guard = self.lock_shell(call).await?;
        self.ensure_warmed(call).await;
        call.ensure_live()?;
        self.runner
            .run_shell_timeout(command, timeout, &call.token)
            .await
            .map_err(|err| self.map_runner_error(err))
    }

    /// Run one command with `stdin` bytes piped through, serialized.
    pub async fn run_stdin(
        &self,
        call: &PilotCall,
        command: &str,
        stdin: Vec<u8>,
        timeout: Duration,
    ) -> Result<RishOutput, String> {
        let _guard = self.lock_shell(call).await?;
        self.ensure_warmed(call).await;
        call.ensure_live()?;
        self.runner
            .run_shell_stdin(command, stdin, timeout, &call.token)
            .await
            .map_err(|err| self.map_runner_error(err))
    }

    /// Wait for the serialized shell slot, or give up the moment `call` is
    /// cancelled: a queued call that Stop reached never gets the slot.
    ///
    /// Input that predates a foreground change is refused both before it
    /// queues and once the slot is in hand, so a wait that ends late cannot
    /// run an old action on the screen the change brought to the front.
    async fn lock_shell(&self, call: &PilotCall) -> Result<stop::ShellGuard<'_>, String> {
        call.ensure_live()?;
        self.ensure_foreground_current(call)?;
        let slot = {
            let _queued = self.wait_for_shell(&call.token);
            tokio::select! {
                biased;
                () = call.token.cancelled() => return Err(rish::NOT_SENT.to_owned()),
                slot = self.rish_lock.lock() => slot,
            }
        };
        call.ensure_live()?;
        self.ensure_foreground_current(call)?;
        // Recorded as the holder until the guard drops, warm-up included.
        Ok(self.hold_shell(slot, &call.token, true))
    }

    /// Best-effort cleanup of a host-side temp file, run on its own token.
    ///
    /// A stopped call's token is cancelled, which would silently skip the
    /// `rm`; cleanup of what a call already created must still run. It is
    /// serialized like every command and bounded, and it is never an action.
    ///
    /// Cleanup is not cancellable user work: it holds the slot as a
    /// non-cancellable holder, so shell recovery (an agent `return_to_mesa`)
    /// waits for it instead of interrupting the removal and leaving the
    /// temporary file behind. It keeps its own deadline (`timeout` capped at
    /// [`CLEANUP_TIMEOUT`]); nothing extends it.
    pub async fn run_cleanup(&self, command: &str, timeout: Duration) {
        let fresh = CancellationToken::new();
        let slot = self.rish_lock.lock().await;
        let _guard = self.hold_shell(slot, &fresh, false);
        let budget = timeout.min(CLEANUP_TIMEOUT);
        let _ = self.runner.run_shell_timeout(command, budget, &fresh).await;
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
        if status.state.connected() {
            // Warm the persistent shell while foregrounded (best-effort:
            // the probe already proved the runner answers `id`).
            if let Err(err) = self.warm_up().await {
                log::debug!("mesa-pilot warm-up after provision probe skipped: {err}");
            }
        }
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
        if status.state.connected() {
            if let Err(err) = self.warm_up().await {
                log::debug!("mesa-pilot warm-up after status probe skipped: {err}");
            }
        }
        status
    }
}

/// One in-flight MCP tool call; dropping it unregisters it from the service.
pub struct PilotCall {
    service: Arc<PilotService>,
    id: u64,
    pub token: CancellationToken,
    pub(super) stop_epoch: u64,
    /// Foreground epoch when the call was admitted (see
    /// [`PilotService::ensure_foreground_current`]).
    pub(super) foreground_epoch: u64,
    /// The foreground change this call is part of, if any.
    pub(super) change: Option<u64>,
}

impl PilotCall {
    fn new(
        service: Arc<PilotService>,
        id: u64,
        token: CancellationToken,
        stop_epoch: u64,
        foreground_epoch: u64,
    ) -> Self {
        Self {
            service,
            id,
            token,
            stop_epoch,
            foreground_epoch,
            change: None,
        }
    }

    /// Whether Stop already cancelled this call.
    pub fn is_cancelled(&self) -> bool {
        self.token.is_cancelled()
    }

    /// `Err` when this call was cancelled, so nothing may be sent for it.
    pub fn ensure_live(&self) -> Result<(), String> {
        if self.is_cancelled() {
            Err(rish::NOT_SENT.to_owned())
        } else {
            Ok(())
        }
    }
}

impl Drop for PilotCall {
    fn drop(&mut self) {
        self.service.unregister_call(self.id);
    }
}

#[cfg(test)]
fn run_hook(cell: &Arc<Mutex<Option<PreStatusHook>>>) {
    let hook = cell.lock().unwrap_or_else(PoisonError::into_inner).clone();
    if let Some(hook) = hook {
        hook();
    }
}

#[cfg(test)]
struct ResetFlag<'a>(&'a AtomicBool);

#[cfg(test)]
impl<'a> ResetFlag<'a> {
    fn set(flag: &'a AtomicBool) -> Self {
        flag.store(true, Ordering::SeqCst);
        Self(flag)
    }
}

#[cfg(test)]
impl Drop for ResetFlag<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::SeqCst);
    }
}

/// Rendered `return_to_mesa` output: combined text, or the exit code
/// when the command printed nothing.
fn render_return_output(output: &RishOutput) -> String {
    let text = output.combined();
    let trimmed = text.trim();
    if trimmed.is_empty() {
        format!("exit {}", output.code)
    } else {
        trimmed.to_owned()
    }
}

#[cfg(test)]
mod stop_tests;

#[cfg(test)]
mod tests {
    use std::future::Future;
    use std::pin::Pin;
    use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};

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

    /// Base64 of a tiny valid PNG, as device-side `base64` would print it
    /// on stdout for a `screencap` capture command.
    fn tiny_png_b64_stdout() -> Vec<u8> {
        use base64::{engine::general_purpose::STANDARD, Engine as _};
        use image::{codecs::png::PngEncoder, ExtendedColorType, ImageEncoder, RgbImage};
        let buffer = RgbImage::from_pixel(8, 8, image::Rgb([10, 20, 30]));
        let mut png: Vec<u8> = Vec::new();
        PngEncoder::new(&mut png)
            .write_image(buffer.as_raw(), 8, 8, ExtendedColorType::Rgb8)
            .expect("png encodes");
        STANDARD.encode(&png).into_bytes()
    }

    struct OverlapRunner {
        in_flight: AtomicBool,
        overlapped: AtomicBool,
        png_b64: Vec<u8>,
    }

    impl RishRunner for OverlapRunner {
        fn run_shell<'a>(&'a self, cmd: &'a str, _cancel: &'a CancellationToken) -> RishFuture<'a> {
            Box::pin(async move {
                if self.in_flight.swap(true, Ordering::SeqCst) {
                    self.overlapped.store(true, Ordering::SeqCst);
                }
                tokio::time::sleep(Duration::from_millis(60)).await;
                self.in_flight.store(false, Ordering::SeqCst);
                let stdout = if cmd.contains("screencap") {
                    self.png_b64.clone()
                } else {
                    b"ok".to_vec()
                };
                Ok(RishOutput {
                    code: 0,
                    stdout,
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
            png_b64: tiny_png_b64_stdout(),
        });
        let service = Arc::new(PilotService::with_runner(
            dir.path(),
            DEFAULT_APP_ID,
            runner.clone(),
        ));
        let first_call = service.begin_call();
        let second_call = service.begin_call();
        let third_call = service.begin_call();
        let first_service = Arc::clone(&service);
        let first = tokio::spawn(async move { first_service.run(&first_call, "first").await });
        let second_service = Arc::clone(&service);
        let second = tokio::spawn(async move { second_service.run(&second_call, "second").await });
        // A screenshot capture must serialize on the same `rish_lock`:
        // going through the raw runner would trip the overlap detector.
        let third_service = Arc::clone(&service);
        let third = tokio::spawn(async move {
            super::vision::capture_screenshot(&third_service, &third_call, None, None, None).await
        });
        let first_output = first.await.expect("first task").expect("first call");
        let second_output = second.await.expect("second task").expect("second call");
        let shot = third
            .await
            .expect("third task")
            .expect("screenshot capture");
        assert_eq!(first_output.stdout_text(), "ok");
        assert_eq!(second_output.stdout_text(), "ok");
        assert_eq!((shot.width, shot.height), (8, 8));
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
    fn annotate_and_error_text_fill_host_state_once_set() {
        use super::framing::{PilotError, PilotPhase};
        let dir = tempdir().expect("tempdir");
        let service = PilotService::with_runner(dir.path(), DEFAULT_APP_ID, Arc::new(SlowRunner));
        assert_eq!(service.host_state(), (None, None));
        let err = PilotError {
            phase: PilotPhase::CommandTimeout,
            elapsed_ms: 42,
            fgs_active: None,
            ui_foreground: None,
            stderr_tail: "slow".to_owned(),
            detail: "command timed out".to_owned(),
        };
        let rendered = service.annotate(err.clone());
        assert!(
            rendered.contains("(fgs=unknown, mesa=unknown)"),
            "{rendered}"
        );

        service.set_host_state(true, false);
        assert_eq!(service.host_state(), (Some(true), Some(false)));
        let rendered = service.annotate(err);
        assert!(rendered.contains("(fgs=on, mesa=background)"), "{rendered}");
        let mapped = service.map_runner_error(
            "mesa-pilot command_timeout after 42ms (fgs=unknown, mesa=unknown): \
             command timed out\nstderr: slow"
                .to_owned(),
        );
        assert!(mapped.contains("(fgs=on, mesa=background)"), "{mapped}");

        // Option values round-trip too, and known structured values win.
        service.set_host_state(Some(false), Some(true));
        assert_eq!(service.host_state(), (Some(false), Some(true)));
        let known = PilotError {
            fgs_active: Some(true),
            ui_foreground: Some(false),
            ..PilotError {
                phase: PilotPhase::Spawn,
                elapsed_ms: 1,
                fgs_active: None,
                ui_foreground: None,
                stderr_tail: String::new(),
                detail: "spawn failed".to_owned(),
            }
        };
        assert!(service
            .annotate(known)
            .contains("(fgs=on, mesa=background)"));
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

    struct SleepyRunner {
        entered: AtomicBool,
    }

    impl RishRunner for SleepyRunner {
        fn run_shell<'a>(&'a self, cmd: &'a str, cancel: &'a CancellationToken) -> RishFuture<'a> {
            Box::pin(async move {
                if cmd.contains("sleep") {
                    self.entered.store(true, Ordering::SeqCst);
                    cancel.cancelled().await;
                    return Err("stopped".to_owned());
                }
                Ok(RishOutput {
                    code: 0,
                    stdout: b"returned\n".to_vec(),
                    stderr: String::new(),
                })
            })
        }
    }

    #[tokio::test]
    async fn return_to_mesa_cancels_a_stuck_holder_and_still_runs() {
        let dir = tempdir().expect("tempdir");
        let runner = Arc::new(SleepyRunner {
            entered: AtomicBool::new(false),
        });
        let service = Arc::new(PilotService::with_runner(
            dir.path(),
            DEFAULT_APP_ID,
            runner.clone(),
        ));
        service.set_status(connected_status());
        let holder_call = service.begin_call();
        let holder_service = Arc::clone(&service);
        let holder =
            tokio::spawn(async move { holder_service.run(&holder_call, "sleep 30").await });
        for _ in 0..200 {
            if runner.entered.load(Ordering::SeqCst) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(runner.entered.load(Ordering::SeqCst), "holder never ran");
        let started = Instant::now();
        let text = service
            .return_to_mesa(Duration::from_secs(10))
            .await
            .expect("priority return succeeds");
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "priority return took {:?}",
            started.elapsed()
        );
        assert_eq!(text, "returned");
        let holder_err = holder
            .await
            .expect("holder task")
            .expect_err("stuck holder cancelled");
        assert_eq!(holder_err, "stopped");
    }

    #[test]
    fn return_budgets_scale_to_the_caller_timeout() {
        let five = super::return_budgets(Duration::from_secs(5));
        assert_eq!(five.lock_wait, Duration::from_millis(625));
        assert_eq!(five.lock_wait_after_stop, Duration::from_millis(1250));
        assert_eq!(five.fallback_reserve, Duration::from_millis(1250));
        let twenty = super::return_budgets(Duration::from_secs(20));
        assert_eq!(twenty.lock_wait, Duration::from_millis(1500));
        assert_eq!(twenty.lock_wait_after_stop, Duration::from_secs(3));
        assert_eq!(twenty.fallback_reserve, Duration::from_secs(4));
        // Even with both lock waits exhausted, every budget leaves the
        // primary attempt (and the reserved fallback) a real share.
        for secs in [1_u64, 2, 5, 10, 20] {
            let budgets = super::return_budgets(Duration::from_secs(secs));
            let spent = budgets.lock_wait + budgets.lock_wait_after_stop + budgets.fallback_reserve;
            assert!(
                spent < Duration::from_secs(secs),
                "{secs}s budget spent {spent:?} before the primary attempt"
            );
        }
    }

    struct WarmFailRunner {
        warm_calls: AtomicU32,
    }

    impl RishRunner for WarmFailRunner {
        fn run_shell<'a>(
            &'a self,
            _cmd: &'a str,
            _cancel: &'a CancellationToken,
        ) -> RishFuture<'a> {
            Box::pin(async move {
                Ok(RishOutput {
                    code: 0,
                    stdout: b"ok\n".to_vec(),
                    stderr: String::new(),
                })
            })
        }

        fn warm_up<'a>(
            &'a self,
            _cancel: &'a CancellationToken,
        ) -> Pin<Box<dyn Future<Output = Result<u32, String>> + Send + 'a>> {
            Box::pin(async move {
                self.warm_calls.fetch_add(1, Ordering::SeqCst);
                Err("mesa-pilot binder_handshake after 8000ms \
                     (fgs=unknown, mesa=unknown): handshake stalled"
                    .to_owned())
            })
        }
    }

    #[tokio::test]
    async fn failed_warm_up_backs_off_for_tool_calls_but_explicit_warm_retries() {
        let dir = tempdir().expect("tempdir");
        let runner = Arc::new(WarmFailRunner {
            warm_calls: AtomicU32::new(0),
        });
        let service = Arc::new(PilotService::with_runner(
            dir.path(),
            DEFAULT_APP_ID,
            runner.clone(),
        ));
        let call = service.begin_call();
        service.run(&call, "echo a").await.expect("first run");
        service
            .run(&call, "echo b")
            .await
            .expect("second run backs off");
        assert_eq!(runner.warm_calls.load(Ordering::SeqCst), 1);
        assert!(service.warm_up().await.is_err(), "explicit warm retries");
        assert_eq!(runner.warm_calls.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn capture_guard_shows_the_overlay_again_when_dropped() {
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
        let dropped = tokio::time::timeout(Duration::from_millis(500), async move {
            service.begin_capture().await;
            let _guard = service.capture_guard();
            tokio::time::sleep(Duration::from_secs(30)).await;
        })
        .await;
        assert!(dropped.is_err(), "outer deadline drops the capture future");
        assert_eq!(
            requests.lock().expect("requests").clone(),
            vec![
                ("pilot_overlay_hide".to_owned(), String::new()),
                ("pilot_overlay_show".to_owned(), String::new()),
            ]
        );
    }

    struct WarmOkRunner {
        warm_calls: AtomicU32,
        resets: AtomicU32,
    }

    impl RishRunner for WarmOkRunner {
        fn run_shell<'a>(
            &'a self,
            _cmd: &'a str,
            _cancel: &'a CancellationToken,
        ) -> RishFuture<'a> {
            Box::pin(async move {
                Ok(RishOutput {
                    code: 0,
                    stdout: b"returned\n".to_vec(),
                    stderr: String::new(),
                })
            })
        }

        fn warm_up<'a>(
            &'a self,
            _cancel: &'a CancellationToken,
        ) -> Pin<Box<dyn Future<Output = Result<u32, String>> + Send + 'a>> {
            Box::pin(async move {
                self.warm_calls.fetch_add(1, Ordering::SeqCst);
                Ok(2000)
            })
        }

        fn reset(&self) {
            self.resets.fetch_add(1, Ordering::SeqCst);
        }
    }

    #[tokio::test]
    async fn set_app_id_change_clears_warm_state() {
        let dir = tempdir().expect("tempdir");
        let runner = Arc::new(WarmOkRunner {
            warm_calls: AtomicU32::new(0),
            resets: AtomicU32::new(0),
        });
        let service = Arc::new(PilotService::with_runner(
            dir.path(),
            DEFAULT_APP_ID,
            runner.clone(),
        ));
        assert_eq!(service.warm_up().await.expect("warm-up"), 2000);
        assert!(service.warmed.load(Ordering::SeqCst));
        assert_eq!(service.warmed_uid.load(Ordering::SeqCst), 2000);

        // Re-reporting the same id keeps the proved warm-up and the live
        // bridge status untouched (the host re-sends it after `nativeStart`).
        service.set_app_id(DEFAULT_APP_ID);
        assert!(service.warmed.load(Ordering::SeqCst));
        assert!(service.status().state.connected());
        assert_eq!(runner.resets.load(Ordering::SeqCst), 0);

        // A changed id clears the warm-up and the probed status, and
        // recycles the runner shell that was spawned under the old script.
        service.set_app_id("com.thamir.mesa.dev");
        assert!(!service.warmed.load(Ordering::SeqCst));
        assert!(!service.status().state.connected());
        assert_eq!(service.warmed_uid.load(Ordering::SeqCst), 0);
        assert_eq!(runner.resets.load(Ordering::SeqCst), 1);

        // The next warm-up proves the new id from scratch.
        assert_eq!(service.warm_up().await.expect("re-warm"), 2000);
        assert!(service.warmed.load(Ordering::SeqCst));
        assert_eq!(runner.warm_calls.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn warm_up_marks_status_connected() {
        let dir = tempdir().expect("tempdir");
        let runner = Arc::new(WarmOkRunner {
            warm_calls: AtomicU32::new(0),
            resets: AtomicU32::new(0),
        });
        let service = Arc::new(PilotService::with_runner(
            dir.path(),
            DEFAULT_APP_ID,
            runner.clone(),
        ));
        assert!(!service.status().state.connected());
        assert_eq!(service.warm_up().await.expect("warm-up"), 2000);
        let status = service.status();
        assert_eq!(status.state, mesa_proto::ShizukuState::Connected);
        assert!(status.state.connected());
        assert_eq!(status.uid, 2000);
        // With the cached status connected, the auto-return path runs its
        // command instead of skipping itself on a stale `Unknown`.
        service.mark_left_mesa();
        assert!(service.auto_return_to_mesa(Duration::from_secs(5)).await);
        assert!(!service.pilot_left_mesa());
    }
}

//! Single actor task that owns chat and PTY state for one daemon.

mod app_ops;
mod assistant_agent_ops;
mod assistant_ops;
mod attach_ops;
mod backup_ops;
mod checkpoint_ops;
mod ci_ops;
mod files_ops;
mod frame_stats;
pub(crate) mod gen_ops;
mod git_ops;
mod handlers;
mod handoff;
mod harness_gen_ops;
mod harness_ops;
mod harness_status;
mod health;
mod history_ops;
#[cfg(test)]
mod isolation_tests;
mod local_llm_ops;
#[cfg(test)]
mod loop_tests;
mod mcp_ops;
#[cfg(test)]
mod model_refresh_tests;
pub(crate) mod models_ops;
mod notify_ops;
mod orchestrator;
mod permission_ops;
mod pilot_live_ops;
mod pilot_ops;
mod pilot_session_ops;
mod project_ops;
mod queue_ops;
mod selftest;
mod shell_ops;
mod skill_ops;
mod table_ops;
mod tools_ops;

/// Guest command helpers, shared with the speech setup probe.
pub(crate) use tools_ops::{guest_output, guest_output_full};
mod speech_ops;
mod turn_target;
mod ubuntu_ops;
mod ui_draft_ops;
#[cfg(test)]
mod ui_draft_preview_tests;
#[cfg(test)]
mod ui_draft_revision_tests;
#[cfg(test)]
mod ui_draft_watch_tests;
mod update_ops;
mod voice_ops;

use std::collections::{HashMap, HashSet};
use std::sync::mpsc::Sender as StdSender;
use std::sync::Arc;

use mesa_proto::{
    AppearanceMode, CiRun, DevToolInfo, GitHubDeviceFlow, GitHubRepo, GitResult, HarnessId,
    HarnessInfo, HarnessLog, HarnessModelEntry, McpTestResult, QueuedItemSummary, QuotaSettings,
    RootfsProgress, SectionedRunSummary, SectionedSettings, ShizukuStatus, ThinkingLevel,
    TurnCheckpointSummary, UpdateStatus, SHELL_STREAM_ID,
};
use tokio::sync::mpsc::{self, Receiver, UnboundedReceiver, UnboundedSender};
use tokio::time::{interval_at, Instant, MissedTickBehavior};
use tokio_util::sync::CancellationToken;

use crate::attachments::StagedAttachment;
use crate::chat::ChatFlood;
use crate::config::{
    CHAT_TICK, CI_POLL_INTERVAL, PILOT_TICK, PROC_SCAN_INTERVAL, PTY_TICK, REAP_INTERVAL,
    SHELL_READ_CHUNK, STATS_TICK,
};
use crate::conv_writer::ConvCmd;
use crate::generation::GenEvent;
use crate::procmon::{clk_tck, online_cpus, CpuMeter, ProcScanner, TreeSummary};
use crate::pty::PtyState;
use crate::shared::Shared;
use crate::shell::{default_reap_mode, ReapMode, ShellSession};
use crate::stats::RateMeter;
use crate::transport::Transport;
use crate::ui_draft::runner::PreviewJob;
use crate::update::ReleaseInfo;
use crate::writer::WriterCmd;

pub use self::pilot_session_ops::{MicChunk, MicLink};
use self::shell_ops::{next_shell_output, HealthState};

/// Control messages handled ahead of inbound traffic and ticks.
#[derive(Debug)]
pub enum SessionCmd {
    Reattach {
        epoch: u64,
    },
    /// Stop every live shell and reply with the number of survivors.
    StopSessions {
        done: StdSender<u32>,
    },
    /// Emit one fresh health frame after a host-state change.
    HealthNow,
    /// Republish the Phase 1 app snapshot after a key/state change.
    PublishApp,
    /// Rewrite harness MCP configs after a vault secret or the rootfs arrives.
    SyncMcp,
    /// Ensure Ubuntu is installed (best-effort; never blocks the actor).
    EnsureUbuntu {
        force: bool,
    },
    /// Result of an Android host action (install, open_url, ...).
    HostNotice {
        scope: String,
        ok: bool,
        text: String,
    },
    /// A SAF-picked file was copied into app-private storage by the shell.
    FilePicked {
        request_id: String,
        path: String,
        name: String,
        mime: String,
    },
    /// Notification/overlay action (`stop` / `back_to_mesa`) from the host.
    PilotAction {
        action: String,
    },
    /// Preview WebView console lines relayed by the host shim (plain strings).
    PreviewConsole {
        lines: Vec<String>,
    },
    /// One `SpeechRecognizer` callback (`partial` | `final` | `error`) from
    /// the host shim via JNI `nativeSpeechEvent`.
    SpeechEvent {
        kind: String,
        text: String,
    },
    /// The daemon's bounded microphone queue was full and lost a chunk. The
    /// actor suspends that run's input instead of transcribing across the gap.
    PilotAudioDropped {
        run_id: String,
    },
    /// One event from an assistant surface (the compact command activity, the
    /// floating mic or the assistant service): its kind, the invocation it
    /// belongs to and a bounded payload, from JNI `nativeAssistantEvent`.
    Assistant {
        kind: String,
        invocation: String,
        payload: String,
    },
    Shutdown,
}

/// The next microphone chunk. A closed queue is dropped, and the branch then
/// waits forever, so the loop never spins on a closed channel.
async fn next_mic_chunk(slot: &mut Option<Receiver<MicChunk>>) -> Option<MicChunk> {
    let Some(rx) = slot.as_mut() else {
        return std::future::pending().await;
    };
    let chunk = rx.recv().await;
    if chunk.is_none() {
        *slot = None;
    }
    chunk
}

/// Owns every mutable piece of Spike 1 state; nothing here is locked.
pub struct Session {
    shared: Arc<Shared>,
    writer_tx: StdSender<WriterCmd>,
    outbound_tx: mpsc::Sender<Vec<u8>>,
    chat: Option<ChatFlood>,
    /// In-flight assistant turns keyed by message id.
    gens: HashMap<String, LiveGen>,
    /// Monotonic id stamped on every spawned generation before it starts.
    next_gen_id: u64,
    /// Producer half cloned into every spawned generation task.
    gen_tx: UnboundedSender<GenEvent>,
    /// Receiver half taken once by `run` to avoid a second `self` borrow.
    gen_rx: Option<UnboundedReceiver<GenEvent>>,
    /// Producer half for Claude approval requests; the receiver is
    /// drained beside `gen_rx` in `run` and folded into `permission_ops`.
    permission_tx: UnboundedSender<crate::harness::PermissionRequestMsg>,
    /// Receiver half taken once by `run`, paired with `permission_tx`.
    permission_rx: Option<UnboundedReceiver<crate::harness::PermissionRequestMsg>>,
    /// Producer half cloned into background tasks (model refresh, git, ...).
    aux_tx: UnboundedSender<AuxEvent>,
    /// Receiver half taken once by `run`, paired with `aux_tx`.
    aux_rx: Option<UnboundedReceiver<AuxEvent>>,
    /// Hands-free microphone chunks from the daemon's bounded queue. Absent
    /// until the daemon attaches one; `drive` takes it once.
    mic_rx: Option<Receiver<MicChunk>>,
    /// Generation and loss flag shared with the daemon's microphone entry point.
    mic: Arc<MicLink>,
    /// Pending interactive permission prompts in arrival order.
    pub(super) pending_permissions: Vec<permission_ops::PendingPermission>,
    /// "Allow for session" rules per chat session (never persisted).
    pub(super) session_allowlists: permission_ops::AllowlistMap,
    /// Which model refresh request is current per provider; a response to any
    /// other request (or after a config change) is dropped.
    refresh_guard: models_ops::RefreshGuard,
    /// Latest non-secret Ubuntu bootstrap progress.
    rootfs: RootfsProgress,
    /// Non-secret APK updater state replayed to the UI.
    update: UpdateStatus,
    /// Parsed latest release, kept only in the actor (never on the wire).
    latest_release: Option<ReleaseInfo>,
    /// Non-secret status of all hosted CLI harnesses.
    harnesses: [HarnessInfo; 3],
    /// Harnesses whose last headless turn reported an auth error. In-memory
    /// only; cleared on a successful probe, verified turn or completed login.
    harness_auth_failed: HashSet<HarnessId>,
    /// Login command channels, one per harness while its PTY is live.
    harness_logins: HashMap<HarnessId, UnboundedSender<crate::harness::LoginCommand>>,
    /// One-time login URLs, kept in the actor for the Open Custom Tab button.
    harness_urls: HashMap<HarnessId, String>,
    /// Non-secret CLI preferences loaded from SQLite (legacy JSON imported once).
    harness_prefs: harness_ops::HarnessPrefs,
    /// Persisted Dark/Light/System palette replayed in every snapshot.
    appearance: AppearanceMode,
    /// Non-secret status of the seven guest developer tools.
    dev_tools: Vec<DevToolInfo>,
    /// Global auto-commit-after-turn default from `app_meta`.
    auto_commit_global: bool,
    /// Checkpoint summaries for the active session.
    checkpoints: Vec<TurnCheckpointSummary>,
    /// Visible per-session send queues, pending steers and pause reasons.
    book: queue_ops::QueueBook,
    /// Staged attachment chips shared by the composer and the next turn.
    attachments: Vec<StagedAttachment>,
    /// Attachment folder name for a chat that does not exist yet.
    draft_key: String,
    /// Attachments consumed by the next `GenerationRequest`.
    pending_turn_attachments: Vec<StagedAttachment>,
    /// Pending host file pick: `(request_id, "media" | "file")`.
    pending_pick: Option<(String, String)>,
    next_queue_id: u64,
    /// GitHub Actions watcher state (see [`CiState`]).
    ci: CiState,
    /// Orchestrator Mode run state and persisted controls (see [`SectionState`]).
    section: SectionState,
    /// Table Mode run state (see [`TableState`]).
    table: TableState,
    /// Connected GitHub login mirrored from `app_meta` (never a token).
    github_username: String,
    /// Shizuku/`mesa-pilot` bridge session state (see [`PilotSessionState`]).
    pilot: PilotSessionState,
    /// Automatic returns to Mesa still running off the actor, by hold id (see
    /// `pilot_ops::begin_auto_return`). Each one keeps its session busy and
    /// owns the keep-alive slot of the turn that started it.
    pilot_returns: HashMap<u64, pilot_ops::PilotReturnHold>,
    /// Last hold id handed out. Ids are never reused, so a late completion
    /// can never match a newer hold.
    next_pilot_return: u64,
    /// Set once teardown begins (shutdown or a closed channel). Finalizers
    /// still persist and flush, but they start no automatic return and no
    /// queued dispatch (see `teardown`).
    tearing_down: bool,
    /// Phase 5 Draft UI session state (at most one active draft at a time).
    ui_draft: ui_draft_ops::UiDraftSessionState,
    /// Full Device Self-Test run state (see `selftest`): the
    /// single-flight flag, live step rows behind the Diagnostics timeline
    /// and the device-info lines folded into the final Markdown report.
    device_selftest: selftest::DeviceSelfTestState,
    /// Show the per-turn token/cost footer (Settings → Usage & Quota),
    /// persisted under the `usage_footer` meta key, default on.
    usage_footer: bool,
    /// User USD rate overrides (`pricing_overrides` meta JSON), reloaded at
    /// startup and whenever a usage summary is requested.
    pricing_overrides: String,
    /// Quota Saver controls, persisted under the `quota_settings` meta key
    /// (JSON) and replayed in every snapshot; applied to each API turn.
    quota_settings: QuotaSettings,
    /// Bounded (500) preview-console lines for the current page session;
    /// cleared whenever a new preview is opened.
    preview_console: Vec<String>,
    /// Voice-to-prompt capture state (see [`VoiceState`]).
    voice: VoiceState,
    /// Settings → Pilot Live preview state (see [`pilot_live_ops`]).
    pilot_live: pilot_live_ops::PilotLiveState,
    /// Pilot Live session state (see [`pilot_session_ops`]).
    pilot_session: pilot_session_ops::PilotSessionState,
    /// The Android assistant controller (see [`assistant_ops`]).
    assistant: assistant_ops::AssistantState,
    /// Probes that only the app screens need (update check, Shizuku, CLI
    /// harness status, agy models) wait for the first screen to attach, so a
    /// command given before any screen exists starts no network or Shizuku work.
    cold_probes_pending: bool,
    /// Local GGUF selections (model file, ctx, threads), persisted under
    /// the `local_llm_settings` meta key; the provider row itself is
    /// synthesized in snapshots from the scanned guest models.
    local_llm_settings: crate::local_llm::LocalLlmSettings,
    /// Guards overlapping idle-stop tasks for the local server.
    local_llm_stopping: bool,
    /// Lazily built HTTP client, cheap to clone for each turn.
    http: Option<reqwest::Client>,
    last_run_id: u64,
    pty: PtyState,
    rate: RateMeter,
    chat_at: Instant,
    stats_at: Instant,
    shell: Option<ShellSession>,
    /// Monotonically increasing id assigned to every spawned shell session.
    shell_generation: u64,
    /// Guard against re-entrant restarts while tearing down/spawning a shell.
    restarting_shell: bool,
    /// Last shell stream geometry, reused by the seccomp respawn path.
    shell_stream_id: u32,
    shell_cols: u16,
    shell_rows: u16,
    reap_mode: ReapMode,
    health: HealthState,
    /// Reused `/proc` scan and CPU scratch state for the PPK health loop.
    scanner: ProcScanner,
    cpu: CpuMeter,
    last_summary: TreeSummary,
    bg_cpu_permille: u32,
    last_proc_at: Instant,
    /// Handler-call counters observed by the loop tests (test builds only).
    #[cfg(test)]
    probe: Arc<LoopProbe>,
}

/// Handler-call counters for the loop tests. Each counter is bumped by the
/// production handler it names, and by nothing else.
#[cfg(test)]
#[derive(Default)]
pub(crate) struct LoopProbe {
    /// Calls to `on_chat_tick`, the 33 ms chat cadence arm.
    pub(crate) chat_ticks: std::sync::atomic::AtomicU64,
    /// Calls to `on_pty_tick`, the 4 ms PTY arm.
    pub(crate) pty_ticks: std::sync::atomic::AtomicU64,
    /// Seat-map builds in `table_seat_meta`.
    pub(crate) seat_map_builds: std::sync::atomic::AtomicU64,
    /// HTTP clients built by `http_client`. Zero means no request could be made.
    pub(crate) http_clients: std::sync::atomic::AtomicU64,
}

/// Voice-to-prompt capture state owned by the session actor.
struct VoiceState {
    /// Engine selection (`speech` default, `whisper` opt-in), persisted
    /// under the `voice_engine` meta key.
    engine: String,
    /// Speech setup: the engine, the model and the microphone answer.
    speech: speech_ops::SpeechState,
    /// Whether a voice capture is currently running.
    listening: bool,
    /// Host WAV being recorded for the Whisper path, if any.
    recording: Option<std::path::PathBuf>,
}

impl Default for VoiceState {
    fn default() -> Self {
        Self {
            engine: mesa_proto::VOICE_ENGINE_SPEECH.to_owned(),
            speech: speech_ops::SpeechState::default(),
            listening: false,
            recording: None,
        }
    }
}

impl VoiceState {
    /// End any live capture and drop the staging slot, returning whether a
    /// Whisper recording was abandoned (the caller then stops the recorder).
    /// The persisted engine choice and probe result are retained.
    fn reset(&mut self) -> bool {
        self.listening = false;
        self.recording.take().is_some()
    }
}

/// GitHub Actions watcher state owned by the session actor.
#[derive(Default)]
struct CiState {
    /// Latest non-secret status merged from poll results.
    status: mesa_proto::CiStatus,
    /// `owner/repo` currently watched, empty when disabled.
    repository: String,
    /// Guards against overlapping CI polls from control bodies and the tick.
    inflight: bool,
}

impl CiState {
    /// Clear transient poll state at shutdown; the watched repository and
    /// last merged status stay inspectable until the actor drops.
    fn reset(&mut self) {
        self.inflight = false;
        self.status.watching = false;
    }
}

/// Orchestrator Mode run state plus its persisted controls.
#[derive(Default)]
struct SectionState {
    /// Live sectioned turns keyed by run id.
    runs: HashMap<String, SectionedRunSummary>,
    /// Guest git context and project repo retained for section merges.
    git: HashMap<String, (crate::git::checkpoint::GitContext, std::path::PathBuf)>,
    /// Spawn inputs retained per live run (waves, approval, conflict retry).
    contexts: HashMap<String, orchestrator::SectionContext>,
    /// Planned sections awaiting approval/worktrees (the pre-wave plan queue).
    pending: HashMap<String, std::collections::VecDeque<orchestrator::PendingSection>>,
    /// Worktree-ready jobs not yet spawned because the concurrency wave is full.
    ready: HashMap<String, std::collections::VecDeque<orchestrator::SectionJob>>,
    /// Spawned jobs by section id (quota-fallback retries, conflict retry).
    jobs: HashMap<String, orchestrator::SectionJob>,
    /// Section ids whose quota-fallback attempt was already spent.
    fallback_used: HashSet<String>,
    /// Review rows whose single fresh Reviewer retry was already spent
    /// (one per logical review, shared across fallback and reattach).
    review_retried: HashSet<String>,
    /// Current attempt number per review row (absent = first attempt).
    review_attempts: HashMap<String, u32>,
    /// Settled review decision per review row, consumed by the stage
    /// finisher; display text never decides routing.
    review_outcomes: HashMap<String, mesa_proto::ReviewOutcome>,
    /// Working-tree fingerprint taken when a writable (Execute/Fix/section)
    /// job spawned, keyed by section id: a job that "completes" without
    /// changing it wrote nothing to disk and is failed instead.
    baselines: HashMap<String, String>,
    /// Persisted sectioned-mode controls mirrored into every snapshot.
    settings: SectionedSettings,
}

impl SectionState {
    /// Drop every in-memory trace of one finished run (transient maps only;
    /// persisted settings are untouched).
    fn forget_run(&mut self, run_id: &str) {
        self.git.remove(run_id);
        self.contexts.remove(run_id);
        self.pending.remove(run_id);
        self.ready.remove(run_id);
        let spent: Vec<String> = self
            .jobs
            .iter()
            .filter(|(_, job)| job.row.run_id == run_id)
            .map(|(id, _)| id.clone())
            .collect();
        for section_id in spent {
            self.fallback_used.remove(&section_id);
            self.baselines.remove(&section_id);
            self.review_retried.remove(&section_id);
            self.review_attempts.remove(&section_id);
            self.review_outcomes.remove(&section_id);
        }
        self.jobs.retain(|_, job| job.row.run_id != run_id);
    }

    /// Clear all live run state at shutdown; persisted settings are retained.
    fn reset(&mut self) {
        self.runs.clear();
        self.git.clear();
        self.contexts.clear();
        self.pending.clear();
        self.ready.clear();
        self.jobs.clear();
        self.fallback_used.clear();
        self.review_retried.clear();
        self.review_attempts.clear();
        self.review_outcomes.clear();
        self.baselines.clear();
    }
}

/// Table Mode run state owned by the session actor.
#[derive(Default)]
struct TableState {
    /// Table runs (live and just-finished) keyed by run id.
    runs: HashMap<String, mesa_proto::TableRunSummary>,
    /// Spawn inputs retained per live table run.
    contexts: HashMap<String, table_ops::TableContext>,
}

impl TableState {
    /// Drop one run's spawn inputs once its outcome is recorded; the run
    /// summary itself stays for replay/pruning.
    fn forget_context(&mut self, run_id: &str) {
        self.contexts.remove(run_id);
    }

    /// Clear all table state at shutdown.
    fn reset(&mut self) {
        self.runs.clear();
        self.contexts.clear();
    }
}

/// Shizuku/`mesa-pilot` bridge session state owned by the actor.
#[derive(Default)]
struct PilotSessionState {
    /// Latest Shizuku/`mesa-pilot` bridge status.
    shizuku: ShizukuStatus,
    /// Whether a stoppable `mesa-pilot` run or call was active at the last poll.
    active: bool,
    /// Cached `builtin-mesa-pilot` enabled state (`None` before first load).
    mcp_enabled: Option<bool>,
    /// Live agent runs holding the host foreground keep-alive: one per
    /// inserted live generation (API, harness, section and table seats
    /// alike), plus the background self-test while it runs. The host is
    /// told only on the `0 -> 1` / `1 -> 0` edges (see `pilot_ops`).
    keepalive_count: u32,
    /// Whether the zero-token background self-test is currently running;
    /// a second start frame while it runs is rejected so its keep-alive
    /// slot can never be taken (or leaked) twice.
    selftest_running: bool,
    /// Optional floating-pill overlay toggle (Settings → Shizuku/Pilot),
    /// persisted under the `pilot_overlay` meta key and replayed in every
    /// snapshot. The pill itself is rendered by the thin Kotlin shim.
    overlay: bool,
}

impl PilotSessionState {
    /// Clear transient pilot activity at shutdown; the bridge status and
    /// the persisted overlay toggle are retained.
    fn reset(&mut self) {
        self.active = false;
        self.keepalive_count = 0;
        self.selftest_running = false;
    }
}

/// Results from background tasks that must be applied on the actor thread.
pub(crate) enum AuxEvent {
    /// Completion of one automatic return to Mesa. Exactly one arrives per
    /// hold: the worker sends it on every exit, including a panic or abort.
    PilotReturned {
        hold: u64,
        result: Result<String, String>,
    },
    /// The one result of a Pilot Live run (exactly one per run, even on a
    /// panic). Stale runs are dropped by the session.
    PilotLiveFinished {
        run_id: String,
        outcome: mesa_proto::PilotLiveOutcome,
    },
    /// The latest state of one Pilot Live session run. Stale runs are dropped.
    PilotSessionView {
        run_id: String,
        view: mesa_proto::PilotSessionView,
    },
    /// The one end of a Pilot Live session run (exactly one per run).
    PilotSessionEnded {
        run_id: String,
        end: crate::pilot::session_run::SessionEnd,
    },
    /// The transcript of one Hands-free utterance. Only the newest id of a
    /// capture generation that is still current counts.
    PilotUtterance {
        run_id: String,
        id: u64,
        generation: u64,
        result: Result<String, String>,
    },
    /// The deadline armed for one assistant step fired. Only the token the live
    /// invocation is waiting on ends a step.
    AssistantDeadline {
        invocation: String,
        token: u64,
    },
    /// The transcript of the assistant's one utterance, for its capture id.
    AssistantHeard {
        invocation: String,
        capture: u64,
        result: Result<String, String>,
    },
    /// One event from the assistant's model session, for the session it names.
    Agent {
        run: u64,
        event: crate::assistant_agent::worker::AgentEvent,
    },
    /// The transcript of the microphone-only voice test's one phrase.
    VoiceTestUtterance {
        id: String,
        capped: bool,
        result: Result<String, String>,
    },
    ModelsRefreshed {
        provider_id: String,
        /// The request this answers, from `RefreshGuard::begin`.
        request: u64,
        /// [`models_ops::endpoint_key`] of the endpoint that was queried.
        endpoint: String,
        result: Result<Vec<String>, String>,
    },
    RootfsProgress(RootfsProgress),
    ToolchainDone {
        ok: bool,
        text: String,
    },
    GitResult(GitResult),
    /// Non-secret notice emitted from a detached background task.
    Notice {
        scope: String,
        ok: bool,
        text: String,
    },
    /// New updater state produced by a background task.
    Update(UpdateStatus),
    /// Parsed release metadata; never leaves the actor.
    UpdateRelease(Option<ReleaseInfo>),
    /// One-time browser URL from a managed login PTY, mirrored into
    /// `HarnessInfo.login_url` for the Copy-link button.
    HarnessLoginUrl {
        id: HarnessId,
        url: String,
    },
    /// Sanitised console line from a managed harness task.
    HarnessLog(HarnessLog),
    /// A harness install task finished.
    HarnessInstallFinished {
        id: HarnessId,
        ok: bool,
    },
    /// A harness login PTY finished.
    HarnessLoginFinished {
        id: HarnessId,
        signed_in: bool,
    },
    /// Quietly discovered CLI models (`agy models`) to cache and publish.
    HarnessModelsDiscovered {
        id: HarnessId,
        models: Vec<HarnessModelEntry>,
    },
    /// Registry probe result behind the harness Update badge.
    HarnessUpdateAvailable {
        id: HarnessId,
        available: bool,
    },
    /// Result of a background Shizuku probe.
    ShizukuStatus(ShizukuStatus),
    /// Result of a background MCP connection/tool-count probe.
    McpTestResult(McpTestResult),
    /// Result of a background developer-tools probe/install.
    DevToolsProbed(Vec<DevToolInfo>),
    DevToolInstalled {
        id: String,
        ok: bool,
    },
    /// Detached video preparation finished: renamed chip plus staged frames,
    /// inserted directly after the video chip so order stays stable.
    VideoPrepared {
        id: String,
        name: String,
        frames: Vec<StagedAttachment>,
    },
    /// GitHub device-flow prompt to present in the connect modal.
    GitHubDeviceFlow(GitHubDeviceFlow),
    /// Result of a detached GitHub repository fetch.
    GitHubReposFetched {
        username: String,
        result: Result<Vec<GitHubRepo>, String>,
    },
    /// Result of a detached GitHub Actions poll.
    CiFetched {
        result: Result<Vec<CiRun>, String>,
        previous_failures: usize,
    },
    /// One speech probe answer. Only the newest probe counts.
    SpeechProbed {
        probe: u64,
        outcome: Box<crate::speech::probe::Outcome>,
    },
    /// Bytes on disk for the running speech install.
    SpeechProgress {
        job: u64,
        done: u64,
        total: u64,
    },
    /// The one result of a speech install job.
    SpeechInstalled {
        job: u64,
        result: Result<(), crate::speech::download::FetchError>,
    },
    /// Finished Whisper transcription (final text or a voice error).
    VoiceTranscribed(Result<String, String>),
    /// A background local-LLM task finished; carries the fresh status to
    /// republish (frame + snapshot so picker gating stays current).
    LocalLlmUpdated(mesa_proto::LocalLlmStatus),
    /// Download progress from the resumable GGUF downloader.
    LocalLlmProgress {
        done: u64,
        total: u64,
    },
    /// Finished zero-token background pilot self-test report.
    PilotSelfTest(mesa_proto::PilotSelfTestReport),
    /// One live Full Device Self-Test step (running, then its verdict).
    DeviceSelfTestStep(mesa_proto::DeviceSelfTestStep),
    /// The Full Device Self-Test task finished (or was lost): format and
    /// publish the Markdown report, then release the single-flight slot.
    DeviceSelfTestComplete,
    /// Background local-port discovery finished (Preview port picker).
    LocalPorts(Vec<u16>),
    /// Settled file edits detected by the Draft UI mtime watcher. `instance`
    /// identifies the watcher that sent them; the actor drops it unless that
    /// watcher is still the live one for `project_id`.
    UiDraftWatch {
        project_id: String,
        instance: u64,
        action: mesa_core::ui_draft::DraftAction,
    },
    /// Progress update from a background Draft UI toolchain/build task. `job` is
    /// set for preview jobs, which the actor delivers only while they are current;
    /// toolchain setup and probe progress carries `None`.
    UiDraftProgress {
        project_id: String,
        stage: mesa_proto::UiDraftStage,
        pct: u8,
        line: String,
        job: Option<PreviewJob>,
    },
    /// `dx serve` reported it is listening on a local loopback port.
    UiDraftDioxusReady {
        job: PreviewJob,
        port: u16,
    },
    /// Background Kotlin real-render build + capture finished (or a `dx serve`
    /// job failed). Delivered only while `job` is still current.
    UiDraftBuildDone {
        job: PreviewJob,
        ok: bool,
        elapsed_ms: u64,
        error: String,
        screenshot_jpg: Option<Vec<u8>>,
    },
    /// Fast PRoot probe reporting whether the Draft UI toolchain is installed.
    UiDraftToolchainProbed {
        project_id: String,
        installed: bool,
        detail: String,
    },
}

/// Git state captured before one agent turn begins editing files.
#[derive(Debug, Clone)]
pub(super) struct PendingCheckpoint {
    pub(super) project_id: String,
    pub(super) project_dir: std::path::PathBuf,
    pub(super) pre_ref: String,
}

/// One pending turn in the visible composer queue.
#[derive(Debug, Clone)]
pub(super) struct QueuedTurn {
    pub(super) id: String,
    pub(super) session_id: String,
    pub(super) text: String,
    pub(super) provider_id: String,
    pub(super) model_id: String,
    pub(super) thinking_level: ThinkingLevel,
    pub(super) attachments: Vec<StagedAttachment>,
    /// Set only for a buffered `SteerGeneration` to the `stop_epoch` when it
    /// arrived: if no user Stop ran before dispatch, steering a fresh harness
    /// run keeps user-initiated arming; queued items (`None`) never re-arm.
    pub(super) pilot_arm_stop_epoch: Option<u64>,
    /// Workspace this turn was composed for; validated before dispatch.
    pub(super) target: turn_target::TurnTarget,
}

impl QueuedTurn {
    /// Non-secret wire summary for the composer queue strip.
    pub(super) fn to_summary(&self) -> QueuedItemSummary {
        QueuedItemSummary {
            id: self.id.clone(),
            session_id: self.session_id.clone(),
            text: self.text.clone(),
            attachment_count: self.attachments.len() as u32,
            paused_reason: String::new(),
        }
    }
}

/// Chronological pending stream chunk awaiting the next coalesced flush.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum PendingStreamChunk {
    Delta { text: String, thinking: String },
    Tool(mesa_proto::ToolCallDelta),
}

/// Mutable state for one in-flight assistant turn, owned by the actor.
pub(super) struct LiveGen {
    /// Immutable identity allocated when this live generation is inserted.
    pub(super) generation_id: u64,
    pub(super) session_id: String,
    pub(super) provider_id: String,
    /// Model id the turn runs on (rate-card + billing classification).
    pub(super) model_id: String,
    pub(super) prompt_hint: String,
    pub(super) checkpoint: Option<PendingCheckpoint>,
    /// Workspace this chat turn was validated against (`None` for section
    /// and table jobs, which manage their own worktrees).
    pub(super) target: Option<turn_target::TurnTarget>,
    /// Set when this generation belongs to a parallel sectioned turn.
    pub(super) section_run_id: Option<String>,
    /// Attempt number of this stage generation (`0` = first run; `1` = the
    /// single Reviewer retry), so a completion from a replaced attempt is
    /// recognised and ignored.
    pub(super) section_attempt: u32,
    /// Set when this generation is one seat (or the Chair) of a table run.
    pub(super) table_run_id: Option<String>,
    pub(super) content: String,
    pub(super) thinking: String,
    /// Thinking accumulated for the current tool-loop iteration before its
    /// tool calls start (or after the last tool call as a trailing thought).
    pub(super) current_iter_thinking: String,
    /// A tool call arrived since the last answer text: the next text chunk
    /// starts a new paragraph instead of gluing onto the previous sentence.
    pub(super) tool_since_text: bool,
    /// Pending text/thinking deltas and tool calls in exact arrival order.
    pub(super) pending_stream: Vec<PendingStreamChunk>,
    /// Completed tool calls kept for the compact persisted digest, so every
    /// call survives the coalesced flush in SQLite history.
    pub(super) completed_tool_calls: Vec<mesa_proto::ToolCallDelta>,
    /// Closed tool-loop iterations of the persisted trace, in order.
    pub(super) trace_iterations: Vec<mesa_proto::ToolTraceIteration>,
    /// Iteration currently collecting tool deltas (text already known).
    pub(super) trace_current: Option<mesa_proto::ToolTraceIteration>,
    /// True once the generation reported `GenEventKind::Capped` (runaway
    /// guard or spent auto-continue budget): the finished frame carries it
    /// so the UI shows the Continue chip for this turn.
    pub(super) tool_capped: bool,
    /// Set (via the service-wide atomic at the next finalize) when a pilot
    /// tool of this turn left Mesa for another app.
    pub(super) pilot_left_mesa: bool,
    pub(super) token: CancellationToken,
    pub(super) input_tokens: Option<u32>,
    pub(super) output_tokens: Option<u32>,
    /// Latest provider-reported prompt-cache reads for this turn.
    pub(super) cached_input_tokens: u32,
    /// Latest provider-reported reasoning tokens for this turn.
    pub(super) thinking_tokens: u32,
    /// Inline vision images handed to this turn (counted locally).
    pub(super) vision_images: u32,
    pub(super) last_checkpoint: Instant,
    /// Monotonic time of the last meaningful update (output, a new tool
    /// start or completion, a phase change). Keepalives, duplicate tool
    /// events, renders and replays never move it.
    pub(super) last_progress: Instant,
    /// Tool call ids whose start was already counted as progress.
    pub(super) started_tools: std::collections::HashSet<String>,
    pub(super) dirty: bool,
}

impl Session {
    pub fn new(
        shared: Arc<Shared>,
        writer_tx: StdSender<WriterCmd>,
        outbound_tx: mpsc::Sender<Vec<u8>>,
    ) -> Self {
        let now = Instant::now();
        let (gen_tx, gen_rx) = mpsc::unbounded_channel();
        let (permission_tx, permission_rx) = mpsc::unbounded_channel();
        let (aux_tx, aux_rx) = mpsc::unbounded_channel();
        let harness_prefs = harness_ops::HarnessPrefs::load(shared.data_dir());
        let pilot = shared.pilot();
        let shizuku = pilot.status();
        let pilot_active = pilot.is_stoppable();
        // Forward live pilot progress to the host shims (Android 16 Live
        // Update notification + optional pill) and overlay hide/show around
        // captures. The pilot plane stays transport-agnostic.
        let status_transport: Arc<dyn Transport> = Arc::clone(&shared.transport);
        pilot.set_status_sink(Some(Arc::new(
            move |update: crate::pilot::PilotStatusUpdate| {
                if update.active {
                    let _ = status_transport.host_request("pilot_status", &update.encode());
                } else {
                    let _ = status_transport.host_request("pilot_clear", "");
                }
            },
        )));
        let host_transport: Arc<dyn Transport> = Arc::clone(&shared.transport);
        pilot.set_host_request_sink(Some(Arc::new(move |kind, payload| {
            let _ = host_transport.host_request(kind, payload);
        })));
        Self {
            shared,
            writer_tx,
            outbound_tx,
            chat: None,
            gens: HashMap::new(),
            next_gen_id: 0,
            gen_tx,
            gen_rx: Some(gen_rx),
            permission_tx,
            permission_rx: Some(permission_rx),
            aux_tx,
            aux_rx: Some(aux_rx),
            mic_rx: None,
            mic: Arc::new(MicLink::default()),
            pending_permissions: Vec::new(),
            session_allowlists: permission_ops::AllowlistMap::new(),
            refresh_guard: models_ops::RefreshGuard::default(),
            rootfs: RootfsProgress::default(),
            update: update_ops::seed_status(),
            latest_release: None,
            harnesses: harness_ops::default_harnesses(),
            harness_auth_failed: HashSet::new(),
            harness_logins: HashMap::new(),
            harness_urls: HashMap::new(),
            harness_prefs,
            appearance: AppearanceMode::default(),
            dev_tools: Vec::new(),
            auto_commit_global: false,
            checkpoints: Vec::new(),
            book: queue_ops::QueueBook::default(),
            attachments: Vec::new(),
            draft_key: mesa_core::new_id("draft"),
            pending_turn_attachments: Vec::new(),
            pending_pick: None,
            next_queue_id: 0,
            ci: CiState::default(),
            section: SectionState::default(),
            table: TableState::default(),
            github_username: String::new(),
            pilot_returns: HashMap::new(),
            next_pilot_return: 0,
            tearing_down: false,
            pilot: PilotSessionState {
                shizuku,
                active: pilot_active,
                ..PilotSessionState::default()
            },
            ui_draft: ui_draft_ops::UiDraftSessionState::default(),
            device_selftest: selftest::DeviceSelfTestState::default(),
            usage_footer: true,
            pricing_overrides: String::new(),
            quota_settings: QuotaSettings::default(),
            preview_console: Vec::new(),
            voice: VoiceState::default(),
            pilot_live: pilot_live_ops::PilotLiveState::default(),
            pilot_session: pilot_session_ops::PilotSessionState::default(),
            assistant: assistant_ops::AssistantState::default(),
            cold_probes_pending: false,
            local_llm_settings: crate::local_llm::LocalLlmSettings::default(),
            local_llm_stopping: false,
            http: None,
            last_run_id: 0,
            pty: PtyState::new(0),
            rate: RateMeter::new(),
            chat_at: now,
            stats_at: now,
            shell: None,
            shell_generation: 0,
            restarting_shell: false,
            shell_stream_id: SHELL_STREAM_ID,
            shell_cols: 80,
            shell_rows: 24,
            reap_mode: default_reap_mode(),
            health: HealthState::default(),
            scanner: ProcScanner::system(),
            cpu: CpuMeter::new(clk_tck(), online_cpus()),
            last_summary: TreeSummary::default(),
            bg_cpu_permille: 0,
            last_proc_at: now,
            #[cfg(test)]
            probe: Arc::default(),
        }
    }

    /// Attach the daemon's bounded microphone queue and the link it shares.
    pub(crate) fn with_microphone(mut self, rx: Receiver<MicChunk>, mic: Arc<MicLink>) -> Self {
        self.mic_rx = Some(rx);
        self.mic = mic;
        self
    }

    /// Start the actor: cold-start probes first, then the production loop.
    pub async fn run(
        mut self,
        cmd_rx: UnboundedReceiver<SessionCmd>,
        inbound_rx: Receiver<Vec<u8>>,
    ) {
        self.cold_start_init().await;
        self.drive(cmd_rx, inbound_rx).await;
    }

    /// The post-initialization actor loop: every timer, guard and select arm
    /// the daemon runs, until shutdown or until both channels close. The
    /// loop tests call it directly, so they exercise this scheduler rather
    /// than a copy of it. Timers start when the loop starts.
    pub(crate) async fn drive(
        &mut self,
        mut cmd_rx: UnboundedReceiver<SessionCmd>,
        mut inbound_rx: Receiver<Vec<u8>>,
    ) {
        let mut chat_tick = interval_at(Instant::now() + CHAT_TICK, CHAT_TICK);
        let mut pilot_tick = interval_at(Instant::now() + PILOT_TICK, PILOT_TICK);
        let mut pty_tick = interval_at(Instant::now() + PTY_TICK, PTY_TICK);
        let mut stats_tick = interval_at(Instant::now() + STATS_TICK, STATS_TICK);
        let mut proc_tick = interval_at(Instant::now() + PROC_SCAN_INTERVAL, PROC_SCAN_INTERVAL);
        let mut reap_tick = interval_at(Instant::now() + REAP_INTERVAL, REAP_INTERVAL);
        let mut ci_tick = interval_at(Instant::now() + CI_POLL_INTERVAL, CI_POLL_INTERVAL);
        for tick in [
            &mut chat_tick,
            &mut pty_tick,
            &mut stats_tick,
            &mut proc_tick,
            &mut reap_tick,
            &mut ci_tick,
        ] {
            tick.set_missed_tick_behavior(MissedTickBehavior::Skip);
        }
        let mut gen_rx = self
            .gen_rx
            .take()
            .expect("generation receiver is taken exactly once");
        let mut aux_rx = self
            .aux_rx
            .take()
            .expect("aux receiver is taken exactly once");
        let mut permission_rx = self
            .permission_rx
            .take()
            .expect("permission receiver is taken exactly once");
        let mut mic_rx = self.mic_rx.take();

        let mut pty_live = false;
        loop {
            // The PTY timer is armed only while it has work. On each idle-to-live
            // edge its cadence restarts, so a long-idle interval never fires a
            // stale catch-up tick.
            let pty_armed = self.pty.needs_tick();
            if pty_armed && !pty_live {
                pty_tick.reset();
            }
            pty_live = pty_armed;
            tokio::select! {
                biased;
                cmd = cmd_rx.recv() => match cmd {
                    Some(SessionCmd::Reattach { epoch }) => self.on_reattach(epoch).await,
                    Some(SessionCmd::StopSessions { done }) => {
                        // The notification Stop action aborts pilot automation
                        // first, so no `rish` child outlives the teardown.
                        self.shared.pilot().stop_active();
                        // The assistant's visible indicator uses the same Stop.
                        self.agent_stop();
                        let survivors = self.stop_shell("notification stop").await;
                        let _ = done.send(survivors);
                        self.emit_health().await;
                    }
                    Some(SessionCmd::HealthNow) => self.emit_health().await,
                    Some(SessionCmd::PublishApp) => self.send_app_snapshot().await,
                    Some(SessionCmd::SyncMcp) => self.sync_mcp_configs().await,
                    Some(SessionCmd::EnsureUbuntu { force }) => self.ensure_ubuntu(force),
                    Some(SessionCmd::HostNotice { scope, ok, text }) => {
                        self.on_host_notice(&scope, ok, text).await;
                    }
                    Some(SessionCmd::FilePicked { request_id, path, name, mime }) => {
                        self.on_file_picked(&request_id, &path, &name, &mime).await;
                    }
                    Some(SessionCmd::PilotAction { action }) => {
                        self.on_pilot_action(action).await;
                    }
                    Some(SessionCmd::PreviewConsole { lines }) => {
                        self.on_preview_console(lines).await;
                    }
                    Some(SessionCmd::SpeechEvent { kind, text }) => {
                        self.on_speech_event(kind, text).await;
                    }
                    Some(SessionCmd::PilotAudioDropped { run_id }) => {
                        self.on_pilot_dropped(&run_id);
                    }
                    Some(SessionCmd::Assistant { kind, invocation, payload }) => {
                        self.on_assistant_event(kind, invocation, payload).await;
                    }
                    Some(SessionCmd::Shutdown) | None => {
                        self.teardown().await;
                        break;
                    }
                },
                bytes = inbound_rx.recv() => match bytes {
                    Some(bytes) => self.on_inbound(bytes).await,
                    // The inbound channel closing ends the loop like Shutdown
                    // does, so it runs the same teardown.
                    None => {
                        self.teardown().await;
                        break;
                    }
                },
                Some(ev) = gen_rx.recv() => self.on_gen_event(ev).await,
                Some(req) = permission_rx.recv() => self.on_permission_request(req).await,
                Some(ev) = aux_rx.recv() => self.on_aux_event(ev).await,
                Some(chunk) = next_mic_chunk(&mut mic_rx) => self.on_pilot_audio(chunk),
                // Armed only while a Pilot Live run exists: the microphone's meter,
                // silence hints and Heard line. Its interval throttles every update.
                _ = pilot_tick.tick(), if self.pilot_tick_armed() => self.on_pilot_tick().await,
                _ = chat_tick.tick() => {
                    self.on_chat_tick().await;
                    self.flush_generations().await;
                }
                _ = pty_tick.tick(), if pty_armed => self.on_pty_tick().await,
                _ = stats_tick.tick() => {
                    let elapsed = self.stats_at.elapsed().as_secs_f64();
                    self.stats_at = Instant::now();
                    self.on_stats_tick(elapsed).await;
                }
                _ = proc_tick.tick() => self.on_proc_tick().await,
                _ = reap_tick.tick() => self.on_reap_tick().await,
                _ = ci_tick.tick() => self.on_ci_tick(),
                // Disabled while the ring cannot hold a whole chunk: the reader
                // thread then blocks and kernel PTY backpressure applies.
                out = next_shell_output(&mut self.shell),
                    if self.pty.ring.can_write(SHELL_READ_CHUNK) => match out.bytes {
                        Some(bytes) => {
                            self.on_shell_output(out.generation, out.pid, bytes).await;
                        }
                        None => self.on_shell_closed(out.generation, out.pid).await,
                    },
            }
        }
    }

    /// The one teardown behind `Shutdown` and both channel exits.
    ///
    /// Order matters. `tearing_down` is set and every tracked automatic return
    /// is cancelled before anything awaits, so a finalizer below can neither
    /// start a fresh return nor dispatch a queued turn. Live turns are then
    /// finalized as cancelled, which persists their tails and checkpoints as
    /// before. Only after that are the held returns' slots released and
    /// forgotten. Nothing here waits for a return worker or a slow shell.
    async fn teardown(&mut self) {
        self.tearing_down = true;
        self.cancel_pilot_returns();
        self.cancel_pilot_live();
        self.cancel_pilot_session();
        self.assistant_teardown();
        self.finalize_all_generations_cancelled().await;
        self.end_pilot_returns();
        self.voice.reset();
        self.ci.reset();
        self.section.reset();
        self.table.reset();
        self.pilot.reset();
        self.device_selftest.reset();
        self.ui_draft.stop_runtime();
        self.stop_shell("daemon shutdown").await;
    }

    /// Cold-start recovery: fail sectioned/table runs a previous daemon
    /// left mid-flight before any state load observes them, so zombie
    /// `running` rows never strand in the UI.
    async fn fail_interrupted_runs(&mut self) {
        let (reply, receiver) = tokio::sync::oneshot::channel();
        self.conv(ConvCmd::FailInterruptedSectionedRuns { reply });
        match receiver.await {
            Ok(Ok(0)) => {}
            Ok(Ok(count)) => log::info!("failed {count} interrupted sectioned run(s)"),
            Ok(Err(err)) => log::error!("sectioned recovery failed: {err}"),
            Err(_) => log::error!("sectioned recovery receiver was dropped"),
        }
        let (reply, receiver) = tokio::sync::oneshot::channel();
        self.conv(ConvCmd::FailInterruptedTableRuns { reply });
        match receiver.await {
            Ok(Ok(0)) => {}
            Ok(Ok(count)) => log::info!("failed {count} interrupted table run(s)"),
            Ok(Err(err)) => log::error!("table recovery failed: {err}"),
            Err(_) => log::error!("table recovery receiver was dropped"),
        }
    }

    /// Cold-start initialization: one lightweight update check, then every
    /// persisted preference load and first-run probe, in dependency order.
    /// A renderer reattach never re-runs it: this task owns the session.
    async fn cold_start_init(&mut self) {
        // SQLite is authoritative; only a fresh database imports legacy JSON.
        // The shared reload also covers the cached model list (which keeps
        // the picker populated before the first quiet `agy models` probe
        // returns) and is reused verbatim by backup restore.
        self.reload_persisted_settings().await;
        // Reconcile harness configs with the authoritative registry before the
        // first CLI turn, dropping any stale Mesa-managed entries.
        self.sync_mcp_configs().await;
        self.sync_skill_configs().await;
        // Populate the developer-tools panel from the guest on cold start.
        self.refresh_dev_tools().await;
        // Restore persisted Draft UI metadata from Schema V18.
        self.restore_persisted_ui_draft().await;
        // The assistant's saved floating mic, so the phone can show it again.
        self.load_assistant_settings().await;
        // Speech setup: the engine, the model and the microphone answer. A spoken
        // command needs it, so it stays at cold start.
        self.start_speech_probe();
        // The rest only feeds the app screens. The update check is a network call
        // and the Shizuku and harness probes start guest or Binder work, so they
        // wait for the first screen. A command given from another app before
        // that never waits on them, and never causes them.
        self.cold_probes_pending = true;
    }

    /// Run the probes cold start left for the first screen to attach, once.
    pub(crate) async fn run_cold_probes(&mut self) {
        if !std::mem::take(&mut self.cold_probes_pending) {
            return;
        }
        // One lightweight, non-blocking check for CI-stamped builds.
        if crate::config::app_version_code() > 0 {
            self.check_for_update().await;
        }
        // Shizuku may already be connected; one background probe lets the
        // built-in server auto-enable without a manual check.
        self.check_shizuku();
        self.refresh_all_harnesses();
        self.spawn_agy_models_if_needed();
    }
}

/// Kept public so the daemon can construct the command channel symmetrically.
pub type SessionCmdSender = UnboundedSender<SessionCmd>;

//! Single actor task that owns the state of one daemon.

mod app_ops;
mod assistant_handlers;
mod assistant_lessons;
mod assistant_live;
mod assistant_models;
mod assistant_ops;
mod assistant_voice;
mod assistant_workflows;
mod attach_ops;
mod backup_ops;
mod build_ops;
mod checkpoint_ops;
mod ci_ops;
mod dictation;
mod draft_ops;
mod files_ops;
mod game_ops;
mod gen_ops;
mod git_ops;
mod handlers;
mod handoff;
mod harness_gen_ops;
mod harness_ops;
mod harness_status;
mod health;
mod history_ops;
mod lens_ops;
mod live_ops;
mod local_llm_ops;
mod lock_ops;
mod made_ops;
mod mcp_ops;
mod models_ops;
mod notify_ops;
mod orchestrator;
mod own_tasks_ops;
mod permission_ops;
mod picture_ops;
mod pilot_ops;
mod programs_ops;
mod project_ops;
mod queue_ops;
mod resource_ops;
mod share_ops;
mod shell_ops;
mod skill_ops;
mod table_ops;
mod tools_ops;
mod ubuntu_ops;
mod update_ops;
mod voice_ops;

pub use live_ops::LiveNews;

use std::collections::{HashMap, HashSet};
use std::sync::mpsc::Sender as StdSender;
use std::sync::Arc;

use mesa_proto::{
    own_words, AppearanceMode, CiRun, DaemonBody, DevToolInfo, DraftWay, FilesListing,
    GitHubDeviceFlow, GitHubRepo, GitResult, HarnessId, HarnessInfo, HarnessLog, HarnessModelEntry,
    McpTestResult, PlanLimit, QueuedItemSummary, QuotaSettings, RootfsProgress,
    SectionedRunSummary, SectionedSettings, ShizukuStatus, StorageReport, ThinkingLevel,
    TurnCheckpointSummary, UpdateStatus, SHELL_STREAM_ID,
};
use tokio::sync::mpsc::{self, Receiver, UnboundedReceiver, UnboundedSender};
use tokio::time::{interval_at, Instant, MissedTickBehavior};
use tokio_util::sync::CancellationToken;

use crate::assistant::voice::MicSound;
use crate::attachments::StagedAttachment;
use crate::config::{
    CHAT_TICK, CHORES_TICK, CI_POLL_INTERVAL, PROC_SCAN_INTERVAL, PTY_TICK, REAP_INTERVAL,
    SHELL_READ_CHUNK,
};
use crate::conv_writer::ConvCmd;
use crate::generation::{GenEvent, WorkspaceContext};
use crate::git::BeforeTurn;
use crate::procmon::{clk_tck, online_cpus, CpuMeter, ProcScanner, TreeSummary};
use crate::pty::PtyState;
use crate::shared::Shared;
use crate::shell::{default_reap_mode, ReapMode, ShellSession};
use crate::transport::Transport;
use crate::update::ReleaseInfo;
use crate::writer::WriterCmd;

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
    /// One screen frame from MediaProjection.
    AssistantFrame {
        jpeg: Vec<u8>,
        width: u32,
        height: u32,
    },
    /// The user's answer to a risky-action confirmation.
    AssistantConfirmReply {
        confirm_id: String,
        approved: bool,
    },
    /// Text typed or dictated in the floating dock or the Assistant sheet.
    AssistantText {
        text: String,
    },
    /// Real Android microphone/AudioRecord state reported via JNI.
    AssistantAudioState {
        run_id: u64,
        request_id: u64,
        state: String,
        message: String,
    },
    /// What happens with the app or website in Draft UI.
    LiveNews(live_ops::LiveNews),
    /// One `SpeechRecognizer` callback (`partial` | `final` | `error`) from
    /// the host shim via JNI `nativeSpeechEvent`.
    SpeechEvent {
        kind: String,
        text: String,
    },
    /// Non-secret Kling WebView callback (`status` | `trace` | `notice` | `error`).
    KlingEvent {
        kind: String,
        payload: String,
    },
    /// Non-secret research WebView callback (`reddit` | `x` | `youtube`).
    WebMcpEvent {
        site: String,
        kind: String,
        payload: String,
    },
    Shutdown,
}

/// Owns every mutable piece of Spike 1 state; nothing here is locked.
pub struct Session {
    shared: Arc<Shared>,
    writer_tx: StdSender<WriterCmd>,
    outbound_tx: mpsc::Sender<Vec<u8>>,
    /// The project, looked at while the user is still writing.
    looked: Option<Looked>,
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
    /// The project that git was asked about last, and its answer.
    git_marks: (String, HashMap<String, String>),
    /// Pending interactive permission prompts in arrival order.
    pub(super) pending_permissions: Vec<permission_ops::PendingPermission>,
    /// "Allow for session" rules per chat session (never persisted).
    pub(super) session_allowlists: permission_ops::AllowlistMap,
    /// Freshest model ids fetched from a provider's `/models` endpoint.
    remote_models: HashMap<String, models_ops::RemoteModels>,
    /// Latest non-secret Ubuntu bootstrap progress.
    rootfs: RootfsProgress,
    /// Non-secret APK updater state replayed to the UI.
    update: UpdateStatus,
    /// Parsed latest release, kept only in the actor (never on the wire).
    latest_release: Option<ReleaseInfo>,
    /// Non-secret status of all hosted CLI harnesses.
    harnesses: [HarnessInfo; HarnessId::ALL.len()],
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
    /// Visible per-session send queue.
    queued: HashMap<String, Vec<QueuedTurn>>,
    /// This chat's CLI made way for words of the user, and does not know it.
    broken_off: Option<String>,
    /// Only one, for its memory.
    open_cli: Option<OpenCli>,
    /// The installed `agy` ends after one message.
    agy_one_prompt: bool,
    /// Staged attachment chips shared by the composer and the next turn.
    attachments: Vec<StagedAttachment>,
    // Avoid loading the whole chat for each 512 KiB piece of a sent video.
    sent_read: Option<(String, std::path::PathBuf)>,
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
    /// Draft UI while it is open, and how often it was opened.
    draft: Option<draft_ops::OpenDraft>,
    draft_number: u32,
    /// What the user has chosen to see of each project.
    draft_ways: HashMap<String, DraftWay>,
    /// The website whose server runs, and how many were started.
    site: Option<live_ops::RunningSite>,
    site_number: u32,
    /// The app of a project as a real app beside the user's own.
    test_app: build_ops::TestAppState,
    programs: programs_ops::ProgramsState,
    /// The triggers and tasks that models have made.
    own_tasks: own_tasks_ops::OwnTasksState,
    /// Assistant (Skydive) settings, status and the running task's cancel handle.
    assistant: assistant_ops::AssistantActor,
    /// Bounded producer half for Assistant worker events.
    assistant_worker_tx: mpsc::Sender<crate::assistant::AssistantWorkerEvent>,
    /// Receiver half taken once by `run`.
    assistant_worker_rx: Option<mpsc::Receiver<crate::assistant::AssistantWorkerEvent>>,
    /// Bounded microphone PCM receiver separated from priority `cmd_rx`.
    assistant_audio_rx: Option<mpsc::Receiver<MicSound>>,
    /// Latest-frame-wins slot for MediaProjection screenshots.
    assistant_frame_slot: Option<Arc<crate::daemon::LatestFrameSlot>>,
    /// Backend/provider/model labels of the last Assistant start, for the
    /// `assistant: started ...` log line only (never a key or token).
    assistant_backend_label: String,
    assistant_provider_label: String,
    assistant_model_label: String,
    /// Show the per-turn token/cost footer (Settings → Usage & Quota),
    /// persisted under the `usage_footer` meta key, default on.
    usage_footer: bool,
    /// User USD rate overrides (`pricing_overrides` meta JSON), reloaded at
    /// startup and whenever a usage summary is requested.
    pricing_overrides: String,
    /// Quota Saver controls, persisted under the `quota_settings` meta key
    /// (JSON) and replayed in every snapshot; applied to each API turn.
    quota_settings: QuotaSettings,
    /// Voice-to-prompt capture state (see [`VoiceState`]).
    voice: VoiceState,
    /// Local GGUF selections (model file, ctx, threads), persisted under
    /// the `local_llm_settings` meta key; the provider row itself is
    /// synthesized in snapshots from the scanned guest models.
    local_llm_settings: crate::local_llm::LocalLlmSettings,
    /// Guards overlapping idle-stop tasks for the local server.
    local_llm_stopping: bool,
    resources: resource_ops::Resources,
    local_download_progress: u8,
    /// Stops the running speed test, if there is one.
    local_speed_test: Option<CancellationToken>,
    /// The on-phone model that is loaded ahead of the first message.
    local_prepare: Option<local_llm_ops::Preparation>,
    /// What the speed test is doing right now.
    local_speed_note: String,
    /// Lazily built HTTP client, cheap to clone for each turn.
    http: Option<reqwest::Client>,
    pty: PtyState,
    shell: Option<ShellSession>,
    /// Monotonically increasing id assigned to every spawned shell session.
    shell_generation: u64,
    /// Guard against re-entrant restarts while tearing down/spawning a shell.
    restarting_shell: bool,
    /// Last shell stream geometry, used when reopening the terminal.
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
}

/// Voice-to-prompt capture state owned by the session actor.
struct VoiceState {
    /// Engine selection (`speech` default, `whisper` opt-in), persisted
    /// under the `voice_engine` meta key.
    engine: String,
    /// Whether the latest guest probe found `whisper-cli`.
    whisper_available: bool,
    /// Whether a `whisper-cli` + model install task is currently running.
    whisper_installing: bool,
    /// Selected Whisper model id or custom `.bin` filename, persisted under
    /// the `voice_whisper_model` meta key.
    whisper_model: String,
    /// Whisper model ids and custom filenames detected on disk in the guest.
    whisper_installed_models: Vec<String>,
    /// Whether TinyASR has Silero VAD and at least one `.tzf` model installed.
    tinyasr_available: bool,
    /// Whether a TinyASR model download/unpack task is currently running.
    tinyasr_installing: bool,
    /// Live progress note during TinyASR model download/unpack.
    tinyasr_note: String,
    /// Selected TinyASR `.tzf` model filename, persisted under `voice_tinyasr_model`.
    tinyasr_model: String,
    /// Selected TinyASR language/script code (or `"auto"`), persisted under `voice_tinyasr_lang`.
    tinyasr_lang: String,
    /// Installed TinyASR `.tzf` files and their language codes.
    tinyasr_installed_models: Vec<(String, Vec<String>)>,
    /// TTS engine (`"android"` default, `"neural"` opt-in).
    tts_engine: String,
    /// Selected Neural TTS voice id (Piper / Kokoro / custom folder).
    tts_voice: String,
    /// Whether `sherpa-onnx-offline-tts` + at least one voice is installed.
    tts_neural_available: bool,
    /// Whether a Neural TTS install task is currently running.
    tts_neural_installing: bool,
    tts_download: String,
    tts_error: String,
    /// Installed Neural TTS voice folder names detected in the guest.
    tts_installed_voices: Vec<String>,
    /// Whether a voice capture is currently running.
    listening: bool,
    /// The user has stopped Android's recognizer, and its last words are on their way.
    closing: bool,
    /// How often that has happened. A timer belongs to one of them.
    stops: u64,
    /// What the recognizer has understood so far.
    heard: String,
    /// Host WAV being recorded for the Whisper path, if any.
    recording: Option<std::path::PathBuf>,
    /// The microphone is open for the speech model on this phone.
    dictation: Option<dictation::Dictation>,
    /// The speech model for this phone is being downloaded, to be used when it is there.
    choose_phone: bool,
}

impl Default for VoiceState {
    fn default() -> Self {
        Self {
            engine: mesa_proto::VOICE_ENGINE_SPEECH.to_owned(),
            whisper_available: false,
            whisper_installing: false,
            whisper_model: "base".to_owned(),
            whisper_installed_models: Vec::new(),
            tinyasr_available: false,
            tinyasr_installing: false,
            tinyasr_note: String::new(),
            tinyasr_model: String::new(),
            tinyasr_lang: "auto".to_owned(),
            tinyasr_installed_models: Vec::new(),
            tts_engine: "android".to_owned(),
            tts_voice: "piper-en-amy".to_owned(),
            tts_neural_available: false,
            tts_neural_installing: false,
            tts_download: String::new(),
            tts_error: String::new(),
            tts_installed_voices: Vec::new(),
            listening: false,
            closing: false,
            stops: 0,
            heard: String::new(),
            recording: None,
            dictation: None,
            choose_phone: false,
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
    /// Tell the pages something that a background task has found out.
    Show(Box<DaemonBody>),
    /// What git says about the files of a project, and the folder for which it was asked.
    GitMarks(HashMap<String, String>, Box<FilesListing>),
    StorageCounted(StorageReport),
    Programs(programs_ops::Told),
    /// A web page that another app shared, for the attachment `id`.
    PageRead {
        id: String,
        site: String,
        address: String,
        read: Result<crate::attachments::page::Page, String>,
    },
    ModelsRefreshed {
        provider_id: String,
        result: Result<models_ops::Listed, String>,
        /// Nobody asked for it, so only the list itself is shown.
        quiet: bool,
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
    /// Outcome of a Shizuku (or fallback) APK install.
    InstallResult {
        scope: &'static str,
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
    /// What a CLI asks that only the user can answer. Empty: nothing any more.
    HarnessAsks {
        id: HarnessId,
        question: String,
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
    /// What a CLI says about itself: its version, and whether it is signed in if it was asked.
    HarnessProbed {
        id: HarnessId,
        version: Option<String>,
        signed_in: Option<bool>,
    },
    /// Quietly discovered CLI models (`agy models`) to cache and publish.
    HarnessModelsDiscovered {
        id: HarnessId,
        models: Vec<HarnessModelEntry>,
    },
    /// What a CLI answered when it was asked how much of the plan is used.
    HarnessPlan {
        id: HarnessId,
        answer: Result<Vec<PlanLimit>, crate::harness::PlanProblem>,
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
    /// Detached video preparation finished: poster thumbnail, duration badge
    /// and internal keyframes attached to the parent video (never shown as
    /// separate chips).
    VideoPrepared {
        id: String,
        thumbnail: String,
        detail: String,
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
    /// Guest `whisper-cli` detection result for the voice engine toggle.
    VoiceWhisperProbed {
        available: bool,
        installed_models: Vec<String>,
    },
    /// Finished on-demand `whisper-cli` + model installation in the guest.
    VoiceWhisperInstalled(Result<String, String>),
    /// Finished Whisper model deletion in the guest.
    VoiceWhisperDeleted(Result<String, String>),
    /// On-device TinyASR models scan result.
    VoiceTinyAsrProbed {
        available: bool,
        installed_models: Vec<(String, Vec<String>)>,
    },
    /// Live progress note during a TinyASR model download/unpack.
    VoiceTinyAsrProgress(String),
    /// Finished TinyASR model install (`Ok((filename, langs))` or error).
    VoiceTinyAsrInstalled(Result<(String, Vec<String>), String>),
    /// Finished TinyASR model deletion.
    VoiceTinyAsrDeleted(Result<String, String>),
    /// Guest `sherpa-onnx` Neural TTS detection result.
    TtsProbed {
        available: bool,
        installed_voices: Vec<String>,
    },
    /// Finished Neural TTS binary/voice installation.
    TtsInstalled(Result<String, String>),
    /// Finished Neural TTS voice deletion.
    TtsDeleted(Result<String, String>),
    /// Finished Neural TTS WAV synthesis ready for host playback.
    TtsWavReady {
        request_id: u64,
        result: Result<std::path::PathBuf, String>,
        fallback_text: String,
    },
    /// Finished Whisper transcription (final text or a voice error).
    VoiceTranscribed(Result<String, String>),
    /// Android's recognizer did not say its last words in time.
    VoiceLate(u64),
    /// Nothing more was said into the chat box for a while.
    DictationQuiet {
        id: u64,
        news: u64,
    },
    /// A background local-LLM task finished: republish the status (frame +
    /// snapshot so picker gating stays current), with this message if any.
    LocalLlmUpdated {
        progress: u8,
        message: String,
    },
    LocalSpeedTest(local_llm_ops::SpeedTestEvent),
    /// Download progress from the resumable GGUF downloader.
    LocalLlmProgress {
        done: u64,
        total: u64,
    },
    /// Finished zero-token background pilot self-test report.
    PilotSelfTest(mesa_proto::PilotSelfTestReport),
    /// Background local-port discovery finished (Preview port picker).
    /// The drawing with this number shows something new.
    Draft(u32, mesa_proto::DraftView),
    /// The build with this number tells something.
    TestApp(u32, crate::build::News),
    /// The helper has a screen for the app of this Draft UI, or why it has none.
    LiveScreen(u32, Result<(), String>),
    /// The app on the screen of this Draft UI is older than its code.
    CodeIsNewer(u32),
    /// Mesa can draw the app of this Draft UI.
    CanDraw(u32),
    Site(u32, crate::site::News),
    /// Nobody has looked at this website for a while.
    SiteIdle(u32),
    /// Something of the triggers and tasks may begin.
    OwnTasksGoOn,
    /// This task is over, and the model that started it goes on.
    OwnTaskWakes(String),
    /// What a check has printed.
    OwnCheck {
        id: String,
        printed: String,
    },
}

/// What a question tells a model about the project, collected before it is asked.
struct Looked {
    project_id: String,
    at: Instant,
    found: tokio::task::JoinHandle<Option<WorkspaceContext>>,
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
    /// The generation that has it already, and will answer it when it has read it.
    pub(super) handed_to: Option<u64>,
    /// It was said to the work that goes on, and not for after it.
    pub(super) now: bool,
}

impl QueuedTurn {
    /// Non-secret wire summary for the composer queue strip.
    pub(super) fn to_summary(&self) -> QueuedItemSummary {
        QueuedItemSummary {
            id: self.id.clone(),
            session_id: self.session_id.clone(),
            // What Mesa says to a model is known by its name.
            text: own_words(&self.text)
                .map_or(&*self.text, |(name, _)| name)
                .to_owned(),
            attachment_count: self.attachments.len() as u32,
            handed_over: self.handed_to.is_some(),
            now: self.now,
        }
    }
}

/// Chronological pending stream chunk awaiting the next coalesced flush.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum PendingStreamChunk {
    Delta { text: String, thinking: String },
    Tool(mesa_proto::ToolCallDelta),
}

/// What a CLI is started with. Only the same setup can go on with the next message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct CliSetup {
    pub(super) harness: mesa_proto::HarnessId,
    pub(super) model: String,
    pub(super) permission_mode: String,
    pub(super) read_only: bool,
    pub(super) effort: Option<String>,
    pub(super) guest_cwd: Option<String>,
    pub(super) extra_env: Vec<(String, String)>,
    /// The CLI keeps its original socket across turns, until this lease expires.
    pub(super) pilot: Option<crate::pilot::BridgeLease>,
}

/// A CLI that has answered and stays open for the next message of its chat. Dropping this
/// closes it.
pub(super) struct OpenCli {
    pub(super) session_id: String,
    pub(super) setup: CliSetup,
    pub(super) say: mpsc::UnboundedSender<crate::harness::Steer>,
}

/// Mutable state for one in-flight assistant turn, owned by the actor.
pub(super) struct LiveGen {
    /// Immutable identity allocated when this live generation is inserted.
    pub(super) generation_id: u64,
    /// The message the run was started for. It goes on under another one once it answers
    /// words that came while it worked.
    pub(super) run_id: String,
    /// Takes such words, if the agent can.
    pub(super) steer: Option<mpsc::UnboundedSender<crate::harness::Steer>>,
    /// The agent has said that it can.
    pub(super) steerable: bool,
    /// Tool calls that are running.
    pub(super) open_calls: HashSet<String>,
    /// It was ended after a step because the user has said something.
    pub(super) makes_way: bool,
    /// How the CLI of this run was started, if it may stay open after the answer.
    pub(super) cli: Option<CliSetup>,
    /// It does stay open.
    pub(super) stays_open: bool,
    pub(super) session_id: String,
    pub(super) provider_id: String,
    /// Model id the turn runs on (rate-card + billing classification).
    pub(super) model_id: String,
    pub(super) prompt_hint: String,
    pub(super) before: Option<BeforeTurn>,
    /// It has used a tool that can change files.
    pub(super) has_acted: bool,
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
    pub(super) dirty: bool,
}

impl LiveGen {
    /// A generation that has written nothing yet.
    pub(super) fn new(
        generation_id: u64,
        session_id: &str,
        provider_id: &str,
        model_id: &str,
        token: CancellationToken,
    ) -> Self {
        Self {
            generation_id,
            run_id: String::new(),
            steer: None,
            steerable: false,
            open_calls: HashSet::new(),
            makes_way: false,
            cli: None,
            stays_open: false,
            session_id: session_id.to_owned(),
            provider_id: provider_id.to_owned(),
            model_id: model_id.to_owned(),
            prompt_hint: String::new(),
            before: None,
            has_acted: false,
            section_run_id: None,
            section_attempt: 0,
            table_run_id: None,
            content: String::new(),
            thinking: String::new(),
            current_iter_thinking: String::new(),
            tool_since_text: false,
            pending_stream: Vec::new(),
            completed_tool_calls: Vec::new(),
            trace_iterations: Vec::new(),
            trace_current: None,
            tool_capped: false,
            pilot_left_mesa: false,
            token,
            input_tokens: None,
            output_tokens: None,
            cached_input_tokens: 0,
            thinking_tokens: 0,
            vision_images: 0,
            last_checkpoint: Instant::now(),
            dirty: false,
        }
    }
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
        let (assistant_worker_tx, assistant_worker_rx) =
            mpsc::channel(crate::assistant::ASSISTANT_WORKER_CAPACITY);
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
            looked: None,
            gens: HashMap::new(),
            next_gen_id: 0,
            gen_tx,
            gen_rx: Some(gen_rx),
            permission_tx,
            permission_rx: Some(permission_rx),
            aux_tx,
            git_marks: Default::default(),
            aux_rx: Some(aux_rx),
            pending_permissions: Vec::new(),
            session_allowlists: permission_ops::AllowlistMap::new(),
            remote_models: HashMap::new(),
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
            queued: HashMap::new(),
            broken_off: None,
            open_cli: None,
            agy_one_prompt: false,
            attachments: Vec::new(),
            draft_key: mesa_core::new_id("draft"),
            sent_read: None,
            pending_turn_attachments: Vec::new(),
            pending_pick: None,
            next_queue_id: 0,
            ci: CiState::default(),
            section: SectionState::default(),
            table: TableState::default(),
            github_username: String::new(),
            pilot: PilotSessionState {
                shizuku,
                active: pilot_active,
                ..PilotSessionState::default()
            },
            draft: None,
            draft_number: 0,
            draft_ways: HashMap::new(),
            site: None,
            site_number: 0,
            test_app: build_ops::TestAppState::default(),
            programs: programs_ops::ProgramsState::default(),
            own_tasks: own_tasks_ops::OwnTasksState::default(),
            assistant: assistant_ops::AssistantActor::default(),
            assistant_worker_tx,
            assistant_worker_rx: Some(assistant_worker_rx),
            assistant_audio_rx: None,
            assistant_frame_slot: None,
            assistant_backend_label: String::new(),
            assistant_provider_label: String::new(),
            assistant_model_label: String::new(),
            usage_footer: true,
            pricing_overrides: String::new(),
            quota_settings: QuotaSettings::default(),
            voice: VoiceState::default(),
            local_llm_settings: crate::local_llm::LocalLlmSettings::default(),
            local_llm_stopping: false,
            resources: resource_ops::Resources::default(),
            local_download_progress: 0,
            local_speed_test: None,
            local_prepare: None,
            local_speed_note: String::new(),
            http: None,
            pty: PtyState::new(0),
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
        }
    }

    /// Attach the bounded Assistant media channels owned by the daemon.
    pub fn set_assistant_media_channels(
        &mut self,
        audio_rx: mpsc::Receiver<MicSound>,
        frame_slot: Arc<crate::daemon::LatestFrameSlot>,
    ) {
        self.assistant_audio_rx = Some(audio_rx);
        self.assistant_frame_slot = Some(frame_slot);
    }

    /// Drive the actor until shutdown or until both channels close.
    pub async fn run(
        mut self,
        mut cmd_rx: UnboundedReceiver<SessionCmd>,
        mut inbound_rx: Receiver<Vec<u8>>,
    ) {
        let mut chat_tick = interval_at(Instant::now() + CHAT_TICK, CHAT_TICK);
        let mut pty_tick = interval_at(Instant::now() + PTY_TICK, PTY_TICK);
        let mut chores_tick = interval_at(Instant::now() + CHORES_TICK, CHORES_TICK);
        let mut proc_tick = interval_at(Instant::now() + PROC_SCAN_INTERVAL, PROC_SCAN_INTERVAL);
        let mut reap_tick = interval_at(Instant::now() + REAP_INTERVAL, REAP_INTERVAL);
        let mut ci_tick = interval_at(Instant::now() + CI_POLL_INTERVAL, CI_POLL_INTERVAL);
        for tick in [
            &mut chat_tick,
            &mut pty_tick,
            &mut chores_tick,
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
        let mut assistant_worker_rx = self
            .assistant_worker_rx
            .take()
            .expect("assistant worker receiver is taken exactly once");
        // Without its sender this one is silent.
        let asks = self.shared.take_desk_asks();
        let mut desk_asks = asks.unwrap_or_else(|| crate::own_tasks::DeskPort::new().1);
        let kling_asks = self.shared.kling().take_asks();
        let mut kling_asks = kling_asks.unwrap_or_else(|| tokio::sync::mpsc::unbounded_channel().1);
        let agent_asks = self.shared.agents().take_asks();
        let mut agent_asks = agent_asks.unwrap_or_else(|| tokio::sync::mpsc::unbounded_channel().1);
        let needs = self.shared.take_program_needs();
        let mut needs = needs.unwrap_or_else(|| tokio::sync::mpsc::unbounded_channel().1);
        let mut assistant_audio_rx = self.assistant_audio_rx.take();
        let assistant_frame_slot = self.assistant_frame_slot.take();

        self.cold_start_init().await;

        loop {
            tokio::select! {
                biased;
                cmd = cmd_rx.recv() => match cmd {
                    Some(SessionCmd::Reattach { epoch }) => self.on_reattach(epoch).await,
                    Some(SessionCmd::StopSessions { done }) => {
                        // The notification Stop action aborts pilot automation
                        // and Assistant cleanly so no child outlives teardown.
                        self.stop_assistant().await;
                        self.shared.pilot().stop_active();
                        let survivors = self.stop_shell("notification stop").await;
                        let _ = done.send(survivors);
                        self.emit_health().await;
                    }
                    Some(SessionCmd::HealthNow) => self.emit_health().await,
                    Some(SessionCmd::PublishApp) => {
                        self.shared.local_llm().advise_resident();
                        self.prewarm_assistant_speech(true);
                        self.send_app_snapshot().await;
                        self.open_chat_is_seen().await;
                        self.refresh_stale_models().await;
                    }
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
                    Some(SessionCmd::AssistantFrame { jpeg, width, height }) => {
                        self.on_assistant_frame(jpeg, width, height).await;
                    }
                    Some(SessionCmd::AssistantConfirmReply { confirm_id, approved }) => {
                        self.answer_assistant_confirm(&confirm_id, approved).await;
                    }
                    Some(SessionCmd::AssistantText { text }) => {
                        if !self.tell_player(&text).await {
                            self.send_assistant_text(text).await;
                        }
                    }
                    Some(SessionCmd::AssistantAudioState {
                        run_id,
                        request_id,
                        state,
                        message,
                    }) => {
                        self.on_assistant_audio_state(run_id, request_id, state, message)
                            .await;
                    }
                    Some(SessionCmd::LiveNews(news)) => self.on_live_news(news).await,
                    Some(SessionCmd::SpeechEvent { kind, text }) => {
                        self.on_speech_event(kind, text).await;
                    }
                    Some(SessionCmd::KlingEvent { kind, payload }) => {
                        self.on_kling_event(kind, payload).await;
                    }
                    Some(SessionCmd::WebMcpEvent {
                        site,
                        kind,
                        payload,
                    }) => {
                        self.on_web_mcp_event(site, kind, payload).await;
                    }
                    Some(SessionCmd::Shutdown) | None => {
                        self.stop_assistant().await;
                        self.finalize_all_generations_cancelled().await;
                        self.voice.reset();
                        self.ci.reset();
                        self.section.reset();
                        self.table.reset();
                        self.pilot.reset();
                        self.close_draft().await;
                        self.end_site();
                        self.test_app = build_ops::TestAppState::default();
                        self.stop_shell("daemon shutdown").await;
                        break;
                    }
                },
                bytes = inbound_rx.recv() => match bytes {
                    Some(bytes) => self.on_inbound(bytes).await,
                    None => break,
                },
                Some(ev) = gen_rx.recv() => self.on_gen_event(ev).await,
                Some(req) = permission_rx.recv() => self.on_permission_request(req).await,
                Some(ev) = aux_rx.recv() => self.on_aux_event(ev).await,
                Some(ask) = desk_asks.recv() => self.on_desk_ask(ask).await,
                Some(ask) = kling_asks.recv() => self.on_kling_ask(ask).await,
                Some(ask) = agent_asks.recv() => self.on_agent_ask(ask).await,
                Some(need) = needs.recv() => self.on_program_need(need).await,
                Some(ev) = assistant_worker_rx.recv() => self.on_assistant_worker_event(ev).await,
                Some(sound) = async {
                    match assistant_audio_rx.as_mut() {
                        Some(rx) => rx.recv().await,
                        None => std::future::pending().await,
                    }
                } => {
                    let run_id = sound.run_id;
                    if self.is_dictation(run_id) {
                        self.hear_dictation(sound.pcm);
                    } else if run_id == self.assistant.active_run_id() && run_id != 0 {
                        self.on_assistant_audio(sound).await;
                    }
                },
                () = async {
                    match assistant_frame_slot.as_ref() {
                        Some(slot) => slot.notify.notified().await,
                        None => std::future::pending().await,
                    }
                } => {
                    if let Some(slot) = assistant_frame_slot.as_ref() {
                        let next = slot
                            .slot
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                            .take();
                        if let Some(frame) = next {
                            if frame.run_id == self.assistant.active_run_id() && frame.run_id != 0 {
                                self.on_assistant_frame(frame.jpeg, frame.width, frame.height)
                                    .await;
                            }
                        }
                    }
                },
                _ = chat_tick.tick() => self.on_chat_tick().await,
                _ = pty_tick.tick(), if self.pty.can_drain() => self.drain_pty().await,
                _ = chores_tick.tick() => self.on_chores_tick().await,
                _ = proc_tick.tick() => {
                    self.on_proc_tick().await;
                    self.on_own_tasks_tick().await;
                }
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
        // One lightweight, non-blocking check on cold start of the real app.
        if crate::config::app_version_code() > 0 {
            self.check_for_update().await;
        }
        // SQLite is authoritative; only a fresh database imports legacy JSON.
        // The shared reload also covers the cached model list (which keeps
        // the picker populated before the first quiet `agy models` probe
        // returns) and is reused verbatim by backup restore.
        self.reload_persisted_settings().await;
        self.assistant.npu_paused = !crate::assistant::packs::npu_wanted(self.shared.data_dir());
        // Reconcile harness configs with the authoritative registry before the
        // first CLI turn, dropping any stale Mesa-managed entries.
        self.sync_mcp_configs().await;
        self.sync_skill_configs().await;
        // Populate the developer-tools panel from the guest on cold start.
        self.refresh_dev_tools().await;
        // The Whisper toggle exists only when the guest has `whisper-cli`.
        self.refresh_whisper_detection();
        // Scan on-device TinyASR `.tzf` models.
        self.refresh_tinyasr_detection();
        // Probe installed `sherpa-onnx` Neural TTS voices (Piper / Kokoro).
        self.refresh_tts_detection();
        // Shizuku may already be connected on a cold start; one background
        // probe lets the built-in server auto-enable without a manual check.
        self.check_shizuku();
        self.refresh_all_harnesses();
        self.spawn_missing_models();
    }
}

//! Updater, Shizuku, notices, quota settings, voice, the app snapshot and local LLM.

use serde::{Deserialize, Serialize};

use super::{
    AppearanceMode, AssistantSettings, AssistantStatus, CatalogSkill, ChatMessage, DevToolInfo,
    HarnessInfo, McpServerConfig, PermissionPrompt, ProjectSummary, ProviderInfo, RootfsProgress,
    SectionedRunSummary, SectionedSettings, SessionSummary, SkillSummary, TableRunSummary,
    UiDraftInfo,
};
use crate::frames::ProcHealth;

/// Lifecycle of the in-app APK self-updater.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum UpdateStage {
    #[default]
    Idle,
    Checking,
    UpToDate,
    Available,
    Downloading,
    Verifying,
    Ready,
    Installing,
    Error,
}

impl UpdateStage {
    /// Stable lowercase value used in notices and diagnostics.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Checking => "checking",
            Self::UpToDate => "up-to-date",
            Self::Available => "available",
            Self::Downloading => "downloading",
            Self::Verifying => "verifying",
            Self::Ready => "ready",
            Self::Installing => "installing",
            Self::Error => "error",
        }
    }
}

/// Non-secret updater state replayed to the UI. No URLs or tokens are carried.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdateStatus {
    pub stage: UpdateStage,
    pub current_version_name: String,
    pub current_version_code: u32,
    pub current_sha: String,
    pub latest_tag: String,
    pub latest_version_code: u32,
    /// Release-note preview, truncated to 4000 characters by the daemon.
    pub changelog: String,
    pub bytes_done: u64,
    pub bytes_total: u64,
    pub percent: u8,
    pub message: String,
}

/// Lifecycle of the first-party Shizuku host bridge (`mesa-pilot`).
///
/// `Unknown` means no probe has run yet; it is the pre-first-check value so
/// Settings never claims Shizuku is missing before Mesa has looked.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum ShizukuState {
    #[default]
    Unknown,
    Connected,
    PermissionNeeded,
    NotRunning,
    MissingDex,
}

impl ShizukuState {
    /// Compact Settings/diagnostics label; never contains a secret.
    pub fn label(self) -> &'static str {
        match self {
            Self::Unknown => "Not checked",
            Self::Connected => "Connected",
            Self::PermissionNeeded => "Permission needed",
            Self::NotRunning => "Shizuku not running",
            Self::MissingDex => "rish_shizuku.dex missing",
        }
    }

    /// Whether `rish` reached a Shizuku shell with a usable uid.
    pub fn connected(self) -> bool {
        matches!(self, Self::Connected)
    }
}

/// Non-secret Shizuku bridge status replayed to the UI.
///
/// The two paths are app-private file locations; no dex contents, command
/// output or credential ever travels on the wire.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShizukuStatus {
    pub state: ShizukuState,
    /// `uid=` reported by `rish id`; zero until a successful probe.
    pub uid: u32,
    pub message: String,
    pub rish_path: String,
    pub dex_path: String,
}

impl ShizukuStatus {
    /// Badge text, for example `Connected (uid=2000)`.
    pub fn badge(&self) -> String {
        match self.state {
            ShizukuState::Connected => format!("Connected (uid={})", self.uid),
            state => state.label().to_owned(),
        }
    }
}

/// Non-secret, transient operation feedback (models refresh, rootfs, git).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Notice {
    pub scope: String,
    pub ok: bool,
    pub text: String,
}

/// Non-diff summary of one completed agent turn in a Git-backed project.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TurnCheckpointSummary {
    pub message_id: String,
    pub session_id: String,
    pub files_changed: u32,
    pub insertions: u32,
    pub deletions: u32,
    pub auto_commit_sha: String,
    pub reverted: bool,
}

/// One file's bounded unified diff for the mobile diff sheet.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiffFile {
    pub path: String,
    pub status: String,
    pub insertions: u32,
    pub deletions: u32,
    pub hunks: Vec<String>,
    pub truncated: bool,
}

/// Full bounded diff payload for one agent turn.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TurnDiff {
    pub message_id: String,
    pub files: Vec<DiffFile>,
}

/// Smallest configurable per-tool-output cap in bytes (Quota Saver floor).
pub const QUOTA_MIN_TOOL_OUTPUT_BYTES: u32 = 2048;

/// Largest configurable per-tool-output cap in bytes (Quota Saver ceiling).
pub const QUOTA_MAX_TOOL_OUTPUT_BYTES: u32 = 32_768;

/// Default per-tool-output cap in bytes before head+tail compaction.
pub const QUOTA_DEFAULT_TOOL_OUTPUT_BYTES: u32 = 6144;

/// Default image-bearing history turns kept inline when replaying prompts.
pub const QUOTA_DEFAULT_PRUNE_KEEP_TURNS: u32 = 2;

/// Default tool turns kept verbatim before older results become digests.
pub const QUOTA_DEFAULT_DIGEST_AFTER_TOOL_TURNS: u32 = 6;

/// Default cap on tool-loop turns per reply (Settings → Agent). `0` at the
/// wire means "no explicit cap" and normalizes to this default; the
/// effective range after normalization is 10–100.
pub const QUOTA_DEFAULT_MAX_TOOL_TURNS: u32 = 100;

/// Minimum tool-loop cap the Settings slider allows.
pub const QUOTA_MIN_MAX_TOOL_TURNS: u32 = 10;

/// Maximum tool-loop cap the Settings slider allows.
pub const QUOTA_MAX_MAX_TOOL_TURNS: u32 = 100;

fn default_true() -> bool {
    true
}

fn default_prune_keep_turns() -> u32 {
    QUOTA_DEFAULT_PRUNE_KEEP_TURNS
}

fn default_tool_output_cap_bytes() -> u32 {
    QUOTA_DEFAULT_TOOL_OUTPUT_BYTES
}

fn default_digest_after_tool_turns() -> u32 {
    QUOTA_DEFAULT_DIGEST_AFTER_TOOL_TURNS
}

fn default_max_tool_turns() -> u32 {
    QUOTA_DEFAULT_MAX_TOOL_TURNS
}

/// Non-secret Quota Saver controls (Settings), persisted in `app_meta`
/// under the `quota_settings` key and replayed in every snapshot. Every
/// field only decides how much context a request carries; nothing here can
/// hold a credential.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QuotaSettings {
    /// Attach Anthropic/OpenRouter ephemeral cache breakpoints (default on).
    #[serde(default = "default_true")]
    pub cache_breakpoints: bool,
    /// Image-bearing history turns kept inline; older ones are pruned.
    #[serde(default = "default_prune_keep_turns")]
    pub prune_images_keep_turns: u32,
    /// Per-tool-output byte cap, clamped to `2048..=32768`.
    #[serde(default = "default_tool_output_cap_bytes")]
    pub tool_output_cap_bytes: u32,
    /// Tool turns kept verbatim; older results replay as one-line digests.
    /// `0` is NOT "off": it means "keep only the newest tool turn", because
    /// `apply_tool_digest` enforces `keep.max(1)` so a tool result that just
    /// executed is always delivered verbatim. Values pass through unchanged.
    #[serde(default = "default_digest_after_tool_turns")]
    pub digest_after_tool_turns: u32,
    /// Use a prompt-derived commit message instead of the deterministic
    /// stat-only one after a turn (default off: zero extra model calls).
    #[serde(default)]
    pub llm_commit_messages: bool,
    /// Tool-loop turn cap per reply (Settings → Agent slider, 10–100).
    /// A persisted `0` (or a missing field) normalizes to the default
    /// 100; every non-zero value clamps into 10–100.
    #[serde(default = "default_max_tool_turns")]
    pub max_tool_turns: u32,
}

impl Default for QuotaSettings {
    fn default() -> Self {
        Self {
            cache_breakpoints: true,
            prune_images_keep_turns: QUOTA_DEFAULT_PRUNE_KEEP_TURNS,
            tool_output_cap_bytes: QUOTA_DEFAULT_TOOL_OUTPUT_BYTES,
            digest_after_tool_turns: QUOTA_DEFAULT_DIGEST_AFTER_TOOL_TURNS,
            llm_commit_messages: false,
            max_tool_turns: QUOTA_DEFAULT_MAX_TOOL_TURNS,
        }
    }
}

impl QuotaSettings {
    /// Clamp the tool-output cap into its supported range; other fields pass
    /// through verbatim, since zero prune keeps and zero digest keeps are
    /// meaningful. `digest_after_tool_turns == 0` is NOT "digesting off": it
    /// means "keep only the newest tool turn", matching the runtime's
    /// `apply_tool_digest(turns, keep)`, which enforces `keep.max(1)` so the
    /// just-executed tool result always reaches the model verbatim. The
    /// tool-loop cap normalizes `0` to the default and clamps the rest.
    pub fn normalized(mut self) -> Self {
        self.tool_output_cap_bytes = self
            .tool_output_cap_bytes
            .clamp(QUOTA_MIN_TOOL_OUTPUT_BYTES, QUOTA_MAX_TOOL_OUTPUT_BYTES);
        if self.max_tool_turns == 0 {
            self.max_tool_turns = QUOTA_DEFAULT_MAX_TOOL_TURNS;
        }
        self.max_tool_turns = self
            .max_tool_turns
            .clamp(QUOTA_MIN_MAX_TOOL_TURNS, QUOTA_MAX_MAX_TOOL_TURNS);
        self
    }
}

/// Default voice-to-prompt engine: the Android `SpeechRecognizer` shim.
pub const VOICE_ENGINE_SPEECH: &str = "speech";

/// Optional voice-to-prompt engine: local `whisper-cli` inside PRoot.
pub const VOICE_ENGINE_WHISPER: &str = "whisper";

/// Normalize a persisted or wire voice-engine value; anything other than
/// `whisper` (trimmed, case-insensitive) becomes the default `speech`.
pub fn normalize_voice_engine(value: &str) -> String {
    if value.trim().eq_ignore_ascii_case(VOICE_ENGINE_WHISPER) {
        VOICE_ENGINE_WHISPER.to_owned()
    } else {
        VOICE_ENGINE_SPEECH.to_owned()
    }
}

/// Append a finalized voice transcript to an existing composer draft.
///
/// Pure: the draft is never cleared or otherwise rewritten. The transcript
/// is trimmed; empty transcripts are a no-op. Exactly one separating space
/// is inserted unless the draft is empty or already ends in whitespace, so
/// dictating into `hello ` yields `hello world` (never a double space) and
/// dictating Kurdish/Arabic text keeps every code point verbatim.
pub fn append_transcript(draft: &str, text: &str) -> String {
    let text = text.trim();
    if text.is_empty() {
        return draft.to_owned();
    }
    if draft.is_empty() {
        return text.to_owned();
    }
    if draft.ends_with(char::is_whitespace) {
        format!("{draft}{text}")
    } else {
        format!("{draft} {text}")
    }
}

/// Authoritative Phase 1 state for cold-start attach and renderer reattach.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppSnapshot {
    pub sessions: Vec<SessionSummary>,
    pub active_session_id: Option<String>,
    pub messages: Vec<ChatMessage>,
    pub has_more_messages: bool,
    pub providers: Vec<ProviderInfo>,
    pub health: ProcHealth,
    pub daemon_sha: String,
    pub projects: Vec<ProjectSummary>,
    pub active_project_id: Option<String>,
    pub rootfs: RootfsProgress,
    /// Credential presence only; never the PAT itself.
    pub has_git_pat: bool,
    /// Non-secret self-updater state (no download URL, token or file path).
    pub update: UpdateStatus,
    /// Non-secret status of both hosted CLI harnesses.
    pub harnesses: Vec<HarnessInfo>,
    /// Persisted palette; the UI applies it before the first paint.
    pub appearance: AppearanceMode,
    /// Non-secret Shizuku/`mesa-pilot` bridge status.
    pub shizuku: ShizukuStatus,
    /// Whether a `mesa-pilot` MCP tool call is running right now.
    pub pilot_active: bool,
    /// True for the `com.thamir.mesa.dev` debug flavor; the UI shows a badge.
    pub is_dev_flavor: bool,
    /// Non-secret MCP registry rows (secret entries carry only their slot).
    pub mcp_servers: Vec<McpServerConfig>,
    /// Non-secret installed skill metadata (no inline SKILL.md body).
    pub skills: Vec<SkillSummary>,
    /// Curated one-tap skill catalog for the Discover tab.
    pub skill_catalog: Vec<CatalogSkill>,
    /// Non-secret status of the seven guest developer tools.
    pub dev_tools: Vec<DevToolInfo>,
    /// Global "auto-commit after turn" default.
    pub auto_commit_global: bool,
    /// Per-message Git checkpoint summaries for the current session.
    pub checkpoints: Vec<TurnCheckpointSummary>,
    /// Recent parallel sectioned turns for the current session.
    pub sectioned_runs: Vec<SectionedRunSummary>,
    /// Recent Table Mode runs for the current session.
    #[serde(default)]
    pub table_runs: Vec<TableRunSummary>,
    /// Persisted Orchestrator Mode controls (pipeline, concurrency, routing).
    #[serde(default)]
    pub sectioned_settings: SectionedSettings,
    /// Connected GitHub login (for example `octocat`); empty when disconnected.
    #[serde(default)]
    pub github_username: String,
    /// Whether this build registered a GitHub OAuth app, so the device
    /// flow button is functional. Builds without one offer PAT connect.
    #[serde(default)]
    pub github_device_flow_available: bool,
    /// Optional floating pilot-progress pill overlay toggle.
    #[serde(default)]
    pub pilot_overlay: bool,
    /// Quota Saver controls for cache breakpoints and history compaction.
    #[serde(default)]
    pub quota_settings: QuotaSettings,
    /// Voice-to-prompt engine selection (`speech` default, `whisper` opt-in).
    #[serde(default)]
    pub voice_engine: String,
    /// True when `whisper-cli` was detected in the PRoot guest, so the
    /// Settings toggle exists at all; the daemon re-checks at record time.
    #[serde(default)]
    pub voice_whisper_available: bool,
    /// Non-secret local GGUF (`llama-server`) status for the Providers card.
    #[serde(default)]
    pub local_llm: LocalLlmStatus,
    /// Permission prompts still awaiting the user; replayed on reattach
    /// so a WebView reload re-shows the pop-up. Defaulted for old frames.
    #[serde(default)]
    pub pending_permissions: Vec<PermissionPrompt>,
    /// Show the per-turn token/cost footer under assistant messages
    /// (Settings → Usage & Quota toggle; default on).
    #[serde(default = "default_true")]
    pub usage_footer: bool,
    /// Non-secret Draft UI state rows for projects with an active or saved draft.
    #[serde(default)]
    pub ui_drafts: Vec<UiDraftInfo>,
    /// Live assistant (Skydive) state; non-secret.
    #[serde(default)]
    pub assistant: AssistantStatus,
    /// Persisted assistant preferences; non-secret.
    #[serde(default)]
    pub assistant_settings: AssistantSettings,
}

impl Default for AppSnapshot {
    /// Mirror the serde defaults so `AppSnapshot::default()` matches what
    /// a legacy frame decodes to: usage footer on.
    fn default() -> Self {
        Self {
            sessions: Vec::new(),
            active_session_id: None,
            messages: Vec::new(),
            has_more_messages: false,
            providers: Vec::new(),
            health: ProcHealth::default(),
            daemon_sha: String::new(),
            projects: Vec::new(),
            active_project_id: None,
            rootfs: RootfsProgress::default(),
            has_git_pat: false,
            update: UpdateStatus::default(),
            harnesses: Vec::new(),
            appearance: AppearanceMode::default(),
            shizuku: ShizukuStatus::default(),
            pilot_active: false,
            is_dev_flavor: false,
            mcp_servers: Vec::new(),
            skills: Vec::new(),
            skill_catalog: Vec::new(),
            dev_tools: Vec::new(),
            auto_commit_global: false,
            checkpoints: Vec::new(),
            sectioned_runs: Vec::new(),
            table_runs: Vec::new(),
            sectioned_settings: SectionedSettings::default(),
            github_username: String::new(),
            github_device_flow_available: false,
            pilot_overlay: false,
            quota_settings: QuotaSettings::default(),
            voice_engine: String::new(),
            voice_whisper_available: false,
            local_llm: LocalLlmStatus::default(),
            pending_permissions: Vec::new(),
            usage_footer: true,
            ui_drafts: Vec::new(),
            assistant: AssistantStatus::default(),
            assistant_settings: AssistantSettings::default(),
        }
    }
}

/// Human-readable billing label for a persisted billing class value.
pub fn billing_label(billing: &str) -> &'static str {
    match billing {
        "free" => "Free",
        "local" => "Local",
        "subscription" => "Subscription",
        _ => "Metered",
    }
}

/// One installed GGUF model file in the guest models directory.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LocalModelInfo {
    pub name: String,
    pub size_bytes: u64,
}

/// Non-secret status of the managed local `llama-server` runtime.
///
/// `model` is the loaded model file name while running, else the selected
/// model (empty when no model is installed). `progress` is percent complete
/// for an install/download (100 when idle/ready). No paths or secrets beyond
/// model file names ever travel on the wire.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LocalLlmStatus {
    /// The signed native inference worker is available.
    pub installed: bool,
    pub running: bool,
    pub model: String,
    pub ctx: u32,
    pub threads: u32,
    /// Prompt/batch prefill threads (`-tb`).
    #[serde(default)]
    pub threads_batch: u32,
    /// Flash Attention + Q8 KV cache enabled (`-fa -ctk q8_0 -ctv q8_0`).
    #[serde(default = "default_true")]
    pub flash_attn: bool,
    /// Prefix KV cache reuse chunk size (`--cache-reuse`, 0 = off).
    #[serde(default = "default_cache_reuse")]
    pub cache_reuse: u32,
    /// Idle shutdown timeout in minutes (0 = stay warm).
    #[serde(default = "default_idle_minutes")]
    pub idle_minutes: u32,
    /// Tool calling mode for local Chat turns (`"auto"` | `"on"` | `"off"`).
    #[serde(default)]
    pub tool_calling: String,
    pub rss_mb: u32,
    pub models: Vec<LocalModelInfo>,
    /// Remains true while the file is checked and promoted.
    #[serde(default)]
    pub downloading: bool,
    pub progress: u8,
    /// Short user-facing detail (busy step or last error); empty when idle.
    #[serde(default)]
    pub message: String,
    /// Bounded last startup/runtime error detail (stderr tail).
    #[serde(default)]
    pub last_error: String,
    #[serde(default)]
    pub cpu_only: bool,
    #[serde(default)]
    pub backend: String,
    /// Optional speculative decoding draft `.gguf` file name (empty = off).
    #[serde(default)]
    pub draft_model: String,
}

fn default_cache_reuse() -> u32 {
    256
}

fn default_idle_minutes() -> u32 {
    10
}

/// A curated GGUF download with a pinned digest. Custom URLs are separate.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct LocalModelPreset {
    pub id: &'static str,
    pub label: &'static str,
    pub repo: &'static str,
    pub file: &'static str,
    pub sha256: &'static str,
    /// Approximate download size in megabytes, for display only.
    pub approx_size_mb: u32,
}

impl LocalModelPreset {
    /// The resumable `resolve/main` download URL for this preset.
    pub fn url(self) -> String {
        format!(
            "https://huggingface.co/{}/resolve/main/{}",
            self.repo, self.file
        )
    }
}

/// Curated lightweight (1-4B, Q4_K_M) fast-assistant, coding and general GGUF presets.
pub const LOCAL_MODEL_PRESETS: [LocalModelPreset; 5] = [
    LocalModelPreset {
        id: "llama32-1b",
        label: "Llama 3.2 1B Q4_K_M (lightweight)",
        repo: "bartowski/Llama-3.2-1B-Instruct-GGUF",
        file: "Llama-3.2-1B-Instruct-Q4_K_M.gguf",
        sha256: "6f85a640a97cf2bf5b8e764087b1e83da0fdb51d7c9fab7d0fece9385611df83",
        approx_size_mb: 810,
    },
    LocalModelPreset {
        id: "qwen25-1.5b",
        label: "Qwen2.5 1.5B Q4_K_M (fast assistant)",
        repo: "Qwen/Qwen2.5-1.5B-Instruct-GGUF",
        file: "qwen2.5-1.5b-instruct-q4_k_m.gguf",
        sha256: "6a1a2eb6d15622bf3c96857206351ba97e1af16c30d7a74ee38970e434e9407e",
        approx_size_mb: 1120,
    },
    LocalModelPreset {
        id: "qwen25-coder-3b",
        label: "Qwen2.5-Coder 3B Q4_K_M (coding)",
        repo: "Qwen/Qwen2.5-Coder-3B-Instruct-GGUF",
        file: "qwen2.5-coder-3b-instruct-q4_k_m.gguf",
        sha256: "724fb256bec1ff062b2f65e4569e871ad2e95ab2a3989723d1769c54294730b7",
        approx_size_mb: 2100,
    },
    LocalModelPreset {
        id: "llama32-3b",
        label: "Llama 3.2 3B Q4_K_M (general)",
        repo: "bartowski/Llama-3.2-3B-Instruct-GGUF",
        file: "Llama-3.2-3B-Instruct-Q4_K_M.gguf",
        sha256: "6c1a2b41161032677be168d354123594c0e6e67d2b9227c84f296ad037c728ff",
        approx_size_mb: 2020,
    },
    LocalModelPreset {
        id: "phi4-mini",
        label: "Phi-4-mini 3.8B Q4_K_M (general)",
        repo: "bartowski/microsoft_Phi-4-mini-instruct-GGUF",
        file: "microsoft_Phi-4-mini-instruct-Q4_K_M.gguf",
        sha256: "01999f17c39cc3074afae5e9c539bc82d45f2dd7faa3917c66cbef76fce8c0c2",
        approx_size_mb: 2490,
    },
];

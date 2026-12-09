//! Phase 1 conversation types shared by the WebView client and the daemon.
//!
//! These are plain serde data carried on the control lane. A provider API key
//! value is never part of any snapshot: [`ProviderInfo`] reports only the
//! non-secret `has_api_key` status flag.

use serde::{Deserialize, Serialize};

use crate::frames::ProcHealth;

/// Stable identifiers for the built-in providers.
pub const PROVIDER_IDS: [&str; 5] = ["anthropic", "openai", "gemini", "opencode", "custom"];

/// Whether `id` is one of the built-in provider identifiers.
pub fn is_known_provider(id: &str) -> bool {
    PROVIDER_IDS.contains(&id)
}

/// Provider ids used by the two hosted CLI harnesses in chat sessions.
pub const HARNESS_PROVIDER_IDS: [&str; 2] = ["cli-agy", "cli-claude"];

/// Whether `id` is a hosted CLI harness used as a chat provider.
pub fn is_harness_provider(id: &str) -> bool {
    HARNESS_PROVIDER_IDS.contains(&id)
}

/// Whether `id` may own a chat session (an API provider or a CLI harness).
pub fn is_chat_provider(id: &str) -> bool {
    is_known_provider(id) || is_harness_provider(id)
}

/// Prefix on an assistant error when a CLI harness needs re-authentication.
pub const AUTH_REQUIRED_PREFIX: &str = "auth-required:";

/// Non-provider vault ids. These never arrive through `SetProviderApiKey`.
pub const SECRET_IDS: [&str; 1] = ["git_pat"];

/// Whether `id` is a known secret slot in the AndroidKeyStore vault.
pub fn is_known_secret_id(id: &str) -> bool {
    SECRET_IDS.contains(&id)
}

/// Whether `id` may be loaded into the daemon's in-memory vault at all.
pub fn is_vault_id(id: &str) -> bool {
    is_known_provider(id) || is_known_secret_id(id)
}

/// Thinking budget tier for a generation turn.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ThinkingLevel {
    #[default]
    Off,
    Low,
    Medium,
    High,
}

impl ThinkingLevel {
    /// Stable lowercase value persisted in SQLite and sent over the wire.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Low => "low",
            Self::Medium => "medium",
            Self::High => "high",
        }
    }

    /// Parse a persisted or wire value, returning `None` for unknown inputs.
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "off" => Some(Self::Off),
            "low" => Some(Self::Low),
            "medium" => Some(Self::Medium),
            "high" => Some(Self::High),
            _ => None,
        }
    }

    /// Compact label for the composer pill.
    pub fn label(self) -> &'static str {
        match self {
            Self::Off => "Off",
            Self::Low => "Low",
            Self::Medium => "Med",
            Self::High => "High",
        }
    }

    /// Cycle to the next tier, wrapping `High` back to `Off`.
    pub fn next(self) -> Self {
        match self {
            Self::Off => Self::Low,
            Self::Low => Self::Medium,
            Self::Medium => Self::High,
            Self::High => Self::Off,
        }
    }
}

/// Author of a chat message.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum MessageRole {
    User,
    Assistant,
    System,
}

impl MessageRole {
    /// Stable lowercase value persisted in SQLite and sent over the wire.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::User => "user",
            Self::Assistant => "assistant",
            Self::System => "system",
        }
    }

    /// Parse a persisted or wire value, returning `None` for unknown inputs.
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "user" => Some(Self::User),
            "assistant" => Some(Self::Assistant),
            "system" => Some(Self::System),
            _ => None,
        }
    }
}

/// Lifecycle state of an assistant turn.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum MessageStatus {
    Streaming,
    Complete,
    Cancelled,
    Error,
}

impl MessageStatus {
    /// Stable lowercase value persisted in SQLite and sent over the wire.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Streaming => "streaming",
            Self::Complete => "complete",
            Self::Cancelled => "cancelled",
            Self::Error => "error",
        }
    }

    /// Parse a persisted or wire value, returning `None` for unknown inputs.
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "streaming" => Some(Self::Streaming),
            "complete" => Some(Self::Complete),
            "cancelled" => Some(Self::Cancelled),
            "error" => Some(Self::Error),
            _ => None,
        }
    }
}

/// A Mesa project: a named folder inside the app's private workspace.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectSummary {
    pub id: String,
    pub name: String,
    /// Directory name relative to the workspace root (not an absolute path).
    pub root_path: String,
    pub git_remote: String,
    pub default_branch: String,
    pub created_at_ms: u64,
    pub last_opened_at_ms: u64,
}

/// Lightweight session row used by lists and snapshots.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionSummary {
    pub id: String,
    pub title: String,
    pub provider_id: String,
    pub model_id: String,
    pub thinking_level: ThinkingLevel,
    pub created_at_ms: u64,
    pub updated_at_ms: u64,
    /// `None` for a general chat outside any project.
    pub project_id: Option<String>,
}

/// One persisted chat turn, including thinking text and token accounting.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatMessage {
    pub id: String,
    pub session_id: String,
    pub role: MessageRole,
    pub content: String,
    pub thinking: String,
    pub status: MessageStatus,
    pub error_text: Option<String>,
    pub input_tokens: Option<u32>,
    pub output_tokens: Option<u32>,
    pub created_at_ms: u64,
}

/// Non-secret provider metadata persisted by `mesa-core`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderConfig {
    pub provider_id: String,
    pub display_name: String,
    pub base_url: String,
    pub enabled: bool,
    pub default_model: String,
    pub custom_models: Vec<String>,
}

/// Config plus curated catalog and key status. The key value itself is never
/// sent to the UI; `has_api_key` is the only key-related field on the wire.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderInfo {
    pub config: ProviderConfig,
    pub catalog_models: Vec<String>,
    pub has_api_key: bool,
}

/// Guest git operation requested from the Git sheet.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum GitOp {
    Status,
    Log,
    Fetch,
    Pull,
    Push,
    Commit { message: String },
    Clone { url: String },
}

impl GitOp {
    /// Stable, non-secret name used in results and notices.
    pub fn name(&self) -> &'static str {
        match self {
            GitOp::Status => "status",
            GitOp::Log => "log",
            GitOp::Fetch => "fetch",
            GitOp::Pull => "pull",
            GitOp::Push => "push",
            GitOp::Commit { .. } => "commit",
            GitOp::Clone { .. } => "clone",
        }
    }
}

/// Non-secret git result; `has_pat` is the only credential signal.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitResult {
    pub op: String,
    pub ok: bool,
    pub output: String,
    pub has_pat: bool,
}

/// Lifecycle of the on-device Ubuntu rootfs bootstrap.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum RootfsStage {
    #[default]
    Missing,
    Downloading,
    Verifying,
    Extracting,
    Ready,
    Error,
}

/// Non-secret progress replayed to the Terminal view and Diagnostics.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RootfsProgress {
    pub stage: RootfsStage,
    pub bytes_done: u64,
    pub bytes_total: u64,
    pub percent: u8,
    pub message: String,
    pub version: String,
}

/// Stable ids for the two in-app CLI harnesses hosted in PRoot.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum HarnessId {
    #[default]
    Agy,
    Claude,
}

impl HarnessId {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Agy => "agy",
            Self::Claude => "claude",
        }
    }

    /// Parse a harness name, accepting the `cli-` chat-provider spelling too.
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim() {
            "agy" | "cli-agy" => Some(Self::Agy),
            "claude" | "cli-claude" => Some(Self::Claude),
            _ => None,
        }
    }

    /// Chat provider id used to select this harness in the model picker.
    pub fn provider_id(self) -> &'static str {
        match self {
            Self::Agy => "cli-agy",
            Self::Claude => "cli-claude",
        }
    }

    /// Display name used in the top header model picker.
    pub fn picker_label(self) -> &'static str {
        match self {
            Self::Agy => "Antigravity CLI (agy)",
            Self::Claude => "Claude Code",
        }
    }

    /// Permission modes offered in the UI; anything else means "CLI default".
    pub fn permission_modes(self) -> &'static [&'static str] {
        match self {
            Self::Agy => &["plan", "accept-edits", "auto"],
            Self::Claude => &["plan", "acceptEdits", "bypassPermissions"],
        }
    }

    /// Keep a known mode verbatim; blank or unknown input becomes `""` (CLI
    /// default). A mode from the other harness is deliberately rejected so a
    /// stale value can never reach the CLI's flag builder.
    pub fn normalize_permission_mode(self, mode: &str) -> String {
        let mode = mode.trim();
        if self.permission_modes().contains(&mode) {
            mode.to_owned()
        } else {
            String::new()
        }
    }
}

/// Extract the harness named by an `auth-required:` assistant error.
///
/// The UI uses this to show one Re-authenticate button; no token is involved.
pub fn auth_required_harness(error_text: &str) -> Option<HarnessId> {
    let rest = error_text.strip_prefix(AUTH_REQUIRED_PREFIX)?;
    HarnessId::parse(rest.split_whitespace().next().unwrap_or_default())
}

/// Lifecycle of one hosted CLI binary.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum HarnessState {
    #[default]
    NotInstalled,
    Installing,
    SignedOut,
    SigningIn,
    Ready,
    Error,
    Unverified,
}

impl HarnessState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::NotInstalled => "not installed",
            Self::Installing => "installing",
            Self::SignedOut => "signed out",
            Self::SigningIn => "signing in",
            Self::Ready => "ready",
            Self::Error => "error",
            Self::Unverified => "unverified",
        }
    }
}

/// Non-secret status. `login_url` is the CLI's OAuth authorization URL (no
/// token or code), set only while signing in and cleared on finish or cancel.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct HarnessInfo {
    pub id: HarnessId,
    pub state: HarnessState,
    pub version: String,
    pub login_url_ready: bool,
    pub awaiting_code: bool,
    pub message: String,
    pub permission_mode: String,
    pub model_override: String,
    pub installed: bool,
    pub login_url: String,
}

impl HarnessInfo {
    /// Auth was confirmed on disk or by a successful headless turn.
    pub fn auth_verified(&self) -> bool {
        self.state == HarnessState::Ready
    }

    /// An installed harness stays in the picker even before auth is confirmed.
    pub fn in_model_picker(&self) -> bool {
        self.installed && self.state != HarnessState::NotInstalled
    }

    /// Whether this harness may own a chat turn right now.
    pub fn accepts_turns(&self) -> bool {
        self.installed
            && !matches!(
                self.state,
                HarnessState::NotInstalled | HarnessState::Installing | HarnessState::SigningIn
            )
    }

    /// Subtle marker shown when a picker row's auth is not yet confirmed.
    pub fn picker_tag(&self) -> Option<&'static str> {
        if self.in_model_picker() && !self.auth_verified() {
            Some("unverified")
        } else {
            None
        }
    }

    /// Curated models for this harness, plus a unique non-empty override.
    pub fn picker_models(&self) -> Vec<String> {
        let mut models: Vec<String> = match self.id {
            HarnessId::Agy => vec!["default".to_owned()],
            HarnessId::Claude => ["default", "sonnet", "opus", "haiku"]
                .into_iter()
                .map(str::to_owned)
                .collect(),
        };
        let override_model = self.model_override.trim();
        if !override_model.is_empty() && !models.iter().any(|m| m == override_model) {
            models.push(override_model.to_owned());
        }
        models
    }
}

/// A single terminal keystroke forwarded into a managed login PTY.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum HarnessKey {
    Enter,
    Up,
    Down,
    Escape,
    Left,
    Right,
    Tab,
}

/// User actions for one harness. Confirmation codes are non-secret one-time
/// values; they are written to PTY stdin and never persisted by the UI.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum HarnessOp {
    Refresh,
    Install,
    StartLogin,
    OpenLoginUrl,
    SubmitCode {
        code: String,
    },
    SendKey(HarnessKey),
    CancelLogin,
    SignOut,
    SetPrefs {
        permission_mode: String,
        model_override: String,
    },
}

/// One sanitised, bounded line of install/login progress.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HarnessLog {
    pub id: HarnessId,
    pub line: String,
    /// true = `line` is a full replacement frame of the login PTY screen
    /// (newline-joined); the UI keeps only the latest frame per harness.
    pub screen: bool,
}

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

/// Non-secret, transient operation feedback (models refresh, rootfs, git).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Notice {
    pub scope: String,
    pub ok: bool,
    pub text: String,
}

/// Authoritative Phase 1 state for cold-start attach and renderer reattach.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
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
}

/// Coalesced text/thinking delta for an in-flight assistant turn.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StreamDelta {
    pub session_id: String,
    pub message_id: String,
    pub text_delta: String,
    pub thinking_delta: String,
}

/// Final lifecycle event for an assistant turn.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StreamFinished {
    pub session_id: String,
    pub message_id: String,
    pub status: MessageStatus,
    pub error_text: Option<String>,
    pub input_tokens: Option<u32>,
    pub output_tokens: Option<u32>,
}

/// One page of older messages loaded for replay.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MessagePage {
    pub session_id: String,
    pub messages: Vec<ChatMessage>,
    pub has_more: bool,
}

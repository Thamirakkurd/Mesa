//! Phase 1 conversation types shared by the WebView client and the daemon.
//!
//! These are plain serde data carried on the control lane. A provider API key
//! value is never part of any snapshot: [`ProviderInfo`] reports only the
//! non-secret `has_api_key` status flag.

use serde::{Deserialize, Serialize};

use crate::frames::ProcHealth;

/// One question of an `AskUserQuestion` permission prompt.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PermissionQuestion {
    pub question: String,
    pub header: String,
    pub multi_select: bool,
    pub options: Vec<String>,
}

/// A pending interactive approval from a hosted CLI harness. Shown by the
/// `PermissionModal` in the UI; `#[serde(default)]` on the snapshot field
/// keeps older frames decodable.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PermissionPrompt {
    pub request_id: String,
    /// Owning chat session id (allowlist scope; UI queue key).
    pub session_id: String,
    /// e.g. `"Claude · opus"`, `"Orchestrator · Executor"`.
    pub source_label: String,
    /// e.g. `"Bash"`, `"Edit"`, `"Write"`, `"AskUserQuestion"`.
    pub tool_name: String,
    /// Concise 1-line title, e.g. `"Run shell command"`.
    pub summary: String,
    /// Exact bash command or target path.
    pub command_or_target: String,
    /// Formatted input preview, bounded by the daemon.
    pub input_preview: String,
    /// Label for "Allow for session", `None` when no session rule applies.
    pub session_rule_label: Option<String>,
    /// Populated only for `AskUserQuestion`; empty otherwise.
    pub questions: Vec<PermissionQuestion>,
}

/// The user's answer to a [`PermissionPrompt`]. Append-only: keep before
/// other variants already shipped.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum PermissionDecision {
    /// Approve this single tool call.
    AllowOnce,
    /// Approve and remember a session-scoped rule for similar calls.
    AllowForSession,
    /// Refuse this call; `reason` in `RespondPermission` is optional.
    Deny,
}

/// Stable identifiers for the built-in providers.
pub const PROVIDER_IDS: [&str; 6] = [
    "anthropic",
    "openai",
    "gemini",
    "opencode",
    "custom",
    "local-gguf",
];

/// Whether `id` is one of the built-in provider identifiers.
pub fn is_known_provider(id: &str) -> bool {
    PROVIDER_IDS.contains(&id)
}

/// Provider id of the on-device GGUF runtime (`llama-server` in PRoot).
pub const LOCAL_GGUF_PROVIDER_ID: &str = "local-gguf";

/// Loopback base URL of the managed `llama-server` (OpenAI-compatible `/v1`).
pub const LOCAL_LLM_BASE_URL: &str = "http://127.0.0.1:9931/v1";

/// Loopback port the managed `llama-server` listens on.
pub const LOCAL_LLM_PORT: u16 = 9931;

/// Whether `provider_id` needs an AndroidKeyStore API key to run a turn.
///
/// Custom OpenAI-compatible endpoints and the keyless local GGUF runtime are
/// the only exemptions; every other built-in provider must have a key.
pub fn provider_needs_api_key(provider_id: &str) -> bool {
    provider_id != "custom" && provider_id != LOCAL_GGUF_PROVIDER_ID
}

/// Provider ids used by the hosted CLI harnesses in chat sessions.
pub const HARNESS_PROVIDER_IDS: [&str; 3] = ["cli-agy", "cli-claude", "cli-deepseek"];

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

/// Non-provider vault ids. `git_pat` never arrives through
/// `SetProviderApiKey`; the DeepSeek slots are saved from the harness card
/// (`HarnessOp::SetDeepseekKey`) and loaded here through the JNI key bridge.
pub const SECRET_IDS: [&str; 3] = ["git_pat", "deepseek", "deepseek_base_url"];

/// Vault slot holding the DeepSeek (`dsh`) API key. The value lives only in
/// the AndroidKeyStore-backed vault, daemon memory and the guest's mode-0600
/// `.credentials.yaml`; it is never echoed to the UI.
pub const DEEPSEEK_API_KEY_SLOT: &str = "deepseek";

/// Vault slot holding the optional DeepSeek base URL override.
pub const DEEPSEEK_BASE_URL_SLOT: &str = "deepseek_base_url";

/// Default DeepSeek API base URL when no override is saved.
pub const DEEPSEEK_DEFAULT_BASE_URL: &str = "https://api.deepseek.com";

/// Prefix identifying an MCP env/header secret held in the AndroidKeyStore
/// vault; the suffix is a stable `[A-Za-z0-9_-]` slot name.
pub const MCP_SECRET_PREFIX: &str = "mcp_secret:";

/// Longest accepted `mcp_secret:` suffix.
pub const MCP_SECRET_SUFFIX_MAX: usize = 64;

/// Whether `id` is a known secret slot in the AndroidKeyStore vault.
pub fn is_known_secret_id(id: &str) -> bool {
    SECRET_IDS.contains(&id)
}

/// Whether `id` is an MCP secret slot (`mcp_secret:<suffix>`).
///
/// Raw MCP secrets live only in the AndroidKeyStore-backed vault and daemon
/// memory. SQLite stores the slot name, never the value.
pub fn is_mcp_secret_id(id: &str) -> bool {
    let Some(suffix) = id.strip_prefix(MCP_SECRET_PREFIX) else {
        return false;
    };
    !suffix.is_empty()
        && suffix.len() <= MCP_SECRET_SUFFIX_MAX
        && suffix
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || ch == '_' || ch == '-')
}

/// Whether `id` may be loaded into the daemon's in-memory vault at all.
pub fn is_vault_id(id: &str) -> bool {
    is_known_provider(id) || is_known_secret_id(id) || is_mcp_secret_id(id)
}

/// Thinking budget tier for a generation turn.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ThinkingLevel {
    #[default]
    Off,
    Low,
    Medium,
    High,
    XHigh,
}

impl ThinkingLevel {
    /// Stable lowercase value persisted in SQLite and sent over the wire.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Low => "low",
            Self::Medium => "medium",
            Self::High => "high",
            Self::XHigh => "xhigh",
        }
    }

    /// Parse a persisted or wire value, returning `None` for unknown inputs.
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "off" => Some(Self::Off),
            "low" => Some(Self::Low),
            "medium" => Some(Self::Medium),
            "high" => Some(Self::High),
            "xhigh" => Some(Self::XHigh),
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
            Self::XHigh => "XHigh",
        }
    }

    /// Cycle to the next tier, wrapping `XHigh` back to `Off`.
    pub fn next(self) -> Self {
        match self {
            Self::Off => Self::Low,
            Self::Low => Self::Medium,
            Self::Medium => Self::High,
            Self::High => Self::XHigh,
            Self::XHigh => Self::Off,
        }
    }
}

/// Palette selected in Settings, persisted in `app_meta` and replayed to the UI.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum AppearanceMode {
    #[default]
    Dark,
    Light,
    System,
}

impl AppearanceMode {
    /// Every mode in selector order (Dark is the frame-0 default).
    pub const ALL: [Self; 3] = [Self::Dark, Self::Light, Self::System];

    /// Stable lowercase value persisted in SQLite, localStorage and the
    /// `set_theme` host request.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Dark => "dark",
            Self::Light => "light",
            Self::System => "system",
        }
    }

    /// Parse a persisted or wire value, returning `None` for unknown inputs.
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "dark" => Some(Self::Dark),
            "light" => Some(Self::Light),
            "system" => Some(Self::System),
            _ => None,
        }
    }

    /// Compact label used by the three-segment Settings control.
    pub fn label(self) -> &'static str {
        match self {
            Self::Dark => "Dark",
            Self::Light => "Light",
            Self::System => "System",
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
    /// `None` inherits the global setting; `Some(false/true)` overrides it.
    #[serde(default)]
    pub auto_commit: Option<bool>,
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
    /// Display names of attachments sent with this (user) turn, rendered as
    /// inert chips on the bubble. Empty for every other message.
    #[serde(default)]
    pub attachment_names: Vec<String>,
    /// Finished API tool calls of this turn, flattened from the persisted
    /// iteration trace (`messages.tool_trace`). Empty for ordinary turns;
    /// never carries image base64, only bounded text results.
    #[serde(default)]
    pub tool_trace: Vec<ToolCallDelta>,
    /// Prompt-cache read tokens for this turn (subset of `input_tokens`
    /// for OpenAI/Gemini; Anthropic totals include the cache reads).
    #[serde(default)]
    pub cached_input_tokens: u32,
    /// Reasoning/thinking tokens reported beside the output count.
    #[serde(default)]
    pub thinking_tokens: u32,
    /// Inline vision images sent with this turn (user turns) or consumed
    /// by it; counted locally, never reported by the provider.
    #[serde(default)]
    pub vision_images: u32,
    /// Estimated metered cost in micro-USD (`$0.0000` = 4 decimals when
    /// formatted); `0` for free/local/subscription billing.
    #[serde(default)]
    pub usage_cost_micro_usd: u64,
    /// Billing class (`metered`, `free`, `local`, `subscription`), or
    /// empty when no usage was recorded for the turn.
    #[serde(default)]
    pub usage_billing: String,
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

/// How Mesa reaches one MCP server.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum McpTransport {
    /// Local child process speaking newline-delimited JSON-RPC on stdio.
    #[default]
    Stdio,
    /// Streamable HTTP JSON-RPC endpoint.
    Http,
}

impl McpTransport {
    /// Stable lowercase value persisted in SQLite and used in harness configs.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Stdio => "stdio",
            Self::Http => "http",
        }
    }

    /// Parse a persisted or wire value, returning `None` for unknown inputs.
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim() {
            "stdio" => Some(Self::Stdio),
            "http" => Some(Self::Http),
            _ => None,
        }
    }

    /// Compact badge label used by the MCP Servers sheet.
    pub fn label(self) -> &'static str {
        self.as_str()
    }
}

/// One env var or HTTP header supplied to an MCP server.
///
/// A secret entry carries only its AndroidKeyStore slot on the wire and in
/// SQLite: `value` is always empty when `secret_slot` is `Some`, while
/// `has_secret` reports presence without exposing the secret.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpEnvEntry {
    pub key: String,
    pub value: String,
    pub secret_slot: Option<String>,
    pub has_secret: bool,
}

impl McpEnvEntry {
    /// Whether this entry is backed by the AndroidKeyStore vault.
    pub fn is_secret(&self) -> bool {
        self.secret_slot.is_some() || self.has_secret
    }
}

/// Non-secret MCP server metadata persisted in SQLite.
///
/// Raw env/header values are stored only for explicitly non-secret entries;
/// a secret entry keeps its `mcp_secret:` slot and an empty value.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpServerConfig {
    pub id: String,
    pub name: String,
    pub transport: McpTransport,
    pub command: String,
    pub args: Vec<String>,
    pub url: String,
    pub env: Vec<McpEnvEntry>,
    pub headers: Vec<McpEnvEntry>,
    pub enabled: bool,
    pub builtin: bool,
    /// `None` for a global server, otherwise the owning project id.
    pub project_id: Option<String>,
}

impl McpServerConfig {
    /// Whether this row is the first-party `mesa-pilot` server.
    pub fn is_pilot(&self) -> bool {
        self.builtin || self.id == "builtin-mesa-pilot"
    }

    /// Number of entries backed by the AndroidKeyStore vault.
    pub fn secret_count(&self) -> usize {
        self.env
            .iter()
            .chain(self.headers.iter())
            .filter(|entry| entry.is_secret())
            .count()
    }
}

/// Result of one live MCP connection/tool-count probe.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpTestResult {
    pub server_id: String,
    pub ok: bool,
    pub tool_count: u32,
    /// Concise, non-secret diagnostic (transport status or failure class).
    pub detail: String,
}

/// Non-secret metadata for one installed `SKILL.md` skill.
///
/// `has_scripts`/`has_references` are derived from the on-disk folder, not the
/// SQLite row, so the sheet can show which optional folders exist.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkillSummary {
    pub slug: String,
    pub name: String,
    pub description: String,
    pub category: String,
    pub source_url: String,
    pub enabled: bool,
    pub has_scripts: bool,
    pub has_references: bool,
}

/// One curated, one-tap-installable skill from the Discover catalog.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CatalogSkill {
    pub slug: String,
    pub name: String,
    pub description: String,
    pub category: String,
}

/// Full inspected contents of one installed skill; no credentials are included.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkillDetail {
    pub slug: String,
    pub raw_markdown: String,
    pub scripts: Vec<String>,
    pub references: Vec<String>,
}

/// Stable category chip labels of the Skills Hub Discover tab.
pub const SKILL_CATEGORIES: [&str; 6] = [
    "All",
    "UI & Motion",
    "Rust",
    "Android",
    "Debugging",
    "Artifacts",
];

/// Non-secret status of one guest developer tool inside Ubuntu PRoot.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DevToolInfo {
    pub id: String,
    pub name: String,
    pub description: String,
    pub installed: bool,
    pub version: String,
    pub busy: bool,
}

/// One locally stored backup archive.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BackupFile {
    pub name: String,
    pub path: String,
    pub size_bytes: u64,
    pub created_ms: u64,
}

/// Non-secret result of one restore operation.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RestoreReport {
    pub sessions: u32,
    pub skills: u32,
    pub safety_backup: String,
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

/// Stable ids for the in-app CLI harnesses hosted in PRoot.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum HarnessId {
    #[default]
    Agy,
    Claude,
    Deepseek,
}

impl HarnessId {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Agy => "agy",
            Self::Claude => "claude",
            Self::Deepseek => "deepseek",
        }
    }

    /// Parse a harness name, accepting the `cli-` chat-provider spelling too.
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim() {
            "agy" | "cli-agy" => Some(Self::Agy),
            "claude" | "cli-claude" => Some(Self::Claude),
            "deepseek" | "dsh" | "cli-deepseek" | "cli-dsh" => Some(Self::Deepseek),
            _ => None,
        }
    }

    /// Chat provider id used to select this harness in the model picker.
    pub fn provider_id(self) -> &'static str {
        match self {
            Self::Agy => "cli-agy",
            Self::Claude => "cli-claude",
            Self::Deepseek => "cli-deepseek",
        }
    }

    /// Display name used in the top header model picker.
    pub fn picker_label(self) -> &'static str {
        match self {
            Self::Agy => "Antigravity CLI (agy)",
            Self::Claude => "Claude Code",
            Self::Deepseek => "DeepSeek CLI (dsh)",
        }
    }

    /// Permission modes offered in the UI; anything else means "CLI default".
    pub fn permission_modes(self) -> &'static [&'static str] {
        match self {
            Self::Agy => &["plan", "accept-edits", "auto"],
            Self::Claude => &["plan", "acceptEdits", "bypassPermissions"],
            Self::Deepseek => &["read-only", "workspace-write", "danger-full-access"],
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
    /// Models advertised by the CLI itself (`agy models`), cached in SQLite.
    /// Never a closed hard-coded list: an unknown future slug appears here.
    pub discovered_models: Vec<HarnessModelEntry>,
    /// Set by a non-blocking Refresh probe when the registry carries a newer
    /// CLI build than the installed `--version`. Cleared after an update.
    #[serde(default)]
    pub update_available: bool,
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

    /// Curated models for this harness, every dynamically discovered slug and
    /// a unique non-empty override.
    pub fn picker_models(&self) -> Vec<String> {
        let mut models: Vec<String> = match self.id {
            HarnessId::Agy => vec!["default".to_owned()],
            HarnessId::Claude => ["default", "sonnet", "opus", "haiku"]
                .into_iter()
                .map(str::to_owned)
                .collect(),
            HarnessId::Deepseek => ["default", "deepseek-v4-pro", "deepseek-v4-flash"]
                .into_iter()
                .map(str::to_owned)
                .collect(),
        };
        for entry in &self.discovered_models {
            let slug = entry.slug.trim();
            if !slug.is_empty() && !models.iter().any(|model| model == slug) {
                models.push(slug.to_owned());
            }
        }
        let override_model = self.model_override.trim();
        if !override_model.is_empty() && !models.iter().any(|m| m == override_model) {
            models.push(override_model.to_owned());
        }
        models
    }
}

/// One model slug advertised by a hosted CLI (`agy models`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct HarnessModelEntry {
    pub slug: String,
    pub display_name: String,
}

/// One selectable thinking level of a [`GroupedHarnessModel`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct HarnessModelVariant {
    /// Canonical level (`low`, `medium`, `high`, `xhigh`), or empty when the
    /// model carries no thinking suffix at all.
    pub level: String,
    pub slug: String,
}

/// A base model plus every thinking level the CLI advertises for it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GroupedHarnessModel {
    pub base_slug: String,
    pub display_name: String,
    pub variants: Vec<HarnessModelVariant>,
}

/// Thinking-level suffixes recognised on a discovered slug, longest first so
/// `-xhigh` is never read as `-high`.
const LEVEL_SUFFIXES: [(&str, &str); 4] = [
    ("-xhigh", "xhigh"),
    ("-high", "high"),
    ("-medium", "medium"),
    ("-low", "low"),
];

/// Canonical thinking-level order, weakest first.
pub const THINKING_LEVELS: [&str; 4] = ["low", "medium", "high", "xhigh"];

/// Split a `-low`/`-medium`/`-high`/`-xhigh` suffix off a discovered slug.
fn split_level_suffix(slug: &str) -> Option<(&str, &'static str)> {
    for (suffix, level) in LEVEL_SUFFIXES {
        if let Some(base) = slug.strip_suffix(suffix) {
            let base = base.trim_end_matches(['-', '_', '.']);
            if !base.is_empty() {
                return Some((base, level));
            }
        }
    }
    None
}

/// Map one display-name token to a canonical level, ignoring case/punctuation.
fn level_token(token: &str) -> Option<&'static str> {
    let cleaned: String = token
        .trim()
        .trim_matches(|c: char| !c.is_alphanumeric())
        .to_ascii_lowercase();
    match cleaned.as_str() {
        "low" => Some("low"),
        "med" | "medium" => Some("medium"),
        "high" => Some("high"),
        "xhigh" | "x-high" | "extra-high" => Some("xhigh"),
        _ => None,
    }
}

/// Strip a trailing `(High)` / bare `High` annotation from a display name.
fn clean_display_name(name: &str) -> String {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let strip = |head: &str| {
        let head = head.trim_end_matches(is_name_separator);
        head.trim_end().to_owned()
    };
    if let Some(open) = trimmed.rfind('(') {
        if trimmed.ends_with(')') && level_token(&trimmed[open + 1..trimmed.len() - 1]).is_some() {
            let head = strip(&trimmed[..open]);
            if !head.is_empty() {
                return head;
            }
        }
    }
    if let Some(index) = trimmed
        .char_indices()
        .rev()
        .find(|(_, ch)| ch.is_whitespace())
        .map(|(index, _)| index)
    {
        if level_token(&trimmed[index + 1..]).is_some() {
            let head = strip(&trimmed[..index]);
            if !head.is_empty() {
                return head;
            }
        }
    }
    trimmed.to_owned()
}

/// Characters that separate a model name from a trailing level annotation.
fn is_name_separator(c: char) -> bool {
    matches!(c, '-' | '·' | ':' | '–' | '—') || c.is_whitespace()
}

/// Display rank of a variant level; ungrouped variants sort last.
fn level_rank(level: &str) -> usize {
    match level {
        "low" => 0,
        "medium" => 1,
        "high" => 2,
        "xhigh" => 3,
        _ => 4,
    }
}

/// Fold `<base>-low|medium|high|xhigh` slugs into one entry per base model.
///
/// Models without a thinking suffix stay as a single ungrouped entry whose
/// only variant has an empty level, so a future CLI model is always visible.
pub fn group_harness_models(entries: &[HarnessModelEntry]) -> Vec<GroupedHarnessModel> {
    let mut groups: Vec<GroupedHarnessModel> = Vec::new();
    for entry in entries {
        let slug = entry.slug.trim();
        if slug.is_empty() {
            continue;
        }
        let (base_slug, level) = match split_level_suffix(slug) {
            Some((base, level)) => (base, level),
            None => (slug, ""),
        };
        let display_name = clean_display_name(&entry.display_name);
        let display_name = if display_name.is_empty() {
            base_slug.to_owned()
        } else {
            display_name
        };
        let variant = HarnessModelVariant {
            level: level.to_owned(),
            slug: slug.to_owned(),
        };
        match groups.iter_mut().find(|group| group.base_slug == base_slug) {
            Some(group) => {
                if !group.variants.iter().any(|v| v.slug == variant.slug) {
                    group.variants.push(variant);
                }
            }
            None => groups.push(GroupedHarnessModel {
                base_slug: base_slug.to_owned(),
                display_name,
                variants: vec![variant],
            }),
        }
    }
    for group in &mut groups {
        group
            .variants
            .sort_by_key(|variant| level_rank(&variant.level));
        // `agy` prints a bare "Orchestrator" for the neon/carbon/argon bases;
        // keep the qualifier so the three rows stay tellable apart. The Carbon
        // base is the bare slug itself (no `-carbon` suffix ever appears).
        if group.display_name == "Orchestrator" {
            let mut label = if group.base_slug == "gemini-pro-orchestrator" {
                Some("Carbon")
            } else {
                None
            };
            for (suffix, name) in [
                ("-neon", "Neon"),
                ("-carbon", "Carbon"),
                ("-argon", "Argon"),
            ] {
                if group.base_slug.ends_with(suffix) {
                    label = Some(name);
                }
            }
            if let Some(label) = label {
                group.display_name = format!("Orchestrator ({label})");
            }
        }
    }
    groups
}

/// Exact level when the base model supports it, else the closest lower one,
/// else the first variant (`xhigh` → `high` → `medium` → …).
pub fn resolve_grouped_slug(group: &GroupedHarnessModel, preferred_level: &str) -> String {
    let preferred = preferred_level.trim().to_ascii_lowercase();
    let find = |level: &str| {
        group
            .variants
            .iter()
            .find(|variant| variant.level == level)
            .map(|variant| variant.slug.clone())
    };
    if let Some(slug) = find(&preferred) {
        return slug;
    }
    if let Some(index) = THINKING_LEVELS.iter().position(|level| *level == preferred) {
        for level in THINKING_LEVELS.iter().take(index).rev() {
            if let Some(slug) = find(level) {
                return slug;
            }
        }
        for level in THINKING_LEVELS.iter().skip(index + 1) {
            if let Some(slug) = find(level) {
                return slug;
            }
        }
    }
    group
        .variants
        .first()
        .map(|variant| variant.slug.clone())
        .unwrap_or_default()
}

/// Title-case label for one canonical level (`Low`, `Medium`, `High`, `XHigh`).
pub fn thinking_level_label(level: &str) -> &'static str {
    match level {
        "low" => "Low",
        "medium" => "Medium",
        "high" => "High",
        "xhigh" => "XHigh",
        _ => "",
    }
}

/// Compact pill label for one canonical level (`Low`, `Med`, `High`, `XHigh`).
pub fn thinking_level_pill(level: &str) -> &'static str {
    match level {
        "low" => "Low",
        "medium" => "Med",
        "high" => "High",
        "xhigh" => "XHigh",
        _ => "",
    }
}

/// Friendly picker label: `Default`, `"<Display Name> · <Level>"` for a
/// thinking variant, or the plain display name for an ungrouped model.
pub fn format_harness_model_label(entries: &[HarnessModelEntry], slug: &str) -> String {
    let slug = slug.trim();
    if slug.is_empty() {
        return String::new();
    }
    if slug == "default" {
        return "Default".to_owned();
    }
    for group in group_harness_models(entries) {
        let found = group.variants.iter().find(|v| v.slug == slug);
        if let Some(variant) = found {
            if variant.level.is_empty() {
                return group.display_name.clone();
            }
            let display = group.display_name.clone();
            let level = thinking_level_label(&variant.level);
            return format!("{display} · {level}");
        }
    }
    slug.to_owned()
}

/// Real reasoning text only: blank lines and legacy `▸ system_message`
/// markers are dropped, and no real reasoning collapses to an empty string.
pub fn clean_thinking_text(raw: &str) -> String {
    let mut kept: Vec<&str> = Vec::new();
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with("▸ system_message") {
            continue;
        }
        if trimmed == "system_message" {
            continue;
        }
        kept.push(trimmed);
    }
    kept.join("\n")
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
    /// Update an installed harness in place (streams to the Setup log).
    Update,
    /// Save the DeepSeek API key (and optional base URL) into the vault.
    /// Only meaningful for [`HarnessId::Deepseek`]; the daemon ignores it for
    /// the OAuth harnesses. An empty key clears the saved key.
    SetDeepseekKey {
        key: String,
        base_url: String,
    },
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
    #[serde(default = "default_digest_after_tool_turns")]
    pub digest_after_tool_turns: u32,
    /// Use a prompt-derived commit message instead of the deterministic
    /// stat-only one after a turn (default off: zero extra model calls).
    #[serde(default)]
    pub llm_commit_messages: bool,
}

impl Default for QuotaSettings {
    fn default() -> Self {
        Self {
            cache_breakpoints: true,
            prune_images_keep_turns: QUOTA_DEFAULT_PRUNE_KEEP_TURNS,
            tool_output_cap_bytes: QUOTA_DEFAULT_TOOL_OUTPUT_BYTES,
            digest_after_tool_turns: QUOTA_DEFAULT_DIGEST_AFTER_TOOL_TURNS,
            llm_commit_messages: false,
        }
    }
}

impl QuotaSettings {
    /// Clamp the tool-output cap into its supported range; other fields pass
    /// through verbatim (zero prune/digest keeps are meaningful).
    pub fn normalized(mut self) -> Self {
        self.tool_output_cap_bytes = self
            .tool_output_cap_bytes
            .clamp(QUOTA_MIN_TOOL_OUTPUT_BYTES, QUOTA_MAX_TOOL_OUTPUT_BYTES);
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
    /// The `llama-server` binary is installed in the guest.
    pub installed: bool,
    pub running: bool,
    pub model: String,
    pub ctx: u32,
    pub threads: u32,
    pub rss_mb: u32,
    pub models: Vec<LocalModelInfo>,
    pub progress: u8,
    /// Short user-facing detail (busy step or last error); empty when idle.
    #[serde(default)]
    pub message: String,
}

/// One curated one-tap GGUF download preset. Names are plausible public
/// Hugging Face repos/files and are editable in the UI (custom URL field).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct LocalModelPreset {
    pub id: &'static str,
    pub label: &'static str,
    pub repo: &'static str,
    pub file: &'static str,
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

/// Curated lightweight (2-4B, Q4_K_M) coding and general GGUF presets.
pub const LOCAL_MODEL_PRESETS: [LocalModelPreset; 3] = [
    LocalModelPreset {
        id: "qwen25-coder-3b",
        label: "Qwen2.5-Coder 3B Q4_K_M (coding)",
        repo: "Qwen/Qwen2.5-Coder-3B-Instruct-GGUF",
        file: "qwen2.5-coder-3b-instruct-q4_k_m.gguf",
        approx_size_mb: 1930,
    },
    LocalModelPreset {
        id: "llama32-3b",
        label: "Llama 3.2 3B Q4_K_M (general)",
        repo: "bartowski/Llama-3.2-3B-Instruct-GGUF",
        file: "Llama-3.2-3B-Instruct-Q4_K_M.gguf",
        approx_size_mb: 2020,
    },
    LocalModelPreset {
        id: "phi4-mini",
        label: "Phi-4-mini 3.8B Q4_K_M (general)",
        repo: "microsoft/Phi-4-mini-instruct-GGUF",
        file: "Phi-4-mini-instruct-Q4_K_M.gguf",
        approx_size_mb: 2490,
    },
];

/// Live progress of one API tool call inside an in-flight assistant turn.
///
/// `result` is `None` while the call runs and `Some` once it finishes
/// (`failed` marks an error result). The text is already bounded by the
/// daemon and never carries a credential.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolCallDelta {
    pub id: String,
    pub name: String,
    /// JSON arguments rendered for display; empty until known.
    pub arguments: String,
    /// Bounded tool output; `None` while the call is still running.
    #[serde(default)]
    pub result: Option<String>,
    /// Whether the finished call reported an error.
    #[serde(default)]
    pub failed: bool,
}

/// One tool call inside a persisted trace iteration. `arguments` is the
/// compact JSON text a [`ToolCallDelta`] carries for display.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolTraceCall {
    pub id: String,
    pub name: String,
    pub arguments: String,
}

/// One tool result inside a persisted trace iteration. `content` is bounded
/// text only (never image base64 or a credential).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolTraceResult {
    pub id: String,
    pub name: String,
    pub content: String,
    pub is_error: bool,
}

/// One tool-loop iteration of a persisted assistant turn: the text streamed
/// for that provider response plus every call it issued and their results.
///
/// The SQLite `messages.tool_trace` column stores a compact JSON list of
/// these iterations; [`ChatMessage::tool_trace`] is the flattened projection
/// the UI renders as collapsible pills.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolTraceIteration {
    #[serde(default)]
    pub text: String,
    #[serde(default)]
    pub calls: Vec<ToolTraceCall>,
    #[serde(default)]
    pub results: Vec<ToolTraceResult>,
}

/// Merge persisted trace iterations into one finished delta per call.
///
/// Calls keep iteration order; a result with no matching call still becomes
/// a delta (with empty arguments) so no recorded output is ever dropped.
pub fn flatten_tool_trace(iterations: &[ToolTraceIteration]) -> Vec<ToolCallDelta> {
    let mut out = Vec::new();
    for iteration in iterations {
        for call in &iteration.calls {
            let result = iteration.results.iter().find(|r| r.id == call.id);
            out.push(ToolCallDelta {
                id: call.id.clone(),
                name: call.name.clone(),
                arguments: call.arguments.clone(),
                result: result.map(|r| r.content.clone()),
                failed: result.is_some_and(|r| r.is_error),
            });
        }
        for result in &iteration.results {
            if !iteration.calls.iter().any(|c| c.id == result.id) {
                out.push(ToolCallDelta {
                    id: result.id.clone(),
                    name: result.name.clone(),
                    arguments: String::new(),
                    result: Some(result.content.clone()),
                    failed: result.is_error,
                });
            }
        }
    }
    out
}

/// Coalesced text/thinking delta for an in-flight assistant turn.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StreamDelta {
    pub session_id: String,
    pub message_id: String,
    pub text_delta: String,
    pub thinking_delta: String,
    /// One API tool-call progress update; `None` for ordinary text deltas.
    #[serde(default)]
    pub tool_call: Option<ToolCallDelta>,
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
    /// True when the turn paused mid-task and can resume via
    /// `ContinueTurn`: the unlimited tool loop's runaway guard tripped on
    /// repeated identical failing calls, or a `max_tokens`/`length`
    /// truncation outlived the auto-continue budget. (Named `capped` for
    /// wire compatibility; there is no iteration cap.)
    #[serde(default)]
    pub capped: bool,
    /// Prompt-cache read tokens reported for this turn.
    #[serde(default)]
    pub cached_input_tokens: Option<u32>,
    /// Reasoning/thinking tokens reported for this turn.
    #[serde(default)]
    pub thinking_tokens: Option<u32>,
    /// Inline vision images consumed by this turn.
    #[serde(default)]
    pub vision_images: Option<u32>,
    /// Estimated metered cost in micro-USD; `0` for free/local/subscription.
    #[serde(default)]
    pub usage_cost_micro_usd: u64,
    /// Billing class (`metered`, `free`, `local`, `subscription`).
    #[serde(default)]
    pub usage_billing: String,
}

/// One full-text search hit: the matching message plus its session title
/// and a snippet with the matched terms wrapped in `[` … `]`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SearchHit {
    pub session_id: String,
    pub message_id: String,
    pub title: String,
    pub snippet: String,
}

/// Per-turn token/cost accounting replayed beside `StreamFinished` and
/// mirrored onto the persisted `ChatMessage` usage fields.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MessageUsage {
    pub message_id: String,
    pub session_id: String,
    pub input_tokens: u32,
    pub cached_input_tokens: u32,
    pub output_tokens: u32,
    pub thinking_tokens: u32,
    pub vision_images: u32,
    /// Estimated metered cost in micro-USD; `0` unless billed `metered`.
    pub cost_micro_usd: u64,
    /// Billing class (`metered`, `free`, `local`, `subscription`).
    pub billing: String,
}

/// Token/cost totals over one window (today, last 7 days, or all time).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UsageBucket {
    pub input_tokens: u64,
    pub cached_input_tokens: u64,
    pub output_tokens: u64,
    pub thinking_tokens: u64,
    pub vision_images: u64,
    pub cost_micro_usd: u64,
    pub turns: u64,
}

impl UsageBucket {
    /// Cache hit rate over the window as a whole percent (`cached / input`).
    pub fn cache_hit_percent(&self) -> u32 {
        if self.input_tokens == 0 {
            return 0;
        }
        let percent = self.cached_input_tokens.saturating_mul(100) / self.input_tokens;
        percent.min(100) as u32
    }
}

/// Token/cost totals grouped by one provider id or harness name.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UsageBreakdown {
    pub key: String,
    pub input_tokens: u64,
    pub cached_input_tokens: u64,
    pub output_tokens: u64,
    pub cost_micro_usd: u64,
    pub turns: u64,
}

/// Settings → Usage & Quota summary (USD `$` always included by the UI).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UsageSummary {
    pub today: UsageBucket,
    pub last_7_days: UsageBucket,
    pub total: UsageBucket,
    /// Per-provider totals, highest estimated cost first.
    pub by_provider: Vec<UsageBreakdown>,
    /// Per-harness totals (`api` plus `agy`/`claude`/`deepseek`), cost first.
    pub by_harness: Vec<UsageBreakdown>,
}

/// One page of older messages loaded for replay.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MessagePage {
    pub session_id: String,
    pub messages: Vec<ChatMessage>,
    pub has_more: bool,
}

/// One pending turn in a session's visible composer queue.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct QueuedItemSummary {
    pub id: String,
    pub session_id: String,
    pub text: String,
    pub attachment_count: u32,
}

/// Non-secret composer chip for one staged attachment.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AttachmentSummary {
    pub id: String,
    pub name: String,
    pub kind: String,
    pub size_bytes: u64,
    /// Small base64 JPEG preview; empty for files without an image decoder.
    pub thumbnail: String,
}

/// One GitHub Actions workflow run shown in the CI sheet.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CiRun {
    pub id: String,
    pub workflow: String,
    pub conclusion: String,
    pub branch: String,
    pub html_url: String,
    pub created_at_ms: u64,
    pub failed: bool,
}

/// Non-secret CI watcher state; the token never leaves the daemon.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CiStatus {
    pub runs: Vec<CiRun>,
    pub last_checked_ms: u64,
    pub watching: bool,
    pub error: String,
}

/// Lifecycle of one sectioned turn.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SectionedRunStatus {
    #[default]
    Running,
    Merging,
    Completed,
    Failed,
    Cancelled,
    AwaitingApproval,
}

impl SectionedRunStatus {
    /// Stable lowercase wire label used in SQLite.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::Merging => "merging",
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
            Self::AwaitingApproval => "awaiting_approval",
        }
    }

    /// Parse the lowercase label stored in SQLite.
    pub fn parse(raw: &str) -> Self {
        match raw {
            "merging" => Self::Merging,
            "completed" => Self::Completed,
            "failed" => Self::Failed,
            "cancelled" => Self::Cancelled,
            "awaiting_approval" => Self::AwaitingApproval,
            _ => Self::Running,
        }
    }
}

/// Lifecycle of one parallel section inside a sectioned turn.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SectionStatus {
    #[default]
    Pending,
    Running,
    Completed,
    Failed,
    Cancelled,
}

impl SectionStatus {
    /// Stable lowercase wire label used in SQLite.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Running => "running",
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
        }
    }

    /// Parse the lowercase label stored in SQLite.
    pub fn parse(raw: &str) -> Self {
        match raw {
            "running" => Self::Running,
            "completed" => Self::Completed,
            "failed" => Self::Failed,
            "cancelled" => Self::Cancelled,
            _ => Self::Pending,
        }
    }
}

/// One parallel section of a sectioned turn.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SectionSummary {
    pub id: String,
    pub run_id: String,
    pub session_id: String,
    pub title: String,
    pub status: SectionStatus,
    pub output: String,
    pub error: String,
    pub provider_id: String,
    pub model_id: String,
}

/// One sectioned turn with its sections and merged output.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SectionedRunSummary {
    pub id: String,
    pub session_id: String,
    pub prompt: String,
    pub status: SectionedRunStatus,
    pub sections: Vec<SectionSummary>,
    pub merged_output: String,
    pub created_at_ms: u64,
}

/// Which pipeline an Orchestrator Mode run follows.
///
/// The user-facing label is "Orchestrator Mode" for every variant; the
/// internal `Sectioned*` type names are kept to limit churn. `Sectioned`
/// (parallel blind worktrees) is the default so payloads and rows written
/// before pipelines existed keep their previous behaviour.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OrchestratorPipeline {
    /// Executor implements the task, then a reviewer audits the result.
    ExecutorReview,
    /// Planner writes the plan, executor implements the approved plan.
    PlannerExecutor,
    /// Planner, executor and reviewer in sequence.
    PlannerExecutorReviewer,
    /// Planner splits blind parallel sections in isolated worktrees.
    #[default]
    Sectioned,
}

impl OrchestratorPipeline {
    /// Every pipeline in picker order.
    pub const ALL: [Self; 4] = [
        Self::ExecutorReview,
        Self::PlannerExecutor,
        Self::PlannerExecutorReviewer,
        Self::Sectioned,
    ];

    /// Stable lowercase value persisted in SQLite.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::ExecutorReview => "executor_review",
            Self::PlannerExecutor => "planner_executor",
            Self::PlannerExecutorReviewer => "planner_executor_reviewer",
            Self::Sectioned => "sectioned",
        }
    }

    /// Parse the persisted label, defaulting to `Sectioned` for unknown input.
    pub fn parse(value: &str) -> Self {
        match value.trim() {
            "executor_review" => Self::ExecutorReview,
            "planner_executor" => Self::PlannerExecutor,
            "planner_executor_reviewer" => Self::PlannerExecutorReviewer,
            _ => Self::Sectioned,
        }
    }

    /// Picker label shown inside Orchestrator Mode.
    pub fn label(self) -> &'static str {
        match self {
            Self::ExecutorReview => "Executor + Review",
            Self::PlannerExecutor => "Planner + Executor",
            Self::PlannerExecutorReviewer => "Planner + Executor + Reviewer",
            Self::Sectioned => "Sectioned",
        }
    }
}

/// Default review/fix cycles when Auto-fix is on.
pub const DEFAULT_MAX_FIX_CYCLES: u32 = 2;

/// Default parallel sections in flight at once in Orchestrator Mode.
pub const DEFAULT_PARALLEL_CONCURRENCY: u32 = 3;

fn default_max_fix_cycles() -> u32 {
    DEFAULT_MAX_FIX_CYCLES
}

/// Trim a role slug, mapping blank input to `None` (the Default picker row).
fn clean_role(slug: Option<String>) -> Option<String> {
    slug.map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
}

/// The canonical slug wins; a `None` slot promotes a non-empty legacy value.
fn reconcile_role(slug: Option<String>, legacy: &str) -> Option<String> {
    clean_role(slug).or_else(|| clean_role(Some(legacy.to_owned())))
}

/// Persisted Orchestrator Mode controls shared by the composer pill and the
/// Orchestrator Mode sheet. Model slots hold non-secret model ids only.
///
/// The `planner`/`executor`/`reviewer`/`fixer`/`quota_fallback` slugs and
/// `parallel_concurrency` are canonical: `None` means "use the active chat
/// model". The legacy `*_model` strings and `concurrency` are retained for
/// backward compatibility (including wire round-trips) so the `mesa-core`
/// SQLite loader can hand pre-V13 column values to
/// [`SectionedSettings::normalized`], which migrates them into the canonical
/// fields and re-derives the mirrors for column write-back. No other code may
/// read or mutate the legacy fields.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SectionedSettings {
    /// Master toggle synced with the composer pill highlight.
    pub enabled: bool,
    /// Legacy mirror of `parallel_concurrency`; only `normalized()` reads it.
    #[serde(default)]
    pub concurrency: u32,
    /// `true` runs hands-off; `false` pauses at Plan Approval.
    pub auto_run: bool,
    /// Reveals the role-routing model pickers when enabled.
    pub role_routing: bool,
    /// Legacy mirror of `planner`; only `normalized()` reads it.
    #[serde(default)]
    pub planner_model: String,
    /// Legacy mirror of `executor`; only `normalized()` reads it.
    #[serde(default)]
    pub executor_model: String,
    /// Legacy mirror of `reviewer`; only `normalized()` reads it.
    #[serde(default)]
    pub reviewer_model: String,
    /// Legacy mirror of `quota_fallback`; only `normalized()` reads it.
    #[serde(default)]
    pub fallback_model: String,
    /// Pipeline selected inside Orchestrator Mode.
    #[serde(default)]
    pub pipeline: OrchestratorPipeline,
    /// When on, blocking review findings loop back to an executor/fixer.
    #[serde(default)]
    pub auto_fix: bool,
    /// Max review/fix cycles, clamped to `1..=5`.
    #[serde(default = "default_max_fix_cycles")]
    pub max_fix_cycles: u32,
    /// Global safety switch: every agent in the pipeline runs read-only.
    #[serde(default)]
    pub read_only: bool,
    /// Parallel sections in flight at once, clamped to `1..=6`. A missing
    /// value deserializes to `0`; `normalized` then falls back to the
    /// SQLite-loaded legacy `concurrency` mirror instead of the default.
    #[serde(default)]
    pub parallel_concurrency: u32,
    /// Role model slugs; `None` = the active chat model (Default picker row).
    #[serde(default)]
    pub planner: Option<String>,
    #[serde(default)]
    pub executor: Option<String>,
    #[serde(default)]
    pub reviewer: Option<String>,
    /// Fixer used by Auto-fix and conflict resolution; `None` = active model.
    #[serde(default)]
    pub fixer: Option<String>,
    /// Quota-exhaustion failover model; `None` = the active chat model.
    #[serde(default)]
    pub quota_fallback: Option<String>,
}

impl Default for SectionedSettings {
    fn default() -> Self {
        Self {
            // Fresh installs start in Single Agent: defaulting to enabled
            // turned a plain API chat Send into a rejected orchestrator run.
            enabled: false,
            concurrency: DEFAULT_PARALLEL_CONCURRENCY,
            auto_run: true,
            role_routing: false,
            planner_model: String::new(),
            executor_model: String::new(),
            reviewer_model: String::new(),
            fallback_model: String::new(),
            pipeline: OrchestratorPipeline::Sectioned,
            auto_fix: false,
            max_fix_cycles: DEFAULT_MAX_FIX_CYCLES,
            read_only: false,
            parallel_concurrency: DEFAULT_PARALLEL_CONCURRENCY,
            planner: None,
            executor: None,
            reviewer: None,
            fixer: None,
            quota_fallback: None,
        }
    }
}

impl SectionedSettings {
    /// Clamp numeric controls and reconcile canonical and mirror fields.
    ///
    /// `parallel_concurrency` wins over legacy `concurrency`. Each role slug
    /// wins over its legacy string, except that a `None` slug promotes a
    /// non-blank legacy value (pre-V13 rows and payloads). Blank slugs trim
    /// to `None` and their mirrors to `""` (the active chat model).
    pub fn normalized(mut self) -> Self {
        let mut parallel = self.parallel_concurrency;
        if parallel == 0 {
            parallel = if self.concurrency == 0 {
                DEFAULT_PARALLEL_CONCURRENCY
            } else {
                self.concurrency
            };
        }
        self.parallel_concurrency = parallel.clamp(1, 6);
        self.concurrency = self.parallel_concurrency;
        self.max_fix_cycles = self.max_fix_cycles.clamp(1, 5);
        self.planner = reconcile_role(self.planner, &self.planner_model);
        self.planner_model = self.planner.clone().unwrap_or_default();
        self.executor = reconcile_role(self.executor, &self.executor_model);
        self.executor_model = self.executor.clone().unwrap_or_default();
        self.reviewer = reconcile_role(self.reviewer, &self.reviewer_model);
        self.reviewer_model = self.reviewer.clone().unwrap_or_default();
        self.fixer = clean_role(self.fixer);
        self.quota_fallback = reconcile_role(self.quota_fallback, &self.fallback_model);
        self.fallback_model = self.quota_fallback.clone().unwrap_or_default();
        self
    }
}

/// Format micro-USD as `$0.0000` (four decimals, truncating sub-$0.0001,
/// always `$`-prefixed). Single source shared by `mesa-core` pricing and
/// the `mesa-ui` usage views, which both already depend on `mesa-proto`.
pub fn format_usd(micro_usd: u64) -> String {
    let whole = micro_usd / 1_000_000;
    let frac = (micro_usd % 1_000_000) / 100;
    format!("${whole}.{frac:04}")
}

/// Fewest seats a Table Mode run may seat.
pub const TABLE_MIN_SEATS: usize = 2;

/// Most seats a Table Mode run may seat.
pub const TABLE_MAX_SEATS: usize = 5;

/// Display label for one seat index (`Seat A`, `Seat B`, …).
pub fn seat_label(seat_index: u32) -> String {
    let letter = u8::try_from(seat_index)
        .ok()
        .and_then(|value| value.checked_add(b'A'))
        .map(char::from)
        .unwrap_or('?');
    format!("Seat {letter}")
}

/// One model seated at the table (non-secret provider/model ids only).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TableSeatRef {
    pub provider_id: String,
    pub model_id: String,
}

/// Lifecycle of one table run.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TableRunStatus {
    #[default]
    Running,
    /// Round 2 cross-critique is in flight.
    CrossCritique,
    /// The Chair is synthesizing the final answer.
    Synthesizing,
    Completed,
    Failed,
    Cancelled,
}

impl TableRunStatus {
    /// Stable lowercase wire label used in SQLite.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::CrossCritique => "cross_critique",
            Self::Synthesizing => "synthesizing",
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
        }
    }

    /// Parse the lowercase label stored in SQLite.
    pub fn parse(raw: &str) -> Self {
        match raw {
            "cross_critique" => Self::CrossCritique,
            "synthesizing" => Self::Synthesizing,
            "completed" => Self::Completed,
            "failed" => Self::Failed,
            "cancelled" => Self::Cancelled,
            _ => Self::Running,
        }
    }
}

/// Lifecycle of one seat inside a table run.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TableSeatStatus {
    #[default]
    Pending,
    Running,
    Completed,
    Failed,
    Cancelled,
}

impl TableSeatStatus {
    /// Stable lowercase wire label used in SQLite.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Running => "running",
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
        }
    }

    /// Parse the lowercase label stored in SQLite.
    pub fn parse(raw: &str) -> Self {
        match raw {
            "running" => Self::Running,
            "completed" => Self::Completed,
            "failed" => Self::Failed,
            "cancelled" => Self::Cancelled,
            _ => Self::Pending,
        }
    }
}

/// One seat of a table run with its latest round answer.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TableSeatSummary {
    pub id: String,
    pub run_id: String,
    pub session_id: String,
    pub seat_index: u32,
    pub label: String,
    pub provider_id: String,
    pub model_id: String,
    /// Latest round that produced (or is producing) `content`: 1 or 2.
    pub round: u32,
    pub content: String,
    pub error: String,
    pub status: TableSeatStatus,
}

/// One Table Mode run with its seats and the Chair synthesis.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TableRunSummary {
    pub id: String,
    pub session_id: String,
    pub prompt: String,
    pub chair: TableSeatRef,
    /// Seats received the read-only workspace block and read-only tools.
    #[serde(default)]
    pub read_only_ctx: bool,
    /// Round 2 cross-critique ran after the blind Round 1 takes.
    #[serde(default)]
    pub cross_critique: bool,
    pub status: TableRunStatus,
    pub seats: Vec<TableSeatSummary>,
    /// Chair synthesis text; empty until the Chair finishes.
    #[serde(default)]
    pub synthesis: String,
    pub created_at_ms: u64,
}

/// Start payload for one Table Mode run (`2..=5` seats plus a Chair).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TableStart {
    pub seats: Vec<TableSeatRef>,
    pub chair: TableSeatRef,
    pub prompt: String,
    /// Give every seat the read-only workspace block and read-only tools.
    pub read_only_ctx: bool,
    /// Run the anonymized Round 2 cross-critique before synthesis.
    pub cross_critique: bool,
}

impl TableStart {
    /// Validate seat count (`2..=5`) and references before any spawn.
    pub fn validate(&self) -> Result<(), &'static str> {
        if !(TABLE_MIN_SEATS..=TABLE_MAX_SEATS).contains(&self.seats.len()) {
            return Err("Table Mode needs 2 to 5 seats");
        }
        if self
            .seats
            .iter()
            .any(|seat| seat.provider_id.trim().is_empty() || !is_chat_provider(&seat.provider_id))
        {
            return Err("Every seat needs a ready model");
        }
        if self.chair.provider_id.trim().is_empty() || !is_chat_provider(&self.chair.provider_id) {
            return Err("Pick a Chair model");
        }
        if self.prompt.trim().is_empty() {
            return Err("Table prompt is empty");
        }
        Ok(())
    }
}

/// One live streaming chunk for a seat (or the Chair) of a table run.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TableSeatDelta {
    pub run_id: String,
    pub seat_id: String,
    pub seat_index: u32,
    pub label: String,
    /// Round being streamed: 1 or 2 for seats, 3 for the Chair synthesis.
    pub round: u32,
    #[serde(default)]
    pub text_delta: String,
    #[serde(default)]
    pub thinking_delta: String,
}

/// Terminal Chair synthesis for a table run.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TableSynthesis {
    pub run_id: String,
    pub session_id: String,
    pub content: String,
    pub chair_provider_id: String,
    pub chair_model_id: String,
}

/// Where a finished table synthesis is handed off to.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TableHandoffTarget {
    /// Continue the synthesis in the active chat session.
    #[default]
    Chat,
    /// Implement the recommendation as an Orchestrator Mode run.
    Orchestrator,
}

impl TableHandoffTarget {
    /// Stable lowercase wire label.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Chat => "chat",
            Self::Orchestrator => "orchestrator",
        }
    }

    /// Parse the lowercase label, defaulting to `Chat`.
    pub fn parse(raw: &str) -> Self {
        match raw {
            "orchestrator" => Self::Orchestrator,
            _ => Self::Chat,
        }
    }
}

/// One-tap handoff of a finished synthesis to Chat or Orchestrator Mode.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TableHandoff {
    pub run_id: String,
    pub target: TableHandoffTarget,
}

/// One repository row in the GitHub browser; never carries a token.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitHubRepo {
    pub full_name: String,
    pub private: bool,
    pub default_branch: String,
    pub clone_url: String,
    pub html_url: String,
}

/// Short-lived GitHub device-flow prompt shown to the user (not a token).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitHubDeviceFlow {
    pub user_code: String,
    pub verification_url: String,
}

/// One row of a project file listing (Files tab). `path` is project-relative
/// with `/` separators; `badge` is empty for a clean file, `M` for modified
/// and `??` for untracked (from the guest `git status --porcelain`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileEntry {
    pub name: String,
    pub path: String,
    pub is_dir: bool,
    pub size_bytes: u64,
    pub badge: String,
}

/// One directory listing of a project; `truncated` when the 2000-entry cap hit.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FilesListing {
    pub project_id: String,
    /// Project-relative directory that was listed (`""` for the root).
    pub rel: String,
    pub entries: Vec<FileEntry>,
    pub truncated: bool,
}

/// Content of one project file for the code viewer. Files over 1 MiB or not
/// valid UTF-8 text come back with `binary: true` and empty `content`;
/// `mtime_ns` is the on-disk modification time the Quick Edit stale-write
/// guard compares against. `content_sha256` is the hex SHA-256 of the exact
/// file bytes read (empty for too-large files, which are never editable):
/// Android filesystems can stamp two writes inside one coarse timestamp
/// tick with the same `mtime_ns`, so the Quick Edit guard compares this
/// fingerprint (plus `size_bytes`) as well, never `mtime_ns` alone.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileContent {
    pub project_id: String,
    pub rel: String,
    pub content: String,
    pub size_bytes: u64,
    pub mtime_ns: u64,
    #[serde(default)]
    pub content_sha256: String,
    pub binary: bool,
}

/// Validate and normalize a local-preview URL.
///
/// Only `http://localhost:<port>/...` and `http://127.0.0.1:<port>/...` pass:
/// the preview WebView may load cleartext solely for those loopback hosts
/// (see `preview_network_security.xml`), so anything else — a scheme other
/// than http, credentials, a missing or out-of-range port, whitespace or a
/// non-loopback host — is rejected. The scheme and host are lowercased and a
/// bare authority gains the `/` path.
pub fn normalize_preview_url(input: &str) -> Option<String> {
    let raw = input.trim();
    if raw.is_empty() || raw.chars().any(|ch| ch.is_whitespace() || ch.is_control()) {
        return None;
    }
    let (scheme, rest) = raw.split_once("://")?;
    if !scheme.eq_ignore_ascii_case("http") {
        return None;
    }
    let authority_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let (authority, tail) = rest.split_at(authority_end);
    if authority.contains('@') {
        return None;
    }
    let (host, port_text) = authority.split_once(':')?;
    if !host.eq_ignore_ascii_case("localhost") && host != "127.0.0.1" {
        return None;
    }
    if port_text.is_empty() || !port_text.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let port: u32 = port_text.parse().ok()?;
    if port == 0 || port > 65535 {
        return None;
    }
    let host = host.to_ascii_lowercase();
    let path = if tail.is_empty() {
        "/".to_owned()
    } else if tail.starts_with('/') {
        tail.to_owned()
    } else {
        format!("/{tail}")
    };
    Some(format!("http://{host}:{port}{path}"))
}

#[cfg(test)]
mod tests {
    use super::{append_transcript, format_usd, normalize_voice_engine};

    #[test]
    fn usd_format_uses_four_decimals() {
        assert_eq!(format_usd(0), "$0.0000");
        assert_eq!(format_usd(4_200), "$0.0042");
        assert_eq!(format_usd(1_234_567), "$1.2345");
        assert_eq!(format_usd(1_000_000), "$1.0000");
        assert_eq!(format_usd(999), "$0.0009");
    }

    #[test]
    fn append_transcript_handles_empty_and_blank_text() {
        assert_eq!(append_transcript("", "hello"), "hello");
        assert_eq!(append_transcript("", "  hello  "), "hello");
        assert_eq!(append_transcript("draft", ""), "draft");
        assert_eq!(append_transcript("draft", "   "), "draft");
        assert_eq!(append_transcript("", ""), "");
    }

    #[test]
    fn append_transcript_inserts_exactly_one_space_when_needed() {
        assert_eq!(append_transcript("hello", "world"), "hello world");
        assert_eq!(append_transcript("hello ", "world"), "hello world");
        assert_eq!(append_transcript("hello  ", "world"), "hello  world");
        assert_eq!(append_transcript("hello\n", "world"), "hello\nworld");
        // Existing text is never cleared or rewritten.
        assert_eq!(append_transcript("keep  me", "and me"), "keep  me and me");
    }

    #[test]
    fn append_transcript_preserves_kurdish_and_arabic_text() {
        // Kurdish Sorani (Arabic script) and Arabic survive verbatim.
        assert_eq!(append_transcript("", "سڵاو"), "سڵاو");
        assert_eq!(append_transcript("سڵاو", "چۆنیت"), "سڵاو چۆنیت");
        assert_eq!(append_transcript("مرحبا ", "بالعالم"), "مرحبا بالعالم");
        assert_eq!(append_transcript("hello", "سڵاو چۆنیت"), "hello سڵاو چۆنیت");
    }

    #[test]
    fn local_gguf_is_a_known_keyless_provider() {
        assert!(super::is_known_provider(super::LOCAL_GGUF_PROVIDER_ID));
        assert!(super::is_chat_provider(super::LOCAL_GGUF_PROVIDER_ID));
        assert!(!super::provider_needs_api_key(
            super::LOCAL_GGUF_PROVIDER_ID
        ));
        assert!(!super::provider_needs_api_key("custom"));
        assert!(super::provider_needs_api_key("anthropic"));
        assert_eq!(super::LOCAL_LLM_PORT, 9931);
        assert_eq!(super::LOCAL_LLM_BASE_URL, "http://127.0.0.1:9931/v1");
    }

    #[test]
    fn local_model_presets_build_resolve_main_urls() {
        for preset in super::LOCAL_MODEL_PRESETS {
            let url = preset.url();
            assert!(url.starts_with("https://huggingface.co/"), "{url}");
            assert!(url.contains("/resolve/main/"), "{url}");
            assert!(url.ends_with(".gguf"), "{url}");
            assert!(preset.approx_size_mb > 0, "{}", preset.id);
        }
    }

    #[test]
    fn normalize_voice_engine_defaults_to_speech() {
        assert_eq!(normalize_voice_engine(""), "speech");
        assert_eq!(normalize_voice_engine("speech"), "speech");
        assert_eq!(normalize_voice_engine("bogus"), "speech");
        assert_eq!(normalize_voice_engine("whisper"), "whisper");
        assert_eq!(normalize_voice_engine(" Whisper "), "whisper");
    }
}

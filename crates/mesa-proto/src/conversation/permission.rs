//! Permission prompts, provider ids and secret ids.

use serde::{Deserialize, Serialize};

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
    // Keyless picks: `custom` may point at any endpoint, the local GGUF server
    // is loopback-only, and the CLI harnesses authenticate inside their own
    // signed-in CLI.
    provider_id != "custom"
        && provider_id != LOCAL_GGUF_PROVIDER_ID
        && !is_harness_provider(provider_id)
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

/// Isolated Assistant HTTP vault slots (never collide with CLI `deepseek`).
pub const ASSISTANT_HTTP_SECRET_IDS: [&str; 2] =
    ["assistant_http_deepseek", "assistant_http_openrouter"];

/// Whether `id` is an isolated Assistant HTTP credential slot.
pub fn is_assistant_http_secret_id(id: &str) -> bool {
    ASSISTANT_HTTP_SECRET_IDS.contains(&id)
}

/// Whether `id` may be loaded into the daemon's in-memory vault at all.
pub fn is_vault_id(id: &str) -> bool {
    is_known_provider(id)
        || is_known_secret_id(id)
        || is_mcp_secret_id(id)
        || is_assistant_http_secret_id(id)
}

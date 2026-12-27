//! Providers, MCP servers, skills, dev tools and backups.

use serde::{Deserialize, Serialize};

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
    /// `(id, name)` of the models that the service names itself.
    pub model_names: Vec<(String, String)>,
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

/// Stable id of the first-party Shizuku Android bridge row.
pub const PILOT_SERVER_ID: &str = "builtin-mesa-pilot";

/// Stable id of the first-party Kling AI WebView bridge row.
pub const KLING_SERVER_ID: &str = "builtin-mesa-kling";

/// Stable id of the first-party Reddit WebView research bridge row.
pub const REDDIT_SERVER_ID: &str = "builtin-mesa-reddit";

/// Stable id of the first-party X (Twitter) WebView research bridge row.
pub const X_SERVER_ID: &str = "builtin-mesa-x";

/// Stable id of the first-party YouTube WebView research bridge row.
pub const YOUTUBE_SERVER_ID: &str = "builtin-mesa-youtube";

/// Stable id of the first-party Orchestrator V3 (`mesa-agents`) delegation bridge row.
pub const AGENTS_SERVER_ID: &str = "builtin-mesa-agents";

impl McpServerConfig {
    /// Whether this row is the first-party `mesa-pilot` server.
    pub fn is_pilot(&self) -> bool {
        self.id == PILOT_SERVER_ID
    }

    /// Whether this row is the first-party `mesa-kling` server.
    pub fn is_kling(&self) -> bool {
        self.id == KLING_SERVER_ID
    }

    /// Whether this row is the first-party `mesa-reddit` server.
    pub fn is_reddit(&self) -> bool {
        self.id == REDDIT_SERVER_ID
    }

    /// Whether this row is the first-party `mesa-x` server.
    pub fn is_x(&self) -> bool {
        self.id == X_SERVER_ID
    }

    /// Whether this row is the first-party `mesa-youtube` server.
    pub fn is_youtube(&self) -> bool {
        self.id == YOUTUBE_SERVER_ID
    }

    /// Whether this row is one of the WebView-backed research MCPs (`reddit`, `x`, `youtube`).
    pub fn is_web_research(&self) -> bool {
        self.is_reddit() || self.is_x() || self.is_youtube()
    }

    /// Whether this row is the first-party Orchestrator V3 `mesa-agents` server.
    pub fn is_agents(&self) -> bool {
        self.id == AGENTS_SERVER_ID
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

/// Non-secret status of the built-in Kling WebView session and consumer quota.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct KlingStatus {
    /// Whether an authenticated consumer session was observed in `KlingSheet`.
    pub signed_in: bool,
    /// Whether official Kling OAuth 2.1 MCP access is connected (`https://kling.ai/mcp`).
    #[serde(default)]
    pub oauth_connected: bool,
    /// True when Kling asked for login or a human verification check.
    pub needs_attention: bool,
    /// Consumer subscription label when observed (e.g. `"Pro"`, `"Standard"`).
    pub plan: String,
    /// Remaining credits when observed, else `None`.
    pub credits_remaining: Option<i64>,
    /// Short quota breakdown (monthly/daily bonus/reset), when observed.
    pub quota_summary: String,
    /// Non-secret display handle for the signed-in account, when observed.
    pub account_label: String,
    /// Short diagnostic status text for the MCP row.
    pub detail: String,
    /// Number of distinct sanitized Kling API routes captured during diagnostics.
    pub captured_routes: u32,
    /// Epoch ms of the most recent status update (`0` before first check).
    pub updated_at_ms: u64,
}

impl KlingStatus {
    /// Compact badge label for the MCP Servers sheet.
    pub fn badge(&self) -> String {
        if self.needs_attention {
            "Needs sign-in".to_owned()
        } else if self.oauth_connected {
            match self.credits_remaining {
                Some(credits) => format!("{credits} cr"),
                None => "MCP connected".to_owned(),
            }
        } else if self.signed_in {
            match self.credits_remaining {
                Some(credits) => format!("{credits} cr"),
                None => "Web signed in".to_owned(),
            }
        } else {
            "Not connected".to_owned()
        }
    }
}

/// Non-secret session status of one isolated WebView research MCP (`reddit`, `x`, `youtube`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WebAccountStatus {
    /// Site key (`"reddit"` | `"x"` | `"youtube"`).
    pub site: String,
    /// Whether an authenticated user session was observed in the site's WebView.
    pub signed_in: bool,
    /// True when the site requested login or a human verification check.
    pub needs_attention: bool,
    /// Non-secret display handle (`u/user`, `@handle`, channel), when signed in.
    pub account_label: String,
    /// Short diagnostic status text for the MCP row.
    pub detail: String,
    /// Epoch ms of the most recent status update (`0` before first check).
    pub updated_at_ms: u64,
}

impl WebAccountStatus {
    /// Compact badge label for the MCP Servers sheet.
    pub fn badge(&self) -> String {
        if self.needs_attention {
            "Needs sign-in".to_owned()
        } else if self.signed_in {
            if self.account_label.is_empty() {
                "Signed in".to_owned()
            } else {
                self.account_label.clone()
            }
        } else if self.site == "youtube" {
            "Guest ready".to_owned()
        } else {
            "Not signed in".to_owned()
        }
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
pub const SKILL_CATEGORIES: [&str; 7] = [
    "All",
    "3D",
    "UI & Motion",
    "Rust",
    "Android",
    "Debugging",
    "Artifacts",
];

/// Non-secret status of one guest developer tool inside Ubuntu vroot.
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

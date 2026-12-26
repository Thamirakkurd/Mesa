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

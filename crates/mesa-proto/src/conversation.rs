//! Phase 1 conversation types shared by the WebView client and the daemon.
//!
//! These are plain serde data carried on the control lane. A provider API key
//! value is never part of any snapshot: [`ProviderInfo`] reports only the
//! non-secret `has_api_key` status flag.

use serde::{Deserialize, Serialize};

use crate::frames::ProcHealth;

/// Stable identifiers for the built-in providers.
pub const PROVIDER_IDS: [&str; 4] = ["anthropic", "openai", "gemini", "custom"];

/// Whether `id` is one of the built-in provider identifiers.
pub fn is_known_provider(id: &str) -> bool {
    PROVIDER_IDS.contains(&id)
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

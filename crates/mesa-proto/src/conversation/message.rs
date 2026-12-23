//! Chat messages, sessions and projects.

use serde::{Deserialize, Serialize};

use super::{ThinkingLevel, ThinkingStep, ToolCallDelta};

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
    /// Per-step thinking segments interleaved with [`Self::tool_trace`],
    /// decoded from `messages.tool_trace`. Empty for legacy or toolless turns.
    #[serde(default)]
    pub thinking_steps: Vec<ThinkingStep>,
    /// Byte offsets into `content` where the calls of `tool_trace` began, so that they
    /// stand between the same words when the chat is opened again. Empty: not known.
    #[serde(default)]
    pub tool_places: Vec<u32>,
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

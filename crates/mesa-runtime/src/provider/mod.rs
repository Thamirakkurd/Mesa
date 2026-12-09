//! Provider adapters and the transport-agnostic streaming contract.
//!
//! Adapters describe an HTTP request as plain data and return a parser for its
//! SSE events. An HTTP client plugs in later behind [`ChunkSource`], so no
//! sockets or TLS stack are needed to exercise the parsers and cancellation.

mod anthropic;
mod catalog;
mod gateway;
mod gemini;
mod openai;
mod pump;
mod sse;

pub use anthropic::{AnthropicAdapter, AnthropicParser};
pub use catalog::{catalog_models, OPENCODE_ANTHROPIC_MODELS, OPENCODE_OPENAI_MODELS};
pub use gateway::{
    apply_gateway_headers, is_opencode_host, opencode_base, opencode_route, opencode_session_uuid,
    resolve_adapter, Route,
};
pub use gemini::{GeminiAdapter, GeminiParser};
pub use openai::{OpenAiCompatibleAdapter, OpenAiParser};
pub use pump::{pump_sse, ChunkSource, PumpOutcome};
pub use sse::{SseDecoder, SseEvent};

use mesa_core::{MessageRole, ThinkingLevel};
use serde_json::Value;

/// One decoded, coalescing-friendly event from a provider stream.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StreamEvent {
    Text(String),
    Thinking(String),
    Usage {
        input_tokens: Option<u32>,
        output_tokens: Option<u32>,
    },
    Done,
    Error(String),
}

/// Turns an SSE event into zero or more stream events.
pub trait StreamParser: Send {
    fn on_event(&mut self, ev: &SseEvent) -> Vec<StreamEvent>;
}

/// One conversation turn sent to a provider.
#[derive(Clone, PartialEq, Eq)]
pub struct ChatTurn {
    pub role: MessageRole,
    pub content: String,
}

impl ChatTurn {
    pub fn new(role: MessageRole, content: impl Into<String>) -> Self {
        Self {
            role,
            content: content.into(),
        }
    }
}

/// Everything needed to build one provider request.
///
/// Deliberately has no `Debug` implementation: `api_key` must never appear in
/// a log line, and neither must the headers derived from it.
#[derive(Clone, PartialEq, Eq)]
pub struct GenerationRequest {
    pub provider_id: String,
    pub base_url: String,
    pub api_key: String,
    pub model: String,
    pub thinking: ThinkingLevel,
    pub turns: Vec<ChatTurn>,
    /// Stable SQLite session id, used to derive the OpenCode gateway header.
    pub session_id: String,
    /// Extra non-secret request headers (gateway session, ...).
    pub extra_headers: Vec<(String, String)>,
}

/// A fully described request, ready for a later HTTP layer to execute.
#[derive(Clone, PartialEq)]
pub struct HttpRequestSpec {
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub body: Value,
}

/// Failures that can be detected before any bytes go on the wire.
#[derive(Debug, thiserror::Error)]
pub enum ProviderError {
    #[error("unknown provider: {0}")]
    UnknownProvider(String),
    #[error("provider configuration error: {0}")]
    Config(String),
}

/// Builds requests and the matching SSE parser for one provider API.
pub trait ProviderAdapter: Send + Sync {
    fn build_request(&self, req: &GenerationRequest) -> Result<HttpRequestSpec, ProviderError>;
    fn parser(&self) -> Box<dyn StreamParser>;
}

/// Select an adapter by the stable provider id carried in SQLite and on wire.
pub fn adapter_for(provider_id: &str) -> Option<Box<dyn ProviderAdapter>> {
    match provider_id {
        "anthropic" => Some(Box::new(AnthropicAdapter)),
        "openai" | "custom" => Some(Box::new(OpenAiCompatibleAdapter)),
        "gemini" => Some(Box::new(GeminiAdapter)),
        _ => None,
    }
}

/// Drop blank turns, fold adjacent same-role turns and discard leading
/// assistant turns so a replay can never prompt a model with its own answer.
pub fn normalize_turns(turns: Vec<ChatTurn>) -> Vec<ChatTurn> {
    let mut merged: Vec<ChatTurn> = Vec::new();
    for turn in turns {
        if turn.content.trim().is_empty() {
            continue;
        }
        if let Some(last) = merged.last_mut() {
            if last.role == turn.role {
                last.content.push_str("\n\n");
                last.content.push_str(&turn.content);
                continue;
            }
        }
        merged.push(turn);
    }
    let first_real = merged
        .iter()
        .position(|turn| turn.role != MessageRole::Assistant)
        .unwrap_or(merged.len());
    merged.drain(..first_real);
    merged
}

/// Join a provider base URL with a path suffix, tolerating stray slashes.
pub fn join_url(base: &str, suffix: &str) -> String {
    format!(
        "{}/{}",
        base.trim_end_matches('/'),
        suffix.trim_start_matches('/')
    )
}

/// Reject a request that lacks the two fields every provider needs.
pub(crate) fn validate_request(req: &GenerationRequest) -> Result<(), ProviderError> {
    if req.base_url.trim().is_empty() {
        return Err(ProviderError::Config("Base URL is not set".to_owned()));
    }
    if req.model.trim().is_empty() {
        return Err(ProviderError::Config("No model selected".to_owned()));
    }
    Ok(())
}

/// Read an optional non-negative JSON token count.
pub(crate) fn token_u32(value: &Value, key: &str) -> Option<u32> {
    value
        .get(key)
        .and_then(Value::as_u64)
        .and_then(|n| u32::try_from(n).ok())
}

/// Best-effort extraction of a provider's error text from a JSON body.
///
/// Covers the common `{"error":{"message":...}}`, typed Anthropic/OpenAI
/// errors and Gemini's top-level `{"message":...}` shape.
pub fn extract_error_message(body: &str) -> Option<String> {
    let value: Value = serde_json::from_str(body).ok()?;
    if let Some(error) = value.get("error") {
        let message = error
            .get("message")
            .and_then(Value::as_str)
            .or_else(|| error.as_str());
        let kind = error
            .get("type")
            .and_then(Value::as_str)
            .or_else(|| error.get("code").and_then(Value::as_str));
        match (kind, message) {
            (Some(kind), Some(message)) => return Some(format!("{kind}: {message}")),
            (_, Some(message)) => return Some(message.to_owned()),
            (Some(kind), None) => return Some(kind.to_owned()),
            _ => {}
        }
    }
    value
        .get("message")
        .and_then(Value::as_str)
        .map(str::to_owned)
}

#[cfg(test)]
mod tests {
    use super::{
        adapter_for, extract_error_message, join_url, normalize_turns, validate_request, ChatTurn,
        GenerationRequest, ProviderError,
    };
    use mesa_core::{MessageRole, ThinkingLevel};

    fn turn(role: MessageRole, content: &str) -> ChatTurn {
        ChatTurn::new(role, content)
    }

    fn request() -> GenerationRequest {
        GenerationRequest {
            provider_id: "anthropic".to_owned(),
            base_url: "https://api.example.test".to_owned(),
            api_key: "secret".to_owned(),
            model: "model-1".to_owned(),
            thinking: ThinkingLevel::Off,
            turns: Vec::new(),
            session_id: "session-1".to_owned(),
            extra_headers: Vec::new(),
        }
    }

    #[test]
    fn selects_adapters_by_provider_id() {
        assert!(adapter_for("anthropic").is_some());
        assert!(adapter_for("openai").is_some());
        assert!(adapter_for("custom").is_some());
        assert!(adapter_for("gemini").is_some());
        assert!(adapter_for("other").is_none());
    }

    #[test]
    fn normalizes_turns() {
        let out = normalize_turns(vec![
            turn(MessageRole::Assistant, "drop me"),
            turn(MessageRole::User, "hello"),
            turn(MessageRole::User, "world"),
            turn(MessageRole::Assistant, ""),
            turn(MessageRole::Assistant, "first"),
            turn(MessageRole::Assistant, "second"),
            turn(MessageRole::System, "sys"),
        ]);
        assert_eq!(out.len(), 3);
        assert_eq!(out[0].content, "hello\n\nworld");
        assert_eq!(out[1].content, "first\n\nsecond");
        assert_eq!(out[2].role, MessageRole::System);
    }

    #[test]
    fn joins_url_slashes() {
        assert_eq!(
            join_url("https://api.example.test/", "/v1/messages"),
            "https://api.example.test/v1/messages"
        );
        assert_eq!(
            join_url("https://api.example.test/v1", "chat/completions"),
            "https://api.example.test/v1/chat/completions"
        );
    }

    #[test]
    fn reports_missing_base_url_and_model() {
        let mut req = request();
        req.base_url.clear();
        assert!(matches!(
            validate_request(&req),
            Err(ProviderError::Config(m)) if m == "Base URL is not set"
        ));
        req.base_url = "https://api.example.test".to_owned();
        req.model.clear();
        assert!(matches!(
            validate_request(&req),
            Err(ProviderError::Config(m)) if m == "No model selected"
        ));
    }

    #[test]
    fn extracts_nested_and_plain_error_text() {
        assert_eq!(
            extract_error_message(r#"{"error":{"message":"bad request"}}"#).as_deref(),
            Some("bad request")
        );
        assert_eq!(
            extract_error_message(r#"{"error":"plain failure"}"#).as_deref(),
            Some("plain failure")
        );
        assert_eq!(extract_error_message("not json"), None);
        assert_eq!(
            extract_error_message(r#"{"error":{"type":"invalid_request","message":"bad model"}}"#)
                .as_deref(),
            Some("invalid_request: bad model")
        );
        assert_eq!(
            extract_error_message(r#"{"message":"top level"}"#).as_deref(),
            Some("top level")
        );
    }
}

//! Anthropic Messages API adapter and its SSE event parser.

use mesa_core::{MessageRole, ThinkingLevel};
use serde_json::{json, Value};

use super::{
    extract_error_message, join_url, multimodal_parts, token_u32, validate_request, ChatTurn,
    GenerationRequest, HttpRequestSpec, ProviderAdapter, ProviderError, SseEvent, StreamEvent,
    StreamParser,
};

const BUDGET_LOW: u32 = 2048;
const BUDGET_MEDIUM: u32 = 8192;
const BUDGET_HIGH: u32 = 24576;
const BUDGET_XHIGH: u32 = 49152;
const HEADROOM: u32 = 8192;

/// Adapter for `POST /v1/messages`.
#[derive(Debug, Clone, Copy, Default)]
pub struct AnthropicAdapter;

/// Interprets Anthropic's typed SSE events.
#[derive(Debug, Clone, Copy, Default)]
pub struct AnthropicParser;

fn thinking_budget(level: ThinkingLevel) -> Option<u32> {
    match level {
        ThinkingLevel::Off => None,
        ThinkingLevel::Low => Some(BUDGET_LOW),
        ThinkingLevel::Medium => Some(BUDGET_MEDIUM),
        ThinkingLevel::High => Some(BUDGET_HIGH),
        ThinkingLevel::XHigh => Some(BUDGET_XHIGH),
    }
}

fn max_tokens(level: ThinkingLevel) -> u32 {
    thinking_budget(level).map_or(HEADROOM, |budget| budget + HEADROOM)
}

fn collect_turns(turns: &[ChatTurn], request: &GenerationRequest) -> (String, Vec<Value>) {
    let parts = multimodal_parts(&request.provider_id, &request.model, &request.attachments);
    let mut system = String::new();
    let mut messages = Vec::new();
    let last_user = turns
        .iter()
        .rposition(|turn| turn.role == MessageRole::User);
    for (index, turn) in turns.iter().enumerate() {
        if turn.role == MessageRole::System {
            if !system.is_empty() {
                system.push_str("\n\n");
            }
            system.push_str(&turn.content);
            continue;
        }
        let is_last_user = Some(index) == last_user;
        let text = if is_last_user && !parts.note.is_empty() {
            format!("{}\n\n{}", turn.content, parts.note)
        } else {
            turn.content.clone()
        };
        if is_last_user && parts.has_binary() {
            let mut content = vec![json!({ "type": "text", "text": text })];
            for (mime, data) in &parts.images {
                content.push(json!({
                    "type": "image",
                    "source": {
                        "type": "base64",
                        "media_type": mime,
                        "data": data,
                    }
                }));
            }
            messages.push(json!({ "role": turn.role.as_str(), "content": content }));
        } else {
            messages.push(json!({
                "role": turn.role.as_str(),
                "content": text,
            }));
        }
    }
    (system, messages)
}

impl ProviderAdapter for AnthropicAdapter {
    fn build_request(&self, req: &GenerationRequest) -> Result<HttpRequestSpec, ProviderError> {
        validate_request(req)?;
        let base = req.base_url.trim_end_matches('/');
        let url = if base.ends_with("/v1") {
            join_url(base, "messages")
        } else {
            join_url(base, "v1/messages")
        };
        let (system, messages) = collect_turns(&req.turns, req);
        let mut body = json!({
            "model": req.model,
            "max_tokens": max_tokens(req.thinking),
            "stream": true,
            "messages": messages,
        });
        if !system.is_empty() {
            body["system"] = json!(system);
        }
        if let Some(budget) = thinking_budget(req.thinking) {
            body["thinking"] = json!({ "type": "enabled", "budget_tokens": budget });
        }
        Ok(HttpRequestSpec {
            url,
            headers: vec![
                ("x-api-key".to_owned(), req.api_key.clone()),
                ("anthropic-version".to_owned(), "2023-06-01".to_owned()),
                ("content-type".to_owned(), "application/json".to_owned()),
            ],
            body,
        })
    }

    fn parser(&self) -> Box<dyn StreamParser> {
        Box::new(AnthropicParser)
    }
}

fn usage(input: Option<u32>, output: Option<u32>) -> Option<StreamEvent> {
    if input.is_none() && output.is_none() {
        return None;
    }
    Some(StreamEvent::Usage {
        input_tokens: input,
        output_tokens: output,
    })
}

impl AnthropicParser {
    fn delta(&self, value: &Value) -> Vec<StreamEvent> {
        let delta = &value["delta"];
        let Some(kind) = delta.get("type").and_then(Value::as_str) else {
            return Vec::new();
        };
        match kind {
            "text_delta" => delta
                .get("text")
                .and_then(Value::as_str)
                .map(|text| StreamEvent::Text(text.to_owned()))
                .into_iter()
                .collect(),
            "thinking_delta" => delta
                .get("thinking")
                .and_then(Value::as_str)
                .map(|text| StreamEvent::Thinking(text.to_owned()))
                .into_iter()
                .collect(),
            // `signature_delta` carries an opaque signature, not display text.
            _ => Vec::new(),
        }
    }
}

impl StreamParser for AnthropicParser {
    fn on_event(&mut self, ev: &SseEvent) -> Vec<StreamEvent> {
        let Ok(value) = serde_json::from_str::<Value>(&ev.data) else {
            return Vec::new();
        };
        let kind = value
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or(&ev.event);
        match kind {
            "message_start" => usage(
                token_u32(&value["message"]["usage"], "input_tokens"),
                token_u32(&value["message"]["usage"], "output_tokens"),
            )
            .into_iter()
            .collect(),
            "content_block_delta" => self.delta(&value),
            "message_delta" => usage(None, token_u32(&value["usage"], "output_tokens"))
                .into_iter()
                .collect(),
            "message_stop" => vec![StreamEvent::Done],
            "error" => vec![StreamEvent::Error(
                extract_error_message(&ev.data)
                    .unwrap_or_else(|| "Anthropic stream error".to_owned()),
            )],
            // `ping` and unknown event types carry no conversation payload.
            _ => Vec::new(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{AnthropicAdapter, AnthropicParser, BUDGET_HIGH, HEADROOM};
    use crate::provider::{
        ChatTurn, GenerationRequest, ProviderAdapter, SseEvent, StreamEvent, StreamParser,
    };
    use mesa_core::{MessageRole, ThinkingLevel};

    fn request(thinking: ThinkingLevel) -> GenerationRequest {
        GenerationRequest {
            provider_id: "anthropic".to_owned(),
            base_url: "https://api.anthropic.test".to_owned(),
            api_key: "sk-test".to_owned(),
            model: "claude-test".to_owned(),
            thinking,
            turns: vec![
                ChatTurn::new(MessageRole::User, "hello"),
                ChatTurn::new(MessageRole::Assistant, "hi"),
            ],
            session_id: "session-1".to_owned(),
            extra_headers: Vec::new(),
            attachments: Vec::new(),
        }
    }

    fn ev(name: &str, data: &str) -> SseEvent {
        SseEvent {
            event: name.to_owned(),
            data: data.to_owned(),
        }
    }

    #[test]
    fn builds_a_messages_request() {
        let req = request(ThinkingLevel::Off);
        let spec = AnthropicAdapter
            .build_request(&req)
            .expect("request builds");
        assert_eq!(spec.url, "https://api.anthropic.test/v1/messages");
        assert_eq!(spec.headers[0], ("x-api-key".to_owned(), req.api_key));
        assert_eq!(
            spec.headers[1],
            ("anthropic-version".to_owned(), "2023-06-01".to_owned())
        );
        assert_eq!(spec.body["model"], "claude-test");
        assert_eq!(spec.body["max_tokens"], HEADROOM);
        assert_eq!(spec.body["stream"], true);
        assert!(spec.body.get("thinking").is_none());
        assert!(spec.body.get("temperature").is_none());
        assert_eq!(spec.body["messages"][0]["role"], "user");
        assert_eq!(spec.body["messages"][1]["role"], "assistant");
    }

    #[test]
    fn folds_system_turns_and_avoids_double_v1() {
        let mut req = request(ThinkingLevel::High);
        req.base_url = "https://api.anthropic.test/v1/".to_owned();
        req.turns = vec![
            ChatTurn::new(MessageRole::System, "one"),
            ChatTurn::new(MessageRole::System, "two"),
            ChatTurn::new(MessageRole::User, "hi"),
        ];
        let spec = AnthropicAdapter
            .build_request(&req)
            .expect("request builds");
        assert_eq!(spec.url, "https://api.anthropic.test/v1/messages");
        assert_eq!(spec.body["system"], "one\n\ntwo");
        assert_eq!(spec.body["thinking"]["type"], "enabled");
        assert_eq!(spec.body["thinking"]["budget_tokens"], BUDGET_HIGH);
        assert_eq!(spec.body["max_tokens"], BUDGET_HIGH + HEADROOM);
        assert_eq!(spec.body["messages"].as_array().map(Vec::len), Some(1));
    }

    #[test]
    fn maps_every_thinking_budget() {
        for (level, budget, max) in [
            (ThinkingLevel::Low, 2048, 10240),
            (ThinkingLevel::Medium, 8192, 16384),
            (ThinkingLevel::High, 24576, 32768),
            (ThinkingLevel::XHigh, 49152, 57344),
        ] {
            let spec = AnthropicAdapter
                .build_request(&request(level))
                .expect("request builds");
            assert_eq!(spec.body["thinking"]["budget_tokens"], budget);
            assert_eq!(spec.body["max_tokens"], max);
        }
    }

    #[test]
    fn parses_text_thinking_usage_and_done() {
        let mut parser = AnthropicParser;
        let mut out = Vec::new();
        for (name, data) in [
            (
                "message_start",
                r#"{"type":"message_start","message":{"usage":{"input_tokens":12,"output_tokens":1}}}"#,
            ),
            (
                "content_block_delta",
                r#"{"type":"content_block_delta","delta":{"type":"text_delta","text":"Hello"}}"#,
            ),
            (
                "content_block_delta",
                r#"{"type":"content_block_delta","delta":{"type":"thinking_delta","thinking":"Plan"}}"#,
            ),
            (
                "content_block_delta",
                r#"{"type":"content_block_delta","delta":{"type":"signature_delta","signature":"x"}}"#,
            ),
            (
                "content_block_delta",
                r#"{"delta":{"type":"text_delta","text":"!"}}"#,
            ),
            (
                "message_delta",
                r#"{"type":"message_delta","usage":{"output_tokens":9}}"#,
            ),
            ("message_stop", r#"{"type":"message_stop"}"#),
        ] {
            out.extend(parser.on_event(&ev(name, data)));
        }
        assert_eq!(
            out,
            vec![
                StreamEvent::Usage {
                    input_tokens: Some(12),
                    output_tokens: Some(1),
                },
                StreamEvent::Text("Hello".to_owned()),
                StreamEvent::Thinking("Plan".to_owned()),
                StreamEvent::Text("!".to_owned()),
                StreamEvent::Usage {
                    input_tokens: None,
                    output_tokens: Some(9),
                },
                StreamEvent::Done,
            ]
        );
    }

    #[test]
    fn parses_error_and_ignores_ping_and_junk() {
        let mut parser = AnthropicParser;
        let ping = r#"{"type":"ping"}"#;
        assert!(parser.on_event(&ev("ping", ping)).is_empty());
        assert!(parser.on_event(&ev("message", "not json")).is_empty());
        assert_eq!(
            parser.on_event(&ev(
                "error",
                r#"{"type":"error","error":{"message":"rate limited"}}"#
            )),
            vec![StreamEvent::Error("rate limited".to_owned())]
        );
    }
}

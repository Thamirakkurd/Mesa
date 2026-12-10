//! OpenAI-compatible Chat Completions adapter and SSE parser.
//!
//! Covers OpenAI itself plus OpenRouter, DeepSeek, Groq and local servers: a
//! custom `base_url` is the only difference between those deployments.

use mesa_core::{MessageRole, ThinkingLevel};
use serde_json::{json, Value};

use super::{
    extract_error_message, join_url, multimodal_parts, token_u32, validate_request, ChatTurn,
    GenerationRequest, HttpRequestSpec, ProviderAdapter, ProviderError, SseEvent, StreamEvent,
    StreamParser,
};

/// Adapter for `POST /chat/completions` on any compatible endpoint.
#[derive(Debug, Clone, Copy, Default)]
pub struct OpenAiCompatibleAdapter;

/// Interprets Chat Completions SSE chunks.
#[derive(Debug, Clone, Copy, Default)]
pub struct OpenAiParser;

fn message_values(turns: &[ChatTurn], request: &GenerationRequest) -> Vec<Value> {
    let parts = multimodal_parts(&request.provider_id, &request.model, &request.attachments);
    let last = turns
        .iter()
        .rposition(|turn| turn.role == MessageRole::User)
        .unwrap_or(usize::MAX);
    turns
        .iter()
        .enumerate()
        .map(|(index, turn)| {
            let text = if index == last && !parts.note.is_empty() {
                format!("{}\n\n{}", turn.content, parts.note)
            } else {
                turn.content.clone()
            };
            if index == last && !parts.images.is_empty() {
                let mut content = vec![json!({ "type": "text", "text": text })];
                for (mime, data) in &parts.images {
                    content.push(json!({
                        "type": "image_url",
                        "image_url": { "url": format!("data:{mime};base64,{data}") },
                    }));
                }
                json!({ "role": turn.role.as_str(), "content": content })
            } else {
                json!({ "role": turn.role.as_str(), "content": text })
            }
        })
        .collect()
}

impl ProviderAdapter for OpenAiCompatibleAdapter {
    fn build_request(&self, req: &GenerationRequest) -> Result<HttpRequestSpec, ProviderError> {
        validate_request(req)?;
        let url = join_url(req.base_url.trim_end_matches('/'), "chat/completions");
        let mut headers = vec![("content-type".to_owned(), "application/json".to_owned())];
        if !req.api_key.is_empty() {
            let key = &req.api_key;
            headers.push(("authorization".to_owned(), format!("Bearer {key}")));
        }
        let mut body = json!({
            "model": req.model,
            "stream": true,
            "stream_options": { "include_usage": true },
            "messages": message_values(&req.turns, req),
        });
        if req.thinking != ThinkingLevel::Off {
            // OpenAI-compatible reasoning efforts top out at `high`; the
            // five-tier UI `xhigh` pill clamps down instead of sending a
            // value an upstream may reject with HTTP 400.
            let effort = if req.thinking == ThinkingLevel::XHigh {
                ThinkingLevel::High
            } else {
                req.thinking
            };
            body["reasoning_effort"] = json!(effort.as_str());
        }
        Ok(HttpRequestSpec { url, headers, body })
    }

    fn parser(&self) -> Box<dyn StreamParser> {
        Box::new(OpenAiParser)
    }
}

fn delta_events(value: &Value) -> Vec<StreamEvent> {
    let Some(delta) = value
        .get("choices")
        .and_then(Value::as_array)
        .and_then(|choices| choices.first())
        .and_then(|choice| choice.get("delta"))
    else {
        return Vec::new();
    };
    let mut out = Vec::new();
    if let Some(content) = delta.get("content").and_then(Value::as_str) {
        if !content.is_empty() {
            out.push(StreamEvent::Text(content.to_owned()));
        }
    }
    let reasoning = delta
        .get("reasoning_content")
        .and_then(Value::as_str)
        .or_else(|| delta.get("reasoning").and_then(Value::as_str));
    if let Some(text) = reasoning.filter(|text| !text.is_empty()) {
        out.push(StreamEvent::Thinking(text.to_owned()));
    }
    out
}

fn usage_event(value: &Value) -> Option<StreamEvent> {
    let usage = value.get("usage").filter(|usage| !usage.is_null())?;
    let input = token_u32(usage, "prompt_tokens");
    let output = token_u32(usage, "completion_tokens");
    if input.is_none() && output.is_none() {
        return None;
    }
    Some(StreamEvent::Usage {
        input_tokens: input,
        output_tokens: output,
    })
}

impl StreamParser for OpenAiParser {
    fn on_event(&mut self, ev: &SseEvent) -> Vec<StreamEvent> {
        if ev.data.trim() == "[DONE]" {
            return vec![StreamEvent::Done];
        }
        let Ok(value) = serde_json::from_str::<Value>(&ev.data) else {
            return Vec::new();
        };
        if value.get("error").is_some() {
            return vec![StreamEvent::Error(
                extract_error_message(&ev.data).unwrap_or_else(|| "OpenAI stream error".to_owned()),
            )];
        }
        let mut out = delta_events(&value);
        if let Some(usage) = usage_event(&value) {
            out.push(usage);
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::{OpenAiCompatibleAdapter, OpenAiParser};
    use crate::provider::{
        ChatTurn, GenerationRequest, ProviderAdapter, SseEvent, StreamEvent, StreamParser,
    };
    use mesa_core::{MessageRole, ThinkingLevel};

    fn request(thinking: ThinkingLevel) -> GenerationRequest {
        GenerationRequest {
            provider_id: "openai".to_owned(),
            base_url: "https://api.openai.test/v1/".to_owned(),
            api_key: "sk-test".to_owned(),
            model: "gpt-test".to_owned(),
            thinking,
            turns: vec![ChatTurn::new(MessageRole::User, "hello")],
            session_id: "session-1".to_owned(),
            extra_headers: Vec::new(),
            attachments: Vec::new(),
        }
    }

    fn ev(data: &str) -> SseEvent {
        SseEvent {
            event: "message".to_owned(),
            data: data.to_owned(),
        }
    }

    #[test]
    fn builds_request_without_a_key() {
        let mut req = request(ThinkingLevel::Off);
        req.api_key.clear();
        let spec = OpenAiCompatibleAdapter
            .build_request(&req)
            .expect("request builds");
        assert_eq!(spec.url, "https://api.openai.test/v1/chat/completions");
        assert_eq!(
            spec.headers[0],
            ("content-type".to_owned(), "application/json".to_owned())
        );
        assert_eq!(spec.headers.len(), 1);
        assert_eq!(spec.body["model"], "gpt-test");
        assert_eq!(spec.body["stream_options"]["include_usage"], true);
        assert_eq!(spec.body["messages"][0]["role"], "user");
        assert!(spec.body.get("reasoning_effort").is_none());
    }

    #[test]
    fn builds_request_with_key_and_reasoning() {
        let spec = OpenAiCompatibleAdapter
            .build_request(&request(ThinkingLevel::Medium))
            .expect("request builds");
        assert_eq!(
            spec.headers[1],
            ("authorization".to_owned(), "Bearer sk-test".to_owned())
        );
        assert_eq!(spec.body["reasoning_effort"], "medium");
        // XHigh clamps to the highest effort upstream models accept.
        let spec = OpenAiCompatibleAdapter
            .build_request(&request(ThinkingLevel::XHigh))
            .expect("request builds");
        assert_eq!(spec.body["reasoning_effort"], "high");
    }

    #[test]
    fn parses_text_reasoning_and_usage() {
        let mut parser = OpenAiParser;
        let data = r#"{"choices":[{"delta":{"content":"Hi","reasoning_content":"Plan"}}]}"#;
        assert_eq!(
            parser.on_event(&ev(data)),
            vec![
                StreamEvent::Text("Hi".to_owned()),
                StreamEvent::Thinking("Plan".to_owned()),
            ]
        );
        assert_eq!(
            parser.on_event(&ev(r#"{"choices":[{"delta":{"reasoning":"More"}}]}"#)),
            vec![StreamEvent::Thinking("More".to_owned())]
        );
        let data = r#"{"choices":[],"usage":{"prompt_tokens":7,"completion_tokens":9}}"#;
        assert_eq!(
            parser.on_event(&ev(data)),
            vec![StreamEvent::Usage {
                input_tokens: Some(7),
                output_tokens: Some(9),
            }]
        );
    }

    #[test]
    fn parses_done_error_and_junk() {
        let mut parser = OpenAiParser;
        assert_eq!(parser.on_event(&ev("[DONE]")), vec![StreamEvent::Done]);
        assert!(parser.on_event(&ev("not json")).is_empty());
        assert_eq!(
            parser.on_event(&ev(r#"{"error":{"message":"quota"}}"#)),
            vec![StreamEvent::Error("quota".to_owned())]
        );
        let empty = r#"{"choices":[{"delta":{"content":""}}]}"#;
        assert!(parser.on_event(&ev(empty)).is_empty());
    }
}

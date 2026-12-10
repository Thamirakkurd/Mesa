//! Google Gemini `streamGenerateContent` adapter and SSE parser.

use mesa_core::{MessageRole, ThinkingLevel};
use serde_json::{json, Value};

use crate::attachments::video::inline_payload_fits;

use super::{
    extract_error_message, join_url, multimodal_parts, token_u32, validate_request, ChatTurn,
    GenerationRequest, HttpRequestSpec, ProviderAdapter, ProviderError, SseEvent, StreamEvent,
    StreamParser,
};

const BUDGET_LOW: u32 = 1024;
const BUDGET_MEDIUM: u32 = 8192;
const BUDGET_HIGH: u32 = 24576;
/// Gemini Pro's documented ceiling is 32768 thinking tokens; anything
/// larger is rejected with HTTP 400, so XHigh clamps to that maximum.
/// Flash models top out at 24576 (the `BUDGET_HIGH` value) instead.
const BUDGET_XHIGH: u32 = 32768;
const BLOCKED: [&str; 4] = ["SAFETY", "RECITATION", "BLOCKLIST", "PROHIBITED_CONTENT"];

/// Adapter for `POST /v1beta/models/{model}:streamGenerateContent?alt=sse`.
#[derive(Debug, Clone, Copy, Default)]
pub struct GeminiAdapter;

/// Interprets Gemini's candidate parts, usage metadata and finish reasons.
#[derive(Debug, Clone, Copy, Default)]
pub struct GeminiParser;

fn is_flash_model(model: &str) -> bool {
    model.to_ascii_lowercase().contains("flash")
}

fn thinking_budget(level: ThinkingLevel, model: &str) -> Option<u32> {
    match level {
        ThinkingLevel::Off => None,
        ThinkingLevel::Low => Some(BUDGET_LOW),
        ThinkingLevel::Medium => Some(BUDGET_MEDIUM),
        ThinkingLevel::High => Some(BUDGET_HIGH),
        ThinkingLevel::XHigh => {
            // Flash models reject budgets above 24576 with HTTP 400.
            if is_flash_model(model) {
                Some(BUDGET_HIGH)
            } else {
                Some(BUDGET_XHIGH)
            }
        }
    }
}

fn contents(turns: &[ChatTurn], request: &GenerationRequest) -> (Vec<Value>, String) {
    let parts = multimodal_parts(&request.provider_id, &request.model, &request.attachments);
    let mut contents = Vec::new();
    let mut system = String::new();
    let last = turns
        .iter()
        .rposition(|turn| turn.role == MessageRole::User)
        .unwrap_or(usize::MAX);
    for (index, turn) in turns.iter().enumerate() {
        if turn.role == MessageRole::System {
            if !system.is_empty() {
                system.push_str("\n\n");
            }
            system.push_str(&turn.content);
            continue;
        }
        let role = if turn.role == MessageRole::User {
            "user"
        } else {
            "model"
        };
        let text = if index == last && !parts.note.is_empty() {
            format!("{}\n\n{}", turn.content, parts.note)
        } else {
            turn.content.clone()
        };
        let mut message_parts = vec![json!({ "text": text })];
        if index == last {
            for (mime, data) in &parts.images {
                message_parts.push(json!({
                    "inline_data": { "mime_type": mime, "data": data }
                }));
            }
            for (mime, data) in &parts.videos {
                // Defense in depth: never inline a base64 payload above the
                // provider's ceiling, even if an upstream caller changed.
                if !inline_payload_fits(data.len()) {
                    continue;
                }
                message_parts.push(json!({
                    "inline_data": { "mime_type": mime, "data": data }
                }));
            }
        }
        contents.push(json!({ "role": role, "parts": message_parts }));
    }
    (contents, system)
}

fn endpoint(base_url: &str, model: &str) -> String {
    let base = base_url.trim_end_matches('/');
    let versioned = if base.ends_with("/v1beta") {
        base.to_owned()
    } else {
        join_url(base, "v1beta")
    };
    let model = model.strip_prefix("models/").unwrap_or(model);
    format!("{versioned}/models/{model}:streamGenerateContent?alt=sse")
}

impl ProviderAdapter for GeminiAdapter {
    fn build_request(&self, req: &GenerationRequest) -> Result<HttpRequestSpec, ProviderError> {
        validate_request(req)?;
        let (turns, system) = contents(&req.turns, req);
        let mut body = json!({ "contents": turns });
        if !system.is_empty() {
            body["systemInstruction"] = json!({ "parts": [{ "text": system }] });
        }
        if let Some(budget) = thinking_budget(req.thinking, &req.model) {
            body["generationConfig"] = json!({
                "thinkingConfig": {
                    "thinkingBudget": budget,
                    "includeThoughts": true,
                },
            });
        }
        // The key is a header only; it must never appear in a URL or a log.
        let mut headers = Vec::new();
        if !req.api_key.is_empty() {
            headers.push(("x-goog-api-key".to_owned(), req.api_key.clone()));
        }
        Ok(HttpRequestSpec {
            url: endpoint(&req.base_url, &req.model),
            headers,
            body,
        })
    }

    fn parser(&self) -> Box<dyn StreamParser> {
        Box::new(GeminiParser)
    }
}

fn part_events(value: &Value) -> Vec<StreamEvent> {
    let Some(parts) = value
        .get("candidates")
        .and_then(Value::as_array)
        .and_then(|candidates| candidates.first())
        .and_then(|candidate| candidate.get("content"))
        .and_then(|content| content.get("parts"))
        .and_then(Value::as_array)
    else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for part in parts {
        let Some(text) = part.get("text").and_then(Value::as_str) else {
            continue;
        };
        let thought = part
            .get("thought")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let event = if thought {
            StreamEvent::Thinking(text.to_owned())
        } else {
            StreamEvent::Text(text.to_owned())
        };
        out.push(event);
    }
    out
}

fn usage_event(value: &Value) -> Option<StreamEvent> {
    let usage = value.get("usageMetadata")?;
    let input = token_u32(usage, "promptTokenCount");
    let candidates = token_u32(usage, "candidatesTokenCount");
    let thoughts = token_u32(usage, "thoughtsTokenCount");
    if input.is_none() && candidates.is_none() && thoughts.is_none() {
        return None;
    }
    Some(StreamEvent::Usage {
        input_tokens: input,
        output_tokens: Some(candidates.unwrap_or(0) + thoughts.unwrap_or(0)),
    })
}

fn blocked_reason(value: &Value) -> Option<&str> {
    value
        .get("candidates")
        .and_then(Value::as_array)
        .and_then(|candidates| candidates.first())
        .and_then(|candidate| candidate.get("finishReason"))
        .and_then(Value::as_str)
        .filter(|reason| BLOCKED.contains(reason))
}

impl StreamParser for GeminiParser {
    fn on_event(&mut self, ev: &SseEvent) -> Vec<StreamEvent> {
        let Ok(value) = serde_json::from_str::<Value>(&ev.data) else {
            return Vec::new();
        };
        if value.get("error").is_some() {
            return vec![StreamEvent::Error(
                extract_error_message(&ev.data).unwrap_or_else(|| "Gemini stream error".to_owned()),
            )];
        }
        let mut out = part_events(&value);
        if let Some(usage) = usage_event(&value) {
            out.push(usage);
        }
        if let Some(reason) = blocked_reason(&value) {
            out.push(StreamEvent::Error(format!("Response blocked: {reason}")));
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::{GeminiAdapter, GeminiParser, BUDGET_HIGH};
    use crate::provider::{
        ChatTurn, GenerationRequest, ProviderAdapter, SseEvent, StreamEvent, StreamParser,
    };
    use mesa_core::{MessageRole, ThinkingLevel};

    fn request(thinking: ThinkingLevel) -> GenerationRequest {
        GenerationRequest {
            provider_id: "gemini".to_owned(),
            base_url: "https://generativelanguage.googleapis.com/".to_owned(),
            api_key: "gemini-secret".to_owned(),
            model: "gemini-test".to_owned(),
            thinking,
            turns: vec![
                ChatTurn::new(MessageRole::System, "be brief"),
                ChatTurn::new(MessageRole::User, "hello"),
                ChatTurn::new(MessageRole::Assistant, "hi"),
            ],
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
    fn builds_request_with_system_and_user_roles() {
        let spec = GeminiAdapter
            .build_request(&request(ThinkingLevel::Off))
            .expect("request builds");
        assert_eq!(
            spec.url,
            "https://generativelanguage.googleapis.com/v1beta/models/gemini-test:streamGenerateContent?alt=sse"
        );
        assert_eq!(
            spec.headers,
            vec![("x-goog-api-key".to_owned(), "gemini-secret".to_owned())]
        );
        assert!(!spec.url.contains("gemini-secret"));
        assert_eq!(
            spec.body["systemInstruction"]["parts"][0]["text"],
            "be brief"
        );
        assert_eq!(spec.body["contents"][0]["role"], "user");
        assert_eq!(spec.body["contents"][1]["role"], "model");
        assert!(spec.body.get("generationConfig").is_none());
    }

    #[test]
    fn omits_api_key_header_when_key_is_empty() {
        let mut req = request(ThinkingLevel::Off);
        req.api_key.clear();
        let spec = GeminiAdapter.build_request(&req).expect("request builds");
        assert!(spec.headers.is_empty());
        assert!(!spec.url.contains("gemini-secret"));
    }

    #[test]
    fn avoids_duplicate_v1beta_and_strips_model_prefix() {
        let mut req = request(ThinkingLevel::High);
        req.base_url = "https://generativelanguage.googleapis.com/v1beta".to_owned();
        req.model = "models/gemini-2.5-pro".to_owned();
        let spec = GeminiAdapter.build_request(&req).expect("request builds");
        assert_eq!(
            spec.url,
            "https://generativelanguage.googleapis.com/v1beta/models/gemini-2.5-pro:streamGenerateContent?alt=sse"
        );
        assert_eq!(
            spec.body["generationConfig"]["thinkingConfig"]["thinkingBudget"],
            BUDGET_HIGH
        );
        assert_eq!(
            spec.body["generationConfig"]["thinkingConfig"]["includeThoughts"],
            true
        );
    }

    #[test]
    fn maps_all_thinking_budgets() {
        for (level, budget) in [
            (ThinkingLevel::Low, 1024),
            (ThinkingLevel::Medium, 8192),
            (ThinkingLevel::High, 24576),
            (ThinkingLevel::XHigh, 32768),
        ] {
            let spec = GeminiAdapter
                .build_request(&request(level))
                .expect("request builds");
            assert_eq!(
                spec.body["generationConfig"]["thinkingConfig"]["thinkingBudget"],
                budget
            );
        }
    }

    #[test]
    fn xhigh_clamps_to_flash_ceiling() {
        let mut req = request(ThinkingLevel::XHigh);
        req.model = "gemini-2.5-flash".to_owned();
        let spec = GeminiAdapter.build_request(&req).expect("request builds");
        assert_eq!(
            spec.body["generationConfig"]["thinkingConfig"]["thinkingBudget"],
            BUDGET_HIGH
        );
    }

    #[test]
    fn parses_thoughts_text_and_usage() {
        let mut parser = GeminiParser;
        let data = r#"{"candidates":[{"content":{"parts":[{"text":"Plan","thought":true},{"text":"Answer"}]}}],"usageMetadata":{"promptTokenCount":5,"candidatesTokenCount":8,"thoughtsTokenCount":2}}"#;
        assert_eq!(
            parser.on_event(&ev(data)),
            vec![
                StreamEvent::Thinking("Plan".to_owned()),
                StreamEvent::Text("Answer".to_owned()),
                StreamEvent::Usage {
                    input_tokens: Some(5),
                    output_tokens: Some(10),
                },
            ]
        );
    }

    #[test]
    fn parses_blocked_error_and_junk() {
        let mut parser = GeminiParser;
        let data = r#"{"candidates":[{"finishReason":"SAFETY"}]}"#;
        assert_eq!(
            parser.on_event(&ev(data)),
            vec![StreamEvent::Error("Response blocked: SAFETY".to_owned())]
        );
        assert_eq!(
            parser.on_event(&ev(r#"{"error":{"message":"bad key"}}"#)),
            vec![StreamEvent::Error("bad key".to_owned())]
        );
        assert!(parser.on_event(&ev("not json")).is_empty());
    }
}

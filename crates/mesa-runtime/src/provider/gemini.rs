//! Google Gemini `streamGenerateContent` adapter and SSE parser.

use std::sync::atomic::{AtomicU32, Ordering};

use mesa_core::{MessageRole, ThinkingLevel};
use serde_json::{json, Value};

use crate::attachments::video::inline_payload_fits;

use super::{
    extract_error_message, join_url, multimodal_parts, token_u32, tool_schemas, validate_request,
    ChatTurn, Dialect, GenerationRequest, HttpRequestSpec, ParsedToolCall, ProviderAdapter,
    ProviderError, SseEvent, StreamEvent, StreamParser,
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
#[derive(Debug, Default)]
pub struct GeminiParser {
    next_call_id: u32,
    /// Distinguishes this response (one tool-loop iteration) from every other
    /// parser in the process; `0` keeps the legacy `call_<seq>_<name>` ids.
    generation: u32,
}

/// Source of per-response generations: every `parser()` call is one tool-loop
/// iteration, so synthesised call ids never collide across iterations.
static PARSER_GENERATION: AtomicU32 = AtomicU32::new(1);

impl GeminiParser {
    /// A parser whose synthesised call ids carry `generation`.
    pub fn with_generation(generation: u32) -> Self {
        Self {
            next_call_id: 0,
            generation,
        }
    }
}

fn normalized_gemini_model(model: &str) -> String {
    let lower = model.trim().to_ascii_lowercase();
    let id = lower.rsplit('/').next().unwrap_or(&lower);
    id.strip_prefix("models/").unwrap_or(id).to_owned()
}

/// Whether `model` belongs to a Gemini family that accepts `thinkingConfig`.
/// Returns `true` for Gemini 2.5+, Gemini 3+, and `*thinking*` models; returns
/// `false` for known pre-thinking models so they do not reject the request
/// with HTTP 400. Unrecognised custom ids keep the historical default (`true`).
pub(crate) fn gemini_model_supports_thinking(model: &str) -> bool {
    let id = normalized_gemini_model(model);
    if id.contains("thinking") || id.starts_with("gemini-2.5") || id.starts_with("gemini-3") {
        return true;
    }
    const NON_THINKING: [&str; 6] = [
        "gemini-1.0",
        "gemini-1.5",
        "gemini-2.0-flash",
        "gemini-2.0-pro",
        "gemini-pro",
        "gemma-",
    ];
    !NON_THINKING.iter().any(|prefix| id.starts_with(prefix))
}

/// Gemini 2.5 takes a number of tokens to think with. Everything newer takes a level.
fn thinks_in_levels(model: &str) -> bool {
    !normalized_gemini_model(model).starts_with("gemini-2")
}

/// Whether the model knows the level "minimal", which is as good as no thinking.
/// The others answer it with an error (Google's table of thinking levels).
fn can_think_least(model: &str) -> bool {
    let id = normalized_gemini_model(model);
    id.contains("flash-lite")
        || ["gemini-3-flash", "gemini-3.5-flash", "gemini-3.6-flash"]
            .iter()
            .any(|start| id.starts_with(start))
}

/// The `thinkingConfig` for this model, or `None` to say nothing about it.
fn thinking_config(level: ThinkingLevel, model: &str) -> Option<Value> {
    if !gemini_model_supports_thinking(model) {
        return None;
    }
    if thinks_in_levels(model) {
        // These never stop completely. "Low" is the least that all of them know.
        let level = match level {
            ThinkingLevel::Off if can_think_least(model) => "minimal",
            ThinkingLevel::Off | ThinkingLevel::Low => "low",
            ThinkingLevel::Medium => "medium",
            ThinkingLevel::High | ThinkingLevel::XHigh => "high",
        };
        return Some(json!({"thinkingLevel": level, "includeThoughts": true}));
    }
    match thinking_budget(level, model) {
        Some(budget) => Some(json!({"thinkingBudget": budget, "includeThoughts": true})),
        // It thinks even when nobody asked, so show it.
        None if normalized_gemini_model(model).starts_with("gemini-2.5-pro") => {
            Some(json!({"includeThoughts": true}))
        }
        None => None,
    }
}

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

/// Parts for one tool-result turn: each `functionResponse`, followed by
/// `inlineData` parts for any images attached to that result.
fn tool_result_parts(results: &[super::ToolResultData]) -> Vec<Value> {
    let mut parts: Vec<Value> = Vec::new();
    for result in results {
        let response = if result.is_error {
            json!({ "error": result.content })
        } else {
            json!({ "result": result.content })
        };
        let mut function_response = json!({
            "name": result.name,
            "response": response,
        });
        if !result.id.is_empty() {
            function_response["id"] = json!(result.id);
        }
        parts.push(json!({
            "functionResponse": function_response,
        }));
        for (mime, data) in &result.images {
            parts.push(json!({
                "inlineData": { "mimeType": mime, "data": data }
            }));
        }
    }
    parts
}

fn contents(
    turns: &[ChatTurn],
    request: &GenerationRequest,
    screen: Option<&[u8]>,
) -> (Vec<Value>, String) {
    let parts = multimodal_parts(&request.provider_id, &request.model, &request.attachments)
        .with_screen(screen);
    let mut contents = Vec::new();
    let mut system = String::new();
    // Attachments belong to the real prompt turn, never to a later
    // tool-result turn (also role User) appended by the tool loop.
    let last = turns
        .iter()
        .rposition(|turn| turn.role == MessageRole::User && turn.tool_results.is_empty())
        .unwrap_or(usize::MAX);
    for (index, turn) in turns.iter().enumerate() {
        if turn.role == MessageRole::System {
            if !system.is_empty() {
                system.push_str("\n\n");
            }
            system.push_str(&turn.content);
            continue;
        }
        if !turn.tool_results.is_empty() {
            contents.push(json!({
                "role": "user",
                "parts": tool_result_parts(&turn.tool_results),
            }));
            continue;
        }
        if !turn.tool_calls.is_empty() {
            let mut parts: Vec<Value> = Vec::new();
            if !turn.content.is_empty() {
                parts.push(json!({ "text": turn.content }));
            }
            for call in &turn.tool_calls {
                let mut function_call = json!({
                    "name": call.name,
                    "args": call.arguments,
                });
                if !call.id.is_empty() {
                    function_call["id"] = json!(call.id);
                }
                let mut part = json!({ "functionCall": function_call });
                if let Some(signature) = &call.thought_signature {
                    part["thoughtSignature"] = json!(signature);
                }
                parts.push(part);
            }
            contents.push(json!({ "role": "model", "parts": parts }));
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
    fn build_request_with_screen(
        &self,
        req: &GenerationRequest,
        screen: Option<&[u8]>,
    ) -> Result<HttpRequestSpec, ProviderError> {
        validate_request(req)?;
        let (turns, system) = contents(&req.turns, req, screen);
        let mut body = json!({ "contents": turns });
        if !system.is_empty() {
            body["systemInstruction"] = json!({ "parts": [{ "text": system }] });
        }
        if let Some(set) = &req.tool_set {
            body["tools"] = tool_schemas(set, Dialect::Gemini);
        }
        if let Some(config) = thinking_config(req.thinking, &req.model) {
            body["generationConfig"] = json!({"thinkingConfig": config});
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
        let generation = PARSER_GENERATION.fetch_add(1, Ordering::Relaxed).max(1);
        Box::new(GeminiParser::with_generation(generation))
    }
}

fn part_events(next_call_id: &mut u32, generation: u32, value: &Value) -> Vec<StreamEvent> {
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
        if let Some(function_call) = part.get("functionCall") {
            let name = function_call
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned();
            let id = match function_call
                .get("id")
                .and_then(Value::as_str)
                .filter(|id| !id.is_empty())
            {
                Some(id) => id.to_owned(),
                None => {
                    let seq = *next_call_id;
                    *next_call_id = next_call_id.wrapping_add(1);
                    if generation == 0 {
                        format!("call_{seq}_{name}")
                    } else {
                        format!("call_{generation}_{seq}_{name}")
                    }
                }
            };
            let arguments = function_call
                .get("args")
                .cloned()
                .unwrap_or_else(|| json!({}));
            let thought_signature = part
                .get("thoughtSignature")
                .and_then(Value::as_str)
                .filter(|sig| !sig.is_empty())
                .map(str::to_owned);
            out.push(StreamEvent::ToolCalls(vec![ParsedToolCall {
                id,
                name,
                arguments,
                thought_signature,
            }]));
            continue;
        }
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
    let cached = token_u32(usage, "cachedContentTokenCount").unwrap_or(0);
    if input.is_none() && candidates.is_none() && thoughts.is_none() && cached == 0 {
        return None;
    }
    Some(StreamEvent::Usage {
        input_tokens: input,
        output_tokens: Some(candidates.unwrap_or(0) + thoughts.unwrap_or(0)),
        cached_input_tokens: cached,
        thinking_tokens: thoughts.unwrap_or(0),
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
        let mut out = part_events(&mut self.next_call_id, self.generation, &value);
        if let Some(usage) = usage_event(&value) {
            out.push(usage);
        }
        // `finishReason` (`STOP`, `MAX_TOKENS`, …) lets the engine
        // auto-continue a truncated reply.
        if let Some(reason) = value
            .get("candidates")
            .and_then(Value::as_array)
            .and_then(|candidates| candidates.first())
            .and_then(|candidate| candidate.get("finishReason"))
            .and_then(Value::as_str)
            .filter(|reason| !reason.is_empty())
        {
            out.push(StreamEvent::FinishReason(reason.to_owned()));
        }
        if let Some(reason) = blocked_reason(&value) {
            out.push(StreamEvent::Error(format!("Response blocked: {reason}")));
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::{
        gemini_model_supports_thinking, thinking_config, GeminiAdapter, GeminiParser, BUDGET_HIGH,
    };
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
            tool_set: None,
            auto_continue_limit: crate::provider::tool_loop::DEFAULT_AUTO_CONTINUE_LIMIT,
            quota: mesa_proto::QuotaSettings::default(),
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
            let mut req = request(level);
            req.model = "gemini-2.5-pro".to_owned();
            let spec = GeminiAdapter.build_request(&req).expect("request builds");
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
        let mut parser = GeminiParser::default();
        let data = r#"{"candidates":[{"content":{"parts":[{"text":"Plan","thought":true},{"text":"Answer"}]}}],"usageMetadata":{"promptTokenCount":5,"candidatesTokenCount":8,"thoughtsTokenCount":2}}"#;
        assert_eq!(
            parser.on_event(&ev(data)),
            vec![
                StreamEvent::Thinking("Plan".to_owned()),
                StreamEvent::Text("Answer".to_owned()),
                StreamEvent::Usage {
                    input_tokens: Some(5),
                    output_tokens: Some(10),
                    cached_input_tokens: 0,
                    thinking_tokens: 2,
                },
            ]
        );
    }

    #[test]
    fn parses_function_calls_and_builds_tool_requests() {
        use crate::provider::{tools::ToolSet, ParsedToolCall, ToolResultData};
        let mut parser = GeminiParser::default();
        let data = r#"{"candidates":[{"content":{"parts":[{"functionCall":{"name":"grep_search","args":{"pattern":"fn main"}},"thoughtSignature":"sig-9"}]}}]}"#;
        let out = parser.on_event(&ev(data));
        assert_eq!(out.len(), 1);
        match &out[0] {
            StreamEvent::ToolCalls(calls) => {
                assert_eq!(calls[0].name, "grep_search");
                assert_eq!(calls[0].arguments["pattern"], "fn main");
                assert_eq!(calls[0].thought_signature.as_deref(), Some("sig-9"));
            }
            other => panic!("expected ToolCalls, got {other:?}"),
        }

        let mut req = request(ThinkingLevel::Off);
        req.tool_set = Some(ToolSet::read_only());

        let mut assistant = ChatTurn::new(MessageRole::Assistant, "");
        assistant.tool_calls = vec![ParsedToolCall {
            id: "grep_search".to_owned(),
            name: "grep_search".to_owned(),
            arguments: serde_json::json!({ "pattern": "fn main" }),
            thought_signature: Some("sig-1".to_owned()),
        }];
        let mut results = ChatTurn::new(MessageRole::User, "");
        results.tool_results = vec![ToolResultData {
            id: "grep_search".to_owned(),
            name: "grep_search".to_owned(),
            content: "src/main.rs:1:fn main".to_owned(),
            is_error: false,
            images: vec![("image/jpeg".to_owned(), "QUJD".to_owned())],
        }];
        req.turns = vec![
            ChatTurn::new(MessageRole::User, "find main"),
            assistant,
            results,
        ];
        let spec = GeminiAdapter.build_request(&req).expect("request builds");
        let declarations = spec.body["tools"][0]["function_declarations"]
            .as_array()
            .expect("declarations");
        assert_eq!(declarations.len(), 5);
        assert_eq!(declarations[0]["name"], "list_dir");
        assert_eq!(declarations[0]["parameters"]["type"], "OBJECT");
        assert_eq!(spec.body["contents"][1]["role"], "model");
        assert_eq!(
            spec.body["contents"][1]["parts"][0]["thoughtSignature"],
            "sig-1"
        );
        assert_eq!(
            spec.body["contents"][1]["parts"][0]["functionCall"]["args"]["pattern"],
            "fn main"
        );
        assert_eq!(spec.body["contents"][2]["role"], "user");
        assert_eq!(
            spec.body["contents"][2]["parts"][0]["functionResponse"]["response"]["result"],
            "src/main.rs:1:fn main"
        );
        // The attached image follows as an inlineData part.
        assert_eq!(
            spec.body["contents"][2]["parts"][1]["inlineData"]["mimeType"],
            "image/jpeg"
        );
        assert_eq!(
            spec.body["contents"][2]["parts"][1]["inlineData"]["data"],
            "QUJD"
        );
        assert_eq!(
            spec.body["contents"][2]["parts"].as_array().map(Vec::len),
            Some(2)
        );
        let plain = request(ThinkingLevel::Off);
        let spec = GeminiAdapter.build_request(&plain).expect("request builds");
        assert!(spec.body.get("tools").is_none());
    }

    #[test]
    fn parses_blocked_error_and_junk() {
        let mut parser = GeminiParser::default();
        let data = r#"{"candidates":[{"finishReason":"SAFETY"}]}"#;
        assert_eq!(
            parser.on_event(&ev(data)),
            vec![
                StreamEvent::FinishReason("SAFETY".to_owned()),
                StreamEvent::Error("Response blocked: SAFETY".to_owned()),
            ]
        );
        assert_eq!(
            parser.on_event(&ev(r#"{"error":{"message":"bad key"}}"#)),
            vec![StreamEvent::Error("bad key".to_owned())]
        );
        assert!(parser.on_event(&ev("not json")).is_empty());
    }

    #[test]
    fn gemini_usage_reads_cached_content_count() {
        let mut parser = GeminiParser::default();
        let data = r#"{"candidates":[],"usageMetadata":{"promptTokenCount":11,"candidatesTokenCount":3,"thoughtsTokenCount":2,"cachedContentTokenCount":4}}"#;
        assert_eq!(
            parser.on_event(&ev(data)),
            vec![StreamEvent::Usage {
                input_tokens: Some(11),
                output_tokens: Some(5),
                cached_input_tokens: 4,
                thinking_tokens: 2,
            }]
        );
    }

    #[test]
    fn thinking_model_gates_match_gemini_families() {
        for model in [
            "gemini-2.5-pro",
            "models/gemini-2.5-flash",
            "google/gemini-3-pro-preview",
            "gemini-2.0-flash-thinking-exp",
        ] {
            assert!(
                gemini_model_supports_thinking(model),
                "{model} should support thinking"
            );
        }
        for model in [
            "gemini-1.5-pro",
            "models/gemini-2.0-flash",
            "gemini-2.0-pro-exp",
            "gemini-pro",
            "gemma-2-27b-it",
        ] {
            assert!(
                !gemini_model_supports_thinking(model),
                "{model} must not receive thinkingConfig"
            );
        }
    }

    #[test]
    fn newer_models_are_told_a_level_and_never_a_budget() {
        for model in [
            "gemini-helium",
            "gemini-4-neon",
            "models/gemini-3.5-flash-lite",
        ] {
            for (level, name) in [
                (ThinkingLevel::Low, "low"),
                (ThinkingLevel::Medium, "medium"),
                (ThinkingLevel::XHigh, "high"),
            ] {
                let config = thinking_config(level, model).expect("it thinks");
                assert_eq!(config["thinkingLevel"], name, "{model}");
                assert!(config.get("thinkingBudget").is_none(), "{model}");
            }
        }
    }

    #[test]
    fn off_is_the_least_that_a_model_knows() {
        for (model, name) in [
            ("models/gemini-3.5-flash-lite", "minimal"),
            ("gemini-flash-lite-latest", "minimal"),
            ("gemini-3-flash-preview", "minimal"),
            ("gemini-3.6-flash", "minimal"),
            ("gemini-3.8-flash", "low"),
            ("gemini-flash-latest", "low"),
            ("gemini-4-argon", "low"),
            ("gemini-3.1-pro-preview", "low"),
        ] {
            let config = thinking_config(ThinkingLevel::Off, model).expect("it thinks");
            assert_eq!(config["thinkingLevel"], name, "{model}");
        }
    }

    #[test]
    fn always_thinks_emits_include_thoughts_when_off_and_non_thinking_omits_config() {
        let mut req = request(ThinkingLevel::Off);
        req.model = "gemini-2.5-pro".to_owned();
        let spec = GeminiAdapter.build_request(&req).expect("request builds");
        let cfg = &spec.body["generationConfig"]["thinkingConfig"];
        assert_eq!(cfg["includeThoughts"], true);
        assert!(cfg.get("thinkingBudget").is_none());

        let mut legacy = request(ThinkingLevel::High);
        legacy.model = "gemini-2.0-flash".to_owned();
        let spec = GeminiAdapter
            .build_request(&legacy)
            .expect("request builds");
        assert!(spec.body.get("generationConfig").is_none());
    }

    #[test]
    fn duplicate_function_calls_get_distinct_ids_and_responses_carry_id() {
        use crate::provider::{tools::ToolSet, ToolResultData};
        let mut parser = GeminiParser::default();
        let data = r#"{"candidates":[{"content":{"parts":[{"functionCall":{"name":"read_file","args":{"path":"a"}}},{"functionCall":{"name":"read_file","args":{"path":"b"}}}]}}]}"#;
        let out = parser.on_event(&ev(data));
        assert_eq!(out.len(), 2);
        let id0 = match &out[0] {
            StreamEvent::ToolCalls(calls) => calls[0].id.clone(),
            other => panic!("expected ToolCalls, got {other:?}"),
        };
        let id1 = match &out[1] {
            StreamEvent::ToolCalls(calls) => calls[0].id.clone(),
            other => panic!("expected ToolCalls, got {other:?}"),
        };
        assert_ne!(id0, id1);
        assert_eq!(id0, "call_0_read_file");
        assert_eq!(id1, "call_1_read_file");

        let mut req = request(ThinkingLevel::Off);
        req.tool_set = Some(ToolSet::read_only());
        let mut results = ChatTurn::new(MessageRole::User, "");
        results.tool_results = vec![ToolResultData {
            id: "call_0_read_file".to_owned(),
            name: "read_file".to_owned(),
            content: "ok".to_owned(),
            is_error: false,
            images: Vec::new(),
        }];
        req.turns = vec![ChatTurn::new(MessageRole::User, "hi"), results];
        let spec = GeminiAdapter.build_request(&req).expect("request builds");
        assert_eq!(
            spec.body["contents"][1]["parts"][0]["functionResponse"]["id"],
            "call_0_read_file"
        );
    }

    #[test]
    fn call_ids_are_unique_across_tool_loop_iterations() {
        let data = r#"{"candidates":[{"content":{"parts":[{"functionCall":{"name":"read_file","args":{"path":"a"}}}]}}]}"#;
        let mut first = GeminiAdapter.parser();
        let mut second = GeminiAdapter.parser();
        let id = |out: Vec<StreamEvent>| match &out[0] {
            StreamEvent::ToolCalls(calls) => calls[0].id.clone(),
            other => panic!("expected ToolCalls, got {other:?}"),
        };
        let a = id(first.on_event(&ev(data)));
        let b = id(second.on_event(&ev(data)));
        assert_ne!(a, b);
        assert!(a.ends_with("_0_read_file") && b.ends_with("_0_read_file"));
    }
}

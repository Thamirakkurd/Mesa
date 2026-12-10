//! Anthropic Messages API adapter and its SSE event parser.

use mesa_core::{MessageRole, ThinkingLevel};
use serde_json::{json, Value};

use super::{
    extract_error_message, join_url, multimodal_parts, token_u32, tool_schemas, validate_request,
    ChatTurn, Dialect, GenerationRequest, HttpRequestSpec, ParsedToolCall, ProviderAdapter,
    ProviderError, SseEvent, StreamEvent, StreamParser,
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
///
/// Tool-use blocks are the one stateful part: `content_block_start` carries
/// the id/name, `input_json_delta` fragments accumulate in `tool_json`, and
/// `content_block_stop` emits the completed call.
#[derive(Debug, Clone, Default)]
pub struct AnthropicParser {
    tool_id: String,
    tool_name: String,
    tool_json: String,
    tool_active: bool,
}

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

/// `tool_result` content for one result: plain text, or text plus one
/// base64 image block per attached image (screenshots, burst sheets).
fn tool_result_content(result: &super::ToolResultData) -> Value {
    if result.images.is_empty() {
        return json!(result.content);
    }
    let mut content = vec![json!({ "type": "text", "text": result.content })];
    for (mime, data) in &result.images {
        content.push(json!({
            "type": "image",
            "source": { "type": "base64", "media_type": mime, "data": data },
        }));
    }
    Value::Array(content)
}

fn collect_turns(turns: &[ChatTurn], request: &GenerationRequest) -> (String, Vec<Value>) {
    let parts = multimodal_parts(&request.provider_id, &request.model, &request.attachments);
    let mut system = String::new();
    let mut messages = Vec::new();
    // Attachments belong to the real prompt turn, never to a later
    // tool-result turn (also role User) appended by the tool loop.
    let last_user = turns
        .iter()
        .rposition(|turn| turn.role == MessageRole::User && turn.tool_results.is_empty());
    for (index, turn) in turns.iter().enumerate() {
        if turn.role == MessageRole::System {
            if !system.is_empty() {
                system.push_str("\n\n");
            }
            system.push_str(&turn.content);
            continue;
        }
        if !turn.tool_results.is_empty() {
            let content: Vec<Value> = turn
                .tool_results
                .iter()
                .map(|result| {
                    json!({
                        "type": "tool_result",
                        "tool_use_id": result.id,
                        "content": tool_result_content(result),
                        "is_error": result.is_error,
                    })
                })
                .collect();
            messages.push(json!({ "role": "user", "content": content }));
            continue;
        }
        if !turn.tool_calls.is_empty() {
            let mut content: Vec<Value> = Vec::new();
            if !turn.content.is_empty() {
                content.push(json!({ "type": "text", "text": turn.content }));
            }
            for call in &turn.tool_calls {
                content.push(json!({
                    "type": "tool_use",
                    "id": call.id,
                    "name": call.name,
                    "input": call.arguments,
                }));
            }
            messages.push(json!({ "role": "assistant", "content": content }));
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
        // Extended thinking cannot round-trip through tool-use turns here
        // (ChatTurn carries no signed thinking blocks, and Anthropic
        // requires them back unmodified once tool_use follows), so tools
        // win for the whole turn: thinking stays off while tool_set is
        // offered, including the first iteration.
        if req.tool_set.is_none() {
            if let Some(budget) = thinking_budget(req.thinking) {
                body["thinking"] = json!({ "type": "enabled", "budget_tokens": budget });
            }
        }
        if let Some(set) = &req.tool_set {
            body["tools"] = tool_schemas(set, Dialect::Anthropic);
            body["tool_choice"] = json!({ "type": "auto" });
        }
        if req.quota.cache_breakpoints {
            super::quota::apply_cache_breakpoints(&mut body, Dialect::Anthropic);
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
        Box::new(AnthropicParser::default())
    }
}

fn usage(
    input: Option<u32>,
    output: Option<u32>,
    cached_input_tokens: u32,
) -> Option<StreamEvent> {
    if input.is_none() && output.is_none() && cached_input_tokens == 0 {
        return None;
    }
    Some(StreamEvent::Usage {
        input_tokens: input,
        output_tokens: output,
        cached_input_tokens,
        // Anthropic reports no separate thinking count; thinking tokens
        // are already inside `output_tokens`.
        thinking_tokens: 0,
    })
}

/// Total prompt tokens for one Anthropic usage object: Anthropic splits the
/// prompt into uncached `input_tokens` plus cache reads/creations, and the
/// telemetry contract prices `cached` as a subset of the total input.
fn total_input(usage_obj: &Value) -> Option<u32> {
    let input = token_u32(usage_obj, "input_tokens")?;
    let cached = token_u32(usage_obj, "cache_read_input_tokens").unwrap_or(0);
    let created = token_u32(usage_obj, "cache_creation_input_tokens").unwrap_or(0);
    Some(input.saturating_add(cached).saturating_add(created))
}

impl AnthropicParser {
    /// Begin accumulating one `tool_use` block, if this start event is one.
    fn tool_start(&mut self, value: &Value) {
        let block = &value["content_block"];
        if block.get("type").and_then(Value::as_str) != Some("tool_use") {
            return;
        }
        self.tool_id = block
            .get("id")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        self.tool_name = block
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        self.tool_json = match block.get("input") {
            Some(input) if !input.as_object().is_some_and(|map| map.is_empty()) => {
                input.to_string()
            }
            _ => String::new(),
        };
        self.tool_active = true;
    }

    /// Finish the active `tool_use` block as one parsed call, if any.
    fn tool_stop(&mut self) -> Vec<StreamEvent> {
        if !self.tool_active {
            return Vec::new();
        }
        let arguments: Value = if self.tool_json.trim().is_empty() {
            json!({})
        } else {
            serde_json::from_str(&self.tool_json).unwrap_or_else(|_| json!({}))
        };
        let call = ParsedToolCall {
            id: std::mem::take(&mut self.tool_id),
            name: std::mem::take(&mut self.tool_name),
            arguments,
            thought_signature: None,
        };
        self.tool_json.clear();
        self.tool_active = false;
        vec![StreamEvent::ToolCalls(vec![call])]
    }

    fn delta(&mut self, value: &Value) -> Vec<StreamEvent> {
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
            "input_json_delta" => {
                if self.tool_active {
                    if let Some(fragment) = delta.get("partial_json").and_then(Value::as_str) {
                        self.tool_json.push_str(fragment);
                    }
                }
                Vec::new()
            }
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
                total_input(&value["message"]["usage"]),
                token_u32(&value["message"]["usage"], "output_tokens"),
                token_u32(
                    &value["message"]["usage"],
                    "cache_read_input_tokens",
                )
                .unwrap_or(0),
            )
            .into_iter()
            .collect(),
            "content_block_start" => {
                self.tool_start(&value);
                Vec::new()
            }
            "content_block_stop" => self.tool_stop(),
            "content_block_delta" => self.delta(&value),
            "message_delta" => usage(
                None,
                token_u32(&value["usage"], "output_tokens"),
                token_u32(&value["usage"], "cache_read_input_tokens").unwrap_or(0),
            )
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
            tool_set: None,
            max_iterations: 40,
            quota: mesa_proto::QuotaSettings::default(),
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
        // The folded system text rides one cacheable text block.
        assert_eq!(spec.body["system"][0]["text"], "one\n\ntwo");
        assert_eq!(spec.body["system"][0]["cache_control"]["type"], "ephemeral");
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
        let mut parser = AnthropicParser::default();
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
                    cached_input_tokens: 0,
                    thinking_tokens: 0,
                },
                StreamEvent::Text("Hello".to_owned()),
                StreamEvent::Thinking("Plan".to_owned()),
                StreamEvent::Text("!".to_owned()),
                StreamEvent::Usage {
                    input_tokens: None,
                    output_tokens: Some(9),
                    cached_input_tokens: 0,
                    thinking_tokens: 0,
                },
                StreamEvent::Done,
            ]
        );
    }

    #[test]
    fn parses_tool_use_blocks_from_fragments() {
        let mut parser = AnthropicParser::default();
        let events = [
            (
                "content_block_start",
                r#"{"type":"content_block_start","content_block":{"type":"tool_use","id":"toolu_1","name":"list_dir","input":{}}}"#,
            ),
            (
                "content_block_delta",
                r#"{"type":"content_block_delta","delta":{"type":"input_json_delta","partial_json":"{\"path\":"}}"#,
            ),
            (
                "content_block_delta",
                r#"{"type":"content_block_delta","delta":{"type":"input_json_delta","partial_json":"\"src\"}"}}"#,
            ),
            ("content_block_stop", r#"{"type":"content_block_stop"}"#),
            ("content_block_stop", r#"{"type":"content_block_stop"}"#),
        ];
        let mut out = Vec::new();
        for (name, data) in events {
            out.extend(parser.on_event(&ev(name, data)));
        }
        assert_eq!(out.len(), 1);
        match &out[0] {
            StreamEvent::ToolCalls(calls) => {
                assert_eq!(calls.len(), 1);
                assert_eq!(calls[0].id, "toolu_1");
                assert_eq!(calls[0].name, "list_dir");
                assert_eq!(calls[0].arguments["path"], "src");
            }
            other => panic!("expected ToolCalls, got {other:?}"),
        }
    }

    #[test]
    fn builds_tool_request_and_renders_tool_results() {
        use crate::provider::{tools::ToolSet, ParsedToolCall, ToolResultData};
        let mut req = request(ThinkingLevel::Off);
        req.tool_set = Some(ToolSet::read_only());
        let mut assistant = ChatTurn::new(MessageRole::Assistant, "checking");
        assistant.tool_calls = vec![ParsedToolCall {
            id: "toolu_1".to_owned(),
            name: "list_dir".to_owned(),
            arguments: serde_json::json!({ "path": "src" }),
            thought_signature: None,
        }];
        let mut results = ChatTurn::new(MessageRole::User, "");
        results.tool_results = vec![ToolResultData {
            id: "toolu_1".to_owned(),
            name: "list_dir".to_owned(),
            content: "main.rs".to_owned(),
            is_error: false,
            images: vec![("image/jpeg".to_owned(), "QUJD".to_owned())],
        }];
        req.turns = vec![ChatTurn::new(MessageRole::User, "look"), assistant, results];
        let spec = AnthropicAdapter
            .build_request(&req)
            .expect("request builds");
        let tools = spec.body["tools"].as_array().expect("tools");
        assert_eq!(tools.len(), 3);
        assert_eq!(tools[0]["name"], "list_dir");
        assert_eq!(spec.body["tool_choice"]["type"], "auto");
        assert_eq!(spec.body["messages"][1]["content"][1]["type"], "tool_use");
        assert_eq!(
            spec.body["messages"][1]["content"][1]["input"]["path"],
            "src"
        );
        assert_eq!(
            spec.body["messages"][2]["content"][0]["type"],
            "tool_result"
        );
        // Image-bearing results carry text + base64 image blocks inside the
        // tool_result content; text-only results keep the plain string form.
        let tool_result = &spec.body["messages"][2]["content"][0]["content"];
        assert_eq!(tool_result[0]["type"], "text");
        assert_eq!(tool_result[0]["text"], "main.rs");
        assert_eq!(tool_result[1]["type"], "image");
        assert_eq!(tool_result[1]["source"]["type"], "base64");
        assert_eq!(tool_result[1]["source"]["media_type"], "image/jpeg");
        assert_eq!(tool_result[1]["source"]["data"], "QUJD");
        // No tool set, no tools key (the 400 fallback path).
        let plain = request(ThinkingLevel::Off);
        let spec = AnthropicAdapter
            .build_request(&plain)
            .expect("request builds");
        assert!(spec.body.get("tools").is_none());
    }

    #[test]
    fn cache_breakpoints_follow_the_quota_toggle() {
        use crate::provider::tools::ToolSet;
        let mut req = request(ThinkingLevel::Off);
        req.turns = vec![
            ChatTurn::new(MessageRole::System, "sys"),
            ChatTurn::new(MessageRole::User, "hi"),
        ];
        req.tool_set = Some(ToolSet::read_only());
        let spec = AnthropicAdapter
            .build_request(&req)
            .expect("request builds");
        let marks = spec.body.to_string().matches("cache_control").count();
        assert_eq!(marks, 3, "{}", spec.body);
        assert!(marks <= 4);
        req.quota.cache_breakpoints = false;
        let spec = AnthropicAdapter
            .build_request(&req)
            .expect("request builds");
        assert_eq!(spec.body.to_string().matches("cache_control").count(), 0);
        assert_eq!(spec.body["system"], "sys");
    }

    #[test]
    fn parses_error_and_ignores_ping_and_junk() {
        let mut parser = AnthropicParser::default();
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

    #[test]
    fn anthropic_usage_totals_cache_reads_and_creations() {
        let mut parser = AnthropicParser::default();
        let data = r#"{"type":"message_start","message":{"usage":{"input_tokens":10,"cache_read_input_tokens":5,"cache_creation_input_tokens":2,"output_tokens":1}}}"#;
        assert_eq!(
            parser.on_event(&ev("message_start", data)),
            vec![StreamEvent::Usage {
                input_tokens: Some(17),
                output_tokens: Some(1),
                cached_input_tokens: 5,
                thinking_tokens: 0,
            }]
        );
    }

}

//! Anthropic Messages API adapter and its SSE event parser.

use mesa_core::{MessageRole, ThinkingLevel};
use serde_json::{json, Value};

use super::{
    extract_error_message, is_prompt_turn, join_url, multimodal_parts, token_u32, tool_schemas,
    validate_request, ChatTurn, Dialect, GenerationRequest, HttpRequestSpec, ParsedToolCall,
    ProviderAdapter, ProviderError, SseEvent, StreamEvent, StreamParser, ThinkingBlock,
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
/// Tool-use and thinking blocks are the stateful parts: `content_block_start`
/// carries the tool id/name (or opens a thinking block), `input_json_delta`
/// fragments accumulate in `tool_json`, `thinking_delta`/`signature_delta`
/// accumulate the signed thinking text, and `content_block_stop` emits the
/// completed call or signed thinking block.
#[derive(Debug, Clone, Default)]
pub struct AnthropicParser {
    tool_id: String,
    tool_name: String,
    tool_json: String,
    tool_active: bool,
    thinking_text: String,
    thinking_signature: String,
    thinking_active: bool,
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

/// Documented maximum output tokens for `model`; unknown ids get the modern
/// 64K ceiling.
fn model_max_output(model: &str) -> u32 {
    let lower = model.trim().to_ascii_lowercase();
    let id = lower.rsplit('/').next().unwrap_or(&lower);
    if id.contains("claude-3-5") {
        8192
    } else if id.contains("claude-3-haiku")
        || id.contains("claude-3-opus")
        || id.contains("claude-3-sonnet")
    {
        4096
    } else if id.contains("opus-4") && !id.contains("opus-4-5") {
        32_000
    } else {
        64_000
    }
}

/// Keep a thinking budget strictly below the model's output ceiling, leaving
/// room for the visible answer.
fn clamp_budget(budget: u32, max_output: u32) -> u32 {
    budget
        .min(max_output.saturating_sub(HEADROOM / 2))
        .max(1024)
}

/// `max_tokens` for a request: the *gated* thinking budget (`None` when
/// thinking is off, unsupported or omitted) plus headroom, never above the
/// model's output ceiling.
fn max_tokens(sent_budget: Option<u32>, max_output: u32) -> u32 {
    sent_budget
        .map_or(HEADROOM, |budget| budget + HEADROOM)
        .min(max_output)
}

/// Leading integer of one `-`/`.`-separated model-id segment, if any.
fn leading_number(segment: &str) -> Option<u32> {
    let digits: String = segment.chars().take_while(|c| c.is_ascii_digit()).collect();
    if digits.is_empty() {
        None
    } else {
        digits.parse().ok()
    }
}

/// Whether `model` belongs to an Anthropic family that accepts extended
/// thinking: `claude-3-7` and every `claude-*-4*` (sonnet/opus/haiku) family
/// and later. Positively pre-thinking ids (`claude-3-5`, `claude-3-haiku`,
/// `claude-3-opus`, instant-era majors) return false. Unrecognised ids —
/// gateway aliases with no version segment, non-Claude models routed to
/// this dialect — keep the historical behaviour of offering thinking, so
/// custom deployments are not silently downgraded.
pub(crate) fn anthropic_model_supports_thinking(model: &str) -> bool {
    let lower = model.trim().to_ascii_lowercase();
    // Strip a gateway prefix (`anthropic/claude-…`, `models/claude-…`).
    let id = lower.rsplit('/').next().unwrap_or(&lower);
    let Some(rest) = id.split_once("claude-").map(|(_, rest)| rest) else {
        return true;
    };
    let mut found: Vec<u32> = Vec::with_capacity(2);
    for segment in rest.split(['-', '.']) {
        if let Some(number) = leading_number(segment) {
            found.push(number);
            if found.len() == 2 {
                break;
            }
        }
    }
    match found.as_slice() {
        [] => true,
        [major] => *major >= 4,
        [major, minor, ..] => *major >= 4 || (*major == 3 && *minor == 7),
    }
}

/// Whether one assistant tool-use turn replay carries no fully signed
/// thinking-block set (history replayed from SQLite stores none).
fn tool_turn_lacks_signed_thinking(turn: &ChatTurn) -> bool {
    if turn.tool_calls.is_empty() {
        return false;
    }
    if turn.thinking_blocks.is_empty() {
        return true;
    }
    turn.thinking_blocks
        .iter()
        .any(|block| block.signature.is_empty())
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

fn flatten_tool_calls_text(turn: &ChatTurn) -> String {
    let mut parts = Vec::new();
    if !turn.content.is_empty() {
        parts.push(turn.content.clone());
    }
    for call in &turn.tool_calls {
        parts.push(format!("[tool_call: {}({})]", call.name, call.arguments));
    }
    parts.join("\n")
}

fn flatten_tool_results_text(results: &[super::ToolResultData]) -> String {
    results
        .iter()
        .map(|result| {
            let status = if result.is_error { "error" } else { "ok" };
            format!(
                "[tool_result {} ({status}): {}]",
                result.name, result.content
            )
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn push_text_message(messages: &mut Vec<Value>, role: &str, text: String) {
    if let Some(last) = messages.last_mut() {
        if last.get("role").and_then(Value::as_str) == Some(role) {
            if let Some(existing) = last.get("content").and_then(Value::as_str) {
                let mut merged = existing.to_owned();
                if !text.is_empty() {
                    if !merged.is_empty() {
                        merged.push_str("\n\n");
                    }
                    merged.push_str(&text);
                }
                last["content"] = Value::String(merged);
                return;
            }
        }
    }
    messages.push(json!({ "role": role, "content": text }));
}

fn assistant_tool_message(turn: &ChatTurn) -> Value {
    let mut content: Vec<Value> = Vec::new();
    // Signed thinking blocks replay first, unmodified, ahead of the text and
    // tool_use blocks they preceded (extended-thinking round-trip contract).
    // Unsigned blocks are dropped here; the request builder omits `thinking`
    // when a live tool-use turn lacks a complete signed set.
    for block in &turn.thinking_blocks {
        if block.signature.is_empty() {
            continue;
        }
        content.push(json!({
            "type": "thinking",
            "thinking": block.thinking,
            "signature": block.signature,
        }));
    }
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
    json!({ "role": "assistant", "content": content })
}

/// `last_user` is the reasoning boundary (the last user-role turn without
/// tool results, synthetic nudges included, as Anthropic counts them);
/// `prompt_turn` is the last real prompt, which alone receives attachments.
fn collect_turns(
    turns: &[ChatTurn],
    request: &GenerationRequest,
    last_user: Option<usize>,
    prompt_turn: Option<usize>,
    flatten_unsigned_history: bool,
) -> (String, Vec<Value>) {
    let parts = multimodal_parts(&request.provider_id, &request.model, &request.attachments);
    let mut system = String::new();
    let mut messages = Vec::new();
    let mut flatten_next_tool_results = false;
    for (index, turn) in turns.iter().enumerate() {
        let is_historical = last_user.is_some_and(|last| index < last);
        if turn.role == MessageRole::System {
            if !system.is_empty() {
                system.push_str("\n\n");
            }
            system.push_str(&turn.content);
            continue;
        }
        if !turn.tool_results.is_empty() {
            if flatten_unsigned_history && is_historical && flatten_next_tool_results {
                flatten_next_tool_results = false;
                push_text_message(
                    &mut messages,
                    "user",
                    flatten_tool_results_text(&turn.tool_results),
                );
                continue;
            }
            flatten_next_tool_results = false;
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
            if flatten_unsigned_history && is_historical && tool_turn_lacks_signed_thinking(turn) {
                flatten_next_tool_results = true;
                push_text_message(&mut messages, "assistant", flatten_tool_calls_text(turn));
                continue;
            }
            flatten_next_tool_results = false;
            messages.push(assistant_tool_message(turn));
            continue;
        }
        flatten_next_tool_results = false;
        let is_prompt = Some(index) == prompt_turn;
        let text = if is_prompt && !parts.note.is_empty() {
            format!("{}\n\n{}", turn.content, parts.note)
        } else {
            turn.content.clone()
        };
        if is_prompt && parts.has_binary() {
            let mut merged_text = text;
            if let Some(last) = messages.last() {
                if last.get("role").and_then(Value::as_str) == Some("user") {
                    if let Some(prev) = last.get("content").and_then(Value::as_str) {
                        if !prev.is_empty() {
                            merged_text = format!("{prev}\n\n{merged_text}");
                        }
                        messages.pop();
                    }
                }
            }
            let mut content = vec![json!({ "type": "text", "text": merged_text })];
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
            push_text_message(&mut messages, turn.role.as_str(), text);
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
        let budget =
            thinking_budget(req.thinking).filter(|_| anthropic_model_supports_thinking(&req.model));
        let last_real_user = req
            .turns
            .iter()
            .rposition(|turn| turn.role == MessageRole::User && turn.tool_results.is_empty());
        let live_start = last_real_user.map_or(0, |idx| idx + 1);
        let unsigned_live = req.tool_set.is_some()
            && req.turns[live_start..]
                .iter()
                .any(tool_turn_lacks_signed_thinking);
        let max_output = model_max_output(&req.model);
        let budget = budget.map(|value| clamp_budget(value, max_output));
        let flatten_unsigned_history = budget.is_some() && !unsigned_live;
        let sent_budget = budget.filter(|_| !unsigned_live);
        let prompt_turn = req.turns.iter().rposition(is_prompt_turn);
        let (system, messages) = collect_turns(
            &req.turns,
            req,
            last_real_user,
            prompt_turn,
            flatten_unsigned_history,
        );
        let mut body = json!({
            "model": req.model,
            "max_tokens": max_tokens(sent_budget, max_output),
            "stream": true,
            "messages": messages,
        });
        if !system.is_empty() {
            body["system"] = json!(system);
        }
        // Extended thinking rides alongside tool use: the parser captures
        // each response's signed thinking blocks and the tool loop replays
        // them unmodified ahead of the tool calls they preceded. Historical
        // tool turns replayed from SQLite carry no signatures and are flattened
        // into plain text above, keeping extended thinking enabled for all
        // subsequent turns. Only an unsigned *live* tool turn after the
        // latest real user message forces omitting `thinking`.
        if unsigned_live && budget.is_some() {
            log::info!(
                "Anthropic: omitting extended thinking for model {} — a live \
                 tool-use turn has no signed thinking blocks to replay",
                req.model
            );
        } else if let Some(budget) = budget {
            body["thinking"] = json!({ "type": "enabled", "budget_tokens": budget });
        } else if thinking_budget(req.thinking).is_some() {
            log::info!(
                "Anthropic: omitting extended thinking — model {} does not support it",
                req.model
            );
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

fn usage(input: Option<u32>, output: Option<u32>, cached_input_tokens: u32) -> Option<StreamEvent> {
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
    /// Begin accumulating one content block, if this start event opens a
    /// `tool_use` block (id/name captured) or a `thinking` block (text and
    /// signature accumulated from the deltas that follow).
    fn block_start(&mut self, value: &Value) {
        let block = &value["content_block"];
        match block.get("type").and_then(Value::as_str) {
            Some("tool_use") => {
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
            Some("thinking") => {
                self.thinking_active = true;
                self.thinking_text = block
                    .get("thinking")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned();
                self.thinking_signature = block
                    .get("signature")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned();
            }
            _ => {}
        }
    }

    /// Finish the active thinking block as one signed block, if any.
    fn thinking_stop(&mut self) -> Vec<StreamEvent> {
        if !self.thinking_active {
            return Vec::new();
        }
        self.thinking_active = false;
        let block = ThinkingBlock {
            thinking: std::mem::take(&mut self.thinking_text),
            signature: std::mem::take(&mut self.thinking_signature),
        };
        vec![StreamEvent::ThinkingBlocks(vec![block])]
    }

    /// Finish whichever block type is active on `content_block_stop`.
    fn block_stop(&mut self) -> Vec<StreamEvent> {
        if self.thinking_active {
            return self.thinking_stop();
        }
        self.tool_stop()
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
            "thinking_delta" => {
                let text = delta.get("thinking").and_then(Value::as_str);
                if let (Some(text), true) = (text, self.thinking_active) {
                    self.thinking_text.push_str(text);
                }
                text.map(|text| StreamEvent::Thinking(text.to_owned()))
                    .into_iter()
                    .collect()
            }
            "signature_delta" => {
                // Opaque signature, not display text: accumulate it (never
                // surfaced as a stream event) so the completed block can be
                // replayed verbatim on the next tool-loop iteration.
                if self.thinking_active {
                    if let Some(fragment) = delta.get("signature").and_then(Value::as_str) {
                        self.thinking_signature.push_str(fragment);
                    }
                }
                Vec::new()
            }
            "input_json_delta" => {
                if self.tool_active {
                    if let Some(fragment) = delta.get("partial_json").and_then(Value::as_str) {
                        self.tool_json.push_str(fragment);
                    }
                }
                Vec::new()
            }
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
                token_u32(&value["message"]["usage"], "cache_read_input_tokens").unwrap_or(0),
            )
            .into_iter()
            .collect(),
            "content_block_start" => {
                self.block_start(&value);
                Vec::new()
            }
            "content_block_stop" => self.block_stop(),
            "content_block_delta" => self.delta(&value),
            "message_delta" => {
                let mut out: Vec<StreamEvent> = usage(
                    None,
                    token_u32(&value["usage"], "output_tokens"),
                    token_u32(&value["usage"], "cache_read_input_tokens").unwrap_or(0),
                )
                .into_iter()
                .collect();
                // `stop_reason` (`end_turn`, `tool_use`, `max_tokens`, …)
                // lets the engine auto-continue a truncated reply.
                if let Some(reason) = value["delta"]
                    .get("stop_reason")
                    .and_then(Value::as_str)
                    .filter(|reason| !reason.is_empty())
                {
                    out.push(StreamEvent::FinishReason(reason.to_owned()));
                }
                out
            }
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
    use super::{
        anthropic_model_supports_thinking, AnthropicAdapter, AnthropicParser, BUDGET_HIGH, HEADROOM,
    };
    use crate::provider::{
        ChatTurn, GenerationRequest, ParsedToolCall, ProviderAdapter, SseEvent, StreamEvent,
        StreamParser, ThinkingBlock,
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
            auto_continue_limit: crate::provider::tool_loop::DEFAULT_AUTO_CONTINUE_LIMIT,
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
    fn max_tokens_uses_the_gated_budget_and_the_model_ceiling() {
        // Thinking requested on a model that cannot think: plain headroom.
        let mut req = request(ThinkingLevel::XHigh);
        req.model = "claude-3-5-sonnet-20241022".to_owned();
        let spec = AnthropicAdapter
            .build_request(&req)
            .expect("request builds");
        assert!(spec.body.get("thinking").is_none());
        assert_eq!(spec.body["max_tokens"], HEADROOM);
        assert!(spec.body["max_tokens"].as_u64() <= Some(8192));

        // Thinking enabled on a 32K-output model clamps budget and max.
        let mut req = request(ThinkingLevel::XHigh);
        req.model = "claude-opus-4-20250514".to_owned();
        let spec = AnthropicAdapter
            .build_request(&req)
            .expect("request builds");
        let max = spec.body["max_tokens"].as_u64().expect("max_tokens");
        let budget = spec.body["thinking"]["budget_tokens"]
            .as_u64()
            .expect("budget");
        assert!(max <= 32_000, "{max}");
        assert!(budget < max, "{budget} < {max}");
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
        let mut req = request(ThinkingLevel::High);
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
        assert_eq!(tools.len(), 5);
        assert_eq!(tools[0]["name"], "list_dir");
        assert_eq!(spec.body["tool_choice"]["type"], "auto");
        // The historical tool-use turn carries no signed thinking blocks
        // (SQLite replay), so extended thinking is omitted for this
        // request instead of breaking the round-trip contract.
        assert!(
            spec.body.get("thinking").is_none(),
            "unsigned tool history must omit thinking: {}",
            spec.body
        );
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
        // No tool set, no tools key (the bannered 400 fallback path).
        let plain = request(ThinkingLevel::Off);
        let spec = AnthropicAdapter
            .build_request(&plain)
            .expect("request builds");
        assert!(spec.body.get("tools").is_none());
    }

    #[test]
    fn thinking_and_tools_round_trip_signed_blocks_first() {
        use crate::provider::{tools::ToolSet, ParsedToolCall, ToolResultData};
        let mut req = request(ThinkingLevel::High);
        req.model = "claude-sonnet-4-5".to_owned();
        req.tool_set = Some(ToolSet::read_only());

        let mut assistant = ChatTurn::new(MessageRole::Assistant, "checking");
        assistant.thinking_blocks = vec![ThinkingBlock {
            thinking: "plan the listing".to_owned(),
            signature: "sig-1".to_owned(),
        }];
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
            images: Vec::new(),
        }];
        req.turns = vec![ChatTurn::new(MessageRole::User, "look"), assistant, results];
        let spec = AnthropicAdapter
            .build_request(&req)
            .expect("request builds");
        // Thinking stays enabled alongside tools when the signed blocks
        // the next iteration needs are present.
        assert_eq!(spec.body["thinking"]["type"], "enabled");
        assert_eq!(spec.body["thinking"]["budget_tokens"], BUDGET_HIGH);
        let content = spec.body["messages"][1]["content"]
            .as_array()
            .expect("content");
        let types: Vec<&str> = content
            .iter()
            .map(|block| block["type"].as_str().unwrap_or_default())
            .collect();
        assert_eq!(types, ["thinking", "text", "tool_use"]);
        assert_eq!(content[0]["thinking"], "plan the listing");
        assert_eq!(content[0]["signature"], "sig-1");
        assert_eq!(content[2]["id"], "toolu_1");
    }

    #[test]
    fn parses_signed_thinking_blocks_before_tool_calls() {
        let mut parser = AnthropicParser::default();
        let events = [
            (
                "content_block_start",
                r#"{"type":"content_block_start","index":0,"content_block":{"type":"thinking","thinking":""}}"#,
            ),
            (
                "content_block_delta",
                r#"{"type":"content_block_delta","index":0,"delta":{"type":"thinking_delta","thinking":"Plan"}}"#,
            ),
            (
                "content_block_delta",
                r#"{"type":"content_block_delta","index":0,"delta":{"type":"signature_delta","signature":"sig-9"}}"#,
            ),
            (
                "content_block_stop",
                r#"{"type":"content_block_stop","index":0}"#,
            ),
            (
                "content_block_start",
                r#"{"type":"content_block_start","index":1,"content_block":{"type":"tool_use","id":"toolu_1","name":"list_dir","input":{}}}"#,
            ),
            (
                "content_block_delta",
                r#"{"type":"content_block_delta","index":1,"delta":{"type":"input_json_delta","partial_json":"{\"path\":\"src\"}"}}"#,
            ),
            (
                "content_block_stop",
                r#"{"type":"content_block_stop","index":1}"#,
            ),
        ];
        let mut out = Vec::new();
        for (name, data) in events {
            out.extend(parser.on_event(&ev(name, data)));
        }
        assert_eq!(
            out,
            vec![
                StreamEvent::Thinking("Plan".to_owned()),
                StreamEvent::ThinkingBlocks(vec![ThinkingBlock {
                    thinking: "Plan".to_owned(),
                    signature: "sig-9".to_owned(),
                }]),
                StreamEvent::ToolCalls(vec![ParsedToolCall {
                    id: "toolu_1".to_owned(),
                    name: "list_dir".to_owned(),
                    arguments: serde_json::json!({ "path": "src" }),
                    thought_signature: None,
                }]),
            ]
        );
    }

    #[test]
    fn thinking_model_gate_matches_anthropic_families() {
        for model in [
            "claude-3-7-sonnet-latest",
            "claude-sonnet-4-5",
            "claude-opus-4-1-20250805",
            "claude-haiku-4-5",
            "claude-opus-5-5",
            "anthropic/claude-sonnet-4.5",
        ] {
            assert!(
                anthropic_model_supports_thinking(model),
                "{model} should support thinking"
            );
        }
        for model in [
            "claude-3-5-sonnet-20241022",
            "claude-3-5-haiku-20241022",
            "claude-3-opus-20240229",
            "claude-3-haiku-20240307",
            "claude-haiku-3-5",
        ] {
            assert!(
                !anthropic_model_supports_thinking(model),
                "{model} must not be offered thinking"
            );
        }
        // A known-unsupported model never receives the parameter, even
        // with no tools in play.
        let mut req = request(ThinkingLevel::High);
        req.model = "claude-3-5-sonnet-20241022".to_owned();
        let spec = AnthropicAdapter
            .build_request(&req)
            .expect("request builds");
        assert!(spec.body.get("thinking").is_none());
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
    fn message_delta_stop_reason_surfaces_as_finish_reason() {
        let mut parser = AnthropicParser::default();
        let data = r#"{"type":"message_delta","delta":{"stop_reason":"max_tokens"},"usage":{"output_tokens":42}}"#;
        assert_eq!(
            parser.on_event(&ev("message_delta", data)),
            vec![
                StreamEvent::Usage {
                    input_tokens: None,
                    output_tokens: Some(42),
                    cached_input_tokens: 0,
                    thinking_tokens: 0,
                },
                StreamEvent::FinishReason("max_tokens".to_owned()),
            ]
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

    #[test]
    fn unsigned_historical_tool_turns_flatten_and_keep_thinking_enabled() {
        use crate::provider::{tools::ToolSet, ToolResultData};
        let mut req = request(ThinkingLevel::High);
        req.model = "claude-sonnet-4-5".to_owned();
        req.tool_set = Some(ToolSet::read_only());

        let mut old_assistant = ChatTurn::new(MessageRole::Assistant, "checking");
        old_assistant.tool_calls = vec![ParsedToolCall {
            id: "toolu_old".to_owned(),
            name: "list_dir".to_owned(),
            arguments: serde_json::json!({ "path": "src" }),
            thought_signature: None,
        }];
        let mut old_results = ChatTurn::new(MessageRole::User, "");
        old_results.tool_results = vec![ToolResultData {
            id: "toolu_old".to_owned(),
            name: "list_dir".to_owned(),
            content: "main.rs".to_owned(),
            is_error: false,
            images: Vec::new(),
        }];
        req.turns = vec![
            ChatTurn::new(MessageRole::User, "first question"),
            old_assistant,
            old_results,
            ChatTurn::new(MessageRole::User, "follow-up question"),
        ];
        let spec = AnthropicAdapter
            .build_request(&req)
            .expect("request builds");
        assert_eq!(spec.body["thinking"]["type"], "enabled");
        assert_eq!(spec.body["thinking"]["budget_tokens"], BUDGET_HIGH);
        let messages = spec.body["messages"].as_array().expect("messages");
        // Flattened tool_result (user) + follow-up (user) merge cleanly,
        // keeping strictly alternating user / assistant / user roles.
        assert_eq!(messages.len(), 3);
        assert_eq!(messages[0]["role"], "user");
        assert_eq!(messages[1]["role"], "assistant");
        assert!(messages[1]["content"]
            .as_str()
            .is_some_and(|s| s.contains("[tool_call: list_dir")));
        assert_eq!(messages[2]["role"], "user");
        let merged = messages[2]["content"]
            .as_str()
            .or_else(|| messages[2]["content"][0]["text"].as_str())
            .expect("merged user text");
        assert!(merged.contains("[tool_result list_dir (ok): main.rs]"));
        assert!(merged.contains("follow-up question"));
    }

    #[test]
    fn unsigned_live_tool_turn_after_latest_user_still_omits_thinking() {
        use crate::provider::{tools::ToolSet, ToolResultData};
        let mut req = request(ThinkingLevel::High);
        req.model = "claude-sonnet-4-5".to_owned();
        req.tool_set = Some(ToolSet::read_only());

        let mut live_assistant = ChatTurn::new(MessageRole::Assistant, "");
        live_assistant.tool_calls = vec![ParsedToolCall {
            id: "toolu_live".to_owned(),
            name: "list_dir".to_owned(),
            arguments: serde_json::json!({ "path": "." }),
            thought_signature: None,
        }];
        let mut live_results = ChatTurn::new(MessageRole::User, "");
        live_results.tool_results = vec![ToolResultData {
            id: "toolu_live".to_owned(),
            name: "list_dir".to_owned(),
            content: "Cargo.toml".to_owned(),
            is_error: false,
            images: Vec::new(),
        }];
        req.turns = vec![
            ChatTurn::new(MessageRole::User, "check root"),
            live_assistant,
            live_results,
        ];
        let spec = AnthropicAdapter
            .build_request(&req)
            .expect("request builds");
        assert!(spec.body.get("thinking").is_none());
    }
}

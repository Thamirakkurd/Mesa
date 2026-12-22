//! Anthropic Messages API adapter and its SSE event parser.

use mesa_core::{MessageRole, ThinkingLevel};
use serde_json::{json, Value};

use super::{
    extract_error_message, join_url, multimodal_parts, token_u32, tool_schemas, validate_request,
    ChatTurn, Dialect, GenerationRequest, HttpRequestSpec, ParsedToolCall, ProviderAdapter,
    ProviderError, SseEvent, StreamEvent, StreamParser, ThinkingBlock,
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

fn collect_turns(
    turns: &[ChatTurn],
    request: &GenerationRequest,
    last_user: Option<usize>,
    flatten_unsigned_history: bool,
    screen: Option<&[u8]>,
) -> (String, Vec<Value>) {
    let parts = multimodal_parts(&request.provider_id, &request.model, &request.attachments)
        .with_screen(screen);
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
        let is_last_user = Some(index) == last_user;
        let text = if is_last_user && !parts.note.is_empty() {
            format!("{}\n\n{}", turn.content, parts.note)
        } else {
            turn.content.clone()
        };
        if is_last_user && parts.has_binary() {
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
    fn build_request_with_screen(
        &self,
        req: &GenerationRequest,
        screen: Option<&[u8]>,
    ) -> Result<HttpRequestSpec, ProviderError> {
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
        let (system, messages) = collect_turns(
            &req.turns,
            req,
            last_real_user,
            flatten_unsigned_history,
            screen,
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
#[path = "anthropic_tests.rs"]
mod tests;

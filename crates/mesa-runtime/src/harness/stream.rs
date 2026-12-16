//! Tolerant NDJSON/plain-text parsers for the hosted CLI harnesses.
//!
//! Unknown fields and non-JSON lines are ignored: the CLI schemas may change
//! between versions. No credential or token text is ever parsed or forwarded.

use std::collections::HashMap;

use mesa_proto::{HarnessId, ToolCallDelta};
use serde_json::Value;

/// Whether `line` is the structured initialization record the running CLI
/// itself prints at startup, which only a CLI that really executed can emit:
/// Claude Code's `{"type":"system","subtype":"init","session_id":"…"}` and
/// `agy`'s `{"event":"init","conversation_id":"…"}`. Both require the id the
/// CLI assigned, so a stray JSON line is never mistaken for it. DeepSeek's
/// headless profile streams plain text with no such record: it never matches,
/// and its start is proven through the bridge acknowledgement instead.
///
/// This is deliberately separate from the parsers (it never changes what they
/// emit) and it only inspects shape: no text is forwarded or logged.
pub fn is_init_line(id: HarnessId, line: &str) -> bool {
    let trimmed = line.trim();
    if !trimmed.starts_with('{') {
        return false;
    }
    let Ok(value) = serde_json::from_str::<Value>(trimmed) else {
        return false;
    };
    match id {
        HarnessId::Claude => {
            value.get("type").and_then(Value::as_str) == Some("system")
                && value.get("subtype").and_then(Value::as_str) == Some("init")
                && string(&value, "session_id").is_some()
        }
        HarnessId::Agy => {
            value.get("event").and_then(Value::as_str) == Some("init")
                && string(&value, "conversation_id").is_some()
        }
        HarnessId::Deepseek => false,
    }
}

/// One normalised event from a harness `stream-json` line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HarnessEvent {
    Text(String),
    Thinking(String),
    ToolCall(ToolCallDelta),
    Activity(String),
    SessionId(String),
    Usage {
        input: Option<u32>,
        output: Option<u32>,
    },
    Done,
    Error(String),
    AuthRequired(String),
}

/// Incremental NDJSON parser for one harness.
pub trait HarnessParser {
    fn on_line(&mut self, line: &str) -> Vec<HarnessEvent>;
}

/// Whether a terminal error means the CLI needs a fresh sign-in.
pub fn is_auth_error(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    [
        "/login",
        "invalid api key",
        "oauth token",
        "401",
        "authentication",
        "not logged in",
    ]
    .iter()
    .any(|needle| lower.contains(needle))
}

fn string(value: &Value, key: &str) -> Option<String> {
    value
        .get(key)
        .and_then(Value::as_str)
        .map(str::to_owned)
        .filter(|text| !text.is_empty())
}

fn short(text: &str, limit: usize) -> String {
    text.replace('\n', " ").chars().take(limit).collect()
}

fn token_count(value: Option<&Value>) -> Option<u32> {
    value
        .and_then(Value::as_u64)
        .and_then(|count| u32::try_from(count).ok())
}

fn usage(value: &Value) -> (Option<u32>, Option<u32>) {
    let source = value.get("usage").unwrap_or(value);
    (
        token_count(source.get("input_tokens")),
        token_count(source.get("output_tokens")),
    )
}

fn terminal(
    text: String,
    is_error: bool,
    input: Option<u32>,
    output: Option<u32>,
) -> Vec<HarnessEvent> {
    let mut out = Vec::new();
    if !is_error && (input.is_some() || output.is_some()) {
        out.push(HarnessEvent::Usage { input, output });
    }
    if is_error {
        out.push(if is_auth_error(&text) {
            HarnessEvent::AuthRequired(text)
        } else {
            HarnessEvent::Error(text)
        });
    } else {
        out.push(HarnessEvent::Done);
    }
    out
}

fn truncate_chars(text: &str, limit: usize) -> String {
    if text.chars().count() <= limit {
        text.to_owned()
    } else {
        text.chars().take(limit).collect()
    }
}

fn extract_tool_result_text(content: Option<&Value>) -> String {
    match content {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(text)) => text.clone(),
        Some(Value::Array(items)) => items
            .iter()
            .filter_map(|item| match item {
                Value::String(text) => Some(text.clone()),
                Value::Object(_) => item
                    .get("text")
                    .or_else(|| item.get("content"))
                    .and_then(Value::as_str)
                    .map(str::to_owned)
                    .or_else(|| Some(item.to_string())),
                other => Some(other.to_string()),
            })
            .filter(|part| !part.is_empty())
            .collect::<Vec<_>>()
            .join("\n"),
        Some(other) => other.to_string(),
    }
}

fn result_event(value: &Value) -> Vec<HarnessEvent> {
    let text = string(value, "result")
        .or_else(|| string(value, "text"))
        .unwrap_or_default();
    let is_error = value
        .get("is_error")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let (input, output) = usage(value);
    terminal(text, is_error, input, output)
}

/// Claude Code `stream-json` events.
#[derive(Debug, Default)]
pub struct ClaudeParser {
    tools: HashMap<String, (String, String)>,
    streamed_thinking: bool,
    next_tool_seq: u32,
}

impl HarnessParser for ClaudeParser {
    fn on_line(&mut self, line: &str) -> Vec<HarnessEvent> {
        let Ok(value) = serde_json::from_str::<Value>(line) else {
            return Vec::new();
        };
        match value
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or_default()
        {
            "system" => {
                if value.get("subtype").and_then(Value::as_str) != Some("init") {
                    return Vec::new();
                }
                string(&value, "session_id")
                    .map(HarnessEvent::SessionId)
                    .into_iter()
                    .collect()
            }
            "stream_event" => self.claude_delta(&value),
            "assistant" => self.claude_assistant_blocks(&value),
            "user" => self.claude_user_blocks(&value),
            "result" => result_event(&value),
            _ => Vec::new(),
        }
    }
}

impl ClaudeParser {
    fn claude_delta(&mut self, value: &Value) -> Vec<HarnessEvent> {
        let Some(delta) = value.get("event").and_then(|event| event.get("delta")) else {
            return Vec::new();
        };
        match delta
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or_default()
        {
            "text_delta" => string(delta, "text")
                .map(HarnessEvent::Text)
                .into_iter()
                .collect(),
            "thinking_delta" => {
                if let Some(text) = string(delta, "thinking") {
                    self.streamed_thinking = true;
                    vec![HarnessEvent::Thinking(text)]
                } else {
                    Vec::new()
                }
            }
            _ => Vec::new(),
        }
    }

    fn claude_assistant_blocks(&mut self, value: &Value) -> Vec<HarnessEvent> {
        let Some(blocks) = value
            .get("message")
            .and_then(|part| part.get("content"))
            .and_then(Value::as_array)
        else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for block in blocks {
            match block
                .get("type")
                .and_then(Value::as_str)
                .unwrap_or_default()
            {
                "thinking" if !self.streamed_thinking => {
                    if let Some(text) = string(block, "thinking").or_else(|| string(block, "text"))
                    {
                        out.push(HarnessEvent::Thinking(text));
                    }
                }
                "tool_use" => {
                    let id = string(block, "id").unwrap_or_else(|| {
                        self.next_tool_seq += 1;
                        format!("claude-tool-{}", self.next_tool_seq)
                    });
                    let name = string(block, "name").unwrap_or_else(|| "tool".to_owned());
                    let arguments = block
                        .get("input")
                        .filter(|raw| !raw.is_null())
                        .map(Value::to_string)
                        .unwrap_or_default();
                    self.tools
                        .insert(id.clone(), (name.clone(), arguments.clone()));
                    out.push(HarnessEvent::ToolCall(ToolCallDelta {
                        id,
                        name,
                        arguments,
                        result: None,
                        failed: false,
                    }));
                }
                _ => {}
            }
        }
        out
    }

    fn claude_user_blocks(&self, value: &Value) -> Vec<HarnessEvent> {
        let Some(blocks) = value
            .get("message")
            .and_then(|part| part.get("content"))
            .and_then(Value::as_array)
        else {
            return Vec::new();
        };
        blocks
            .iter()
            .filter(|block| block.get("type").and_then(Value::as_str) == Some("tool_result"))
            .map(|block| {
                let id = string(block, "tool_use_id").unwrap_or_default();
                let (name, arguments) = self
                    .tools
                    .get(&id)
                    .cloned()
                    .unwrap_or_else(|| ("tool".to_owned(), String::new()));
                let raw = extract_tool_result_text(block.get("content"));
                let failed = block
                    .get("is_error")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                HarnessEvent::ToolCall(ToolCallDelta {
                    id,
                    name,
                    arguments,
                    result: Some(truncate_chars(&raw, 2000)),
                    failed,
                })
            })
            .collect()
    }
}

/// Antigravity CLI (`agy` 1.5.27+) `stream-json`, verified on device:
/// `{"event":"init"|"step_update"|"result","<event>":{…}}`.
#[derive(Debug, Default)]
pub struct AgyParser {
    conversation: Option<String>,
    streamed: bool,
    last_text_step: Option<u64>,
    last_thought_step: Option<u64>,
    tools: HashMap<u64, (String, String)>,
}

impl HarnessParser for AgyParser {
    fn on_line(&mut self, line: &str) -> Vec<HarnessEvent> {
        let Ok(value) = serde_json::from_str::<Value>(line) else {
            return Vec::new();
        };
        let null = Value::Null;
        let kind = string(&value, "event").unwrap_or_default();
        match kind.as_str() {
            "init" => self
                .conversation(string(&value, "conversation_id"))
                .into_iter()
                .collect(),
            "step_update" => self.step(value.get("step_update").unwrap_or(&null)),
            "result" => self.result(value.get("result").unwrap_or(&null)),
            _ => Vec::new(),
        }
    }
}

impl AgyParser {
    /// Emit one `SessionId` per run: both `init` and `result` carry the same id.
    fn conversation(&mut self, id: Option<String>) -> Option<HarnessEvent> {
        let id = id?;
        if self.conversation.as_deref() == Some(id.as_str()) {
            return None;
        }
        self.conversation = Some(id.clone());
        Some(HarnessEvent::SessionId(id))
    }

    fn push_thinking(
        &mut self,
        out: &mut Vec<HarnessEvent>,
        step_index: Option<u64>,
        text: String,
    ) {
        let chunk = if self.last_thought_step.is_some() && self.last_thought_step != step_index {
            format!("\n\n{text}")
        } else {
            text
        };
        self.last_thought_step = step_index;
        out.push(HarnessEvent::Thinking(chunk));
    }

    fn step(&mut self, step: &Value) -> Vec<HarnessEvent> {
        let mut out = Vec::new();
        let step_index = step.get("step_index").and_then(Value::as_u64);
        if let Some(thinking) =
            string(step, "thinking_delta").or_else(|| string(step, "thought_delta"))
        {
            self.push_thinking(&mut out, step_index, thinking);
        }
        let step_type = string(step, "step_type").unwrap_or_default();
        let state = string(step, "state").unwrap_or_default();
        match step_type.as_str() {
            "agent_response" => {
                if let Some(text) = string(step, "text_delta") {
                    let chunk = if self.streamed && self.last_text_step != step_index {
                        format!("\n\n{text}")
                    } else {
                        text
                    };
                    self.streamed = true;
                    self.last_text_step = step_index;
                    out.push(HarnessEvent::Text(chunk));
                }
            }
            "thought" | "thinking" | "planner_thought" | "reasoning" => {
                if let Some(text) = string(step, "text_delta")
                    .or_else(|| string(step, "thought"))
                    .or_else(|| string(step, "thinking"))
                    .or_else(|| string(step, "content"))
                    .or_else(|| string(step, "text"))
                {
                    self.push_thinking(&mut out, step_index, text);
                }
            }
            "error_message" => {
                if let Some(msg) = string(step, "error_message")
                    .or_else(|| string(step, "text_delta"))
                    .or_else(|| string(step, "text"))
                {
                    let idx = step_index.unwrap_or(0);
                    out.push(HarnessEvent::ToolCall(ToolCallDelta {
                        id: format!("agy-err-{idx}"),
                        name: "Error".to_owned(),
                        arguments: String::new(),
                        result: Some(short(&msg, 400)),
                        failed: true,
                    }));
                }
            }
            "" | "user_input" | "system_message" => {}
            other => self.agy_tool_step(step, other, step_index, &state, &mut out),
        }
        out
    }

    fn agy_tool_step(
        &mut self,
        step: &Value,
        fallback: &str,
        step_index: Option<u64>,
        state: &str,
        out: &mut Vec<HarnessEvent>,
    ) {
        let (mut name, mut arguments) = agy_tool_parts(step, fallback);
        let err = string(step, "error_message");
        let finishing = err.is_some()
            || state.eq_ignore_ascii_case("ERROR")
            || state.eq_ignore_ascii_case("DONE");
        if finishing {
            // DONE/ERROR steps often omit `tool_name`/`tool_info`: reuse what
            // the ACTIVE update stored so the pill keeps its name and args.
            if let Some((stored_name, stored_args)) =
                step_index.and_then(|idx| self.tools.remove(&idx))
            {
                if step.get("tool_name").is_none() {
                    name = stored_name;
                }
                if arguments.is_empty() {
                    arguments = stored_args;
                }
            }
        }
        let id = step_index.map_or_else(
            || format!("agy-step-{name}"),
            |idx| format!("agy-step-{idx}"),
        );
        if err.is_some() || state.eq_ignore_ascii_case("ERROR") {
            let msg = err.unwrap_or_else(|| "Tool failed".to_owned());
            out.push(HarnessEvent::ToolCall(ToolCallDelta {
                id,
                name,
                arguments,
                result: Some(short(&msg, 400)),
                failed: true,
            }));
        } else if state.eq_ignore_ascii_case("ACTIVE") {
            let emit_active = match step_index {
                Some(idx) => self
                    .tools
                    .insert(idx, (name.clone(), arguments.clone()))
                    .is_none(),
                None => true,
            };
            if emit_active {
                out.push(HarnessEvent::ToolCall(ToolCallDelta {
                    id,
                    name,
                    arguments,
                    result: None,
                    failed: false,
                }));
            }
        } else if state.eq_ignore_ascii_case("DONE") {
            let res = string(step, "output")
                .or_else(|| string(step, "result"))
                .or_else(|| string(step, "summary"))
                .unwrap_or_default();
            out.push(HarnessEvent::ToolCall(ToolCallDelta {
                id,
                name,
                arguments,
                result: Some(truncate_chars(&res, 2000)),
                failed: false,
            }));
        }
    }

    fn result(&mut self, result: &Value) -> Vec<HarnessEvent> {
        let mut out = Vec::new();
        if let Some(id) = self.conversation(string(result, "conversation_id")) {
            out.push(id);
        }
        let status = string(result, "status").unwrap_or_default();
        if status.eq_ignore_ascii_case("SUCCESS") {
            if !self.streamed {
                if let Some(response) = string(result, "response") {
                    out.push(HarnessEvent::Text(response));
                }
            }
            let (input, output) = usage(result);
            out.extend(terminal(String::new(), false, input, output));
        } else {
            out.extend(terminal(agy_error_text(result, &status), true, None, None));
        }
        out
    }
}

/// Extract `(tool_name, arguments)` for an `agy` tool step, unwrapping
/// `call_mcp_tool` to its inner `ToolName` when present.
fn agy_tool_parts(step: &Value, fallback: &str) -> (String, String) {
    let raw_name = string(step, "tool_name").unwrap_or_else(|| fallback.to_owned());
    let name = if raw_name == "call_mcp_tool" {
        step.get("tool_info")
            .and_then(|info| info.get("ToolName"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|inner| !inner.is_empty())
            .map_or(raw_name, str::to_owned)
    } else {
        raw_name
    };
    let arguments = match step.get("tool_info") {
        Some(Value::Object(_)) => step
            .get("tool_info")
            .map(Value::to_string)
            .unwrap_or_default(),
        Some(Value::String(text)) => text.trim().to_owned(),
        Some(Value::Null) | None => String::new(),
        Some(other) => other.to_string(),
    };
    (name, arguments)
}

/// Prefer an explicit error, then a nested `error.message`, then the response.
fn agy_error_text(result: &Value, status: &str) -> String {
    string(result, "error")
        .or_else(|| result.get("error").and_then(|err| string(err, "message")))
        .or_else(|| string(result, "response"))
        .unwrap_or_else(|| {
            if status.is_empty() {
                "agy result had no status".to_owned()
            } else {
                format!("agy reported status {status}")
            }
        })
}

/// DeepSeek `dsh --profile headless` output. The headless profile streams
/// plain assistant text on stdout (JSON result/delta lines are tolerated when
/// present); completion is inferred by the runner from a clean exit, so this
/// parser never invents a `Done` from a stray filename that looks like JSON.
#[derive(Debug, Default)]
pub struct DshParser {
    /// Inside a plain-text fenced code block: JSON-looking lines are content.
    in_fence: bool,
    streamed: bool,
    in_think: bool,
    pending_tag: String,
}

impl HarnessParser for DshParser {
    fn on_line(&mut self, line: &str) -> Vec<HarnessEvent> {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            return if self.streamed {
                vec![if self.in_think {
                    HarnessEvent::Thinking("\n".to_owned())
                } else {
                    HarnessEvent::Text("\n".to_owned())
                }]
            } else {
                Vec::new()
            };
        }
        let is_fence = trimmed.starts_with("```") || trimmed.starts_with("~~~");
        if is_fence {
            self.in_fence = !self.in_fence;
        } else if !self.in_fence && trimmed.starts_with('{') {
            if let Ok(value) = serde_json::from_str::<Value>(trimmed) {
                if let Some(events) = self.dsh_json_events(&value) {
                    return events;
                }
            }
        }
        self.streamed = true;
        let mut out = Vec::new();
        self.push_think_aware(&format!("{line}\n"), &mut out);
        out
    }
}

impl DshParser {
    /// Events for a recognised dsh JSON event, or `None` when the object is
    /// not an event at all (so it is shown as ordinary text).
    fn dsh_json_events(&mut self, value: &Value) -> Option<Vec<HarnessEvent>> {
        let is_error = value
            .get("is_error")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let thinking = string(value, "reasoning_content")
            .or_else(|| string(value, "thinking"))
            .or_else(|| string(value, "thought"));
        let text = string(value, "text")
            .or_else(|| string(value, "delta"))
            .or_else(|| string(value, "content"))
            .or_else(|| string(value, "response"))
            .or_else(|| string(value, "result"))
            .unwrap_or_default();
        let kind = string(value, "type").unwrap_or_default();
        if !value.is_object()
            || (kind.is_empty() && thinking.is_none() && text.is_empty() && !is_error)
        {
            return None;
        }
        if is_error {
            return Some(terminal(text, true, None, None));
        }
        let mut out = Vec::new();
        if let Some(thought) = thinking {
            out.push(HarnessEvent::Thinking(thought));
        }
        // Only the real terminal shape (`"type":"result"`) completes the
        // turn; a bare `{"status":"success"}` is ordinary output.
        if kind == "result" {
            if !self.streamed && !text.is_empty() {
                out.push(HarnessEvent::Text(text));
            }
            let (input, output) = usage(value);
            out.extend(terminal(String::new(), false, input, output));
            return Some(out);
        }
        if !text.is_empty() {
            self.streamed = true;
            out.push(HarnessEvent::Text(text));
        }
        Some(out)
    }

    fn push_think_aware(&mut self, chunk: &str, out: &mut Vec<HarnessEvent>) {
        let mut buf = std::mem::take(&mut self.pending_tag);
        buf.push_str(chunk);
        let mut rest = buf.as_str();
        while !rest.is_empty() {
            if self.in_think {
                if let Some(pos) = rest.find("</think>") {
                    if pos > 0 {
                        out.push(HarnessEvent::Thinking(rest[..pos].to_owned()));
                    }
                    self.in_think = false;
                    rest = &rest[pos + "</think>".len()..];
                } else if let Some(split) = partial_tag_split(rest, "</think>") {
                    if split > 0 {
                        out.push(HarnessEvent::Thinking(rest[..split].to_owned()));
                    }
                    self.pending_tag = rest[split..].to_owned();
                    return;
                } else {
                    out.push(HarnessEvent::Thinking(rest.to_owned()));
                    return;
                }
            } else if let Some(pos) = rest.find("<think>") {
                if pos > 0 {
                    out.push(HarnessEvent::Text(rest[..pos].to_owned()));
                }
                self.in_think = true;
                rest = &rest[pos + "<think>".len()..];
            } else if let Some(split) = partial_tag_split(rest, "<think>") {
                if split > 0 {
                    out.push(HarnessEvent::Text(rest[..split].to_owned()));
                }
                self.pending_tag = rest[split..].to_owned();
                return;
            } else {
                out.push(HarnessEvent::Text(rest.to_owned()));
                return;
            }
        }
    }
}

fn partial_tag_split(text: &str, tag: &str) -> Option<usize> {
    let max_len = text.len().min(tag.len().saturating_sub(1));
    for len in (1..=max_len).rev() {
        let start = text.len() - len;
        if text.is_char_boundary(start) && tag.starts_with(&text[start..]) {
            return Some(start);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use mesa_proto::ToolCallDelta;

    use super::{is_auth_error, AgyParser, ClaudeParser, DshParser, HarnessEvent, HarnessParser};

    fn events<P: HarnessParser>(parser: &mut P, lines: &[&str]) -> Vec<HarnessEvent> {
        lines.iter().flat_map(|line| parser.on_line(line)).collect()
    }

    #[test]
    fn claude_parser_covers_session_deltas_tools_and_results() {
        let mut parser = ClaudeParser::default();
        let success = events(
            &mut parser,
            &[
                "not json",
                r#"{"type":"system","subtype":"init","session_id":"s-1"}"#,
                r#"{"type":"stream_event","event":{"delta":{"type":"thinking_delta","thinking":"let me "}}}"#,
                r#"{"type":"stream_event","event":{"delta":{"type":"thinking_delta","thinking":"check"}}}"#,
                r#"{"type":"assistant","message":{"content":[{"type":"thinking","thinking":"let me check"}]}}"#,
                r#"{"type":"stream_event","event":{"delta":{"type":"text_delta","text":"hello "}}}"#,
                r#"{"type":"stream_event","event":{"delta":{"type":"text_delta","text":"world"}}}"#,
                r#"{"type":"assistant","message":{"content":[{"type":"tool_use","id":"tu-1","name":"Read","input":{"path":"a.rs"}}]}}"#,
                r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"tu-1","content":[{"type":"text","text":"line 1"},{"type":"text","text":"line 2"}]}]}}"#,
                r#"{"type":"result","result":"done","usage":{"input_tokens":7,"output_tokens":3}}"#,
            ],
        );
        assert_eq!(success[0], HarnessEvent::SessionId("s-1".to_owned()));
        assert_eq!(success[1], HarnessEvent::Thinking("let me ".to_owned()));
        assert_eq!(success[2], HarnessEvent::Thinking("check".to_owned()));
        // Duplicate assistant thinking block is skipped once thinking_delta streamed.
        assert_eq!(success[3], HarnessEvent::Text("hello ".to_owned()));
        assert_eq!(success[4], HarnessEvent::Text("world".to_owned()));
        assert_eq!(
            success[5],
            HarnessEvent::ToolCall(ToolCallDelta {
                id: "tu-1".to_owned(),
                name: "Read".to_owned(),
                arguments: r#"{"path":"a.rs"}"#.to_owned(),
                result: None,
                failed: false,
            })
        );
        assert_eq!(
            success[6],
            HarnessEvent::ToolCall(ToolCallDelta {
                id: "tu-1".to_owned(),
                name: "Read".to_owned(),
                arguments: r#"{"path":"a.rs"}"#.to_owned(),
                result: Some("line 1\nline 2".to_owned()),
                failed: false,
            })
        );
        assert_eq!(
            success[7],
            HarnessEvent::Usage {
                input: Some(7),
                output: Some(3)
            }
        );
        assert_eq!(success[8], HarnessEvent::Done);

        let failed = events(
            &mut parser,
            &[r#"{"type":"result","result":"Please /login again","is_error":true}"#],
        );
        assert!(matches!(failed[0], HarnessEvent::AuthRequired(_)));
    }

    // Byte-for-byte NDJSON captured on device from
    // `agy -p "Hi" --output-format stream-json` inside Mesa's PRoot.
    const AGY_1_5_27_FIXTURE: &str = r#"{"event":"init","conversation_id":"aac7e570-a9e3-4ff4-a2cd-758f788660db","init":{"cwd":"/workspace","tools":["view_file","write_to_file"],"permission_mode":"request-review"}}
{"event":"step_update","step_update":{"conversation_id":"aac7e570-a9e3-4ff4-a2cd-758f788660db","step_index":0,"state":"DONE","step_type":"user_input"}}
{"event":"step_update","step_update":{"conversation_id":"aac7e570-a9e3-4ff4-a2cd-758f788660db","step_index":1,"state":"ACTIVE","step_type":"agent_response","text_delta":"Hi! How can I help you t"}}
{"event":"step_update","step_update":{"conversation_id":"aac7e570-a9e3-4ff4-a2cd-758f788660db","step_index":1,"state":"ACTIVE","step_type":"agent_response","text_delta":"oday?"}}
{"event":"step_update","step_update":{"conversation_id":"aac7e570-a9e3-4ff4-a2cd-758f788660db","step_index":1,"state":"DONE","step_type":"agent_response","text_delta":"\n","duration_seconds":2.92034078,"usage":{"input_tokens":9827,"output_tokens":26,"thinking_tokens":16,"cache_read_tokens":0,"total_tokens":9853}}}
{"event":"result","result":{"conversation_id":"aac7e570-a9e3-4ff4-a2cd-758f788660db","status":"SUCCESS","response":"Hi! How can I help you today?\n","duration_seconds":2.977732187,"num_turns":1,"usage":{"input_tokens":9827,"output_tokens":26,"thinking_tokens":16,"cache_read_tokens":0,"total_tokens":9853}}}
"#;

    #[test]
    fn init_lines_are_recognised_only_in_the_structured_cli_shapes() {
        use mesa_proto::HarnessId;

        use super::is_init_line;

        let claude = r#"{"type":"system","subtype":"init","session_id":"s-1"}"#;
        let agy = AGY_1_5_27_FIXTURE.lines().next().expect("init line");
        assert!(is_init_line(HarnessId::Claude, claude));
        assert!(is_init_line(HarnessId::Agy, agy));
        // A shape that belongs to another CLI never counts.
        assert!(!is_init_line(HarnessId::Agy, claude));
        assert!(!is_init_line(HarnessId::Claude, agy));
        // Plain text, other system records, a missing id and an empty id do not.
        for line in [
            "",
            "agy ready",
            "__MESA_CLI_START_0__",
            r#"{"type":"system","subtype":"status","session_id":"s-1"}"#,
            r#"{"type":"system","subtype":"init"}"#,
            r#"{"type":"system","subtype":"init","session_id":""}"#,
            r#"{"type":"assistant","message":{}}"#,
            r#"{"event":"init"}"#,
            r#"{"event":"result","conversation_id":"c-1"}"#,
        ] {
            assert!(!is_init_line(HarnessId::Claude, line), "{line:?}");
            assert!(!is_init_line(HarnessId::Agy, line), "{line:?}");
        }
        // DeepSeek has no structured init record, whatever it prints.
        assert!(!is_init_line(HarnessId::Deepseek, claude));
        assert!(!is_init_line(HarnessId::Deepseek, agy));
        assert!(!is_init_line(HarnessId::Deepseek, "dsh 1.0 ready"));
    }

    #[test]
    fn agy_parser_matches_verified_1_5_27_fixture() {
        let mut parser = AgyParser::default();
        let lines = AGY_1_5_27_FIXTURE.lines().collect::<Vec<_>>();
        assert_eq!(lines.len(), 6);
        let got = events(&mut parser, &lines);

        assert_eq!(
            got.first(),
            Some(&HarnessEvent::SessionId(
                "aac7e570-a9e3-4ff4-a2cd-758f788660db".to_owned()
            ))
        );
        assert_eq!(
            got.iter()
                .filter(|event| matches!(event, HarnessEvent::SessionId(_)))
                .count(),
            1
        );
        let streamed = got
            .iter()
            .filter_map(|event| match event {
                HarnessEvent::Text(text) => Some(text.as_str()),
                _ => None,
            })
            .collect::<String>();
        assert_eq!(streamed, "Hi! How can I help you today?\n");
        assert!(got.contains(&HarnessEvent::Usage {
            input: Some(9827),
            output: Some(26),
        }));
        assert_eq!(got.last(), Some(&HarnessEvent::Done));
        assert!(!got.iter().any(|event| matches!(
            event,
            HarnessEvent::Error(_) | HarnessEvent::AuthRequired(_)
        )));
    }

    #[test]
    fn agy_result_only_falls_back_and_reports_errors() {
        let mut parser = AgyParser::default();
        let success = events(
            &mut parser,
            &[
                r#"{"event":"result","result":{"conversation_id":"c-1","status":"SUCCESS","response":"done\n"}}"#,
            ],
        );
        assert_eq!(
            success,
            vec![
                HarnessEvent::SessionId("c-1".to_owned()),
                HarnessEvent::Text("done\n".to_owned()),
                HarnessEvent::Done,
            ]
        );

        let mut parser = AgyParser::default();
        let failed = events(
            &mut parser,
            &[r#"{"event":"result","result":{"status":"ERROR","error":"quota exceeded"}}"#],
        );
        assert_eq!(
            failed,
            vec![HarnessEvent::Error("quota exceeded".to_owned())]
        );

        let mut parser = AgyParser::default();
        let auth = events(
            &mut parser,
            &[r#"{"event":"result","result":{"status":"ERROR","error":"Not logged in"}}"#],
        );
        assert!(matches!(auth.first(), Some(HarnessEvent::AuthRequired(_))));

        let mut parser = AgyParser::default();
        let tool = events(
            &mut parser,
            &[r#"{"event":"step_update","step_update":{"state":"DONE","step_type":"tool_call"}}"#],
        );
        assert!(matches!(
            tool.first(),
            Some(HarnessEvent::ToolCall(delta))
                if delta.name == "tool_call" && delta.result.is_some()
        ));
    }

    #[test]
    fn system_message_steps_never_render_a_chip() {
        let mut parser = AgyParser::default();
        for step_type in ["system_message", "user_input", ""] {
            let line = format!(
                r#"{{"event":"step_update","step_update":{{"state":"DONE","step_type":"{step_type}","text_delta":"internal"}}}}"#
            );
            assert!(
                parser.on_line(&line).is_empty(),
                "{step_type:?} emitted an event"
            );
        }
        // A genuine tool step still surfaces its structured tool call.
        let tool = parser.on_line(
            r#"{"event":"step_update","step_update":{"state":"DONE","step_type":"tool_call"}}"#,
        );
        assert!(matches!(
            tool.first(),
            Some(HarnessEvent::ToolCall(delta)) if delta.name == "tool_call"
        ));
    }

    #[test]
    fn dsh_parser_streams_plain_text_and_tolerates_json() {
        let mut parser = DshParser::default();
        let plain = events(&mut parser, &["", "hello ", "", "world"]);
        assert_eq!(
            plain,
            vec![
                HarnessEvent::Text("hello \n".to_owned()),
                HarnessEvent::Text("\n".to_owned()),
                HarnessEvent::Text("world\n".to_owned()),
            ]
        );
        let mut json_parser = DshParser::default();
        let json = events(
            &mut json_parser,
            &[
                r#"{"type":"delta","reasoning_content":"pondering","text":"hi "}"#,
                concat!(
                    r#"{"type":"result","result":"hi there","#,
                    r#""usage":{"input_tokens":3,"output_tokens":2}}"#
                ),
            ],
        );
        assert_eq!(json[0], HarnessEvent::Thinking("pondering".to_owned()));
        assert_eq!(json[1], HarnessEvent::Text("hi ".to_owned()));
        // Result text is not duplicated after incremental streaming.
        assert_eq!(
            json[2],
            HarnessEvent::Usage {
                input: Some(3),
                output: Some(2)
            }
        );
        assert_eq!(json[3], HarnessEvent::Done);

        let mut think_parser = DshParser::default();
        let tagged = events(
            &mut think_parser,
            &["<think>step 1", "step 2</think>answer"],
        );
        assert_eq!(
            tagged,
            vec![
                HarnessEvent::Thinking("step 1\n".to_owned()),
                HarnessEvent::Thinking("step 2".to_owned()),
                HarnessEvent::Text("answer\n".to_owned()),
            ]
        );

        let mut err_parser = DshParser::default();
        let failed = events(
            &mut err_parser,
            &[r#"{"type":"result","result":"invalid api key","is_error":true}"#],
        );
        assert!(matches!(failed[0], HarnessEvent::AuthRequired(_)));
        // A JSON-looking line that never parses is still visible text.
        let broken = events(&mut err_parser, &[r#"{"type":"delta""#]);
        assert_eq!(broken.len(), 1);
    }

    #[test]
    fn agy_done_and_error_reuse_the_active_tool_name_and_args() {
        let mut parser = AgyParser::default();
        let got = events(
            &mut parser,
            &[
                r#"{"event":"step_update","step_update":{"step_index":7,"state":"ACTIVE","step_type":"tool_call","tool_name":"grep_search","tool_info":"needle"}}"#,
                r#"{"event":"step_update","step_update":{"step_index":7,"state":"DONE","step_type":"tool_call","output":"3 hits"}}"#,
                r#"{"event":"step_update","step_update":{"step_index":8,"state":"ACTIVE","step_type":"tool_call","tool_name":"run_command","tool_info":"ls"}}"#,
                r#"{"event":"step_update","step_update":{"step_index":8,"state":"ERROR","step_type":"tool_call","error_message":"denied"}}"#,
            ],
        );
        let calls: Vec<&ToolCallDelta> = got
            .iter()
            .filter_map(|event| match event {
                HarnessEvent::ToolCall(delta) => Some(delta),
                _ => None,
            })
            .collect();
        assert_eq!(calls.len(), 4);
        assert_eq!(calls[1].name, "grep_search");
        assert_eq!(calls[1].arguments, "needle");
        assert_eq!(calls[1].result.as_deref(), Some("3 hits"));
        assert_eq!(calls[3].name, "run_command");
        assert_eq!(calls[3].arguments, "ls");
        assert!(calls[3].failed);
    }

    #[test]
    fn dsh_json_inside_fenced_code_is_plain_text() {
        let mut parser = DshParser::default();
        let got = events(
            &mut parser,
            &[
                "```json",
                r#"{"type":"result","result":"x"}"#,
                "```",
                "after",
            ],
        );
        assert!(!got.contains(&HarnessEvent::Done));
        let text: String = got
            .iter()
            .filter_map(|event| match event {
                HarnessEvent::Text(text) => Some(text.as_str()),
                _ => None,
            })
            .collect();
        assert!(text.contains(r#"{"type":"result","result":"x"}"#));
        assert!(text.ends_with("after\n"));
        // Outside the fence the same line is a real terminal event again.
        let after = parser.on_line(r#"{"type":"result","result":"x"}"#);
        assert!(after.contains(&HarnessEvent::Done));
    }

    #[test]
    fn dsh_bare_status_success_is_not_a_terminal_event() {
        let mut parser = DshParser::default();
        let got = events(&mut parser, &[r#"{"status":"success"}"#]);
        assert!(!got.contains(&HarnessEvent::Done));
        assert_eq!(
            got,
            vec![HarnessEvent::Text("{\"status\":\"success\"}\n".to_owned())]
        );
    }

    #[test]
    fn agy_streams_thinking_active_tools_and_step_errors() {
        let mut parser = AgyParser::default();
        let got = events(
            &mut parser,
            &[
                r#"{"event":"step_update","step_update":{"step_index":1,"state":"ACTIVE","step_type":"thought","thought":"Checking files..."}}"#,
                r#"{"event":"step_update","step_update":{"step_index":2,"state":"ACTIVE","step_type":"tool_call","tool_name":"read_file","tool_info":"Cargo.toml"}}"#,
                r#"{"event":"step_update","step_update":{"step_index":2,"state":"ACTIVE","step_type":"tool_call","tool_name":"read_file","tool_info":"Cargo.toml"}}"#,
                r#"{"event":"step_update","step_update":{"step_index":2,"state":"DONE","step_type":"tool_call","tool_name":"read_file","tool_info":"Cargo.toml","output":"[package]"}}"#,
                r#"{"event":"step_update","step_update":{"step_index":3,"state":"ACTIVE","step_type":"tool_call","tool_name":"call_mcp_tool","tool_info":{"ToolName":"ui_snapshot","Arguments":{}}}}"#,
                r#"{"event":"step_update","step_update":{"step_index":4,"state":"ERROR","step_type":"tool_call","tool_name":"run_command","error_message":"user denied permission"}}"#,
                r#"{"event":"step_update","step_update":{"step_index":5,"state":"DONE","step_type":"error_message","error_message":"model overloaded"}}"#,
                r#"{"event":"step_update","step_update":{"step_index":6,"state":"ACTIVE","step_type":"agent_response","thinking_delta":"More thought","text_delta":"Part 1"}}"#,
                r#"{"event":"step_update","step_update":{"step_index":7,"state":"ACTIVE","step_type":"agent_response","text_delta":"Part 2"}}"#,
            ],
        );
        assert_eq!(
            got,
            vec![
                HarnessEvent::Thinking("Checking files...".to_owned()),
                HarnessEvent::ToolCall(ToolCallDelta {
                    id: "agy-step-2".to_owned(),
                    name: "read_file".to_owned(),
                    arguments: "Cargo.toml".to_owned(),
                    result: None,
                    failed: false,
                }),
                HarnessEvent::ToolCall(ToolCallDelta {
                    id: "agy-step-2".to_owned(),
                    name: "read_file".to_owned(),
                    arguments: "Cargo.toml".to_owned(),
                    result: Some("[package]".to_owned()),
                    failed: false,
                }),
                HarnessEvent::ToolCall(ToolCallDelta {
                    id: "agy-step-3".to_owned(),
                    name: "ui_snapshot".to_owned(),
                    arguments: r#"{"Arguments":{},"ToolName":"ui_snapshot"}"#.to_owned(),
                    result: None,
                    failed: false,
                }),
                HarnessEvent::ToolCall(ToolCallDelta {
                    id: "agy-step-4".to_owned(),
                    name: "run_command".to_owned(),
                    arguments: String::new(),
                    result: Some("user denied permission".to_owned()),
                    failed: true,
                }),
                HarnessEvent::ToolCall(ToolCallDelta {
                    id: "agy-err-5".to_owned(),
                    name: "Error".to_owned(),
                    arguments: String::new(),
                    result: Some("model overloaded".to_owned()),
                    failed: true,
                }),
                HarnessEvent::Thinking("\n\nMore thought".to_owned()),
                HarnessEvent::Text("Part 1".to_owned()),
                HarnessEvent::Text("\n\nPart 2".to_owned()),
            ]
        );
    }

    #[test]
    fn auth_matcher_is_case_insensitive() {
        assert!(is_auth_error("Not logged in"));
        assert!(is_auth_error("HTTP 401 unauthorized"));
        assert!(is_auth_error("oauth token expired"));
        assert!(!is_auth_error("disk full"));
    }
}

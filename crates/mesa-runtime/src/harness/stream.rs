//! Tolerant NDJSON/plain-text parsers for the hosted CLI harnesses.
//!
//! Unknown fields and non-JSON lines are ignored: the CLI schemas may change
//! between versions. No credential or token text is ever parsed or forwarded.

use std::collections::HashMap;

use mesa_proto::{HarnessId, PlanLimit, ToolCallDelta};
use serde_json::Value;

use super::control::{decision_frame, error_frame, parse_control_line, ControlLine, PendingTool};
use super::run::PermissionReply;

/// Whether `line` is the structured initialization record the running CLI
/// itself prints at startup, which only a CLI that really executed can emit:
/// Claude Code's `{"type":"system","subtype":"init","session_id":"…"}` and
/// `agy`'s `{"event":"init","conversation_id":"…"}`. Both require the id the
/// CLI assigned, so a stray JSON line is never mistaken for it. DeepSeek's
/// headless profile streams plain text with no such record: it never matches,
/// and its start is proven through the bridge acknowledgement instead. Codex answers Mesa's
/// first message with its own name.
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
        HarnessId::Codex => value["result"]["userAgent"].is_string(),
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
    Usage(Usage),
    /// How much of the subscription is used.
    Plan(Vec<PlanLimit>),
    /// The CLI takes more words while it works, and says when it has read them.
    Steerable,
    /// It has read the words with this id.
    Read(String),
    Done,
    Error(String),
    AuthRequired(String),
}

/// Tokens of one answer. `cached` is a part of `input`, and `thinking` of `output`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Usage {
    pub input: u32,
    pub output: u32,
    pub cached: u32,
    pub thinking: u32,
}

impl std::ops::Add for Usage {
    type Output = Self;

    fn add(self, more: Self) -> Self {
        Self {
            input: self.input.saturating_add(more.input),
            output: self.output.saturating_add(more.output),
            cached: self.cached.saturating_add(more.cached),
            thinking: self.thinking.saturating_add(more.thinking),
        }
    }
}

impl std::ops::Sub for Usage {
    type Output = Self;

    fn sub(self, less: Self) -> Self {
        Self {
            input: self.input.saturating_sub(less.input),
            output: self.output.saturating_sub(less.output),
            cached: self.cached.saturating_sub(less.cached),
            thinking: self.thinking.saturating_sub(less.thinking),
        }
    }
}

/// How one CLI speaks: what its lines mean, and what goes to its stdin. A CLI that gets its
/// prompt as an argument reads nothing there.
pub trait HarnessParser {
    fn on_line(&mut self, line: &str) -> Vec<HarnessEvent>;

    /// The lines that give it a prompt.
    fn prompt(&mut self, _text: &str) -> Vec<Value> {
        Vec::new()
    }

    /// More words of the user while it works. It says with `id` when it has read them.
    fn say(&mut self, _id: &str, _text: &str) -> Vec<Value> {
        Vec::new()
    }

    /// Take them back, if it has not read them yet.
    fn unsay(&mut self, _id: &str) -> Vec<Value> {
        Vec::new()
    }

    /// What it has to be told because of its last line.
    fn replies(&mut self) -> Vec<Value> {
        Vec::new()
    }

    /// Whether the line is a question that has to be answered.
    fn question(&mut self, _line: &str) -> ControlLine {
        ControlLine::NotControl
    }

    /// The line that answers it.
    fn decision(&self, _pending: &PendingTool, _reply: &PermissionReply) -> Value {
        Value::Null
    }

    /// The answer to a question that Mesa does not know.
    fn unsupported(&self, _request_id: &str, _what: &str) -> Value {
        Value::Null
    }
}

/// Whether a terminal error means the CLI needs a fresh sign-in.
pub fn is_auth_error(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    let status = |code: &str| {
        // Not the "401" inside an id or a number.
        let mut words = lower.split(|c: char| !c.is_ascii_alphanumeric() && c != '-');
        words.any(|word| word == code)
    };
    status("401")
        || [
            "/login",
            "invalid api key",
            "oauth token",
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

fn usage(value: &Value) -> Usage {
    let source = value.get("usage").unwrap_or(value);
    let count = |key: &str| {
        let count = source.get(key).and_then(Value::as_u64).unwrap_or(0);
        u32::try_from(count).unwrap_or(u32::MAX)
    };
    // Claude counts what comes from its cache apart from the rest of the input.
    let (read, written) = (
        count("cache_read_input_tokens"),
        count("cache_creation_input_tokens"),
    );
    let details = source.get("output_tokens_details");
    let details = details.and_then(|details| details.get("thinking_tokens"));
    let details = details.and_then(Value::as_u64).unwrap_or(0);
    Usage {
        input: count("input_tokens")
            .saturating_add(read)
            .saturating_add(written),
        output: count("output_tokens"),
        cached: read.saturating_add(count("cache_read_tokens")),
        thinking: count("thinking_tokens").max(u32::try_from(details).unwrap_or(u32::MAX)),
    }
}

fn terminal(text: String, is_error: bool, usage: Usage) -> Vec<HarnessEvent> {
    let mut out = Vec::new();
    if usage != Usage::default() {
        out.push(HarnessEvent::Usage(usage));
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

pub(super) fn truncate_chars(text: &str, limit: usize) -> String {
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
    let errors = value.get("errors").and_then(Value::as_array);
    let errors = errors.map(|errors| {
        let errors: Vec<&str> = errors.iter().filter_map(Value::as_str).collect();
        errors.join("\n")
    });
    let text = string(value, "result")
        .or_else(|| string(value, "text"))
        .or_else(|| errors.filter(|errors| !errors.is_empty()))
        .or_else(|| string(value, "subtype").map(|kind| kind.replace('_', " ")))
        .unwrap_or_default();
    let is_error = value
        .get("is_error")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    terminal(text, is_error, usage(value))
}

/// How much of a call that Claude is still writing is searched for what it is about.
const BEGUN_LIMIT: usize = 4096;

/// A call that Claude is still writing. A long file takes minutes, so the user reads at once
/// what it does.
#[derive(Debug)]
struct BegunCall {
    id: String,
    name: String,
    /// What came of its arguments. `None` once the user has been told what it is about.
    input: Option<String>,
}

impl BegunCall {
    /// More of the arguments. The first whole text in them says what it is about: Claude writes
    /// the path before the contents of the file.
    fn more(&mut self, part: &str) -> Option<HarnessEvent> {
        let input = self.input.as_mut()?;
        let from = input.len();
        input.push_str(part);
        let about = part.match_indices('"').find_map(|(at, _)| {
            let whole = format!("{}}}", &input[..=from + at]);
            let fields: serde_json::Map<String, Value> = serde_json::from_str(&whole).ok()?;
            fields.values().any(Value::is_string).then_some(whole)
        });
        if about.is_some() || input.len() > BEGUN_LIMIT {
            self.input = None;
        }
        about.map(|arguments| self.call(arguments, None))
    }

    fn call(&self, arguments: String, result: Option<String>) -> HarnessEvent {
        HarnessEvent::ToolCall(ToolCallDelta {
            id: self.id.clone(),
            name: self.name.clone(),
            arguments,
            failed: result.is_some(),
            result,
        })
    }
}

/// Claude Code `stream-json` events.
#[derive(Debug, Default)]
pub struct ClaudeParser {
    begun: Option<BegunCall>,
    tools: HashMap<String, (String, String)>,
    streamed_thinking: bool,
    next_tool_seq: u32,
    /// The user reads that it waits for something. Say when it goes on.
    held_up: bool,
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
            "system" => self.claude_system(&value),
            "command_lifecycle" => {
                let read = value.get("state").and_then(Value::as_str) == Some("started");
                let id = string(&value, "command_uuid").filter(|_| read);
                id.map(HarnessEvent::Read).into_iter().collect()
            }
            "stream_event" => {
                let mut out = self.claude_begins(&value);
                out.extend(self.claude_delta(&value));
                if !out.is_empty() && std::mem::take(&mut self.held_up) {
                    out.insert(0, HarnessEvent::Activity("▸ Going on".to_owned()));
                }
                out
            }
            "assistant" => self.claude_assistant_blocks(&value),
            "user" => self.claude_user_blocks(&value),
            "result" => result_event(&value),
            "rate_limit_event" => {
                let limits = super::plan::from_event(&value);
                let some = (!limits.is_empty()).then_some(HarnessEvent::Plan(limits));
                some.into_iter().collect()
            }
            _ => Vec::new(),
        }
    }

    fn prompt(&mut self, text: &str) -> Vec<Value> {
        vec![user_frame(text, None)]
    }

    fn say(&mut self, id: &str, text: &str) -> Vec<Value> {
        vec![user_frame(text, Some(id))]
    }

    fn unsay(&mut self, id: &str) -> Vec<Value> {
        vec![serde_json::json!({
            "type": "control_request",
            "request_id": format!("unsay-{id}"),
            "request": {"subtype": "cancel_async_message", "message_uuid": id},
        })]
    }

    fn question(&mut self, line: &str) -> ControlLine {
        parse_control_line(line)
    }

    fn decision(&self, pending: &PendingTool, reply: &PermissionReply) -> Value {
        decision_frame(
            pending,
            reply.decision,
            reply.reason.as_deref(),
            &reply.answers,
        )
    }

    fn unsupported(&self, request_id: &str, what: &str) -> Value {
        error_frame(request_id, what)
    }
}

/// One user message as a line for Claude's stdin.
fn user_frame(text: &str, id: Option<&str>) -> Value {
    let mut frame = serde_json::json!({
        "type": "user",
        "message": {"role": "user", "content": text},
    });
    if let Some(id) = id {
        frame["uuid"] = id.into();
    }
    frame
}

impl ClaudeParser {
    fn claude_system(&mut self, value: &Value) -> Vec<HarnessEvent> {
        let count = |key: &str| value.get(key).and_then(Value::as_u64);
        let waits = match value.get("subtype").and_then(Value::as_str) {
            Some("init") => {
                let can = |what: &str| {
                    let all = value.get("capabilities").and_then(Value::as_array);
                    all.is_some_and(|all| all.iter().any(|one| one.as_str() == Some(what)))
                };
                let session = string(value, "session_id").map(HarnessEvent::SessionId);
                let steerable = can("msg_lifecycle_v1").then_some(HarnessEvent::Steerable);
                return session.into_iter().chain(steerable).collect();
            }
            // The first ones are over in a moment.
            Some("api_retry") => count("attempt").filter(|at| *at > 1).map(|at| {
                let why = match value.get("error").and_then(Value::as_str) {
                    Some("rate_limit") => "Too many requests",
                    Some("overloaded") => "Claude is overloaded",
                    _ => "No answer from Claude",
                };
                let of = count("max_retries").unwrap_or(at);
                format!("▸ {why}. Trying again ({at} of {of})")
            }),
            Some("status") if value.get("status").and_then(Value::as_str) == Some("compacting") => {
                Some("▸ Making the conversation shorter".to_owned())
            }
            _ => None,
        };
        self.held_up |= waits.is_some();
        waits.map(HarnessEvent::Activity).into_iter().collect()
    }

    /// A new message or a new part of one: Claude may begin to write a call.
    fn claude_begins(&mut self, value: &Value) -> Vec<HarnessEvent> {
        let event = &value["event"];
        let kind = event["type"].as_str().unwrap_or_default();
        if !matches!(kind, "message_start" | "content_block_start") {
            return Vec::new();
        }
        // Its answer broke off in a call. Claude writes the whole answer again.
        let broken = self.begun.take();
        let broken = broken.map(|call| call.call(String::new(), Some("Not finished".to_owned())));
        let block = &event["content_block"];
        if block["type"] == "tool_use" {
            self.begun = string(block, "id").map(|id| BegunCall {
                id,
                name: string(block, "name").unwrap_or_else(|| "tool".to_owned()),
                input: Some(String::new()),
            });
        }
        let begun = self.begun.as_ref();
        let begun = begun.map(|call| call.call(String::new(), None));
        broken.into_iter().chain(begun).collect()
    }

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
            "input_json_delta" => {
                let part = delta.get("partial_json").and_then(Value::as_str);
                let begun = self.begun.as_mut().zip(part);
                begun
                    .and_then(|(call, part)| call.more(part))
                    .into_iter()
                    .collect()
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
                    self.begun.take_if(|call| call.id == id);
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
    saw_tool_error: bool,
    text_after_tool_error: bool,
    tools: HashMap<u64, (String, String)>,
    /// It counts the tokens of all answers since it was started.
    counted: Usage,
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

    fn prompt(&mut self, text: &str) -> Vec<Value> {
        vec![serde_json::json!({"event": "user", "message": {"content": text}})]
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
                    if self.saw_tool_error {
                        self.text_after_tool_error = true;
                    }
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
            "" | "user_input" | "system_message" | "checkpoint" => {}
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
        let AgyCall {
            mut name,
            mut arguments,
            output,
            error,
        } = AgyCall::of(step, fallback);
        let err = string(step, "error_message").or(error);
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
            self.saw_tool_error = true;
            self.text_after_tool_error = false;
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
                .or(output)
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
        let all = usage(result);
        let new_tokens = all - self.counted;
        self.counted = all;
        if status.eq_ignore_ascii_case("SUCCESS") {
            let response = string(result, "response");
            let denied = agy_denied_actions(result);
            let has_output = self.streamed || response.is_some();
            // `agy -p` auto-denies unapproved tools in headless mode and still
            // emits `status: "SUCCESS"` with `denied_actions` (either empty
            // output or truncated right after the initial narration). Surface
            // that as an error instead of a silent empty completion.
            let aborted_by_denial = !denied.is_empty()
                && (!has_output || (self.saw_tool_error && !self.text_after_tool_error));
            if aborted_by_denial {
                let msg = format!(
                    "agy stopped because headless mode denied permission for: {}.",
                    denied.join(", ")
                );
                out.extend(terminal(msg, true, new_tokens));
            } else {
                if !self.streamed {
                    if let Some(response) = response {
                        out.push(HarnessEvent::Text(response));
                    }
                }
                out.extend(terminal(String::new(), false, new_tokens));
            }
        } else {
            out.extend(terminal(agy_error_text(result, &status), true, new_tokens));
        }
        // The next answer of this process begins.
        self.streamed = false;
        self.saw_tool_error = false;
        self.text_after_tool_error = false;
        out
    }
}

/// What `agy` says about one tool call: `tool_info` holds its name, its parameters and,
/// once it is over, what came back.
struct AgyCall {
    name: String,
    /// The parameters alone, as JSON text.
    arguments: String,
    output: Option<String>,
    error: Option<String>,
}

impl AgyCall {
    fn of(step: &Value, fallback: &str) -> Self {
        let name = string(step, "tool_name").unwrap_or_else(|| fallback.to_owned());
        let info = match step.get("tool_info") {
            Some(info @ Value::Object(_)) => info,
            other => {
                return Self {
                    name,
                    arguments: match other {
                        Some(Value::String(text)) => text.trim().to_owned(),
                        Some(Value::Null) | None => String::new(),
                        Some(other) => other.to_string(),
                    },
                    output: None,
                    error: None,
                }
            }
        };
        let text_or_json = |value: &Value| match value {
            Value::Null => None,
            Value::String(text) => Some(text.clone()),
            other => Some(other.to_string()),
        };
        let wrapped = info.get("parameters").filter(|inner| inner.is_object());
        let parameters = wrapped.unwrap_or(info);
        // A tool of an MCP server is called by another tool.
        let inner = string(parameters, "ToolName")
            .map(|inner| inner.trim().to_owned())
            .filter(|inner| !inner.is_empty() && name == "call_mcp_tool");
        let arguments = match (&inner, parameters.get("Arguments")) {
            (Some(_), Some(Value::String(text))) => text.clone(),
            (Some(_), Some(inner)) => inner.to_string(),
            _ => parameters.to_string(),
        };
        let error = info.get("error").filter(|error| !error.is_null());
        Self {
            name: inner.unwrap_or(name),
            arguments,
            output: info.get("output").and_then(text_or_json),
            error: error.map(|error| {
                string(error, "message")
                    .or_else(|| text_or_json(error))
                    .unwrap_or_default()
            }),
        }
    }
}

/// Extract human-readable descriptions from `agy`'s `result.denied_actions`.
fn agy_denied_actions(result: &Value) -> Vec<String> {
    result
        .get("denied_actions")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|item| match item {
            Value::String(s) if !s.trim().is_empty() => Some(s.trim().to_owned()),
            Value::Object(_) => {
                let display = string(item, "display_name");
                let action = string(item, "action");
                match (display, action) {
                    (Some(d), Some(a)) if !d.eq_ignore_ascii_case(&a) => Some(format!("{d} ({a})")),
                    (Some(d), _) => Some(d),
                    (None, Some(a)) => Some(a),
                    (None, None) => None,
                }
            }
            _ => None,
        })
        .collect()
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
            return Some(terminal(text, true, Usage::default()));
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
            out.extend(terminal(String::new(), false, usage(value)));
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

    use super::{
        is_auth_error, AgyParser, ClaudeParser, DshParser, HarnessEvent, HarnessParser, Usage,
    };

    fn tokens(input: u32, output: u32) -> Usage {
        Usage {
            input,
            output,
            ..Usage::default()
        }
    }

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
        assert_eq!(success[7], HarnessEvent::Usage(tokens(7, 3)));
        assert_eq!(success[8], HarnessEvent::Done);

        let failed = events(
            &mut parser,
            &[r#"{"type":"result","result":"Please /login again","is_error":true}"#],
        );
        assert!(matches!(failed[0], HarnessEvent::AuthRequired(_)));
    }

    #[test]
    fn claude_says_what_it_writes_before_it_is_written() {
        let call = |id: &str, arguments: &str, result: Option<&str>| {
            HarnessEvent::ToolCall(ToolCallDelta {
                id: id.to_owned(),
                name: "Edit".to_owned(),
                arguments: arguments.to_owned(),
                result: result.map(str::to_owned),
                failed: result.is_some(),
            })
        };
        let begin = |id: &str| {
            format!(
                r#"{{"type":"stream_event","event":{{"type":"content_block_start","index":1,"content_block":{{"type":"tool_use","id":"{id}","name":"Edit","input":{{}}}}}}}}"#
            )
        };
        let part = |text: &str| {
            serde_json::json!({
                "type": "stream_event",
                "event": {
                    "type": "content_block_delta",
                    "delta": {"type": "input_json_delta", "partial_json": text},
                },
            })
            .to_string()
        };
        let whole = r#"{"type":"assistant","message":{"content":[{"type":"tool_use","id":"tu-1","name":"Edit","input":{"file_path":"/w/kawa.py"}}]}}"#;
        let mut parser = ClaudeParser::default();
        assert_eq!(parser.on_line(&begin("tu-1")), [call("tu-1", "", None)]);
        assert!(parser
            .on_line(&part(r#"{"replace_all":false,"file"#))
            .is_empty());
        assert!(parser.on_line(&part(r#"_path":"/w/ka"#)).is_empty());
        let about = r#"{"replace_all":false,"file_path":"/w/kawa.py"}"#;
        assert_eq!(
            parser.on_line(&part(r#"wa.py","old_"#)),
            [call("tu-1", about, None)]
        );
        // Once is enough.
        assert!(parser.on_line(&part(r#"string":"x","#)).is_empty());
        let all = r#"{"file_path":"/w/kawa.py"}"#;
        assert_eq!(parser.on_line(whole), [call("tu-1", all, None)]);
        // The answer breaks off in the next call, and comes again.
        parser.on_line(&begin("tu-2"));
        assert_eq!(
            parser.on_line(r#"{"type":"stream_event","event":{"type":"message_start"}}"#),
            [call("tu-2", "", Some("Not finished"))]
        );
        assert!(parser
            .on_line(&part(r#"{"file_path":"/w/b.py""#))
            .is_empty());
    }

    // Byte-for-byte NDJSON captured on device from
    // `agy -p "Hi" --output-format stream-json` inside Mesa's vroot.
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
        assert!(got.contains(&HarnessEvent::Usage(Usage {
            thinking: 16,
            ..tokens(9827, 26)
        })));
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

    /// Recorded from Claude Code 2.1.357, shortened.
    #[test]
    fn claude_says_what_it_read_and_why_it_waits() {
        let mut parser = ClaudeParser::default();
        let got = events(
            &mut parser,
            &[
                r#"{"type":"command_lifecycle","command_uuid":"q-1","state":"queued"}"#,
                r#"{"type":"system","subtype":"init","session_id":"s-1","capabilities":["msg_lifecycle_v1"]}"#,
                r#"{"type":"command_lifecycle","command_uuid":"q-1","state":"started"}"#,
                r#"{"type":"command_lifecycle","command_uuid":"q-1","state":"completed"}"#,
                r#"{"type":"system","subtype":"api_retry","attempt":1,"max_retries":10}"#,
                r#"{"type":"system","subtype":"api_retry","attempt":2,"max_retries":10,"error":"overloaded"}"#,
                r#"{"type":"system","subtype":"status","status":"requesting"}"#,
                r#"{"type":"stream_event","event":{"delta":{"type":"text_delta","text":"hi"}}}"#,
                r#"{"type":"stream_event","event":{"delta":{"type":"text_delta","text":"!"}}}"#,
                r#"{"type":"result","subtype":"success","result":"hi!","usage":{"input_tokens":12,"cache_creation_input_tokens":300,"cache_read_input_tokens":9000,"output_tokens":25,"output_tokens_details":{"thinking_tokens":5}}}"#,
            ],
        );
        assert_eq!(
            got,
            [
                HarnessEvent::SessionId("s-1".to_owned()),
                HarnessEvent::Steerable,
                HarnessEvent::Read("q-1".to_owned()),
                HarnessEvent::Activity("▸ Claude is overloaded. Trying again (2 of 10)".to_owned()),
                HarnessEvent::Activity("▸ Going on".to_owned()),
                HarnessEvent::Text("hi".to_owned()),
                HarnessEvent::Text("!".to_owned()),
                HarnessEvent::Usage(Usage {
                    input: 9312,
                    output: 25,
                    cached: 9000,
                    thinking: 5
                }),
                HarnessEvent::Done,
            ]
        );
        // An older version cannot say when it has read something.
        let old = r#"{"type":"system","subtype":"init","session_id":"s-1"}"#;
        assert_eq!(
            ClaudeParser::default().on_line(old),
            [HarnessEvent::SessionId("s-1".to_owned())]
        );
    }

    #[test]
    fn a_lost_session_is_no_empty_error_and_no_sign_in() {
        // The id has a "401" in it.
        let line = r#"{"type":"result","subtype":"error_during_execution","is_error":true,"errors":["No conversation found with session ID: 11111401-2222-4333-8401-555555555555"]}"#;
        let got = ClaudeParser::default().on_line(line);
        assert!(
            matches!(&got[..], [HarnessEvent::Error(text)] if text.starts_with("No conversation found")),
            "{got:?}"
        );
        let line = r#"{"type":"result","subtype":"error_max_turns","is_error":true}"#;
        assert_eq!(
            ClaudeParser::default().on_line(line),
            [HarnessEvent::Error("error max turns".to_owned())]
        );
        assert!(is_auth_error("API Error: 401 Unauthorized"));
        assert!(!is_auth_error("read 4401 lines"));
    }

    /// The report of a step as Antigravity's documentation describes it.
    #[test]
    fn agy_reports_hold_the_call_and_what_came_back() {
        let mut parser = AgyParser::default();
        let calls: Vec<ToolCallDelta> = events(
            &mut parser,
            &[
                r#"{"event":"step_update","step_update":{"step_index":1,"state":"DONE","step_type":"checkpoint"}}"#,
                r#"{"event":"step_update","step_update":{"step_index":2,"state":"ACTIVE","step_type":"tool","tool_name":"read_file","tool_info":{"name":"read_file","parameters":{"Path":"/a/b.rs"}}}}"#,
                r#"{"event":"step_update","step_update":{"step_index":2,"state":"DONE","step_type":"tool","tool_name":"read_file","tool_info":{"name":"read_file","parameters":{"Path":"/a/b.rs"},"output":"275 lines"}}}"#,
                r#"{"event":"step_update","step_update":{"step_index":3,"state":"DONE","step_type":"tool","tool_name":"run_command","tool_info":{"name":"run_command","parameters":{"CommandLine":"ls"},"output":"","error":{"type":"denied","message":"Not allowed"}}}}"#,
                r#"{"event":"step_update","step_update":{"step_index":4,"state":"DONE","step_type":"tool","tool_name":"call_mcp_tool","tool_info":{"name":"call_mcp_tool","parameters":{"ServerName":"mesa","ToolName":"tap","Arguments":{"x":1}},"output":"ok"}}}"#,
            ],
        )
        .into_iter()
        .filter_map(|event| match event {
            HarnessEvent::ToolCall(call) => Some(call),
            _ => None,
        })
        .collect();
        let short = |call: &ToolCallDelta| {
            let result = call.result.clone().unwrap_or_else(|| "…".to_owned());
            format!("{} {} {result} {}", call.name, call.arguments, call.failed)
        };
        assert_eq!(
            calls.iter().map(short).collect::<Vec<_>>(),
            [
                r#"read_file {"Path":"/a/b.rs"} … false"#,
                r#"read_file {"Path":"/a/b.rs"} 275 lines false"#,
                r#"run_command {"CommandLine":"ls"} Not allowed true"#,
                r#"tap {"x":1} ok false"#,
            ]
        );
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
        assert_eq!(json[2], HarnessEvent::Usage(tokens(3, 2)));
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
                    arguments: "{}".to_owned(),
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

    #[test]
    fn agy_denied_actions_with_empty_or_truncated_output_report_error() {
        // Exact headless denial shape from agy 1.6.4: status=SUCCESS, response="", denied_actions=[...]
        let mut parser = AgyParser::default();
        let empty_denied = events(
            &mut parser,
            &[
                r#"{"event":"step_update","step_update":{"step_index":10,"state":"ERROR","step_type":"tool","tool_name":"run_command","tool_info":{"error":{"type":"TOOL_ERROR","message":"user denied permission"}}}}"#,
                r#"{"event":"result","result":{"conversation_id":"c-1","status":"SUCCESS","response":"","denied_actions":[{"action":"command","display_name":"Bash"}]}}"#,
            ],
        );
        assert!(
            empty_denied.iter().any(|ev| matches!(
                ev,
                HarnessEvent::Error(msg) if msg.contains("Bash (command)")
            )),
            "expected Error for empty denied_actions result, got {empty_denied:?}"
        );
        assert!(
            !empty_denied.contains(&HarnessEvent::Done),
            "must not emit Done on denied_actions abort"
        );

        // Initial narration streamed before a denied tool call also reports Error instead of Done.
        let mut parser = AgyParser::default();
        let narration_then_denied = events(
            &mut parser,
            &[
                r#"{"event":"step_update","step_update":{"step_index":1,"state":"ACTIVE","step_type":"agent_response","text_delta":"Let me check that."}}"#,
                r#"{"event":"step_update","step_update":{"step_index":2,"state":"ERROR","step_type":"tool","tool_name":"run_command","error_message":"denied"}}"#,
                r#"{"event":"result","result":{"conversation_id":"c-2","status":"SUCCESS","response":"Let me check that.","denied_actions":[{"action":"command","display_name":"Bash"}]}}"#,
            ],
        );
        assert!(
            narration_then_denied.iter().any(|ev| matches!(
                ev,
                HarnessEvent::Error(msg) if msg.contains("Bash (command)")
            )),
            "expected Error when aborted right after tool denial: {narration_then_denied:?}"
        );

        // If the model actually produced a follow-up answer after the denial, it still completes cleanly.
        let mut parser = AgyParser::default();
        let recovered = events(
            &mut parser,
            &[
                r#"{"event":"step_update","step_update":{"step_index":2,"state":"ERROR","step_type":"tool","tool_name":"run_command","error_message":"denied"}}"#,
                r#"{"event":"step_update","step_update":{"step_index":3,"state":"ACTIVE","step_type":"agent_response","text_delta":"Here is the answer without running bash."}}"#,
                r#"{"event":"result","result":{"conversation_id":"c-3","status":"SUCCESS","response":"Here is the answer without running bash.","denied_actions":[{"action":"command","display_name":"Bash"}]}}"#,
            ],
        );
        assert!(recovered.contains(&HarnessEvent::Done), "{recovered:?}");
    }
}

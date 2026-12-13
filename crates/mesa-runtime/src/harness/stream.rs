//! Tolerant NDJSON/plain-text parsers for the hosted CLI harnesses.
//!
//! Unknown fields and non-JSON lines are ignored: the CLI schemas may change
//! between versions. No credential or token text is ever parsed or forwarded.

use std::collections::HashSet;

use serde_json::Value;

/// One normalised event from a harness `stream-json` line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HarnessEvent {
    Text(String),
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

fn tool_blocks(value: &Value, container: &str, block_type: &str, label: &str) -> Vec<HarnessEvent> {
    let Some(blocks) = value
        .get(container)
        .and_then(|part| part.get("content"))
        .and_then(Value::as_array)
    else {
        return Vec::new();
    };
    blocks
        .iter()
        .filter(|block| block.get("type").and_then(Value::as_str) == Some(block_type))
        .map(|block| {
            let name = string(block, "name").unwrap_or_else(|| label.to_owned());
            let detail = block
                .get("input")
                .or_else(|| block.get("content"))
                .map(|raw| short(&raw.to_string(), 60))
                .unwrap_or_default();
            HarnessEvent::Activity(format!("▸ {name}: {detail}"))
        })
        .collect()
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
pub struct ClaudeParser;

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
            "stream_event" => claude_delta(&value),
            "assistant" => tool_blocks(&value, "message", "tool_use", "tool"),
            "user" => tool_blocks(&value, "message", "tool_result", "result"),
            "result" => result_event(&value),
            _ => Vec::new(),
        }
    }
}

fn claude_delta(value: &Value) -> Vec<HarnessEvent> {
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
        "thinking_delta" => string(delta, "thinking")
            .map(HarnessEvent::Activity)
            .into_iter()
            .collect(),
        _ => Vec::new(),
    }
}

/// Antigravity CLI (`agy` 1.5.27+) `stream-json`, verified on device:
/// `{"event":"init"|"step_update"|"result","<event>":{…}}`.
#[derive(Debug, Default)]
pub struct AgyParser {
    conversation: Option<String>,
    streamed: bool,
    announced_steps: HashSet<u64>,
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

    fn step(&mut self, step: &Value) -> Vec<HarnessEvent> {
        let mut out = Vec::new();
        let thinking = string(step, "thinking_delta").or_else(|| string(step, "thought_delta"));
        if let Some(thinking) = thinking {
            out.push(HarnessEvent::Activity(thinking));
        }
        let step_type = string(step, "step_type").unwrap_or_default();
        let state = string(step, "state").unwrap_or_default();
        match step_type.as_str() {
            "agent_response" => {
                if let Some(text) = string(step, "text_delta") {
                    self.streamed = true;
                    out.push(HarnessEvent::Text(text));
                }
            }
            "" | "user_input" | "system_message" => {}
            other => {
                let label = agy_step_label(step, other);
                let step_index = step.get("step_index").and_then(Value::as_u64);
                if let Some(err) = string(step, "error_message") {
                    out.push(HarnessEvent::Activity(format!(
                        "▸ {label}: {}",
                        short(&err, 120)
                    )));
                } else if state.eq_ignore_ascii_case("ACTIVE") {
                    if step_index.is_some_and(|idx| self.announced_steps.insert(idx)) {
                        out.push(HarnessEvent::Activity(format!("▸ {label}")));
                    }
                } else if state.eq_ignore_ascii_case("DONE") {
                    let already = step_index.is_some_and(|idx| self.announced_steps.contains(&idx));
                    if !already {
                        out.push(HarnessEvent::Activity(format!("▸ {label}")));
                    }
                }
            }
        }
        out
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

/// Human-readable label for an `agy` tool/action step: prefers `tool_name`
/// (+ short `tool_info`, extracting readable fields from JSON objects) over
/// the raw `step_type`.
fn agy_step_label(step: &Value, fallback: &str) -> String {
    let Some(name) = string(step, "tool_name") else {
        return fallback.to_owned();
    };
    let info = match step.get("tool_info") {
        Some(Value::String(text)) => text.trim().to_owned(),
        Some(Value::Object(map)) => ["toolSummary", "ToolName", "path", "Path", "command", "name"]
            .iter()
            .find_map(|key| map.get(*key).and_then(Value::as_str))
            .map(|text| text.trim().to_owned())
            .unwrap_or_default(),
        Some(Value::Null) | None => String::new(),
        Some(other) => other.to_string(),
    };
    if info.is_empty() {
        name
    } else {
        format!("{name}: {}", short(&info, 60))
    }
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
pub struct DshParser;

impl HarnessParser for DshParser {
    fn on_line(&mut self, line: &str) -> Vec<HarnessEvent> {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            return Vec::new();
        }
        if trimmed.starts_with('{') {
            if let Ok(value) = serde_json::from_str::<Value>(trimmed) {
                return dsh_json_events(&value);
            }
        }
        vec![HarnessEvent::Text(format!("{line}\n"))]
    }
}

fn dsh_json_events(value: &Value) -> Vec<HarnessEvent> {
    let is_error = value
        .get("is_error")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let text = string(value, "text")
        .or_else(|| string(value, "delta"))
        .or_else(|| string(value, "content"))
        .or_else(|| string(value, "response"))
        .or_else(|| string(value, "result"))
        .unwrap_or_default();
    if is_error {
        return terminal(text, true, None, None);
    }
    let kind = string(value, "type").unwrap_or_default();
    let status = string(value, "status").unwrap_or_default();
    if kind == "result" || status.eq_ignore_ascii_case("success") {
        let mut out = Vec::new();
        if !text.is_empty() {
            out.push(HarnessEvent::Text(text));
        }
        let (input, output) = usage(value);
        out.extend(terminal(String::new(), false, input, output));
        return out;
    }
    if text.is_empty() {
        Vec::new()
    } else {
        vec![HarnessEvent::Text(text)]
    }
}

#[cfg(test)]
mod tests {
    use super::{is_auth_error, AgyParser, ClaudeParser, DshParser, HarnessEvent, HarnessParser};

    fn events<P: HarnessParser>(parser: &mut P, lines: &[&str]) -> Vec<HarnessEvent> {
        lines.iter().flat_map(|line| parser.on_line(line)).collect()
    }

    #[test]
    fn claude_parser_covers_session_deltas_tools_and_results() {
        let mut parser = ClaudeParser;
        let success = events(
            &mut parser,
            &[
                "not json",
                r#"{"type":"system","subtype":"init","session_id":"s-1"}"#,
                r#"{"type":"stream_event","event":{"delta":{"type":"text_delta","text":"hello "}}}"#,
                r#"{"type":"stream_event","event":{"delta":{"type":"text_delta","text":"world"}}}"#,
                r#"{"type":"assistant","message":{"content":[{"type":"tool_use","name":"Read","input":{"path":"a.rs"}}]}}"#,
                r#"{"type":"user","message":{"content":[{"type":"tool_result","content":"ok"}]}}"#,
                r#"{"type":"result","result":"done","usage":{"input_tokens":7,"output_tokens":3}}"#,
            ],
        );
        assert_eq!(success[0], HarnessEvent::SessionId("s-1".to_owned()));
        assert_eq!(success[1], HarnessEvent::Text("hello ".to_owned()));
        assert_eq!(success[2], HarnessEvent::Text("world".to_owned()));
        assert!(matches!(success[3], HarnessEvent::Activity(ref a) if a.contains("Read")));
        assert!(matches!(success[4], HarnessEvent::Activity(ref a) if a.contains("result")));
        assert_eq!(
            success[5],
            HarnessEvent::Usage {
                input: Some(7),
                output: Some(3)
            }
        );
        assert_eq!(success[6], HarnessEvent::Done);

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
        let activity = events(
            &mut parser,
            &[r#"{"event":"step_update","step_update":{"state":"DONE","step_type":"tool_call"}}"#],
        );
        assert!(matches!(
            activity.first(),
            Some(HarnessEvent::Activity(text)) if text.contains("tool_call")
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
        // A genuine tool step still surfaces its activity marker.
        let tool = parser.on_line(
            r#"{"event":"step_update","step_update":{"state":"DONE","step_type":"tool_call"}}"#,
        );
        assert!(matches!(
            tool.first(),
            Some(HarnessEvent::Activity(text)) if text.contains("tool_call")
        ));
    }

    #[test]
    fn dsh_parser_streams_plain_text_and_tolerates_json() {
        let mut parser = DshParser;
        let plain = events(&mut parser, &["hello ", "", "world"]);
        assert_eq!(
            plain,
            vec![
                HarnessEvent::Text("hello \n".to_owned()),
                HarnessEvent::Text("world\n".to_owned()),
            ]
        );
        let json = events(
            &mut parser,
            &[
                r#"{"type":"delta","text":"hi "}"#,
                concat!(
                    r#"{"type":"result","result":"there","#,
                    r#""usage":{"input_tokens":3,"output_tokens":2}}"#
                ),
            ],
        );
        assert_eq!(json[0], HarnessEvent::Text("hi ".to_owned()));
        assert_eq!(json[1], HarnessEvent::Text("there".to_owned()));
        assert_eq!(
            json[2],
            HarnessEvent::Usage {
                input: Some(3),
                output: Some(2)
            }
        );
        assert_eq!(json[3], HarnessEvent::Done);
        let failed = events(
            &mut parser,
            &[r#"{"type":"result","result":"invalid api key","is_error":true}"#],
        );
        assert!(matches!(failed[0], HarnessEvent::AuthRequired(_)));
        // A JSON-looking line that never parses is still visible text.
        let broken = events(&mut parser, &[r#"{"type":"delta""#]);
        assert_eq!(broken.len(), 1);
    }

    #[test]
    fn agy_streams_thinking_active_tools_and_step_errors() {
        let mut parser = AgyParser::default();
        let got = events(
            &mut parser,
            &[
                r#"{"event":"step_update","step_update":{"step_index":1,"state":"ACTIVE","step_type":"agent_response","thinking_delta":"Checking files..."}}"#,
                r#"{"event":"step_update","step_update":{"step_index":2,"state":"ACTIVE","step_type":"tool_call","tool_name":"read_file","tool_info":"Cargo.toml"}}"#,
                r#"{"event":"step_update","step_update":{"step_index":2,"state":"ACTIVE","step_type":"tool_call","tool_name":"read_file","tool_info":"Cargo.toml"}}"#,
                r#"{"event":"step_update","step_update":{"step_index":2,"state":"DONE","step_type":"tool_call","tool_name":"read_file","tool_info":"Cargo.toml"}}"#,
                r#"{"event":"step_update","step_update":{"step_index":3,"state":"ERROR","step_type":"tool_call","tool_name":"run_command","error_message":"user denied permission"}}"#,
            ],
        );
        assert_eq!(
            got,
            vec![
                HarnessEvent::Activity("Checking files...".to_owned()),
                HarnessEvent::Activity("▸ read_file: Cargo.toml".to_owned()),
                HarnessEvent::Activity("▸ run_command: user denied permission".to_owned()),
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

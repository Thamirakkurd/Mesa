//! Tolerant NDJSON parsers for the two hosted CLI harnesses.
//!
//! Unknown fields and non-JSON lines are ignored: the CLI schemas may change
//! between versions. No credential or token text is ever parsed or forwarded.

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

/// Antigravity CLI `stream-json` events. The schema is tolerant because it is
/// not yet documented; the real flags and fields are verified on device.
#[derive(Debug, Default)]
pub struct AgyParser;

impl HarnessParser for AgyParser {
    fn on_line(&mut self, line: &str) -> Vec<HarnessEvent> {
        let Ok(value) = serde_json::from_str::<Value>(line) else {
            return Vec::new();
        };
        let kind = value
            .get("type")
            .or_else(|| value.get("event"))
            .and_then(Value::as_str)
            .unwrap_or_default();
        match kind {
            "init" => string(&value, "session_id")
                .map(HarnessEvent::SessionId)
                .into_iter()
                .collect(),
            "step_update" => agy_step(&value),
            "result" => result_event(&value),
            _ => Vec::new(),
        }
    }
}

fn agy_step(value: &Value) -> Vec<HarnessEvent> {
    let Some(delta) = value.get("delta").or_else(|| value.get("update")) else {
        return Vec::new();
    };
    let kind = delta
        .get("type")
        .or_else(|| delta.get("kind"))
        .and_then(Value::as_str)
        .unwrap_or_default();
    if kind.contains("tool") || delta.get("name").is_some() || delta.get("tool_call").is_some() {
        let name = string(delta, "name")
            .or_else(|| string(delta, "tool"))
            .unwrap_or_else(|| "tool".to_owned());
        return vec![HarnessEvent::Activity(format!("▸ {name}"))];
    }
    if kind == "text_delta" || kind == "text" || delta.get("text").is_some() {
        let text = string(delta, "text")
            .or_else(|| string(delta, "text_delta"))
            .or_else(|| string(delta, "delta"))
            .unwrap_or_default();
        if !text.is_empty() {
            return vec![HarnessEvent::Text(text)];
        }
    }
    Vec::new()
}

#[cfg(test)]
mod tests {
    use super::{is_auth_error, AgyParser, ClaudeParser, HarnessEvent, HarnessParser};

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

    #[test]
    fn agy_parser_covers_deltas_tools_results_and_auth() {
        let mut parser = AgyParser;
        let events = events(
            &mut parser,
            &[
                r#"{"type":"init","session_id":"a-1"}"#,
                r#"{"type":"step_update","delta":{"type":"text_delta","text":"hi"}}"#,
                r#"{"type":"step_update","delta":{"kind":"tool_call","name":"Bash"}}"#,
                r#"{"type":"result","result":"ok","usage":{"input_tokens":1}}"#,
            ],
        );
        assert_eq!(events[0], HarnessEvent::SessionId("a-1".to_owned()));
        assert_eq!(events[1], HarnessEvent::Text("hi".to_owned()));
        assert!(matches!(events[2], HarnessEvent::Activity(ref a) if a.contains("Bash")));
        assert_eq!(
            events[3],
            HarnessEvent::Usage {
                input: Some(1),
                output: None
            }
        );
        assert_eq!(events[4], HarnessEvent::Done);
        let auth = events(
            &mut parser,
            &[r#"{"type":"result","result":"invalid api key","is_error":true}"#],
        );
        assert!(matches!(auth[0], HarnessEvent::AuthRequired(_)));
    }

    #[test]
    fn auth_matcher_is_case_insensitive() {
        assert!(is_auth_error("Not logged in"));
        assert!(is_auth_error("HTTP 401 unauthorized"));
        assert!(is_auth_error("oauth token expired"));
        assert!(!is_auth_error("disk full"));
    }
}

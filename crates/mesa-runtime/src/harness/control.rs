//! Questions of a CLI that wait for an answer, and Claude Code's `stdio` form of them (pure).
//!
//! Reads one NDJSON `control_request` / `control_cancel_request` line and
//! builds the `control_response` reply. No process or channel I/O lives
//! here: the run loop in [`super::run`] owns stdin and forwards decisions.

use mesa_proto::{PermissionDecision, PermissionPrompt, PermissionQuestion};
use serde_json::{json, Value};

/// Bounded preview length sent to the UI (chars).
const PREVIEW_LIMIT: usize = 2000;
/// Bounded choice-label length.
const LABEL_LIMIT: usize = 300;

/// A parsed inbound control line from a CLI's stdout.
#[derive(Debug, Clone, PartialEq)]
pub enum ControlLine {
    /// `can_use_tool` request: surface it (or fast-path it) in the session.
    CanUseTool(Box<PendingTool>),
    /// Another `control_request` subtype: reply with an error at once.
    Unsupported { request_id: String, subtype: String },
    /// Mesa can answer it without the user.
    Answered(Value),
    /// Claude cancelled a pending prompt.
    Cancel { request_id: String },
    /// Not a control line; handled by the ordinary stream parser.
    NotControl,
}

/// One pending `can_use_tool` request plus the exact original `input`, which
/// the allow reply must echo back unchanged in `updatedInput`.
#[derive(Debug, Clone, PartialEq)]
pub struct PendingTool {
    pub request_id: String,
    pub tool_name: String,
    pub tool_use_id: String,
    /// Exact original `request.input` object.
    pub input: Value,
    /// `request.description` or `decision_reason`, when present.
    pub description: String,
}

/// Parse one stdout line. Anything that is not a control line (or is
/// malformed JSON) yields [`ControlLine::NotControl`].
pub fn parse_control_line(line: &str) -> ControlLine {
    let Ok(value) = serde_json::from_str::<Value>(line) else {
        return ControlLine::NotControl;
    };
    match value.get("type").and_then(Value::as_str) {
        Some("control_request") => parse_control_request(&value),
        Some("control_cancel_request") => match string_at(&value, &["request_id"]) {
            Some(request_id) => ControlLine::Cancel { request_id },
            None => ControlLine::NotControl,
        },
        _ => ControlLine::NotControl,
    }
}

fn parse_control_request(value: &Value) -> ControlLine {
    let Some(request_id) = string_at(value, &["request_id"]) else {
        return ControlLine::NotControl;
    };
    let request = value.get("request").cloned().unwrap_or(Value::Null);
    let subtype = request
        .get("subtype")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    if subtype != "can_use_tool" {
        return ControlLine::Unsupported {
            request_id,
            subtype,
        };
    }
    ControlLine::CanUseTool(Box::new(PendingTool {
        request_id,
        tool_name: string_at(&request, &["tool_name"]).unwrap_or_default(),
        tool_use_id: string_at(&request, &["tool_use_id"]).unwrap_or_default(),
        input: request.get("input").cloned().unwrap_or(Value::Null),
        description: string_at(&request, &["description"])
            .or_else(|| string_at(&request, &["decision_reason"]))
            .unwrap_or_default(),
    }))
}

/// Build the wire prompt for a pending tool. `session_rule_label` is filled
/// in by the caller (it owns the allowlist decision rules).
pub fn prompt_for(pending: &PendingTool, session_id: &str, source_label: &str) -> PermissionPrompt {
    PermissionPrompt {
        request_id: pending.request_id.clone(),
        session_id: session_id.to_owned(),
        source_label: source_label.to_owned(),
        tool_name: pending.tool_name.clone(),
        summary: summary_for(pending),
        command_or_target: target_for(pending),
        input_preview: preview_of(&pending.input),
        session_rule_label: None,
        questions: questions_of(pending),
    }
}

/// Tool name of a prompt (kept tiny so `approval` needs no proto plumbing).
pub fn tool_of(prompt: &PermissionPrompt) -> String {
    prompt.tool_name.clone()
}

/// Shell command of a `Bash` prompt, if recognisable.
pub fn command_of(prompt: &PermissionPrompt) -> Option<String> {
    (prompt.tool_name == "Bash" && !prompt.command_or_target.is_empty())
        .then(|| prompt.command_or_target.clone())
}

/// Reply frame for one pending tool after the user (or the plan-mode guard)
/// decided. `AllowForSession` echoes the input exactly like `AllowOnce`;
/// recording the session rule is the session layer's job, not the wire's.
pub fn allow_frame(pending: &PendingTool, answers: &[(String, String)]) -> Value {
    let updated = if pending.tool_name == "AskUserQuestion" {
        let mut map = serde_json::Map::new();
        if let Some(questions) = pending.input.get("questions") {
            map.insert("questions".to_owned(), questions.clone());
        }
        let mut answer_map = serde_json::Map::new();
        for (question, answer) in answers {
            answer_map.insert(question.clone(), Value::String(answer.clone()));
        }
        map.insert("answers".to_owned(), Value::Object(answer_map));
        Value::Object(map)
    } else {
        pending.input.clone()
    };
    success_frame(
        &pending.request_id,
        json!({ "behavior": "allow", "updatedInput": updated }),
    )
}

/// Deny reply carrying the user's reason (or the default).
pub fn deny_frame(pending: &PendingTool, reason: Option<&str>) -> Value {
    let message = reason
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .unwrap_or("Denied by user");
    success_frame(
        &pending.request_id,
        json!({ "behavior": "deny", "message": message, "interrupt": false }),
    )
}

/// Error reply for an unsupported control subtype, so Claude never wedges.
pub fn error_frame(request_id: &str, subtype: &str) -> Value {
    json!({
        "type": "control_response",
        "response": {
            "subtype": "error",
            "request_id": request_id,
            "error": format!("Unsupported control request subtype: {subtype}"),
        },
    })
}

/// Reply for a whole decision (approval-module decision + optional answers).
pub fn decision_frame(
    pending: &PendingTool,
    decision: PermissionDecision,
    reason: Option<&str>,
    answers: &[(String, String)],
) -> Value {
    match decision {
        PermissionDecision::AllowOnce | PermissionDecision::AllowForSession => {
            allow_frame(pending, answers)
        }
        PermissionDecision::Deny => deny_frame(pending, reason),
    }
}

fn success_frame(request_id: &str, response: Value) -> Value {
    json!({
        "type": "control_response",
        "response": {
            "subtype": "success",
            "request_id": request_id,
            "response": response,
        },
    })
}

fn string_at(value: &Value, path: &[&str]) -> Option<String> {
    let mut current = value;
    for key in path {
        current = current.get(*key)?;
    }
    current
        .as_str()
        .map(str::to_owned)
        .filter(|text| !text.is_empty())
}

fn summary_for(pending: &PendingTool) -> String {
    if !pending.description.is_empty() {
        return one_line(&pending.description, 120);
    }
    match pending.tool_name.as_str() {
        "Bash" => "Run shell command".to_owned(),
        "Edit" => "Edit file".to_owned(),
        "Write" => "Write file".to_owned(),
        "Read" => "Read file".to_owned(),
        "AskUserQuestion" => "Answer questions".to_owned(),
        "ExitPlanMode" => "Exit plan mode".to_owned(),
        "" => "Use tool".to_owned(),
        other => format!("Use {other}"),
    }
}

fn target_for(pending: &PendingTool) -> String {
    let input = &pending.input;
    for key in ["command", "file_path", "path", "pattern", "url"] {
        if let Some(value) = input.get(key).and_then(Value::as_str) {
            if !value.is_empty() {
                return value.to_owned();
            }
        }
    }
    if pending.tool_name == "AskUserQuestion" {
        return questions_of(pending)
            .iter()
            .map(|question| question.question.clone())
            .collect::<Vec<_>>()
            .join(" · ");
    }
    String::new()
}

fn preview_of(input: &Value) -> String {
    if input.is_null() {
        return String::new();
    }
    let text = serde_json::to_string_pretty(input).unwrap_or_default();
    text.chars().take(PREVIEW_LIMIT).collect()
}

fn questions_of(pending: &PendingTool) -> Vec<PermissionQuestion> {
    if pending.tool_name != "AskUserQuestion" {
        return Vec::new();
    }
    let Some(questions) = pending.input.get("questions").and_then(Value::as_array) else {
        return Vec::new();
    };
    questions.iter().map(question_of).collect()
}

fn question_of(raw: &Value) -> PermissionQuestion {
    let options = raw
        .get("options")
        .and_then(Value::as_array)
        .map(|items| items.iter().filter_map(option_of).collect())
        .unwrap_or_default();
    PermissionQuestion {
        question: string_at(raw, &["question"]).unwrap_or_default(),
        header: string_at(raw, &["header"]).unwrap_or_default(),
        multi_select: raw
            .get("multiSelect")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        options,
    }
}

fn option_of(raw: &Value) -> Option<String> {
    let label = raw.get("label").and_then(Value::as_str)?;
    let description = raw.get("description").and_then(Value::as_str).unwrap_or("");
    let text = if description.is_empty() {
        label.to_owned()
    } else {
        format!("{label} — {description}")
    };
    Some(text.chars().take(LABEL_LIMIT).collect())
}

fn one_line(text: &str, limit: usize) -> String {
    text.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(limit)
        .collect()
}

#[cfg(test)]
mod tests {
    use mesa_proto::PermissionDecision;

    use super::{
        allow_frame, decision_frame, deny_frame, error_frame, parse_control_line, prompt_for,
        ControlLine, PendingTool,
    };

    fn pending(line: &str) -> PendingTool {
        match parse_control_line(line) {
            ControlLine::CanUseTool(tool) => *tool,
            other => panic!("expected can_use_tool, got {other:?}"),
        }
    }

    #[test]
    fn parses_bash_control_request() {
        let tool = pending(
            r#"{"type":"control_request","request_id":"req_1","request":{"subtype":"can_use_tool","tool_name":"Bash","tool_use_id":"t1","input":{"command":"git add .","description":"Stage files"},"description":"Stage files"}}"#,
        );
        assert_eq!(tool.request_id, "req_1");
        assert_eq!(tool.tool_name, "Bash");
        assert_eq!(tool.tool_use_id, "t1");
        assert_eq!(
            tool.input.get("command").and_then(|v| v.as_str()),
            Some("git add .")
        );
        let prompt = prompt_for(&tool, "s1", "Claude · opus");
        assert_eq!(prompt.tool_name, "Bash");
        assert_eq!(prompt.command_or_target, "git add .");
        assert_eq!(prompt.summary, "Stage files");
        assert!(prompt.questions.is_empty());
        assert!(prompt.session_rule_label.is_none());
    }

    #[test]
    fn parses_edit_and_askuserquestion() {
        let edit = pending(
            r#"{"type":"control_request","request_id":"r2","request":{"subtype":"can_use_tool","tool_name":"Edit","tool_use_id":"t2","input":{"file_path":"src/a.rs","old_string":"a","new_string":"b"}}}"#,
        );
        let prompt = prompt_for(&edit, "s1", "Claude");
        assert_eq!(prompt.tool_name, "Edit");
        assert_eq!(prompt.command_or_target, "src/a.rs");
        assert_eq!(prompt.summary, "Edit file");

        let ask = pending(
            r#"{"type":"control_request","request_id":"r3","request":{"subtype":"can_use_tool","tool_name":"AskUserQuestion","tool_use_id":"t3","input":{"questions":[{"question":"Pick one","header":"Choice","multiSelect":false,"options":[{"label":"Fast","description":"Small"},{"label":"Full"}]}]}}}"#,
        );
        let prompt = prompt_for(&ask, "s1", "Claude");
        assert_eq!(prompt.tool_name, "AskUserQuestion");
        assert_eq!(prompt.questions.len(), 1);
        assert_eq!(prompt.questions[0].question, "Pick one");
        assert_eq!(prompt.questions[0].header, "Choice");
        assert!(!prompt.questions[0].multi_select);
        assert_eq!(
            prompt.questions[0].options,
            vec!["Fast — Small".to_owned(), "Full".to_owned()]
        );
    }

    #[test]
    fn allow_echoes_exact_original_input() {
        let tool = pending(
            r#"{"type":"control_request","request_id":"req_1","request":{"subtype":"can_use_tool","tool_name":"Bash","tool_use_id":"t1","input":{"command":"git add .","timeout":120}}}"#,
        );
        let frame = allow_frame(&tool, &[]);
        assert_eq!(frame["type"], "control_response");
        assert_eq!(frame["response"]["subtype"], "success");
        assert_eq!(frame["response"]["request_id"], "req_1");
        assert_eq!(frame["response"]["response"]["behavior"], "allow");
        assert_eq!(frame["response"]["response"]["updatedInput"], tool.input);
    }

    #[test]
    fn ask_allow_carries_questions_and_answers() {
        let tool = pending(
            r#"{"type":"control_request","request_id":"r3","request":{"subtype":"can_use_tool","tool_name":"AskUserQuestion","tool_use_id":"t3","input":{"questions":[{"question":"Pick one","options":[{"label":"Fast"}]}]}}}"#,
        );
        let answers = vec![("Pick one".to_owned(), "Fast".to_owned())];
        let frame = decision_frame(&tool, PermissionDecision::AllowOnce, None, &answers);
        let updated = &frame["response"]["response"]["updatedInput"];
        assert_eq!(updated["answers"]["Pick one"], "Fast");
        assert_eq!(updated["questions"][0]["question"], "Pick one");
    }

    #[test]
    fn deny_and_error_frames_are_well_formed() {
        let tool = pending(
            r#"{"type":"control_request","request_id":"req_1","request":{"subtype":"can_use_tool","tool_name":"Bash","tool_use_id":"t1","input":{"command":"rm x"}}}"#,
        );
        let frame = deny_frame(&tool, Some("not now"));
        assert_eq!(frame["response"]["response"]["behavior"], "deny");
        assert_eq!(frame["response"]["response"]["message"], "not now");
        assert_eq!(frame["response"]["response"]["interrupt"], false);
        let frame = deny_frame(&tool, None);
        assert_eq!(frame["response"]["response"]["message"], "Denied by user");
        let frame = error_frame("req_9", "mystery_subtype");
        assert_eq!(frame["response"]["subtype"], "error");
        assert_eq!(frame["response"]["request_id"], "req_9");
        assert!(frame["response"]["error"]
            .as_str()
            .unwrap_or_default()
            .contains("mystery_subtype"));
    }

    #[test]
    fn unknown_subtype_and_cancel_parse() {
        let line = parse_control_line(
            r#"{"type":"control_request","request_id":"r9","request":{"subtype":"future_thing"}}"#,
        );
        assert_eq!(
            line,
            ControlLine::Unsupported {
                request_id: "r9".to_owned(),
                subtype: "future_thing".to_owned(),
            }
        );
        let line = parse_control_line(r#"{"type":"control_cancel_request","request_id":"r9"}"#);
        assert_eq!(
            line,
            ControlLine::Cancel {
                request_id: "r9".to_owned(),
            }
        );
        assert_eq!(
            parse_control_line(r#"{"type":"result","result":"ok"}"#),
            ControlLine::NotControl
        );
        assert_eq!(parse_control_line("not json"), ControlLine::NotControl);
    }
}

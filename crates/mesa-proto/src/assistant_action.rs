//! Strict parser for one assistant agent action (Mesa 17, `ARCHITECTURE.md` §27).
//!
//! The selected model drives the phone one action at a time. Whatever the
//! provider, a model without native tool calling answers in plain text, and that
//! text must be exactly one JSON object naming one action. A model with native
//! tool calls reaches the same [`AgentAction`] through [`action_from_tool`]. The
//! executor sees only the validated value, so both routes share every rule.
//!
//! Refused, with nothing echoed back: prose, fences, arrays (batches), repeated
//! keys, unknown actions, unknown keys (raw coordinates and selectors included),
//! wrongly typed values and empty, oversized or control-character text.

use serde_json::{json, Map, Value};

use crate::strict_json::{parse_strict_object, StrictJsonError};

/// Longest model reply accepted, in bytes. Larger replies are refused unparsed.
pub const MAX_ACTION_BYTES: usize = 8 * 1024;

/// Longest free-text field, in characters (a message body is the longest use).
pub const MAX_ACTION_TEXT_CHARS: usize = 2_000;

/// Longest app, label or recipient field, in characters.
pub const MAX_ACTION_NAME_CHARS: usize = 80;

/// Direction of one scroll.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AgentScroll {
    Up,
    Down,
}

/// One validated agent action. Control ids are scoped to one observation: an
/// action that names a control also names the observation it came from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AgentAction {
    /// Answer the person in place. Reads no screen and sends no input.
    Answer { text: String },
    /// Ask the person one question. Sends no input.
    Clarify { question: String },
    /// Read the foreground screen of the authorized app.
    Read,
    /// Find a visible label or text on the screen and highlight it.
    Find { text: String },
    /// Open a named installed app through the verified launcher path.
    Open { app: String },
    /// Tap one control of one observation.
    Tap { id: u32, observation: u64 },
    /// Scroll the foreground app once.
    Scroll { direction: AgentScroll },
    /// Type text. With `target`, the field is the control of that observation;
    /// without one, the field that has focus now.
    Type {
        text: String,
        target: Option<(u32, u64)>,
    },
    /// The Android Back key.
    Back,
    /// Hand a coding task to the selected Mesa project.
    Delegate { task: String },
    /// Check that a text is visible on a fresh read.
    Verify { text: String },
    /// Put a message into the composer without sending it. `recipient` is the
    /// visible thread title the draft is for.
    Draft {
        text: String,
        recipient: String,
        target: Option<(u32, u64)>,
    },
    /// Send the current draft. Needs the person's explicit instruction.
    Send,
    /// End the task with a short result.
    Finish { text: String },
}

impl AgentAction {
    /// The action's wire name.
    pub fn name(&self) -> &'static str {
        match self {
            Self::Answer { .. } => "answer",
            Self::Clarify { .. } => "clarify",
            Self::Read => "read",
            Self::Find { .. } => "find",
            Self::Open { .. } => "open",
            Self::Tap { .. } => "tap",
            Self::Scroll { .. } => "scroll",
            Self::Type { .. } => "type",
            Self::Back => "back",
            Self::Delegate { .. } => "delegate",
            Self::Verify { .. } => "verify",
            Self::Draft { .. } => "draft",
            Self::Send => "send",
            Self::Finish { .. } => "finish",
        }
    }

    /// Whether the action ends the model's turn without touching the phone.
    pub fn is_terminal(&self) -> bool {
        matches!(
            self,
            Self::Answer { .. } | Self::Clarify { .. } | Self::Finish { .. }
        )
    }

    /// Whether the action can change something on the phone or in a project.
    pub fn changes_state(&self) -> bool {
        matches!(
            self,
            Self::Open { .. }
                | Self::Tap { .. }
                | Self::Scroll { .. }
                | Self::Type { .. }
                | Self::Back
                | Self::Delegate { .. }
                | Self::Draft { .. }
                | Self::Send
        )
    }
}

/// Why a model reply or tool call was refused. Carries no model text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActionError {
    TooLarge,
    NotSingleObject,
    Malformed,
    UnknownField,
    MissingField,
    UnknownAction,
    BadField,
    BadText,
    DuplicateKey,
}

impl ActionError {
    /// The fixed line fed back to the model so it can correct itself.
    pub fn feedback(self) -> &'static str {
        match self {
            Self::TooLarge => "Reply too large. Answer with one short JSON object.",
            Self::NotSingleObject => {
                "Reply with exactly one JSON object and nothing else: no prose, fence or list."
            }
            Self::Malformed => "That was not valid JSON. Reply with one valid JSON object.",
            Self::UnknownField => {
                "That action has a key it does not allow. Coordinates are never accepted."
            }
            Self::MissingField => "A required key is missing for that action.",
            Self::UnknownAction => {
                "Unknown action. Use answer, clarify, read, find, open, tap, scroll, type, back, \
                 delegate, verify, draft, send or finish."
            }
            Self::BadField => "A value has the wrong type or is out of range.",
            Self::BadText => "A text value is empty, too long or has control characters.",
            Self::DuplicateKey => "A key appears twice. Send each key once.",
        }
    }
}

/// Parse one complete model reply. Anything that is not exactly one valid
/// object describing one allowed action is an error.
pub fn parse_agent_action(raw: &str) -> Result<AgentAction, ActionError> {
    if raw.len() > MAX_ACTION_BYTES {
        return Err(ActionError::TooLarge);
    }
    let map = parse_strict_object(raw).map_err(|err| match err {
        StrictJsonError::NotSingleObject => ActionError::NotSingleObject,
        StrictJsonError::Malformed => ActionError::Malformed,
        StrictJsonError::DuplicateKey => ActionError::DuplicateKey,
    })?;
    let name = match map.get("action") {
        None => return Err(ActionError::MissingField),
        Some(Value::String(name)) => name.clone(),
        Some(_) => return Err(ActionError::BadField),
    };
    build(&name, &map, &["action"])
}

/// Build an action from a native tool call: the tool name and its arguments.
pub fn action_from_tool(name: &str, arguments: &Value) -> Result<AgentAction, ActionError> {
    let map = match arguments {
        Value::Object(map) => map.clone(),
        Value::Null => Map::new(),
        _ => return Err(ActionError::BadField),
    };
    if arguments.to_string().len() > MAX_ACTION_BYTES {
        return Err(ActionError::TooLarge);
    }
    build(name, &map, &[])
}

fn build(name: &str, map: &Map<String, Value>, base: &[&str]) -> Result<AgentAction, ActionError> {
    let keys = |extra: &[&str]| -> Result<(), ActionError> {
        let allowed = |key: &String| base.contains(&key.as_str()) || extra.contains(&key.as_str());
        if map.keys().all(allowed) {
            Ok(())
        } else {
            Err(ActionError::UnknownField)
        }
    };
    let action = match name {
        "answer" => {
            keys(&["text"])?;
            AgentAction::Answer {
                text: text_of(map, "text", MAX_ACTION_TEXT_CHARS)?,
            }
        }
        "clarify" => {
            keys(&["question"])?;
            AgentAction::Clarify {
                question: text_of(map, "question", MAX_ACTION_TEXT_CHARS)?,
            }
        }
        "read" => {
            keys(&[])?;
            AgentAction::Read
        }
        "find" => {
            keys(&["text"])?;
            AgentAction::Find {
                text: text_of(map, "text", MAX_ACTION_NAME_CHARS)?,
            }
        }
        "open" => {
            keys(&["app"])?;
            AgentAction::Open {
                app: text_of(map, "app", MAX_ACTION_NAME_CHARS)?,
            }
        }
        "tap" => {
            keys(&["id", "observation"])?;
            AgentAction::Tap {
                id: u32_of(map, "id")?,
                observation: u64_of(map, "observation")?,
            }
        }
        "scroll" => {
            keys(&["direction"])?;
            let direction = match str_of(map, "direction")? {
                "up" => AgentScroll::Up,
                "down" => AgentScroll::Down,
                _ => return Err(ActionError::BadField),
            };
            AgentAction::Scroll { direction }
        }
        "type" => {
            keys(&["text", "id", "observation"])?;
            AgentAction::Type {
                text: text_of(map, "text", MAX_ACTION_TEXT_CHARS)?,
                target: target_of(map)?,
            }
        }
        "back" => {
            keys(&[])?;
            AgentAction::Back
        }
        "delegate" => {
            keys(&["task"])?;
            AgentAction::Delegate {
                task: text_of(map, "task", MAX_ACTION_TEXT_CHARS)?,
            }
        }
        "verify" => {
            keys(&["text"])?;
            AgentAction::Verify {
                text: text_of(map, "text", MAX_ACTION_TEXT_CHARS)?,
            }
        }
        "draft" => {
            keys(&["text", "recipient", "id", "observation"])?;
            AgentAction::Draft {
                text: text_of(map, "text", MAX_ACTION_TEXT_CHARS)?,
                recipient: text_of(map, "recipient", MAX_ACTION_NAME_CHARS)?,
                target: target_of(map)?,
            }
        }
        "send" => {
            keys(&[])?;
            AgentAction::Send
        }
        "finish" => {
            keys(&["text"])?;
            AgentAction::Finish {
                text: text_of(map, "text", MAX_ACTION_TEXT_CHARS)?,
            }
        }
        _ => return Err(ActionError::UnknownAction),
    };
    Ok(action)
}

/// `id` and `observation` come together or not at all.
fn target_of(map: &Map<String, Value>) -> Result<Option<(u32, u64)>, ActionError> {
    match (map.contains_key("id"), map.contains_key("observation")) {
        (false, false) => Ok(None),
        (true, true) => Ok(Some((u32_of(map, "id")?, u64_of(map, "observation")?))),
        _ => Err(ActionError::MissingField),
    }
}

fn u32_of(map: &Map<String, Value>, key: &str) -> Result<u32, ActionError> {
    let value = map.get(key).ok_or(ActionError::MissingField)?;
    value
        .as_u64()
        .and_then(|number| u32::try_from(number).ok())
        .ok_or(ActionError::BadField)
}

fn u64_of(map: &Map<String, Value>, key: &str) -> Result<u64, ActionError> {
    map.get(key)
        .ok_or(ActionError::MissingField)?
        .as_u64()
        .ok_or(ActionError::BadField)
}

fn str_of<'a>(map: &'a Map<String, Value>, key: &str) -> Result<&'a str, ActionError> {
    match map.get(key) {
        None => Err(ActionError::MissingField),
        Some(Value::String(text)) => Ok(text.as_str()),
        Some(_) => Err(ActionError::BadField),
    }
}

/// A bounded text. Newlines and tabs are kept for message bodies; other control
/// characters are refused.
fn text_of(map: &Map<String, Value>, key: &str, limit: usize) -> Result<String, ActionError> {
    let text = str_of(map, key)?.trim();
    let has_control = text
        .chars()
        .any(|ch| ch.is_control() && !matches!(ch, '\n' | '\t'));
    if text.is_empty() || text.chars().count() > limit || has_control {
        return Err(ActionError::BadText);
    }
    Ok(text.to_owned())
}

/// One tool: its name, what it does and the JSON schema of its arguments.
pub type ToolSpec = (&'static str, &'static str, Value);

fn spec(name: &'static str, about: &'static str, props: Value, need: &[&str]) -> ToolSpec {
    let schema = json!({
        "type": "object",
        "properties": props,
        "required": need,
        "additionalProperties": false,
    });
    (name, about, schema)
}

fn string_prop(about: &str) -> Value {
    json!({"type": "string", "description": about})
}

fn id_prop() -> Value {
    json!({"type": "integer", "minimum": 0, "description": "Control id."})
}

fn observation_prop() -> Value {
    json!({
        "type": "integer",
        "minimum": 0,
        "description": "The observation number the id came from.",
    })
}

/// The JSON schemas of the phone tools. Native tool calling and the
/// single-action prompt both read this list, so a model sees the same actions on
/// either route. Only tools the phone task needs are listed, and none takes a
/// coordinate.
pub fn phone_tool_specs() -> Vec<ToolSpec> {
    let none = json!({});
    vec![
        spec(
            "read",
            "Read the foreground app: its controls (with ids) and visible text.",
            none.clone(),
            &[],
        ),
        spec(
            "find",
            "Check whether a label or text is visible, and highlight it.",
            json!({"text": string_prop("The label or text to find.")}),
            &["text"],
        ),
        spec(
            "open",
            "Open an installed app by its name.",
            json!({"app": string_prop("The app's name.")}),
            &["app"],
        ),
        spec(
            "tap",
            "Tap one control from the latest observation.",
            json!({"id": id_prop(), "observation": observation_prop()}),
            &["id", "observation"],
        ),
        spec(
            "scroll",
            "Scroll the foreground app once.",
            json!({"direction": {"type": "string", "enum": ["up", "down"]}}),
            &["direction"],
        ),
        spec(
            "type",
            "Type text into a field: give id and observation, or neither for the focused one.",
            json!({
                "text": string_prop("The text to type."),
                "id": id_prop(),
                "observation": observation_prop(),
            }),
            &["text"],
        ),
        spec("back", "Press Back.", none.clone(), &[]),
        spec(
            "delegate",
            "Hand a coding task to the person's selected Mesa project.",
            json!({"task": string_prop("The coding task, in the person's words.")}),
            &["task"],
        ),
        spec(
            "verify",
            "Check that a text is visible on a fresh read of the screen.",
            json!({"text": string_prop("The text that should be visible.")}),
            &["text"],
        ),
        spec(
            "draft",
            "Put a message into the open conversation's composer without sending it.",
            json!({
                "text": string_prop("The message body."),
                "recipient": string_prop("The visible conversation title."),
                "id": id_prop(),
                "observation": observation_prop(),
            }),
            &["text", "recipient"],
        ),
        spec(
            "send",
            "Send the current draft. Works only right after the person asks to send it.",
            none,
            &[],
        ),
        spec(
            "answer",
            "Answer the person now. Use it for questions that need no screen.",
            json!({"text": string_prop("The answer.")}),
            &["text"],
        ),
        spec(
            "clarify",
            "Ask the person one short question when the request is unclear.",
            json!({"question": string_prop("The question.")}),
            &["question"],
        ),
        spec(
            "finish",
            "End the task with a short, true result.",
            json!({"text": string_prop("What was done or found.")}),
            &["text"],
        ),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_action_parses() {
        let cases = [
            (r#"{"action":"answer","text":"Twelve."}"#, "answer"),
            (
                r#"{"action":"clarify","question":"Which Dana?"}"#,
                "clarify",
            ),
            (r#"{"action":"read"}"#, "read"),
            (r#"{"action":"find","text":"Search"}"#, "find"),
            (r#"{"action":"open","app":"Notes"}"#, "open"),
            (r#"{"action":"tap","id":3,"observation":9}"#, "tap"),
            (r#"{"action":"scroll","direction":"down"}"#, "scroll"),
            (r#"{"action":"type","text":"local AI"}"#, "type"),
            (r#"{"action":"back"}"#, "back"),
            (r#"{"action":"delegate","task":"fix it"}"#, "delegate"),
            (r#"{"action":"verify","text":"Sent"}"#, "verify"),
            (
                r#"{"action":"draft","text":"hi","recipient":"Dana"}"#,
                "draft",
            ),
            (r#"{"action":"send"}"#, "send"),
            (r#"{"action":"finish","text":"Done."}"#, "finish"),
        ];
        for (raw, name) in cases {
            let action = parse_agent_action(raw).expect(raw);
            assert_eq!(action.name(), name);
        }
    }

    #[test]
    fn coordinates_batches_prose_and_duplicates_are_refused() {
        assert_eq!(
            parse_agent_action(r#"{"action":"tap","x":10,"y":20}"#),
            Err(ActionError::UnknownField)
        );
        assert_eq!(
            parse_agent_action(r#"[{"action":"read"},{"action":"back"}]"#),
            Err(ActionError::NotSingleObject)
        );
        assert_eq!(
            parse_agent_action("Tap the search box."),
            Err(ActionError::NotSingleObject)
        );
        assert_eq!(
            parse_agent_action("```json\n{\"action\":\"read\"}\n```"),
            Err(ActionError::NotSingleObject)
        );
        assert_eq!(
            parse_agent_action(r#"{"action":"tap","id":1,"id":2,"observation":1}"#),
            Err(ActionError::DuplicateKey)
        );
        assert_eq!(
            parse_agent_action(r#"{"action":"rm","path":"/"}"#),
            Err(ActionError::UnknownAction)
        );
    }

    #[test]
    fn a_tap_needs_its_observation_and_a_type_target_needs_both_keys() {
        assert_eq!(
            parse_agent_action(r#"{"action":"tap","id":1}"#),
            Err(ActionError::MissingField)
        );
        assert_eq!(
            parse_agent_action(r#"{"action":"type","text":"a","id":1}"#),
            Err(ActionError::MissingField)
        );
        assert_eq!(
            parse_agent_action(r#"{"action":"tap","id":-1,"observation":1}"#),
            Err(ActionError::BadField)
        );
        assert_eq!(
            parse_agent_action(r#"{"action":"type","text":"a","id":2,"observation":5}"#),
            Ok(AgentAction::Type {
                text: "a".to_owned(),
                target: Some((2, 5)),
            })
        );
    }

    #[test]
    fn text_is_bounded_and_keeps_newlines() {
        assert_eq!(
            parse_agent_action(r#"{"action":"answer","text":"  "}"#),
            Err(ActionError::BadText)
        );
        let long = format!(r#"{{"action":"answer","text":"{}"}}"#, "a".repeat(2_001));
        assert_eq!(parse_agent_action(&long), Err(ActionError::BadText));
        assert_eq!(
            parse_agent_action(r#"{"action":"answer","text":"a\u0007b"}"#),
            Err(ActionError::BadText)
        );
        assert_eq!(
            parse_agent_action(r#"{"action":"draft","text":"a\nb","recipient":"Dana"}"#),
            Ok(AgentAction::Draft {
                text: "a\nb".to_owned(),
                recipient: "Dana".to_owned(),
                target: None,
            })
        );
        let huge = format!(r#"{{"action":"answer","text":"{}"}}"#, "a".repeat(9_000));
        assert_eq!(parse_agent_action(&huge), Err(ActionError::TooLarge));
    }

    #[test]
    fn a_native_tool_call_reaches_the_same_action() {
        assert_eq!(
            action_from_tool("tap", &json!({"id": 4, "observation": 2})),
            Ok(AgentAction::Tap {
                id: 4,
                observation: 2
            })
        );
        assert_eq!(
            action_from_tool("read", &Value::Null),
            Ok(AgentAction::Read)
        );
        assert_eq!(
            action_from_tool("tap", &json!({"x": 1, "y": 2})),
            Err(ActionError::UnknownField)
        );
        assert_eq!(
            action_from_tool("tap", &json!("tap it")),
            Err(ActionError::BadField)
        );
    }

    #[test]
    fn the_tool_specs_name_exactly_the_parseable_actions() {
        let specs = phone_tool_specs();
        assert_eq!(specs.len(), 14);
        for (name, _, _) in specs {
            let args = match name {
                "tap" => json!({"id": 1, "observation": 1}),
                "find" | "verify" | "answer" | "finish" => json!({"text": "x"}),
                "open" => json!({"app": "x"}),
                "scroll" => json!({"direction": "up"}),
                "type" => json!({"text": "x"}),
                "delegate" => json!({"task": "x"}),
                "draft" => json!({"text": "x", "recipient": "y"}),
                "clarify" => json!({"question": "x"}),
                _ => json!({}),
            };
            assert!(action_from_tool(name, &args).is_ok(), "{name} parses");
        }
    }
}

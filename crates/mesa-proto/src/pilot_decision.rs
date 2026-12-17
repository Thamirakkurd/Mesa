//! Strict parser for one Pilot Live planner decision.
//!
//! Every planner, whatever its vendor or dialect, answers in plain text. That
//! text must be exactly one JSON object naming one action. [`parse_pilot_decision`]
//! is the only place that reads it: partial output, batches, free-form text,
//! unknown fields, raw coordinates and wrongly typed values are refused. The
//! refusal never echoes the model's text, so nothing it said reaches a log.

use serde_json::{Map, Value};

use crate::strict_json::{parse_strict_object, StrictJsonError};

/// Longest planner reply accepted, in bytes. Larger replies are refused unparsed.
pub const MAX_DECISION_BYTES: usize = 4 * 1024;

/// Longest free-text field (question, answer or done summary), in characters.
pub const MAX_DECISION_TEXT_CHARS: usize = 512;

/// Direction of one reviewed scroll.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScrollDirection {
    Up,
    Down,
}

/// One complete, validated planner decision.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PilotDecision {
    /// Tap the control with this id from the observation the planner saw.
    Tap { id: u32 },
    /// Scroll the foreground app once.
    Scroll { direction: ScrollDirection },
    /// Ask the user a question. Sends no input.
    Ask { question: String },
    /// Give the user an answer. Sends no input.
    Answer { text: String },
    /// Report the task as complete. Sends no input.
    Done { text: String },
}

/// Why a planner reply was refused. Carries no model text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DecisionError {
    /// Longer than [`MAX_DECISION_BYTES`].
    TooLarge,
    /// Not one top-level JSON object: an array (a batch), prose, a code fence or extra text.
    NotSingleObject,
    /// Not valid JSON, including an object cut off before its end.
    Malformed,
    /// A key outside the set allowed for the action. Coordinates, selectors
    /// and batch keys are all refused this way.
    UnknownField,
    /// A required key is absent.
    MissingField,
    /// The `action` value is not one of `tap`, `scroll`, `ask`, `answer` or `done`.
    UnknownAction,
    /// A value has the wrong JSON type or falls outside its allowed range.
    BadField,
    /// Empty text, text over [`MAX_DECISION_TEXT_CHARS`], or a control character.
    BadText,
    /// A key appears twice. Serde would silently keep the last value.
    DuplicateKey,
}

/// Parse one complete planner decision. Anything that is not exactly one valid
/// object describing one allowed action is an error.
pub fn parse_pilot_decision(raw: &str) -> Result<PilotDecision, DecisionError> {
    if raw.len() > MAX_DECISION_BYTES {
        return Err(DecisionError::TooLarge);
    }
    let map = parse_strict_object(raw).map_err(|err| match err {
        StrictJsonError::NotSingleObject => DecisionError::NotSingleObject,
        StrictJsonError::Malformed => DecisionError::Malformed,
        StrictJsonError::DuplicateKey => DecisionError::DuplicateKey,
    })?;
    let action = match map.get("action") {
        None => return Err(DecisionError::MissingField),
        Some(Value::String(name)) => name.as_str(),
        Some(_) => return Err(DecisionError::BadField),
    };
    let decision = match action {
        "tap" => {
            only_keys(&map, &["action", "id"])?;
            PilotDecision::Tap {
                id: required_u32(&map, "id")?,
            }
        }
        "scroll" => {
            only_keys(&map, &["action", "direction"])?;
            let direction = match required_str(&map, "direction")? {
                "up" => ScrollDirection::Up,
                "down" => ScrollDirection::Down,
                _ => return Err(DecisionError::BadField),
            };
            PilotDecision::Scroll { direction }
        }
        "ask" => {
            only_keys(&map, &["action", "question"])?;
            PilotDecision::Ask {
                question: required_text(&map, "question")?,
            }
        }
        "answer" => {
            only_keys(&map, &["action", "text"])?;
            PilotDecision::Answer {
                text: required_text(&map, "text")?,
            }
        }
        "done" => {
            only_keys(&map, &["action", "text"])?;
            PilotDecision::Done {
                text: required_text(&map, "text")?,
            }
        }
        _ => return Err(DecisionError::UnknownAction),
    };
    Ok(decision)
}

fn only_keys(map: &Map<String, Value>, allowed: &[&str]) -> Result<(), DecisionError> {
    if map.keys().all(|key| allowed.contains(&key.as_str())) {
        Ok(())
    } else {
        Err(DecisionError::UnknownField)
    }
}

fn required_u32(map: &Map<String, Value>, key: &str) -> Result<u32, DecisionError> {
    let value = map.get(key).ok_or(DecisionError::MissingField)?;
    value
        .as_u64()
        .and_then(|number| u32::try_from(number).ok())
        .ok_or(DecisionError::BadField)
}

fn required_str<'a>(map: &'a Map<String, Value>, key: &str) -> Result<&'a str, DecisionError> {
    match map.get(key) {
        None => Err(DecisionError::MissingField),
        Some(Value::String(text)) => Ok(text.as_str()),
        Some(_) => Err(DecisionError::BadField),
    }
}

fn required_text(map: &Map<String, Value>, key: &str) -> Result<String, DecisionError> {
    let trimmed = required_str(map, key)?.trim();
    let too_long = trimmed.chars().count() > MAX_DECISION_TEXT_CHARS;
    let has_control = trimmed
        .chars()
        .any(|ch| ch.is_control() && !matches!(ch, '\n' | '\t'));
    if trimmed.is_empty() || too_long || has_control {
        return Err(DecisionError::BadText);
    }
    Ok(trimmed.to_owned())
}

#[cfg(test)]
mod tests {
    use super::{
        parse_pilot_decision, DecisionError, PilotDecision, ScrollDirection, MAX_DECISION_BYTES,
    };

    #[test]
    fn each_allowed_action_parses() {
        assert_eq!(
            parse_pilot_decision(r#"{"action":"tap","id":3}"#),
            Ok(PilotDecision::Tap { id: 3 })
        );
        assert_eq!(
            parse_pilot_decision(r#"  {"action":"scroll","direction":"down"}  "#),
            Ok(PilotDecision::Scroll {
                direction: ScrollDirection::Down
            })
        );
        assert_eq!(
            parse_pilot_decision(r#"{"action":"scroll","direction":"up"}"#),
            Ok(PilotDecision::Scroll {
                direction: ScrollDirection::Up
            })
        );
        assert_eq!(
            parse_pilot_decision(r#"{"action":"ask","question":"Which folder?"}"#),
            Ok(PilotDecision::Ask {
                question: "Which folder?".into()
            })
        );
        assert_eq!(
            parse_pilot_decision(r#"{"action":"answer","text":"Trip notes is visible."}"#),
            Ok(PilotDecision::Answer {
                text: "Trip notes is visible.".into()
            })
        );
        assert_eq!(
            parse_pilot_decision(r#"{"action":"done","text":"Finished."}"#),
            Ok(PilotDecision::Done {
                text: "Finished.".into()
            })
        );
    }

    #[test]
    fn batches_prose_fences_and_partial_output_are_refused() {
        assert_eq!(
            parse_pilot_decision(r#"[{"action":"tap","id":1},{"action":"tap","id":2}]"#),
            Err(DecisionError::NotSingleObject)
        );
        assert_eq!(
            parse_pilot_decision("Tap item 1"),
            Err(DecisionError::NotSingleObject)
        );
        assert_eq!(
            parse_pilot_decision("```json\n{\"action\":\"tap\",\"id\":1}\n```"),
            Err(DecisionError::NotSingleObject)
        );
        assert!(parse_pilot_decision(r#"{"action":"tap","id":1"#).is_err());
        assert_eq!(
            parse_pilot_decision(r#"{"action":"tap","id":1} {"action":"tap","id":2}"#),
            Err(DecisionError::Malformed)
        );
        assert_eq!(
            parse_pilot_decision(""),
            Err(DecisionError::NotSingleObject)
        );
    }

    #[test]
    fn raw_coordinates_selectors_and_extra_keys_are_unknown_fields() {
        assert_eq!(
            parse_pilot_decision(r#"{"action":"tap","x":10,"y":20}"#),
            Err(DecisionError::UnknownField)
        );
        assert_eq!(
            parse_pilot_decision(r#"{"action":"tap","id":1,"selector":"Downloads"}"#),
            Err(DecisionError::UnknownField)
        );
        assert_eq!(
            parse_pilot_decision(r#"{"action":"tap","id":1,"batch":[]}"#),
            Err(DecisionError::UnknownField)
        );
        assert_eq!(
            parse_pilot_decision(r#"{"action":"done","text":"ok","command":"input tap 1 1"}"#),
            Err(DecisionError::UnknownField)
        );
    }

    #[test]
    fn unknown_actions_are_refused_before_their_fields() {
        assert_eq!(
            parse_pilot_decision(r#"{"action":"shell","command":"ls"}"#),
            Err(DecisionError::UnknownAction)
        );
        assert_eq!(
            parse_pilot_decision(r#"{"action":"input","text":"hi"}"#),
            Err(DecisionError::UnknownAction)
        );
        assert_eq!(
            parse_pilot_decision(r#"{"action":"tap"}"#),
            Err(DecisionError::MissingField)
        );
        assert_eq!(
            parse_pilot_decision(r#"{"id":1}"#),
            Err(DecisionError::MissingField)
        );
        assert_eq!(
            parse_pilot_decision(r#"{"action":7,"id":1}"#),
            Err(DecisionError::BadField)
        );
    }

    #[test]
    fn ids_must_be_whole_numbers_in_range() {
        for raw in [
            r#"{"action":"tap","id":1.0}"#,
            r#"{"action":"tap","id":-1}"#,
            r#"{"action":"tap","id":"3"}"#,
            r#"{"action":"tap","id":null}"#,
            r#"{"action":"tap","id":4294967296}"#,
        ] {
            assert_eq!(
                parse_pilot_decision(raw),
                Err(DecisionError::BadField),
                "{raw}"
            );
        }
    }

    #[test]
    fn scroll_direction_is_closed() {
        assert_eq!(
            parse_pilot_decision(r#"{"action":"scroll","direction":"left"}"#),
            Err(DecisionError::BadField)
        );
    }

    #[test]
    fn text_fields_are_bounded_and_clean() {
        assert_eq!(
            parse_pilot_decision(r#"{"action":"done","text":"   "}"#),
            Err(DecisionError::BadText)
        );
        let long = "a".repeat(513);
        assert_eq!(
            parse_pilot_decision(&format!(r#"{{"action":"done","text":"{long}"}}"#)),
            Err(DecisionError::BadText)
        );
        assert_eq!(
            parse_pilot_decision("{\"action\":\"done\",\"text\":\"bell\\u0007\"}"),
            Err(DecisionError::BadText)
        );
    }

    #[test]
    fn a_repeated_key_is_refused_not_last_wins() {
        assert_eq!(
            parse_pilot_decision(r#"{"action":"tap","id":1,"id":2}"#),
            Err(DecisionError::DuplicateKey)
        );
        assert_eq!(
            parse_pilot_decision(r#"{"action":"tap","action":"scroll","id":1}"#),
            Err(DecisionError::DuplicateKey)
        );
    }

    #[test]
    fn oversized_replies_are_refused_unparsed() {
        let padding = "a".repeat(MAX_DECISION_BYTES);
        let raw = format!(r#"{{"action":"ask","question":"{padding}"}}"#);
        assert_eq!(parse_pilot_decision(&raw), Err(DecisionError::TooLarge));
    }
}

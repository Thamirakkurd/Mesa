//! Review format for one Pilot Live plan.
//!
//! The planner answers the first request for a session with exactly one JSON
//! object, for example:
//!
//! ```text
//! {"steps":[{"tap":"Library"},{"tap":"Downloads"}],"check":"Trip notes"}
//! ```
//!
//! `steps` holds up to [`MAX_REVIEW_STEPS`] single-key objects: `{"tap":label}`
//! or `{"scroll":"up"|"down"}`. `check` is an optional text the final screen
//! must show in plain text. Anything else is refused, including repeated keys
//! (at any depth), unknown keys, prose, fences and coordinates. A parsed plan
//! authorizes nothing: the user reviews it and presses Run.

use serde_json::Value;

use crate::pilot_decision::ScrollDirection;
use crate::pilot_live::validate_live_label;
use crate::strict_json::{parse_strict_object, StrictJsonError};

/// Most steps one reviewed plan may hold.
pub const MAX_REVIEW_STEPS: usize = 8;

/// Longest review reply accepted, in bytes. Larger replies are refused unparsed.
pub const MAX_REVIEW_BYTES: usize = 4 * 1024;

/// One reviewed navigation step.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReviewStep {
    /// Tap the control whose label is exactly this text.
    Tap { label: String },
    /// Scroll the foreground app once.
    Scroll { direction: ScrollDirection },
}

/// One complete, validated plan. `check` is the text the last screen must show.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PilotReview {
    pub steps: Vec<ReviewStep>,
    pub check: Option<String>,
}

/// Why a review reply was refused. Carries no model text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReviewError {
    /// Longer than [`MAX_REVIEW_BYTES`].
    TooLarge,
    /// Not one top-level JSON object.
    NotSingleObject,
    /// Not valid JSON, or text after the object.
    Malformed,
    /// A key appears twice at some depth.
    DuplicateKey,
    /// A key outside `steps` and `check`, or inside a step other than `tap`/`scroll`.
    UnknownField,
    /// `steps` is absent, or the plan has neither steps nor a check.
    MissingField,
    /// More than [`MAX_REVIEW_STEPS`] steps.
    TooManySteps,
    /// A step is not a single-key `tap` or `scroll` object.
    BadStep,
    /// A label or check text is empty or longer than 64 characters.
    BadLabel,
    /// A value has the wrong JSON type, or a scroll direction is not up or down.
    BadField,
}

/// Parse one review reply into a validated plan.
pub fn parse_pilot_review(raw: &str) -> Result<PilotReview, ReviewError> {
    if raw.len() > MAX_REVIEW_BYTES {
        return Err(ReviewError::TooLarge);
    }
    let map = parse_strict_object(raw).map_err(|err| match err {
        StrictJsonError::NotSingleObject => ReviewError::NotSingleObject,
        StrictJsonError::Malformed => ReviewError::Malformed,
        StrictJsonError::DuplicateKey => ReviewError::DuplicateKey,
    })?;
    if !map
        .keys()
        .all(|key| matches!(key.as_str(), "steps" | "check"))
    {
        return Err(ReviewError::UnknownField);
    }
    let Some(steps_value) = map.get("steps") else {
        return Err(ReviewError::MissingField);
    };
    let Value::Array(items) = steps_value else {
        return Err(ReviewError::BadField);
    };
    if items.len() > MAX_REVIEW_STEPS {
        return Err(ReviewError::TooManySteps);
    }
    let steps = items
        .iter()
        .map(parse_step)
        .collect::<Result<Vec<_>, ReviewError>>()?;
    let check = match map.get("check") {
        None | Some(Value::Null) => None,
        Some(Value::String(text)) => Some(parse_label(text)?),
        Some(_) => return Err(ReviewError::BadField),
    };
    if steps.is_empty() && check.is_none() {
        return Err(ReviewError::MissingField);
    }
    Ok(PilotReview { steps, check })
}

fn parse_step(item: &Value) -> Result<ReviewStep, ReviewError> {
    let Value::Object(map) = item else {
        return Err(ReviewError::BadStep);
    };
    // Two action keys in one step are one malformed step; any other extra key
    // is an unknown field.
    if map.len() > 1 {
        let only_actions = map.keys().all(|key| key == "tap" || key == "scroll");
        return Err(if only_actions {
            ReviewError::BadStep
        } else {
            ReviewError::UnknownField
        });
    }
    let mut entries = map.iter();
    match (entries.next(), entries.next()) {
        (Some((key, Value::String(text))), None) if key == "tap" => Ok(ReviewStep::Tap {
            label: parse_label(text)?,
        }),
        (Some((key, Value::String(text))), None) if key == "scroll" => match text.as_str() {
            "up" => Ok(ReviewStep::Scroll {
                direction: ScrollDirection::Up,
            }),
            "down" => Ok(ReviewStep::Scroll {
                direction: ScrollDirection::Down,
            }),
            _ => Err(ReviewError::BadField),
        },
        (Some((key, _)), None) if key == "tap" || key == "scroll" => Err(ReviewError::BadField),
        (Some(_), _) => Err(ReviewError::UnknownField),
        _ => Err(ReviewError::BadStep),
    }
}

/// A label or check text, taken literally after whitespace is collapsed. Empty
/// and over-long text (more than 64 characters) are refused.
fn parse_label(text: &str) -> Result<String, ReviewError> {
    validate_live_label(text).map_err(|_| ReviewError::BadLabel)
}

#[cfg(test)]
mod tests {
    use super::{parse_pilot_review, PilotReview, ReviewError, ReviewStep, MAX_REVIEW_STEPS};
    use crate::pilot_decision::ScrollDirection;

    #[test]
    fn a_plan_with_taps_a_scroll_and_a_check_parses() {
        let raw = concat!(
            r#"{"steps":[{"tap":"Library"},{"tap":"Downloads"},"#,
            r#"{"scroll":"down"}],"check":"Trip notes"}"#
        );
        assert_eq!(
            parse_pilot_review(raw),
            Ok(PilotReview {
                steps: vec![
                    ReviewStep::Tap {
                        label: "Library".into()
                    },
                    ReviewStep::Tap {
                        label: "Downloads".into()
                    },
                    ReviewStep::Scroll {
                        direction: ScrollDirection::Down
                    },
                ],
                check: Some("Trip notes".into()),
            })
        );
    }

    #[test]
    fn a_check_alone_is_a_plan_and_an_empty_plan_is_not() {
        assert_eq!(
            parse_pilot_review(r#"{"steps":[],"check":"Trip notes"}"#)
                .map(|review| review.steps.len()),
            Ok(0)
        );
        assert_eq!(
            parse_pilot_review(r#"{"steps":[]}"#),
            Err(ReviewError::MissingField)
        );
    }

    #[test]
    fn at_most_eight_steps_are_accepted() {
        let step = r#"{"tap":"Row"}"#;
        let eight = format!(r#"{{"steps":[{}]}}"#, [step; MAX_REVIEW_STEPS].join(","));
        assert_eq!(
            parse_pilot_review(&eight).map(|review| review.steps.len()),
            Ok(MAX_REVIEW_STEPS)
        );
        let nine = format!(
            r#"{{"steps":[{}]}}"#,
            [step; MAX_REVIEW_STEPS + 1].join(",")
        );
        assert_eq!(parse_pilot_review(&nine), Err(ReviewError::TooManySteps));
    }

    #[test]
    fn repeated_keys_anywhere_are_refused() {
        assert_eq!(
            parse_pilot_review(r#"{"steps":[],"steps":[{"tap":"a"}]}"#),
            Err(ReviewError::DuplicateKey)
        );
        assert_eq!(
            parse_pilot_review(r#"{"steps":[{"tap":"a","tap":"b"}]}"#),
            Err(ReviewError::DuplicateKey)
        );
    }

    #[test]
    fn unknown_fields_and_coordinates_are_refused() {
        assert_eq!(
            parse_pilot_review(r#"{"steps":[],"check":"x","plan":"y"}"#),
            Err(ReviewError::UnknownField)
        );
        assert_eq!(
            parse_pilot_review(r#"{"steps":[{"tap":"a","x":1}]}"#),
            Err(ReviewError::UnknownField)
        );
        assert_eq!(
            parse_pilot_review(r#"{"steps":[{"id":3}]}"#),
            Err(ReviewError::UnknownField)
        );
    }

    #[test]
    fn scroll_direction_and_step_shape_are_closed() {
        assert_eq!(
            parse_pilot_review(r#"{"steps":[{"scroll":"left"}]}"#),
            Err(ReviewError::BadField)
        );
        assert_eq!(
            parse_pilot_review(r#"{"steps":[{"tap":"a","scroll":"up"}]}"#),
            Err(ReviewError::BadStep)
        );
        assert_eq!(
            parse_pilot_review(r#"{"steps":["tap a"]}"#),
            Err(ReviewError::BadStep)
        );
    }

    #[test]
    fn labels_are_bounded() {
        assert_eq!(
            parse_pilot_review(r#"{"steps":[{"tap":"   "}]}"#),
            Err(ReviewError::BadLabel)
        );
        let long = "a".repeat(65);
        assert_eq!(
            parse_pilot_review(&format!(r#"{{"steps":[{{"tap":"{long}"}}]}}"#)),
            Err(ReviewError::BadLabel)
        );
    }

    #[test]
    fn prose_fences_and_batches_are_not_a_plan() {
        assert_eq!(
            parse_pilot_review("Open Library first"),
            Err(ReviewError::NotSingleObject)
        );
        assert_eq!(
            parse_pilot_review("```json\n{\"steps\":[]}\n```"),
            Err(ReviewError::NotSingleObject)
        );
        assert_eq!(
            parse_pilot_review(r#"{"steps":[{"tap":"a"}]} {"steps":[]}"#),
            Err(ReviewError::Malformed)
        );
    }
}

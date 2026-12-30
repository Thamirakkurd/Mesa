//! `run_actions`: one batched sequence of input steps.
//!
//! Each action is a one-key object naming an input tool and carrying that
//! tool's arguments (`{"tap":{"ref_id":"e3"}}`, `{"press_key":"BACK"}`,
//! `{"draw_path":[[x,y],...]}`) or a host-side pause (`{"wait":300}`).
//! Batch-level `display_id` / `from_screenshot` are inherited by every
//! action that does not set its own; per-action `screenshot_after` /
//! `snapshot_after` are dropped because verification is batch-level.

use serde_json::{json, Value};

/// Most actions in one `run_actions` call.
pub(super) const MAX_ACTIONS: usize = 60;
/// Longest single `wait` action in milliseconds.
pub(super) const MAX_WAIT_MS: u64 = 10_000;

/// Input tools a batch may run.
const ACTION_TOOLS: [&str; 6] = [
    "tap",
    "long_press",
    "swipe",
    "draw_path",
    "type_text",
    "press_key",
];

/// Per-action keys that only make sense once, at batch level.
const BATCH_ONLY_KEYS: [&str; 4] = [
    "screenshot_after",
    "snapshot_after",
    "settle_ms",
    "verify_after",
];

/// One parsed batch step.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Action {
    /// An input tool name plus its argument object.
    Input { tool: String, args: Value },
    /// Host-side pause in milliseconds (clamped to [`MAX_WAIT_MS`]).
    Wait(u64),
    /// Open an app, or wait until something is on the screen: a tool plus its arguments.
    Step { tool: &'static str, args: Value },
    /// A short phrase for the person holding the phone.
    ShowText(super::prompt::Prompt),
    /// Watch for a visual cue and send at most one gesture locally.
    React(super::reaction::Reaction),
}

/// Parse and validate a whole `run_actions` argument object up front, so
/// a malformed action never runs after earlier ones already acted.
pub(super) fn parse_actions(args: &Value) -> Result<Vec<Action>, String> {
    let Some(items) = args.get("actions").and_then(Value::as_array) else {
        return Err("run_actions requires actions: [{\"tap\":{...}}, ...]".to_owned());
    };
    if items.is_empty() {
        return Err("run_actions needs at least one action".to_owned());
    }
    if items.len() > MAX_ACTIONS {
        return Err(format!(
            "run_actions accepts at most {MAX_ACTIONS} actions; split the batch"
        ));
    }
    let inherited = [
        ("display_id", args.get("display_id")),
        ("from_screenshot", args.get("from_screenshot")),
    ];
    items
        .iter()
        .enumerate()
        .map(|(index, item)| {
            parse_action(item, &inherited).map_err(|err| format!("action {}: {err}", index + 1))
        })
        .collect()
}

/// One action object -> [`Action`].
fn parse_action(item: &Value, inherited: &[(&str, Option<&Value>)]) -> Result<Action, String> {
    let Some(object) = item.as_object() else {
        return Err("must be an object such as {\"tap\":{\"ref_id\":\"e3\"}}".to_owned());
    };
    let mut entries = object.iter();
    let (Some((key, value)), None) = (entries.next(), entries.next()) else {
        return Err("must have exactly one key naming the action".to_owned());
    };
    if key == "show_text" {
        if inherited[0].1.and_then(Value::as_u64).unwrap_or(0) != 0 {
            return Err("show_text is available on the main display only".to_owned());
        }
        let args = match value {
            Value::String(text) => json!({"text": text}),
            _ => value.clone(),
        };
        return super::prompt::Prompt::parse(&args).map(Action::ShowText);
    }
    if key == "react" {
        return super::reaction::Reaction::parse(value).map(Action::React);
    }
    if key == "wait" || key == "wait_ms" {
        let ms = value
            .as_u64()
            .or_else(|| value.get("ms").and_then(Value::as_u64))
            .ok_or_else(|| "wait takes milliseconds, e.g. {\"wait\":300}".to_owned())?;
        return Ok(Action::Wait(ms.min(MAX_WAIT_MS)));
    }
    let step = match key.as_str() {
        "launch_app" => Some(("launch_app", "package")),
        "wait_for" | "wait_for_ui" => Some(("wait_for_ui", "text_or_id")),
        _ => None,
    };
    if let Some((tool, needed)) = step {
        let mut args = match value {
            Value::String(text) => json!({ needed: text }),
            Value::Object(_) => value.clone(),
            _ => json!({}),
        };
        if args.get(needed).and_then(Value::as_str).is_none() {
            return Err(format!("{key} takes a text, e.g. {{\"{key}\":\"...\"}}"));
        }
        if let Some(map) = args.as_object_mut() {
            for name in BATCH_ONLY_KEYS {
                map.remove(name);
            }
            if let (_, Some(display)) = inherited[0] {
                map.entry("display_id").or_insert_with(|| display.clone());
            }
        }
        return Ok(Action::Step { tool, args });
    }
    if !ACTION_TOOLS.contains(&key.as_str()) {
        return Err(format!(
            "unknown action {key}; use one of {}, show_text, launch_app, wait_for, wait, react",
            ACTION_TOOLS.join(", ")
        ));
    }
    let mut args = match (key.as_str(), value) {
        (_, Value::Object(map)) => Value::Object(map.clone()),
        ("press_key", Value::String(name)) => json!({ "key": name }),
        ("type_text", Value::String(text)) => json!({ "text": text }),
        ("draw_path", Value::Array(_)) => json!({ "points": value }),
        _ => return Err(format!("{key} takes an object of its tool arguments")),
    };
    if let Some(map) = args.as_object_mut() {
        for name in BATCH_ONLY_KEYS {
            map.remove(name);
        }
        let defaults = inherited
            .iter()
            .filter_map(|(name, value)| value.map(|value| (*name, value)));
        for (name, value) in defaults {
            map.entry(name).or_insert_with(|| value.clone());
        }
    }
    if let Some(svg) = args.get("svg").and_then(Value::as_str) {
        crate::pilot::input::parse_box(&args)?;
        crate::pilot::svg::strokes(svg, (0, 0), (1000, 1000))?;
    }
    Ok(Action::Input {
        tool: key.clone(),
        args,
    })
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::{parse_actions, Action, MAX_ACTIONS, MAX_WAIT_MS};

    #[test]
    fn actions_parse_shorthands_and_inherit_batch_options() {
        let actions = parse_actions(&json!({
            "display_id": 2,
            "from_screenshot": true,
            "actions": [
                {"tap": {"ref_id": "e3", "screenshot_after": true}},
                {"press_key": "BACK"},
                {"type_text": "hi"},
                {"draw_path": [[1, 2], [3, 4]]},
                {"swipe": {"x1": 0, "y1": 0, "x2": 5, "y2": 5, "display_id": 0}},
                {"wait": 250},
                {"wait": {"ms": 99_999}},
            ],
        }))
        .expect("actions");
        assert_eq!(actions.len(), 7);
        assert_eq!(
            actions[0],
            Action::Input {
                tool: "tap".to_owned(),
                args: json!({"ref_id": "e3", "display_id": 2, "from_screenshot": true}),
            }
        );
        assert_eq!(
            actions[1],
            Action::Input {
                tool: "press_key".to_owned(),
                args: json!({"key": "BACK", "display_id": 2, "from_screenshot": true}),
            }
        );
        match &actions[3] {
            Action::Input { tool, args } => {
                assert_eq!(tool, "draw_path");
                assert_eq!(args["points"], json!([[1, 2], [3, 4]]));
            }
            _ => panic!("draw_path parsed as a wait"),
        }
        // An action's own display_id wins over the batch default.
        match &actions[4] {
            Action::Input { args, .. } => assert_eq!(args["display_id"], 0),
            _ => panic!("swipe parsed as a wait"),
        }
        assert_eq!(actions[5], Action::Wait(250));
        assert_eq!(actions[6], Action::Wait(MAX_WAIT_MS));
    }

    #[test]
    fn a_batch_can_open_an_app_and_wait_for_it() {
        let actions = parse_actions(&json!({"actions": [
            {"launch_app": "com.example.paint"},
            {"wait_for": "New drawing"},
            {"wait_for": {"text_or_id": "Save", "timeout_sec": 3}},
            {"draw_path": {"svg": "M0 0h9", "box": [10, 20, 300, 300]}},
        ]}))
        .expect("actions");
        let step = |tool, args| Action::Step { tool, args };
        assert_eq!(
            actions[..3],
            [
                step("launch_app", json!({"package": "com.example.paint"})),
                step("wait_for_ui", json!({"text_or_id": "New drawing"})),
                step(
                    "wait_for_ui",
                    json!({"text_or_id": "Save", "timeout_sec": 3})
                ),
            ]
        );
        for bad in [
            json!({"launch_app": 3}),
            json!({"wait_for": {}}),
            json!({"draw_path": {"svg": "M0 0h9"}}),
            json!({"draw_path": {"svg": "0 0", "box": [0, 0, 99, 99]}}),
        ] {
            assert!(parse_actions(&json!({ "actions": [{"wait": 1}, bad] })).is_err());
        }
    }

    #[test]
    fn malformed_batches_are_rejected_before_anything_runs() {
        assert!(parse_actions(&json!({})).is_err());
        assert!(parse_actions(&json!({"actions": []})).is_err());
        let too_many: Vec<_> = (0..=MAX_ACTIONS).map(|_| json!({"wait": 1})).collect();
        assert!(parse_actions(&json!({ "actions": too_many })).is_err());
        let unknown = parse_actions(&json!({"actions": [{"wait": 1}, {"install_apk": {}}]}))
            .expect_err("unknown action");
        assert!(
            unknown.starts_with("action 2: unknown action install_apk"),
            "{unknown}"
        );
        assert!(parse_actions(&json!({"actions": [{"tap": {}, "swipe": {}}]})).is_err());
        assert!(parse_actions(&json!({"actions": [{"tap": 3}]})).is_err());
        assert!(parse_actions(&json!({"actions": ["tap"]})).is_err());
        assert!(parse_actions(&json!({"actions": [{"wait": "soon"}]})).is_err());
    }
}

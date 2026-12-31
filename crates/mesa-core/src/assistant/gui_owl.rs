//! Native screenshot-first prompt and `<tool_call>` parser for GUI-Owl-1.5
//! mobile agents (`mobile_use`, normalized `0..=1000` coordinates).
//!
//! Unlike general text LLMs that use Mesa's compact UI-tree label DSL in
//! [`super::compact`], GUI-Owl-1.5 checkpoints are post-trained directly on
//! raw screenshots and `<tool_call>{"name": "mobile_use", ...}</tool_call>`
//! actions. Keeping the exact training schema and response format lets the
//! on-device model use its visual grounding directly.

use serde_json::Value;

use super::commands::{parse_command_line, AssistantCmd, CoordSpace};

/// Official GUI-Owl-1.5 `mobile_use` system prompt (normalized 1000x1000 grid).
pub const SYSTEM_PROMPT: &str = r#"# Tools

You may call one or more functions to assist with the user query.

You are provided with function signatures within <tools></tools> XML tags:
<tools>
{"type": "function", "function": {"name_for_human": "mobile_use", "name": "mobile_use", "description": "Use a touchscreen to interact with a mobile device, and take screenshots.\n* This is an interface to a mobile device with touchscreen. You can perform actions like clicking, typing, swiping, etc.\n* Some applications may take time to start or process actions, so you may need to wait and take successive screenshots to see the results of your actions.\n* The screen's resolution is 1000x1000.\n* Make sure to click any buttons, links, icons, etc with the cursor tip in the center of the element. Don't click boxes on their edges unless asked.", "parameters": {"properties": {"action": {"description": "The action to perform. The available actions are:\n* `key`: Perform a key event on the mobile device.\n    - This supports adb's `keyevent` syntax.\n    - Examples: \"volume_up\", \"volume_down\", \"power\", \"camera\", \"clear\".\n* `click`: Click the point on the screen with coordinate (x, y).\n* `long_press`: Press the point on the screen with coordinate (x, y) for specified seconds.\n* `swipe`: Swipe from the starting point with coordinate (x, y) to the end point with coordinates2 (x2, y2).\n* `type`: Input the specified text into the activated input box.\n* `system_button`: Press the system button.\n* `open`: Open an app on the device.\n* `wait`: Wait specified seconds for the change to happen.\n* `answer`: Terminate the current task and output the answer.\n* `interact`: Resolve the blocking window by interacting with the user.\n* `terminate`: Terminate the current task and report its completion status.", "enum": ["key", "click", "long_press", "swipe", "type", "system_button", "open", "wait", "answer", "interact", "terminate"], "type": "string"}, "coordinate": {"description": "(x, y): The x (pixels from the left edge) and y (pixels from the top edge) coordinates to move the mouse to. Required only by `action=click`, `action=long_press`, and `action=swipe`.", "type": "array"}, "coordinate2": {"description": "(x, y): The x (pixels from the left edge) and y (pixels from the top edge) coordinates to move the mouse to. Required only by `action=swipe`.", "type": "array"}, "text": {"description": "Required only by `action=key`, `action=type`, `action=open`, `action=answer`,and `action=interact`.", "type": "string"}, "time": {"description": "The seconds to wait. Required only by `action=long_press` and `action=wait`.", "type": "number"}, "button": {"description": "Back means returning to the previous interface, Home means returning to the desktop, Menu means opening the application background menu, and Enter means pressing the enter. Required only by `action=system_button`", "enum": ["Back", "Home", "Menu", "Enter"], "type": "string"}, "status": {"description": "The status of the task. Required only by `action=terminate`.", "type": "string", "enum": ["success", "failure"]}}, "required": ["action"], "type": "object"}, "args_format": "Format the arguments as a JSON object."}}
</tools>

For each function call, return a json object with function name and arguments within <tool_call></tool_call> XML tags:
<tool_call>
{"name": <function-name>, "arguments": <args-json-object>}
</tool_call>

# Response format

Response format for every step:
1) Action: a short imperative describing what to do in the UI.
2) A single <tool_call>...</tool_call> block containing only the JSON: {"name": <function-name>, "arguments": <args-json-object>}.

Rules:
- Output exactly in the order: Action, <tool_call>.
- Be brief: one sentence for Action.
- Do not output anything else outside those two parts.
- If finishing, use action=terminate in the tool call."#;

/// Feedback fed back when the model forgets `<tool_call>` or emits broken JSON.
pub const FORMAT_RETRY_HINT: &str =
    "Your previous response could not be parsed. Reply again for the same screenshot and output \
     exactly: Action: <one short sentence> followed by a single <tool_call>...</tool_call> block \
     containing valid JSON with keys \"name\" and \"arguments\".";

const TOOL_CALL_OPEN: &str = "<tool_call>";
const TOOL_CALL_CLOSE: &str = "</tool_call>";
const DEFAULT_SWIPE_MS: u32 = 400;
const DEFAULT_LONG_PRESS_MS: u32 = 800;
const DEFAULT_WAIT_MS: u32 = 2000;
const MAX_STEPS_KEPT: usize = 20;

/// Whether this local GGUF file name belongs to the GUI-Owl model family.
pub fn is_gui_owl_model(model: &str) -> bool {
    let lower = model.to_ascii_lowercase();
    lower.contains("gui-owl") || lower.contains("gui_owl") || lower.contains("guiowl")
}

/// Build the per-turn user message matching GUI-Owl-1.5's mobile training prompt.
pub fn user_prompt(
    instruction: &str,
    previous_actions: &[String],
    earlier: &str,
    note: &str,
    can_act: bool,
    own_sheet: bool,
) -> String {
    let mut out = String::from(
        "Please generate the next move according to the UI screenshot, instruction and previous actions.\n\nInstruction: ",
    );
    out.push_str(instruction.trim());
    if !earlier.trim().is_empty() {
        out.push_str("\nPrevious task: ");
        out.push_str(earlier.trim());
    }
    if !can_act {
        out.push_str(
            "\nMode: Read-only. Do not tap, swipe, type, or open apps; use action=\"answer\" to reply from the screenshot.",
        );
    } else if own_sheet {
        out.push_str(
            "\nCurrent screen: Mesa Assistant overlay (no target app is open yet). Use action=\"open\" with the app name first.",
        );
    }
    out.push_str("\n\nPrevious actions:\n");
    if previous_actions.is_empty() {
        out.push_str("None");
    } else {
        let start = previous_actions.len().saturating_sub(MAX_STEPS_KEPT);
        for (offset, step) in previous_actions[start..].iter().enumerate() {
            if offset > 0 {
                out.push('\n');
            }
            out.push_str(&format!("Step {}: {}", start + offset + 1, step.trim()));
        }
    }
    if !note.trim().is_empty() {
        out.push_str("\n\nNote: ");
        out.push_str(note.trim());
    }
    out
}

/// One parsed GUI-Owl step translated into Mesa [`AssistantCmd`] values.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GuiOwlReply {
    /// Short human-readable summary from `Action:` (or fallback), recorded in history.
    pub action_note: String,
    /// Ordered Mesa commands for this single GUI-Owl step.
    pub commands: Vec<AssistantCmd>,
    /// A failed task or a request for human intervention must never signal success.
    pub stop_reason: Option<String>,
}

/// Parse one GUI-Owl reply (`Action: ... <tool_call>{...}</tool_call>`) into Mesa commands.
pub fn parse_reply(raw: &str, width: i32, height: i32) -> Result<GuiOwlReply, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("Model output is empty; expected a <tool_call> block.".to_owned());
    }
    if width <= 0 || height <= 0 {
        return Err(format!("invalid screen size {width}x{height}"));
    }
    let (prefix, json_slice) = extract_tool_json(trimmed)?;
    let value: Value = serde_json::from_str(json_slice)
        .map_err(|err| format!("Invalid JSON inside <tool_call> block: {err}"))?;
    let args = value
        .get("arguments")
        .and_then(Value::as_object)
        .or_else(|| value.as_object().filter(|obj| obj.contains_key("action")))
        .ok_or_else(|| "Expected a JSON object with 'arguments' inside <tool_call>.".to_owned())?;
    let action_raw = args
        .get("action")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "Missing 'action' field in <tool_call> arguments.".to_owned())?;
    let action = action_raw.to_ascii_lowercase();
    let action_note = extract_action_note(prefix);

    let mut stop_reason = None;
    let commands = match action.as_str() {
        "click" | "tap" => {
            let (x, y) = parse_point(args, "coordinate", width, height)?;
            vec![AssistantCmd::Tap { x, y }]
        }
        "double_click" | "double_tap" | "doubletap" => {
            let (x, y) = parse_point(args, "coordinate", width, height)?;
            vec![AssistantCmd::DoubleTap { x, y }]
        }
        "long_press" | "longpress" => {
            let (x, y) = parse_point(args, "coordinate", width, height)?;
            let duration_ms = parse_seconds_ms(args.get("time"), DEFAULT_LONG_PRESS_MS, 300, 5000);
            vec![AssistantCmd::LongPress { x, y, duration_ms }]
        }
        "swipe" | "scroll" => {
            if let (Ok((x1, y1)), Ok((x2, y2))) = (
                parse_point(args, "coordinate", width, height),
                parse_point(args, "coordinate2", width, height),
            ) {
                vec![AssistantCmd::Swipe {
                    x1,
                    y1,
                    x2,
                    y2,
                    duration_ms: DEFAULT_SWIPE_MS,
                }]
            } else if let Some(dir) = args
                .get("direction")
                .or_else(|| args.get("text"))
                .and_then(Value::as_str)
            {
                let cmd = parse_command_line(
                    &format!("scroll {}", dir.trim()),
                    width,
                    height,
                    CoordSpace::Pixels,
                )?
                .ok_or_else(|| format!("Invalid scroll direction {dir:?}"))?;
                vec![cmd]
            } else {
                return Err("swipe requires 'coordinate' and 'coordinate2'.".to_owned());
            }
        }
        "type" | "input" => {
            let text = args
                .get("text")
                .and_then(Value::as_str)
                .ok_or_else(|| "type requires 'text'.".to_owned())?
                .to_owned();
            let mut cmds = Vec::new();
            if args.contains_key("coordinate") {
                let (x, y) = parse_point(args, "coordinate", width, height)?;
                cmds.push(AssistantCmd::Tap { x, y });
                cmds.push(AssistantCmd::Wait { ms: 250 });
            }
            cmds.push(AssistantCmd::TypeText { text });
            cmds
        }
        "system_button" => {
            let button = args
                .get("button")
                .or_else(|| args.get("text"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| "system_button requires 'button'.".to_owned())?;
            let key = match button.to_ascii_lowercase().as_str() {
                "back" => "BACK",
                "home" => "HOME",
                "menu" | "overview" | "recents" | "app_switch" => "APP_SWITCH",
                "enter" | "return" => "ENTER",
                other => return Err(format!("Unsupported system_button {other:?}.")),
            };
            vec![AssistantCmd::PressKey {
                key: key.to_owned(),
            }]
        }
        "key" => {
            let raw_key = args
                .get("text")
                .or_else(|| args.get("button"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| "key requires 'text'.".to_owned())?;
            let normalized = raw_key
                .strip_prefix("KEYCODE_")
                .or_else(|| raw_key.strip_prefix("keycode_"))
                .unwrap_or(raw_key);
            let mapped = match normalized.to_ascii_lowercase().as_str() {
                "clear" => "DEL",
                "power" => "SLEEP",
                _ => normalized,
            };
            let cmd =
                parse_command_line(&format!("key {mapped}"), width, height, CoordSpace::Pixels)?
                    .ok_or_else(|| format!("Unsupported key {raw_key:?}."))?;
            vec![cmd]
        }
        "open" | "open_app" => {
            let target = args
                .get("text")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| "open requires non-empty 'text'.".to_owned())?
                .to_owned();
            vec![AssistantCmd::Open { target }]
        }
        "wait" => {
            let ms = parse_seconds_ms(args.get("time"), DEFAULT_WAIT_MS, 200, 10_000);
            vec![AssistantCmd::Wait { ms }]
        }
        "answer" => {
            let summary = args
                .get("text")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .or_else(|| (!action_note.is_empty()).then(|| action_note.clone()))
                .unwrap_or_else(|| "Done.".to_owned());
            vec![AssistantCmd::Done {
                summary: cap_summary(&summary),
            }]
        }
        "terminate" => {
            let status = args
                .get("status")
                .and_then(Value::as_str)
                .map(|s| s.trim().to_ascii_lowercase())
                .unwrap_or_else(|| "success".to_owned());
            let explicit = args
                .get("text")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let summary = if let Some(text) = explicit {
                text.to_owned()
            } else if !action_note.is_empty() {
                action_note.clone()
            } else if status == "failure" {
                "Could not complete the task.".to_owned()
            } else {
                "Done.".to_owned()
            };
            match status.as_str() {
                "success" => vec![AssistantCmd::Done {
                    summary: cap_summary(&summary),
                }],
                "failure" => {
                    stop_reason = Some(cap_summary(&summary));
                    Vec::new()
                }
                _ => return Err("Invalid termination status.".into()),
            }
        }
        "interact" | "call_user" | "calluser" => {
            let summary = args
                .get("text")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .or_else(|| (!action_note.is_empty()).then(|| action_note.clone()))
                .unwrap_or_else(|| "Please take over on screen.".to_owned());
            stop_reason = Some(cap_summary(&summary));
            Vec::new()
        }
        other => return Err(format!("Unsupported mobile_use action {other:?}.")),
    };

    let note = if !action_note.is_empty() {
        action_note
    } else {
        commands
            .iter()
            .map(AssistantCmd::to_canonical)
            .collect::<Vec<_>>()
            .join("; ")
    };

    Ok(GuiOwlReply {
        action_note: note,
        stop_reason,
        commands,
    })
}

/// Split prefix prose and the balanced JSON object from a `<tool_call>` block
/// (or a bare JSON fallback if tags were omitted).
fn extract_tool_json(raw: &str) -> Result<(&str, &str), String> {
    if let Some(open_idx) = raw.find(TOOL_CALL_OPEN) {
        let prefix = raw[..open_idx].trim();
        let after_open = &raw[open_idx + TOOL_CALL_OPEN.len()..];
        let body = match after_open.find(TOOL_CALL_CLOSE) {
            Some(close_idx) => after_open[..close_idx].trim(),
            None => after_open.trim(),
        };
        let json_slice = first_json_object(body)
            .ok_or_else(|| "No JSON object found inside <tool_call> block.".to_owned())?;
        return Ok((prefix, json_slice));
    }
    if let Some(brace_idx) = raw.find('{') {
        let prefix = raw[..brace_idx].trim();
        if let Some(json_slice) = first_json_object(&raw[brace_idx..]) {
            return Ok((prefix, json_slice));
        }
    }
    Err("No <tool_call> block found in model output.".to_owned())
}

/// Extract the first balanced `{ ... }` slice, honouring JSON string escapes.
fn first_json_object(text: &str) -> Option<&str> {
    let start = text.find('{')?;
    let mut depth = 0usize;
    let mut in_string = false;
    let mut escaped = false;
    for (offset, ch) in text[start..].char_indices() {
        if in_string {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_string = false;
            }
            continue;
        }
        match ch {
            '"' => in_string = true,
            '{' => depth += 1,
            '}' => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    return Some(&text[start..start + offset + 1]);
                }
            }
            _ => {}
        }
    }
    None
}

/// Extract the short imperative after `Action:` (or clean prefix prose).
fn extract_action_note(prefix: &str) -> String {
    let trimmed = prefix.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    for line in trimmed.lines().rev() {
        let line = line.trim();
        if let Some(rest) = line
            .strip_prefix("Action:")
            .or_else(|| line.strip_prefix("action:"))
        {
            let clean = rest.trim();
            if !clean.is_empty() {
                return clean.chars().take(160).collect();
            }
        }
    }
    trimmed
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(160)
        .collect()
}

fn parse_point(
    args: &serde_json::Map<String, Value>,
    key: &str,
    width: i32,
    height: i32,
) -> Result<(i32, i32), String> {
    let arr = args
        .get(key)
        .and_then(Value::as_array)
        .ok_or_else(|| format!("Missing '{key}' array."))?;
    if arr.len() < 2 {
        return Err(format!("'{key}' needs [x, y]."));
    }
    let nx = arr[0]
        .as_f64()
        .ok_or_else(|| format!("Invalid x in '{key}'."))?;
    let ny = arr[1]
        .as_f64()
        .ok_or_else(|| format!("Invalid y in '{key}'."))?;
    if !nx.is_finite() || !ny.is_finite() {
        return Err(format!("Non-finite coordinate in '{key}'."));
    }
    Ok((scale_norm1000(nx, width), scale_norm1000(ny, height)))
}

fn scale_norm1000(value: f64, extent: i32) -> i32 {
    let clamped = value.clamp(0.0, 1000.0);
    let px = (clamped * f64::from(extent) / 1000.0).round() as i32;
    px.clamp(0, extent.saturating_sub(1))
}

fn parse_seconds_ms(value: Option<&Value>, default_ms: u32, lo: u32, hi: u32) -> u32 {
    let Some(secs) = value.and_then(Value::as_f64).filter(|v| v.is_finite()) else {
        return default_ms;
    };
    let ms = (secs * 1000.0).round().clamp(f64::from(lo), f64::from(hi)) as u32;
    ms.clamp(lo, hi)
}

fn cap_summary(text: &str) -> String {
    text.chars().take(300).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_gui_owl_model_names_case_insensitively() {
        assert!(is_gui_owl_model("GUI-Owl-1.5-4B-Instruct.i1-Q4_K_M.gguf"));
        assert!(is_gui_owl_model("gui_owl_8b.gguf"));
        assert!(is_gui_owl_model("GUIOwl-2B.gguf"));
        assert!(!is_gui_owl_model("gemma-4-E4B-it-Q4_K_M.gguf"));
        assert!(!is_gui_owl_model("Qwen3.5-9B-Q4_K_M.gguf"));
    }

    #[test]
    fn parses_click_with_norm1000_scaling() {
        let raw = "Action: Tap the Search bar.\n<tool_call>\n\
            {\"name\": \"mobile_use\", \"arguments\": {\"action\": \"click\", \"coordinate\": [500, 1000]}}\n\
            </tool_call>";
        let parsed = parse_reply(raw, 1280, 2800).expect("parses click");
        assert_eq!(parsed.action_note, "Tap the Search bar.");
        assert_eq!(parsed.commands, vec![AssistantCmd::Tap { x: 640, y: 2799 }]);
    }

    #[test]
    fn tolerates_missing_closing_tag_trailing_text_and_nested_braces() {
        let raw = "Action: Type formula.\n<tool_call>\n\
            {\"name\": \"mobile_use\", \"arguments\": {\"action\": \"type\", \"text\": \"a {b} c\", \"extra\": {\"k\": 1}}} trailing";
        let parsed = parse_reply(raw, 1080, 2400).expect("parses type");
        assert_eq!(
            parsed.commands,
            vec![AssistantCmd::TypeText {
                text: "a {b} c".to_owned()
            }]
        );
    }

    #[test]
    fn parses_type_with_optional_coordinate() {
        let raw = "<tool_call>{\"name\":\"mobile_use\",\"arguments\":{\"action\":\"type\",\"coordinate\":[500,250],\"text\":\"Erbil\"}}</tool_call>";
        let parsed = parse_reply(raw, 1000, 2000).expect("parses type+coord");
        assert_eq!(
            parsed.commands,
            vec![
                AssistantCmd::Tap { x: 500, y: 500 },
                AssistantCmd::Wait { ms: 250 },
                AssistantCmd::TypeText {
                    text: "Erbil".to_owned()
                },
            ]
        );
    }

    #[test]
    fn parses_swipe_long_press_open_system_button_key_wait() {
        let swipe = "<tool_call>{\"name\":\"mobile_use\",\"arguments\":{\"action\":\"swipe\",\"coordinate\":[500,800],\"coordinate2\":[500,200]}}</tool_call>";
        assert_eq!(
            parse_reply(swipe, 1000, 2000).unwrap().commands,
            vec![AssistantCmd::Swipe {
                x1: 500,
                y1: 1600,
                x2: 500,
                y2: 400,
                duration_ms: 400,
            }]
        );

        let lp = "<tool_call>{\"name\":\"mobile_use\",\"arguments\":{\"action\":\"long_press\",\"coordinate\":[100,200],\"time\":1.5}}</tool_call>";
        assert_eq!(
            parse_reply(lp, 1000, 2000).unwrap().commands,
            vec![AssistantCmd::LongPress {
                x: 100,
                y: 400,
                duration_ms: 1500,
            }]
        );

        let open = "Action: Open Google Maps.\n<tool_call>{\"name\":\"mobile_use\",\"arguments\":{\"action\":\"open\",\"text\":\"Google Maps\"}}</tool_call>";
        assert_eq!(
            parse_reply(open, 1000, 2000).unwrap().commands,
            vec![AssistantCmd::Open {
                target: "Google Maps".to_owned()
            }]
        );

        let back = "<tool_call>{\"name\":\"mobile_use\",\"arguments\":{\"action\":\"system_button\",\"button\":\"Back\"}}</tool_call>";
        assert_eq!(
            parse_reply(back, 1000, 2000).unwrap().commands,
            vec![AssistantCmd::PressKey {
                key: "BACK".to_owned()
            }]
        );

        let enter = "<tool_call>{\"name\":\"mobile_use\",\"arguments\":{\"action\":\"key\",\"text\":\"KEYCODE_ENTER\"}}</tool_call>";
        assert_eq!(
            parse_reply(enter, 1000, 2000).unwrap().commands,
            vec![AssistantCmd::PressKey {
                key: "ENTER".to_owned()
            }]
        );

        let wait = "<tool_call>{\"name\":\"mobile_use\",\"arguments\":{\"action\":\"wait\",\"time\":3}}</tool_call>";
        assert_eq!(
            parse_reply(wait, 1000, 2000).unwrap().commands,
            vec![AssistantCmd::Wait { ms: 3000 }]
        );
    }

    #[test]
    fn parses_answer_and_terminate() {
        let answer = "Action: Report both settings.\n<tool_call>{\"name\":\"mobile_use\",\"arguments\":{\"action\":\"answer\",\"text\":\"Battery is 47% and Sleep is 5 minutes.\"}}</tool_call>";
        assert_eq!(
            parse_reply(answer, 1000, 2000).unwrap().commands,
            vec![AssistantCmd::Done {
                summary: "Battery is 47% and Sleep is 5 minutes.".to_owned()
            }]
        );

        let term_ok = "Action: Finished switching to driving mode.\n<tool_call>{\"name\":\"mobile_use\",\"arguments\":{\"action\":\"terminate\",\"status\":\"success\"}}</tool_call>";
        assert_eq!(
            parse_reply(term_ok, 1000, 2000).unwrap().commands,
            vec![AssistantCmd::Done {
                summary: "Finished switching to driving mode.".to_owned()
            }]
        );

        let term_fail = "<tool_call>{\"name\":\"mobile_use\",\"arguments\":{\"action\":\"terminate\",\"status\":\"failure\"}}</tool_call>";
        assert_eq!(
            parse_reply(term_fail, 1000, 2000)
                .unwrap()
                .stop_reason
                .as_deref(),
            Some("Could not complete the task.")
        );
    }

    #[test]
    fn rejects_empty_or_malformed_replies_without_panicking() {
        for bad in [
            "",
            "   ",
            "Just prose without JSON",
            "<tool_call></tool_call>",
            "<tool_call>{broken}</tool_call>",
            "<tool_call>{\"name\":\"mobile_use\"}</tool_call>",
            "<tool_call>{\"name\":\"mobile_use\",\"arguments\":{\"action\":\"click\"}}</tool_call>",
        ] {
            assert!(parse_reply(bad, 1080, 2400).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn formats_user_prompt_with_history_and_notes() {
        let prompt = user_prompt(
            "Check battery",
            &["Open Settings.".to_owned(), "Tap Battery.".to_owned()],
            "Earlier task -> done",
            "The screen did not change.",
            true,
            false,
        );
        assert!(prompt.contains("Instruction: Check battery"));
        assert!(prompt.contains("Previous task: Earlier task -> done"));
        assert!(prompt.contains("Step 1: Open Settings.\nStep 2: Tap Battery."));
        assert!(prompt.contains("Note: The screen did not change."));
    }
}

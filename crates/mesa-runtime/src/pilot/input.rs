//! Input commands (`tap`, `swipe`, `type_text`, `press_key`) for `mesa-pilot`.
//!
//! `input text` only handles a narrow printable-ASCII subset; anything with a
//! space, Unicode, Kurdish or Arabic glyphs is routed through the clipboard
//! and `KEYCODE_PASTE` (279) so the text arrives exactly as written.

use super::ui_tree::UiElement;
use crate::util::shell::shell_quote;

/// Key names accepted by `press_key` and their Android keycodes.
const KEY_CODES: [(&str, u32); 15] = [
    ("BACK", 4),
    ("HOME", 3),
    ("ENTER", 66),
    ("TAB", 61),
    ("DEL", 67),
    ("DELETE", 67),
    ("ESCAPE", 111),
    ("ESC", 111),
    ("RECENT", 187),
    ("APP_SWITCH", 187),
    ("DPAD_UP", 19),
    ("DPAD_DOWN", 20),
    ("DPAD_LEFT", 21),
    ("DPAD_RIGHT", 22),
    ("DPAD_CENTER", 23),
];

/// Keys documented in the tool description.
pub const ACCEPTED_KEYS: &str = concat!(
    "BACK, HOME, ENTER, TAB, DEL, ESCAPE, RECENT, ",
    "DPAD_UP, DPAD_DOWN, DPAD_LEFT, DPAD_RIGHT, DPAD_CENTER",
);

/// Characters that `input text` accepts without clipboard help.
const PLAIN_ASCII_EXTRA: &str = "-_.:/@+=#,";

/// Optional `-d <id>` prefix for input commands on a secondary display.
pub fn display_arg(display_id: Option<u32>) -> String {
    match display_id {
        Some(id) => format!(" -d {id}"),
        None => String::new(),
    }
}

/// Could `input text` deliver this exactly, without shell or space trouble?
pub fn is_plain_ascii(text: &str) -> bool {
    !text.is_empty()
        && text
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || PLAIN_ASCII_EXTRA.contains(ch))
}

/// Whether `type_text` must go through the clipboard + PASTE fallback.
pub fn needs_clipboard(text: &str) -> bool {
    !is_plain_ascii(text)
}

/// One typed-text strategy: a direct `input text` or a clipboard paste.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TypePlan {
    /// Plain ASCII typed directly through `input text`.
    Input(String),
    /// Unicode/special text placed on the clipboard, then pasted.
    Clipboard { set: String, paste: String },
}

impl TypePlan {
    /// Every host command, in execution order.
    pub fn commands(&self) -> Vec<&str> {
        match self {
            Self::Input(command) => vec![command.as_str()],
            Self::Clipboard { set, paste } => vec![set.as_str(), paste.as_str()],
        }
    }
}

/// Resolve one snapshot ref to its center point.
pub fn resolve_ref(ref_id: &str, elements: &[UiElement]) -> Result<(i32, i32), String> {
    let id = ref_id.trim();
    let element = elements
        .iter()
        .find(|element| element.ref_id == id)
        .ok_or_else(|| format!("no element {id} in the latest ui_snapshot"))?;
    element
        .center()
        .ok_or_else(|| format!("element {id} has empty bounds"))
}

/// Resolve a tap target from either a snapshot ref or explicit coordinates.
pub fn resolve_tap(
    ref_id: Option<&str>,
    x: Option<i32>,
    y: Option<i32>,
    elements: &[UiElement],
) -> Result<(i32, i32), String> {
    if let Some(ref_id) = ref_id.filter(|id| !id.trim().is_empty()) {
        return resolve_ref(ref_id, elements);
    }
    match (x, y) {
        (Some(x), Some(y)) => Ok((x, y)),
        _ => Err("tap requires ref_id or both x and y".to_owned()),
    }
}

/// `input [-d <id>] tap <x> <y>`.
pub fn tap_command(x: i32, y: i32, display_id: Option<u32>) -> String {
    format!("input{} tap {x} {y}", display_arg(display_id))
}

/// `input [-d <id>] swipe <x1> <y1> <x2> <y2> [duration]`.
pub fn swipe_command(
    x1: i32,
    y1: i32,
    x2: i32,
    y2: i32,
    duration_ms: Option<u32>,
    display_id: Option<u32>,
) -> String {
    let duration = match duration_ms {
        Some(value) => format!(" {}", value.clamp(1, 10_000)),
        None => String::new(),
    };
    format!(
        "input{} swipe {x1} {y1} {x2} {y2}{duration}",
        display_arg(display_id)
    )
}

/// Default `long_press` hold time in milliseconds.
pub const DEFAULT_LONG_PRESS_MS: u32 = 700;

/// `long_press`: a zero-distance `input swipe` held for `duration_ms`
/// (clamped `300..=5000`, default 700) — Android's own long-press path.
pub fn long_press_command(
    x: i32,
    y: i32,
    duration_ms: Option<u32>,
    display_id: Option<u32>,
) -> String {
    let duration = duration_ms
        .unwrap_or(DEFAULT_LONG_PRESS_MS)
        .clamp(300, 5_000);
    swipe_command(x, y, x, y, Some(duration), display_id)
}

/// Plan one `type_text` call, mirroring the ASCII/clipboard policy.
pub fn type_text_plan(text: &str, display_id: Option<u32>) -> TypePlan {
    if is_plain_ascii(text) {
        return TypePlan::Input(format!(
            "input{} text {}",
            display_arg(display_id),
            shell_quote(text)
        ));
    }
    let quoted = shell_quote(text);
    TypePlan::Clipboard {
        set: format!(
            "cmd clipboard set {quoted} 2>/dev/null || \
             cmd clipboard set-text {quoted} 2>/dev/null"
        ),
        paste: format!("input{} keyevent 279", display_arg(display_id)),
    }
}

/// Full command sequence for `type_text`, including the optional focus tap.
pub fn type_text_commands(
    text: &str,
    ref_id: Option<&str>,
    display_id: Option<u32>,
    elements: &[UiElement],
) -> Result<Vec<String>, String> {
    let mut commands: Vec<String> = Vec::new();
    if let Some(ref_id) = ref_id.filter(|id| !id.trim().is_empty()) {
        let (x, y) = resolve_ref(ref_id, elements)?;
        commands.push(tap_command(x, y, display_id));
    }
    let plan = type_text_plan(text, display_id);
    commands.extend(plan.commands().into_iter().map(str::to_owned));
    Ok(commands)
}

/// Map a key name (optionally `KEYCODE_`-prefixed) to its Android keycode.
pub fn press_key_code(key: &str) -> Option<u32> {
    let normalized = key.trim().to_ascii_uppercase();
    let name = normalized.strip_prefix("KEYCODE_").unwrap_or(&normalized);
    KEY_CODES
        .iter()
        .find(|(candidate, _)| *candidate == name)
        .map(|(_, code)| *code)
}

/// `input [-d <id>] keyevent <code>`.
pub fn press_key_command(key: &str, display_id: Option<u32>) -> Result<String, String> {
    let code = press_key_code(key)
        .ok_or_else(|| format!("unsupported key {key}; use one of {ACCEPTED_KEYS}"))?;
    Ok(format!("input{} keyevent {code}", display_arg(display_id)))
}

#[cfg(test)]
mod tests {
    use super::{
        is_plain_ascii, long_press_command, needs_clipboard, press_key_code, press_key_command,
        resolve_tap, swipe_command, tap_command, type_text_commands, type_text_plan, TypePlan,
    };
    use crate::pilot::ui_tree::parse_ui_xml;
    use crate::util::shell::shell_quote;

    fn elements() -> Vec<crate::pilot::ui_tree::UiElement> {
        parse_ui_xml(
            r#"<hierarchy>
                <node text="Go" class="android.widget.Button" clickable="true" enabled="true"
                    bounds="[20,40][220,140]" />
                <node text="Type here" class="android.widget.EditText" clickable="true"
                    enabled="true" bounds="[0,200][400,300]" />
            </hierarchy>"#,
        )
    }

    #[test]
    fn plain_ascii_uses_input_text() {
        assert!(is_plain_ascii("mesa-pilot_v1.2@host#tag=ok"));
        assert!(!needs_clipboard("mesa-pilot"));
        let plan = type_text_plan("mesa-pilot_v1", None);
        assert_eq!(
            plan,
            TypePlan::Input("input text 'mesa-pilot_v1'".to_owned())
        );
        assert_eq!(plan.commands(), vec!["input text 'mesa-pilot_v1'"]);
    }

    #[test]
    fn unicode_kurdish_arabic_and_spaces_use_the_clipboard() {
        for text in ["سڵاو جیهان", "你好", "שלום", "hello world", "a'b", "café"] {
            assert!(needs_clipboard(text), "{text} must use the clipboard");
            match type_text_plan(text, None) {
                TypePlan::Clipboard { set, paste } => {
                    assert!(set.contains("cmd clipboard set"));
                    assert!(set.contains("cmd clipboard set-text"));
                    assert!(set.contains(&shell_quote(text)));
                    assert_eq!(paste, "input keyevent 279");
                }
                TypePlan::Input(command) => panic!("{text} must not use input text: {command}"),
            }
        }
        // A single quote survives shell quoting without ending the string.
        let quoted = shell_quote("it's");
        assert_eq!(quoted, "'it'\\''s'");
    }

    #[test]
    fn display_id_is_formatted_on_every_input_command() {
        assert_eq!(tap_command(10, 20, None), "input tap 10 20");
        assert_eq!(tap_command(10, 20, Some(3)), "input -d 3 tap 10 20");
        assert_eq!(
            swipe_command(0, 10, 20, 30, Some(250), Some(2)),
            "input -d 2 swipe 0 10 20 30 250"
        );
        assert_eq!(
            long_press_command(5, 6, None, None),
            "input swipe 5 6 5 6 700"
        );
        assert_eq!(
            long_press_command(5, 6, Some(10), Some(1)),
            "input -d 1 swipe 5 6 5 6 300"
        );
        assert_eq!(
            long_press_command(5, 6, Some(60_000), None),
            "input swipe 5 6 5 6 5000"
        );
        assert_eq!(
            press_key_command("back", Some(1)),
            Ok("input -d 1 keyevent 4".to_owned())
        );
        assert_eq!(
            press_key_command("KEYCODE_HOME", None),
            Ok("input keyevent 3".to_owned())
        );
        match type_text_plan("سڵاو", Some(4)) {
            TypePlan::Clipboard { paste, .. } => {
                assert_eq!(paste, "input -d 4 keyevent 279");
            }
            TypePlan::Input(command) => panic!("unexpected ASCII plan: {command}"),
        }
        assert_eq!(
            type_text_commands("ok", None, Some(5), &[]),
            Ok(vec!["input -d 5 text 'ok'".to_owned()])
        );
    }

    #[test]
    fn ref_resolution_centers_and_focuses_before_typing() {
        let snapshot = elements();
        assert_eq!(
            resolve_tap(Some("e1"), None, None, &snapshot),
            Ok((120, 90))
        );
        assert_eq!(resolve_tap(None, Some(7), Some(8), &snapshot), Ok((7, 8)));
        assert!(resolve_tap(Some("e9"), None, None, &snapshot).is_err());
        assert!(resolve_tap(None, None, None, &snapshot).is_err());

        let commands =
            type_text_commands("hello world", Some("e1"), None, &snapshot).expect("commands");
        assert_eq!(
            commands,
            vec![
                "input tap 120 90".to_owned(),
                "cmd clipboard set 'hello world' 2>/dev/null || \
                 cmd clipboard set-text 'hello world' 2>/dev/null"
                    .to_owned(),
                "input keyevent 279".to_owned(),
            ]
        );
    }

    #[test]
    fn unknown_keys_are_rejected_and_aliases_map() {
        assert_eq!(press_key_code("ENTER"), Some(66));
        assert_eq!(press_key_code("keycode_tab"), Some(61));
        assert_eq!(press_key_code("recents"), None);
        assert_eq!(press_key_code("RECENT"), Some(187));
        assert_eq!(press_key_code("APP_SWITCH"), Some(187));
        assert!(press_key_command("NOPE", None).is_err());
    }
}

//! Input commands (`tap`, `swipe`, `draw_path`, `type_text`, `press_key`)
//! for `mesa-pilot`.
//!
//! Printable ASCII (spaces and newlines included) is typed through
//! `input text` (`%s` encodes a space, ENTER separates lines). Anything else
//! (Unicode, Kurdish or Arabic glyphs) is placed on the clipboard and pasted
//! with `KEYCODE_PASTE` (279), but only after the clipboard write is
//! confirmed: a failed write aborts the sequence so the previous clipboard
//! contents are never pasted silently.

use serde_json::Value;

use super::rish::RishOutput;
use super::ui_tree::UiElement;
use crate::util::shell::shell_quote;

/// Key names accepted by `press_key` and their Android keycodes.
const KEY_CODES: [(&str, u32); 26] = [
    ("BACK", 4),
    ("HOME", 3),
    ("ENTER", 66),
    ("TAB", 61),
    ("DEL", 67),
    ("DELETE", 67),
    ("FORWARD_DEL", 112),
    ("ESCAPE", 111),
    ("ESC", 111),
    ("RECENT", 187),
    ("APP_SWITCH", 187),
    ("DPAD_UP", 19),
    ("DPAD_DOWN", 20),
    ("DPAD_LEFT", 21),
    ("DPAD_RIGHT", 22),
    ("DPAD_CENTER", 23),
    ("MOVE_HOME", 122),
    ("MOVE_END", 123),
    ("SPACE", 62),
    ("PAGE_UP", 92),
    ("PAGE_DOWN", 93),
    ("MENU", 82),
    ("SEARCH", 84),
    ("CUT", 277),
    ("COPY", 278),
    ("PASTE", 279),
];

/// Keys documented in the tool description.
pub const ACCEPTED_KEYS: &str = concat!(
    "BACK, HOME, ENTER, TAB, DEL, FORWARD_DEL, ESCAPE, RECENT, ",
    "DPAD_UP, DPAD_DOWN, DPAD_LEFT, DPAD_RIGHT, DPAD_CENTER, ",
    "MOVE_HOME, MOVE_END, SPACE, PAGE_UP, PAGE_DOWN, MENU, SEARCH, ",
    "CUT, COPY, PASTE, SELECT_ALL (Ctrl+A, Android 13+)",
);

/// Most repeats of one `press_key` call.
pub const MAX_KEY_REPEAT: u32 = 50;
/// Default characters removed by `type_text(clear_first)`.
pub const DEFAULT_CLEAR_CHARS: u32 = 100;
/// Most characters `type_text(clear_first)` removes per direction.
pub const MAX_CLEAR_CHARS: u32 = 1_000;
/// Most strokes in one `draw_path` call.
pub const MAX_STROKES: usize = 20;
/// Most points in one `draw_path` stroke.
pub const MAX_STROKE_POINTS: usize = 400;
/// Most points across all strokes of one `draw_path` call.
pub const MAX_TOTAL_POINTS: usize = 1_200;

/// Error for a `draw_path` call without usable strokes.
const STROKES_HINT: &str =
    "draw_path requires strokes: [[[x,y],[x,y],...], ...] or points: [[x,y],...]";

/// Lines in a clipboard-write result that mean the write did not happen.
const CLIPBOARD_FAIL: &str = "unknown|no shell command|error|exception|usage|not found";

/// Optional `-d <id>` prefix for input commands on a secondary display.
pub fn display_arg(display_id: Option<u32>) -> String {
    match display_id {
        Some(id) => format!(" -d {id}"),
        None => String::new(),
    }
}

/// Could `input text` deliver this exactly? Printable ASCII (space
/// included) and newlines qualify; a literal `%s` does not, because
/// `input text` turns it into a space.
pub fn is_plain_ascii(text: &str) -> bool {
    !text.is_empty()
        && !text.contains("%s")
        && text
            .chars()
            .all(|ch| ch == '\n' || (' '..='~').contains(&ch))
}

/// Whether `type_text` must go through the clipboard + PASTE fallback.
pub fn needs_clipboard(text: &str) -> bool {
    !is_plain_ascii(text)
}

/// One typed-text strategy: a direct `input text` or a clipboard paste.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TypePlan {
    /// Printable ASCII typed directly through `input text` (one command;
    /// lines are joined with `ENTER`).
    Input(String),
    /// Unicode/special text placed on the clipboard (the write fails loudly
    /// with exit 3 when it does not stick), then pasted.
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

/// Whether an `input`/`cmd` result is a failure even when it exited 0:
/// `input` prints `Error: ...` or an exception and still exits 0 on some
/// builds, and an unknown sub-command prints `Unknown command`.
pub fn input_failed(output: &RishOutput) -> bool {
    if !output.ok() {
        return true;
    }
    let combined = output.combined();
    combined.contains("Unknown command")
        || combined.contains("Exception")
        || combined
            .lines()
            .any(|line| line.trim_start().starts_with("Error"))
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
        _ => Err("tap requires ref_id, text, or both x and y".to_owned()),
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

/// One `x,y` point of a `draw_path` stroke: `[x, y]` or `{"x":..,"y":..}`.
fn parse_point(value: &Value) -> Option<(i32, i32)> {
    let coord = |value: Option<&Value>| {
        value
            .and_then(Value::as_f64)
            .filter(|number| number.is_finite())
            .map(|number| number.round().clamp(-1.0e6, 1.0e6) as i32)
    };
    match value {
        Value::Array(items) if items.len() == 2 => {
            Some((coord(items.first())?, coord(items.get(1))?))
        }
        Value::Object(map) => Some((coord(map.get("x"))?, coord(map.get("y"))?)),
        _ => None,
    }
}

/// Parse `draw_path` arguments: `strokes` (list of point lists) or a single
/// `points` list. Bounded by [`MAX_STROKES`], [`MAX_STROKE_POINTS`] and
/// [`MAX_TOTAL_POINTS`].
pub fn parse_strokes(args: &Value) -> Result<Vec<Vec<(i32, i32)>>, String> {
    let strokes = args.get("strokes").and_then(Value::as_array);
    let points = args.get("points").filter(|value| value.is_array());
    let raw: Vec<&Value> = match (strokes, points) {
        (Some(strokes), _) => strokes.iter().collect(),
        (None, Some(points)) => vec![points],
        (None, None) => return Err(STROKES_HINT.to_owned()),
    };
    if raw.is_empty() {
        return Err("draw_path needs at least one stroke".to_owned());
    }
    if raw.len() > MAX_STROKES {
        return Err(format!("draw_path accepts at most {MAX_STROKES} strokes"));
    }
    let mut strokes: Vec<Vec<(i32, i32)>> = Vec::with_capacity(raw.len());
    let mut total = 0usize;
    for (index, stroke) in raw.into_iter().enumerate() {
        let Some(points) = stroke.as_array() else {
            return Err(format!(
                "stroke {} must be a list of [x,y] points",
                index + 1
            ));
        };
        if points.is_empty() {
            return Err(format!("stroke {} has no points", index + 1));
        }
        if points.len() > MAX_STROKE_POINTS {
            return Err(format!(
                "stroke {} has {} points; at most {MAX_STROKE_POINTS} per stroke",
                index + 1,
                points.len()
            ));
        }
        let parsed = points
            .iter()
            .map(parse_point)
            .collect::<Option<Vec<_>>>()
            .ok_or_else(|| format!("stroke {} has a point that is not [x,y]", index + 1))?;
        total += parsed.len();
        strokes.push(parsed);
    }
    if total > MAX_TOTAL_POINTS {
        return Err(format!(
            "draw_path has {total} points; at most {MAX_TOTAL_POINTS} per call"
        ));
    }
    Ok(strokes)
}

/// One continuous finger stroke: `motionevent DOWN`, `MOVE` per point and
/// `UP`, joined with `;` so the finger is always lifted even when a MOVE
/// fails (`input motionevent` needs Android 11+).
pub fn draw_stroke_command(points: &[(i32, i32)], display_id: Option<u32>) -> Option<String> {
    let (first, rest) = points.split_first()?;
    let last = points.last().copied().unwrap_or(*first);
    let prefix = format!("input{} motionevent", display_arg(display_id));
    let mut parts = vec![format!("{prefix} DOWN {} {}", first.0, first.1)];
    for (x, y) in rest {
        parts.push(format!("{prefix} MOVE {x} {y}"));
    }
    parts.push(format!("{prefix} UP {} {}", last.0, last.1));
    Some(parts.join("; "))
}

/// Plan one `type_text` call, mirroring the ASCII/clipboard policy.
pub fn type_text_plan(text: &str, display_id: Option<u32>) -> TypePlan {
    let display = display_arg(display_id);
    if is_plain_ascii(text) {
        let mut parts: Vec<String> = Vec::new();
        for (index, line) in text.split('\n').enumerate() {
            if index > 0 {
                parts.push(format!("input{display} keyevent 66"));
            }
            if !line.is_empty() {
                parts.push(format!(
                    "input{display} text {}",
                    shell_quote(&line.replace(' ', "%s"))
                ));
            }
        }
        return TypePlan::Input(parts.join(" && "));
    }
    TypePlan::Clipboard {
        set: clipboard_set_command(text),
        paste: format!("input{display} keyevent 279"),
    }
}

/// Clipboard write that exits 3 unless `cmd clipboard set` (or the older
/// `set-text`) really succeeded, so PASTE never inserts stale contents.
pub fn clipboard_set_command(text: &str) -> String {
    let quoted = shell_quote(text);
    let check = format!("[ $rc -ne 0 ] || printf '%s' \"$out\" | grep -qiE '{CLIPBOARD_FAIL}'");
    format!(
        "out=$(cmd clipboard set {quoted} 2>&1); rc=$?; \
         if {check}; then out=$(cmd clipboard set-text {quoted} 2>&1); rc=$?; fi; \
         if {check}; then echo \"clipboard write failed (nothing pasted): $out\" >&2; exit 3; fi"
    )
}

/// Empty the focused field: `MOVE_END`, then `chars` × `DEL` and
/// `chars` × `FORWARD_DEL` (so multi-line text after the cursor goes too),
/// in one `input keyevent` call.
pub fn clear_field_command(chars: Option<u32>, display_id: Option<u32>) -> String {
    let count = chars
        .unwrap_or(DEFAULT_CLEAR_CHARS)
        .clamp(1, MAX_CLEAR_CHARS) as usize;
    let mut codes = vec!["123"];
    codes.extend(std::iter::repeat_n("67", count));
    codes.extend(std::iter::repeat_n("112", count));
    format!(
        "input{} keyevent {}",
        display_arg(display_id),
        codes.join(" ")
    )
}

/// Full command sequence for `type_text`: optional focus tap, optional
/// field clear, then the typing plan.
pub fn type_text_commands(
    text: &str,
    ref_id: Option<&str>,
    clear_chars: Option<u32>,
    display_id: Option<u32>,
    elements: &[UiElement],
) -> Result<Vec<String>, String> {
    let mut commands: Vec<String> = Vec::new();
    if let Some(ref_id) = ref_id.filter(|id| !id.trim().is_empty()) {
        let (x, y) = resolve_ref(ref_id, elements)?;
        commands.push(tap_command(x, y, display_id));
    }
    if let Some(chars) = clear_chars {
        commands.push(clear_field_command(Some(chars), display_id));
    }
    if text.is_empty() {
        if commands.is_empty() {
            return Err("type_text needs non-empty text (or clear_first=true)".to_owned());
        }
        return Ok(commands);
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
    press_key_repeat_command(key, 1, display_id)
}

/// `press_key` pressed `repeat` times (clamped `1..=50`) in one
/// `input keyevent` call; `SELECT_ALL` is Ctrl+A via `keycombination`.
pub fn press_key_repeat_command(
    key: &str,
    repeat: u32,
    display_id: Option<u32>,
) -> Result<String, String> {
    let repeat = repeat.clamp(1, MAX_KEY_REPEAT) as usize;
    let display = display_arg(display_id);
    let normalized = key.trim().to_ascii_uppercase();
    if normalized == "SELECT_ALL" {
        return Ok(format!("input{display} keycombination 113 29"));
    }
    let code = press_key_code(key)
        .ok_or_else(|| format!("unsupported key {key}; use one of {ACCEPTED_KEYS}"))?;
    let codes = vec![code.to_string(); repeat].join(" ");
    Ok(format!("input{display} keyevent {codes}"))
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::{
        clear_field_command, clipboard_set_command, draw_stroke_command, input_failed,
        is_plain_ascii, long_press_command, needs_clipboard, parse_strokes, press_key_code,
        press_key_command, press_key_repeat_command, resolve_tap, swipe_command, tap_command,
        type_text_commands, type_text_plan, TypePlan, MAX_STROKE_POINTS,
    };
    use crate::pilot::rish::RishOutput;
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

    fn output(code: i32, stdout: &str, stderr: &str) -> RishOutput {
        RishOutput {
            code,
            stdout: stdout.as_bytes().to_vec(),
            stderr: stderr.to_owned(),
        }
    }

    #[test]
    fn printable_ascii_uses_input_text_with_encoded_spaces() {
        assert!(is_plain_ascii("mesa-pilot_v1.2@host#tag=ok"));
        assert!(is_plain_ascii("hello world (it's \"fine\") & more!"));
        assert!(!needs_clipboard("mesa-pilot"));
        let plan = type_text_plan("mesa-pilot_v1", None);
        assert_eq!(
            plan,
            TypePlan::Input("input text 'mesa-pilot_v1'".to_owned())
        );
        assert_eq!(plan.commands(), vec!["input text 'mesa-pilot_v1'"]);
        assert_eq!(
            type_text_plan("My cat", None),
            TypePlan::Input("input text 'My%scat'".to_owned())
        );
        assert_eq!(
            type_text_plan("a b\nc", Some(2)),
            TypePlan::Input(
                "input -d 2 text 'a%sb' && input -d 2 keyevent 66 && input -d 2 text 'c'"
                    .to_owned()
            )
        );
        // A literal %s would turn into a space through `input text`.
        assert!(needs_clipboard("100%sure"));
    }

    #[test]
    fn unicode_kurdish_and_arabic_use_a_verified_clipboard_write() {
        for text in ["سڵاو جیهان", "你好", "שלום", "café", "tab\there"] {
            assert!(needs_clipboard(text), "{text} must use the clipboard");
            match type_text_plan(text, None) {
                TypePlan::Clipboard { set, paste } => {
                    assert!(set.contains("cmd clipboard set "));
                    assert!(set.contains("cmd clipboard set-text "));
                    assert!(set.contains(&shell_quote(text)));
                    // The write must fail loudly instead of letting PASTE
                    // insert whatever was on the clipboard before.
                    assert!(set.contains("exit 3"), "{set}");
                    assert!(!set.contains("2>/dev/null"), "{set}");
                    assert_eq!(paste, "input keyevent 279");
                }
                TypePlan::Input(command) => panic!("{text} must not use input text: {command}"),
            }
        }
        let set = clipboard_set_command("سڵاو");
        assert!(
            set.contains("grep -qiE 'unknown|no shell command|error"),
            "{set}"
        );
        // A single quote survives shell quoting without ending the string.
        let quoted = shell_quote("it's");
        assert_eq!(quoted, "'it'\\''s'");
    }

    #[test]
    fn input_failures_are_detected_even_with_exit_zero() {
        assert!(!input_failed(&output(0, "", "")));
        assert!(input_failed(&output(3, "", "clipboard write failed")));
        assert!(input_failed(&output(
            0,
            "Error: Unknown command: motionevent",
            ""
        )));
        assert!(input_failed(&output(
            0,
            "",
            "java.lang.IllegalArgumentException: bad"
        )));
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
            type_text_commands("ok", None, None, Some(5), &[]),
            Ok(vec!["input -d 5 text 'ok'".to_owned()])
        );
    }

    #[test]
    fn ref_resolution_focuses_clears_and_types() {
        let snapshot = elements();
        assert_eq!(
            resolve_tap(Some("e1"), None, None, &snapshot),
            Ok((120, 90))
        );
        assert_eq!(resolve_tap(None, Some(7), Some(8), &snapshot), Ok((7, 8)));
        assert!(resolve_tap(Some("e9"), None, None, &snapshot).is_err());
        assert!(resolve_tap(None, None, None, &snapshot).is_err());

        let commands = type_text_commands("hello world", Some("e2"), Some(2), None, &snapshot)
            .expect("commands");
        assert_eq!(
            commands,
            vec![
                "input tap 200 250".to_owned(),
                "input keyevent 123 67 67 112 112".to_owned(),
                "input text 'hello%sworld'".to_owned(),
            ]
        );
        // Clear-only is allowed; nothing at all is not.
        assert_eq!(
            type_text_commands("", None, Some(1), None, &[]),
            Ok(vec!["input keyevent 123 67 112".to_owned()])
        );
        assert!(type_text_commands("", None, None, None, &[]).is_err());
        assert_eq!(
            clear_field_command(Some(0), Some(1)),
            "input -d 1 keyevent 123 67 112"
        );
    }

    #[test]
    fn strokes_parse_both_point_shapes_and_draw_one_continuous_gesture() {
        let strokes = parse_strokes(&json!({
            "strokes": [[[10, 20], [30, 40.4], {"x": 50, "y": 60}], [[5, 5]]]
        }))
        .expect("strokes");
        assert_eq!(
            strokes,
            vec![vec![(10, 20), (30, 40), (50, 60)], vec![(5, 5)]]
        );
        assert_eq!(
            parse_strokes(&json!({"points": [[1, 2], [3, 4]]})),
            Ok(vec![vec![(1, 2), (3, 4)]])
        );
        assert_eq!(
            draw_stroke_command(&strokes[0], None).as_deref(),
            Some(
                "input motionevent DOWN 10 20; input motionevent MOVE 30 40; \
                 input motionevent MOVE 50 60; input motionevent UP 50 60"
            )
        );
        assert_eq!(
            draw_stroke_command(&strokes[1], Some(2)).as_deref(),
            Some("input -d 2 motionevent DOWN 5 5; input -d 2 motionevent UP 5 5")
        );
        assert!(draw_stroke_command(&[], None).is_none());
        assert!(parse_strokes(&json!({})).is_err());
        assert!(parse_strokes(&json!({"strokes": []})).is_err());
        assert!(parse_strokes(&json!({"strokes": [[]]})).is_err());
        assert!(parse_strokes(&json!({"strokes": [[["a", 1]]]})).is_err());
        let too_long: Vec<[i32; 2]> = (0..=MAX_STROKE_POINTS as i32).map(|i| [i, i]).collect();
        assert!(parse_strokes(&json!({ "points": too_long })).is_err());
    }

    #[test]
    fn unknown_keys_are_rejected_aliases_map_and_repeats_batch() {
        assert_eq!(press_key_code("ENTER"), Some(66));
        assert_eq!(press_key_code("keycode_tab"), Some(61));
        assert_eq!(press_key_code("recents"), None);
        assert_eq!(press_key_code("RECENT"), Some(187));
        assert_eq!(press_key_code("APP_SWITCH"), Some(187));
        assert_eq!(press_key_code("MOVE_END"), Some(123));
        assert_eq!(press_key_code("PASTE"), Some(279));
        assert!(press_key_command("NOPE", None).is_err());
        assert_eq!(
            press_key_repeat_command("DEL", 3, None),
            Ok("input keyevent 67 67 67".to_owned())
        );
        assert_eq!(
            press_key_repeat_command("DEL", 0, None),
            Ok("input keyevent 67".to_owned())
        );
        assert_eq!(
            press_key_repeat_command("select_all", 4, Some(1)),
            Ok("input -d 1 keycombination 113 29".to_owned())
        );
    }
}

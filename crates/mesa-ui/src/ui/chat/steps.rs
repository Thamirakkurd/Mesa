//! Step lines: one muted line per group of things the agent did.
//!
//! The pure helpers here name a tool call (`step_title`), pick its glyph
//! (`step_icon`), summarise a group (`step_summary`) and phrase the live
//! activity of a running turn (`live_activity`). `StepLine` renders one
//! line; tapping it opens the Summary sheet for the message.

use dioxus::prelude::*;
use mesa_proto::ToolCallDelta;
use serde_json::Value;

use crate::ui::kit::icons::{Icon, IconName};
use crate::ui::shell::nav::Nav;
use crate::ui::shell::overlay::Overlay;

/// Longest command text shown in a step title.
const COMMAND_CHARS: usize = 40;

/// mesa-pilot tool names, shown with the phone glyph.
const PILOT_TOOLS: [&str; 11] = [
    "tap",
    "long_press",
    "swipe",
    "type_text",
    "press_key",
    "ui_snapshot",
    "capture_burst",
    "launch_app",
    "wait_for_ui",
    "install_apk",
    "return_to_mesa",
];

/// A string argument from the call's JSON arguments, if present.
fn arg_text(arguments: &str, keys: &[&str]) -> Option<String> {
    let value = serde_json::from_str::<Value>(arguments).ok()?;
    keys.iter()
        .find_map(|key| value.get(*key).and_then(Value::as_str))
        .map(str::to_owned)
}

/// `read_file` → `Read file`: the fallback title for unknown tools.
fn sentence_case(name: &str) -> String {
    let spaced = name.replace(['_', '-'], " ");
    let mut chars = spaced.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => String::new(),
    }
}

/// First `max` characters of `text`, with an ellipsis when cut.
fn clip(text: &str, max: usize) -> String {
    let single_line = text.lines().next().unwrap_or("").trim();
    if single_line.chars().count() > max {
        let head: String = single_line.chars().take(max).collect();
        format!("{head}…")
    } else {
        single_line.to_owned()
    }
}

/// Human title of one tool call. Never panics on malformed arguments.
pub fn step_title(call: &ToolCallDelta) -> String {
    let args = call.arguments.as_str();
    let path = || arg_text(args, &["path", "file_path", "rel"]);
    match call.name.as_str() {
        "run_command" => match arg_text(args, &["command", "cmd"]) {
            Some(command) => format!("Ran {}", clip(&command, COMMAND_CHARS)),
            None => "Ran a command".to_owned(),
        },
        "read_file" => path().map_or_else(|| "Read a file".to_owned(), |p| format!("Read {p}")),
        "list_dir" => path().map_or_else(|| "Listed files".to_owned(), |p| format!("Listed {p}")),
        "grep_search" => match arg_text(args, &["pattern", "query"]) {
            Some(pattern) => format!("Searched for “{}”", clip(&pattern, COMMAND_CHARS)),
            None => "Searched files".to_owned(),
        },
        "write_file" => path().map_or_else(|| "Wrote a file".to_owned(), |p| format!("Wrote {p}")),
        "edit_file" => path().map_or_else(|| "Edited a file".to_owned(), |p| format!("Edited {p}")),
        "video_frames" => "Looked at video frames".to_owned(),
        other => sentence_case(other),
    }
}

/// Glyph that leads a step.
pub fn step_icon(call: &ToolCallDelta) -> IconName {
    match call.name.as_str() {
        "run_command" => IconName::Prompt,
        "read_file" => IconName::File,
        "list_dir" => IconName::Folder,
        "grep_search" => IconName::Search,
        "write_file" | "edit_file" => IconName::Edit,
        "video_frames" => IconName::Image,
        name if PILOT_TOOLS.contains(&name) => IconName::Phone,
        _ => IconName::Code,
    }
}

/// `1 command`, `3 commands`.
fn counted(count: usize, noun: &str) -> String {
    if count == 1 {
        format!("1 {noun}")
    } else {
        format!("{count} {noun}s")
    }
}

/// One line for a finished group, e.g. `Ran 3 commands, edited 2 files`.
pub fn step_summary(calls: &[ToolCallDelta], thinking: bool) -> String {
    let (mut ran, mut read, mut edited, mut other) = (0, 0, 0, 0);
    for call in calls {
        match call.name.as_str() {
            "run_command" => ran += 1,
            "read_file" | "list_dir" | "grep_search" | "video_frames" => read += 1,
            "write_file" | "edit_file" => edited += 1,
            _ => other += 1,
        }
    }
    let failed = calls.iter().filter(|call| call.failed).count();
    let mut parts: Vec<String> = Vec::new();
    if thinking {
        parts.push("thought".to_owned());
    }
    if ran > 0 {
        parts.push(format!("ran {}", counted(ran, "command")));
    }
    if read > 0 {
        parts.push(format!("looked at {}", counted(read, "file")));
    }
    if edited > 0 {
        parts.push(format!("edited {}", counted(edited, "file")));
    }
    if other > 0 {
        parts.push(format!("used {}", counted(other, "tool")));
    }
    if parts.is_empty() {
        return "Worked".to_owned();
    }
    let mut text = parts.join(", ");
    if failed > 0 {
        text.push_str(&format!(", {failed} failed"));
    }
    sentence_case(&text)
}

/// What a running turn is doing right now: the newest `▸` line a CLI
/// harness wrote into its thinking, else the newest API tool call.
pub fn live_activity(thinking: &str, calls: &[ToolCallDelta]) -> String {
    let harness_line = thinking
        .lines()
        .rev()
        .find(|line| line.trim_start().starts_with('▸'))
        .map(|line| line.trim_start().trim_start_matches('▸').trim().to_owned());
    harness_line
        .or_else(|| calls.last().map(step_title))
        .unwrap_or_default()
}

/// Result lines shown in the detail view before the overflow note.
pub const RESULT_LINES: usize = 40;

/// The first `max` lines of a tool result, with an overflow count.
pub fn first_lines(text: &str, max: usize) -> String {
    let total = text.lines().count();
    let mut out = text.lines().take(max).collect::<Vec<_>>().join("\n");
    if total > max {
        out.push_str(&format!("\n… {} more lines", total - max));
    }
    out
}

/// One tappable step line. `live` shows the pulsing dot and the running
/// activity instead of a finished summary.
#[component]
pub fn StepLine(
    message_id: String,
    overlay: Signal<Overlay>,
    text: String,
    icon: IconName,
    live: bool,
    failed: bool,
) -> Element {
    let nav = use_context::<Nav>();
    let class = match (live, failed) {
        (true, _) => "step-line live",
        (false, true) => "step-line failed",
        (false, false) => "step-line",
    };
    rsx! {
        button {
            class: "{class}",
            r#type: "button",
            onclick: move |_| {
                let mut steps = nav.steps;
                steps.set(Some(message_id.clone()));
                let mut layer = overlay;
                layer.set(Overlay::Steps);
            },
            span { class: "step-glyph",
                if live {
                    span { class: "pulse-dot" }
                } else {
                    Icon { name: icon, size: 16 }
                }
            }
            span { class: "step-text", "{text}" }
            Icon { name: IconName::ChevronRight, size: 14 }
        }
    }
}

#[cfg(test)]
mod tests {
    use mesa_proto::ToolCallDelta;

    use super::{first_lines, live_activity, step_summary, step_title};

    fn call(name: &str, arguments: &str) -> ToolCallDelta {
        ToolCallDelta {
            id: format!("id-{name}"),
            name: name.to_owned(),
            arguments: arguments.to_owned(),
            result: Some("ok".to_owned()),
            failed: false,
        }
    }

    #[test]
    fn titles_follow_the_tool_and_its_arguments() {
        let run = call("run_command", r#"{"command":"cargo test --workspace"}"#);
        assert_eq!(step_title(&run), "Ran cargo test --workspace");
        let read = call("read_file", r#"{"path":"src/main.rs"}"#);
        assert_eq!(step_title(&read), "Read src/main.rs");
        let grep = call("grep_search", r#"{"pattern":"TODO"}"#);
        assert_eq!(step_title(&grep), "Searched for “TODO”");
        assert_eq!(step_title(&call("ui_snapshot", "{}")), "Ui snapshot");
    }

    #[test]
    fn long_commands_are_clipped() {
        let long = "x".repeat(80);
        let run = call("run_command", &format!(r#"{{"command":"{long}"}}"#));
        let title = step_title(&run);
        assert!(title.ends_with('…'), "{title}");
        assert_eq!(title.chars().count(), "Ran ".len() + 41);
    }

    #[test]
    fn bad_arguments_never_panic() {
        for args in ["", "not json", "[1,2]", r#"{"path":5}"#] {
            assert_eq!(step_title(&call("read_file", args)), "Read a file");
        }
        assert_eq!(step_title(&call("run_command", "{")), "Ran a command");
    }

    #[test]
    fn summaries_count_each_kind() {
        let calls = [
            call("run_command", "{}"),
            call("run_command", "{}"),
            call("run_command", "{}"),
            call("edit_file", "{}"),
            call("write_file", "{}"),
        ];
        assert_eq!(
            step_summary(&calls, false),
            "Ran 3 commands, edited 2 files"
        );
        assert_eq!(step_summary(&calls[..1], true), "Thought, ran 1 command");
        assert_eq!(step_summary(&[], true), "Thought");
        assert_eq!(step_summary(&[], false), "Worked");
    }

    #[test]
    fn failures_are_counted() {
        let mut bad = call("run_command", "{}");
        bad.failed = true;
        assert_eq!(step_summary(&[bad], false), "Ran 1 command, 1 failed");
    }

    #[test]
    fn live_activity_prefers_the_harness_line() {
        let calls = [call("read_file", r#"{"path":"a.rs"}"#)];
        assert_eq!(live_activity("hmm\n▸ Bash ls\n", &calls), "Bash ls");
        assert_eq!(live_activity("hmm", &calls), "Read a.rs");
        assert_eq!(live_activity("", &[]), "");
    }

    #[test]
    fn result_window_notes_the_overflow() {
        let text = (0..45)
            .map(|n| n.to_string())
            .collect::<Vec<_>>()
            .join("\n");
        let shown = first_lines(&text, 40);
        assert!(shown.contains("39"));
        assert!(shown.contains("… 5 more lines"), "{shown}");
        assert_eq!(first_lines("a\nb", 40), "a\nb");
    }
}

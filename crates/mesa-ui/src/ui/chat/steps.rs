//! Step lines: one muted line per group of things the agent did.
//!
//! The pure helpers here name a tool call (`step_title`), pick its glyph
//! (`step_icon`), summarise a group (`step_summary`) and phrase the live
//! activity of a running turn (`live_activity`). `StepLine` renders one
//! line; tapping it opens the Summary sheet for the message.

use std::sync::Arc;

use dioxus::prelude::*;
use gloo_timers::future::TimeoutFuture;
use mesa_proto::ToolCallDelta;
use serde_json::Value;

use crate::model::{
    monotonic_ms, page_hidden, ActiveStreamState, AppModel, LiveClock, LivePhase, QUIET_WARN_MS,
};
use crate::ui::kit::icons::{Icon, IconName};
use crate::ui::shell::nav::Nav;
use crate::ui::shell::overlay::Overlay;

/// Longest command text shown in a step title.
const COMMAND_CHARS: usize = 40;

/// mesa-pilot tool names, shown with the phone glyph.
const PILOT_TOOLS: [&str; 14] = [
    "tap",
    "long_press",
    "swipe",
    "draw_path",
    "run_actions",
    "wait_for_stable",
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

/// Unwrap a `call_mcp_tool` wrapper into its inner tool name/arguments.
fn mcp_inner_call(call: &ToolCallDelta) -> Option<ToolCallDelta> {
    if call.name != "call_mcp_tool" {
        return None;
    }
    let value = serde_json::from_str::<Value>(&call.arguments).ok()?;
    let name = value
        .get("ToolName")
        .or_else(|| value.get("tool_name"))
        .and_then(Value::as_str)?
        .trim();
    if name.is_empty() {
        return None;
    }
    let arguments = value
        .get("Arguments")
        .or_else(|| value.get("arguments"))
        .map(|val| match val {
            Value::String(text) => text.clone(),
            other => other.to_string(),
        })
        .unwrap_or_else(|| call.arguments.clone());
    Some(ToolCallDelta {
        id: call.id.clone(),
        name: name.to_owned(),
        arguments,
        result: call.result.clone(),
        failed: call.failed,
    })
}

/// Human title of one tool call. Never panics on malformed arguments.
pub fn step_title(call: &ToolCallDelta) -> String {
    if let Some(inner) = mcp_inner_call(call) {
        return step_title(&inner);
    }
    let args = call.arguments.as_str();
    let path = || arg_text(args, &["path", "file_path", "rel", "file", "TargetFile"]);
    match call.name.as_str() {
        "run_command" | "Bash" => match arg_text(args, &["command", "cmd", "CommandLine"]) {
            Some(command) => format!("Ran {}", clip(&command, COMMAND_CHARS)),
            None => "Ran a command".to_owned(),
        },
        "read_file" | "Read" | "view_file" => {
            path().map_or_else(|| "Read a file".to_owned(), |p| format!("Read {p}"))
        }
        "list_dir" | "LS" => {
            path().map_or_else(|| "Listed files".to_owned(), |p| format!("Listed {p}"))
        }
        "grep_search" | "Grep" => match arg_text(args, &["pattern", "query", "Query"]) {
            Some(pattern) => format!("Searched for “{}”", clip(&pattern, COMMAND_CHARS)),
            None => "Searched files".to_owned(),
        },
        "Glob" | "find_by_name" => match arg_text(args, &["pattern", "Pattern", "glob"]) {
            Some(pattern) => format!("Found {}", clip(&pattern, COMMAND_CHARS)),
            None => "Found files".to_owned(),
        },
        "write_file" | "Write" | "write_to_file" => {
            path().map_or_else(|| "Wrote a file".to_owned(), |p| format!("Wrote {p}"))
        }
        "edit_file" | "Edit" | "replace_file_content" | "multi_replace_file_content" => {
            path().map_or_else(|| "Edited a file".to_owned(), |p| format!("Edited {p}"))
        }
        "video_frames" => "Looked at video frames".to_owned(),
        other => sentence_case(other),
    }
}

/// Glyph that leads a step.
pub fn step_icon(call: &ToolCallDelta) -> IconName {
    if let Some(inner) = mcp_inner_call(call) {
        return step_icon(&inner);
    }
    match call.name.as_str() {
        "run_command" | "Bash" => IconName::Prompt,
        "read_file" | "Read" | "view_file" => IconName::File,
        "list_dir" | "LS" => IconName::Folder,
        "grep_search" | "Grep" | "Glob" | "find_by_name" => IconName::Search,
        "write_file"
        | "Write"
        | "write_to_file"
        | "edit_file"
        | "Edit"
        | "replace_file_content"
        | "multi_replace_file_content" => IconName::Edit,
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
/// Production renders groups through [`step_summary_of`]; this owned-slice
/// form is the test entry point.
#[cfg(test)]
pub fn step_summary(calls: &[ToolCallDelta], thinking: bool) -> String {
    let borrowed: Vec<&ToolCallDelta> = calls.iter().collect();
    step_summary_of(&borrowed, thinking)
}

/// [`step_summary`] over borrowed calls, so a group summary never copies
/// the calls' arguments or results.
pub fn step_summary_of(calls: &[&ToolCallDelta], thinking: bool) -> String {
    let (mut ran, mut read, mut edited, mut other) = (0, 0, 0, 0);
    for call in calls {
        match call.name.as_str() {
            "run_command" | "Bash" => ran += 1,
            "read_file" | "Read" | "view_file" | "list_dir" | "LS" | "grep_search" | "Grep"
            | "Glob" | "find_by_name" | "video_frames" => read += 1,
            "write_file"
            | "Write"
            | "write_to_file"
            | "edit_file"
            | "Edit"
            | "replace_file_content"
            | "multi_replace_file_content" => edited += 1,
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

/// Tool/CLI activity that is current right now.
///
/// Only calls still outstanding (`result.is_none()`, matched by call id so
/// overlapping tools all show) count; a finished tool is never repeated. With
/// none outstanding, the trailing `▸` harness line counts only when it is the
/// last thinking line and the caller says it is `fresh` (recent progress).
pub fn live_activity(thinking: &str, calls: &[ToolCallDelta], fresh: bool) -> String {
    let open: Vec<String> = calls
        .iter()
        .filter(|call| call.result.is_none())
        .map(step_title)
        .collect();
    match open.len() {
        0 => {}
        1 | 2 => return open.join(" · "),
        extra => return format!("{} · {} · +{} more", open[0], open[1], extra - 2),
    }
    if !fresh {
        return String::new();
    }
    let Some(last) = thinking.lines().rev().find(|line| !line.trim().is_empty()) else {
        return String::new();
    };
    match last.trim_start().strip_prefix('▸').map(str::trim) {
        Some(rest)
            if !rest.is_empty()
                && !rest.starts_with("system_message")
                && !rest.starts_with("error_message")
                && !rest.starts_with('{')
                && !rest.starts_with('[') =>
        {
            rest.to_owned()
        }
        _ => String::new(),
    }
}

/// What the live line says for one turn, plus the optional quiet warning.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LiveReadout {
    pub text: String,
    pub warning: Option<String>,
    /// Hide the line while text/thinking already stream on screen.
    pub visible: bool,
}

/// Quiet time within which a thinking phase still counts as live.
const THINKING_FRESH_MS: u64 = 15_000;

/// `1m 30s` style duration for the quiet counters.
pub fn format_quiet(ms: u64) -> String {
    let secs = ms / 1000;
    match (secs / 3600, (secs / 60) % 60, secs % 60) {
        (0, 0, s) => format!("{s}s"),
        (0, m, s) => format!("{m}m {s}s"),
        (h, m, _) => format!("{h}h {m}m"),
    }
}

/// Compose the shared chat/Summary readout from the turn's tool calls, its
/// thinking text, its live clock and whether a permission prompt is pending.
/// `now_ms` is the caller's monotonic clock reading.
pub fn live_readout(
    thinking: &str,
    calls: &[ToolCallDelta],
    clock: &LiveClock,
    waiting_user: bool,
    now_ms: u64,
) -> LiveReadout {
    let quiet = clock.quiet_ms(now_ms);
    let warn = !waiting_user && quiet.is_some_and(|ms| ms >= QUIET_WARN_MS);
    let warning = quiet
        .filter(|_| warn)
        .map(|ms| format!("No new activity for {}", format_quiet(ms)));
    let fresh =
        clock.phase() == LivePhase::Thinking && quiet.is_some_and(|ms| ms <= THINKING_FRESH_MS);
    let tools = live_activity(thinking, calls, fresh);
    let (text, visible) = if !tools.is_empty() {
        (tools, true)
    } else if waiting_user {
        ("Waiting for your permission".to_owned(), true)
    } else {
        match (clock.phase(), quiet) {
            (_, None) => ("Working".to_owned(), true),
            (LivePhase::Text, _) => ("Writing response".to_owned(), warning.is_some()),
            // Same freshness as `fresh` above: one decision for chat and Summary.
            (LivePhase::Thinking, Some(ms)) if ms <= THINKING_FRESH_MS => {
                ("Thinking".to_owned(), true)
            }
            (_, Some(ms)) if ms >= 1000 => {
                (format!("Waiting for response · {}", format_quiet(ms)), true)
            }
            _ => ("Waiting for response".to_owned(), true),
        }
    };
    LiveReadout {
        text,
        warning,
        visible,
    }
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

/// The one live status shared by the chat row (`overlay: Some`) and the
/// Summary timeline (`overlay: None`). A single 1 s foreground timer lives
/// inside this leaf component, so only this line re-renders per second and
/// it is gone (timer included) the moment the turn stops streaming.
#[component]
pub fn LiveActivityLine(
    app: Signal<AppModel>,
    stream: Signal<ActiveStreamState>,
    message_id: String,
    thinking: String,
    /// The turn's live tool trace, shared (not copied) with its stream entry.
    calls: Arc<Vec<ToolCallDelta>>,
    overlay: Option<Signal<Overlay>>,
) -> Element {
    let mut now = use_signal(monotonic_ms);
    use_future(move || async move {
        loop {
            TimeoutFuture::new(1_000).await;
            // Tick only while this line is on screen: a hidden page or the
            // chat row under an open Summary skips the write (no re-render),
            // and the first tick after returning refreshes the reading.
            let covered = overlay.is_some_and(|layer| *layer.peek() == Overlay::Steps);
            if !covered && !page_hidden() {
                now.set(monotonic_ms());
            }
        }
    });
    let clock = stream
        .read()
        .clocks
        .get(&message_id)
        .cloned()
        .unwrap_or_default();
    let waiting = app.read().is_waiting_on(&message_id);
    let readout = live_readout(&thinking, &calls, &clock, waiting, now());
    let warning = readout.warning.clone();
    let text = readout.text.clone();
    match overlay {
        Some(overlay) if readout.visible => rsx! {
            StepLine {
                message_id: message_id.clone(),
                overlay,
                text,
                icon: IconName::Code,
                live: true,
                failed: false,
            }
            if let Some(warning) = warning {
                div { class: "quiet-warning", role: "status", "{warning}" }
            }
        },
        Some(_) => rsx! {},
        None => rsx! {
            div { class: "tl-step live",
                span { class: "tl-node", span { class: "pulse-dot" } }
                div { class: "tl-body",
                    span { class: "tl-title shimmer", "{text}" }
                    if let Some(warning) = warning {
                        div { class: "quiet-warning", role: "status", "{warning}" }
                    }
                }
            }
        },
    }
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
            onclick: move |evt| {
                evt.stop_propagation();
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

    use super::{first_lines, live_activity, live_readout, step_summary, step_title};
    use crate::model::{LiveClock, QUIET_WARN_MS};
    use mesa_proto::StreamDelta;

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
    fn live_activity_never_repeats_a_finished_tool() {
        let finished = [call("read_file", r#"{"path":"a.rs"}"#)];
        // The result arrived: the Read indicator is gone, silent or not.
        assert_eq!(live_activity("hmm", &finished, true), "");
        assert_eq!(live_activity("", &finished, false), "");
        assert_eq!(live_activity("", &[], true), "");
    }

    #[test]
    fn live_activity_uses_only_a_fresh_trailing_harness_line() {
        let finished = [call("read_file", r#"{"path":"a.rs"}"#)];
        assert_eq!(
            live_activity("hmm\n▸ Bash ls\n", &finished, true),
            "Bash ls"
        );
        // Stale CLI activity (or one followed by newer thinking) is not current.
        assert_eq!(live_activity("hmm\n▸ Bash ls\n", &finished, false), "");
        assert_eq!(live_activity("▸ Bash ls\nnow thinking", &[], true), "");
    }

    #[test]
    fn live_activity_lists_every_outstanding_call() {
        let mut first = call("Read", r#"{"file_path":"src/lib.rs"}"#);
        first.result = None;
        let mut second = call("Bash", r#"{"command":"ls"}"#);
        second.result = None;
        let done = call("Edit", r#"{"file_path":"app.rs"}"#);
        assert_eq!(
            live_activity(
                "▸ system_message\n▸ {\"raw\":1}\n",
                std::slice::from_ref(&first),
                false
            ),
            "Read src/lib.rs"
        );
        assert_eq!(
            live_activity("", &[first, done, second], false),
            "Read src/lib.rs · Ran ls"
        );
        assert_eq!(
            live_activity(
                "▸ error_message\n▸ {\"raw\":1}\n▸ system_message",
                &[],
                true,
            ),
            ""
        );
    }

    #[test]
    fn harness_and_mcp_tool_titles_are_human_readable() {
        assert_eq!(
            step_title(&call("Edit", r#"{"file_path":"app.rs"}"#)),
            "Edited app.rs"
        );
        assert_eq!(
            step_title(&call("Bash", r#"{"command":"ls -la"}"#)),
            "Ran ls -la"
        );
        assert_eq!(
            step_title(&call(
                "call_mcp_tool",
                r#"{"ToolName":"tap","Arguments":{"x":1}}"#
            )),
            "Tap"
        );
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

    fn delta(thinking: &str, call: Option<ToolCallDelta>) -> StreamDelta {
        StreamDelta {
            session_id: "s".to_owned(),
            message_id: "m".to_owned(),
            text_delta: String::new(),
            thinking_delta: thinking.to_owned(),
            tool_call: call,
        }
    }

    /// Thinking, a tool start and completion, then silence with empty text.
    fn replayed_then_quiet() -> (LiveClock, Vec<ToolCallDelta>) {
        let mut clock = LiveClock::begin(0);
        clock.note_delta(&delta("planning", None), 1_000);
        let mut running = call("read_file", r#"{"path":"a"}"#);
        running.result = None;
        clock.note_delta(&delta("", Some(running)), 2_000);
        let done = call("read_file", r#"{"path":"a"}"#);
        clock.note_delta(&delta("", Some(done.clone())), 3_000);
        (clock, vec![done])
    }

    #[test]
    fn silence_after_replayed_work_shows_only_the_waiting_line() {
        let (clock, calls) = replayed_then_quiet();
        let at_89 = live_readout("planning", &calls, &clock, false, 3_000 + QUIET_WARN_MS - 1);
        assert_eq!(at_89.text, "Waiting for response · 1m 29s");
        assert!(at_89.visible);
        assert_eq!(at_89.warning, None);
        let at_90 = live_readout("planning", &calls, &clock, false, 3_000 + QUIET_WARN_MS);
        assert_eq!(at_90.text, "Waiting for response · 1m 30s");
        assert_eq!(at_90.warning.as_deref(), Some("No new activity for 1m 30s"));
    }

    #[test]
    fn a_genuine_delta_clears_the_warning_and_waiting_user_suppresses_it() {
        let (mut clock, calls) = replayed_then_quiet();
        let late = 3_000 + QUIET_WARN_MS + 5_000;
        assert!(live_readout("", &calls, &clock, false, late)
            .warning
            .is_some());
        let waiting = live_readout("", &calls, &clock, true, late);
        assert_eq!(waiting.text, "Waiting for your permission");
        assert_eq!(waiting.warning, None);
        assert!(clock.note_delta(&delta("more thought", None), late));
        let fresh = live_readout("more thought", &calls, &clock, false, late + 1_000);
        assert_eq!(fresh.warning, None);
        assert_eq!(fresh.text, "Thinking");
    }

    #[test]
    fn reattached_quiet_time_drives_the_same_readout() {
        let clock = LiveClock::anchored(2_000, 120_000);
        let readout = live_readout("", &[], &clock, false, 2_000);
        assert_eq!(
            readout.warning.as_deref(),
            Some("No new activity for 2m 0s")
        );
    }
}

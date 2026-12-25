//! Step lines: one muted line per group of things the agent did.
//!
//! `step_facts` says what one tool call was about. Here, a group is summarised
//! (`step_summary`) and the live activity of a running turn is phrased
//! (`live_activity`). `StepLine` renders one line; tapping it opens the Summary
//! sheet for the message.

use dioxus::prelude::*;
use mesa_proto::ToolCallDelta;

use crate::ui::chat::step_facts::{sentence_case, Kind, Step};
use crate::ui::kit::icons::{Icon, IconName};
use crate::ui::shell::nav::Nav;
use crate::ui::shell::overlay::Overlay;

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
        match Step::of(call).kind {
            Kind::Command => ran += 1,
            Kind::Read | Kind::List | Kind::Search | Kind::Find | Kind::Frames => read += 1,
            Kind::Write | Kind::Edit => edited += 1,
            Kind::Plan | Kind::Question => {}
            Kind::Web | Kind::Page | Kind::Helper | Kind::Phone | Kind::Other => other += 1,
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
        let planned = !calls.is_empty() && calls.iter().all(|c| Step::of(c).kind == Kind::Plan);
        return if planned {
            "Planned the steps"
        } else {
            "Worked"
        }
        .to_owned();
    }
    let mut text = parts.join(", ");
    if failed > 0 {
        text.push_str(&format!(", {failed} failed"));
    }
    sentence_case(&text)
}

/// What a running turn is doing right now: the call that is not finished, or what the agent
/// says that it waits for. Between two steps it thinks, or it `writes` its answer. The name of a
/// finished step would look as if that step took all the time.
pub fn live_activity(thinking: &str, calls: &[ToolCallDelta], writes: bool) -> String {
    if let Some(running) = calls.iter().rev().find(|call| call.result.is_none()) {
        return Step::of(running).doing();
    }
    let newest = thinking.lines().rev().find(|line| !line.trim().is_empty());
    let waits_for = newest
        .and_then(|line| line.trim_start().strip_prefix('▸'))
        .map(str::trim)
        .filter(|words| {
            let noise = ["Going on", "system_message", "error_message", "{", "["];
            !words.is_empty() && !noise.iter().any(|start| words.starts_with(start))
        });
    match waits_for {
        Some(words) => words.to_owned(),
        None if calls.is_empty() => String::new(),
        None if writes => "Writing the answer".to_owned(),
        None => "Thinking".to_owned(),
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

    use super::{first_lines, live_activity, step_summary};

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
        let waits = "hmm\n▸ Claude is overloaded. Trying again\n";
        assert_eq!(
            live_activity(waits, &calls, false),
            "Claude is overloaded. Trying again"
        );
        assert_eq!(live_activity("", &[], false), "");
    }

    #[test]
    fn a_finished_step_is_not_what_it_does_now() {
        let calls = [call("ExitPlanMode", r#"{"plan":"Do it"}"#)];
        assert_eq!(live_activity("hmm", &calls, false), "Thinking");
        assert_eq!(live_activity("hmm", &calls, true), "Writing the answer");
        let old = "▸ Claude is overloaded\n▸ Going on\nhmm";
        assert_eq!(live_activity(old, &calls, false), "Thinking");
    }

    #[test]
    fn live_activity_prefers_in_flight_tool_and_ignores_noise() {
        let mut running = call("Read", r#"{"file_path":"src/lib.rs"}"#);
        running.result = None;
        assert_eq!(
            live_activity("▸ system_message\n▸ {\"raw\":1}\n", &[running], false),
            "Reading lib.rs"
        );
        assert_eq!(
            live_activity(
                "▸ error_message\n▸ {\"raw\":1}\n▸ system_message",
                &[],
                false
            ),
            ""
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
}

//! The Summary sheet: a vertical timeline of everything the agent did in
//! one reply. Tapping a tool step opens its request and response in place.

use dioxus::prelude::*;
use mesa_proto::{MessageStatus, ToolCallDelta};
use serde_json::Value;

use crate::model::{ActiveStreamState, AppModel, MessageView};
use crate::ui::chat::message::live_view;
use crate::ui::chat::steps::{first_lines, live_activity, step_icon, step_title, RESULT_LINES};
use crate::ui::kit::icons::{Icon, IconName};
use crate::ui::kit::sheet::Sheet;
use crate::ui::shell::nav::{use_back_layer, Nav};
use crate::ui::shell::overlay::Overlay;

/// Arguments pretty-printed when they parse as JSON, verbatim otherwise.
fn pretty_args(arguments: &str) -> String {
    serde_json::from_str::<Value>(arguments)
        .and_then(|value| serde_json::to_string_pretty(&value))
        .unwrap_or_else(|_| arguments.to_owned())
}

/// The reasoning text without CLI-harness `▸` activity lines.
fn reasoning_text(raw: &str) -> String {
    mesa_proto::clean_thinking_text(raw)
        .lines()
        .filter(|line| !line.starts_with('▸'))
        .collect::<Vec<_>>()
        .join("\n")
}

#[component]
pub fn StepsSheet(
    app: Signal<AppModel>,
    stream: Signal<ActiveStreamState>,
    mut overlay: Signal<Overlay>,
) -> Element {
    let nav = use_context::<Nav>();
    let target = (nav.steps)();
    let found: Option<MessageView> = target.and_then(|id| {
        app.read()
            .messages
            .iter()
            .find(|view| view.msg.id == id)
            .cloned()
    });
    let mut detail = use_signal(|| None::<String>);
    // Android Back closes an open tool-call detail before the sheet.
    let close_detail = use_callback(move |()| detail.set(None));
    use_back_layer(detail().is_some(), close_detail);
    let on_close = move |_| overlay.set(Overlay::None);
    let Some(view) = found.map(|row| live_view(row, stream)) else {
        return rsx! {
            Sheet { title: "Summary".to_owned(), on_close,
                p { class: "empty-note", "Nothing to show." }
            }
        };
    };
    let open_call = detail().and_then(|id| {
        view.msg
            .tool_trace
            .iter()
            .find(|call| call.id == id)
            .cloned()
    });
    rsx! {
        Sheet { title: "Summary".to_owned(), on_close,
            if let Some(call) = open_call {
                CallDetail { call, detail }
            } else {
                Timeline { view, detail }
            }
        }
    }
}

/// One item in the Summary timeline: a separate thought card or a tool call.
#[derive(Clone, PartialEq, Eq)]
enum TimelineEntry {
    Thought { key: String, text: String },
    Tool(ToolCallDelta),
}

/// Build chronological interleaved thought cards and tool calls.
fn timeline_entries(view: &MessageView) -> Vec<TimelineEntry> {
    let mut entries = Vec::new();
    let total_tools = view.msg.tool_trace.len();
    let legacy_reasoning = if view.msg.thinking_steps.is_empty() {
        reasoning_text(&view.msg.thinking)
    } else {
        String::new()
    };
    for idx in 0..=total_tools {
        if view.msg.thinking_steps.is_empty() {
            if idx == 0 && !legacy_reasoning.is_empty() {
                entries.push(TimelineEntry::Thought {
                    key: "thought-legacy-0".to_owned(),
                    text: legacy_reasoning.clone(),
                });
            }
        } else {
            for (t_idx, step) in view
                .msg
                .thinking_steps
                .iter()
                .filter(|step| step.before_tool == idx)
                .enumerate()
            {
                let cleaned = reasoning_text(&step.text);
                if !cleaned.is_empty() {
                    entries.push(TimelineEntry::Thought {
                        key: format!("thought-{idx}-{t_idx}"),
                        text: cleaned,
                    });
                }
            }
        }
        if let Some(call) = view.msg.tool_trace.get(idx).cloned() {
            entries.push(TimelineEntry::Tool(call));
        }
    }
    entries
}

/// Interleaved thinking steps and tool calls in chronological order, then
/// the live step when still streaming.
#[component]
fn Timeline(view: MessageView, mut detail: Signal<Option<String>>) -> Element {
    let streaming = view.msg.status == MessageStatus::Streaming;
    let entries = timeline_entries(&view);
    let has_entries = !entries.is_empty();
    let activity = live_activity(&view.msg.thinking, &view.msg.tool_trace);
    let live_text = if activity.is_empty() {
        "Thinking".to_owned()
    } else {
        activity
    };
    rsx! {
        div { class: "timeline",
            for entry in entries {
                match entry {
                    TimelineEntry::Thought { key, text } => rsx! {
                        div { key: "{key}", class: "tl-step thinking",
                            span { class: "tl-node", span { class: "tl-dot" } }
                            div { class: "tl-body",
                                div { class: "tl-thought-card",
                                    p { class: "tl-prose", "{text}" }
                                }
                            }
                        }
                    },
                    TimelineEntry::Tool(call) => {
                        let id = call.id.clone();
                        let class = if call.failed {
                            "tl-step tool failed"
                        } else {
                            "tl-step tool"
                        };
                        rsx! {
                            button {
                                key: "{call.id}",
                                class: "{class}",
                                r#type: "button",
                                onclick: move |_| detail.set(Some(id.clone())),
                                span { class: "tl-node", Icon { name: step_icon(&call), size: 16 } }
                                div { class: "tl-body",
                                    span { class: "tl-title", "{step_title(&call)}" }
                                }
                                Icon { name: IconName::ChevronRight, size: 14 }
                            }
                        }
                    }
                }
            }
            if streaming {
                div { class: "tl-step live",
                    span { class: "tl-node", span { class: "pulse-dot" } }
                    div { class: "tl-body",
                        span { class: "tl-title shimmer", "{live_text}" }
                    }
                }
            }
            if !has_entries && !streaming {
                p { class: "empty-note", "No steps were recorded for this reply." }
            }
        }
    }
}

/// Request, description and response of one tool call.
#[component]
fn CallDetail(call: ToolCallDelta, mut detail: Signal<Option<String>>) -> Element {
    let request = pretty_args(&call.arguments);
    let response = call
        .result
        .as_deref()
        .map(|text| first_lines(text, RESULT_LINES));
    rsx! {
        div { class: "call-detail",
            button {
                class: "back-link",
                r#type: "button",
                onclick: move |_| detail.set(None),
                Icon { name: IconName::Back, size: 16 }
                "All steps"
            }
            div { class: "section-label", "Request" }
            pre { class: "code-box", "{request}" }
            div { class: "section-label", "Description" }
            p { class: "call-desc", "{step_title(&call)}" }
            div { class: "section-label", "Response" }
            if let Some(text) = response {
                pre { class: if call.failed { "code-box failed" } else { "code-box" }, "{text}" }
            } else {
                p { class: "empty-note", "Running…" }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{pretty_args, reasoning_text};

    #[test]
    fn json_arguments_are_pretty_printed_and_text_is_kept() {
        let pretty = pretty_args(r#"{"path":"a.rs"}"#);
        assert!(pretty.contains("\n  \"path\": \"a.rs\""), "{pretty}");
        assert_eq!(pretty_args("not json"), "not json");
    }

    #[test]
    fn reasoning_drops_harness_activity_lines() {
        assert_eq!(reasoning_text("plan\n▸ Bash ls\nmore"), "plan\nmore");
    }
}

//! The Summary sheet: a vertical timeline of everything the agent did in
//! one reply. Tapping a tool step opens its request and response in place.

use dioxus::prelude::*;
use mesa_proto::{MessageStatus, ToolCallDelta};
use serde_json::Value;

use crate::app_model::{ActiveStreamState, AppModel, MessageView};
use crate::components::icons::{Icon, IconName};
use crate::components::message::live_view;
use crate::components::nav::Nav;
use crate::components::overlay::Overlay;
use crate::components::sheet::Sheet;
use crate::components::steps::{first_lines, live_activity, step_icon, step_title, RESULT_LINES};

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
    let detail = use_signal(|| None::<String>);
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

/// Thinking, then every tool call in order, then the live step.
#[component]
fn Timeline(view: MessageView, mut detail: Signal<Option<String>>) -> Element {
    let streaming = view.msg.status == MessageStatus::Streaming;
    let reasoning = reasoning_text(&view.msg.thinking);
    let activity = live_activity(&view.msg.thinking, &view.msg.tool_trace);
    let live_text = if activity.is_empty() {
        "Thinking".to_owned()
    } else {
        activity
    };
    rsx! {
        div { class: "timeline",
            if !reasoning.is_empty() {
                div { class: "tl-step",
                    span { class: "tl-node", span { class: "tl-dot" } }
                    div { class: "tl-body",
                        p { class: "tl-prose", "{reasoning}" }
                    }
                }
            }
            for call in view.msg.tool_trace.iter().cloned() {
                {
                    let id = call.id.clone();
                    let class = if call.failed { "tl-step tool failed" } else { "tl-step tool" };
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
            if streaming {
                div { class: "tl-step live",
                    span { class: "tl-node", span { class: "pulse-dot" } }
                    div { class: "tl-body",
                        span { class: "tl-title shimmer", "{live_text}" }
                    }
                }
            }
            if reasoning.is_empty() && view.msg.tool_trace.is_empty() && !streaming {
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

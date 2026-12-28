//! The Summary sheet: a vertical timeline of everything the agent did in one reply.
//! Tapping a step opens its page. The list stays where it was underneath.

use std::rc::Rc;

use dioxus::prelude::*;
use mesa_proto::{MessageStatus, ToolCallDelta};

use crate::bridge;
use crate::model::{ActiveStreamState, AppModel, MessageView};
use crate::ui::chat::message::{live_view, writes};
use crate::ui::chat::step_facts::{Body, Fact, Kind, Progress, Step};
use crate::ui::chat::steps::{first_lines, live_activity, step_summary, RESULT_LINES};
use crate::ui::kit::icons::{Icon, IconName};
use crate::ui::kit::parts::PageHead;
use crate::ui::kit::sheet::Sheet;
use crate::ui::kit::stack::use_page_stack;
use crate::ui::shell::nav::{use_back_layer, Nav};
use crate::ui::shell::overlay::Overlay;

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
    let found: Option<Rc<MessageView>> = target.and_then(|id| {
        app.read()
            .messages
            .iter()
            .find(|view| view.msg.id == id)
            .cloned()
    });
    let mut open = use_signal(|| None::<String>);
    // Android Back closes an open step before the sheet.
    let to_list = use_callback(move |()| open.set(None));
    use_back_layer(open().is_some(), to_list);
    let layers = use_page_stack(
        [Page::List]
            .into_iter()
            .chain(open().map(Page::Step))
            .collect(),
    );
    let Some(view) = found.map(|row| live_view(row, stream)) else {
        return rsx! {
            Sheet {
                title: "Steps".to_owned(),
                on_close: move |()| overlay.set(Overlay::None),
                p { class: "empty-note", "Nothing to show." }
            }
        };
    };
    let calls = &view.msg.tool_trace;
    let at = open().and_then(|id| calls.iter().position(|call| call.id == id));
    let title = at.map_or_else(
        || "Steps".to_owned(),
        |at| format!("Step {} of {}", at + 1, calls.len()),
    );
    rsx! {
        div { class: "scrim", onclick: move |_| overlay.set(Overlay::None) }
        section { class: "sheet", role: "dialog", aria_label: "{title}",
            div { class: "sheet-grab", div { class: "sheet-grabber" } }
            PageHead {
                title: title.clone(),
                back: at.is_some(),
                confirm: false,
                on_close: move |()| {
                    if open.peek().is_some() {
                        to_list.call(());
                    } else {
                        overlay.set(Overlay::None);
                    }
                },
                on_dismiss: move |()| overlay.set(Overlay::None),
                on_confirm: move |()| {},
            }
            div { class: "sheet-stack",
                for layer in layers {
                    div {
                        key: "{layer.page.key()}",
                        class: "stack-page {layer.class}",
                        aria_hidden: (!layer.active).to_string(),
                        "inert": if !layer.active { "" },
                        div {
                            class: "sheet-body",
                            id: if layer.page == Page::List { LIST_ID },
                            match &layer.page {
                                Page::List => rsx! {
                                    Timeline { view: view.clone(), open }
                                },
                                Page::Step(id) => rsx! {
                                    if let Some(call) = calls.iter().find(|call| call.id == *id) {
                                        StepPage { call: call.clone() }
                                    }
                                },
                            }
                        }
                    }
                }
            }
        }
    }
}

/// The scroll area of the list.
const LIST_ID: &str = "steps-list";

#[derive(Clone, PartialEq)]
enum Page {
    List,
    /// The id of a tool call.
    Step(String),
}

impl Page {
    fn key(&self) -> &str {
        match self {
            Self::List => "list",
            Self::Step(id) => id,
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
fn Timeline(view: Rc<MessageView>, mut open: Signal<Option<String>>) -> Element {
    let streaming = view.msg.status == MessageStatus::Streaming;
    let entries = timeline_entries(&view);
    let has_entries = !entries.is_empty();
    let writes = writes(&view);
    let activity = live_activity(&view.msg.thinking, &view.msg.tool_trace, writes);
    let live_text = if writes && view.msg.tool_trace.is_empty() {
        "Writing the answer".to_owned()
    } else if activity.is_empty() {
        "Thinking".to_owned()
    } else {
        activity
    };
    // While it works, the newest step is the one to see. It is at the end.
    let count = entries.len();
    let mut shown = use_signal(|| false);
    use_effect(use_reactive!(|(count, streaming)| {
        if streaming && count > 0 {
            bridge::follow_end(LIST_ID, !*shown.peek());
        }
        shown.set(true);
    }));
    rsx! {
        div { class: "timeline",
            if !view.msg.tool_trace.is_empty() {
                p { class: "tl-sum", "{step_summary(&view.msg.tool_trace, false)}" }
            }
            for entry in entries {
                match entry {
                    TimelineEntry::Thought { key, text } => rsx! {
                        div { key: "{key}", class: "tl-step thinking",
                            span { class: "tl-node", span { class: "tl-dot" } }
                            div { class: "tl-body",
                                div { class: "tl-thought-card",
                                    p { class: "tl-prose",
                                        for (at, part) in text.split("**").enumerate() {
                                            if at % 2 == 1 {
                                                strong { "{part}" }
                                            } else {
                                                "{part}"
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    },
                    TimelineEntry::Tool(call) => {
                        let id = call.id.clone();
                        let step = Step::of(&call);
                        let note = step.note();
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
                                onclick: move |_| open.set(Some(id.clone())),
                                span { class: "tl-node", Icon { name: step.kind.icon(), size: 16 } }
                                div { class: "tl-body",
                                    span { class: "tl-title", "{step.title()}" }
                                    if !note.is_empty() {
                                        span { class: "tl-note", "{note}" }
                                    }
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

/// Everything about one tool call.
#[component]
fn StepPage(call: ToolCallDelta) -> Element {
    let step = Step::of(&call);
    let result = step.result();
    // The plan says it all.
    let silent = step.kind == Kind::Plan && result == Some("");
    rsx! {
        div { class: if call.failed { "step-head failed" } else { "step-head" },
            span { class: "tl-node", Icon { name: step.kind.icon(), size: 18 } }
            p { class: "step-title", "{step.title()}" }
        }
        for fact in step.facts() {
            FactView { key: "{fact.label}", fact }
        }
        if !silent {
            div { class: "section-label", if call.failed { "What went wrong" } else { "Result" } }
        }
        match result {
            Some("") if silent => rsx! {},
            None => rsx! { p { class: "step-words shimmer", "Still running…" } },
            Some("") => rsx! { p { class: "step-words", "Done. The tool sent no text back." } },
            Some(text) => rsx! {
                pre { class: if call.failed { "code-box wraps failed" } else { "code-box wraps" },
                    "{first_lines(text, RESULT_LINES)}"
                }
            },
        }
    }
}

#[component]
fn FactView(fact: Fact) -> Element {
    rsx! {
        div { class: "section-label", "{fact.label}" }
        match fact.body {
            Body::Code(text) => rsx! { pre { class: "code-box wraps", "{first_lines(&text, RESULT_LINES)}" } },
            Body::Words(text) => rsx! { p { class: "step-words", "{text}" } },
            Body::Plan(entries) => rsx! {
                ul { class: "step-plan",
                    for (at, (progress, text)) in entries.into_iter().enumerate() {
                        li {
                            key: "{at}",
                            class: match progress {
                                Progress::Done => "done",
                                Progress::Now => "now",
                                Progress::Later => "later",
                            },
                            span { class: "plan-mark",
                                if progress == Progress::Done {
                                    Icon { name: IconName::Check, size: 14 }
                                }
                            }
                            "{text}"
                        }
                    }
                }
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::reasoning_text;

    #[test]
    fn reasoning_drops_harness_activity_lines() {
        assert_eq!(reasoning_text("plan\n▸ Bash ls\nmore"), "plan\nmore");
    }
}

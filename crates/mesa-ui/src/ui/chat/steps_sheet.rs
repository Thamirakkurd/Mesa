//! The Summary sheet: a vertical timeline of everything the agent did in
//! one reply. Tapping a tool step opens its request and response in place.

use std::collections::HashMap;
use std::sync::Arc;

use dioxus::prelude::*;
use mesa_proto::{MessageStatus, ToolCallDelta};
use serde_json::Value;

use crate::model::{ActiveStreamState, AppModel, MessageView};
use crate::ui::chat::message::live_display;
use crate::ui::chat::steps::{first_lines, step_icon, step_title, LiveActivityLine, RESULT_LINES};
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
    // A streaming row is shown as its display copy, built from the stored row
    // by reference: the persisted trace is never cloned for it. A settled row
    // is copied once, as before.
    let found: Option<Arc<MessageView>> = target.and_then(|id| {
        let app = app.read();
        let row = app.messages.iter().find(|view| view.msg.id == id)?;
        let live = stream.read();
        Some(Arc::new(
            live_display(row, &live).unwrap_or_else(|| row.clone()),
        ))
    });
    let mut detail = use_signal(|| None::<String>);
    // Android Back closes an open tool-call detail before the sheet.
    let close_detail = use_callback(move |()| detail.set(None));
    use_back_layer(detail().is_some(), close_detail);
    let on_close = move |_| overlay.set(Overlay::None);
    let Some(view) = found else {
        return rsx! {
            Sheet { title: "Summary".to_owned(), on_close,
                p { class: "empty-note", "Nothing to show." }
            }
        };
    };
    // Only the open call is copied out, and only when its detail is shown.
    let open_call =
        detail().and_then(|id| view.tool_calls().iter().find(|call| call.id == id).cloned());
    rsx! {
        Sheet { title: "Summary".to_owned(), on_close,
            if let Some(call) = open_call {
                CallDetail { call, detail }
            } else {
                Timeline { app, stream, view, detail }
            }
        }
    }
}

/// One item in the Summary timeline: a separate thought card, or a tool call
/// named by its index in the turn's trace (its details are read on demand).
#[derive(Clone, PartialEq, Eq)]
enum TimelineEntry {
    Thought { key: String, text: String },
    Tool(usize),
}

/// Build chronological interleaved thought cards and tool calls. Thinking
/// steps are grouped by the tool they precede in one pass, so the build is
/// linear in steps plus calls; each group keeps its source order.
fn timeline_entries(view: &MessageView) -> Vec<TimelineEntry> {
    let mut entries = Vec::new();
    let calls = view.tool_calls();
    let total_tools = calls.len();
    let legacy_reasoning = if view.msg.thinking_steps.is_empty() {
        reasoning_text(&view.msg.thinking)
    } else {
        String::new()
    };
    let mut groups: HashMap<usize, Vec<&mesa_proto::ThinkingStep>> = HashMap::new();
    for step in &view.msg.thinking_steps {
        groups.entry(step.before_tool).or_default().push(step);
    }
    for idx in 0..=total_tools {
        if view.msg.thinking_steps.is_empty() {
            if idx == 0 && !legacy_reasoning.is_empty() {
                entries.push(TimelineEntry::Thought {
                    key: "thought-legacy-0".to_owned(),
                    text: legacy_reasoning.clone(),
                });
            }
        } else if let Some(steps) = groups.get(&idx) {
            for (t_idx, step) in steps.iter().enumerate() {
                let cleaned = reasoning_text(&step.text);
                if !cleaned.is_empty() {
                    entries.push(TimelineEntry::Thought {
                        key: format!("thought-{idx}-{t_idx}"),
                        text: cleaned,
                    });
                }
            }
        }
        if idx < total_tools {
            entries.push(TimelineEntry::Tool(idx));
        }
    }
    entries
}

/// Interleaved thinking steps and tool calls in chronological order, then
/// the live step when still streaming.
#[component]
fn Timeline(
    app: Signal<AppModel>,
    stream: Signal<ActiveStreamState>,
    view: Arc<MessageView>,
    mut detail: Signal<Option<String>>,
) -> Element {
    let streaming = view.msg.status == MessageStatus::Streaming;
    let entries = timeline_entries(&view);
    let has_entries = !entries.is_empty();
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
                    TimelineEntry::Tool(index) => {
                        // Borrowed from the shared trace: a row copies no
                        // arguments or results just to be listed.
                        let call = &view.tool_calls()[index];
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
                                span { class: "tl-node", Icon { name: step_icon(call), size: 16 } }
                                div { class: "tl-body",
                                    span { class: "tl-title", "{step_title(call)}" }
                                }
                                Icon { name: IconName::ChevronRight, size: 14 }
                            }
                        }
                    }
                }
            }
            if streaming {
                LiveActivityLine {
                    app,
                    stream,
                    message_id: view.msg.id.clone(),
                    thinking: view.msg.thinking.clone(),
                    calls: view.shared_calls(),
                    overlay: None,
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
    use mesa_proto::{ChatMessage, MessageRole, MessageStatus, ThinkingStep, ToolCallDelta};

    use super::{pretty_args, reasoning_text, timeline_entries, TimelineEntry};
    use crate::chat::StreamingDoc;
    use crate::model::MessageView;

    fn thought(before_tool: usize, text: &str) -> ThinkingStep {
        ThinkingStep {
            before_tool,
            text: text.to_owned(),
        }
    }

    fn row(calls: usize, steps: Vec<ThinkingStep>, thinking: &str) -> MessageView {
        let tool_trace = (0..calls)
            .map(|i| ToolCallDelta {
                id: format!("c{i}"),
                name: "read_file".to_owned(),
                arguments: "{}".to_owned(),
                result: Some("big result".to_owned()),
                failed: false,
            })
            .collect();
        MessageView {
            msg: ChatMessage {
                id: "a1".to_owned(),
                session_id: "s1".to_owned(),
                role: MessageRole::Assistant,
                content: "done".to_owned(),
                thinking: thinking.to_owned(),
                status: MessageStatus::Complete,
                error_text: None,
                input_tokens: None,
                output_tokens: None,
                created_at_ms: 1,
                attachment_names: Vec::new(),
                tool_trace,
                thinking_steps: steps,
                cached_input_tokens: 0,
                thinking_tokens: 0,
                vision_images: 0,
                usage_cost_micro_usd: 0,
                usage_billing: String::new(),
            },
            doc: StreamingDoc::default(),
            tool_capped: false,
            tool_marks: Vec::new(),
            live_trace: None,
        }
    }

    /// Test-only reference: the original per-index filter over the steps.
    fn reference_entries(view: &MessageView) -> Vec<String> {
        let total = view.tool_calls().len();
        let legacy = if view.msg.thinking_steps.is_empty() {
            reasoning_text(&view.msg.thinking)
        } else {
            String::new()
        };
        let mut out = Vec::new();
        for idx in 0..=total {
            if view.msg.thinking_steps.is_empty() {
                if idx == 0 && !legacy.is_empty() {
                    out.push(format!("T thought-legacy-0 {legacy}"));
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
                        out.push(format!("T thought-{idx}-{t_idx} {cleaned}"));
                    }
                }
            }
            if idx < total {
                out.push(format!("C {idx}"));
            }
        }
        out
    }

    fn describe(entries: &[TimelineEntry]) -> Vec<String> {
        entries
            .iter()
            .map(|entry| match entry {
                TimelineEntry::Thought { key, text } => format!("T {key} {text}"),
                TimelineEntry::Tool(index) => format!("C {index}"),
            })
            .collect()
    }

    #[test]
    fn timeline_matches_the_reference_at_every_size() {
        for tools in [0, 1, 100, 500] {
            let mut steps = Vec::new();
            for before in (0..=tools).step_by(3) {
                steps.push(thought(before, "plan"));
                if before % 2 == 0 {
                    // Blank after cleaning: never shown, still counted.
                    steps.push(thought(before, "   "));
                }
            }
            // Past the last tool: never rendered.
            steps.push(thought(tools + 4, "after everything"));
            for steps in [steps.clone(), steps.into_iter().rev().collect()] {
                let view = row(tools, steps, "");
                assert_eq!(
                    describe(&timeline_entries(&view)),
                    reference_entries(&view),
                    "{tools} tools"
                );
            }
        }
    }

    #[test]
    fn legacy_reasoning_leads_and_thinking_only_turns_have_no_calls() {
        let legacy = row(2, Vec::new(), "plan\n▸ Bash ls\nmore");
        assert_eq!(
            describe(&timeline_entries(&legacy)),
            reference_entries(&legacy)
        );
        let thinking_only = row(0, vec![thought(0, "just thinking")], "");
        assert_eq!(
            describe(&timeline_entries(&thinking_only)),
            vec!["T thought-0-0 just thinking".to_owned()]
        );
    }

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

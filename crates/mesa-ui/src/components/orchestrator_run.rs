//! Orchestrator runs rendered inline in the chat, like Single-mode turns.
//!
//! A run is the user's prompt bubble followed by one assistant card that
//! lists every pipeline step (Planner / Executor / Reviewer / Fixer or
//! parallel sections) with its live Markdown output. Running steps read
//! their tail from the stream signal (sections stream as ordinary
//! `StreamDelta`s keyed by section id); settled steps render their
//! persisted output. The Orchestrator sheet keeps the full controls.

use dioxus::prelude::*;
use mesa_proto::{
    ClientBody, SectionStatus, SectionSummary, SectionedRunStatus, SectionedRunSummary,
};

use crate::app_model::ActiveStreamState;
use crate::bridge;
use crate::chat::StreamingDoc;
use crate::components::message::render_tail;
use crate::components::overlay::Overlay;

/// Human label for a run status (`awaiting_approval` → `awaiting approval`).
fn run_status_label(status: SectionedRunStatus) -> String {
    status.as_str().replace('_', " ")
}

/// One Orchestrator run as a prompt bubble plus a step-by-step card.
#[component]
pub fn OrchestratorRunRow(
    run: SectionedRunSummary,
    stream: Signal<ActiveStreamState>,
    overlay: Signal<Overlay>,
) -> Element {
    let done = run
        .sections
        .iter()
        .filter(|row| row.status == SectionStatus::Completed)
        .count();
    let total = run.sections.len();
    let last = total.saturating_sub(1);
    let status = run_status_label(run.status);
    let dom_id = format!("run-{}", run.id);
    let merged = run.merged_output.clone();
    let waiting = total == 0 && run.status == SectionedRunStatus::Running;
    let steps: Vec<(String, bool, SectionSummary)> = run
        .sections
        .iter()
        .enumerate()
        .map(|(index, section)| (section.id.clone(), index == last, section.clone()))
        .collect();
    rsx! {
        div { id: "{dom_id}", class: "msg-row user",
            div { class: "msg-user-wrap",
                div { class: "msg-bubble-user", "{run.prompt}" }
            }
        }
        div { class: "msg-row assistant",
            div { class: "msg-assistant orch-run",
                div { class: "orch-head",
                    span { class: "orch-badge", "Orchestrator" }
                    span { class: "status-badge", "{status}" }
                    span { class: "menu-note", "{done}/{total} steps" }
                }
                div { class: "run-rail",
                    if waiting {
                        span { class: "caret" }
                    }
                    for (id, is_last, section) in steps {
                        OrchestratorStep { key: "{id}", section, stream, is_last }
                    }
                }
                if !merged.is_empty() {
                    div { class: "md orch-merged",
                        {markdown_view(settled_doc(&merged), false)}
                    }
                }
                RunActions { run_id: run.id.clone(), status: run.status, overlay }
            }
        }
    }
}

/// One pipeline step: status, title and model, then its Markdown output.
///
/// Running, failed and the latest step start expanded; earlier settled
/// steps collapse to their header so long runs stay readable.
#[component]
fn OrchestratorStep(
    section: SectionSummary,
    stream: Signal<ActiveStreamState>,
    is_last: bool,
) -> Element {
    let running = section.status == SectionStatus::Running;
    // Only running steps subscribe to the stream signal, so settled steps
    // never re-render per delta.
    let live = if running {
        stream
            .read()
            .by_id
            .get(&section.id)
            .map(|entry| entry.doc.clone())
    } else {
        None
    };
    let streaming = live.is_some();
    let doc = live.unwrap_or_else(|| settled_doc(&section.output));
    let empty = doc.completed.is_empty() && !streaming;
    let model = if section.model_id.is_empty() {
        section.provider_id.clone()
    } else {
        section.model_id.clone()
    };
    let open = running || is_last || section.status == SectionStatus::Failed;
    let step_class = if running {
        "run-step run-step-active"
    } else if section.status == SectionStatus::Failed {
        "run-step run-row-special"
    } else {
        "run-step"
    };
    rsx! {
        details { class: "{step_class} orch-step", open,
            summary {
                span { class: "status-badge", "{section.status.as_str()}" }
                span { class: "run-step-title", "{section.title}" }
                if !model.is_empty() {
                    span { class: "run-step-sub", "{model}" }
                }
            }
            if !section.error.is_empty() {
                div { class: "notice err", "{section.error}" }
            }
            div { class: "md run-body",
                {markdown_view(doc, streaming)}
                if running && empty {
                    span { class: "caret" }
                }
            }
        }
    }
}

/// Approve / Cancel / Details controls under a run.
#[component]
fn RunActions(run_id: String, status: SectionedRunStatus, mut overlay: Signal<Overlay>) -> Element {
    let awaiting = status == SectionedRunStatus::AwaitingApproval;
    let cancellable = matches!(
        status,
        SectionedRunStatus::Running | SectionedRunStatus::AwaitingApproval
    );
    let approve_id = run_id.clone();
    rsx! {
        div { class: "msg-meta",
            if awaiting {
                button {
                    class: "btn primary",
                    r#type: "button",
                    onclick: move |_| bridge::send_body(ClientBody::ApproveSectionedRun {
                        run_id: approve_id.clone(),
                    }),
                    "Approve & Run"
                }
            }
            if cancellable {
                button {
                    class: "btn ghost",
                    r#type: "button",
                    onclick: move |_| bridge::send_body(ClientBody::CancelSectionedRun {
                        run_id: run_id.clone(),
                    }),
                    "Cancel"
                }
            }
            button {
                class: "btn ghost",
                r#type: "button",
                onclick: move |_| overlay.set(Overlay::Sections),
                "Details"
            }
        }
    }
}

/// A fully rendered document for settled text.
fn settled_doc(text: &str) -> StreamingDoc {
    let mut doc = StreamingDoc::default();
    doc.push(text);
    doc.finish();
    doc
}

/// Completed Markdown blocks plus, while streaming, the live tail.
fn markdown_view(doc: StreamingDoc, streaming: bool) -> Element {
    let tail = streaming.then(|| doc.tail_view());
    rsx! {
        for block in doc.completed {
            div { key: "{block.id}", dangerous_inner_html: "{block.html}" }
        }
        if let Some(tail) = tail {
            {render_tail(tail)}
        }
    }
}

#[cfg(test)]
mod tests {
    use mesa_proto::SectionedRunStatus;

    use super::run_status_label;

    #[test]
    fn run_status_label_is_human_readable() {
        assert_eq!(
            run_status_label(SectionedRunStatus::AwaitingApproval),
            "awaiting approval"
        );
        assert_eq!(run_status_label(SectionedRunStatus::Running), "running");
    }
}

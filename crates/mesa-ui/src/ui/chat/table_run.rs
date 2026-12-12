//! Table runs rendered inline in the chat, like Orchestrator runs.
//!
//! A run is the prompt bubble followed by one assistant card: a header
//! with the run status, one collapsible card per seat (streaming live
//! while it answers) and, once the Chair rules, the synthesis with its
//! two one-tap hand-offs.

use dioxus::prelude::*;
use mesa_proto::{
    ClientBody, TableHandoff, TableHandoffTarget, TableRunStatus, TableRunSummary,
    TableSeatSummary,
};

use crate::bridge;
use crate::model::AppModel;
use crate::ui::kit::icons::{Icon, IconName};

/// Human label for a run status (`cross_critique` → `cross critique`).
fn status_label(status: TableRunStatus) -> String {
    status.as_str().replace('_', " ")
}

/// Whether the run is still producing text.
fn is_live(status: TableRunStatus) -> bool {
    matches!(
        status,
        TableRunStatus::Running | TableRunStatus::CrossCritique | TableRunStatus::Synthesizing
    )
}

/// One Table run as a prompt bubble plus a seats-and-synthesis card.
#[component]
pub fn TableRunRow(app: Signal<AppModel>, run: TableRunSummary) -> Element {
    let live = is_live(run.status);
    let status = status_label(run.status);
    let run_id = run.id.clone();
    let chair_live = app.read().table_chair_live(&run.id);
    let show_synthesis = run.status == TableRunStatus::Synthesizing || !run.synthesis.is_empty();
    let dom_id = format!("table-{}", run.id);
    let seats: Vec<(String, TableSeatSummary)> = run
        .seats
        .iter()
        .map(|seat| (seat.id.clone(), seat.clone()))
        .collect();
    rsx! {
        div { id: "{dom_id}", class: "msg-row user",
            div { class: "msg-user",
                div { class: "msg-user-bubble", "{run.prompt}" }
            }
        }
        div { class: "msg-row assistant",
            div { class: "msg-assistant orch-run",
                div { class: "step-line orch-head static",
                    span { class: "step-glyph", Icon { name: IconName::Table, size: 16 } }
                    span { class: "step-text", "Table · {status}" }
                }
                for (id, seat) in seats {
                    SeatCard { key: "{id}", app, run_id: run.id.clone(), seat }
                }
                if show_synthesis {
                    SynthesisCard { app, run: run.clone(), chair_live }
                }
                if live {
                    div { class: "msg-meta",
                        button {
                            class: "pill-btn ghost",
                            r#type: "button",
                            onclick: move |_| bridge::send_body(ClientBody::CancelTableRun {
                                run_id: run_id.clone(),
                            }),
                            "Cancel"
                        }
                    }
                }
            }
        }
    }
}

/// One seat's card for its latest round, streaming live while it answers.
#[component]
fn SeatCard(app: Signal<AppModel>, run_id: String, seat: TableSeatSummary) -> Element {
    let live = app.read().table_live_text(&run_id, &seat.id, seat.round);
    let content = if live.is_empty() {
        seat.content.clone()
    } else {
        live
    };
    let open = !seat.error.is_empty() || seat.status.as_str() == "running";
    rsx! {
        details { class: "orch-step", open,
            summary {
                span { class: "orch-state {seat.status.as_str()}" }
                span { class: "section-title", "{seat.label}" }
                span { class: "menu-note", "{seat.model_id}, round {seat.round}" }
            }
            if !seat.error.is_empty() {
                div { class: "notice err", "{seat.error}" }
            }
            if content.is_empty() {
                p { class: "menu-note", "Waiting…" }
            } else {
                div { class: "table-content", "{content}" }
            }
        }
    }
}

/// Chair synthesis with the one-tap hand-offs to Chat and Orchestrator.
#[component]
fn SynthesisCard(app: Signal<AppModel>, run: TableRunSummary, chair_live: String) -> Element {
    let content = if chair_live.is_empty() {
        run.synthesis.clone()
    } else {
        chair_live
    };
    let ready = !run.synthesis.is_empty();
    let run_for_chat = run.id.clone();
    let run_for_orch = run.id.clone();
    rsx! {
        div { class: "table-synthesis-card",
            div { class: "section-title", "Chair · {run.chair.model_id}" }
            if content.is_empty() {
                p { class: "menu-note", "Chair is writing the recommendation…" }
            } else {
                div { class: "table-content", "{content}" }
            }
            div { class: "msg-meta",
                button {
                    class: "pill-btn primary",
                    r#type: "button",
                    disabled: !ready,
                    onclick: move |_| send_handoff(&run_for_chat, TableHandoffTarget::Chat, app),
                    "Send to chat"
                }
                button {
                    class: "pill-btn ghost",
                    r#type: "button",
                    disabled: !ready,
                    onclick: move |_| {
                        send_handoff(&run_for_orch, TableHandoffTarget::Orchestrator, app)
                    },
                    "Build with Orchestrator"
                }
            }
        }
    }
}

/// Dispatch one synthesis hand-off; Orchestrator also flips the run mode so
/// the chat shows the run the daemon starts from the synthesis.
fn send_handoff(run_id: &str, target: TableHandoffTarget, mut app: Signal<AppModel>) {
    if target == TableHandoffTarget::Orchestrator {
        let mut state = app.write();
        state.table_mode = false;
        state.sectioned_settings.enabled = true;
        let settings = state.sectioned_settings.clone().normalized();
        drop(state);
        bridge::send_body(ClientBody::SetSectionedSettings { settings });
    }
    bridge::send_body(ClientBody::TableHandoff(TableHandoff {
        run_id: run_id.to_owned(),
        target,
    }));
}

#[cfg(test)]
mod tests {
    use mesa_proto::TableRunStatus;

    use super::{is_live, status_label};

    #[test]
    fn status_label_is_human_readable() {
        assert_eq!(
            status_label(TableRunStatus::CrossCritique),
            "cross critique"
        );
    }

    #[test]
    fn only_working_statuses_are_live() {
        assert!(is_live(TableRunStatus::Running));
        assert!(is_live(TableRunStatus::Synthesizing));
        assert!(!is_live(TableRunStatus::Completed));
        assert!(!is_live(TableRunStatus::Cancelled));
    }
}

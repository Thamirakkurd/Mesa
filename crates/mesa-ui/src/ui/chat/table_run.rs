//! Table runs rendered inline in the chat, like Orchestrator runs.
//!
//! A run is the prompt bubble followed by one assistant card: a header
//! with the run status, one collapsible card per seat (streaming live
//! while it answers) and, once the Chair rules, the synthesis with its
//! two one-tap hand-offs.

use dioxus::prelude::*;
use mesa_proto::{
    non_blank, visible_run_text, ClientBody, TableHandoff, TableHandoffTarget, TableRunStatus,
    TableRunSummary, TableSeatSummary,
};

use crate::bridge;
use crate::model::{ActiveStreamState, AppModel};
use crate::ui::chat::copy::{CopyButton, CopySource, SelectTextButton};
use crate::ui::chat::orchestrator_run::{MarkdownText, PromptCopy};
use crate::ui::kit::icons::{Icon, IconName};
use crate::ui::kit::pattern::Pattern;

/// Human label for a run status (`cross_critique` → `cross critique`).
fn status_label(status: TableRunStatus) -> String {
    status.as_str().replace('_', " ")
}

/// Card colour for a seat: sage, clay, sand, then repeating.
fn seat_tone(index: usize) -> &'static str {
    ["seat-sage", "seat-clay", "seat-sand"][index % 3]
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
pub fn TableRunRow(
    app: Signal<AppModel>,
    run: TableRunSummary,
    stream: Signal<ActiveStreamState>,
) -> Element {
    let live = is_live(run.status);
    let status = status_label(run.status);
    let run_id = run.id.clone();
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
                PromptCopy { app, stream, prompt: run.prompt.clone() }
            }
        }
        div { class: "msg-row assistant",
            div { class: "msg-assistant orch-run",
                div { class: "run-head-card",
                    div { class: "card-band",
                        Pattern { seed: run.id.clone() }
                    }
                    div { class: "run-head-row",
                        span { class: "run-head-title",
                            Icon { name: IconName::Table, size: 18 }
                            "Table"
                        }
                        span { class: "tag", "{status}" }
                    }
                }
                for (index, (id, seat)) in seats.into_iter().enumerate() {
                    SeatCard { key: "{id}", app, stream, run_id: run.id.clone(), seat, index }
                }
                if show_synthesis {
                    SynthesisCard { app, stream, run: run.clone(), live }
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
fn SeatCard(
    app: Signal<AppModel>,
    stream: Signal<ActiveStreamState>,
    run_id: String,
    seat: TableSeatSummary,
    index: usize,
) -> Element {
    let tone = seat_tone(index);
    let running = seat.status.as_str() == "running";
    // Only a seat that is still answering subscribes to the stream signal.
    let live = if running {
        stream.read().table_live_text(&run_id, &seat.id, seat.round)
    } else {
        String::new()
    };
    let content = if live.is_empty() {
        seat.content.clone()
    } else {
        live
    };
    // A seat's answer is copyable once it has stopped answering, with any
    // persisted legacy tool lines stripped identically to rendering.
    let answer = seat_visible_answer(running, &content);
    // Local open state, seeded once: deltas never snap the user's choice.
    let mut open = use_signal(|| !seat.error.is_empty() || running);
    rsx! {
        details {
            class: "seat-card {tone}",
            style: "--i: {index}",
            open: open(),
            summary {
                onclick: move |event| {
                    event.prevent_default();
                    open.set(!open());
                },
                span { class: "tag", "{seat.label}" }
                span { class: "tag quiet", "round {seat.round}" }
                span { class: "seat-model", "{seat.model_id}" }
            }
            if !seat.error.is_empty() {
                div { class: "notice err", "{seat.error}" }
            }
            if content.is_empty() {
                p { class: "menu-note", "Waiting…" }
            } else {
                div { class: "table-content md",
                    MarkdownText { content }
                }
            }
            if let Some(answer) = answer {
                div { class: "msg-actions",
                    CopyButton {
                        app,
                        stream,
                        source: CopySource::Text(answer.clone()),
                        label: "Copy answer".to_owned(),
                        what: "answer".to_owned(),
                        pill: true,
                    }
                    SelectTextButton {
                        app,
                        stream,
                        source: CopySource::Text(answer),
                        what: "answer".to_owned(),
                    }
                }
            }
        }
    }
}

/// Chair synthesis with the one-tap hand-offs to Chat and Orchestrator.
#[component]
fn SynthesisCard(
    app: Signal<AppModel>,
    stream: Signal<ActiveStreamState>,
    run: TableRunSummary,
    live: bool,
) -> Element {
    // Only a live run subscribes to the stream signal for the Chair's text.
    let chair_live = if live {
        stream.read().table_chair_live(&run.id)
    } else {
        String::new()
    };
    let content = if chair_live.is_empty() {
        run.synthesis.clone()
    } else {
        chair_live
    };
    let ready = !run.synthesis.is_empty();
    let copy_synthesis = synthesis_visible_text(live, &run.synthesis);
    let run_for_chat = run.id.clone();
    let run_for_orch = run.id.clone();
    rsx! {
        div { class: "table-synthesis-card",
            div { class: "section-title", "Chair · {run.chair.model_id}" }
            if content.is_empty() {
                p { class: "menu-note", "Chair is writing the recommendation…" }
            } else {
                div { class: "table-content md",
                    MarkdownText { content }
                }
            }
            if let Some(copy_text) = copy_synthesis {
                div { class: "msg-actions",
                    CopyButton {
                        app,
                        stream,
                        source: CopySource::Text(copy_text.clone()),
                        label: "Copy synthesis".to_owned(),
                        what: "synthesis".to_owned(),
                        pill: true,
                    }
                    SelectTextButton {
                        app,
                        stream,
                        source: CopySource::Text(copy_text),
                        what: "synthesis".to_owned(),
                    }
                }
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

fn seat_visible_answer(running: bool, content: &str) -> Option<String> {
    if running {
        return None;
    }
    non_blank(&visible_run_text(content))
}

fn synthesis_visible_text(live: bool, synthesis: &str) -> Option<String> {
    if live {
        return None;
    }
    non_blank(&visible_run_text(synthesis))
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

    use super::{is_live, seat_tone, seat_visible_answer, status_label, synthesis_visible_text};
    use crate::model::AppModel;
    use crate::ui::chat::copy::{resolve_copy, CopySource};
    use crate::ui::chat::orchestrator_run::settled_doc;

    #[test]
    fn seat_colours_repeat_after_three() {
        assert_eq!(seat_tone(0), "seat-sage");
        assert_eq!(seat_tone(1), "seat-clay");
        assert_eq!(seat_tone(2), "seat-sand");
        assert_eq!(seat_tone(3), "seat-sage");
    }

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

    #[test]
    fn legacy_table_seat_and_synthesis_strip_hidden_tool_args() {
        let hidden = "SYNTHETIC_TABLE_ARG_842";
        let raw_seat = format!("Seat opinion.\n▸ read_file {{\"path\":\"{hidden}\"}} → secret");
        let answer = seat_visible_answer(false, &raw_seat).expect("visible answer");
        assert!(!answer.contains(hidden), "{answer}");
        assert_eq!(answer, "Seat opinion.");

        let doc = settled_doc(&raw_seat);
        let html: String = doc.completed.iter().map(|b| b.html.as_str()).collect();
        assert!(!html.contains(hidden), "{html}");

        let copied =
            resolve_copy(&AppModel::default(), None, &CopySource::Text(answer)).unwrap_or_default();
        assert!(!copied.contains(hidden), "{copied}");

        let raw_synth = format!(
            "Chair synthesis.\n▸ Bash {{\"cmd\":\"{hidden}\"}} → ok\n```sh\n▸ kept code\n```"
        );
        let synth = synthesis_visible_text(false, &raw_synth).expect("visible synthesis");
        assert!(!synth.contains(hidden), "{synth}");
        assert!(synth.contains("▸ kept code"), "{synth}");
    }
}

//! One chat turn: plain user text, or streaming Markdown assistant text.
//!
//! Completed Markdown blocks are rendered to HTML once. A streaming turn's
//! tail and open fence are re-rendered each tick without touching settled
//! HTML, which keeps the 30 Hz coalescing loop cheap.

use dioxus::prelude::*;
use mesa_proto::{
    auth_required_harness, ClientBody, HarnessOp, MessageRole, MessageStatus,
    TurnCheckpointSummary, AUTH_REQUIRED_PREFIX,
};

use crate::app_model::{AppModel, MessageView};
use crate::bridge;
use crate::chat::TailView;
use crate::components::overlay::Overlay;

/// Checkpoint pill file count with correct singular/plural (`1 file`).
pub fn files_label(n: u32) -> String {
    if n == 1 {
        "1 file".to_owned()
    } else {
        format!("{n} files")
    }
}

/// Bounded data for the inline checkpoint pill; ids are pre-cloned so each
/// event closure owns its own value.
struct PillData {
    files: u32,
    insertions: u32,
    deletions: u32,
    reverted: bool,
    diff_id: String,
    revert_id: String,
}

/// A single message row, keyed by its persisted id so a turn keeps its
/// identity across snapshots, deltas and renderer reattach.
#[component]
pub fn MessageRow(
    mut app: Signal<AppModel>,
    view: MessageView,
    mut overlay: Signal<Overlay>,
    checkpoint: Option<TurnCheckpointSummary>,
    is_last: bool,
) -> Element {
    let mut confirming = use_signal(|| false);
    let key = view.msg.id.clone();
    let is_user = view.msg.role == MessageRole::User;
    let class = if is_user {
        "msg-row user"
    } else {
        "msg-row assistant"
    };
    let inner = if is_user {
        let names = view.msg.attachment_names.clone();
        rsx! {
            div { class: "msg-user",
                if !names.is_empty() {
                    div { class: "msg-attachments",
                        for name in names {
                            span { class: "attachment-chip inert", "📎 {name}" }
                        }
                    }
                }
                "{view.msg.content}"
            }
        }
    } else {
        assistant_content(&view, overlay, is_last)
    };
    let pill = checkpoint
        .filter(|row| row.files_changed > 0)
        .map(|row| PillData {
            files: row.files_changed,
            insertions: row.insertions,
            deletions: row.deletions,
            reverted: row.reverted,
            diff_id: row.message_id.clone(),
            revert_id: row.message_id,
        });
    rsx! {
        div { key: "{key}", class: "{class}",
            {inner}
            if let Some(pill) = pill {
                div { class: "checkpoint-pill",
                    span { "{files_label(pill.files)} · +{pill.insertions} / -{pill.deletions}" }
                    button {
                        class: "btn ghost",
                        r#type: "button",
                        onclick: move |_| {
                            // Drop the previous turn's diff before requesting the
                            // new one so the sheet can never show stale hunks.
                            app.write().turn_diff = None;
                            bridge::send_body(ClientBody::LoadTurnDiff {
                                message_id: pill.diff_id.clone(),
                            });
                            overlay.set(Overlay::Diff);
                        },
                        "Diff"
                    }
                    if pill.reverted {
                        span { class: "status-badge", "Reverted" }
                    } else if confirming() {
                        button {
                            class: "btn danger",
                            r#type: "button",
                            onclick: move |_| {
                                confirming.set(false);
                                bridge::send_body(ClientBody::RevertTurnCheckpoint {
                                    message_id: pill.revert_id.clone(),
                                });
                            },
                            "Confirm revert"
                        }
                        button {
                            class: "btn ghost",
                            r#type: "button",
                            onclick: move |_| confirming.set(false),
                            "Cancel"
                        }
                    } else {
                        button {
                            class: "btn ghost",
                            r#type: "button",
                            onclick: move |_| confirming.set(true),
                            "Revert"
                        }
                    }
                }
            }
        }
    }
}

fn assistant_content(view: &MessageView, mut overlay: Signal<Overlay>, is_last: bool) -> Element {
    let msg = &view.msg;
    let streaming = msg.status == MessageStatus::Streaming;
    let empty = msg.content.is_empty();
    // Blank lines and legacy `▸ system_message` markers are not reasoning, so
    // an assistant turn with no real thinking hides the header entirely.
    let thinking_text = mesa_proto::clean_thinking_text(&msg.thinking);
    let thinking = !thinking_text.is_empty();
    let tail = streaming.then(|| view.doc.tail_view());
    let stopped = msg.status == MessageStatus::Cancelled;
    let error = msg.error_text.clone();
    let auth = error.as_deref().and_then(auth_required_harness);
    let shown = error.as_deref().map(|text| {
        text.strip_prefix(AUTH_REQUIRED_PREFIX)
            .unwrap_or(text)
            .trim()
            .to_owned()
    });
    let id = msg.id.clone();
    let continue_session = msg.session_id.clone();
    let show_continue = view.tool_capped && is_last && !streaming;
    rsx! {
        div { class: "msg-assistant",
            if thinking {
                details { class: "thinking",
                    summary {
                        if streaming && empty { "Thinking…" } else { "Thinking" }
                    }
                    div { class: "thinking-body", "{thinking_text}" }
                }
            }
            div { class: "md",
                for (index, block) in view.doc.completed.iter().enumerate() {
                    div {
                        key: "{id}-b{index}",
                        dangerous_inner_html: "{block.html}",
                    }
                }
                if let Some(tail) = tail {
                    {render_tail(tail)}
                }
                if streaming && empty {
                    span { class: "caret" }
                }
            }
            if show_continue {
                div { class: "msg-meta",
                    button {
                        class: "btn ghost",
                        r#type: "button",
                        onclick: move |_| {
                            bridge::send_body(ClientBody::ContinueTurn {
                                session_id: continue_session.clone(),
                            });
                        },
                        "Continue"
                    }
                }
            }
            if stopped {
                div { class: "msg-meta", "Stopped" }
            }
            if let Some(text) = shown {
                div { class: "msg-error-banner",
                    span { "⚠ {text}" }
                    if let Some(harness) = auth {
                        button {
                            class: "btn primary",
                            r#type: "button",
                            onclick: move |_| {
                                bridge::send_body(ClientBody::HarnessCommand {
                                    harness,
                                    op: HarnessOp::StartLogin,
                                });
                                overlay.set(Overlay::Settings);
                            },
                            "Re-authenticate"
                        }
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::files_label;

    #[test]
    fn files_label_is_singular_only_for_one() {
        assert_eq!(files_label(1), "1 file");
        assert_eq!(files_label(0), "0 files");
        assert_eq!(files_label(2), "2 files");
        assert_eq!(files_label(74), "74 files");
    }
}

/// Render the live tail: escaped prose plus a fenced block with a copy button.
fn render_tail(tail: TailView) -> Element {
    let TailView {
        prose_html,
        open_fence,
    } = tail;
    rsx! {
        if !prose_html.is_empty() {
            div { dangerous_inner_html: "{prose_html}" }
        }
        if let Some((language, code)) = open_fence {
            div { class: "code-block",
                div { class: "code-head",
                    span { class: "code-lang", "{language}" }
                    button { class: "code-copy", r#type: "button", "Copy" }
                }
                pre { code { "{code}" } }
            }
        }
    }
}

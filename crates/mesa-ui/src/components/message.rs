//! One chat turn: a right-aligned user bubble, or full-width assistant
//! prose with a collapsed activity line above it.
//!
//! Completed Markdown blocks render to HTML once. Tool activity no
//! longer spams inline pills: [`crate::chat::timeline`] folds trace,
//! harness lines and thinking into ordered steps behind the activity
//! line, opening [`crate::components::summary_sheet::SummarySheet`].

use dioxus::prelude::*;
use mesa_proto::{
    auth_required_harness, ClientBody, HarnessOp, MessageRole, MessageStatus,
    TurnCheckpointSummary, AUTH_REQUIRED_PREFIX,
};

use crate::app_model::{ActiveStreamState, AppModel, MessageView};
use crate::bridge;
use crate::chat::timeline::build_timeline;
use crate::chat::Block;
use crate::components::overlay::Overlay;
use crate::components::summary_sheet::SummarySheet;

/// Checkpoint file count with correct singular/plural (`1 file`).
pub fn files_label(n: u32) -> String {
    if n == 1 {
        "1 file".to_owned()
    } else {
        format!("{n} files")
    }
}

/// Bounded data for the checkpoint bar; ids are pre-cloned so each event
/// closure owns its own value.
#[derive(Debug, Clone, PartialEq, Eq)]
struct PillData {
    files: u32,
    insertions: u32,
    deletions: u32,
    reverted: bool,
    diff_id: String,
    revert_id: String,
}

/// Owned ids/text for the per-message action closures.
#[derive(Debug, Clone, PartialEq, Eq)]
struct MenuData {
    content: String,
    message_id: String,
    session_id: String,
}

/// A single message row, keyed by its persisted id. The DOM id
/// (`msg-<id>`) is the search-jump scroll target.
#[component]
pub fn MessageRow(
    mut app: Signal<AppModel>,
    stream: Signal<ActiveStreamState>,
    view: MessageView,
    mut overlay: Signal<Overlay>,
    checkpoint: Option<TurnCheckpointSummary>,
    is_last: bool,
) -> Element {
    let mut summary_open = use_signal(|| false);
    let view = live_view(view, stream);
    let key = view.msg.id.clone();
    let is_user = view.msg.role == MessageRole::User;
    let timeline = build_timeline(&view);
    let show_activity = !is_user && !timeline.is_empty();
    let names = view.msg.attachment_names.clone();
    let prev_user = prev_user_text(&app.read(), &view.msg.id);
    let class = if is_user {
        "msg-row user"
    } else {
        "msg-row assistant"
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
    let menu = MenuData {
        content: view.msg.content.clone(),
        message_id: view.msg.id.clone(),
        session_id: view.msg.session_id.clone(),
    };
    let footer = if app.read().usage_footer_enabled && !is_user {
        crate::app_model::usage_footer_text(&view.msg)
    } else {
        None
    };
    let streaming = view.msg.status == MessageStatus::Streaming;
    let finished = !is_user && !view.msg.content.is_empty() && !streaming;
    let dom_id = format!("msg-{key}");
    rsx! {
        div { key: "{key}", id: "{dom_id}", class: "{class}",
            if is_user {
                UserBubble { names, content: view.msg.content.clone() }
            } else {
                if show_activity {
                    ActivityLine {
                        timeline: timeline.clone(),
                        on_tap: move |_| summary_open.set(true),
                    }
                }
                AssistantBody { view: view.clone(), overlay, is_last }
                if finished {
                    ActionRow { app, menu: menu.clone(), prev_user }
                }
            }
            if let Some(text) = footer {
                div { class: "msg-usage", "{text}" }
            }
            if let Some(pill) = pill {
                CheckpointBar { app, overlay, pill }
            }
            if summary_open() {
                SummarySheet {
                    timeline,
                    on_close: move |_| summary_open.set(false),
                }
            }
        }
    }
}

/// The previous user turn's text, for Retry-by-resend. Bounded to the
/// composer limits by the caller only when actually tapped.
fn prev_user_text(app: &AppModel, assistant_id: &str) -> Option<String> {
    let pos = app.messages.iter().position(|v| v.msg.id == assistant_id)?;
    app.messages[..pos]
        .iter()
        .rev()
        .find(|v| v.msg.role == MessageRole::User)
        .map(|v| v.msg.content.clone())
        .filter(|text| !text.trim().is_empty())
}

/// A streaming row renders its live tail from the stream signal; this
/// conditional read is the only subscription, so settled rows never
/// re-render per delta.
fn live_view(mut view: MessageView, stream: Signal<ActiveStreamState>) -> MessageView {
    if view.msg.status == MessageStatus::Streaming {
        if let Some(entry) = stream.read().by_id.get(&view.msg.id) {
            view.msg.content.clone_from(&entry.content);
            view.msg.thinking.clone_from(&entry.thinking);
            view.msg.tool_trace.clone_from(&entry.tool_trace);
            view.doc = entry.doc.clone();
            view.tool_marks.clone_from(&entry.tool_marks);
        }
    }
    view
}

/// Right-aligned user bubble with image attachments above it. Names are
/// display labels only (no bytes cross the wire); image-like names get
/// a tappable deck tile that opens the lightbox.
#[component]
fn UserBubble(names: Vec<String>, content: String) -> Element {
    let mut lightbox = use_signal(|| None::<String>);
    let has_text = !content.trim().is_empty();
    rsx! {
        div { class: "msg-user-wrap",
            if !names.is_empty() {
                AttachmentDeck { names: names.clone(), lightbox }
            }
            if has_text {
                div { class: "msg-bubble-user", "{content}" }
            } else if names.is_empty() {
                div { class: "msg-bubble-user", "" }
            }
            if let Some(name) = lightbox() {
                div {
                    class: "msg-lightbox",
                    onclick: move |_| lightbox.set(None),
                    div { class: "msg-lightbox-card",
                        div { class: "msg-lightbox-name", "{name}" }
                        div { class: "msg-lightbox-caption", "Attachment preview" }
                    }
                }
            }
        }
    }
}

/// Stacked-deck of attachment tiles: 2+ images tilt subtly; tapping
/// opens the lightbox. Non-image files stay as quiet chips.
#[component]
fn AttachmentDeck(names: Vec<String>, mut lightbox: Signal<Option<String>>) -> Element {
    let stacked = names.len() >= 2;
    rsx! {
        div { class: if stacked { "attach-deck stacked" } else { "attach-deck" },
            for (index, name) in names.iter().enumerate() {
                button {
                    key: "{index}",
                    class: "attach-tile",
                    r#type: "button",
                    onclick: {
                        let name = name.clone();
                        move |_| lightbox.set(Some(name.clone()))
                    },
                    span { class: "attach-tile-label", "{name}" }
                }
            }
        }
    }
}

/// Collapsed activity line above the reply: sage wave while live, a
/// static summary once settled, cross-fading live label, `›` chevron.
#[component]
fn ActivityLine(
    timeline: crate::chat::timeline::Timeline,
    on_tap: EventHandler<()>,
) -> Element {
    let label = timeline.live_label().map(str::to_owned);
    let summary = timeline.collapsed_label();
    let clock = timeline.clock.clone();
    rsx! {
        button {
            class: "activity-line",
            r#type: "button",
            "aria-label": "Activity summary",
            onclick: move |_| on_tap.call(()),
            span { class: "activity-dots",
                span { class: "activity-dot", "" }
                span { class: "activity-dot", "" }
                span { class: "activity-dot", "" }
            }
            span { class: "activity-label",
                if let Some(text) = label {
                    span { class: "activity-live", "{text}" }
                } else {
                    span { "{summary}" }
                }
                if !clock.is_empty() {
                    span { class: "activity-clock", " · {clock}" }
                }
            }
            span { class: "activity-chevron", "›" }
        }
    }
}

/// Full-width assistant prose on the canvas: no card, no pill spam.
/// Thinking lives in the timeline; only settled blocks, the live tail,
/// Continue/Stopped/error affordances and rich cards render here.
#[component]
fn AssistantBody(
    view: MessageView,
    mut overlay: Signal<Overlay>,
    is_last: bool,
) -> Element {
    let msg = &view.msg;
    let streaming = msg.status == MessageStatus::Streaming;
    let error = msg.error_text.clone();
    let auth = error.as_deref().and_then(auth_required_harness);
    let shown = error.as_deref().map(|text| {
        text.strip_prefix(AUTH_REQUIRED_PREFIX)
            .unwrap_or(text)
            .trim()
            .to_owned()
    });
    let continue_session = msg.session_id.clone();
    let show_continue = show_continue_chip(view.tool_capped, is_last, msg.status);
    let pilot_images: Vec<String> = view
        .msg
        .tool_trace
        .iter()
        .filter(|call| crate::chat::timeline::is_visual_tool(&call.name))
        .flat_map(|call| {
            crate::chat::timeline::image_refs(call.result.as_deref().unwrap_or(""))
        })
        .collect::<Vec<_>>();
    let preview_host = preview_host_for(&view.msg.content);
    rsx! {
        div { class: "msg-assistant",
            if !pilot_images.is_empty() {
                PilotCard { images: pilot_images }
            }
            if let Some(host) = preview_host {
                PreviewCard { host, overlay }
            }
            div { class: "md",
                for block in &view.doc.completed {
                    CompletedBlock { key: "{block.id}", block: block.clone() }
                }
                if streaming {
                    {render_tail(view.doc.tail_view())}
                }
                if streaming && msg.content.is_empty() {
                    span { class: "caret" }
                }
            }
            if show_continue {
                div { class: "msg-meta",
                    button {
                        class: "btn ghost msg-continue",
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
            if msg.status == MessageStatus::Cancelled {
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

/// Whether the one-tap Continue button shows under this turn: the last
/// turn, finished, and paused/stopped/errored so it resumes in place.
fn show_continue_chip(tool_capped: bool, is_last: bool, status: MessageStatus) -> bool {
    is_last
        && status != MessageStatus::Streaming
        && (tool_capped || status == MessageStatus::Cancelled || status == MessageStatus::Error)
}

/// Host for a local preview link in the reply, if any (`localhost:NNNN`
/// / `127.0.0.1:NNNN`), for the preview card.
fn preview_host_for(content: &str) -> Option<String> {
    let is_break = |c: char| {
        c.is_whitespace() || c == '"' || c == '\'' || c == '(' || c == ')' || c == ',' || c == '`'
    };
    let prefixes = [
        "http://localhost:",
        "https://localhost:",
        "http://127.0.0.1:",
        "https://127.0.0.1:",
    ];
    for token in content.split(is_break) {
        for prefix in prefixes {
            if let Some(rest) = token.strip_prefix(prefix) {
                let port: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
                if !port.is_empty() {
                    return Some(format!("localhost:{port}"));
                }
            }
        }
    }
    None
}

/// One settled Markdown block (tool pills are gone; cards render below).
#[component]
fn CompletedBlock(block: Block) -> Element {
    rsx! {
        div { dangerous_inner_html: "{block.html}" }
    }
}

/// Inline mesa-pilot visuals: a single screenshot, else a 2×2 burst
/// filmstrip. Tapping a frame opens the summary inspector via the
/// activity line, so frames themselves need no handler.
#[component]
fn PilotCard(images: Vec<String>) -> Element {
    if images.len() >= 2 {
        rsx! {
            div { class: "pilot-card",
                div { class: "pilot-filmstrip",
                    for src in &images {
                        img { class: "pilot-frame", src: "{src}", alt: "Pilot capture" }
                    }
                }
            }
        }
    } else {
        rsx! {
            div { class: "pilot-card",
                img { class: "pilot-single", src: "{images[0]}", alt: "Pilot screenshot" }
            }
        }
    }
}

/// Local preview server card with an Open Preview action.
#[component]
fn PreviewCard(host: String, mut overlay: Signal<Overlay>) -> Element {
    rsx! {
        div { class: "preview-card",
            span { class: "preview-host", "{host}" }
            button {
                class: "btn ghost preview-open",
                r#type: "button",
                onclick: move |_| overlay.set(Overlay::Preview),
                "Open Preview"
            }
        }
    }
}

/// Compact action row under finished replies: Copy, Fork, Retry, `⋯`.
#[component]
fn ActionRow(mut app: Signal<AppModel>, menu: MenuData, prev_user: Option<String>) -> Element {
    let mut overflow = use_signal(|| false);
    let session_id = menu.session_id.clone();
    rsx! {
        div { class: "msg-actions-row",
            button {
                class: "msg-action",
                r#type: "button",
                "aria-label": "Copy reply",
                onclick: {
                    let text = menu.content.clone();
                    move |_| bridge::copy_text(&text)
                },
                "Copy"
            }
            button {
                class: "msg-action",
                r#type: "button",
                "aria-label": "Fork from here",
                onclick: {
                    let message_id = menu.message_id.clone();
                    move |_| bridge::send_body(ClientBody::ForkSession {
                        message_id: message_id.clone(),
                    })
                },
                "Fork"
            }
            if let Some(text) = prev_user {
                button {
                    class: "msg-action",
                    r#type: "button",
                    "aria-label": "Retry last turn",
                    onclick: move |_| retry_last(&mut app, &text),
                    "Retry"
                }
            }
            button {
                class: "msg-action msg-action-overflow",
                r#type: "button",
                "aria-label": "More actions",
                onclick: move |_| overflow.set(true),
                "⋯"
            }
            if overflow() {
                div {
                    class: "msg-scrim",
                    onclick: move |_| overflow.set(false),
                }
                div { class: "msg-overflow-menu",
                    button {
                        class: "msg-menu-item",
                        r#type: "button",
                        onclick: move |_| {
                            bridge::send_body(ClientBody::ForkSession {
                                message_id: menu.message_id.clone(),
                            });
                            overflow.set(false);
                        },
                        "Fork from here"
                    }
                    button {
                        class: "msg-menu-item",
                        r#type: "button",
                        onclick: move |_| {
                            bridge::send_body(ClientBody::ExportSession {
                                session_id: session_id.clone(),
                            });
                            overflow.set(false);
                        },
                        "Export .md"
                    }
                }
            }
        }
    }
}

/// Retry by resending the previous user text as a fresh turn (there is
/// no dedicated retry frame). No-op without an active session.
fn retry_last(app: &mut Signal<AppModel>, text: &str) {
    let session_id = app.read().active_session_id.clone();
    let Some(session_id) = session_id else {
        return;
    };
    let provider_id = app.read().selection.provider_id.clone();
    let model_id = app.read().selection.model_id.clone();
    let thinking_level = app.read().thinking;
    bridge::send_body(ClientBody::SendTurn {
        session_id,
        text: text.to_owned(),
        provider_id,
        model_id,
        thinking_level,
        attachment_ids: Vec::new(),
    });
}

/// Turn-checkpoint bar below the assistant message:
/// `N file · +a / -b · Diff · Revert`, hidden once reverted except the
/// badge. Diff opens [`Overlay::Diff`].
#[component]
fn CheckpointBar(
    mut app: Signal<AppModel>,
    mut overlay: Signal<Overlay>,
    pill: PillData,
) -> Element {
    let mut confirming = use_signal(|| false);
    rsx! {
        div { class: "checkpoint-bar",
            span { class: "checkpoint-count", "{files_label(pill.files)}" }
            span { class: "checkpoint-delta-add", "+{pill.insertions}" }
            span { class: "checkpoint-delta-del", "-{pill.deletions}" }
            button {
                class: "btn ghost checkpoint-diff",
                r#type: "button",
                onclick: move |_| {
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
                    class: "btn ghost checkpoint-revert",
                    r#type: "button",
                    onclick: move |_| confirming.set(true),
                    "Revert"
                }
            }
        }
    }
}

/// Render the live tail: escaped prose plus an open fence with header.
pub(crate) fn render_tail(tail: crate::chat::TailView) -> Element {
    let crate::chat::TailView { prose_html, open_fence } = tail;
    rsx! {
        if !prose_html.is_empty() {
            div { dangerous_inner_html: "{prose_html}" }
        }
        if let Some((language, code)) = open_fence {
            div { class: "code-block",
                div { class: "code-head",
                    span { class: "code-lang", "{language}" }
                    button {
                        class: "code-copy",
                        r#type: "button",
                        onclick: {
                            let text = code.clone();
                            move |_| bridge::copy_text(&text)
                        },
                        "Copy"
                    }
                }
                pre { class: "code-scroll hscroll", "data-no-swipe": "true", code { "{code}" } }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{files_label, preview_host_for, show_continue_chip};
    use mesa_proto::MessageStatus;

    #[test]
    fn continue_chip_covers_paused_stopped_and_errored_last_turns() {
        assert!(show_continue_chip(true, true, MessageStatus::Complete));
        assert!(show_continue_chip(false, true, MessageStatus::Cancelled));
        assert!(show_continue_chip(false, true, MessageStatus::Error));
        assert!(!show_continue_chip(false, true, MessageStatus::Complete));
        assert!(!show_continue_chip(true, false, MessageStatus::Complete));
        assert!(!show_continue_chip(true, true, MessageStatus::Streaming));
    }

    #[test]
    fn files_label_is_singular_only_for_one() {
        assert_eq!(files_label(1), "1 file");
        assert_eq!(files_label(0), "0 files");
        assert_eq!(files_label(2), "2 files");
    }

    #[test]
    fn preview_host_extracts_local_dev_server() {
        assert_eq!(
            preview_host_for("open http://localhost:5173 now"),
            Some("localhost:5173".to_owned())
        );
        assert_eq!(preview_host_for("no server here"), None);
    }
}

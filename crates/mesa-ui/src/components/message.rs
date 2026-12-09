//! One chat turn: plain user text, or streaming Markdown assistant text.
//!
//! Completed Markdown blocks are rendered to HTML once. A streaming turn's
//! tail and open fence are re-rendered each tick without touching settled
//! HTML, which keeps the 30 Hz coalescing loop cheap.

use dioxus::prelude::*;
use mesa_proto::{
    auth_required_harness, ClientBody, HarnessOp, MessageRole, MessageStatus, AUTH_REQUIRED_PREFIX,
};

use crate::app_model::MessageView;
use crate::bridge;
use crate::chat::TailView;
use crate::components::overlay::Overlay;

/// A single message row, keyed by its persisted id so a turn keeps its
/// identity across snapshots, deltas and renderer reattach.
#[component]
pub fn MessageRow(view: MessageView, overlay: Signal<Overlay>) -> Element {
    let key = view.msg.id.clone();
    let is_user = view.msg.role == MessageRole::User;
    let class = if is_user {
        "msg-row user"
    } else {
        "msg-row assistant"
    };
    let inner = if is_user {
        rsx! { div { class: "msg-user", "{view.msg.content}" } }
    } else {
        assistant_content(&view, overlay)
    };
    rsx! {
        div { key: "{key}", class: "{class}", {inner} }
    }
}

fn assistant_content(view: &MessageView, mut overlay: Signal<Overlay>) -> Element {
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

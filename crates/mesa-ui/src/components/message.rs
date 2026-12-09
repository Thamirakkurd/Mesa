//! One chat turn: plain user text, or streaming Markdown assistant text.
//!
//! Completed Markdown blocks are rendered to HTML once. A streaming turn's
//! tail and open fence are re-rendered each tick without touching settled
//! HTML, which keeps the 30 Hz coalescing loop cheap.

use dioxus::prelude::*;
use mesa_proto::{MessageRole, MessageStatus};

use crate::app_model::MessageView;
use crate::chat::TailView;

/// A single message row, keyed by its persisted id so a turn keeps its
/// identity across snapshots, deltas and renderer reattach.
#[component]
pub fn MessageRow(view: MessageView) -> Element {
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
        assistant_content(&view)
    };
    rsx! {
        div { key: "{key}", class: "{class}", {inner} }
    }
}

fn assistant_content(view: &MessageView) -> Element {
    let msg = &view.msg;
    let streaming = msg.status == MessageStatus::Streaming;
    let empty = msg.content.is_empty();
    let thinking = !msg.thinking.is_empty();
    let tail = streaming.then(|| view.doc.tail_view());
    let stopped = msg.status == MessageStatus::Cancelled;
    let error = msg.error_text.clone();
    let id = msg.id.clone();
    rsx! {
        div { class: "msg-assistant",
            if thinking {
                details { class: "thinking",
                    summary {
                        if streaming && empty { "Thinking…" } else { "Thinking" }
                    }
                    div { class: "thinking-body", "{msg.thinking}" }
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
            if let Some(text) = error {
                div { class: "msg-error-banner", "⚠ {text}" }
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

//! Production chat viewport: replayed turns, older-page loading and auto-stick.
//!
//! The scroller and the scroll pill are siblings inside `.chat-pane`, so the JS
//! bridge can mark the parent `data-scrolled-up` and CSS reveals the pill.

use dioxus::prelude::*;
use mesa_proto::ClientBody;

use crate::app_model::{AppModel, MessageView};
use crate::bridge;
use crate::components::message::MessageRow;
use crate::components::overlay::Overlay;

const SCROLLER_ID: &str = "chat-scroller";

#[component]
pub fn ChatPane(app: Signal<AppModel>, overlay: Signal<Overlay>) -> Element {
    use_effect(move || {
        // Reading the turn count and the live tail lengths re-pins the scroller
        // after each coalesced delta while the user has not scrolled away.
        let state = app.read();
        let _count = state.messages.len();
        let _tail = state
            .messages
            .last()
            .map(|view| (view.msg.content.len(), view.msg.thinking.len()));
        bridge::chat_after_render(SCROLLER_ID);
    });

    let state = app.read();
    let has_more = state.has_more;
    let keyed = state.providers.iter().any(|provider| provider.has_api_key)
        || state.harnesses.values().any(|info| info.accepts_turns());
    let session_id = state.active_session_id.clone().unwrap_or_default();
    let first_id = state.messages.first().map(|view| view.msg.id.clone());
    let last_index = state.messages.len().saturating_sub(1);
    let rows: Vec<(
        String,
        MessageView,
        Option<mesa_proto::TurnCheckpointSummary>,
        bool,
    )> = state
        .messages
        .iter()
        .enumerate()
        .map(|(index, view)| {
            let checkpoint = state
                .checkpoints
                .iter()
                .find(|row| row.message_id == view.msg.id)
                .cloned();
            (
                view.msg.id.clone(),
                view.clone(),
                checkpoint,
                index == last_index,
            )
        })
        .collect();
    drop(state);

    rsx! {
        div { id: "{SCROLLER_ID}", class: "chat-scroller",
            div { class: "chat-column",
                if has_more {
                    button {
                        class: "load-more",
                        r#type: "button",
                        onclick: move |_| {
                            if let Some(before) = first_id.clone() {
                                bridge::send_body(ClientBody::LoadOlderMessages {
                                    session_id: session_id.clone(),
                                    before_message_id: before,
                                });
                            }
                        },
                        "Load earlier messages",
                    }
                }
                if rows.is_empty() {
                    {empty_state(keyed, overlay)}
                } else {
                    for (id, view, checkpoint, is_last) in rows {
                        MessageRow { key: "{id}", app, view, overlay, checkpoint, is_last }
                    }
                }
            }
        }
        button {
            class: "scroll-pill",
            r#type: "button",
            title: "Scroll to latest",
            onclick: move |_| bridge::scroll_chat_to_bottom(SCROLLER_ID),
            "↓",
        }
    }
}

fn empty_state(keyed: bool, mut overlay: Signal<Overlay>) -> Element {
    rsx! {
        div { class: "empty-state",
            div { style: "font-size: 20px; color: var(--text)", "Mesa" }
            div { "مێزە" }
            div { style: "margin-top: 10px", "Ask anything" }
            if !keyed {
                button {
                    class: "btn",
                    r#type: "button",
                    style: "margin-top: 16px",
                    onclick: move |_| overlay.set(Overlay::Settings),
                    "Add an API key",
                }
            }
        }
    }
}

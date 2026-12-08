//! Pinned composer: growing text entry, thinking tier and a send/stop action.

use dioxus::prelude::*;
use mesa_proto::{ClientBody, ThinkingLevel};

use crate::app_model::AppModel;
use crate::bridge;
use crate::components::overlay::Overlay;

const INPUT_ID: &str = "composer-input";
const SCROLLER_ID: &str = "chat-scroller";

#[component]
pub fn Composer(mut app: Signal<AppModel>, overlay: Signal<Overlay>) -> Element {
    let mut draft = use_signal(String::new);
    let thinking = app.read().thinking;
    let generating = app.read().is_generating();
    let text = draft.read().clone();
    let blank = text.trim().is_empty();
    let pill_class = if thinking == ThinkingLevel::Off {
        "thinking-pill"
    } else {
        "thinking-pill on"
    };
    rsx! {
        div { class: "composer",
            textarea {
                id: "{INPUT_ID}",
                class: "composer-input",
                placeholder: "Message Mesa",
                rows: "1",
                value: "{text}",
                oninput: move |event| {
                    draft.set(event.value());
                    bridge::autosize_textarea(INPUT_ID);
                },
            }
            div { class: "composer-row",
                button {
                    class: "{pill_class}",
                    r#type: "button",
                    title: "Thinking level",
                    onclick: move |_| {
                        let next = app.read().thinking.next();
                        app.write().set_thinking(next);
                    },
                    "Thinking · {thinking.label()}",
                }
                div { style: "flex: 1 1 auto" }
                button {
                    class: if generating { "send-btn stop" } else { "send-btn" },
                    r#type: "button",
                    title: if generating { "Stop" } else { "Send" },
                    disabled: !generating && blank,
                    onclick: move |_| {
                        if app.read().is_generating() {
                            cancel_generation(app);
                        } else {
                            submit_message(app, overlay, draft);
                        }
                    },
                    if generating { "■" } else { "↑" },
                }
            }
        }
    }
}

fn cancel_generation(app: Signal<AppModel>) {
    let session_id = app.read().active_session_id.clone().unwrap_or_default();
    bridge::send_body(ClientBody::CancelGeneration { session_id });
}

fn submit_message(app: Signal<AppModel>, mut overlay: Signal<Overlay>, mut draft: Signal<String>) {
    let text = draft.read().trim().to_owned();
    if text.is_empty() {
        return;
    }
    let state = app.read();
    if state.selection.model_id.is_empty() {
        drop(state);
        overlay.set(Overlay::ModelPicker);
        return;
    }
    let session_id = state.active_session_id.clone().unwrap_or_default();
    let provider_id = state.selection.provider_id.clone();
    let model_id = state.selection.model_id.clone();
    let thinking = state.thinking;
    drop(state);

    bridge::send_body(ClientBody::SendUserMessage {
        session_id,
        text,
        provider_id,
        model_id,
        thinking_level: thinking,
    });
    draft.set(String::new());
    bridge::autosize_textarea(INPUT_ID);
    bridge::scroll_chat_to_bottom(SCROLLER_ID);
}

//! What the user has said while a model works, and the model has not read yet. It stands at
//! the end of the chat, where it will be answered.

use dioxus::prelude::*;
use mesa_proto::{ClientBody, QueuedItemSummary};

use crate::bridge;
use crate::model::AppModel;
use crate::ui::kit::icons::{Icon, IconName};

#[component]
pub fn WaitingWords(app: Signal<AppModel>) -> Element {
    let items = app.read().queue.clone();
    rsx! {
        for item in items {
            WaitingBubble { key: "{item.id}", app, item }
        }
    }
}

#[component]
fn WaitingBubble(mut app: Signal<AppModel>, item: QueuedItemSummary) -> Element {
    let note = match (item.now, item.handed_over) {
        (false, _) => "Queued · after this finishes",
        (true, true) => "Read after the current step",
        (true, false) => "Read as soon as possible",
    };
    let files = match item.attachment_count {
        0 => String::new(),
        1 => "1 file".to_owned(),
        count => format!("{count} files"),
    };
    let take_back = {
        let item = item.clone();
        move || {
            bridge::send_body(ClientBody::CancelQueuedMessage {
                session_id: item.session_id.clone(),
                queue_id: item.id.clone(),
            });
        }
    };
    let take_back_to_edit = take_back.clone();
    let send_now_item = item.clone();
    let text = item.text.clone();
    rsx! {
        div { class: "msg-row waiting",
            div { class: "msg-user",
                div { class: "msg-user-bubble",
                    div { class: "msg-user-text",
                        if item.text.trim().is_empty() {
                            "{files}"
                        } else {
                            "{item.text}"
                        }
                    }
                }
                div { class: "msg-actions",
                    span { class: "waiting-note", "{note}" }
                    if !item.now {
                        button {
                            class: "icon-btn small no-blur",
                            r#type: "button",
                            title: "Send now",
                            onclick: move |_| {
                                let state = app.read();
                                bridge::send_body(ClientBody::SteerGeneration {
                                    session_id: send_now_item.session_id.clone(),
                                    text: send_now_item.text.clone(),
                                    queue_id: Some(send_now_item.id.clone()),
                                    provider_id: state.selection.provider_id.clone(),
                                    model_id: state.selection.model_id.clone(),
                                    thinking_level: state.thinking,
                                    attachment_ids: Vec::new(),
                                });
                            },
                            Icon { name: IconName::ArrowUp, size: 20 }
                        }
                    }
                    button {
                        class: "icon-btn small no-blur",
                        r#type: "button",
                        title: "Edit",
                        onclick: move |_| {
                            // Its files come back above the text box, its words into it.
                            take_back_to_edit();
                            app.write().add_to_draft(&text);
                        },
                        Icon { name: IconName::Edit, size: 20 }
                    }
                    button {
                        class: "icon-btn small no-blur",
                        r#type: "button",
                        title: "Take back",
                        onclick: move |_| take_back(),
                        Icon { name: IconName::Close, size: 20 }
                    }
                }
            }
        }
    }
}

use dioxus::prelude::*;
use mesa_proto::ClientBody;

use crate::bridge;

#[component]
pub fn Composer() -> Element {
    rsx! {
        div { class: "mesa-motion composer-wrap",
            div { class: "composer",
                textarea {
                    class: "composer-input",
                    placeholder: "Type here to exercise the IME…",
                    rows: "1",
                }
                div { class: "composer-actions",
                    button {
                        onclick: move |_| bridge::send_body(ClientBody::StartChatFlood {
                            tokens_per_sec: 1000,
                            max_tokens: 120_000,
                        }),
                        "Chat 1k tok/s"
                    }
                    button {
                        onclick: move |_| bridge::send_body(ClientBody::StartPtyFlood { stream_id: 1 }),
                        "PTY flood"
                    }
                    button {
                        onclick: move |_| bridge::send_body(ClientBody::StopFlood),
                        "Stop"
                    }
                    button {
                        class: "danger",
                        onclick: move |_| bridge::send_body(ClientBody::TriggerSyntheticCrash),
                        "Simulate Renderer Crash"
                    }
                }
            }
        }
    }
}

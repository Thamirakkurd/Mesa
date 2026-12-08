//! Minimal composer placeholder for Section 9; the send flow lands next.

use dioxus::prelude::*;

#[component]
pub fn Composer() -> Element {
    rsx! {
        div { class: "mesa-motion composer-wrap",
            div { class: "composer",
                textarea {
                    class: "composer-input",
                    placeholder: "Message…",
                    rows: "1",
                }
            }
        }
    }
}

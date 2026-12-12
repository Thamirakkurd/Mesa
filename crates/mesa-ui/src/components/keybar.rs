//! Floating accessory key bar: Esc/Tab/Ctrl and the arrow keys.

use dioxus::prelude::*;

use crate::bridge;

#[component]
pub fn KeyBar() -> Element {
    rsx! {
        div { class: "keybar",
            NavKey { name: "esc", label: "Esc" }
            NavKey { name: "tab", label: "Tab" }
            button {
                class: "key",
                id: "key-ctrl",
                r#type: "button",
                title: "Ctrl modifier",
                onclick: move |_| {
                    bridge::toggle_ctrl();
                    bridge::focus_terminal();
                },
                "Ctrl"
            }
            NavKey { name: "up", label: "↑" }
            NavKey { name: "down", label: "↓" }
            NavKey { name: "left", label: "←" }
            NavKey { name: "right", label: "→" }
        }
    }
}

/// One accessory key that writes its byte sequence, then restores xterm focus.
#[component]
fn NavKey(name: &'static str, label: &'static str) -> Element {
    rsx! {
        button {
            class: "key",
            r#type: "button",
            onclick: move |_| {
                bridge::term_key(name);
                bridge::focus_terminal();
            },
            "{label}"
        }
    }
}

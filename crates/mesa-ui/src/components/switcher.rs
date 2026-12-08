use dioxus::prelude::*;

use crate::bridge;

/// The two Spike 1 stress views.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum View {
    Chat,
    Terminal,
}

impl View {
    /// Stable localStorage value for the selected tab.
    pub fn as_pref(self) -> &'static str {
        match self {
            View::Chat => "chat",
            View::Terminal => "terminal",
        }
    }

    /// Restore a saved tab; absent or unknown values default to Chat.
    pub fn from_pref(s: Option<String>) -> View {
        match s.as_deref() {
            Some("terminal") => View::Terminal,
            _ => View::Chat,
        }
    }
}

#[component]
pub fn Switcher(mut view: Signal<View>) -> Element {
    rsx! {
        div { class: "segmented",
            button {
                class: if view() == View::Chat { "seg active" } else { "seg" },
                title: "Chat Stress",
                onclick: move |_| {
                    bridge::save_view_pref(View::Chat.as_pref());
                    view.set(View::Chat);
                },
                "Chat"
            }
            button {
                class: if view() == View::Terminal { "seg active" } else { "seg" },
                title: "Terminal Stress",
                onclick: move |_| {
                    bridge::save_view_pref(View::Terminal.as_pref());
                    view.set(View::Terminal);
                },
                "Terminal"
            }
        }
    }
}

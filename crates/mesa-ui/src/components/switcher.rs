use dioxus::prelude::*;

/// The two Spike 1 stress views.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum View {
    Chat,
    Terminal,
}

#[component]
pub fn Switcher(mut view: Signal<View>) -> Element {
    rsx! {
        div { class: "segmented",
            button {
                class: if view() == View::Chat { "seg active" } else { "seg" },
                onclick: move |_| view.set(View::Chat),
                "Chat Stress"
            }
            button {
                class: if view() == View::Terminal { "seg active" } else { "seg" },
                onclick: move |_| view.set(View::Terminal),
                "Terminal Stress"
            }
        }
    }
}

//! The one run-mode menu for every screen: Single · Orchestrator · Table.
//!
//! The same segmented control mounts in the shell beneath the top bar
//! (Chat / Terminal / Files) and at the head of the model-picker,
//! Orchestrator and Table sheets, so every screen offers identical
//! mode selection wired to the same [`AppModel::composer_mode`] state.
//! Selecting a segment calls [`AppModel::set_composer_mode`] directly —
//! never the composer pill cycle — so the shell bar, composer pill and
//! sheet controls can never disagree.

use dioxus::prelude::*;

use crate::app_model::{AppModel, ComposerMode};

/// Segmented run-mode menu rendered identically on every screen.
#[component]
pub fn ModMenu(mut app: Signal<AppModel>, compact: bool) -> Element {
    let current = app.read().composer_mode();
    let class = if compact {
        "mod-menu compact"
    } else {
        "mod-menu"
    };
    rsx! {
        div {
            class: "{class}",
            role: "tablist",
            aria_label: "Run mode",
            for mode in ComposerMode::ALL {
                {
                    let selected = mode == current;
                    let btn_class = if selected { "mod-seg on" } else { "mod-seg" };
                    rsx! {
                        button {
                            class: "{btn_class}",
                            r#type: "button",
                            role: "tab",
                            aria_selected: selected.to_string(),
                            title: "Run mode: {mode.label()}",
                            onclick: move |_| {
                                app.write().set_composer_mode(mode);
                            },
                            "{mode.segment()}"
                        }
                    }
                }
            }
        }
    }
}

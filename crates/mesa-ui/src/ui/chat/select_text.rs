//! The isolated Select text sheet: one item's text in a read-only field the
//! user can select and copy by hand. It is the fallback when the clipboard
//! bridge fails, and the only place free selection happens: the chat itself
//! never selects, so a selection can never span or reveal the conversation.

use dioxus::prelude::*;

use crate::bridge;
use crate::model::{AppModel, SelectTextTarget};
use crate::ui::kit::sheet::Sheet;
use crate::ui::shell::nav::use_back_layer;

/// DOM id of the read-only field (the JS helpers address it by id).
const AREA_ID: &str = "select-text-area";

/// Mounts the sheet while an item is open. A separate tiny component so the
/// shell only re-renders it when `select_text` changes.
#[component]
pub fn SelectTextHost(app: Signal<AppModel>) -> Element {
    let target = app.read().select_text.clone();
    match target {
        Some(target) => rsx! { SelectTextSheet { app, target } },
        None => rsx! {},
    }
}

#[component]
fn SelectTextSheet(mut app: Signal<AppModel>, target: SelectTextTarget) -> Element {
    let close = Callback::new(move |()| app.write().select_text = None);
    use_back_layer(true, close);
    // Focus the field once it exists so the text is immediately selectable
    // (focus alone does not open the keyboard: the field is read-only).
    use_effect(|| {
        let _ = bridge::focus_selectable(AREA_ID);
    });
    let title = format!("Select {}", target.label);
    rsx! {
        Sheet { title, on_close: move |_| close.call(()),
            if let Some(note) = target.note.clone() {
                p { class: "select-text-note", "{note}" }
            }
            textarea {
                id: AREA_ID,
                class: "select-text-area",
                readonly: true,
                inputmode: "none",
                spellcheck: false,
                "aria-label": "Text to select",
                value: "{target.text}",
            }
            button {
                class: "pill-btn wide",
                r#type: "button",
                onclick: move |_| {
                    let _ = bridge::select_all_in(AREA_ID);
                },
                "Select all"
            }
        }
    }
}

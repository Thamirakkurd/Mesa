//! Table body: seats, the Chair and two options. Runs start from the
//! composer and render as cards in the chat.

use dioxus::prelude::*;
use mesa_proto::{TABLE_MAX_SEATS, TABLE_MIN_SEATS};

use super::Page;
use crate::model::{parse_seat_value, AppModel};
use crate::ui::kit::parts::{FieldLabel, Group, GroupNote, Row, RowEnd, SwitchRow};

/// Preselect the first three models as seats (and the first as Chair) the
/// first time the model list arrives, so a table is ready to run.
fn seed_seats(mut app: Signal<AppModel>, mut seeded: Signal<bool>) {
    if seeded() {
        return;
    }
    let options = app.read().table_seat_options();
    if options.is_empty() {
        return;
    }
    let mut state = app.write();
    if state.table_seats.is_empty() {
        state.table_seats = options
            .iter()
            .take(3)
            .filter_map(|(value, _)| parse_seat_value(value))
            .collect();
    }
    if state.table_chair.is_none() {
        state.table_chair = state.table_seats.first().cloned();
    }
    seeded.set(true);
}

#[component]
pub fn TableBody(mut app: Signal<AppModel>, mut page: Signal<Page>) -> Element {
    let seeded = use_signal(|| false);
    use_effect(move || seed_seats(app, seeded));
    let notice = app
        .read()
        .notice
        .clone()
        .filter(|note| note.scope == "table");
    let seats = app.read().table_seats.len();
    let chair = app.read().table_chair_ref().model_id;
    let read_only = app.read().table_read_only_ctx;
    let cross = app.read().table_cross_critique;
    let seat_value = format!("{seats} of {TABLE_MIN_SEATS}–{TABLE_MAX_SEATS}");
    let running = app.read().table_running();
    rsx! {
        div { class: "kit-page",
            if let Some(note) = notice {
                p { class: if note.ok { "kit-note" } else { "kit-note warn" }, "{note.text}" }
            }
            FieldLabel { text: "Seats".to_owned() }
            Group {
                Row {
                    label: "Seats".to_owned(),
                    sub: "Models that answer side by side".to_owned(),
                    value: seat_value,
                    end: RowEnd::Chevron,
                    on_tap: move |_| page.set(Page::Seats),
                }
                Row {
                    label: "Chair".to_owned(),
                    sub: "Rules after the rounds".to_owned(),
                    value: chair,
                    end: RowEnd::Chevron,
                    on_tap: move |_| page.set(Page::Chair),
                }
            }
            FieldLabel { text: "Options".to_owned() }
            Group {
                SwitchRow {
                    label: "Read-only workspace".to_owned(),
                    sub: "Every seat can read the project, not change it".to_owned(),
                    on: read_only,
                    on_toggle: move |_| {
                        let mut state = app.write();
                        state.table_read_only_ctx = !state.table_read_only_ctx;
                        state.table_read_only_touched = true;
                    },
                }
                SwitchRow {
                    label: "Second critique round".to_owned(),
                    sub: "Seats critique each other's anonymous answers".to_owned(),
                    on: cross,
                    on_toggle: move |_| {
                        let mut state = app.write();
                        state.table_cross_critique = !state.table_cross_critique;
                    },
                }
            }
            GroupNote {
                text: if running {
                    "A table is running. Follow it in the chat.".to_owned()
                } else {
                    "Type your question in the message box and send it to start.".to_owned()
                },
            }
        }
    }
}

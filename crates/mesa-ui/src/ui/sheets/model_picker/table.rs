//! Table body: seats, the Chair and two options. Runs start from the
//! composer and render as cards in the chat.

use dioxus::prelude::*;
use mesa_proto::{TableSeatRef, TABLE_MAX_SEATS, TABLE_MIN_SEATS};

use super::rows::pick_groups;
use super::Page;
use crate::model::AppModel;
use crate::ui::kit::parts::{FieldLabel, Group, GroupNote, Row, RowEnd, SwitchRow};

/// Every seat the Seats page can actually show a check for: the same
/// `(provider, slug)` pairs its rows carry (the `Default` row excluded).
fn selectable_seats(app: &AppModel) -> Vec<TableSeatRef> {
    pick_groups(app)
        .into_iter()
        .flat_map(|group| group.rows)
        .filter(|row| row.slug != "default")
        .map(|row| TableSeatRef {
            provider_id: row.provider,
            model_id: row.slug,
        })
        .collect()
}

/// Drop seats (and a Chair) naming a provider or model the picker no longer
/// lists. They would count toward `2..=5` yet have no row to uncheck, so
/// they render as ghosts. Writes only when something changed, so the
/// effect that calls this settles after one pass.
pub(super) fn prune_stale_seats(mut app: Signal<AppModel>) {
    let valid = selectable_seats(&app.read());
    if valid.is_empty() {
        // The model list has not arrived yet; pruning now would wipe a
        // perfectly good saved table.
        return;
    }
    let (stale_seats, stale_chair) = {
        let state = app.read();
        (
            state.table_seats.iter().any(|seat| !valid.contains(seat)),
            state
                .table_chair
                .as_ref()
                .is_some_and(|chair| !valid.contains(chair)),
        )
    };
    if !stale_seats && !stale_chair {
        return;
    }
    let mut state = app.write();
    state.table_seats.retain(|seat| valid.contains(seat));
    if stale_chair {
        state.table_chair = state.table_seats.first().cloned();
    }
}

/// Preselect the first three models as seats (and the first as Chair) the
/// first time the model list arrives, so a table is ready to run. Seats come
/// from the same rows the Seats page shows, so every seed can be unchecked.
fn seed_seats(mut app: Signal<AppModel>, mut seeded: Signal<bool>) {
    if seeded() {
        return;
    }
    let options = selectable_seats(&app.read());
    if options.is_empty() {
        return;
    }
    let mut state = app.write();
    if state.table_seats.is_empty() {
        state.table_seats = options.into_iter().take(3).collect();
    }
    if state.table_chair.is_none() {
        state.table_chair = state.table_seats.first().cloned();
    }
    seeded.set(true);
}

#[component]
pub fn TableBody(mut app: Signal<AppModel>, mut page: Signal<Page>) -> Element {
    let seeded = use_signal(|| false);
    use_effect(move || {
        seed_seats(app, seeded);
        prune_stale_seats(app);
    });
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

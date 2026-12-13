//! Select model: a short list, Effort and More models.

use dioxus::prelude::*;

use super::pages::effort_label;
use super::rows::{pick_groups, short_list, PickRow};
use super::Page;
use crate::model::AppModel;
use crate::ui::kit::parts::{Group, Row, RowEnd};
use crate::ui::shell::overlay::Overlay;

/// Rows shown before "More models".
const SHORT_LIST: usize = 5;

#[component]
pub fn SingleBody(
    app: Signal<AppModel>,
    overlay: Signal<Overlay>,
    mut page: Signal<Page>,
) -> Element {
    let rows = short_list(pick_groups(&app.read()), SHORT_LIST);
    let effort = effort_label(&app.read());
    rsx! {
        div { class: "kit-page",
            if rows.is_empty() {
                p { class: "kit-note", "No model is ready yet. Add an API key under More models." }
            } else {
                div { class: "kit-spacer" }
                Group {
                    for row in rows {
                        {pick_row(app, overlay, row)}
                    }
                }
            }
            div { class: "kit-spacer" }
            Group { class: "pick-extra".to_owned(),
                if let Some(level) = effort {
                    Row {
                        label: "Effort".to_owned(),
                        value: level,
                        end: RowEnd::Chevron,
                        on_tap: move |_| page.set(Page::Effort),
                    }
                }
                Row {
                    label: "More models".to_owned(),
                    end: RowEnd::Chevron,
                    on_tap: move |_| page.set(Page::AllModels),
                }
            }
        }
    }
}

/// One model row: selects the exact slug and closes the sheet.
pub fn pick_row(mut app: Signal<AppModel>, mut overlay: Signal<Overlay>, row: PickRow) -> Element {
    let provider = row.provider.clone();
    let slug = row.slug.clone();
    let end = if row.selected {
        RowEnd::Check
    } else {
        RowEnd::None
    };
    rsx! {
        Row {
            key: "{provider}::{slug}",
            label: row.label.clone(),
            sub: row.sub.clone(),
            end,
            on_tap: move |_| {
                app.write().select_model(&provider, &slug);
                overlay.set(Overlay::None);
            },
        }
    }
}

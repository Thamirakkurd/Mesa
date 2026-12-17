//! Select model: connected providers/CLIs with model counts, plus separate Effort.

use dioxus::prelude::*;

use super::pages::effort_label;
use super::rows::{model_count_label, pick_groups, PickRow};
use super::Page;
use crate::model::AppModel;
use crate::ui::kit::parts::{FieldLabel, Group, GroupNote, Row, RowEnd};
use crate::ui::shell::nav::{Nav, SettingsPage};
use crate::ui::shell::overlay::Overlay;

#[component]
pub fn SingleBody(
    app: Signal<AppModel>,
    mut overlay: Signal<Overlay>,
    mut page: Signal<Page>,
) -> Element {
    let nav = use_context::<Nav>();
    let groups = pick_groups(&app.read());
    let effort = effort_label(&app.read());
    let active_provider = app.read().selection.provider_id.clone();
    let active_label = app.read().selection_label();
    // Notes sit beside the selected model and do not depend on the effort row,
    // so the tool and image state shows even when effort controls are hidden.
    let notes = app.read().selection_notes();
    rsx! {
        div { class: "kit-page",
            if groups.is_empty() {
                p { class: "kit-note", "No provider or CLI is connected yet. Add a key or install a CLI below." }
            } else {
                FieldLabel { text: "Connected".to_owned() }
                Group {
                    for group in groups {
                        {
                            let provider_id = group.provider_id.clone();
                            let title = group.label.clone();
                            let count = model_count_label(group.rows.len());
                            let sub = if provider_id == active_provider {
                                format!("Active · {active_label}")
                            } else {
                                String::new()
                            };
                            rsx! {
                                Row {
                                    key: "{provider_id}",
                                    label: title.clone(),
                                    sub,
                                    value: count,
                                    end: RowEnd::Chevron,
                                    on_tap: move |_| page.set(Page::Provider {
                                        provider_id: provider_id.clone(),
                                        title: title.clone(),
                                    }),
                                }
                            }
                        }
                    }
                }
            }
            for note in notes {
                GroupNote { text: note }
            }
            div { class: "kit-spacer" }
            Group { class: "pick-extra".to_owned(),
                if let Some(level) = effort {
                    Row {
                        label: "Effort".to_owned(),
                        sub: active_label,
                        value: level,
                        end: RowEnd::Chevron,
                        on_tap: move |_| page.set(Page::Effort),
                    }
                }
                Row {
                    label: "Manage providers".to_owned(),
                    sub: "Add API keys or install CLIs".to_owned(),
                    end: RowEnd::Chevron,
                    on_tap: move |_| {
                        overlay.set(Overlay::None);
                        nav.open_settings(app, SettingsPage::Providers);
                    },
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

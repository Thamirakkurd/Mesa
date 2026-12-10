//! Sectioned mode sheet: live parallel sections and their merged output.

use dioxus::prelude::*;
use mesa_proto::ClientBody;

use crate::app_model::AppModel;
use crate::bridge;
use crate::components::overlay::Overlay;
use crate::components::sheet::Sheet;

#[component]
pub fn SectionSheet(app: Signal<AppModel>, mut overlay: Signal<Overlay>) -> Element {
    let runs = app.read().sectioned_runs.clone();
    let notice = app.read().notice.clone();
    let section_notice = notice.filter(|note| note.scope == "sections");
    rsx! {
        Sheet {
            title: "Sectioned Mode".to_string(),
            on_close: move |_| overlay.set(Overlay::None),
            div { class: "section-sheet",
                if let Some(note) = section_notice {
                    p {
                        class: if note.ok { "status-badge ok" } else { "field-warn" },
                        "{note.text}"
                    }
                }
                p { class: "menu-note", "Split prompts into parallel CLI sections, then merge." }
                if runs.is_empty() {
                    p { class: "diag-note", "No sectioned turns yet." }
                }
                for run in runs {
                    div { key: "{run.id}", class: "section-run",
                        div { class: "section-run-head",
                            span { class: "status-badge", "{run.status.as_str()}" }
                            span { class: "section-prompt", "{run.prompt}" }
                        }
                        if run.status.as_str() == "running" || run.status.as_str() == "merging" {
                            button {
                                class: "btn danger",
                                r#type: "button",
                                onclick: move |_| bridge::send_body(
                                    ClientBody::CancelSectionedRun { run_id: run.id.clone() },
                                ),
                                "Cancel"
                            }
                        }
                        for section in run.sections {
                            div { key: "{section.id}", class: "section-row",
                                span { class: "status-badge", "{section.status.as_str()}" }
                                span { class: "section-title", "{section.title}" }
                                if !section.error.is_empty() {
                                    span { class: "field-warn", "{section.error}" }
                                }
                            }
                            if !section.output.is_empty() {
                                pre { class: "section-output", "{section.output}" }
                            }
                        }
                        if !run.merged_output.is_empty() {
                            div { class: "section-merged",
                                div { class: "menu-group-title", "Merged output" }
                                pre { class: "section-output", "{run.merged_output}" }
                            }
                        }
                    }
                }
            }
        }
    }
}

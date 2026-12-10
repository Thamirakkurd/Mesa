//! CI sheet: watch a GitHub Actions repository and show recent runs.

use dioxus::prelude::*;
use mesa_proto::ClientBody;

use crate::app_model::AppModel;
use crate::bridge;
use crate::components::overlay::Overlay;
use crate::components::sheet::Sheet;

#[component]
pub fn CiSheet(app: Signal<AppModel>, mut overlay: Signal<Overlay>) -> Element {
    let status = app.read().ci.clone();
    let mut repo = use_signal(String::new);
    let notice = app.read().notice.clone();
    let ci_notice = notice.filter(|note| note.scope == "ci");
    rsx! {
        Sheet {
            title: "CI Watcher".to_string(),
            on_close: move |_| overlay.set(Overlay::None),
            div { class: "ci-sheet",
                if let Some(note) = ci_notice {
                    p {
                        class: if note.ok { "status-badge ok" } else { "field-warn" },
                        "{note.text}"
                    }
                }
                div { class: "ci-controls",
                    input {
                        class: "text-input",
                        r#type: "text",
                        placeholder: "owner/repo",
                        value: "{repo}",
                        oninput: move |event| repo.set(event.value()),
                    }
                    button {
                        class: "btn primary",
                        r#type: "button",
                        onclick: move |_| bridge::send_body(ClientBody::WatchCi {
                            enabled: true,
                            repository: repo.read().clone(),
                        }),
                        "Watch"
                    }
                    button {
                        class: "btn ghost",
                        r#type: "button",
                        onclick: move |_| bridge::send_body(ClientBody::WatchCi {
                            enabled: false,
                            repository: String::new(),
                        }),
                        "Stop"
                    }
                    button {
                        class: "btn ghost",
                        r#type: "button",
                        onclick: move |_| bridge::send_body(ClientBody::CheckCi),
                        "Refresh"
                    }
                }
                p { class: "menu-note",
                    if status.watching { "Watching every 60 seconds." } else { "Not watching." }
                }
                if !status.error.is_empty() {
                    p { class: "field-warn", "{status.error}" }
                }
                div { class: "ci-runs",
                    for run in status.runs {
                        div { key: "{run.id}", class: "ci-run",
                            div { class: "ci-run-head",
                                span {
                                    class: if run.failed {
                                        "status-badge fail"
                                    } else {
                                        "status-badge ok"
                                    },
                                    if run.conclusion.is_empty() {
                                        "pending"
                                    } else {
                                        "{run.conclusion}"
                                    }
                                }
                                span { class: "ci-run-name", "{run.workflow}" }
                            }
                            div { class: "ci-run-meta", "{run.branch} · #{run.id}" }
                        }
                    }
                }
            }
        }
    }
}

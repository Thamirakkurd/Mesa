//! CI sheet: watch a GitHub Actions repository and show recent runs.

use dioxus::prelude::*;
use mesa_proto::ClientBody;

use crate::bridge;
use crate::model::AppModel;
use crate::ui::kit::parts::{FieldLabel, Group, Row, RowEnd};
use crate::ui::kit::sheet::Sheet;
use crate::ui::shell::overlay::Overlay;

#[component]
pub fn CiSheet(app: Signal<AppModel>, mut overlay: Signal<Overlay>) -> Element {
    let status = app.read().ci.clone();
    let mut repo = use_signal(String::new);
    let notice = app.read().notice.clone();
    let ci_notice = notice.filter(|note| note.scope == "ci");
    let repos = app.read().github_repos.clone();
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
                if !repos.is_empty() {
                    FieldLabel { text: "Your repositories".to_owned() }
                    Group {
                        for item in repos.into_iter().take(8) {
                            {
                                let name = item.full_name.clone();
                                rsx! {
                                    Row {
                                        key: "{item.full_name}",
                                        label: item.full_name.clone(),
                                        sub: item.default_branch.clone(),
                                        end: RowEnd::Chevron,
                                        on_tap: move |_| bridge::send_body(ClientBody::WatchCi {
                                            enabled: true,
                                            repository: name.clone(),
                                        }),
                                    }
                                }
                            }
                        }
                    }
                    FieldLabel { text: "Or type one".to_owned() }
                }
                div { class: "ci-controls",
                    input {
                        class: "text-input",
                        aria_label: "Repository owner and name",
                        r#type: "text",
                        placeholder: "owner/repo",
                        value: "{repo}",
                        oninput: move |event| repo.set(event.value()),
                    }
                    button {
                        class: "btn primary",
                        disabled: repo.read().trim().is_empty(),
                        r#type: "button",
                        onclick: move |_| bridge::send_body(ClientBody::WatchCi {
                            enabled: true,
                            repository: repo.read().trim().to_owned(),
                        }),
                        "Watch"
                    }
                }
                if status.watching {
                    div { class: "ci-controls",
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
                }
                p { class: "menu-note", role: "status",
                    if status.watching { "Checking every 60 seconds." } else { "Choose a repository to follow its GitHub Actions runs." }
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

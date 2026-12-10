//! Navigation drawer: session switching plus entry points to settings and diagnostics.

use dioxus::prelude::*;
use mesa_proto::{ClientBody, SessionSummary, UpdateStage};

use crate::app_model::AppModel;
use crate::bridge;
use crate::components::header::View;
use crate::components::overlay::Overlay;
use crate::components::telemetry::BUILD_SHA;

#[component]
pub fn Drawer(
    app: Signal<AppModel>,
    mut overlay: Signal<Overlay>,
    mut view: Signal<View>,
) -> Element {
    let active = app.read().active_session_id.clone();
    let rows: Vec<(SessionSummary, bool)> = app
        .read()
        .visible_sessions()
        .into_iter()
        .map(|session| {
            let is_active = active.as_deref() == Some(session.id.as_str());
            (session, is_active)
        })
        .collect();
    let confirm = use_signal(|| None::<String>);
    let is_dev = app.read().is_dev_flavor;
    rsx! {
        div {
            class: "scrim",
            onclick: move |_| overlay.set(Overlay::None),
        }
        aside { class: "drawer",
            div { class: "drawer-head",
                "Mesa"
                if is_dev {
                    span { class: "dev-badge", "DEV" }
                }
            }
            ProjectSwitcher { app, overlay }
            button {
                class: "btn drawer-new",
                r#type: "button",
                onclick: move |_| {
                    bridge::send_body(ClientBody::SelectSession {
                        session_id: String::new(),
                    });
                    bridge::save_view_pref(View::Chat.as_pref());
                    view.set(View::Chat);
                    overlay.set(Overlay::None);
                },
                "New chat"
            }
            div { class: "session-list",
                for (session, is_active) in rows {
                    SessionRow {
                        key: "{session.id}",
                        session,
                        is_active,
                        confirm,
                        overlay,
                        view,
                    }
                }
            }
            DrawerFoot { app, overlay }
        }
    }
}

#[component]
fn ProjectSwitcher(app: Signal<AppModel>, overlay: Signal<Overlay>) -> Element {
    let active_name = app.read().active_project_name();
    let active_id = app.read().active_project_id.clone();
    let projects: Vec<(String, String, bool)> = app
        .read()
        .projects
        .iter()
        .map(|project| {
            let is_active = active_id.as_deref() == Some(project.id.as_str());
            (project.id.clone(), project.name.clone(), is_active)
        })
        .collect();
    let mut expanded = use_signal(|| false);
    let mut creating = use_signal(|| false);
    let confirm = use_signal(|| None::<String>);
    let mut name = use_signal(String::new);
    let can_create = !name.read().trim().is_empty();
    rsx! {
        button {
            class: "project-row",
            r#type: "button",
            onclick: move |_| expanded.set(!expanded()),
            span { class: "session-title", "{active_name}" }
            span { class: "model-chevron", if expanded() { "▴" } else { "▾" } }
        }
        button {
            class: "btn drawer-new",
            r#type: "button",
            onclick: move |_| {
                creating.set(true);
                expanded.set(true);
            },
            "+ New project"
        }
        if expanded() {
            div { class: "project-list",
                button {
                    class: if active_id.is_none() { "project-item active" } else { "project-item" },
                    r#type: "button",
                    onclick: move |_| {
                        bridge::send_body(ClientBody::SelectProject {
                            project_id: String::new(),
                        });
                        expanded.set(false);
                    },
                    "General"
                }
                for (id, project_name, is_active) in projects {
                    ProjectRow { id, name: project_name, is_active, confirm, overlay }
                }
                if creating() {
                    div { class: "project-new",
                        input {
                            r#type: "text",
                            placeholder: "New project",
                            value: "{name()}",
                            oninput: move |event| name.set(event.value()),
                        }
                        button {
                            r#type: "button",
                            disabled: !can_create,
                            onclick: move |_| {
                                bridge::send_body(ClientBody::CreateProject {
                                    name: name.read().trim().to_owned(),
                                });
                                name.set(String::new());
                                creating.set(false);
                                expanded.set(false);
                            },
                            "Create"
                        }
                        button {
                            r#type: "button",
                            class: "btn ghost",
                            onclick: move |_| {
                                name.set(String::new());
                                creating.set(false);
                            },
                            "Cancel"
                        }
                    }
                }
            }
        }
    }
}

#[component]
fn ProjectRow(
    id: String,
    name: String,
    is_active: bool,
    mut confirm: Signal<Option<String>>,
    mut overlay: Signal<Overlay>,
) -> Element {
    let select_id = id.clone();
    let del_id = id.clone();
    let keep_id = id.clone();
    let files_id = id.clone();
    let git_id = id.clone();
    let deleting = confirm.read().as_deref() == Some(id.as_str());
    let row_class = if is_active {
        "project-item active"
    } else {
        "project-item"
    };
    rsx! {
        div { class: "{row_class}",
            button {
                class: "project-name",
                r#type: "button",
                onclick: move |_| bridge::send_body(ClientBody::SelectProject {
                    project_id: select_id.clone(),
                }),
                "{name}"
            }
            button {
                class: "project-git",
                r#type: "button",
                onclick: move |_| {
                    bridge::send_body(ClientBody::SelectProject {
                        project_id: git_id.clone(),
                    });
                    overlay.set(Overlay::Git);
                },
                "Git"
            }
            button {
                class: if deleting { "session-del confirm" } else { "session-del" },
                r#type: "button",
                onclick: move |_| {
                    if confirm.read().as_deref() == Some(del_id.as_str()) {
                        confirm.set(None);
                    } else {
                        confirm.set(Some(del_id.clone()));
                    }
                },
                if deleting { "✕?" } else { "✕" }
            }
            if deleting {
                button {
                    class: "btn ghost",
                    r#type: "button",
                    onclick: move |_| {
                        bridge::send_body(ClientBody::DeleteProject {
                            project_id: keep_id.clone(),
                            delete_files: false,
                        });
                        confirm.set(None);
                    },
                    "Remove"
                }
                button {
                    class: "btn danger",
                    r#type: "button",
                    onclick: move |_| {
                        bridge::send_body(ClientBody::DeleteProject {
                            project_id: files_id.clone(),
                            delete_files: true,
                        });
                        confirm.set(None);
                    },
                    "Delete files"
                }
            }
        }
    }
}

#[component]
fn SessionRow(
    session: SessionSummary,
    is_active: bool,
    mut confirm: Signal<Option<String>>,
    mut overlay: Signal<Overlay>,
    mut view: Signal<View>,
) -> Element {
    let row_id = session.id.clone();
    let del_id = session.id.clone();
    let deleting = confirm.read().as_deref() == Some(del_id.as_str());
    let row_class = if is_active {
        "session-item active"
    } else {
        "session-item"
    };
    let del_class = if deleting {
        "session-del confirm"
    } else {
        "session-del"
    };
    rsx! {
        div {
            class: row_class,
            onclick: move |_| {
                bridge::send_body(ClientBody::SelectSession {
                    session_id: row_id.clone(),
                });
                bridge::save_view_pref(View::Chat.as_pref());
                view.set(View::Chat);
                overlay.set(Overlay::None);
            },
            span { class: "session-title", "{session.title}" }
            span { class: "session-sub", "{session.model_id}" }
            button {
                class: del_class,
                r#type: "button",
                onclick: move |event| {
                    event.stop_propagation();
                    if confirm.read().as_deref() == Some(del_id.as_str()) {
                        bridge::send_body(ClientBody::DeleteSession {
                            session_id: del_id.clone(),
                        });
                        confirm.set(None);
                    } else {
                        confirm.set(Some(del_id.clone()));
                    }
                },
                if deleting { "Delete?" } else { "✕" }
            }
        }
    }
}

#[component]
fn DrawerFoot(app: Signal<AppModel>, mut overlay: Signal<Overlay>) -> Element {
    let daemon_sha = app.read().daemon_sha.clone();
    let has_update = matches!(
        app.read().update.stage,
        UpdateStage::Available | UpdateStage::Ready
    );
    rsx! {
        div { class: "drawer-foot",
            button {
                class: "drawer-link",
                r#type: "button",
                onclick: move |_| overlay.set(Overlay::Settings),
                "Providers & Models"
            }
            button {
                class: "drawer-link",
                r#type: "button",
                onclick: move |_| overlay.set(Overlay::Skills),
                "Skills Hub"
            }
            button {
                class: "drawer-link",
                r#type: "button",
                onclick: move |_| overlay.set(Overlay::Ci),
                "CI Watcher"
            }
            button {
                class: "drawer-link",
                r#type: "button",
                onclick: move |_| overlay.set(Overlay::Sections),
                "Sectioned Mode"
            }
            button {
                class: "drawer-link",
                r#type: "button",
                onclick: move |_| overlay.set(Overlay::Diagnostics),
                "Diagnostics"
            }
            button {
                class: "drawer-link updates-row",
                r#type: "button",
                onclick: move |_| overlay.set(Overlay::Diagnostics),
                "Updates"
                if has_update {
                    span { class: "update-dot", "●" }
                }
            }
            span { class: "sha-badge", "ui {BUILD_SHA} · daemon {daemon_sha}" }
        }
    }
}

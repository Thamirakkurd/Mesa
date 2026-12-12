//! Navigation drawer: session switching plus entry points to settings and diagnostics.

use dioxus::prelude::*;
use mesa_proto::{ClientBody, SessionSummary, UpdateStage};

use crate::app_model::AppModel;
use crate::bridge;
use crate::components::header::View;
use crate::components::icons::{Icon, IconName};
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
            DrawerSearch { app, overlay, view }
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

/// Message search box plus its hit list; picking a hit jumps the chat to
/// the matching message and closes the drawer.
#[component]
fn DrawerSearch(
    app: Signal<AppModel>,
    mut overlay: Signal<Overlay>,
    mut view: Signal<View>,
) -> Element {
    let mut query = use_signal(String::new);
    let hits: Vec<(String, String, String, String)> = app
        .read()
        .search_hits
        .iter()
        .map(|hit| {
            (
                hit.session_id.clone(),
                hit.message_id.clone(),
                hit.title.clone(),
                hit.snippet.clone(),
            )
        })
        .collect();
    let searched = !app.read().search_query.is_empty();
    let fts_note = if app.read().search_fts_available {
        "FTS"
    } else {
        "simple search"
    };
    rsx! {
        div { class: "drawer-search",
            input {
                class: "search-input",
                r#type: "text",
                placeholder: "Search messages…",
                value: "{query}",
                oninput: move |event| query.set(event.value()),
                onkeydown: move |event| {
                    if event.key() == Key::Enter {
                        let q = query().trim().to_owned();
                        if !q.is_empty() {
                            bridge::send_body(ClientBody::SearchSessions { q });
                        }
                    }
                },
            }
            button {
                class: "btn drawer-new",
                r#type: "button",
                onclick: move |_| {
                    let q = query().trim().to_owned();
                    if !q.is_empty() {
                        bridge::send_body(ClientBody::SearchSessions { q });
                    }
                },
                "Search"
            }
            if searched {
                span { class: "search-note", "{fts_note}" }
                if hits.is_empty() {
                    div { class: "search-empty", "No matches" }
                }
                for (session_id, message_id, title, snippet) in hits {
                    button {
                        key: "{message_id}",
                        class: "search-hit",
                        r#type: "button",
                        onclick: move |_| {
                            app.write()
                                .jump_to_message(&session_id, &message_id);
                            bridge::send_body(ClientBody::SelectSession {
                                session_id: session_id.clone(),
                            });
                            bridge::save_view_pref(View::Chat.as_pref());
                            view.set(View::Chat);
                            overlay.set(Overlay::None);
                        },
                        span { class: "search-hit-title", "{title}" }
                        span { class: "search-snippet", "{snippet}" }
                    }
                }
            }
        }
    }
}

#[component]
fn ProjectSwitcher(app: Signal<AppModel>, mut overlay: Signal<Overlay>) -> Element {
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
    let confirm = use_signal(|| None::<String>);
    rsx! {
        button {
            class: "project-row",
            r#type: "button",
            onclick: move |_| expanded.set(!expanded()),
            span { class: "session-title", "{active_name}" }
            span { class: "model-chevron",
                if expanded() {
                    Icon { name: IconName::ChevronUp, size: 14 }
                } else {
                    Icon { name: IconName::ChevronDown, size: 14 }
                }
            }
        }
        button {
            class: "btn drawer-new",
            r#type: "button",
            onclick: move |_| overlay.set(Overlay::NewProject),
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
                Icon { name: IconName::Close, size: 16 }
                if deleting {
                    "?"
                }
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
    let current_title = session.title.clone();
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
    let mut editing = use_signal(|| false);
    let mut rename_text = use_signal(String::new);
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
            if editing() {
                SessionRenameEditor {
                    session_id: session.id.clone(),
                    rename_text,
                    editing,
                }
            } else {
                span { class: "session-title", "{session.title}" }
                span { class: "session-sub", "{session.model_id}" }
                button {
                    class: "session-del",
                    r#type: "button",
                    title: "Rename chat",
                    onclick: move |event| {
                        event.stop_propagation();
                        rename_text.set(current_title.clone());
                        editing.set(true);
                    },
                    "✎"
                }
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
                    if deleting {
                        "Delete?"
                    } else {
                        Icon { name: IconName::Close, size: 16 }
                    }
                }
            }
        }
    }
}

/// Inline rename editor for one drawer session row: Save (or Enter) sends
/// `RenameSession`; clicks stop propagation so editing never selects the
/// row (which would close the drawer).
#[component]
fn SessionRenameEditor(
    session_id: String,
    mut rename_text: Signal<String>,
    mut editing: Signal<bool>,
) -> Element {
    let enter_id = session_id.clone();
    let save_id = session_id.clone();
    rsx! {
        input {
            class: "session-rename-input",
            r#type: "text",
            value: "{rename_text}",
            onclick: move |event| event.stop_propagation(),
            oninput: move |event| rename_text.set(event.value()),
            onkeydown: move |event| {
                if event.key() == Key::Enter {
                    let title = rename_text().trim().to_owned();
                    if !title.is_empty() {
                        bridge::send_body(ClientBody::RenameSession {
                            session_id: enter_id.clone(),
                            title,
                        });
                    }
                    editing.set(false);
                }
            },
        }
        button {
            class: "btn ghost",
            r#type: "button",
            title: "Save name",
            onclick: move |event| {
                event.stop_propagation();
                let title = rename_text().trim().to_owned();
                if !title.is_empty() {
                    bridge::send_body(ClientBody::RenameSession {
                        session_id: save_id.clone(),
                        title,
                    });
                }
                editing.set(false);
            },
            "Save"
        }
        button {
            class: "btn ghost",
            r#type: "button",
            title: "Cancel rename",
            onclick: move |event| {
                event.stop_propagation();
                editing.set(false);
            },
            "Cancel"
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
                "Orchestrator Mode"
            }
            button {
                class: "drawer-link",
                r#type: "button",
                onclick: move |_| overlay.set(Overlay::Table),
                "Table Mode · مێزە"
            }
            button {
                class: "drawer-link",
                r#type: "button",
                onclick: move |_| {
                    bridge::send_body(ClientBody::ListLocalPorts);
                    overlay.set(Overlay::Preview);
                },
                "Local Preview"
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
                    span { class: "update-dot" }
                }
            }
            span { class: "sha-badge", "ui {BUILD_SHA} · daemon {daemon_sha}" }
        }
    }
}

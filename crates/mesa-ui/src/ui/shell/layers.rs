//! The shell's transient layers: header popovers and long-press action
//! sheets. Mounted once by `App`, above every tab.

use dioxus::prelude::*;
use mesa_proto::{ClientBody, SessionSummary};

use crate::bridge;
use crate::model::AppModel;
use crate::ui::kit::sheet::{SheetFrame, SheetSize};
use crate::ui::kit::{ActionRow, ActionSheet, Band, ListRow, PopAnchor, PopGap, Popover, Tone};
use crate::ui::shell::nav::{ActionTarget, Nav, Popup, View};
use crate::ui::shell::overlay::Overlay;
use crate::ui::terminal::terminal_view::restart_shell;

/// How many recent chats the sessions popover lists.
const RECENT_COUNT: usize = 5;

#[component]
pub fn Layers(app: Signal<AppModel>, overlay: Signal<Overlay>) -> Element {
    let nav = use_context::<Nav>();
    rsx! {
        match (nav.popup)() {
            Popup::None => rsx! {},
            Popup::Sessions => rsx! { SessionsPopover { app } },
            Popup::Projects => rsx! { ProjectsPopover { app, overlay } },
            Popup::FilesMenu => rsx! { FilesMenu { app, overlay } },
            Popup::TerminalMenu => rsx! { TerminalMenu { overlay } },
            Popup::ChatMenu => rsx! { ChatMenu { app, overlay } },
        }
        if let Some(target) = (nav.action)() {
            ActionLayer { app, overlay, target }
        }
    }
}

/// Close whatever popover is open.
fn close_popup(nav: Nav) {
    let mut popup = nav.popup;
    popup.set(Popup::None);
}

/// Close the open action sheet.
fn close_action(nav: Nav) {
    let mut action = nav.action;
    action.set(None);
}

/// The id and title of the active chat, when there is one.
fn active_chat(app: Signal<AppModel>) -> Option<(String, String)> {
    app.read()
        .active_session()
        .map(|row| (row.id.clone(), row.title.clone()))
}

#[component]
fn SessionsPopover(app: Signal<AppModel>) -> Element {
    let nav = use_context::<Nav>();
    let active = app.read().active_session_id.clone();
    let rows: Vec<SessionSummary> = app
        .read()
        .visible_sessions()
        .into_iter()
        .take(RECENT_COUNT)
        .collect();
    let project = app.read().active_project_name();
    let title = if project.is_empty() {
        "Chats".to_owned()
    } else {
        format!("Chats in {project}")
    };
    rsx! {
        Popover {
            anchor: PopAnchor::TopLeft,
            tone: Tone::Sky,
            back: Tone::Sage,
            band: Band::Dots,
            title,
            on_close: move |_| close_popup(nav),
            for session in rows {
                {
                    let id = session.id.clone();
                    let is_active = active.as_deref() == Some(session.id.as_str());
                    rsx! {
                        ListRow {
                            key: "{session.id}",
                            title: session.title.clone(),
                            sub: String::new(),
                            trailing: String::new(),
                            busy: false,
                            active: is_active,
                            on_tap: move |_| {
                                bridge::send_body(ClientBody::SelectSession {
                                    session_id: id.clone(),
                                });
                                nav.select(app, View::Chat);
                            },
                            on_long: move |_| {},
                        }
                    }
                }
            }
            PopGap {}
            ActionRow {
                label: "New chat".to_owned(),
                danger: false,
                on_tap: move |_| {
                    bridge::send_body(ClientBody::SelectSession {
                        session_id: String::new(),
                    });
                    nav.select(app, View::Chat);
                },
            }
        }
    }
}

#[component]
fn ProjectsPopover(app: Signal<AppModel>, mut overlay: Signal<Overlay>) -> Element {
    let nav = use_context::<Nav>();
    let active = app.read().active_project_id.clone();
    let rows: Vec<(String, String)> = app
        .read()
        .projects
        .iter()
        .map(|project| (project.id.clone(), project.name.clone()))
        .collect();
    rsx! {
        Popover {
            anchor: PopAnchor::TopLeft,
            tone: Tone::Sage,
            back: Tone::Butter,
            band: Band::Lines,
            title: "Projects".to_owned(),
            on_close: move |_| close_popup(nav),
            for (id, name) in rows {
                {
                    let is_active = active.as_deref() == Some(id.as_str());
                    rsx! {
                        ListRow {
                            key: "{id}",
                            title: name,
                            sub: String::new(),
                            trailing: String::new(),
                            busy: false,
                            active: is_active,
                            on_tap: move |_| {
                                app.read().switch_project(&id);
                                close_popup(nav);
                            },
                            on_long: move |_| {},
                        }
                    }
                }
            }
            PopGap {}
            ActionRow {
                label: "New project".to_owned(),
                danger: false,
                on_tap: move |_| {
                    close_popup(nav);
                    overlay.set(Overlay::NewProject);
                },
            }
        }
    }
}

#[component]
fn FilesMenu(mut app: Signal<AppModel>, mut overlay: Signal<Overlay>) -> Element {
    let nav = use_context::<Nav>();
    let show_hidden = app.read().files_show_hidden;
    let hidden_label = if show_hidden {
        "Hide dotfiles"
    } else {
        "Show dotfiles"
    };
    rsx! {
        Popover {
            anchor: PopAnchor::TopRight,
            tone: Tone::Lilac,
            back: Tone::Sage,
            band: Band::Dots,
            title: "Files".to_owned(),
            on_close: move |_| close_popup(nav),
            ActionRow {
                label: hidden_label.to_owned(),
                danger: false,
                on_tap: move |_| {
                    let target = app.read().files_rel.clone();
                    app.write().files_show_hidden = !show_hidden;
                    app.read().list_dir(&target);
                    close_popup(nav);
                },
            }
            ActionRow {
                label: "Refresh".to_owned(),
                danger: false,
                on_tap: move |_| {
                    let target = app.read().files_rel.clone();
                    app.read().list_dir(&target);
                    close_popup(nav);
                },
            }
            PopGap {}
            ActionRow {
                label: "Git".to_owned(),
                danger: false,
                on_tap: move |_| {
                    close_popup(nav);
                    overlay.set(Overlay::Git);
                },
            }
            ActionRow {
                label: "Local preview".to_owned(),
                danger: false,
                on_tap: move |_| {
                    bridge::send_body(ClientBody::ListLocalPorts);
                    close_popup(nav);
                    overlay.set(Overlay::Preview);
                },
            }
            ActionRow {
                label: "Draft UI".to_owned(),
                danger: false,
                on_tap: move |_| {
                    if let Some(pid) = app.read().active_project_id.clone() {
                        bridge::send_body(ClientBody::DetectUiDraft { project_id: pid });
                    }
                    close_popup(nav);
                    overlay.set(Overlay::UiDraft);
                },
            }
        }
    }
}

#[component]
fn TerminalMenu(mut overlay: Signal<Overlay>) -> Element {
    let nav = use_context::<Nav>();
    rsx! {
        Popover {
            anchor: PopAnchor::TopRight,
            tone: Tone::Sage,
            back: Tone::Clay,
            band: Band::Stripes,
            title: "Terminal".to_owned(),
            on_close: move |_| close_popup(nav),
            ActionRow {
                label: "Restart shell".to_owned(),
                danger: false,
                on_tap: move |_| {
                    restart_shell();
                    close_popup(nav);
                },
            }
            ActionRow {
                label: "Install / resume Ubuntu".to_owned(),
                danger: false,
                on_tap: move |_| {
                    bridge::send_body(ClientBody::InstallUbuntuRootfs { force: false });
                    close_popup(nav);
                },
            }
            ActionRow {
                label: "Install tools".to_owned(),
                danger: false,
                on_tap: move |_| {
                    bridge::send_body(ClientBody::BootstrapToolchain);
                    close_popup(nav);
                },
            }
            PopGap {}
            ActionRow {
                label: "Diagnostics".to_owned(),
                danger: false,
                on_tap: move |_| {
                    close_popup(nav);
                    overlay.set(Overlay::Diagnostics);
                },
            }
        }
    }
}

#[component]
fn ChatMenu(app: Signal<AppModel>, mut overlay: Signal<Overlay>) -> Element {
    let nav = use_context::<Nav>();
    let Some((id, title)) = active_chat(app) else {
        return rsx! {};
    };
    let export_id = id.clone();
    let rename = (id.clone(), title.clone());
    let delete = (id, title);
    rsx! {
        Popover {
            anchor: PopAnchor::TopRight,
            tone: Tone::Clay,
            back: Tone::Sky,
            band: Band::Stripes,
            title: "This chat".to_owned(),
            on_close: move |_| close_popup(nav),
            ActionRow {
                label: "Mesa Assistant".to_owned(),
                danger: false,
                on_tap: move |_| {
                    close_popup(nav);
                    overlay.set(Overlay::Assistant);
                },
            }
            ActionRow {
                label: "Rename".to_owned(),
                danger: false,
                on_tap: move |_| {
                    close_popup(nav);
                    let mut action = nav.action;
                    action.set(Some(ActionTarget::RenameSession {
                        id: rename.0.clone(),
                        title: rename.1.clone(),
                    }));
                },
            }
            ActionRow {
                label: "Export .md".to_owned(),
                danger: false,
                on_tap: move |_| {
                    bridge::send_body(ClientBody::ExportSession {
                        session_id: export_id.clone(),
                    });
                    close_popup(nav);
                },
            }
            PopGap {}
            ActionRow {
                label: "Delete chat".to_owned(),
                danger: true,
                on_tap: move |_| {
                    close_popup(nav);
                    let mut action = nav.action;
                    action.set(Some(ActionTarget::DeleteSession {
                        id: delete.0.clone(),
                        title: delete.1.clone(),
                    }));
                },
            }
        }
    }
}

/// Renders the action sheet (or rename sheet) for one long-press target.
#[component]
fn ActionLayer(app: Signal<AppModel>, overlay: Signal<Overlay>, target: ActionTarget) -> Element {
    match target {
        ActionTarget::Session { id, title } => rsx! { SessionActions { id, title } },
        ActionTarget::RenameSession { id, title } => rsx! { RenameSheet { id, title } },
        ActionTarget::DeleteSession { id, title } => rsx! { DeleteSessionSheet { id, title } },
        ActionTarget::Project { id, name } => rsx! { ProjectActions { app, overlay, id, name } },
        ActionTarget::DeleteProject { id, name } => rsx! { DeleteProjectSheet { id, name } },
    }
}

#[component]
fn SessionActions(id: String, title: String) -> Element {
    let nav = use_context::<Nav>();
    let rename = (id.clone(), title.clone());
    let delete = (id.clone(), title.clone());
    rsx! {
        ActionSheet { title, on_close: move |_| close_action(nav),
            ActionRow {
                label: "Rename".to_owned(),
                danger: false,
                on_tap: move |_| {
                    let mut action = nav.action;
                    action.set(Some(ActionTarget::RenameSession {
                        id: rename.0.clone(),
                        title: rename.1.clone(),
                    }));
                },
            }
            ActionRow {
                label: "Export .md".to_owned(),
                danger: false,
                on_tap: move |_| {
                    bridge::send_body(ClientBody::ExportSession {
                        session_id: id.clone(),
                    });
                    close_action(nav);
                },
            }
            ActionRow {
                label: "Delete".to_owned(),
                danger: true,
                on_tap: move |_| {
                    let mut action = nav.action;
                    action.set(Some(ActionTarget::DeleteSession {
                        id: delete.0.clone(),
                        title: delete.1.clone(),
                    }));
                },
            }
        }
    }
}

/// A small sheet with one text field; ✓ saves the new chat title.
#[component]
fn RenameSheet(id: String, title: String) -> Element {
    let nav = use_context::<Nav>();
    let mut text = use_signal(|| title.clone());
    let save_id = id.clone();
    let save = move |_: ()| {
        let name = text().trim().to_owned();
        if !name.is_empty() {
            bridge::send_body(ClientBody::RenameSession {
                session_id: save_id.clone(),
                title: name,
            });
        }
        close_action(nav);
    };
    rsx! {
        SheetFrame {
            title: "Rename chat".to_owned(),
            size: SheetSize::Auto,
            confirm: true,
            on_close: move |_| close_action(nav),
            on_confirm: save,
            input {
                class: "text-input",
                r#type: "text",
                value: "{text}",
                oninput: move |event| text.set(event.value()),
            }
        }
    }
}

#[component]
fn DeleteSessionSheet(id: String, title: String) -> Element {
    let nav = use_context::<Nav>();
    let heading = format!("Delete “{title}”?");
    rsx! {
        ActionSheet { title: heading, on_close: move |_| close_action(nav),
            ActionRow {
                label: "Delete chat".to_owned(),
                danger: true,
                on_tap: move |_| {
                    bridge::send_body(ClientBody::DeleteSession {
                        session_id: id.clone(),
                    });
                    close_action(nav);
                },
            }
        }
    }
}

#[component]
fn ProjectActions(
    app: Signal<AppModel>,
    mut overlay: Signal<Overlay>,
    id: String,
    name: String,
) -> Element {
    let nav = use_context::<Nav>();
    let git_id = id.clone();
    let draft_id = id.clone();
    let files_id = id.clone();
    let remove = (id, name.clone());
    rsx! {
        ActionSheet { title: name, on_close: move |_| close_action(nav),
            ActionRow {
                label: "Browse files".to_owned(),
                danger: false,
                on_tap: move |_| {
                    app.read().switch_project(&files_id);
                    close_action(nav);
                    nav.select(app, View::Files);
                },
            }
            ActionRow {
                label: "Draft UI".to_owned(),
                danger: false,
                on_tap: move |_| {
                    app.read().switch_project(&draft_id);
                    bridge::send_body(ClientBody::DetectUiDraft {
                        project_id: draft_id.clone(),
                    });
                    close_action(nav);
                    overlay.set(Overlay::UiDraft);
                },
            }
            ActionRow {
                label: "Git".to_owned(),
                danger: false,
                on_tap: move |_| {
                    app.read().switch_project(&git_id);
                    close_action(nav);
                    overlay.set(Overlay::Git);
                },
            }
            ActionRow {
                label: "Remove…".to_owned(),
                danger: true,
                on_tap: move |_| {
                    let mut action = nav.action;
                    action.set(Some(ActionTarget::DeleteProject {
                        id: remove.0.clone(),
                        name: remove.1.clone(),
                    }));
                },
            }
        }
    }
}

#[component]
fn DeleteProjectSheet(id: String, name: String) -> Element {
    let nav = use_context::<Nav>();
    let keep_id = id.clone();
    let heading = format!("Remove “{name}”?");
    rsx! {
        ActionSheet { title: heading, on_close: move |_| close_action(nav),
            ActionRow {
                label: "Remove from Mesa, keep files".to_owned(),
                danger: false,
                on_tap: move |_| {
                    bridge::send_body(ClientBody::DeleteProject {
                        project_id: keep_id.clone(),
                        delete_files: false,
                    });
                    close_action(nav);
                },
            }
            ActionRow {
                label: "Delete project files too".to_owned(),
                danger: true,
                on_tap: move |_| {
                    bridge::send_body(ClientBody::DeleteProject {
                        project_id: id.clone(),
                        delete_files: true,
                    });
                    close_action(nav);
                },
            }
        }
    }
}

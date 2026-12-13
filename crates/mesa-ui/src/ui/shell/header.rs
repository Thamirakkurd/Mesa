//! Slim top bar whose contents follow the active tab.
//!
//! Chat: session title (opens the sessions popover), new chat, actions.
//! Files: project name (opens the project popover), search, actions.
//! Terminal: title with the Ubuntu status, restart, actions.
//! Menu: the Mesa mark, or a back arrow and page title when a page is open.

use dioxus::prelude::*;
use mesa_proto::ClientBody;

use crate::bridge;
use crate::model::AppModel;
use crate::ui::kit::icons::{Icon, IconName};
use crate::ui::shell::nav::{MenuRoute, Nav, Popup, View};
use crate::ui::shell::overlay::Overlay;
use crate::ui::terminal::terminal_view::{restart_shell, stage_label};

#[component]
pub fn Header(
    app: Signal<AppModel>,
    files_search: Signal<bool>,
    overlay: Signal<Overlay>,
) -> Element {
    let nav = use_context::<Nav>();
    match (nav.view)() {
        View::Chat => rsx! { ChatHeader { app } },
        View::Files => rsx! { FilesHeader { app, files_search, overlay } },
        View::Terminal => rsx! { TerminalHeader { app } },
        View::Menu => rsx! { MenuHeader { app } },
    }
}

/// A title button with a trailing chevron that opens `popup`.
#[component]
fn TitleButton(title: String, sub: String, popup: Popup) -> Element {
    let nav = use_context::<Nav>();
    rsx! {
        button {
            class: "head-title",
            r#type: "button",
            onclick: move |_| {
                let mut layer = nav.popup;
                layer.set(popup);
            },
            span { class: "head-title-text",
                span { class: "head-title-main", "{title}" }
                if !sub.is_empty() {
                    if popup == Popup::Sessions {
                        span { class: "tag head-tag", "{sub}" }
                    } else {
                        span { class: "head-sub", "{sub}" }
                    }
                }
            }
            span { class: "head-chev", Icon { name: IconName::ChevronDown, size: 14 } }
        }
    }
}

/// An icon-only header action.
#[component]
fn HeadButton(icon: IconName, title: String, on_tap: EventHandler<()>) -> Element {
    rsx! {
        button {
            class: "icon-btn",
            r#type: "button",
            title: "{title}",
            onclick: move |_| on_tap.call(()),
            Icon { name: icon, size: 24 }
        }
    }
}

#[component]
fn ChatHeader(app: Signal<AppModel>) -> Element {
    let nav = use_context::<Nav>();
    let (title, has_session, pilot_active, project) = {
        let model = app.read();
        let session = model.active_session();
        (
            session.map_or_else(|| "New chat".to_owned(), |row| row.title.clone()),
            session.is_some(),
            model.pilot_active,
            model.active_project_name(),
        )
    };
    rsx! {
        header { class: "topbar",
            // The empty chat shows the project as its own chip, so the
            // header only carries it once a chat exists.
            TitleButton {
                title,
                sub: if has_session { project } else { String::new() },
                popup: Popup::Sessions,
            }
            div { class: "head-actions",
                if pilot_active {
                    button {
                        class: "pilot-pill",
                        r#type: "button",
                        title: "Stop pilot automation",
                        onclick: move |_| bridge::send_body(ClientBody::StopPilot),
                        span { class: "pilot-dot" }
                        span { class: "pilot-label", "Pilot" }
                    }
                }
                HeadButton {
                    icon: IconName::Edit,
                    title: "New chat".to_owned(),
                    on_tap: move |_| {
                        bridge::send_body(ClientBody::SelectSession {
                            session_id: String::new(),
                        });
                        nav.select(app, View::Chat);
                    },
                }
                if has_session {
                    HeadButton {
                        icon: IconName::More,
                        title: "Chat actions".to_owned(),
                        on_tap: move |_| {
                            let mut layer = nav.popup;
                            layer.set(Popup::ChatMenu);
                        },
                    }
                }
            }
        }
    }
}

#[component]
fn FilesHeader(
    app: Signal<AppModel>,
    mut files_search: Signal<bool>,
    mut overlay: Signal<Overlay>,
) -> Element {
    let nav = use_context::<Nav>();
    let has_project = app.read().active_project_id.is_some();
    let title = if has_project {
        app.read().active_project_name()
    } else {
        "Files".to_owned()
    };
    let file_open = app.read().files_file.is_some();
    rsx! {
        header { class: "topbar",
            if has_project {
                TitleButton { title, sub: String::new(), popup: Popup::Projects }
            } else {
                div { class: "head-title static",
                    span { class: "head-title-text",
                        span { class: "head-title-main", "{title}" }
                    }
                }
            }
            if has_project && !file_open {
                div { class: "head-actions",
                    HeadButton {
                        icon: IconName::Phone,
                        title: "Draft UI".to_owned(),
                        on_tap: move |_| {
                            if let Some(pid) = app.read().active_project_id.clone() {
                                bridge::send_body(ClientBody::DetectUiDraft { project_id: pid });
                            }
                            overlay.set(Overlay::UiDraft);
                        },
                    }
                    HeadButton {
                        icon: IconName::Commit,
                        title: "Commit and push".to_owned(),
                        on_tap: move |_| overlay.set(Overlay::Commit),
                    }
                    HeadButton {
                        icon: IconName::Tag,
                        title: "Tag and release".to_owned(),
                        on_tap: move |_| overlay.set(Overlay::Release),
                    }
                    HeadButton {
                        icon: IconName::Download,
                        title: "Get code".to_owned(),
                        on_tap: move |_| overlay.set(Overlay::GetCode),
                    }
                    HeadButton {
                        icon: IconName::Search,
                        title: "Filter files".to_owned(),
                        on_tap: move |_| files_search.set(!files_search()),
                    }
                    HeadButton {
                        icon: IconName::More,
                        title: "Files actions".to_owned(),
                        on_tap: move |_| {
                            let mut layer = nav.popup;
                            layer.set(Popup::FilesMenu);
                        },
                    }
                }
            }
        }
    }
}

#[component]
fn TerminalHeader(app: Signal<AppModel>) -> Element {
    let nav = use_context::<Nav>();
    let sub = {
        let rootfs = app.read().rootfs.clone();
        format!("Ubuntu {} · {}", rootfs.version, stage_label(rootfs.stage))
    };
    rsx! {
        header { class: "topbar",
            div { class: "head-title static",
                span { class: "head-title-text",
                    span { class: "head-title-main", "Terminal" }
                    span { class: "head-sub", "{sub}" }
                }
            }
            div { class: "head-actions",
                HeadButton {
                    icon: IconName::Retry,
                    title: "Restart shell".to_owned(),
                    on_tap: move |_| restart_shell(),
                }
                HeadButton {
                    icon: IconName::More,
                    title: "Terminal actions".to_owned(),
                    on_tap: move |_| {
                        let mut layer = nav.popup;
                        layer.set(Popup::TerminalMenu);
                    },
                }
            }
        }
    }
}

#[component]
fn MenuHeader(app: Signal<AppModel>) -> Element {
    let nav = use_context::<Nav>();
    let top = nav.route.read().last().copied().unwrap_or(MenuRoute::Home);
    let is_dev = app.read().is_dev_flavor;
    let page_title = match top {
        MenuRoute::Home => "",
        MenuRoute::Settings => "Settings",
        MenuRoute::Page(page) => page.title(),
    };
    rsx! {
        header { class: "topbar",
            if top == MenuRoute::Home {
                div { class: "head-title static",
                    span { class: "head-mark", Icon { name: IconName::Mark, size: 22 } }
                    span { class: "head-title-text",
                        span { class: "head-title-main", "Mesa" }
                    }
                    if is_dev {
                        span { class: "dev-badge", "DEV" }
                    }
                }
                div { class: "head-actions",
                    HeadButton {
                        icon: IconName::Settings,
                        title: "Settings".to_owned(),
                        on_tap: move |_| {
                            let mut route = nav.route;
                            route.write().push(MenuRoute::Settings);
                        },
                    }
                }
            } else {
                HeadButton {
                    icon: IconName::Back,
                    title: "Back".to_owned(),
                    on_tap: move |_| {
                        nav.pop_route();
                    },
                }
                div { class: "head-title static centered",
                    span { class: "head-title-text",
                        span { class: "head-title-main", "{page_title}" }
                    }
                }
                span { class: "head-gap" }
            }
        }
    }
}

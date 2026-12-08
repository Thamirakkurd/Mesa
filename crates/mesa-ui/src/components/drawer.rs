//! Navigation drawer: session switching plus entry points to settings and diagnostics.

use dioxus::prelude::*;
use mesa_proto::{ClientBody, SessionSummary};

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
        .sessions
        .iter()
        .map(|session| {
            let is_active = active.as_deref() == Some(session.id.as_str());
            (session.clone(), is_active)
        })
        .collect();
    let confirm = use_signal(|| None::<String>);
    rsx! {
        div {
            class: "scrim",
            onclick: move |_| overlay.set(Overlay::None),
        }
        aside { class: "drawer",
            div { class: "drawer-head", "Mesa" }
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
                onclick: move |_| overlay.set(Overlay::Diagnostics),
                "Diagnostics"
            }
            span { class: "sha-badge", "ui {BUILD_SHA} · daemon {daemon_sha}" }
        }
    }
}

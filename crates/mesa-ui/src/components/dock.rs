//! Fixed four-icon dock above the bottom gesture inset.
//!
//! Pointer physics (long-press / scrub detection) lives in mesa-bridge.js;
//! this component owns all visual state. The sliding pill is moved with
//! `transform: translate3d` via a CSS custom property set from Rust, and the
//! long-press label/card are Rust-rendered overlays.

use dioxus::prelude::*;
use mesa_proto::ClientBody;

use crate::app_model::AppModel;
use crate::bridge::{self, DockGesture, DockGestureKind};
use crate::components::header::View;
use crate::components::overlay::Overlay;

/// Dock tab under the finger during a scrub (Rust-owned gesture state).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct DockScrub {
    pub view: View,
}

fn icon_path(view: View) -> &'static str {
    match view {
        View::Chat => "M4 5h16v11H9l-5 4V5z",
        View::Projects => "M4 5h7l2 2h9v11H4z",
        View::Terminal => "M5 6l4 4-4 4M12 14h7",
        View::Files => "M6 3h8l4 4v14H6zM14 3v4h4",
    }
}

fn select_view(view: Signal<View>, overlay: Signal<Overlay>, target: View) {
    view.set(target);
    overlay.set(Overlay::None);
}

fn dock_index(view: View, app: &AppModel) -> usize {
    let files_hidden = !View::files_available(app);
    View::ALL
        .iter()
        .enumerate()
        .filter(|(_, v)| !files_hidden || **v != View::Files)
        .position(|(_, v)| *v == view)
        .unwrap_or(0)
}

fn parse_tab(tab: &str) -> Option<View> {
    match tab {
        "chat" => Some(View::Chat),
        "projects" => Some(View::Projects),
        "terminal" => Some(View::Terminal),
        "files" => Some(View::Files),
        _ => None,
    }
}

/// High-contrast label pill floating above the finger during scrub/long-press.
#[component]
fn DockLabel(view: View) -> Element {
    rsx! {
        div { class: "dock-label", "{view.label()}" }
    }
}

/// Elevated recent-sessions card for a long-pressed Chat/Terminal dock icon.
#[component]
fn DockSessionCard(
    app: Signal<AppModel>,
    view: Signal<View>,
    overlay: Signal<Overlay>,
    tab: View,
) -> Element {
    let (running, unread, sessions, active_id) = {
        let model = app.read();
        (
            model.running_session_ids(),
            model.unread_session_ids.clone(),
            model
                .visible_sessions()
                .into_iter()
                .take(6)
                .collect::<Vec<_>>(),
            model.active_session_id.clone(),
        )
    };
    rsx! {
        div { class: "dock-card-wrap",
            div { class: "dock-card-scrim", onclick: move |_| overlay.set(Overlay::None) }
            div { class: "dock-card",
                for session in sessions.iter() {
                    {
                        let id = session.id.clone();
                        let title = session.title.clone();
                        let is_running = running.contains(&id);
                        let is_unread = unread.contains(&id);
                        let is_active = active_id.as_deref() == Some(id.as_str());
                        let row_id = id.clone();
                        rsx! {
                            button {
                                key: "{id}",
                                class: if is_active { "dock-card-row is-active press" } else { "dock-card-row press" },
                                onclick: move |_| {
                                    bridge::send_body(ClientBody::SelectSession {
                                        session_id: row_id.clone(),
                                    });
                                    match tab {
                                        View::Terminal => {}
                                        _ => view.set(View::Chat),
                                    }
                                    overlay.set(Overlay::None);
                                },
                                if is_running {
                                    span { class: "dock-spinner", aria_hidden: "true" }
                                } else if is_unread {
                                    span { class: "dock-unread-dot", aria_hidden: "true" }
                                }
                                span { class: "dock-card-title", "{title}" }
                                if is_unread {
                                    span { class: "dock-card-unread", "Unread" }
                                }
                            }
                        }
                    }
                }
                button {
                    class: "dock-card-new press",
                    onclick: move |_| {
                        bridge::send_body(ClientBody::SelectSession {
                            session_id: String::new(),
                        });
                        if tab == View::Terminal {
                            let (cols, rows) = bridge::term_size();
                            bridge::send_body(ClientBody::SpawnShell {
                                stream_id: mesa_proto::SHELL_STREAM_ID,
                                cols,
                                rows,
                                no_seccomp: false,
                            });
                        }
                        view.set(tab);
                        overlay.set(Overlay::None);
                    },
                    "+ New session"
                }
            }
        }
    }
}

/// Fixed dock shown on every tab.
#[component]
pub fn Dock(app: Signal<AppModel>, view: Signal<View>, overlay: Signal<Overlay>) -> Element {
    let mut scrub = use_signal(|| None::<DockScrub>);
    let mut long_tab = use_signal(|| None::<View>);
    let installed = use_signal(|| false);
    if !installed() {
        installed.set(true);
        let mut scrub_install = scrub;
        let mut long_install = long_tab;
        let mut overlay_install = overlay;
        let mut view_install = view;
        // Bridge pushes detected gestures; Rust keeps every bit of state.
        bridge::install_dock_callbacks(move |gesture: DockGesture| {
            let Some(target) = parse_tab(&gesture.tab) else {
                long_install.set(None);
                scrub_install.set(None);
                return;
            };
            match gesture.kind {
                DockGestureKind::LongPress => {
                    long_install.set(Some(target));
                    scrub_install.set(Some(DockScrub { view: target }));
                    if target == View::Chat || target == View::Terminal {
                        overlay_install.set(Overlay::DockSessions);
                    }
                }
                DockGestureKind::Scrub => {
                    scrub_install.set(Some(DockScrub { view: target }));
                }
                DockGestureKind::Release => {
                    let was = scrub_install.read().map(|s| s.view);
                    let _ = was;
                    // Release commits the scrubbed tab when one was tracked,
                    // otherwise it is a plain tap handled by the button.
                    if let Some(current) = scrub_install.read().map(|s| s.view) {
                        if long_install.read().is_none() {
                            view_install.set(current);
                        }
                    }
                    scrub_install.set(None);
                    // Keep the long-press card open until an explicit close;
                    // only the label pill follows the finger.
                }
            }
        });
    }
    let current = view();
    let files_hidden = !View::files_available(&app.read());
    let index = {
        let guard = app.read();
        dock_index(current, &guard)
    };
    let pill_style = format!("--dock-index: {index};");
    let scrub_view = scrub.read().map(|s| s.view);
    let pressed_tab = long_tab.read();
    rsx! {
        nav {
            class: "dock",
            style: "{pill_style}",
            "data-dock": "true",
            div { class: "dock-pill-track", aria_hidden: "true",
                div { class: "dock-pill" }
            }
            for tab in View::ALL.iter().copied() {
                if tab != View::Files || !files_hidden {
                    {
                        let label = tab.label();
                        let is_current = tab == current;
                        let is_scrubbed = scrub_view == Some(tab);
                        let path = icon_path(tab);
                        let tap_tab = tab;
                        rsx! {
                            button {
                                key: "{tab.pref()}",
                                class: if is_current { "dock-btn is-active press" } else if is_scrubbed { "dock-btn is-scrub press" } else { "dock-btn press" },
                                "data-tab": "{tab.pref()}",
                                "data-long-tab": "{tab.pref()}",
                                aria_label: "{label}",
                                aria_current: if is_current { "true" } else { "false" },
                                onclick: move |_| select_view(view, overlay, tap_tab),
                                svg {
                                    class: "dock-icon",
                                    view_box: "0 0 24 24",
                                    fill: "none",
                                    stroke: "currentColor",
                                    stroke_width: "1.8",
                                    stroke_linecap: "round",
                                    stroke_linejoin: "round",
                                    aria_hidden: "true",
                                    path { d: "{path}" }
                                }
                                span { class: "dock-btn-label", "{label}" }
                            }
                        }
                    }
                }
            }
            if let Some(tab) = scrub_view {
                DockLabel { view: tab }
            }
            if overlay() == Overlay::DockSessions {
                if let Some(tab) = pressed_tab {
                    DockSessionCard { app, view, overlay, tab }
                }
            }
        }
    }
}

//! Floating chrome: drawer button, centered title and per-view capsule.
//!
//! The run-mode trigger now lives in the Composer (see `composer.rs`), so this
//! module no longer mounts the model picker or the mode toggle.

use dioxus::prelude::*;
use mesa_proto::ClientBody;

use crate::app_model::AppModel;
use crate::bridge;
use crate::components::overlay::Overlay;

/// Top-level tabs. Order is the dock order and the swipe-paging order.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum View {
    #[default]
    Chat,
    Projects,
    Terminal,
    Files,
}

impl View {
    pub const ALL: [View; 4] = [View::Chat, View::Projects, View::Terminal, View::Files];

    pub fn pref(self) -> &'static str {
        match self {
            View::Chat => "chat",
            View::Projects => "projects",
            View::Terminal => "terminal",
            View::Files => "files",
        }
    }

    pub fn from_pref(pref: &str) -> View {
        match pref {
            "projects" => View::Projects,
            "terminal" => View::Terminal,
            "files" => View::Files,
            _ => View::Chat,
        }
    }

    /// Files is only offered for non-General projects (see `App` shell).
    pub fn files_available(app: &AppModel) -> bool {
        app.active_project_id.is_some()
    }

    fn available(self, app: &AppModel) -> bool {
        self != View::Files || Self::files_available(app)
    }

    /// Next tab in dock order, wrapping and skipping hidden tabs.
    pub fn next(self, app: &AppModel) -> View {
        self.step(app, 1)
    }

    /// Previous tab in dock order, wrapping and skipping hidden tabs.
    pub fn prev(self, app: &AppModel) -> View {
        self.step(app, -1)
    }

    fn step(self, app: &AppModel, delta: i32) -> View {
        let n = Self::ALL.len() as i32;
        let mut idx = Self::ALL.iter().position(|v| *v == self).unwrap_or(0) as i32;
        for _ in 0..n {
            idx = (idx + delta).rem_euclid(n);
            let candidate = Self::ALL[idx as usize];
            if candidate.available(app) {
                return candidate;
            }
        }
        self
    }

    pub fn label(self) -> &'static str {
        match self {
            View::Chat => "Chat",
            View::Projects => "Projects",
            View::Terminal => "Terminal",
            View::Files => "Files",
        }
    }

    pub fn icon(self) -> &'static str {
        match self {
            View::Chat => "M4 5h16v11H9l-5 4V5z",
            View::Projects => "M4 5h7l2 2h9v11H4z",
            View::Terminal => "M5 6l4 4-4 4M12 14h7",
            View::Files => "M6 3h8l4 4v14H6zM14 3v4h4",
        }
    }
}

/// New chat = clear the active selection; the daemon creates the session
/// on first send (same contract as the drawer's "New chat" button).
fn open_new_session(_app: &mut AppModel) {
    bridge::send_body(ClientBody::SelectSession {
        session_id: String::new(),
    });
}

fn fork_active_session(app: &AppModel) {
    // ForkSession clones up to a message; fork from the last turn.
    if let Some(message) = app.messages.last() {
        bridge::send_body(ClientBody::ForkSession {
            message_id: message.id.clone(),
        });
    }
}

fn export_active_session(app: &AppModel) {
    if let Some(id) = app.active_session_id.clone() {
        bridge::send_body(ClientBody::ExportSession { session_id: id });
    }
}

/// Left circular button (≡) that opens the drawer.
#[component]
fn DrawerButton(overlay: Signal<Overlay>) -> Element {
    rsx! {
        button {
            class: "chrome-btn chrome-drawer-btn press",
            aria_label: "Open menu",
            onclick: move |_| overlay.set(Overlay::Drawer),
            span { class: "chrome-icon", "≡" }
        }
    }
}

#[component]
fn ChatCapsule(app: Signal<AppModel>, overlay: Signal<Overlay>) -> Element {
    rsx! {
        div { class: "chrome-capsule",
            button {
                class: "chrome-cap-btn press",
                aria_label: "New chat",
                onclick: move |_| {
                    let mut model = app.write();
                    open_new_session(&mut model);
                },
                span { class: "chrome-cap-icon", "✎" }
                span { class: "chrome-cap-label", "New" }
            }
            span { class: "chrome-cap-sep" }
            button {
                class: "chrome-cap-btn press",
                aria_label: "Chat options",
                onclick: move |_| overlay.set(Overlay::ChatMenu),
                span { class: "chrome-cap-icon", "⋯" }
            }
        }
    }
}

#[component]
fn ProjectsCapsule(overlay: Signal<Overlay>) -> Element {
    rsx! {
        div { class: "chrome-capsule",
            button {
                class: "chrome-cap-btn press",
                aria_label: "Search projects",
                onclick: move |_| overlay.set(Overlay::ProjectsSearch),
                span { class: "chrome-cap-icon", "⌕" }
            }
            span { class: "chrome-cap-sep" }
            button {
                class: "chrome-cap-btn press",
                aria_label: "New project",
                onclick: move |_| overlay.set(Overlay::NewProject),
                span { class: "chrome-cap-icon", "+" }
                span { class: "chrome-cap-label", "New" }
            }
        }
    }
}

#[component]
fn TerminalCapsule(app: Signal<AppModel>, overlay: Signal<Overlay>) -> Element {
    rsx! {
        div { class: "chrome-capsule",
            button {
                class: "chrome-cap-btn press",
                aria_label: "New shell",
                onclick: move |_| {
                    let _ = app.read();
                    let (cols, rows) = bridge::term_size();
                    bridge::send_body(ClientBody::SpawnShell {
                        stream_id: mesa_proto::SHELL_STREAM_ID,
                        cols,
                        rows,
                        no_seccomp: false,
                    });
                },
                span { class: "chrome-cap-icon", "+" }
                span { class: "chrome-cap-label", "New shell" }
            }
            span { class: "chrome-cap-sep" }
            button {
                class: "chrome-cap-btn press",
                aria_label: "Terminal options",
                onclick: move |_| overlay.set(Overlay::TerminalMenu),
                span { class: "chrome-cap-icon", "⋯" }
            }
        }
    }
}

#[component]
fn FilesCapsule(app: Signal<AppModel>, overlay: Signal<Overlay>) -> Element {
    let has_project = app.read().active_project_id.is_some();
    rsx! {
        div { class: "chrome-capsule",
            button {
                class: "chrome-cap-btn press",
                aria_label: "Search files",
                onclick: move |_| overlay.set(Overlay::FilesSearch),
                span { class: "chrome-cap-icon", "⌕" }
            }
            span { class: "chrome-cap-sep" }
            button {
                class: "chrome-cap-btn press",
                aria_label: "Preview",
                disabled: !has_project,
                onclick: move |_| overlay.set(Overlay::Preview),
                span { class: "chrome-cap-icon", "◧" }
                span { class: "chrome-cap-label", "Preview" }
            }
        }
    }
}

/// Anchored ⋯ menu for the active chat (opened from the header capsule).
#[component]
pub fn ChatMenu(app: Signal<AppModel>, overlay: Signal<Overlay>) -> Element {
    let has_session = app.read().active_session_id.is_some();
    let mut renaming = use_signal(|| false);
    let mut draft = use_signal(String::new);
    rsx! {
        div { class: "chrome-menu-scrim", onclick: move |_| overlay.set(Overlay::None),
            div {
                class: "chrome-menu",
                onclick: move |e| e.stop_propagation(),
                if renaming() {
                    form {
                        class: "chrome-rename",
                        onsubmit: move |e: FormEvent| {
                            let title = e.values().get("title").cloned().unwrap_or_default();
                            let title = title.trim().to_owned();
                            if !title.is_empty() {
                                if let Some(id) = app.read().active_session_id.clone() {
                                    bridge::send_body(ClientBody::RenameSession {
                                        session_id: id,
                                        title,
                                    });
                                }
                            }
                            draft.set(String::new());
                            renaming.set(false);
                            overlay.set(Overlay::None);
                        },
                        input {
                            name: "title",
                            value: "{draft}",
                            placeholder: "Session name",
                            oninput: move |e| draft.set(e.value()),
                        }
                        button { class: "press", r#type: "submit", "Save" }
                    }
                } else {
                    button {
                        class: "chrome-menu-item press",
                        disabled: !has_session,
                        onclick: move |_| {
                            if let Some(session) = app.read().active_session().cloned() {
                                draft.set(session.title.clone());
                            }
                            renaming.set(true);
                        },
                        "Rename"
                    }
                    button {
                        class: "chrome-menu-item press",
                        disabled: !has_session,
                        onclick: move |_| {
                            fork_active_session(&app.read());
                            overlay.set(Overlay::None);
                        },
                        "Fork"
                    }
                    button {
                        class: "chrome-menu-item press",
                        disabled: !has_session,
                        onclick: move |_| {
                            export_active_session(&app.read());
                            overlay.set(Overlay::None);
                        },
                        "Export Markdown"
                    }
                    button {
                        class: "chrome-menu-item press",
                        onclick: move |_| overlay.set(Overlay::Git),
                        "Git"
                    }
                    button {
                        class: "chrome-menu-item press",
                        onclick: move |_| overlay.set(Overlay::Diff),
                        "Diff"
                    }
                    button {
                        class: "chrome-menu-item press",
                        onclick: move |_| overlay.set(Overlay::Diagnostics),
                        "Diagnostics"
                    }
                }
            }
        }
    }
}

/// Anchored ⋯ menu for the terminal (clear + restart the shell).
#[component]
pub fn TerminalMenu(overlay: Signal<Overlay>) -> Element {
    rsx! {
        div { class: "chrome-menu-scrim", onclick: move |_| overlay.set(Overlay::None),
            div {
                class: "chrome-menu",
                onclick: move |e| e.stop_propagation(),
                button {
                    class: "chrome-menu-item press",
                    onclick: move |_| {
                        let (cols, rows) = bridge::term_size();
                        bridge::send_body(ClientBody::SpawnShell {
                            stream_id: mesa_proto::SHELL_STREAM_ID,
                            cols,
                            rows,
                            no_seccomp: false,
                        });
                        overlay.set(Overlay::None);
                    },
                    "Restart shell"
                }
                button {
                    class: "chrome-menu-item press",
                    onclick: move |_| overlay.set(Overlay::Diagnostics),
                    "Diagnostics"
                }
            }
        }
    }
}

fn header_title(app: &AppModel, view: View) -> String {
    match view {
        View::Chat => app
            .active_session()
            .map(|s| s.title.clone())
            .unwrap_or_default(),
        View::Projects => "Projects".to_owned(),
        View::Terminal => "Terminal".to_owned(),
        View::Files => "Files".to_owned(),
    }
}

/// Floating chrome inside the safe-area top inset.
#[component]
pub fn Header(app: Signal<AppModel>, view: Signal<View>, overlay: Signal<Overlay>) -> Element {
    let model = app.read();
    let current = view();
    let title = header_title(&model, current);
    let show_title = current != View::Chat || !title.is_empty();
    rsx! {
        header { class: "chrome-header",
            DrawerButton { overlay }
            div { class: "chrome-title-wrap",
                if show_title {
                    span { class: "chrome-title", "{title}" }
                }
            }
            match current {
                View::Chat => rsx! { ChatCapsule { app, overlay } },
                View::Projects => rsx! { ProjectsCapsule { overlay } },
                View::Terminal => rsx! { TerminalCapsule { app, overlay } },
                View::Files => rsx! { FilesCapsule { app, overlay } },
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn general_model() -> AppModel {
        AppModel::default()
    }

    fn project_model() -> AppModel {
        let mut model = AppModel::default();
        model.active_project_id = Some("p1".to_owned());
        model
    }

    #[test]
    fn prefs_round_trip_and_default_to_chat() {
        assert_eq!(View::from_pref("projects"), View::Projects);
        assert_eq!(View::from_pref("terminal"), View::Terminal);
        assert_eq!(View::from_pref("files"), View::Files);
        assert_eq!(View::from_pref("chat"), View::Chat);
        assert_eq!(View::from_pref("bogus"), View::Chat);
        assert_eq!(View::from_pref(""), View::Chat);
        for view in View::ALL {
            assert_eq!(View::from_pref(view.pref()), view);
        }
    }

    #[test]
    fn next_prev_skip_files_when_hidden() {
        let model = general_model();
        assert_eq!(View::Chat.next(&model), View::Projects);
        assert_eq!(View::Projects.next(&model), View::Terminal);
        assert_eq!(View::Terminal.next(&model), View::Chat);
        assert_eq!(View::Chat.prev(&model), View::Terminal);
        assert_eq!(View::Terminal.prev(&model), View::Projects);
        assert_eq!(View::Projects.prev(&model), View::Chat);
    }

    #[test]
    fn next_prev_include_files_when_project_active() {
        let model = project_model();
        assert_eq!(View::Terminal.next(&model), View::Files);
        assert_eq!(View::Files.next(&model), View::Chat);
        assert_eq!(View::Chat.prev(&model), View::Files);
        assert_eq!(View::Files.prev(&model), View::Terminal);
    }
}

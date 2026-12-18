//! Shell navigation: the four tabs, the Menu tab's page stack and the
//! transient layers (popovers, action sheets) every screen can open.
//!
//! One [`Nav`] value is provided as Dioxus context by `App`, so any
//! component can switch tab or open a Settings page without threading
//! signals through every parent.

use std::sync::atomic::{AtomicU64, Ordering};

use dioxus::prelude::*;

use crate::bridge;
use crate::model::AppModel;

/// The top-level tabs. Persisted so a renderer restart restores the tab.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum View {
    Chat,
    Files,
    Terminal,
    Menu,
}

impl View {
    /// Stable localStorage value for the selected tab.
    pub fn as_pref(self) -> &'static str {
        match self {
            View::Chat => "chat",
            View::Files => "files",
            View::Terminal => "terminal",
            View::Menu => "menu",
        }
    }

    /// Restore a saved tab; absent or unknown values default to Chat.
    pub fn from_pref(s: Option<String>) -> View {
        match s.as_deref() {
            Some("files") => View::Files,
            Some("terminal") => View::Terminal,
            Some("menu") => View::Menu,
            _ => View::Chat,
        }
    }
}

/// One page of the split Settings area.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettingsPage {
    Appearance,
    Providers,
    Agent,
    /// Retired entry; opening it lands on Assistant. Kept so old links and
    /// saved routes still resolve.
    #[allow(dead_code)]
    PhoneControl,
    Assistant,
    Voice,
    Usage,
    Integrations,
    Updates,
}

impl SettingsPage {
    /// Every page, in list order. Phone control is folded into Assistant.
    pub const ALL: [SettingsPage; 8] = [
        SettingsPage::Providers,
        SettingsPage::Agent,
        SettingsPage::Appearance,
        SettingsPage::Assistant,
        SettingsPage::Voice,
        SettingsPage::Usage,
        SettingsPage::Integrations,
        SettingsPage::Updates,
    ];

    /// The page that actually renders: old links redirect to Assistant.
    pub fn resolve(self) -> SettingsPage {
        match self {
            SettingsPage::PhoneControl => SettingsPage::Assistant,
            page => page,
        }
    }

    pub fn title(self) -> &'static str {
        match self.resolve() {
            SettingsPage::Appearance => "Appearance",
            SettingsPage::Providers => "Providers & Models",
            SettingsPage::Agent => "Agent",
            SettingsPage::Assistant => "Assistant",
            SettingsPage::Voice => "Voice",
            SettingsPage::Usage => "Usage",
            SettingsPage::Integrations => "Integrations",
            SettingsPage::Updates => "Updates",
            SettingsPage::PhoneControl => unreachable!("resolved above"),
        }
    }

    /// One muted line under the title in the Settings list.
    pub fn hint(self) -> &'static str {
        match self.resolve() {
            SettingsPage::Appearance => "Paper, Ink or follow the system, and motion",
            SettingsPage::Providers => "API keys, local models and CLI harnesses",
            SettingsPage::Agent => "Tool loop, auto-commit and quota saver",
            SettingsPage::Assistant => "Model, floating mic, voice, Shizuku and phone control",
            SettingsPage::Voice => "Dictation engine",
            SettingsPage::Usage => "Tokens and cost",
            SettingsPage::Integrations => "MCP servers, skills, developer tools, backup",
            SettingsPage::Updates => "Install a new build",
            SettingsPage::PhoneControl => unreachable!("resolved above"),
        }
    }
}

/// One entry of the Menu tab's page stack.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MenuRoute {
    Home,
    Settings,
    Page(SettingsPage),
}

/// Which anchored popover is open (at most one at a time).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Popup {
    None,
    Sessions,
    Projects,
    FilesMenu,
    TerminalMenu,
    ChatMenu,
}

/// Target of the long-press action sheets and their follow-up steps.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ActionTarget {
    Session { id: String, title: String },
    RenameSession { id: String, title: String },
    DeleteSession { id: String, title: String },
    Project { id: String, name: String },
    DeleteProject { id: String, name: String },
}

/// Source of unique ids for [`BackLayer`]s.
static NEXT_LAYER_ID: AtomicU64 = AtomicU64::new(1);

/// One open transient UI layer (popover, picker row, sub-page) that Android
/// Back should close before anything else.
#[derive(Clone, Copy)]
pub struct BackLayer {
    id: u64,
    close: Callback<()>,
}

/// Copyable bundle of the shell's navigation signals.
#[derive(Clone, Copy)]
pub struct Nav {
    pub view: Signal<View>,
    pub route: Signal<Vec<MenuRoute>>,
    pub popup: Signal<Popup>,
    pub action: Signal<Option<ActionTarget>>,
    /// Message whose Summary sheet is open (`Overlay::Steps`).
    pub steps: Signal<Option<String>>,
    /// Tabs visited before the current one, newest last (Android Back).
    pub history: Signal<Vec<View>>,
    /// The tab the current one was entered from (slide direction).
    pub from: Signal<View>,
    /// Open transient layers, innermost last (Android Back pops from the end).
    pub layers: Signal<Vec<BackLayer>>,
}

impl Nav {
    /// Close the innermost registered layer; `false` when none is open.
    ///
    /// The close callback is copied out first so it may unregister itself
    /// (its component unmounting) without a held borrow of the list.
    pub fn pop_layer(self) -> bool {
        let top = self.layers.peek().last().copied();
        match top {
            Some(layer) => {
                layer.close.call(());
                true
            }
            None => false,
        }
    }

    /// Switch tab, remember it, and list the project root the first time
    /// the Files tab opens for the active project.
    pub fn select(self, app: Signal<AppModel>, next: View) {
        let current = *self.view.peek();
        if current != next {
            let mut history = self.history;
            let mut list = history.write();
            list.retain(|seen| *seen != next);
            list.push(current);
            let excess = list.len().saturating_sub(6);
            list.drain(..excess);
        }
        self.go(app, next);
    }

    /// Android Back across tabs: return to the tab this one was opened
    /// from; `false` when there is none.
    pub fn back_tab(self, app: Signal<AppModel>) -> bool {
        let mut history = self.history;
        let previous = history.write().pop();
        match previous {
            Some(previous) if previous != *self.view.peek() => {
                if previous == View::Menu {
                    let mut route = self.route;
                    route.set(vec![MenuRoute::Home]);
                }
                self.go(app, previous);
                true
            }
            _ => false,
        }
    }

    /// Show `next` without touching the Back history.
    fn go(self, app: Signal<AppModel>, next: View) {
        let mut view = self.view;
        let mut popup = self.popup;
        let mut from = self.from;
        from.set(*view.peek());
        bridge::save_view_pref(next.as_pref());
        view.set(next);
        popup.set(Popup::None);
        if next == View::Files {
            let needs_listing = {
                let state = app.read();
                state.files_listing.is_none() && state.active_project_id.is_some()
            };
            if needs_listing {
                app.read().list_dir("");
            }
        }
    }

    /// Deep link: open one Settings page on the Menu tab.
    pub fn open_settings(self, app: Signal<AppModel>, page: SettingsPage) {
        let mut route = self.route;
        route.set(vec![
            MenuRoute::Home,
            MenuRoute::Settings,
            MenuRoute::Page(page),
        ]);
        self.select(app, View::Menu);
    }

    /// Pop one Menu page; `false` when already on the Home page.
    pub fn pop_route(self) -> bool {
        let mut route = self.route;
        if route.read().len() > 1 {
            route.write().pop();
            true
        } else {
            false
        }
    }
}

/// Register this component as an Android Back layer while `active`.
///
/// `close` must dismiss the layer (it is invoked by the Back handler, and
/// the layer is dropped from the stack as soon as `active` turns false or
/// the component unmounts). Layers opened later close first.
pub fn use_back_layer(active: bool, close: Callback<()>) {
    let nav = use_context::<Nav>();
    let id = use_hook(|| NEXT_LAYER_ID.fetch_add(1, Ordering::Relaxed));
    let layers = nav.layers;
    use_effect(use_reactive!(|active| {
        let mut layers = layers;
        let _ = layers.try_write().map(|mut list| {
            list.retain(|layer| layer.id != id);
            if active {
                list.push(BackLayer { id, close });
            }
        });
    }));
    use_drop(move || {
        let mut layers = layers;
        let _ = layers.try_write().map(|mut list| {
            list.retain(|layer| layer.id != id);
        });
    });
}

#[cfg(test)]
mod tests {
    use super::{SettingsPage, View};

    #[test]
    fn view_pref_round_trips_and_defaults_to_chat() {
        for view in [View::Chat, View::Files, View::Terminal, View::Menu] {
            let restored = View::from_pref(Some(view.as_pref().to_owned()));
            assert_eq!(restored, view);
        }
        assert_eq!(View::from_pref(None), View::Chat);
        assert_eq!(View::from_pref(Some("nope".to_owned())), View::Chat);
    }

    #[test]
    fn every_settings_page_has_copy() {
        for page in SettingsPage::ALL {
            assert!(!page.title().is_empty());
            assert!(!page.hint().is_empty());
        }
    }
}

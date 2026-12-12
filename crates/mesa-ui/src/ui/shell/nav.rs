//! Shell navigation: the four tabs, the Menu tab's page stack and the
//! transient layers (popovers, action sheets) every screen can open.
//!
//! One [`Nav`] value is provided as Dioxus context by `App`, so any
//! component can switch tab or open a Settings page without threading
//! signals through every parent.

use dioxus::prelude::*;

use crate::bridge;
use crate::model::AppModel;
use crate::ui::kit::icons::IconName;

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
    PhoneControl,
    Voice,
    Usage,
    Integrations,
    Updates,
}

impl SettingsPage {
    /// Every page, in list order.
    pub const ALL: [SettingsPage; 8] = [
        SettingsPage::Providers,
        SettingsPage::Agent,
        SettingsPage::Appearance,
        SettingsPage::PhoneControl,
        SettingsPage::Voice,
        SettingsPage::Usage,
        SettingsPage::Integrations,
        SettingsPage::Updates,
    ];

    pub fn title(self) -> &'static str {
        match self {
            SettingsPage::Appearance => "Appearance",
            SettingsPage::Providers => "Providers & Models",
            SettingsPage::Agent => "Agent",
            SettingsPage::PhoneControl => "Phone control",
            SettingsPage::Voice => "Voice",
            SettingsPage::Usage => "Usage",
            SettingsPage::Integrations => "Integrations",
            SettingsPage::Updates => "Updates",
        }
    }

    /// One muted line under the title in the Settings list.
    pub fn hint(self) -> &'static str {
        match self {
            SettingsPage::Appearance => "Dark, light or follow the system",
            SettingsPage::Providers => "API keys, local models and CLI harnesses",
            SettingsPage::Agent => "Tool loop, auto-commit and quota saver",
            SettingsPage::PhoneControl => "Shizuku and mesa-pilot",
            SettingsPage::Voice => "Dictation engine",
            SettingsPage::Usage => "Tokens and cost",
            SettingsPage::Integrations => "MCP servers, skills, developer tools, backup",
            SettingsPage::Updates => "Install a new build",
        }
    }

    pub fn icon(self) -> IconName {
        match self {
            SettingsPage::Appearance => IconName::Image,
            SettingsPage::Providers => IconName::Sparkle,
            SettingsPage::Agent => IconName::Settings,
            SettingsPage::PhoneControl => IconName::Phone,
            SettingsPage::Voice => IconName::Mic,
            SettingsPage::Usage => IconName::Filter,
            SettingsPage::Integrations => IconName::Code,
            SettingsPage::Updates => IconName::Download,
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
}

impl Nav {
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

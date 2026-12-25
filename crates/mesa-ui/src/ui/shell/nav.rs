//! Shell navigation: the four tabs, the Menu tab's page stack and the
//! transient layers (popovers, action sheets) every screen can open.
//!
//! One [`Nav`] value is provided as Dioxus context by `App`, so any
//! component can switch tab or open a Settings page without threading
//! signals through every parent.

use std::sync::atomic::{AtomicU64, Ordering};

use dioxus::prelude::*;
use mesa_proto::{AttachmentSummary, HarnessId};

use crate::bridge;
use crate::model::AppModel;
use crate::ui::chat::live_view::LivePiece;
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
    Storage,
    Usage,
    Updates,
    Local,
    VoiceInput,
    VoiceOutput,
    Quota,
    QuotaHistory,
}

impl SettingsPage {
    /// Main categories, in list order.
    pub const ALL: [SettingsPage; 8] = [
        SettingsPage::Providers,
        SettingsPage::Agent,
        SettingsPage::Appearance,
        SettingsPage::PhoneControl,
        SettingsPage::Voice,
        SettingsPage::Storage,
        SettingsPage::Usage,
        SettingsPage::Updates,
    ];

    pub const DETAILS: [SettingsPage; 5] = [
        SettingsPage::Local,
        SettingsPage::VoiceInput,
        SettingsPage::VoiceOutput,
        SettingsPage::Quota,
        SettingsPage::QuotaHistory,
    ];

    pub fn title(self) -> &'static str {
        match self {
            SettingsPage::Appearance => "Appearance",
            SettingsPage::Providers => "Providers & Models",
            SettingsPage::Agent => "Agent",
            SettingsPage::PhoneControl => "Phone control",
            SettingsPage::Voice => "Voice",
            SettingsPage::Storage => "Storage & memory",
            SettingsPage::Usage => "Usage",
            SettingsPage::Updates => "Updates",
            SettingsPage::Local => "Local models",
            SettingsPage::VoiceInput => "Voice input",
            SettingsPage::VoiceOutput => "Speech output",
            SettingsPage::Quota => "Quota saver",
            SettingsPage::QuotaHistory => "History & commits",
        }
    }

    pub fn icon(self) -> IconName {
        match self {
            SettingsPage::Appearance => IconName::Drop,
            SettingsPage::Providers | SettingsPage::Local => IconName::Chip,
            SettingsPage::Agent => IconName::Layers,
            SettingsPage::PhoneControl => IconName::Phone,
            SettingsPage::Voice | SettingsPage::VoiceInput => IconName::Mic,
            SettingsPage::VoiceOutput => IconName::VoiceWave,
            SettingsPage::Storage => IconName::Drive,
            SettingsPage::Usage | SettingsPage::Quota => IconName::Chart,
            SettingsPage::Updates => IconName::Download,
            SettingsPage::QuotaHistory => IconName::Commit,
        }
    }

    /// One muted line under the title in the Settings list.
    pub fn hint(self) -> &'static str {
        match self {
            SettingsPage::Appearance => "Colours, light or dark, and movement",
            SettingsPage::Providers => "API keys, local models and CLI harnesses",
            SettingsPage::Agent => "Tool loop, auto-commit and quota saver",
            SettingsPage::PhoneControl => "Shizuku and mesa-pilot",
            SettingsPage::Voice => "Dictation, speech and offline voices",
            SettingsPage::Storage => "What Mesa takes, and cleaning up",
            SettingsPage::Usage => "Tokens and cost",
            SettingsPage::Updates => "Install a new build",
            SettingsPage::Local => "GGUF files, downloads and llama.cpp settings",
            SettingsPage::VoiceInput => "On this phone, Android Speech or Whisper",
            SettingsPage::VoiceOutput => "Android TTS, Piper and Kokoro voices",
            SettingsPage::Quota => "Caching, screenshots and tool output",
            SettingsPage::QuotaHistory => "Tool history, turn limits and commit messages",
        }
    }

    pub fn matches(self, query: &str) -> bool {
        let text = format!("{} {}", self.title(), self.hint()).to_lowercase();
        query.split_whitespace().all(|word| text.contains(word))
    }
}

/// One entry of the Menu tab's page stack.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MenuRoute {
    Home,
    Projects,
    Tools,
    /// The triggers and tasks of models.
    OwnTasks,
    /// Linux programs, and the Ubuntu below them.
    Programs,
    Settings,
    Page(SettingsPage),
    Provider(String),
    Cli(HarnessId, CliPart),
}

/// The pages of one command-line assistant.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CliPart {
    Home,
    Rights,
    Model,
    Log,
}

impl MenuRoute {
    pub fn destination(&self) -> &'static str {
        match self {
            Self::Home => "home",
            Self::Projects => "projects",
            Self::Tools => "tools",
            Self::Settings => "settings",
            Self::OwnTasks | Self::Programs | Self::Page(_) | Self::Provider(_) | Self::Cli(..) => {
                "detail"
            }
        }
    }

    pub fn title(&self) -> &'static str {
        match self {
            Self::Home => "Mesa",
            Self::Projects => "Projects",
            Self::Tools => "Tools",
            Self::OwnTasks => "Tasks and triggers",
            Self::Programs => "Programs",
            Self::Settings => "Settings",
            Self::Page(page) => page.title(),
            Self::Provider(_) => "API provider",
            Self::Cli(id, CliPart::Home) => id.name(),
            Self::Cli(_, CliPart::Rights) => "What it may do",
            Self::Cli(_, CliPart::Model) => "Model",
            Self::Cli(_, CliPart::Log) => "Setup log",
        }
    }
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
    Session {
        id: String,
        title: String,
    },
    RenameSession {
        id: String,
        title: String,
    },
    DeleteSession {
        id: String,
        title: String,
    },
    Project {
        id: String,
        name: String,
    },
    DeleteProject {
        id: String,
        name: String,
    },
    /// The selected file gets another name.
    RenameFile,
    DeleteFiles,
    NewFolder,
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
    /// The live block that is open (`Overlay::Live`).
    pub live: Signal<Option<LivePiece>>,
    /// The picture that is open (`Overlay::Picture`).
    pub picture: Signal<Option<AttachmentSummary>>,
    /// Draft UI is open.
    pub draft: Signal<bool>,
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

    /// Push a child without disturbing the parent page or its scroll position.
    pub fn push(self, page: MenuRoute) {
        let mut route = self.route;
        if route.peek().last() != Some(&page) {
            route.write().push(page);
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

    /// Deep link: open the page of one command-line assistant.
    pub fn open_cli(self, app: Signal<AppModel>, id: HarnessId) {
        self.open_settings(app, SettingsPage::Providers);
        self.push(MenuRoute::Cli(id, CliPart::Home));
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
    fn detail_search_supports_multiple_words_in_any_order() {
        assert!(SettingsPage::Local.matches("gguf local"));
        assert!(SettingsPage::VoiceOutput.matches("kokoro  tts"));
        assert!(!SettingsPage::VoiceInput.matches("tts"));
    }

    #[test]
    fn every_settings_page_has_copy() {
        for page in SettingsPage::ALL.into_iter().chain(SettingsPage::DETAILS) {
            assert!(!page.title().is_empty());
            assert!(!page.hint().is_empty());
        }
    }
}

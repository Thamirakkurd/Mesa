//! Opaque top bar: drawer entry, model picker and the Chat/Terminal toggle.

use dioxus::prelude::*;

use crate::app_model::AppModel;
use crate::bridge;
use crate::components::overlay::Overlay;

/// The two top-level views. Persisted so a renderer restart restores the tab.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum View {
    Chat,
    Terminal,
}

impl View {
    /// Stable localStorage value for the selected tab.
    pub fn as_pref(self) -> &'static str {
        match self {
            View::Chat => "chat",
            View::Terminal => "terminal",
        }
    }

    /// Restore a saved tab; absent or unknown values default to Chat.
    pub fn from_pref(s: Option<String>) -> View {
        match s.as_deref() {
            Some("terminal") => View::Terminal,
            _ => View::Chat,
        }
    }
}

#[component]
pub fn Header(
    mut view: Signal<View>,
    mut overlay: Signal<Overlay>,
    app: Signal<AppModel>,
) -> Element {
    let selection = app.read().selection.clone();
    let model_id = selection.model_id.clone();
    let label = if model_id.is_empty() {
        "Choose model".to_string()
    } else {
        model_id.clone()
    };
    let provider_name = app
        .read()
        .providers
        .iter()
        .find(|provider| provider.config.provider_id == selection.provider_id)
        .map(|provider| provider.config.display_name.clone())
        .unwrap_or_else(|| selection.provider_id.clone());
    let title = format!("{provider_name} · {model_id}");
    rsx! {
        header { class: "topbar",
            button {
                class: "icon-btn",
                r#type: "button",
                title: "Menu",
                onclick: move |_| overlay.set(Overlay::Drawer),
                "☰"
            }
            button {
                class: "model-pill",
                r#type: "button",
                title: "{title}",
                onclick: move |_| overlay.set(Overlay::ModelPicker),
                span { class: "model-label", "{label}" }
                span { class: "model-chevron", "▾" }
            }
            div { class: "mode-toggle",
                button {
                    class: if view() == View::Chat { "mode-btn active" } else { "mode-btn" },
                    r#type: "button",
                    onclick: move |_| {
                        bridge::save_view_pref(View::Chat.as_pref());
                        view.set(View::Chat);
                    },
                    "Chat"
                }
                button {
                    class: if view() == View::Terminal { "mode-btn active" } else { "mode-btn" },
                    r#type: "button",
                    onclick: move |_| {
                        bridge::save_view_pref(View::Terminal.as_pref());
                        view.set(View::Terminal);
                    },
                    "Terminal"
                }
            }
        }
    }
}

#[component]
pub fn ModelPicker(mut overlay: Signal<Overlay>, mut app: Signal<AppModel>) -> Element {
    let options = app.read().model_options();
    let selection = app.read().selection.clone();
    rsx! {
        div {
            class: "scrim",
            onclick: move |_| overlay.set(Overlay::None),
        }
        div { class: "menu",
            for (provider, models) in options {
                div { class: "menu-group",
                    div { class: "menu-group-title",
                        "{provider.config.display_name}"
                        if !provider.has_api_key
                            && provider.auth_account.is_empty()
                            && provider.config.provider_id != "custom"
                        {
                            span { class: "no-key", " · no key" }
                        }
                        if provider.config.provider_id == "custom"
                            && provider.config.base_url.trim().is_empty()
                        {
                            span { class: "no-key", " · no base URL" }
                        }
                    }
                    for model in models {
                        button {
                            key: "{provider.config.provider_id}/{model}",
                            class: if selection.provider_id == provider.config.provider_id
                                && selection.model_id == model
                            {
                                "menu-item selected"
                            } else {
                                "menu-item"
                            },
                            r#type: "button",
                            onclick: {
                                let provider_id = provider.config.provider_id.clone();
                                let model_id = model.clone();
                                move |_| {
                                    app.write().select_model(&provider_id, &model_id);
                                    overlay.set(Overlay::None);
                                }
                            },
                            "{model}"
                        }
                    }
                }
            }
            button {
                class: "menu-item menu-note",
                r#type: "button",
                onclick: move |_| overlay.set(Overlay::Settings),
                "Providers & Models…"
            }
        }
    }
}

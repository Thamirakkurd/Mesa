//! Opaque top bar: drawer entry, model picker and the Chat/Terminal toggle.

use std::collections::HashMap;

use dioxus::prelude::*;
use mesa_proto::{ClientBody, HarnessId, HarnessOp, UpdateStage};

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
    let has_update = matches!(
        app.read().update.stage,
        UpdateStage::Available | UpdateStage::Ready
    );
    rsx! {
        header { class: "topbar",
            button {
                class: "icon-btn",
                r#type: "button",
                title: "Menu",
                onclick: move |_| overlay.set(Overlay::Drawer),
                "☰"
                if has_update {
                    span { class: "update-dot", "●" }
                }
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
    let flags: HashMap<String, (bool, bool)> = app
        .read()
        .providers
        .iter()
        .map(|provider| {
            (
                provider.config.provider_id.clone(),
                (
                    provider.has_api_key,
                    provider.config.base_url.trim().is_empty(),
                ),
            )
        })
        .collect();
    let harness = HarnessId::parse(&selection.provider_id);
    let harness_info = harness.and_then(|id| app.read().harnesses.get(&id).cloned());
    let current_mode = harness_info
        .as_ref()
        .map(|info| info.permission_mode.clone())
        .unwrap_or_default();
    let model_override = harness_info
        .as_ref()
        .map(|info| info.model_override.clone())
        .unwrap_or_default();
    let modes: &[&str] = harness.map(HarnessId::permission_modes).unwrap_or(&[]);
    rsx! {
        div {
            class: "scrim",
            onclick: move |_| overlay.set(Overlay::None),
        }
        div { class: "menu",
            for group in options {
                div { class: "menu-group",
                    div { class: "menu-group-title",
                        "{group.label}"
                        if let Some(tag) = group.tag.as_ref() {
                            span { class: "no-key", " · {tag}" }
                        }
                        if let Some(&(has_key, empty_base)) = flags.get(&group.provider_id) {
                            if !has_key && group.provider_id != "custom" {
                                span { class: "no-key", " · no key" }
                            }
                            if group.provider_id == "custom" && empty_base {
                                span { class: "no-key", " · no base URL" }
                            }
                        }
                    }
                    for model in group.models {
                        button {
                            key: "{group.provider_id}/{model}",
                            class: if selection.provider_id == group.provider_id
                                && selection.model_id == model
                            {
                                "menu-item selected"
                            } else {
                                "menu-item"
                            },
                            r#type: "button",
                            onclick: {
                                let provider_id = group.provider_id.clone();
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
            if let Some(id) = harness {
                div { class: "menu-group",
                    div { class: "menu-group-title", "Permission mode" }
                    select {
                        class: "input",
                        value: "{current_mode}",
                        onchange: move |event| bridge::send_body(ClientBody::HarnessCommand {
                            harness: id,
                            op: HarnessOp::SetPrefs {
                                permission_mode: event.value(),
                                model_override: model_override.clone(),
                            },
                        }),
                        option {
                            value: "",
                            selected: current_mode.is_empty(),
                            "CLI default"
                        }
                        for mode in modes {
                            option {
                                value: "{mode}",
                                selected: current_mode == *mode,
                                "{mode}"
                            }
                        }
                    }
                    if id == HarnessId::Claude {
                        p { class: "menu-note",
                            "Scoped to the active project; may be refused when running as root."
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

//! Explicit, single-choice pages. Only the open model page builds the catalog.

use dioxus::prelude::*;
use mesa_proto::{AssistantBackendKind, AssistantCaptureSource};

use crate::model::assistant::AssistantUiState;
use crate::model::{AppModel, ModelGroup};
use crate::ui::kit::parts::{FieldLabel, Group, Row, RowEnd, RowTone};
use crate::ui::shell::nav::{Nav, SettingsPage};
use crate::ui::shell::overlay::Overlay;

use super::{update_settings, Page};

pub(super) const BACKENDS: [AssistantBackendKind; 4] = [
    AssistantBackendKind::Planner,
    AssistantBackendKind::GeminiLive1,
    AssistantBackendKind::GeminiLiveDuplex1,
    AssistantBackendKind::OpenAiRealtime,
];

fn backend_hint(kind: AssistantBackendKind) -> &'static str {
    match kind {
        AssistantBackendKind::Planner => "Use a chat model with text or continuous voice.",
        AssistantBackendKind::GeminiLive1 => "Take turns speaking with Gemini.",
        AssistantBackendKind::GeminiLiveDuplex1 => "Talk and listen at the same time.",
        AssistantBackendKind::OpenAiRealtime => "Talk to OpenAI in real time.",
    }
}

const SOURCES: [AssistantCaptureSource; 2] = [
    AssistantCaptureSource::Shizuku,
    AssistantCaptureSource::MediaProjection,
];

pub(super) fn capture_label(source: AssistantCaptureSource) -> &'static str {
    match source {
        AssistantCaptureSource::Shizuku => "Shizuku",
        AssistantCaptureSource::MediaProjection => "Screen share",
    }
}

fn capture_hint(source: AssistantCaptureSource) -> &'static str {
    match source {
        AssistantCaptureSource::Shizuku => "Capture screenshots over the Shizuku connection.",
        AssistantCaptureSource::MediaProjection => "Use Android screen sharing for live frames.",
    }
}

fn check(selected: bool) -> RowEnd {
    if selected {
        RowEnd::Check
    } else {
        RowEnd::None
    }
}

#[component]
pub(super) fn Choices(app: Signal<AppModel>, current: Page, back: Callback<()>) -> Element {
    let model = app.read();
    let settings = &model.assistant.settings;
    rsx! {
        Group {
            if current == Page::Engine {
                for kind in BACKENDS {
                    Row {
                        label: kind.label().to_owned(),
                        sub: backend_hint(kind).to_owned(),
                        end: check(kind == settings.backend),
                        on_tap: move |_| {
                            update_settings(app, |s| s.backend = kind);
                            back.call(());
                        },
                    }
                }
            } else {
                for source in SOURCES {
                    Row {
                        label: capture_label(source).to_owned(),
                        sub: capture_hint(source).to_owned(),
                        end: check(source == settings.capture_source),
                        on_tap: move |_| {
                            update_settings(app, |s| s.capture_source = source);
                            back.call(());
                        },
                    }
                }
            }
        }
    }
}

/// Match providers and model IDs without reintroducing non-chat endpoints.
fn filter_groups(mut groups: Vec<ModelGroup>, query: &str) -> Vec<ModelGroup> {
    let needle = query.trim().to_lowercase();
    for group in &mut groups {
        let provider_match = group.label.to_lowercase().contains(&needle)
            || group.provider_id.to_lowercase().contains(&needle);
        group.models.retain(|model| {
            AssistantUiState::is_assistant_chat_model(model)
                && (provider_match || model.to_lowercase().contains(&needle))
        });
    }
    groups.retain(|group| !group.models.is_empty());
    groups
}

#[component]
pub(super) fn Models(
    app: Signal<AppModel>,
    mut overlay: Signal<Overlay>,
    scope: String,
    browse: EventHandler<String>,
    done: Callback<()>,
) -> Element {
    let nav = use_context::<Nav>();
    let mut query = use_signal(String::new);
    let model = app.read();
    let settings = &model.assistant.settings;
    let mut groups = filter_groups(model.model_options(), &query());
    if !scope.is_empty() {
        groups.retain(|group| group.provider_id == scope);
    }
    let index = scope.is_empty() && query.read().trim().is_empty();
    let empty = index && groups.is_empty();
    let tone = if model.assistant.saving {
        RowTone::Dim
    } else {
        RowTone::Normal
    };
    let active = model.active_session().map_or_else(
        || "Open a chat to use its model".to_owned(),
        |s| format!("{} · {}", s.provider_id, s.model_id),
    );
    rsx! {
        input {
            class: "assistant-search",
            r#type: "search",
            aria_label: "Filter by model or provider",
            placeholder: "Find a model or provider",
            value: "{query}",
            oninput: move |event| query.set(event.value()),
        }
        if index {
            Group {
                Row {
                    label: "Follow active chat".to_owned(),
                    sub: active,
                    tone,
                    end: check(settings.provider_id.is_empty()),
                    on_tap: move |_| {
                        update_settings(app, |s| {
                            s.provider_id.clear();
                            s.model_id.clear();
                        });
                        done.call(());
                    },
                }
            }
        }
        if groups.is_empty() {
            p { class: "assistant-caption", role: "status",
                if query.read().trim().is_empty() {
                    "Add a provider or install a local model to choose one here."
                } else {
                    "No matching chat models."
                }
            }
        }
        if index && !groups.is_empty() {
            div {
                FieldLabel { text: "Choose a provider".to_owned() }
                Group {
                    for group in groups {
                        {
                            let count = group.models.len();
                            let selected = settings.provider_id == group.provider_id;
                            let name = if let Some(tag) = group.tag {
                                format!("{} · {tag}", group.label)
                            } else {
                                group.label
                            };
                            rsx! {
                                Row {
                                    key: "{group.provider_id}",
                                    label: name,
                                    sub: if selected {
                                        format!("Selected · {}", settings.model_id)
                                    } else {
                                        String::new()
                                    },
                                    value: if count == 1 { "1 model".to_owned() } else { format!("{count} models") },
                                    end: RowEnd::Chevron,
                                    on_tap: {
                                        let id = group.provider_id.clone();
                                        move |_| browse.call(id.clone())
                                    },
                                }
                            }
                        }
                    }
                }
            }
        } else {
            for group in groups {
                div { key: "{group.provider_id}", class: "assistant-model-group",
                    FieldLabel {
                        text: if let Some(tag) = &group.tag {
                            format!("{} · {tag}", group.label)
                        } else {
                            group.label.clone()
                        },
                    }
                    Group {
                        for name in group.models {
                            Row {
                                key: "{name}",
                                label: name.clone(),
                                tone,
                                end: check(
                                    settings.provider_id == group.provider_id
                                        && settings.model_id == name,
                                ),
                                on_tap: {
                                    let provider = group.provider_id.clone();
                                    move |_| {
                                        update_settings(app, |s| {
                                            s.provider_id = provider.clone();
                                            s.model_id = name.clone();
                                        });
                                        done.call(());
                                    }
                                },
                            }
                        }
                    }
                }
            }
        }
        if empty {
            button {
                class: "btn",
                r#type: "button",
                onclick: move |_| {
                    overlay.set(Overlay::None);
                    nav.open_settings(app, SettingsPage::Providers);
                },
                "Connect a provider"
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_engine_appears_once_with_a_hint() {
        for (index, kind) in BACKENDS.iter().enumerate() {
            assert!(!BACKENDS[..index].contains(kind));
            assert!(!backend_hint(*kind).is_empty());
        }
        assert_eq!(BACKENDS.len(), 4);
    }

    #[test]
    fn model_search_matches_names_and_providers_but_never_non_chat_models() {
        let groups = vec![ModelGroup {
            provider_id: "local-gguf".to_owned(),
            label: "On device".to_owned(),
            models: vec!["Qwen.gguf".to_owned(), "embedding-v1".to_owned()],
            tag: None,
        }];
        for query in ["", "GGUF", " local ", "ON DEVICE", "qweN"] {
            let results = filter_groups(groups.clone(), query);
            assert_eq!(results[0].models, ["Qwen.gguf"]);
        }
        assert!(filter_groups(groups.clone(), "embedding").is_empty());
        assert!(filter_groups(groups, "missing").is_empty());
    }
}

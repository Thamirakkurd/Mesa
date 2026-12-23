//! Explicit, single-choice pages. Only the open model page builds the catalog.

use dioxus::prelude::*;
use mesa_proto::{AssistantBackendKind, AssistantCaptureSource, ClientBody};

use crate::bridge;
use crate::model::assistant::AssistantUiState;
use crate::model::{AppModel, ModelGroup};
use crate::ui::kit::parts::{FieldLabel, Group, Row, RowEnd, RowTone, SwitchRow};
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
        AssistantCaptureSource::Shizuku => "Keep a live view while Assistant runs with Shizuku.",
        AssistantCaptureSource::MediaProjection => {
            "Share live frames with Android permission. Stopping sharing ends the session."
        }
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
                        },
                    }
                }
            }
        }
        if current == Page::Capture && settings.backend == AssistantBackendKind::Planner {
            VisionSettings { app }
        }
    }
}

/// Pair two imported files together so an incomplete edit never affects a run.
#[component]
fn VisionSettings(app: Signal<AppModel>) -> Element {
    let model = app.read();
    let settings = &model.assistant.settings;
    let mut reader = use_signal(|| settings.screen_model.clone());
    let mut projector = use_signal(|| settings.screen_projector.clone());
    let files = &model.local_llm.models;
    let locked = model.assistant.saving || model.assistant.status.running;
    let chosen = reader.read().clone();
    let lens = projector.read().clone();
    let valid = chosen != lens
        && files.iter().any(|entry| entry.name == chosen)
        && files.iter().any(|entry| entry.name == lens);
    let has_model = files.iter().any(|f| f.name == mesa_proto::READER_MODEL);
    let has_projector = files.iter().any(|f| f.name == mesa_proto::READER_PROJECTOR);
    let installed = has_model && has_projector;
    let default_pair = settings.screen_model == mesa_proto::READER_MODEL
        && settings.screen_projector == mesa_proto::READER_PROJECTOR;
    let paired = !settings.screen_model.is_empty();
    let saved = chosen == settings.screen_model && lens == settings.screen_projector;
    use_effect(move || bridge::send_body(ClientBody::LocalLlmRefresh));
    rsx! {
        section { class: "assistant-hearing",
            strong { "Screen understanding" }
            p { "Planner uses a recent frame when you ask a question or take a step. Image models receive screenshots. Text models receive controls and screen colors." }
            Group {
                SwitchRow {
                    label: "Descriptions only for API models".to_owned(),
                    sub: "Keep screenshots on this phone. Your provider can still receive text and visual descriptions.".to_owned(),
                    on: settings.describe_only,
                    on_toggle: move |_| {
                        if !locked {
                            update_settings(app, |s| s.describe_only = !s.describe_only);
                        }
                    },
                }
            }
            strong { "On-device vision" }
            p { "Use SmolVLM to describe images for text models, or import a vision GGUF and its matching projector. Select the paired vision model as Planner to see images directly." }
            if model.local_llm.downloading {
                p { role: "status", "Downloading · {model.local_llm.progress}%" }
            } else if !installed {
                button {
                    class: "btn primary",
                    disabled: locked,
                    onclick: move |_| bridge::send_body(ClientBody::LocalLlmDownload {
                        url: mesa_proto::reader_url(has_model),
                    }),
                    if !has_model { "Download SmolVLM · 437 MB" }
                    else { "Download projector · 109 MB" }
                }
                p { class: "assistant-caption", "Two files from Hugging Face, 546 MB in total. Downloads can resume." }
            } else if !default_pair {
                button {
                    class: "btn primary",
                    disabled: locked,
                    onclick: move |_| {
                        reader.set(mesa_proto::READER_MODEL.to_owned());
                        projector.set(mesa_proto::READER_PROJECTOR.to_owned());
                        update_settings(app, |s| {
                            s.screen_model = mesa_proto::READER_MODEL.to_owned();
                            s.screen_projector = mesa_proto::READER_PROJECTOR.to_owned();
                        });
                    },
                    "Use SmolVLM"
                }
            }
            if !model.local_llm.downloading && !model.local_llm.message.is_empty() {
                p { role: "status", "{model.local_llm.message}" }
            }
            button {
                class: "btn ghost",
                disabled: locked,
                onclick: move |_| bridge::send_body(ClientBody::LocalLlmImport),
                "Import GGUF file"
            }
            if !files.is_empty() {
                label { "Vision model" }
                select {
                    class: "btn",
                    style: "width:100%; min-width:0; text-overflow:ellipsis;",
                    aria_label: "On-device vision model",
                    disabled: locked,
                    value: "{chosen}",
                    onchange: move |event| reader.set(event.value()),
                    option { value: "", "Choose a model" }
                    for file in files.iter().filter(|f| mesa_proto::is_chat_model(&f.name)) {
                        option { key: "v-{file.name}", value: "{file.name}", "{file.name}" }
                    }
                }
                label { "Matching projector" }
                select {
                    class: "btn",
                    style: "width:100%; min-width:0; text-overflow:ellipsis;",
                    aria_label: "Vision projector",
                    disabled: locked,
                    value: "{lens}",
                    onchange: move |event| projector.set(event.value()),
                    option { value: "", "Choose an mmproj file" }
                    for file in files.iter() {
                        option { key: "p-{file.name}", value: "{file.name}", "{file.name}" }
                    }
                }
                button {
                    class: "btn primary",
                    disabled: locked || !valid || saved,
                    onclick: move |_| update_settings(app, |s| {
                        s.screen_model = reader.read().clone();
                        s.screen_projector = projector.read().clone();
                    }),
                    if valid && saved { "Vision pair saved" } else { "Use this pair" }
                }
            }
            if paired {
                if saved && !valid {
                    p { role: "alert", "A paired file is missing. Choose a new pair or clear the selection." }
                }
                button {
                    class: "btn ghost",
                    disabled: locked,
                    onclick: move |_| {
                        reader.set(String::new());
                        projector.set(String::new());
                        update_settings(app, |s| {
                            s.screen_model.clear();
                            s.screen_projector.clear();
                        });
                    },
                    "Clear vision pair"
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

/// Keep a choice of model. `words`: it is for the words on the screen.
fn pick(app: Signal<AppModel>, words: bool, provider: &str, model: &str) {
    update_settings(app, |settings| {
        let (kept_provider, kept_model) = if words {
            (&mut settings.words_provider, &mut settings.words_model)
        } else {
            (&mut settings.provider_id, &mut settings.model_id)
        };
        provider.clone_into(kept_provider);
        model.clone_into(kept_model);
    });
}

#[component]
pub(super) fn Models(
    app: Signal<AppModel>,
    mut overlay: Signal<Overlay>,
    words: bool,
    scope: String,
    browse: EventHandler<String>,
    done: Callback<()>,
) -> Element {
    let nav = use_context::<Nav>();
    let mut query = use_signal(String::new);
    let model = app.read();
    let settings = &model.assistant.settings;
    let (chosen_provider, chosen_model) = if words {
        (&settings.words_provider, &settings.words_model)
    } else {
        (&settings.provider_id, &settings.model_id)
    };
    let mut groups = filter_groups(model.model_options(), &query());
    if words {
        // On-phone models know too few languages, and are slow with whole pages.
        groups.retain(|group| group.provider_id != mesa_proto::LOCAL_GGUF_PROVIDER_ID);
    }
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
                    label: if words { "Automatic".to_owned() } else { "Follow active chat".to_owned() },
                    sub: if words {
                        "A fast model of a service you use, or else your CLI.".to_owned()
                    } else {
                        active
                    },
                    tone,
                    end: check(chosen_provider.is_empty()),
                    on_tap: move |_| {
                        pick(app, words, "", "");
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
                            let selected = *chosen_provider == group.provider_id;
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
                                        format!("Selected · {chosen_model}")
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
                                    *chosen_provider == group.provider_id && *chosen_model == name,
                                ),
                                on_tap: {
                                    let provider = group.provider_id.clone();
                                    move |_| {
                                        pick(app, words, &provider, &name);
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

//! Providers & Models card for the on-device GGUF runtime.
//!
//! Model files stay in private storage. The bundled native worker runs
//! on the phone with no API key. Use a verified preset or supply a
//! Hugging Face `resolve` URL for a custom `.gguf` file.

use dioxus::prelude::*;
use mesa_proto::{
    boosts, fastest, model_file_kind, ClientBody, LocalLlmStatus, LocalModelPreset, LocalProcessor,
    LocalTuning, ModelFileKind, LOCAL_MODEL_PRESETS,
};

use crate::bridge;
use crate::format::format_size;
use crate::model::AppModel;
use crate::ui::kit::parts::Segmented;
use crate::ui::menu::storage::FreeStorage;

/// Remember one changed setting.
fn change(tuning: &LocalTuning, edit: impl FnOnce(&mut LocalTuning)) {
    let mut tuning = tuning.clone();
    edit(&mut tuning);
    bridge::send_body(ClientBody::SetLocalTuning(tuning));
}

#[component]
pub fn LocalLlmCard(app: Signal<AppModel>) -> Element {
    let status: LocalLlmStatus = app.read().local_llm.clone();
    let mut pending_delete = use_signal(String::new);
    let mut tab = use_signal(|| 0usize);
    // Refresh the scan when the card mounts so sizes/install state are live.
    use_effect(move || {
        bridge::send_body(ClientBody::LocalLlmRefresh);
    });
    let downloading = status.downloading;
    let starting = status.message.starts_with("Starting local");
    let busy = starting || status.testing;
    let label = if status.testing {
        "Measuring…".to_owned()
    } else if status.running && status.boosted {
        format!("{} with booster", status.backend)
    } else if status.running {
        status.backend.clone()
    } else if starting {
        "Loading…".to_owned()
    } else if status.installed {
        "Ready".to_owned()
    } else {
        "Engine unavailable".to_owned()
    };
    let show_message = !status.message.is_empty()
        && !starting
        && !status.message.starts_with("Local model failed to start:");
    rsx! {
        div { class: "menu-group local-models",
            div { class: "local-engine",
                div { class: "engine-info", role: "status",
                    span { class: "engine-kicker", "On this phone" }
                    strong { "{label}" }
                    if status.running {
                        span { "{status.model}" }
                        if status.rss_mb > 0 {
                            small { "{status.rss_mb} MB in memory" }
                        }
                    } else if !status.installed {
                        span { "Install a build with the ARM64 engine." }
                    } else {
                        span { {where_it_runs(&status)} }
                    }
                }
                if status.running || busy {
                    button {
                        class: "btn ghost",
                        r#type: "button",
                        onclick: move |_| bridge::send_body(ClientBody::LocalLlmStop),
                        "Stop"
                    }
                } else {
                    button {
                        class: "btn ghost",
                        r#type: "button",
                        disabled: downloading,
                        onclick: move |_| bridge::send_body(ClientBody::LocalLlmRefresh),
                        "Refresh"
                    }
                }
            }
            if show_message {
                p { class: "menu-note", role: "status", "{status.message}" }
            }
            if downloading {
                if status.progress == 0 || status.progress == 100 {
                    progress { class: "model-progress", aria_label: "Downloading model" }
                } else {
                    progress { class: "model-progress", aria_label: "Downloading model", max: "100", value: "{status.progress}" }
                }
            }
            if !status.last_error.is_empty() {
                details { class: "diagnostic-details",
                    summary { "Model stopped · Technical details" }
                    pre { dir: "ltr", "{status.last_error}" }
                }
            }
            Segmented {
                label: "Local models".to_owned(),
                options: vec!["On device".to_owned(), "Download".to_owned(), "Speed".to_owned()],
                selected: tab(),
                on_select: move |index| {
                    pending_delete.set(String::new());
                    tab.set(index);
                },
            }
            div { class: "local-tab", hidden: tab() != 0,
                InstalledModels { status: status.clone(), busy, pending_delete }
            }
            div { class: "local-tab", hidden: tab() != 1,
                FreeStorage { app }
                Downloads { status: status.clone() }
            }
            div { class: "local-tab local-tuning", hidden: tab() != 2,
                Speed { status: status.clone() }
                Tuning { status }
            }
        }
    }
}

/// What will be used for the next load, in words.
fn where_it_runs(status: &LocalLlmStatus) -> String {
    match status.tuning.processor {
        LocalProcessor::Auto => match fastest(&status.speeds, &status.model) {
            Some(best) => format!("Auto · {}, measured as the fastest", best.processor.label()),
            None => "Auto · NPU or GPU when they work".to_owned(),
        },
        chosen => format!("{} only when it works, otherwise the CPU", chosen.label()),
    }
}

/// Installed files (Delete is a two-tap confirm held in `pending_delete`) plus the
/// file-picker import.
#[component]
fn InstalledModels(
    status: LocalLlmStatus,
    busy: bool,
    mut pending_delete: Signal<String>,
) -> Element {
    let tuning = status.tuning.clone();
    let boost = tuning.boost;
    rsx! {
        div { class: "menu-group-title", "Models on device" }
        if status.models.is_empty() {
            p { class: "menu-note", "No .gguf model yet — import one or download a preset." }
        }
        for model in status.models.iter() {
            div { class: "row model-file", key: "{model.name}",
                span { class: "mcp-settings-label", "{model.name}" }
                span { class: "status-badge", "{format_size(model.size_bytes)}" }
                if model_file_kind(&model.name) == ModelFileKind::Projector {
                    span { class: "status-badge", "vision projector" }
                } else if model_file_kind(&model.name) == ModelFileKind::Booster {
                    button {
                        class: if boost { "level-pill on" } else { "level-pill" },
                        r#type: "button",
                        role: "switch",
                        aria_checked: "{boost}",
                        onclick: {
                            let tuning = tuning.clone();
                            move |_| change(&tuning, |t| t.boost = !t.boost)
                        },
                        if boost { "Booster on" } else { "Booster off" }
                    }
                } else if status.running && status.model == model.name {
                    span { class: "status-badge ok", "loaded" }
                } else {
                    button {
                        class: "btn ghost",
                        r#type: "button",
                        disabled: !status.installed || busy,
                        onclick: {
                            let start = ClientBody::LocalLlmStart {
                                model: model.name.clone(),
                                ctx: tuning.ctx,
                                threads: tuning.threads,
                            };
                            move |_| bridge::send_body(start.clone())
                        },
                        "Start"
                    }
                }
                button {
                    class: if *pending_delete.read() == model.name {
                        "btn danger"
                    } else {
                        "btn ghost"
                    },
                    r#type: "button",
                    onclick: {
                        let name = model.name.clone();
                        move |_| {
                            if *pending_delete.read() == name {
                                pending_delete.set(String::new());
                                bridge::send_body(ClientBody::LocalLlmDelete {
                                    name: name.clone(),
                                });
                            } else {
                                pending_delete.set(name.clone());
                            }
                        }
                    },
                    if *pending_delete.read() == model.name {
                        "Tap again to delete"
                    } else {
                        "Delete"
                    }
                }
            }
        }
        div { class: "row",
            button {
                class: "btn primary",
                r#type: "button",
                onclick: move |_| bridge::send_body(ClientBody::LocalLlmImport),
                "Import .gguf file"
            }
        }
    }
}

/// Preset download rows, each with its optional extras, plus a custom URL.
#[component]
fn Downloads(status: LocalLlmStatus) -> Element {
    let mut custom_url = use_signal(String::new);
    let downloading = status.downloading;
    let installed = |preset: &LocalModelPreset| status.models.iter().any(|m| m.name == preset.file);
    rsx! {
        div { class: "menu-group-title", "Download a model" }
        if downloading {
            p { class: "menu-note", "You can leave this page while the download finishes." }
        }
        for preset in LOCAL_MODEL_PRESETS.iter().filter(|preset| preset.extra_for.is_empty()) {
            DownloadRow { key: "{preset.id}", preset: *preset, installed: installed(preset), downloading }
            for extra in preset.extras() {
                DownloadRow { key: "{extra.id}", preset: *extra, installed: installed(extra), downloading }
            }
        }
        div { class: "field",
            label { r#for: "local-llm-url", "Hugging Face .gguf URL (editable)" }
            input {
                id: "local-llm-url",
                r#type: "text",
                value: "{custom_url}",
                placeholder: "https://huggingface.co/<repo>/resolve/main/<file>.gguf",
                oninput: move |event| custom_url.set(event.value()),
            }
        }
        div { class: "row",
            button {
                class: "btn primary",
                r#type: "button",
                disabled: downloading || custom_url.read().trim().is_empty(),
                onclick: move |_| {
                    bridge::send_body(ClientBody::LocalLlmDownload {
                        url: custom_url.read().trim().to_owned(),
                    });
                },
                "Download custom URL"
            }
        }
        p { class: "menu-note", "Downloads can resume after an interruption." }
        p { class: "menu-note",
            "Assistant test: 115 practice tasks made for Mesa, run on a computer. Your phone may differ."
        }
    }
}

#[component]
fn DownloadRow(preset: LocalModelPreset, installed: bool, downloading: bool) -> Element {
    let is_extra = !preset.extra_for.is_empty();
    rsx! {
        div { class: if is_extra { "row model-file model-extra" } else { "row model-file" },
            span { class: "mcp-settings-label",
                "{preset.label}"
                if is_extra { small { " · optional" } }
                if !preset.note.is_empty() {
                    small { class: "model-note", "{preset.note}" }
                }
            }
            span { class: "status-badge", "~{preset.approx_size_mb} MB" }
            if installed {
                span { class: "status-badge ok", "on device" }
            } else {
                button {
                    class: "btn ghost",
                    r#type: "button",
                    disabled: downloading,
                    onclick: move |_| {
                        bridge::send_body(ClientBody::LocalLlmDownload { url: preset.url() });
                    },
                    "Download"
                }
            }
        }
    }
}

/// Measure the selected model on every processor and show what came out.
#[component]
fn Speed(status: LocalLlmStatus) -> Element {
    let model = status.model.clone();
    let best = fastest(&status.speeds, &model).cloned();
    let results: Vec<_> = status
        .speeds
        .iter()
        .filter(|speed| speed.model == model)
        .collect();
    let has_booster = status.models.iter().any(|file| boosts(&file.name, &model));
    rsx! {
        div { class: "menu-group-title", "Speed on this phone" }
        if !model.is_empty() {
            p { class: "menu-note", dir: "ltr", "{model}" }
        }
        if !results.is_empty() {
            div { class: "speed-table", role: "table", aria_label: "Measured speed",
                div { class: "speed-row speed-head", role: "row",
                    span { role: "columnheader", "Runs on" }
                    span { role: "columnheader", "Reads" }
                    span { role: "columnheader", "Writes" }
                }
                for speed in results {
                    div {
                        key: "{speed.processor:?}-{speed.boosted}",
                        class: if best.as_ref() == Some(speed) { "speed-row best" } else { "speed-row" },
                        role: "row",
                        span { role: "cell",
                            {speed.processor.label()}
                            if speed.boosted { " + booster" }
                        }
                        if speed.works() {
                            span { role: "cell", "{speed.read}/s" }
                            span { role: "cell", "{speed.write}/s" }
                        } else {
                            span { role: "cell", class: "speed-problem", "{speed.error}" }
                        }
                    }
                }
            }
        }
        div { class: "row",
            if status.testing {
                button {
                    class: "btn ghost",
                    r#type: "button",
                    onclick: move |_| bridge::send_body(ClientBody::TestLocalSpeed { cancel: true }),
                    "Stop measuring"
                }
            } else {
                button {
                    class: "btn primary",
                    r#type: "button",
                    disabled: !status.installed || model.is_empty() || status.downloading,
                    onclick: move |_| bridge::send_body(ClientBody::TestLocalSpeed { cancel: false }),
                    "Find the fastest"
                }
            }
        }
        p { class: "menu-note",
            "Loads the model on the NPU, GPU and CPU in turn"
            if has_booster { ", with and without its booster" }
            ". This takes a few minutes. Auto then uses the fastest one that answers correctly. Speed is in tokens, which are pieces of words."
        }
    }
}

/// One line of choices, of which one is selected.
#[component]
fn Choices(label: String, options: Vec<(String, bool)>, on_select: EventHandler<usize>) -> Element {
    rsx! {
        div { class: "row",
            span { class: "menu-note", "{label}" }
            for (index, (text, selected)) in options.into_iter().enumerate() {
                button {
                    key: "{index}",
                    class: if selected { "level-pill on" } else { "level-pill" },
                    r#type: "button",
                    aria_pressed: "{selected}",
                    onclick: move |_| on_select.call(index),
                    "{text}"
                }
            }
        }
    }
}

/// Labels for `values`, with the current one marked.
fn options<T: PartialEq>(values: &[(T, &str)], current: &T) -> Vec<(String, bool)> {
    values
        .iter()
        .map(|(value, label)| ((*label).to_owned(), value == current))
        .collect()
}

const PROCESSORS: [LocalProcessor; 4] = [
    LocalProcessor::Auto,
    LocalProcessor::Npu,
    LocalProcessor::Gpu,
    LocalProcessor::Cpu,
];
const CONTEXTS: [(u32, &str); 3] = [(4096, "4K"), (8192, "8K"), (16384, "16K")];
const WRITE_THREADS: [(u32, &str); 4] = [(2, "2"), (4, "4"), (6, "6"), (8, "8")];
const READ_THREADS: [(u32, &str); 3] = [(4, "4"), (6, "6"), (8, "8")];
const REUSE: [(u32, &str); 4] = [(0, "Off"), (128, "128"), (256, "256"), (512, "512")];
const IDLE: [(u32, &str); 4] = [(5, "5m"), (10, "10m"), (30, "30m"), (0, "Never")];
const TOOLS: [(&str, &str); 3] = [("auto", "Auto (≥8K)"), ("on", "On"), ("off", "Off")];
const SWITCH: [(bool, &str); 2] = [(false, "Off"), (true, "On")];

/// Persisted on-device tuning controls (speed, reliability, tool policy).
#[component]
fn Tuning(status: LocalLlmStatus) -> Element {
    // Shared by every handler below, so that each stays one line.
    let tuning = use_memo(use_reactive!(|status| status.tuning.clone()));
    let set = move |edit: &dyn Fn(&mut LocalTuning)| change(&tuning.read(), |t| edit(t));
    let now = tuning.read().clone();
    let drafts: Vec<String> = std::iter::once(String::new())
        .chain(
            status
                .models
                .iter()
                .map(|file| file.name.clone())
                .filter(|name| mesa_proto::is_chat_model(name) && *name != status.model),
        )
        .collect();
    let processor = PROCESSORS.iter().position(|p| *p == now.processor);
    let tools = TOOLS.map(|(value, label)| (value.to_owned(), label));
    rsx! {
        div { class: "menu-group-title", "Runs on" }
        Segmented {
            label: "Processor".to_owned(),
            options: PROCESSORS.iter().map(|p| p.label().to_owned()).collect(),
            selected: processor.unwrap_or(0),
            on_select: move |index: usize| set(&|t| t.processor = PROCESSORS[index]),
        }
        p { class: "menu-note",
            "The NPU works on Snapdragon phones and is experimental. Changes apply on the next load."
        }
        Choices {
            label: "Context".to_owned(),
            options: options(&CONTEXTS, &now.ctx),
            on_select: move |index: usize| set(&|t| t.ctx = CONTEXTS[index].0),
        }
        Choices {
            label: "Response threads".to_owned(),
            options: options(&WRITE_THREADS, &now.threads),
            on_select: move |index: usize| set(&|t| t.threads = WRITE_THREADS[index].0),
        }
        Choices {
            label: "Prompt threads".to_owned(),
            options: options(&READ_THREADS, &now.threads_batch),
            on_select: move |index: usize| set(&|t| t.threads_batch = READ_THREADS[index].0),
        }
        Choices {
            label: "Flash Attention + Q8 cache".to_owned(),
            options: options(&SWITCH, &now.flash_attn),
            on_select: move |index: usize| set(&|t| t.flash_attn = SWITCH[index].0),
        }
        Choices {
            label: "KV cache reuse".to_owned(),
            options: options(&REUSE, &now.cache_reuse),
            on_select: move |index: usize| set(&|t| t.cache_reuse = REUSE[index].0),
        }
        Choices {
            label: "Idle stop".to_owned(),
            options: options(&IDLE, &now.idle_minutes),
            on_select: move |index: usize| set(&|t| t.idle_minutes = IDLE[index].0),
        }
        Choices {
            label: "Chat tools".to_owned(),
            options: options(&tools, &now.tool_calling),
            on_select: move |index: usize| set(&|t| t.tool_calling = TOOLS[index].0.to_owned()),
        }
        if drafts.len() > 1 {
            Choices {
                label: "Draft model (speculative)".to_owned(),
                options: drafts
                    .iter()
                    .map(|name| {
                        let label = if name.is_empty() { "Off" } else { name };
                        (label.to_owned(), *name == now.draft_model)
                    })
                    .collect(),
                on_select: {
                    let drafts = drafts.clone();
                    move |index: usize| set(&|t| t.draft_model.clone_from(&drafts[index]))
                },
            }
            p { class: "menu-note",
                "Optional tiny model from the same family (e.g. 0.5B for 3B–4B). A booster made for the model is better."
            }
        }
    }
}

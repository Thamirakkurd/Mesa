//! Providers & Models card for the on-device GGUF runtime.
//!
//! Everything here is a thin view over `LocalLlmStatus`: the `llama-server`
//! binary and models live in the Ubuntu guest, downloads/imports run in the
//! daemon, and the provider costs exactly $0 (no API key exists). Preset
//! download names are editable suggestions — any Hugging Face `resolve`
//! `.gguf` URL can be pasted into the custom field instead.

use dioxus::prelude::*;
use mesa_proto::{ClientBody, LocalLlmStatus, LOCAL_MODEL_PRESETS};

use crate::bridge;
use crate::format::format_size;
use crate::model::AppModel;

/// Context sizes offered by the runtime (`-c` ladder).
const CTX_CHOICES: [u32; 3] = [4096, 8192, 16384];

#[component]
pub fn LocalLlmCard(app: Signal<AppModel>) -> Element {
    let status: LocalLlmStatus = app.read().local_llm.clone();
    let mut ctx = use_signal(|| status.ctx.max(4096));
    let pending_delete = use_signal(String::new);
    // Refresh the scan when the card mounts so sizes/install state are live.
    use_effect(move || {
        bridge::send_body(ClientBody::LocalLlmRefresh);
    });
    // Seed the ctx selector from the daemon-reported status **once**: the
    // first frame after mount (the refresh above) carries the persisted
    // size, but later frames must not stomp a size the user just picked —
    // a progress update re-rendering the card would otherwise reset the
    // selector while the user is trying to change it.
    let mut seeded = use_signal(|| false);
    use_effect(move || {
        if *seeded.read() {
            return;
        }
        let latest = app.read().local_llm.ctx;
        if latest > 0 {
            ctx.set(latest.max(4096));
            seeded.set(true);
        }
    });
    let running = status.running;
    let busy = !status.message.is_empty() && status.progress < 100;
    // 0 is idle (or a failed attempt) and 100 is done, so only a value in
    // between means a transfer is running.
    let downloading = status.progress > 0 && status.progress < 100;
    let badge = if running {
        "Running · Local · $0"
    } else if status.installed {
        "Installed · Local · $0"
    } else {
        "Not installed · Local · $0"
    };
    rsx! {
        div { class: "menu-group",
            div { class: "menu-group-title", "Local GGUF (llama.cpp)" }
            div { class: "row",
                span {
                    class: if running { "status-badge ok" } else { "status-badge" },
                    "{badge}"
                }
                if running {
                    span { class: "status-badge", "RSS {status.rss_mb} MB" }
                }
                button {
                    class: "btn ghost",
                    r#type: "button",
                    onclick: move |_| bridge::send_body(ClientBody::LocalLlmRefresh),
                    "Refresh"
                }
            }
            if !status.message.is_empty() {
                p { class: "menu-note", "{status.message}" }
            }
            if busy {
                div { class: "row",
                    span { class: "status-badge", "{status.progress}%" }
                }
            }
            if !status.installed {
                div { class: "row",
                    button {
                        class: "btn primary",
                        r#type: "button",
                        onclick: move |_| bridge::send_body(ClientBody::LocalLlmInstall),
                        "Install llama-server"
                    }
                }
                p { class: "menu-note",
                    "Installs the ARM64 `llama-server` binary inside the Ubuntu \
                     guest on demand (apt package first, pinned download \
                     fallback). Nothing large is bundled in the APK."
                }
            }
            div { class: "row",
                span { class: "menu-note", "Context" }
                for choice in CTX_CHOICES {
                    button {
                        key: "{choice}",
                        class: if *ctx.read() == choice { "level-pill on" } else { "level-pill" },
                        r#type: "button",
                        onclick: move |_| ctx.set(choice),
                        "{choice / 1024}K"
                    }
                }
            }
            if running {
                div { class: "row",
                    span { class: "status-badge ok", "{status.model} · {status.ctx / 1024}K ctx" }
                    button {
                        class: "btn danger",
                        r#type: "button",
                        onclick: move |_| bridge::send_body(ClientBody::LocalLlmStop),
                        "Stop"
                    }
                }
            }
            LocalLlmModels { status, ctx, pending_delete }
            LocalLlmDownloads { downloading }
            p { class: "menu-note",
                "Downloads resume after interruptions. The local provider \
                 appears in Chat, Orchestrator roles and Table seats once a \
                 model is installed; the server stops itself after \
                 10 minutes idle."
            }
        }
    }
}

/// Installed-model rows (Start uses the card's chosen ctx; Delete is a
/// two-tap confirm held in `pending_delete`) plus the file-picker import.
#[component]
fn LocalLlmModels(
    status: LocalLlmStatus,
    ctx: Signal<u32>,
    mut pending_delete: Signal<String>,
) -> Element {
    let running = status.running;
    let status_threads = status.threads;
    rsx! {
        div { class: "menu-group-title", "Models on device" }
        if status.models.is_empty() {
            p { class: "menu-note", "No .gguf model yet — import one or download a preset." }
        }
        for model in status.models.iter() {
            div { class: "row", key: "{model.name}",
                span { class: "mcp-settings-label", "{model.name}" }
                span { class: "status-badge", "{format_size(model.size_bytes)}" }
                if running && status.model == model.name {
                    span { class: "status-badge ok", "loaded" }
                } else {
                    button {
                        class: "btn ghost",
                        r#type: "button",
                        disabled: !status.installed,
                        onclick: {
                            let name = model.name.clone();
                            let chosen_ctx = *ctx.read();
                            move |_| {
                                bridge::send_body(ClientBody::LocalLlmStart {
                                    model: name.clone(),
                                    ctx: chosen_ctx,
                                    threads: status_threads,
                                })
                            }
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

/// Preset download rows plus the editable custom Hugging Face URL field.
#[component]
fn LocalLlmDownloads(downloading: bool) -> Element {
    let mut custom_url = use_signal(String::new);
    rsx! {
        div { class: "menu-group-title", "Download a model" }
        if downloading {
            p { class: "menu-note", "A download is already in progress — wait for it to finish." }
        }
        for preset in LOCAL_MODEL_PRESETS {
            div { class: "row", key: "{preset.id}",
                span { class: "mcp-settings-label", "{preset.label}" }
                span { class: "status-badge", "~{preset.approx_size_mb} MB" }
                button {
                    class: "btn ghost",
                    r#type: "button",
                    disabled: downloading,
                    onclick: move |_| {
                        if !downloading {
                            bridge::send_body(ClientBody::LocalLlmDownload { url: preset.url() });
                        }
                    },
                    "Download"
                }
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
                    if !downloading {
                        bridge::send_body(ClientBody::LocalLlmDownload {
                            url: custom_url.read().trim().to_owned(),
                        });
                    }
                },
                "Download custom URL"
            }
        }
    }
}

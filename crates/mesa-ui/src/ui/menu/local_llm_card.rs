//! Providers & Models card for the on-device GGUF runtime.
//!
//! Model files stay in private storage. The bundled native worker runs
//! on the phone with no API key. Use a verified preset or supply a
//! Hugging Face `resolve` URL for a custom `.gguf` file.

use dioxus::prelude::*;
use mesa_proto::{ClientBody, LocalLlmStatus, LOCAL_MODEL_PRESETS};

use crate::bridge;
use crate::format::format_size;
use crate::model::AppModel;
use crate::ui::kit::parts::Segmented;

/// Context sizes offered by the runtime (`-c` ladder).
const CTX_CHOICES: [u32; 3] = [4096, 8192, 16384];

#[component]
pub fn LocalLlmCard(app: Signal<AppModel>) -> Element {
    let status: LocalLlmStatus = app.read().local_llm.clone();
    let mut ctx = use_signal(|| status.ctx.max(4096));
    let mut pending_delete = use_signal(String::new);
    let mut tab = use_signal(|| 0usize);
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
    let downloading = status.downloading;
    let starting = status.message.starts_with("Starting local");
    let label = if running {
        status.backend.as_str()
    } else if starting {
        "Loading…"
    } else if status.installed {
        "Ready"
    } else {
        "Engine unavailable"
    };
    rsx! {
        div { class: "menu-group local-models",
            div { class: "local-engine",
                div { class: "engine-info", role: "status",
                    span { class: "engine-kicker", "On this phone" }
                    strong { "{label}" }
                    if running {
                        span { "{status.model}" }
                        if status.rss_mb > 0 {
                            small { "{status.rss_mb} MB in memory" }
                        }
                    } else if !status.installed {
                        span { "Install a build with the ARM64 engine." }
                    } else if status.cpu_only {
                        span { "CPU only" }
                    } else {
                        span { "Auto · GPU when available" }
                    }
                }
                if running || starting {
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
            if !status.message.is_empty() && !starting && !status.message.starts_with("Local model failed to start:") {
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
                options: vec!["On device".to_owned(), "Download".to_owned(), "Tuning".to_owned()],
                selected: tab(),
                on_select: move |index| {
                    pending_delete.set(String::new());
                    tab.set(index);
                },
            }
            div { class: "local-tab", hidden: tab() != 0,
                LocalLlmModels { status: status.clone(), ctx, pending_delete }
            }
            div { class: "local-tab", hidden: tab() != 1,
                LocalLlmDownloads { downloading }
                p { class: "menu-note", "Downloads can resume after an interruption." }
            }
            div { class: "local-tab local-tuning", hidden: tab() != 2,
                div { class: "row",
                    span { class: "menu-note", "Context" }
                    for choice in CTX_CHOICES {
                        button {
                            key: "{choice}",
                            class: if *ctx.read() == choice { "level-pill on" } else { "level-pill" },
                            r#type: "button",
                            onclick: {
                                let s = status.clone();
                                move |_| {
                                    ctx.set(choice);
                                    send_local_settings(
                                        choice,
                                        s.threads,
                                        s.threads_batch,
                                        s.flash_attn,
                                        s.cache_reuse,
                                        s.idle_minutes,
                                        s.tool_calling.clone(),
                                        s.draft_model.clone(),
                                    );
                                }
                            },
                            "{choice / 1024}K"
                        }
                    }
                }
                LocalLlmTuning { status: status.clone(), ctx }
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
            div { class: "row model-file", key: "{model.name}",
                span { class: "mcp-settings-label", "{model.name}" }
                span { class: "status-badge", "{format_size(model.size_bytes)}" }
                if mesa_proto::is_vision_projector(&model.name) {
                    span { class: "status-badge", "vision projector" }
                } else if running && status.model == model.name {
                    span { class: "status-badge ok", "loaded" }
                } else {
                    button {
                        class: "btn ghost",
                        r#type: "button",
                        disabled: !status.installed || status.message.starts_with("Starting local"),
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
            p { class: "menu-note", "You can leave this page while the download finishes." }
        }
        for preset in LOCAL_MODEL_PRESETS {
            div { class: "row model-file", key: "{preset.id}",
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

/// Persisted on-device tuning controls (speed, reliability, tool policy).
#[component]
fn LocalLlmTuning(status: LocalLlmStatus, ctx: Signal<u32>) -> Element {
    let cur_ctx = *ctx.read();
    let threads = status.threads.max(1);
    let threads_batch = status.threads_batch.max(1);
    let flash_attn = status.flash_attn;
    let cache_reuse = status.cache_reuse;
    let idle_minutes = status.idle_minutes;
    let tool_calling = if status.tool_calling.is_empty() {
        "auto".to_owned()
    } else {
        status.tool_calling.clone()
    };
    let draft_model = status.draft_model.clone();
    let draft_choices: Vec<String> = status
        .models
        .iter()
        .filter(|entry| {
            !mesa_proto::is_vision_projector(&entry.name) && entry.name != status.model
        })
        .map(|entry| entry.name.clone())
        .collect();
    let tool_choices: [(&str, &str); 3] = [("auto", "Auto (≥8K)"), ("on", "On"), ("off", "Off")];
    let idle_choices: [(u32, &str); 4] = [(5, "5m"), (10, "10m"), (30, "30m"), (0, "Always")];
    let reuse_choices: [(u32, &str); 4] = [(0, "Off"), (128, "128"), (256, "256"), (512, "512")];
    rsx! {
        Segmented {
            label: "Processing".to_owned(),
            options: vec!["Auto".to_owned(), "CPU only".to_owned()],
            selected: usize::from(status.cpu_only),
            on_select: move |index| bridge::send_body(ClientBody::SetLocalCpuOnly { enabled: index == 1 }),
        }
        p { class: "menu-note",
            "Auto tries the GPU first. CPU only disables Flash Attention. Changes apply on the next load."
        }
        div { class: "row",
            span { class: "menu-note", "Response threads" }
            for choice in [2_u32, 4, 6, 8] {
                button {
                    key: "t-{choice}",
                    class: if threads == choice { "level-pill on" } else { "level-pill" },
                    r#type: "button",
                    onclick: {
                        let tc = tool_calling.clone();
                        let dm = draft_model.clone();
                        move |_| send_local_settings(
                            cur_ctx,
                            choice,
                            threads_batch,
                            flash_attn,
                            cache_reuse,
                            idle_minutes,
                            tc.clone(),
                            dm.clone(),
                        )
                    },
                    "{choice}"
                }
            }
        }
        div { class: "row",
            span { class: "menu-note", "Prompt threads" }
            for choice in [4_u32, 6, 8] {
                button {
                    key: "tb-{choice}",
                    class: if threads_batch == choice { "level-pill on" } else { "level-pill" },
                    r#type: "button",
                    onclick: {
                        let tc = tool_calling.clone();
                        let dm = draft_model.clone();
                        move |_| send_local_settings(
                            cur_ctx,
                            threads,
                            choice,
                            flash_attn,
                            cache_reuse,
                            idle_minutes,
                            tc.clone(),
                            dm.clone(),
                        )
                    },
                    "{choice}"
                }
            }
        }
        div { class: "row",
            span { class: "menu-note", "Flash Attention + Q8 cache" }
            button {
                disabled: status.cpu_only,
                class: if flash_attn && !status.cpu_only { "level-pill on" } else { "level-pill" },
                r#type: "button",
                onclick: {
                    let tc = tool_calling.clone();
                    let dm = draft_model.clone();
                    move |_| send_local_settings(
                        cur_ctx,
                        threads,
                        threads_batch,
                        !flash_attn,
                        cache_reuse,
                        idle_minutes,
                        tc.clone(),
                        dm.clone(),
                    )
                },
                if flash_attn && !status.cpu_only { "On" } else { "Off" }
            }
        }
        div { class: "row",
            span { class: "menu-note", "KV cache reuse" }
            for (val, label) in reuse_choices {
                button {
                    key: "cr-{val}",
                    class: if cache_reuse == val { "level-pill on" } else { "level-pill" },
                    r#type: "button",
                    onclick: {
                        let tc = tool_calling.clone();
                        let dm = draft_model.clone();
                        move |_| send_local_settings(
                            cur_ctx,
                            threads,
                            threads_batch,
                            flash_attn,
                            val,
                            idle_minutes,
                            tc.clone(),
                            dm.clone(),
                        )
                    },
                    "{label}"
                }
            }
        }
        div { class: "row",
            span { class: "menu-note", "Idle stop" }
            for (val, label) in idle_choices {
                button {
                    key: "idle-{val}",
                    class: if idle_minutes == val { "level-pill on" } else { "level-pill" },
                    r#type: "button",
                    onclick: {
                        let tc = tool_calling.clone();
                        let dm = draft_model.clone();
                        move |_| send_local_settings(
                            cur_ctx,
                            threads,
                            threads_batch,
                            flash_attn,
                            cache_reuse,
                            val,
                            tc.clone(),
                            dm.clone(),
                        )
                    },
                    "{label}"
                }
            }
        }
        div { class: "row",
            span { class: "menu-note", "Chat tools" }
            for (val, label) in tool_choices {
                button {
                    key: "tools-{val}",
                    class: if tool_calling == val { "level-pill on" } else { "level-pill" },
                    r#type: "button",
                    onclick: {
                        let dm = draft_model.clone();
                        move |_| send_local_settings(
                            cur_ctx,
                            threads,
                            threads_batch,
                            flash_attn,
                            cache_reuse,
                            idle_minutes,
                            val.to_owned(),
                            dm.clone(),
                        )
                    },
                    "{label}"
                }
            }
        }
        if !draft_choices.is_empty() {
            div { class: "row",
                span { class: "menu-note", "Draft model (speculative)" }
                button {
                    key: "draft-off",
                    class: if draft_model.is_empty() { "level-pill on" } else { "level-pill" },
                    r#type: "button",
                    onclick: {
                        let tc = tool_calling.clone();
                        move |_| send_local_settings(
                            cur_ctx,
                            threads,
                            threads_batch,
                            flash_attn,
                            cache_reuse,
                            idle_minutes,
                            tc.clone(),
                            String::new(),
                        )
                    },
                    "Off"
                }
                for choice in draft_choices.iter() {
                    button {
                        key: "draft-{choice}",
                        class: if draft_model == *choice { "level-pill on" } else { "level-pill" },
                        r#type: "button",
                        onclick: {
                            let tc = tool_calling.clone();
                            let dm = choice.clone();
                            move |_| send_local_settings(
                                cur_ctx,
                                threads,
                                threads_batch,
                                flash_attn,
                                cache_reuse,
                                idle_minutes,
                                tc.clone(),
                                dm.clone(),
                            )
                        },
                        "{choice}"
                    }
                }
            }
            p { class: "menu-note",
                "Optional tiny model from the same family (e.g. 0.5B for 3B–4B) for faster decode."
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn send_local_settings(
    ctx: u32,
    threads: u32,
    threads_batch: u32,
    flash_attn: bool,
    cache_reuse: u32,
    idle_minutes: u32,
    tool_calling: String,
    draft_model: String,
) {
    bridge::send_body(ClientBody::SetLocalLlmSettings {
        ctx,
        threads,
        threads_batch,
        flash_attn,
        cache_reuse,
        idle_minutes,
        tool_calling,
        draft_model,
    });
}

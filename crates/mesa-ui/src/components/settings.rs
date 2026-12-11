//! Providers & Models sheet: non-secret provider metadata and key management.
//!
//! The key value only exists in the local password input and is sent straight
//! to the daemon's native vault; it is never persisted in this crate.

use dioxus::prelude::*;
use gloo_timers::future::TimeoutFuture;
use mesa_proto::{AppearanceMode, ClientBody, ProviderInfo, QuotaSettings};

use crate::app_model::AppModel;
use crate::bridge;
use crate::components::harness::HarnessCard;
use crate::components::local_llm_card::LocalLlmCard;
use crate::components::overlay::Overlay;
use crate::components::sheet::Sheet;

// The `.field input` rule in mesa.css has no textarea counterpart; mirror it.
const TEXTAREA_STYLE: &str = concat!(
    "width:100%;min-height:72px;padding:10px 12px;border:1px solid var(--line);",
    "border-radius:10px;background:var(--surface-2);color:var(--text);",
    "font-size:14px;resize:vertical;",
);

#[component]
pub fn SettingsSheet(mut app: Signal<AppModel>, mut overlay: Signal<Overlay>) -> Element {
    let providers = app.read().providers.clone();
    let notice = app.read().notice.clone();
    let appearance = app.read().appearance;
    let mcp_active = app.read().enabled_mcp_count();
    let skills_count = app.read().skills.iter().filter(|row| row.enabled).count();
    let dev_installed = app
        .read()
        .dev_tools
        .iter()
        .filter(|row| row.installed)
        .count();
    let dev_total = app.read().dev_tools.len();
    let auto_commit = app.read().auto_commit_global;
    let modes: Vec<(AppearanceMode, &'static str, bool)> = AppearanceMode::ALL
        .into_iter()
        .map(|mode| (mode, mode.label(), mode == appearance))
        .collect();
    rsx! {
        Sheet {
            title: "Providers & Models".to_string(),
            on_close: move |_| overlay.set(Overlay::None),
            div { class: "settings-sheet",
                div { class: "menu-group",
                    div { class: "menu-group-title", "Appearance" }
                    div { class: "pill-row",
                        for (mode, label, active) in modes {
                            button {
                                key: "{label}",
                                class: if active { "level-pill on" } else { "level-pill" },
                                r#type: "button",
                                onclick: move |_| app.write().set_appearance(mode),
                                "{label}"
                            }
                        }
                    }
                }
                ShizukuPanel { app }
                VoicePanel { app }
                UsagePanel { app }
                div { class: "menu-group",
                    button {
                        class: "mcp-settings-row",
                        r#type: "button",
                        onclick: move |_| overlay.set(Overlay::McpServers),
                        span { class: "mcp-settings-label", "MCP Servers" }
                        span { class: "status-badge", "{mcp_active} active" }
                        span { class: "model-chevron", "▸" }
                    }
                }
                div { class: "menu-group",
                    button {
                        class: "mcp-settings-row",
                        r#type: "button",
                        onclick: move |_| overlay.set(Overlay::Skills),
                        span { class: "mcp-settings-label", "Skills Hub" }
                        span { class: "status-badge", "{skills_count} active" }
                        span { class: "model-chevron", "▸" }
                    }
                }
                AutoCommitPanel { auto_commit }
                ToolLoopPanel { app }
                QuotaSaverPanel { app }
                QuotaHistoryPanel { app }
                div { class: "menu-group",
                    button {
                        class: "mcp-settings-row",
                        r#type: "button",
                        onclick: move |_| overlay.set(Overlay::DevTools),
                        span { class: "mcp-settings-label", "Developer tools" }
                        span { class: "status-badge", "{dev_installed} / {dev_total} installed" }
                        span { class: "model-chevron", "▸" }
                    }
                }
                div { class: "menu-group",
                    button {
                        class: "mcp-settings-row",
                        r#type: "button",
                        onclick: move |_| overlay.set(Overlay::Backup),
                        span { class: "mcp-settings-label", "Backup & Restore" }
                        span { class: "model-chevron", "▸" }
                    }
                }
                p { class: "menu-group-title",
                    "Keys are stored in AndroidKeyStore — never in SQLite or WebView storage."
                }
                for info in providers {
                    if info.config.provider_id != mesa_proto::LOCAL_GGUF_PROVIDER_ID {
                        ProviderEditor {
                            key: "{info.config.provider_id}",
                            info,
                        }
                    }
                }
                LocalLlmCard { app }
                h3 { class: "menu-group-title", "CLI Harnesses (In-App)" }
                p { class: "menu-group-title",
                    "Official agy, claude and dsh binaries run inside Ubuntu PRoot."
                }
                HarnessCard { app, id: mesa_proto::HarnessId::Agy }
                HarnessCard { app, id: mesa_proto::HarnessId::Claude }
                HarnessCard { app, id: mesa_proto::HarnessId::Deepseek }
                if let Some(models_notice) = notice.as_ref().filter(|n| n.scope == "models") {
                    span {
                        class: if models_notice.ok { "status-badge ok" } else { "field-warn" },
                        "{models_notice.text}"
                    }
                }
            }
        }
    }
}

/// Global default for deterministic post-turn commits; projects may override.
#[component]
fn AutoCommitPanel(auto_commit: bool) -> Element {
    rsx! {
        div { class: "menu-group",
            div { class: "menu-group-title", "Auto-Commit After Turn" }
            div { class: "pill-row",
                button {
                    class: if !auto_commit { "level-pill on" } else { "level-pill" },
                    r#type: "button",
                    onclick: move |_| bridge::send_body(ClientBody::SetAutoCommitGlobal {
                        enabled: false,
                    }),
                    "Off"
                }
                button {
                    class: if auto_commit { "level-pill on" } else { "level-pill" },
                    r#type: "button",
                    onclick: move |_| bridge::send_body(ClientBody::SetAutoCommitGlobal {
                        enabled: true,
                    }),
                    "On"
                }
            }
            p { class: "menu-note", "Override in Git. Deterministic message, no extra model call." }
        }
    }
}

/// API tool-loop iteration cap stepper (10..=100, default 40).
#[component]
fn ToolLoopPanel(app: Signal<AppModel>) -> Element {
    let cap = app.read().tool_loop_cap_or_default();
    rsx! {
        div { class: "menu-group",
            div { class: "menu-group-title", "API Tool Loop" }
            div { class: "pill-row",
                button {
                    class: "level-pill",
                    r#type: "button",
                    onclick: move |_| app.write().set_tool_loop_cap(cap.saturating_sub(1)),
                    "-"
                }
                span { class: "status-badge", "{cap}" }
                button {
                    class: "level-pill",
                    r#type: "button",
                    onclick: move |_| app.write().set_tool_loop_cap(cap + 1),
                    "+"
                }
            }
            p { class: "menu-note",
                "Max tool iterations per turn (10-100, default 40). A capped turn offers Continue."
            }
        }
    }
}

/// Assemble Quota Saver values from the panel's current primitives.
fn quota_values(
    cache_breakpoints: bool,
    prune_images_keep_turns: u32,
    tool_output_cap_bytes: u32,
    digest_after_tool_turns: u32,
    llm_commit_messages: bool,
) -> QuotaSettings {
    QuotaSettings {
        cache_breakpoints,
        prune_images_keep_turns,
        tool_output_cap_bytes,
        digest_after_tool_turns,
        llm_commit_messages,
    }
}

/// Quota Saver: prompt-cache breakpoints and tool-output compaction.
#[component]
fn QuotaSaverPanel(app: Signal<AppModel>) -> Element {
    let settings = app.read().quota_settings.clone();
    let cache = settings.cache_breakpoints;
    let prune = settings.prune_images_keep_turns;
    let cap = settings.tool_output_cap_bytes;
    let digest = settings.digest_after_tool_turns;
    let llm = settings.llm_commit_messages;
    let cap_down = cap.saturating_sub(1024).max(2048);
    let cap_up = cap.saturating_add(1024).min(32_768);
    rsx! {
        div { class: "menu-group",
            div { class: "menu-group-title", "Quota Saver" }
            p { class: "menu-note", "Prompt cache breakpoints" }
            div { class: "pill-row",
                button {
                    class: if cache { "level-pill" } else { "level-pill on" },
                    r#type: "button",
                    onclick: move |_| {
                        app.write().set_quota_settings(quota_values(false, prune, cap, digest, llm))
                    },
                    "Off"
                }
                button {
                    class: if cache { "level-pill on" } else { "level-pill" },
                    r#type: "button",
                    onclick: move |_| {
                        app.write().set_quota_settings(quota_values(true, prune, cap, digest, llm))
                    },
                    "On"
                }
            }
            p { class: "menu-note",
                "Marks system, tools and the newest turn (Anthropic/gateway)."
            }
            p { class: "menu-note", "Keep recent screenshots (image turns)" }
            div { class: "pill-row",
                button {
                    class: "level-pill",
                    r#type: "button",
                    onclick: move |_| {
                        app.write().set_quota_settings(
                            quota_values(cache, prune.saturating_sub(1), cap, digest, llm),
                        )
                    },
                    "-"
                }
                span { class: "status-badge", "{prune}" }
                button {
                    class: "level-pill",
                    r#type: "button",
                    onclick: move |_| {
                        app.write().set_quota_settings(
                            quota_values(cache, prune.saturating_add(1).min(10), cap, digest, llm),
                        )
                    },
                    "+"
                }
            }
            p { class: "menu-note", "Tool output cap (bytes, 2048-32768)" }
            div { class: "pill-row",
                button {
                    class: "level-pill",
                    r#type: "button",
                    onclick: move |_| {
                        app.write().set_quota_settings(
                            quota_values(cache, prune, cap_down, digest, llm),
                        )
                    },
                    "-"
                }
                span { class: "status-badge", "{cap} B" }
                button {
                    class: "level-pill",
                    r#type: "button",
                    onclick: move |_| {
                        app.write().set_quota_settings(
                            quota_values(cache, prune, cap_up, digest, llm),
                        )
                    },
                    "+"
                }
            }
        }
    }
}

/// Rolling history digests and the auto-commit message style.
#[component]
fn QuotaHistoryPanel(app: Signal<AppModel>) -> Element {
    let settings = app.read().quota_settings.clone();
    let cache = settings.cache_breakpoints;
    let prune = settings.prune_images_keep_turns;
    let cap = settings.tool_output_cap_bytes;
    let digest = settings.digest_after_tool_turns;
    let llm = settings.llm_commit_messages;
    let digest_up = digest.saturating_add(1).min(20);
    rsx! {
        div { class: "menu-group",
            div { class: "menu-group-title", "Quota History & Commits" }
            p { class: "menu-note", "Digest older tool results after (tool turns)" }
            div { class: "pill-row",
                button {
                    class: "level-pill",
                    r#type: "button",
                    onclick: move |_| {
                        app.write().set_quota_settings(
                            quota_values(cache, prune, cap, digest.saturating_sub(1), llm),
                        )
                    },
                    "-"
                }
                span { class: "status-badge", "{digest}" }
                button {
                    class: "level-pill",
                    r#type: "button",
                    onclick: move |_| {
                        app.write().set_quota_settings(
                            quota_values(cache, prune, cap, digest_up, llm),
                        )
                    },
                    "+"
                }
            }
            p { class: "menu-note", "Prompt-derived commit messages" }
            div { class: "pill-row",
                button {
                    class: if llm { "level-pill" } else { "level-pill on" },
                    r#type: "button",
                    onclick: move |_| {
                        app.write().set_quota_settings(
                            quota_values(cache, prune, cap, digest, false),
                        )
                    },
                    "Off"
                }
                button {
                    class: if llm { "level-pill on" } else { "level-pill" },
                    r#type: "button",
                    onclick: move |_| {
                        app.write().set_quota_settings(
                            quota_values(cache, prune, cap, digest, true),
                        )
                    },
                    "On"
                }
            }
            p { class: "menu-note",
                "Off uses the deterministic stat-only commit message; zero extra model calls."
            }
        }
    }
}

/// Shizuku host-bridge status plus the one-tap probe and Stop controls.
#[component]
fn ShizukuPanel(app: Signal<AppModel>) -> Element {
    let status = app.read().shizuku.clone();
    let active = app.read().pilot_active;
    let overlay_on = app.read().pilot_overlay;
    let selftest_running = app.read().pilot_selftest_running;
    let connected = status.state.connected();
    let badge = status.badge();
    rsx! {
        div { class: "menu-group",
            div { class: "menu-group-title", "Shizuku & mesa-pilot" }
            div { class: "row",
                span {
                    class: if connected { "status-badge ok" } else { "status-badge" },
                    "{badge}"
                }
                button {
                    class: "btn ghost",
                    r#type: "button",
                    onclick: move |_| bridge::send_body(ClientBody::CheckShizuku),
                    "Check Shizuku"
                }
                button {
                    class: "btn ghost",
                    r#type: "button",
                    disabled: selftest_running,
                    onclick: move |_| {
                        app.write().pilot_selftest_running = true;
                        bridge::send_body(ClientBody::TestBackgroundPilot);
                    },
                    "Test Background Pilot"
                }
                if active {
                    button {
                        class: "btn danger",
                        r#type: "button",
                        onclick: move |_| bridge::send_body(ClientBody::StopPilot),
                        "Stop Pilot"
                    }
                }
                if !connected {
                    button {
                        class: "btn primary",
                        r#type: "button",
                        onclick: move |_| bridge::send_body(ClientBody::ProvisionShizuku),
                        "Install Shizuku"
                    }
                    button {
                        class: "btn ghost",
                        r#type: "button",
                        onclick: move |_| bridge::send_body(ClientBody::ImportShizukuDex),
                        "Import rish_shizuku.dex"
                    }
                }
            }
            PilotSelfTestView { app }
            if !status.message.is_empty() {
                p { class: "menu-note", "{status.message}" }
            }
            p { class: "menu-note",
                "MCP tools run on the Android host through rish — never raw Binder inside PRoot."
            }
            div { class: "pill-row",
                button {
                    class: if overlay_on { "level-pill on" } else { "level-pill" },
                    r#type: "button",
                    onclick: move |_| bridge::send_body(ClientBody::SetPilotOverlay {
                        enabled: true,
                    }),
                    "Pill On"
                }
                button {
                    class: if !overlay_on { "level-pill on" } else { "level-pill" },
                    r#type: "button",
                    onclick: move |_| bridge::send_body(ClientBody::SetPilotOverlay {
                        enabled: false,
                    }),
                    "Pill Off"
                }
            }
            p { class: "menu-note",
                "Floating pill shows the live pilot step over other apps. \
                 Android may ask for the draw-over permission; the pill hides \
                 itself during screenshots and burst captures."
            }
        }
    }
}

/// Zero-token background pilot self-test timeline: the overall PASS/FAIL
/// verdict with FGS state, then one row per step (mark, name, ms) with
/// its detail in a clipped monospace scroll area.
#[component]
fn PilotSelfTestView(app: Signal<AppModel>) -> Element {
    let running = app.read().pilot_selftest_running;
    let report = app.read().pilot_selftest.clone();
    let verdict = if report.as_ref().is_some_and(|row| row.passed) {
        "PASS"
    } else {
        "FAIL"
    };
    let verdict_class = if verdict == "PASS" {
        "status-badge ok"
    } else {
        "status-badge fail"
    };
    let fgs_label = report
        .as_ref()
        .map_or("", |row| if row.fgs_active { "on" } else { "off" });
    rsx! {
        if running {
            p { class: "menu-note", "Background pilot test running…" }
        }
        if let Some(report) = report.as_ref() {
            div { class: "pilot-selftest",
                div { class: "row",
                    span { class: "{verdict_class}", "{verdict}" }
                    span { class: "status-badge", "FGS {fgs_label}" }
                }
                for step in report.steps.iter() {
                    div { key: "{step.name}", class: "pilot-selftest-step",
                        div { class: "row",
                            span {
                                if step.ok {
                                    "✓"
                                } else {
                                    "✗"
                                }
                            }
                            span { "{step.name}" }
                            span { class: "status-badge", "{step.ms} ms" }
                        }
                        pre { class: "pilot-selftest-detail", "{step.detail}" }
                    }
                }
            }
        }
    }
}

/// Local Whisper voice engine toggle. Hidden entirely when the daemon's
/// guest probe found no `whisper-cli`; the instant `SpeechRecognizer`
/// shim stays the default either way.
#[component]
fn VoicePanel(app: Signal<AppModel>) -> Element {
    let available = app.read().voice_whisper_available;
    let whisper = app.read().voice_engine_is_whisper();
    if !available {
        return rsx! {};
    }
    rsx! {
        div { class: "menu-group",
            div { class: "menu-group-title", "Voice Input" }
            div { class: "pill-row",
                button {
                    class: if whisper { "level-pill on" } else { "level-pill" },
                    r#type: "button",
                    onclick: move |_| app.write().set_voice_engine("whisper"),
                    "Local Whisper"
                }
                button {
                    class: if !whisper { "level-pill on" } else { "level-pill" },
                    r#type: "button",
                    onclick: move |_| app.write().set_voice_engine("speech"),
                    "Android Speech"
                }
            }
            p { class: "menu-note",
                "Local Whisper records on-device and transcribes in the \
                 Ubuntu guest; Android Speech is instant and uses the \
                 device recognizer."
            }
        }
    }
}

/// One provider card. Local drafts are seeded from the daemon's non-secret
/// config; the password input always starts empty because the key is never
/// sent back to the UI.
#[component]
pub fn ProviderEditor(info: ProviderInfo) -> Element {
    let seed_base = info.config.base_url.clone();
    let seed_model = info.config.default_model.clone();
    let seed_custom = info.config.custom_models.join("\n");
    let seed_enabled = info.config.enabled;
    let key_input = use_signal(String::new);
    let mut base_url = use_signal(move || seed_base);
    let mut default_model = use_signal(move || seed_model);
    let mut custom_models = use_signal(move || seed_custom);
    let mut enabled = use_signal(move || seed_enabled);
    let saved = use_signal(|| false);
    let warning = use_signal(|| None::<String>);

    let provider_id = info.config.provider_id.clone();
    let key_id = provider_id.clone();
    let name = info.config.display_name.clone();
    let custom = provider_id == "custom";
    let placeholder = default_base_url(&provider_id);
    let configured = info.has_api_key;
    let badge = if configured {
        "status-badge ok"
    } else {
        "status-badge"
    };
    let badge_text = if configured { "Configured" } else { "Not set" };

    rsx! {
        div { class: "provider-block",
            div { class: "row",
                strong { "{name}" }
                span { class: "{badge}", "{badge_text}" }
            }
            KeyField { provider_id: key_id, configured: info.has_api_key, key_input }
            div { class: "field",
                label { "Base URL" }
                input {
                    r#type: "url",
                    placeholder: "{placeholder}",
                    value: "{base_url()}",
                    oninput: move |event| base_url.set(event.value()),
                }
                if custom {
                    span { "Required for custom providers (OpenAI-compatible)." }
                }
            }
            div { class: "field",
                label { "Default model" }
                input {
                    r#type: "text",
                    value: "{default_model()}",
                    oninput: move |event| default_model.set(event.value()),
                }
            }
            div { class: "field",
                label { "Custom model IDs (one per line)" }
                textarea {
                    style: TEXTAREA_STYLE,
                    rows: "3",
                    placeholder: "One model id per line",
                    value: "{custom_models()}",
                    oninput: move |event| custom_models.set(event.value()),
                }
            }
            label { class: "row",
                input {
                    r#type: "checkbox",
                    checked: enabled(),
                    onchange: move |event| enabled.set(event.checked()),
                }
                "Enabled"
            }
            ProviderActions {
                is_custom: custom,
                provider_id,
                base_url,
                default_model,
                custom_models,
                enabled,
                saved,
                warning,
            }
        }
    }
}

/// Save/refresh actions and their inline validation notices.
#[component]
fn ProviderActions(
    is_custom: bool,
    provider_id: String,
    base_url: Signal<String>,
    default_model: Signal<String>,
    custom_models: Signal<String>,
    enabled: Signal<bool>,
    saved: Signal<bool>,
    mut warning: Signal<Option<String>>,
) -> Element {
    let save_id = provider_id.clone();
    let refresh_id = provider_id.clone();
    let refresh_visible = provider_id == "opencode";
    rsx! {
        div { class: "row",
            button {
                class: "btn",
                r#type: "button",
                onclick: move |_| {
                    let models: Vec<String> = custom_models
                        .read()
                        .lines()
                        .map(str::trim)
                        .filter(|line| !line.is_empty())
                        .map(str::to_owned)
                        .collect();
                    let warning_text = if enabled()
                        && default_model.read().trim().is_empty()
                        && models.iter().all(|model| model.trim().is_empty())
                    {
                        Some(
                            "Enabled, but no model is set — it won't appear in the model picker."
                                .to_owned(),
                        )
                    } else if is_custom && base_url.read().trim().is_empty() {
                        Some("Base URL is required for Custom providers.".to_owned())
                    } else {
                        None
                    };
                    warning.set(warning_text);
                    bridge::send_body(ClientBody::SaveProviderConfig {
                        provider_id: save_id.clone(),
                        base_url: base_url.read().clone(),
                        default_model: default_model.read().clone(),
                        custom_models: models,
                        enabled: enabled(),
                    });
                    flash_saved(saved);
                },
                "Save"
            }
            if saved() {
                span { class: "status-badge ok", "Saved" }
            }
        }
        if let Some(text) = warning() {
            span { class: "field-warn", "{text}" }
        }
        if refresh_visible {
            div { class: "row",
                button {
                    class: "btn ghost",
                    r#type: "button",
                    onclick: move |_| bridge::send_body(ClientBody::RefreshProviderModels {
                        provider_id: refresh_id.clone(),
                    }),
                    "Refresh models"
                }
            }
        }
    }
}

/// Password entry plus save/clear actions. The clear button only appears once
/// a key is configured, and always sends an empty value to erase it.
#[component]
fn KeyField(provider_id: String, configured: bool, mut key_input: Signal<String>) -> Element {
    let save_id = provider_id.clone();
    let clear_id = provider_id.clone();
    rsx! {
        div { class: "field",
            label { "API key" }
            input {
                r#type: "password",
                autocomplete: "off",
                placeholder: "Paste API key",
                value: "{key_input()}",
                oninput: move |event| key_input.set(event.value()),
            }
            div { class: "row",
                button {
                    class: "btn primary",
                    r#type: "button",
                    onclick: move |_| {
                        let secret = key_input.read().clone();
                        if !secret.is_empty() {
                            bridge::send_body(ClientBody::SetProviderApiKey {
                                provider_id: save_id.clone(),
                                api_key: secret,
                            });
                        }
                        key_input.set(String::new());
                    },
                    "Save key"
                }
                if configured {
                    button {
                        class: "btn ghost",
                        r#type: "button",
                        onclick: move |_| bridge::send_body(ClientBody::SetProviderApiKey {
                            provider_id: clear_id.clone(),
                            api_key: String::new(),
                        }),
                        "Clear"
                    }
                }
            }
        }
    }
}

/// Usage & Quota: today / 7-day / total tokens with USD (`$`) estimates,
/// cache hit rate, and per-provider / per-harness breakdowns. Refresh
/// re-asks the daemon; the footer toggle persists on the daemon side.
#[component]
fn UsagePanel(app: Signal<AppModel>) -> Element {
    let mut requested = use_signal(|| false);
    use_effect(move || {
        if !requested() {
            requested.set(true);
            bridge::send_body(ClientBody::RequestUsageSummary);
        }
    });
    let summary = app.read().usage_summary.clone();
    let footer_on = app.read().usage_footer_enabled;
    let (today, week, total, hit, providers, harnesses) = match &summary {
        Some(s) => (
            crate::app_model::usage_bucket_line("Today", &s.today),
            crate::app_model::usage_bucket_line("7-day", &s.last_7_days),
            crate::app_model::usage_bucket_line("Total", &s.total),
            s.total.cache_hit_percent(),
            s.by_provider
                .iter()
                .map(|row| {
                    format!(
                        "{} — {} · {} turns",
                        row.key,
                        crate::app_model::format_usd(row.cost_micro_usd),
                        row.turns
                    )
                })
                .collect::<Vec<_>>(),
            s.by_harness
                .iter()
                .map(|row| {
                    format!(
                        "{} — {} · {} turns",
                        row.key,
                        crate::app_model::format_usd(row.cost_micro_usd),
                        row.turns
                    )
                })
                .collect::<Vec<_>>(),
        ),
        None => (
            "Today — loading…".to_owned(),
            "7-day — loading…".to_owned(),
            "Total — loading…".to_owned(),
            0,
            Vec::new(),
            Vec::new(),
        ),
    };
    rsx! {
        div { class: "menu-group usage-panel",
            div { class: "menu-group-title", "Usage & Quota" }
            div { class: "usage-line", "{today}" }
            div { class: "usage-line", "{week}" }
            div { class: "usage-line", "{total}" }
            div { class: "usage-line", "Cache hit {hit}%" }
            if !providers.is_empty() {
                div { class: "menu-group-title", "By provider" }
                for line in providers {
                    div { class: "usage-line", "{line}" }
                }
            }
            if !harnesses.is_empty() {
                div { class: "menu-group-title", "By harness" }
                for line in harnesses {
                    div { class: "usage-line", "{line}" }
                }
            }
            div { class: "pill-row",
                button {
                    class: "btn ghost",
                    r#type: "button",
                    onclick: move |_| {
                        bridge::send_body(ClientBody::RequestUsageSummary);
                    },
                    "Refresh"
                }
                button {
                    class: "btn ghost",
                    r#type: "button",
                    onclick: move |_| {
                        bridge::send_body(ClientBody::SetUsageFooter {
                            enabled: !footer_on,
                        });
                    },
                    if footer_on {
                        "Per-turn footer: On"
                    } else {
                        "Per-turn footer: Off"
                    }
                }
            }
        }
    }
}

/// Show the confirmation note briefly, then let the sheet return to normal.
fn flash_saved(mut saved: Signal<bool>) {
    saved.set(true);
    spawn(async move {
        TimeoutFuture::new(1400).await;
        saved.set(false);
    });
}

/// Placeholder shown when a base-url field is emptied.
fn default_base_url(provider_id: &str) -> &'static str {
    match provider_id {
        "anthropic" => "https://api.anthropic.com",
        "openai" => "https://api.openai.com/v1",
        "gemini" => "https://generativelanguage.googleapis.com",
        "opencode" => "https://opencode.ai/zen/go",
        _ => "https://your-openai-compatible-endpoint/v1",
    }
}

//! Settings pages: provider metadata and key management, agent, voice,
//! phone control, usage and integrations.
//!
//! The key value only exists in the local password input and is sent straight
//! to the daemon's native vault; it is never persisted in this crate.

use dioxus::prelude::*;
use gloo_timers::future::TimeoutFuture;
use mesa_proto::{AppearanceMode, ClientBody, ProviderInfo, QuotaSettings};

use crate::bridge;
use crate::model::AppModel;
use crate::ui::kit::icons::{Icon, IconName};
use crate::ui::kit::parts::{FieldLabel, Group, Row, RowEnd, RowTone, Segmented, SwitchRow};
use crate::ui::menu::local_llm_card::LocalLlmCard;
use crate::ui::menu::updates::UpdatesCard;
use crate::ui::shell::nav::{MenuRoute, Nav, SettingsPage};
use crate::ui::shell::overlay::Overlay;

/// One Settings page: the panels that used to share a single long sheet,
/// regrouped by topic.
#[component]
pub fn SettingsPageBody(
    app: Signal<AppModel>,
    overlay: Signal<Overlay>,
    page: SettingsPage,
) -> Element {
    let auto_commit = app.read().auto_commit_global;
    rsx! {
        div { class: "page settings-sheet", style: "padding: 0;",
            match page {
                SettingsPage::Appearance => rsx! { AppearancePanel { app } },
                SettingsPage::Providers => rsx! { ProvidersPage { app } },
                SettingsPage::Agent => rsx! {
                    ApprovalsPanel { app }
                    AutoCommitPanel { auto_commit }
                    Group {
                        SettingsLink { page: SettingsPage::Quota }
                        SettingsLink { page: SettingsPage::QuotaHistory }
                    }
                },
                SettingsPage::PhoneControl => rsx! { ShizukuPanel { app } },
                SettingsPage::Voice => rsx! {
                    Group {
                        SettingsLink {
                            page: SettingsPage::VoiceInput,
                            summary: if app.read().voice_engine_is_whisper() {
                                "Local Whisper".to_owned()
                            } else {
                                "Android Speech".to_owned()
                            },
                        }
                        SettingsLink {
                            page: SettingsPage::VoiceOutput,
                            summary: if app.read().tts_engine.eq_ignore_ascii_case("neural") {
                                format!("Local voice · {}", app.read().tts_voice)
                            } else {
                                "Android TTS".to_owned()
                            },
                        }
                    }
                },
                SettingsPage::VoiceInput | SettingsPage::VoiceOutput => rsx! {
                    VoicePanel { app, input: page == SettingsPage::VoiceInput }
                },
                SettingsPage::Local => rsx! { LocalLlmCard { app } },
                SettingsPage::Quota => rsx! { QuotaSaverPanel { app } },
                SettingsPage::QuotaHistory => rsx! { QuotaHistoryPanel { app } },
                SettingsPage::Usage => rsx! { UsagePanel { app } },
                SettingsPage::Integrations => rsx! { IntegrationsPage { app, overlay } },
                SettingsPage::Updates => rsx! { UpdatesCard { app } },
            }
        }
    }
}

/// Forget the permissions granted for this session.
#[component]
fn ApprovalsPanel(mut app: Signal<AppModel>) -> Element {
    rsx! {
        FieldLabel { text: "Permissions".to_owned() }
        Group {
            Row {
                label: "Reset session approvals".to_owned(),
                sub: "Ask again before each action that was allowed for this session".to_owned(),
                tone: RowTone::Danger,
                on_tap: move |_| app.write().reset_session_approvals(),
            }
        }
    }
}

/// Paper / Ink / System, then the motion switch.
#[component]
fn AppearancePanel(mut app: Signal<AppModel>) -> Element {
    let appearance = app.read().appearance;
    let modes: Vec<(AppearanceMode, &'static str, bool)> = AppearanceMode::ALL
        .into_iter()
        .map(|mode| (mode, mode.label(), mode == appearance))
        .collect();
    let mut reduced = use_signal(|| bridge::pref("mesa.motion").as_deref() == Some("reduced"));
    rsx! {
        div { class: "menu-group",
            div { class: "menu-group-title", "Theme" }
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
        Group {
            SwitchRow {
                label: "Reduce motion".to_owned(),
                sub: "Skip the paper-sliding animations".to_owned(),
                on: reduced(),
                on_toggle: move |_| {
                    let value = !reduced();
                    reduced.set(value);
                    bridge::set_motion(value);
                },
            }
        }
    }
}

#[component]
fn SettingsLink(page: SettingsPage, #[props(default)] summary: String) -> Element {
    let nav = use_context::<Nav>();
    rsx! {
        Row {
            label: page.title().to_owned(),
            sub: if summary.is_empty() { page.hint().to_owned() } else { summary },
            end: RowEnd::Chevron,
            on_tap: move |_| nav.push(MenuRoute::Page(page)),
        }
    }
}

/// Only mount a password field for the provider the user chose.
#[component]
fn ProvidersPage(app: Signal<AppModel>) -> Element {
    use mesa_proto::HarnessId;
    let nav = use_context::<Nav>();
    let model = app.read();
    let local = &model.local_llm;
    let local_label = if local.running {
        format!("Running · {}", local.model)
    } else if local.installed {
        format!("{} on device · Downloads and tuning", local.models.len())
    } else {
        "Install llama.cpp or import a GGUF file".to_owned()
    };
    let notice = model.notice.clone();
    rsx! {
        Group {
            SettingsLink { page: SettingsPage::Local, summary: local_label }
        }
        FieldLabel { text: "API providers".to_owned() }
        Group {
            for info in &model.providers {
                if info.config.provider_id != mesa_proto::LOCAL_GGUF_PROVIDER_ID {
                    Row {
                        key: "{info.config.provider_id}",
                        label: info.config.display_name.clone(),
                        sub: if !info.config.enabled {
                            "Disabled".to_owned()
                        } else if !info.has_api_key {
                            "No API key".to_owned()
                        } else if info.config.default_model.is_empty() {
                            "Key saved".to_owned()
                        } else {
                            format!("Key saved · {}", info.config.default_model)
                        },
                        end: RowEnd::Chevron,
                        on_tap: {
                            let id = info.config.provider_id.clone();
                            move |_| nav.push(MenuRoute::Provider(id.clone()))
                        },
                    }
                }
            }
        }
        p { class: "kit-note", "Mesa stores keys in AndroidKeyStore." }
        FieldLabel { text: "Command line · Ubuntu".to_owned() }
        Group {
            for (id, name) in [
                (HarnessId::Agy, "Antigravity"),
                (HarnessId::Claude, "Claude Code"),
                (HarnessId::Deepseek, "DeepSeek"),
            ] {
                Row {
                    key: "{id.as_str()}",
                    label: name.to_owned(),
                    sub: model.harnesses.get(&id).map_or_else(
                        || "Set up".to_owned(),
                        |info| format!("{} · {}", id.as_str(), info.state.as_str()),
                    ),
                    end: RowEnd::Chevron,
                    on_tap: move |_| nav.push(MenuRoute::Harness(id)),
                }
            }
        }
        if let Some(models_notice) = notice.as_ref().filter(|n| n.scope == "models") {
            span {
                class: if models_notice.ok { "status-badge ok" } else { "field-warn" },
                "{models_notice.text}"
            }
        }
    }
}

/// MCP servers, Skills Hub, developer tools and backup: each opens its sheet.
#[component]
pub(super) fn IntegrationsPage(app: Signal<AppModel>, mut overlay: Signal<Overlay>) -> Element {
    let mcp_active = app.read().enabled_mcp_count();
    let skills_count = app.read().skills.iter().filter(|row| row.enabled).count();
    let dev_installed = app
        .read()
        .dev_tools
        .iter()
        .filter(|row| row.installed)
        .count();
    let dev_total = app.read().dev_tools.len();
    rsx! {
        Group {
            Row {
                label: "MCP servers".to_owned(),
                sub: format!("{mcp_active} active"),
                end: RowEnd::Chevron,
                on_tap: move |_| overlay.set(Overlay::McpServers),
            }
            Row {
                label: "Skills Hub".to_owned(),
                sub: format!("{skills_count} active"),
                end: RowEnd::Chevron,
                on_tap: move |_| overlay.set(Overlay::Skills),
            }
            Row {
                label: "Developer tools".to_owned(),
                sub: format!("{dev_installed} / {dev_total} installed"),
                end: RowEnd::Chevron,
                on_tap: move |_| overlay.set(Overlay::DevTools),
            }
            Row {
                label: "Backup & Restore".to_owned(),
                sub: String::new(),
                end: RowEnd::Chevron,
                on_tap: move |_| overlay.set(Overlay::Backup),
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

/// Assemble Quota Saver values from the panel's current primitives.
fn quota_values(
    cache_breakpoints: bool,
    prune_images_keep_turns: u32,
    tool_output_cap_bytes: u32,
    digest_after_tool_turns: u32,
    llm_commit_messages: bool,
    max_tool_turns: u32,
) -> QuotaSettings {
    QuotaSettings {
        cache_breakpoints,
        prune_images_keep_turns,
        tool_output_cap_bytes,
        digest_after_tool_turns,
        llm_commit_messages,
        max_tool_turns,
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
    let max_tool_turns = settings.max_tool_turns;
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
                        app.write().set_quota_settings(quota_values(false, prune, cap, digest, llm, max_tool_turns))
                    },
                    "Off"
                }
                button {
                    class: if cache { "level-pill on" } else { "level-pill" },
                    r#type: "button",
                    onclick: move |_| {
                        app.write().set_quota_settings(quota_values(true, prune, cap, digest, llm, max_tool_turns))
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
                            quota_values(cache, prune.saturating_sub(1), cap, digest, llm, max_tool_turns),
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
                            quota_values(cache, prune.saturating_add(1).min(10), cap, digest, llm, max_tool_turns),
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
                            quota_values(cache, prune, cap_down, digest, llm, max_tool_turns),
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
                            quota_values(cache, prune, cap_up, digest, llm, max_tool_turns),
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
    let max_tool_turns = settings.max_tool_turns;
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
                            quota_values(cache, prune, cap, digest.saturating_sub(1), llm, max_tool_turns),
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
                            quota_values(cache, prune, cap, digest_up, llm, max_tool_turns),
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
                            quota_values(cache, prune, cap, digest, false, max_tool_turns),
                        )
                    },
                    "Off"
                }
                button {
                    class: if llm { "level-pill on" } else { "level-pill" },
                    r#type: "button",
                    onclick: move |_| {
                        app.write().set_quota_settings(
                            quota_values(cache, prune, cap, digest, true, max_tool_turns),
                        )
                    },
                    "On"
                }
            }
            p { class: "menu-note",
                "Off uses the deterministic stat-only commit message; zero extra model calls."
            }
            p { class: "menu-note", "Tool loop ceiling (scales the hard turn limit, 10-100)" }
            div { class: "pill-row",
                button {
                    class: "level-pill",
                    r#type: "button",
                    onclick: move |_| {
                        app.write().set_quota_settings(
                            quota_values(
                                cache,
                                prune,
                                cap,
                                digest,
                                llm,
                                (max_tool_turns.saturating_sub(5)).max(10)
                            ),
                        )
                    },
                    "-"
                }
                span { class: "status-badge", "{max_tool_turns}" }
                button {
                    class: "level-pill",
                    r#type: "button",
                    onclick: move |_| {
                        app.write().set_quota_settings(
                            quota_values(
                                cache,
                                prune,
                                cap,
                                digest,
                                llm,
                                (max_tool_turns.saturating_add(5)).min(100)
                            ),
                        )
                    },
                    "+"
                }
            }
            p { class: "menu-note",
                "The limit is ten times this value (at least 1000 turns): a long task is never cut off, only a stuck model hits the wall."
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
                    class: "btn outline",
                    r#type: "button",
                    onclick: move |_| bridge::send_body(ClientBody::CheckShizuku),
                    "Check Shizuku"
                }
                button {
                    class: "btn outline",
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
            if !status.message.is_empty() && !badge.contains(&status.message) {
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
                                    Icon { name: IconName::Check, size: 16 }
                                } else {
                                    Icon { name: IconName::Close, size: 16 }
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

/// Voice input engine. Always renders: the Android recogniser (the default)
/// is listed with its status, and the local `whisper-cli` row shows
/// "Not installed" with the guest install action until the daemon's probe
/// finds it.
#[component]
fn VoicePanel(app: Signal<AppModel>, input: bool) -> Element {
    let available = app.read().voice_whisper_available;
    let installing = app.read().voice_whisper_installing;
    let selected_model = {
        let raw = app.read().voice_whisper_model.clone();
        if raw.trim().is_empty() {
            "base".to_owned()
        } else {
            raw
        }
    };
    let installed_models = app.read().voice_whisper_installed_models.clone();
    let whisper = available && app.read().voice_engine_is_whisper();
    let voice_notice = app
        .read()
        .notice
        .clone()
        .filter(|note| note.scope == "voice");
    let models = [
        ("tiny", "Tiny", "~77 MB · fastest multilingual"),
        ("tiny.en", "Tiny (English)", "~75 MB · fastest English"),
        ("base", "Base", "~148 MB · balanced"),
        ("small-q5_1", "Small Q5_1", "~190 MB · fast + accurate"),
        ("small", "Small", "~488 MB · high accuracy"),
        (
            "large-v3-turbo-q5_0",
            "Large v3 Turbo Q5_0",
            "~574 MB · best multilingual",
        ),
    ];
    let mut custom_stt_url = use_signal(String::new);
    let mut custom_tts_url = use_signal(String::new);
    let tts_engine = {
        let raw = app.read().tts_engine.clone();
        if raw.eq_ignore_ascii_case("neural") {
            "neural".to_owned()
        } else {
            "android".to_owned()
        }
    };
    let tts_voice = {
        let raw = app.read().tts_voice.clone();
        if raw.trim().is_empty() {
            "piper-en-amy".to_owned()
        } else {
            raw
        }
    };
    let tts_available = app.read().tts_neural_available;
    let tts_installing = app.read().tts_neural_installing;
    let tts_installed = app.read().tts_installed_voices.clone();
    let tts_voices = [
        (
            "piper-en-amy",
            "Amy (US English · Piper)",
            "~60 MB · fast & warm",
        ),
        (
            "piper-en-lessac",
            "Lessac (US English · Piper)",
            "~60 MB · crisp",
        ),
        (
            "piper-en-alba",
            "Alba (UK English · Piper)",
            "~60 MB · British",
        ),
        (
            "piper-ar-kareem",
            "Kareem (Arabic · Piper)",
            "~60 MB · Arabic",
        ),
        (
            "kokoro-en-v1",
            "Kokoro 82M (English)",
            "~320 MB · studio quality",
        ),
    ];
    let selected_installed = installed_models.iter().any(|item| item == &selected_model);
    let selected_label = models
        .iter()
        .find(|(id, _, _)| *id == selected_model)
        .map_or(selected_model.as_str(), |(_, label, _)| *label);
    let install_id = selected_model.clone();
    let custom_installed_stt: Vec<String> = installed_models
        .iter()
        .filter(|id| !models.iter().any(|(preset, _, _)| preset == &id.as_str()))
        .cloned()
        .collect();
    let custom_installed_tts: Vec<String> = tts_installed
        .iter()
        .filter(|id| {
            !tts_voices
                .iter()
                .any(|(preset, _, _)| preset == &id.as_str())
        })
        .cloned()
        .collect();
    rsx! {
        div { class: "voice-options",
            if input {
                FieldLabel { text: "Recognition engine".to_owned() }
                Group {
                    Row {
                        label: "Android Speech".to_owned(),
                        sub: if whisper {
                            "Instant device recognizer".to_owned()
                        } else {
                            "Active · instant device recognizer".to_owned()
                        },
                        end: if whisper { RowEnd::None } else { RowEnd::Check },
                        on_tap: move |_| app.write().set_voice_engine("speech"),
                    }
                    Row {
                        label: "Local Whisper".to_owned(),
                        tone: if available { RowTone::Normal } else { RowTone::Dim },
                        sub: if installing {
                            "Installing whisper-server / model…".to_owned()
                        } else if !available {
                            "Install a model below to enable".to_owned()
                        } else if whisper {
                            format!("Active · {selected_label} (persistent server)")
                        } else {
                            format!("Installed · {selected_label} in the Ubuntu guest")
                        },
                        end: if whisper { RowEnd::Check } else { RowEnd::None },
                        on_tap: move |_| {
                            if available {
                                app.write().set_voice_engine("whisper");
                            }
                        },
                    }
                }
                FieldLabel { text: "Whisper models".to_owned() }
                Group {
                    for (id, label, desc) in models {
                        {
                            let id_owned = id.to_owned();
                            let id_del = id.to_owned();
                            let is_selected = selected_model == id;
                            let is_installed = installed_models.iter().any(|item| item == id);
                            let sub = if is_installed && is_selected {
                                format!("{desc} · active")
                            } else if is_installed {
                                format!("{desc} · installed")
                            } else {
                                format!("{desc} · not downloaded")
                            };
                            rsx! {
                                div { key: "{id}", class: "voice-choice",
                                    Row {
                                        label: label.to_owned(),
                                        sub,
                                        end: if is_selected { RowEnd::Check } else { RowEnd::None },
                                        on_tap: move |_| {
                                            bridge::send_body(ClientBody::SetWhisperModel {
                                                model: id_owned.clone(),
                                            });
                                        },
                                    }
                                    if is_installed {
                                        div { class: "row",
                                            button {
                                                class: "btn ghost",
                                                r#type: "button",
                                                onclick: move |_| bridge::send_body(
                                                    ClientBody::DeleteWhisperModel {
                                                        model: id_del.clone(),
                                                    },
                                                ),
                                                "Remove"
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                    for custom in custom_installed_stt {
                        {
                            let id_pick = custom.clone();
                            let id_del = custom.clone();
                            let is_selected = selected_model == custom;
                            rsx! {
                                div { key: "stt-{custom}",
                                    Row {
                                        label: custom.clone(),
                                        sub: if is_selected {
                                            "Custom model · active".to_owned()
                                        } else {
                                            "Custom model · installed".to_owned()
                                        },
                                        end: if is_selected { RowEnd::Check } else { RowEnd::None },
                                        on_tap: move |_| bridge::send_body(
                                            ClientBody::SetWhisperModel {
                                                model: id_pick.clone(),
                                            },
                                        ),
                                    }
                                    div { class: "row",
                                        button {
                                            class: "btn ghost",
                                            r#type: "button",
                                            onclick: move |_| bridge::send_body(
                                                ClientBody::DeleteWhisperModel {
                                                    model: id_del.clone(),
                                                },
                                            ),
                                            "Remove"
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
                if !available || !selected_installed {
                    div { class: "row",
                        button {
                            class: "btn primary",
                            r#type: "button",
                            disabled: installing,
                            onclick: move |_| bridge::send_body(ClientBody::InstallWhisperModel {
                                model: install_id.clone(),
                            }),
                            if installing {
                                "Downloading…"
                            } else {
                                "Download {selected_label}"
                            }
                        }
                        if installing {
                            span { class: "status-badge", "Installing" }
                        }
                    }
                    p { class: "menu-note",
                        "Builds whisper-cli + persistent whisper-server (once) and downloads \
                         the selected SHA-256 verified model inside the Ubuntu guest."
                    }
                }
                div { class: "field",
                    label { r#for: "custom-stt-url", "Custom Whisper GGML .bin URL" }
                    input {
                        id: "custom-stt-url",
                        r#type: "text",
                        value: "{custom_stt_url}",
                        placeholder: "https://huggingface.co/.../ggml-model.bin",
                        oninput: move |e| custom_stt_url.set(e.value()),
                    }
                }
                div { class: "row",
                    button {
                        class: "btn ghost",
                        r#type: "button",
                        disabled: installing || custom_stt_url.read().trim().is_empty(),
                        onclick: move |_| {
                            let url = custom_stt_url.read().trim().to_owned();
                            if !url.is_empty() {
                                bridge::send_body(ClientBody::InstallWhisperCustomUrl { url });
                                custom_stt_url.set(String::new());
                            }
                        },
                        "Install custom STT model"
                    }
                }
            } else {
                FieldLabel { text: "Speech engine".to_owned() }
                Group {
                    Row {
                        label: "Android TTS".to_owned(),
                        sub: "Built-in device voice (instant, zero download)".to_owned(),
                        end: if tts_engine == "android" { RowEnd::Check } else { RowEnd::None },
                        on_tap: move |_| bridge::send_body(ClientBody::SetTtsEngine {
                            engine: "android".to_owned(),
                        }),
                    }
                    Row {
                        label: "Local Neural TTS (Piper / Kokoro)".to_owned(),
                        tone: if tts_available { RowTone::Normal } else { RowTone::Dim },
                        sub: if tts_installing {
                            "Installing sherpa-onnx voice…".to_owned()
                        } else if tts_available {
                            format!("Natural offline voice · active: {tts_voice}")
                        } else {
                            "Install a voice below to enable".to_owned()
                        },
                        end: if tts_engine == "neural" { RowEnd::Check } else { RowEnd::None },
                        on_tap: move |_| {
                            if tts_available {
                                bridge::send_body(ClientBody::SetTtsEngine {
                                    engine: "neural".to_owned(),
                                });
                            }
                        },
                    }
                }
                FieldLabel { text: "Offline voices".to_owned() }
                Group {
                    for (id, label, desc) in tts_voices {
                        {
                            let id_sel = id.to_owned();
                            let id_inst = id.to_owned();
                            let id_prev = id.to_owned();
                            let id_del = id.to_owned();
                            let is_installed = tts_installed.iter().any(|v| v == id);
                            let is_selected = is_installed && tts_voice == id;
                            let sub = if is_installed && is_selected {
                                format!("{desc} · active")
                            } else if is_installed {
                                format!("{desc} · installed")
                            } else {
                                format!("{desc} · not installed")
                            };
                            rsx! {
                                div { key: "tts-{id}", class: "voice-choice",
                                    Row {
                                        label: label.to_owned(),
                                        sub,
                                        end: if is_selected { RowEnd::Check } else { RowEnd::None },
                                        on_tap: move |_| {
                                            if is_installed {
                                                bridge::send_body(ClientBody::SetTtsVoice {
                                                    voice: id_sel.clone(),
                                                });
                                            }
                                        },
                                    }
                                    div { class: "row",
                                        if is_installed {
                                            button {
                                                class: "btn ghost",
                                                r#type: "button",
                                                onclick: move |_| bridge::send_body(
                                                    ClientBody::PreviewTtsVoice {
                                                        voice: id_prev.clone(),
                                                    },
                                                ),
                                                "Preview"
                                            }
                                            button {
                                                class: "btn ghost",
                                                r#type: "button",
                                                onclick: move |_| bridge::send_body(
                                                    ClientBody::DeleteTtsVoice {
                                                        voice: id_del.clone(),
                                                    },
                                                ),
                                                "Remove"
                                            }
                                        } else {
                                            button {
                                                class: "btn primary",
                                                r#type: "button",
                                                disabled: tts_installing,
                                                onclick: move |_| bridge::send_body(
                                                    ClientBody::InstallTtsVoice {
                                                        voice: id_inst.clone(),
                                                    },
                                                ),
                                                if tts_installing { "Installing…" } else { "Install" }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                    for custom in custom_installed_tts {
                        {
                            let id_sel = custom.clone();
                            let id_prev = custom.clone();
                            let id_del = custom.clone();
                            let is_selected = tts_voice == custom;
                            rsx! {
                                div { key: "tts-c-{custom}",
                                    Row {
                                        label: custom.clone(),
                                        sub: if is_selected {
                                            "Custom voice · active".to_owned()
                                        } else {
                                            "Custom voice · installed".to_owned()
                                        },
                                        end: if is_selected { RowEnd::Check } else { RowEnd::None },
                                        on_tap: move |_| bridge::send_body(ClientBody::SetTtsVoice {
                                            voice: id_sel.clone(),
                                        }),
                                    }
                                    div { class: "row",
                                        button {
                                            class: "btn ghost",
                                            r#type: "button",
                                            onclick: move |_| bridge::send_body(
                                                ClientBody::PreviewTtsVoice {
                                                    voice: id_prev.clone(),
                                                },
                                            ),
                                            "Preview"
                                        }
                                        button {
                                            class: "btn ghost",
                                            r#type: "button",
                                            onclick: move |_| bridge::send_body(
                                                ClientBody::DeleteTtsVoice {
                                                    voice: id_del.clone(),
                                                },
                                            ),
                                            "Remove"
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
                div { class: "field",
                    label { r#for: "custom-tts-url", "Custom Piper/Kokoro voice archive URL" }
                    input {
                        id: "custom-tts-url",
                        r#type: "text",
                        value: "{custom_tts_url}",
                        placeholder: "https://.../voice.tar.bz2",
                        oninput: move |e| custom_tts_url.set(e.value()),
                    }
                }
                div { class: "row",
                    button {
                        class: "btn ghost",
                        r#type: "button",
                        disabled: tts_installing || custom_tts_url.read().trim().is_empty(),
                        onclick: move |_| {
                            let url = custom_tts_url.read().trim().to_owned();
                            if !url.is_empty() {
                                bridge::send_body(ClientBody::InstallTtsCustomUrl { url });
                                custom_tts_url.set(String::new());
                            }
                        },
                        "Install custom voice"
                    }
                }
            }
            if let Some(note) = voice_notice {
                p {
                    class: if note.ok { "status-badge ok" } else { "field-warn" },
                    "{note.text}"
                }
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
                    class: "settings-textarea",
                    rows: "3",
                    placeholder: "One model id per line",
                    value: "{custom_models()}",
                    oninput: move |event| custom_models.set(event.value()),
                }
            }
            label { class: "checkbox-row",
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

/// Password entry plus save/remove actions. Saving an empty field is a no-op
/// (it never erases the vault key); the Remove button only appears once a key
/// is configured and is the only action that sends an empty value.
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
                    disabled: key_input.read().trim().is_empty(),
                    onclick: move |_| {
                        let secret = key_input.read().trim().to_owned();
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
                        "Remove key"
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
    use crate::model::{compact_tokens, format_usd, usage_bucket_line};
    let mut window = use_signal(|| 0usize);
    let mut breakdown = use_signal(|| 0usize);
    use_effect(move || bridge::send_body(ClientBody::RequestUsageSummary));
    let model = app.read();
    let footer = model.usage_footer_enabled;
    rsx! {
        div { class: "usage-panel",
            if let Some(summary) = &model.usage_summary {
                {
                    let periods = [("Today", &summary.today), ("7 days", &summary.last_7_days), ("All time", &summary.total)];
                    let (label, bucket) = periods[window()];
                    let hit = bucket.cache_hit_percent();
                    let rows = if breakdown() == 0 { &summary.by_provider } else { &summary.by_harness };
                    rsx! {
                        Segmented {
                            label: "Usage period".to_owned(),
                            options: periods.iter().map(|(name, _)| (*name).to_owned()).collect::<Vec<_>>(),
                            selected: window(),
                            on_select: move |value| window.set(value),
                        }
                        {rsx! {
                            section { key: "{label}", class: "usage-overview", aria_label: usage_bucket_line(label, bucket),
                                span { class: "assistant-caption", "Cost · {label}" }
                                strong { class: "usage-cost", "{format_usd(bucket.cost_micro_usd)}" }
                                div { class: "usage-tokens",
                                    for (name, count) in [
                                        ("Input", bucket.input_tokens),
                                        ("Cached", bucket.cached_input_tokens),
                                        ("Output", bucket.output_tokens),
                                    ] {
                                        div { key: "{name}",
                                            span { "{name}" }
                                            strong { "{compact_tokens(count)}" }
                                        }
                                    }
                                }
                                div { class: "usage-cache",
                                    span { "Cache hits" }
                                    strong { "{hit}%" }
                                }
                                div { class: "cache-track", aria_hidden: "true",
                                    span { style: "width: {hit}%;" }
                                }
                            }
                        }}
                        FieldLabel { text: "All-time breakdown".to_owned() }
                        Segmented {
                            label: "Break down cost by".to_owned(),
                            options: vec!["Provider".to_owned(), "Harness".to_owned()],
                            selected: breakdown(),
                            on_select: move |value| breakdown.set(value),
                        }
                        if rows.is_empty() {
                            p { class: "empty-note", "No recorded turns." }
                        } else {
                            Group {
                                for row in rows {
                                    div { key: "{row.key}", class: "kit-row static",
                                        span { class: "kit-row-text",
                                            span { class: "kit-row-label", "{row.key}" }
                                            span { class: "kit-row-sub", "{row.turns} turns" }
                                        }
                                        strong { "{format_usd(row.cost_micro_usd)}" }
                                    }
                                }
                            }
                        }
                    }
                }
            } else {
                p { role: "status", "Loading usage…" }
            }
            Group {
                SwitchRow {
                    label: "Show usage below each reply".to_owned(),
                    on: footer,
                    on_toggle: move |_| bridge::send_body(ClientBody::SetUsageFooter {
                        enabled: !footer,
                    }),
                }
                Row {
                    label: "Refresh usage".to_owned(),
                    on_tap: move |_| bridge::send_body(ClientBody::RequestUsageSummary),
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

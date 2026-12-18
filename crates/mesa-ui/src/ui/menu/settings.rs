//! Settings pages: provider metadata and key management, agent, voice,
//! phone control, usage and integrations.
//!
//! The key value only exists in the local password input and is sent straight
//! to the daemon's native vault; it is never persisted in this crate.

use dioxus::prelude::*;
use gloo_timers::future::TimeoutFuture;
use mesa_proto::{
    describe_live_outcome, interpret_live_target, match_live_label, validate_live_label,
    AppearanceMode, ClientBody, LiveCandidate, LiveMatch, PilotLiveOutcome, PilotLiveTone,
    PilotSessionPhase, ProviderInfo, QuotaSettings, SpeechSetupView, LOCAL_GGUF_PROVIDER_ID,
};

use crate::bridge;
use crate::model::{AppModel, SessionModelOption};
use crate::ui::kit::icons::{Icon, IconName};
use crate::ui::kit::parts::{FieldLabel, Group, Row, RowTone, SwitchRow};
use crate::ui::kit::ListRow;
use crate::ui::menu::harness::HarnessCard;
use crate::ui::menu::local_llm_card::LocalLlmCard;
use crate::ui::menu::updates::UpdatesCard;
use crate::ui::shell::nav::SettingsPage;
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
            match page.resolve() {
                SettingsPage::Appearance => rsx! { AppearancePanel { app } },
                SettingsPage::Providers => rsx! { ProvidersPage { app } },
                SettingsPage::Agent => rsx! {
                    ApprovalsPanel { app }
                    AutoCommitPanel { auto_commit }
                    QuotaSaverPanel { app }
                    QuotaHistoryPanel { app }
                },
                SettingsPage::Assistant => rsx! { AssistantPanel { app, overlay } },
                SettingsPage::Voice => rsx! { VoicePanel { app } },
                SettingsPage::Usage => rsx! { UsagePanel { app } },
                SettingsPage::Integrations => rsx! { IntegrationsPage { app, overlay } },
                SettingsPage::Updates => rsx! { UpdatesCard { app } },
                SettingsPage::PhoneControl => rsx! { AssistantPanel { app, overlay } },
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

/// API keys, the local model and the three CLI harnesses.
#[component]
fn ProvidersPage(app: Signal<AppModel>) -> Element {
    let providers = app.read().providers.clone();
    let notice = app.read().notice.clone();
    rsx! {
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

/// MCP servers, Skills Hub, developer tools and backup: each opens its sheet.
#[component]
fn IntegrationsPage(app: Signal<AppModel>, mut overlay: Signal<Overlay>) -> Element {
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
        div { class: "group flat",
            ListRow {
                title: "MCP servers".to_owned(),
                sub: format!("{mcp_active} active"),
                trailing: String::new(),
                busy: false,
                active: false,
                on_tap: move |_| overlay.set(Overlay::McpServers),
                on_long: move |_| {},
            }
            ListRow {
                title: "Skills Hub".to_owned(),
                sub: format!("{skills_count} active"),
                trailing: String::new(),
                busy: false,
                active: false,
                on_tap: move |_| overlay.set(Overlay::Skills),
                on_long: move |_| {},
            }
            ListRow {
                title: "Developer tools".to_owned(),
                sub: format!("{dev_installed} / {dev_total} installed"),
                trailing: String::new(),
                busy: false,
                active: false,
                on_tap: move |_| overlay.set(Overlay::DevTools),
                on_long: move |_| {},
            }
            ListRow {
                title: "Backup & Restore".to_owned(),
                sub: String::new(),
                trailing: String::new(),
                busy: false,
                active: false,
                on_tap: move |_| overlay.set(Overlay::Backup),
                on_long: move |_| {},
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
            details { class: "changelog",
                summary { "Advanced · Pilot and Preview" }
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
                     itself during screenshots and burst captures. The assistant \
                     mic works without it."
                }
                PilotSessionPanel { app }
                PilotLivePanel { app }
            }
        }
    }
}

/// Pilot Live (Preview): find one control on screen. Nothing is tapped.
///
/// The target and the interpreted label are this panel's own drafts, never
/// a chat draft. Rust owns the run, the pill and the single screen read; this
/// panel edits drafts, starts or stops a run, and shows its status line.
#[component]
fn PilotLivePanel(app: Signal<AppModel>) -> Element {
    let view = app.read().pilot_live.clone();
    let mut target = use_signal(String::new);
    let mut label = use_signal(String::new);
    let mut seen_revision = use_signal(|| 0_u64);
    // Speech fills the target from Rust. Adopt each new runtime revision once,
    // so text typed since is never overwritten.
    use_effect(move || {
        let live = app.read().pilot_live.clone();
        if live.target_revision != *seen_revision.peek() {
            seen_revision.set(live.target_revision);
            target.set(live.target);
            label.set(live.label);
        }
    });
    let target_text = target.read().clone();
    let label_text = label.read().clone();
    // The edited label is literal (Start uses it as it stands), so check it as typed.
    let label_error = match validate_live_label(&label_text) {
        Ok(_) => "",
        Err(err) => err.message(),
    };
    let listening = view.listening;
    let running = !view.run_id.is_empty();
    let tone_class = live_tone_class(view.tone);
    let message = view.message.clone();
    rsx! {
        div { class: "pilot-live",
            p { class: "menu-note", "Find a control on screen. Nothing will be tapped." }
            label { class: "pilot-live-field",
                span { "Control to find" }
                input {
                    class: "pilot-live-input",
                    r#type: "text",
                    value: "{target_text}",
                    placeholder: "Search, Find Search or Tap Search",
                    oninput: move |event| {
                        let text = event.value();
                        label.set(interpret_live_target(&text).ok().unwrap_or_default());
                        target.set(text.clone());
                        bridge::send_body(ClientBody::PilotLiveEditTarget { target: text });
                    },
                }
            }
            label { class: "pilot-live-field",
                span { "Looking for (edit if the reading is wrong)" }
                input {
                    class: "pilot-live-input",
                    r#type: "text",
                    value: "{label_text}",
                    oninput: move |event| {
                        let text = event.value();
                        label.set(text.clone());
                        bridge::send_body(ClientBody::PilotLiveEditLabel { label: text });
                    },
                }
            }
            if !label_error.is_empty() {
                p { class: "menu-note pilot-live-status warn", "{label_error}" }
            }
            div { class: "row",
                button {
                    class: if listening { "btn primary" } else { "btn ghost" },
                    r#type: "button",
                    onclick: move |_| bridge::send_body(ClientBody::PilotLiveVoice {
                        listen: !listening,
                    }),
                    { if listening { "Stop listening" } else { "Speak the target" } }
                }
                if running {
                    button {
                        class: "btn danger",
                        r#type: "button",
                        onclick: move |_| bridge::send_body(ClientBody::PilotLiveStop),
                        "Stop preview"
                    }
                } else {
                    button {
                        class: "btn primary",
                        r#type: "button",
                        onclick: move |_| bridge::send_body(ClientBody::PilotLiveStart),
                        "Start preview"
                    }
                }
            }
            if !message.is_empty() {
                p { class: "{tone_class}", role: "status", "{message}" }
            }
            PilotLiveDemo {}
        }
    }
}

/// Assistant: open an installed app by typing or by voice, from any app. This
/// section never depends on Shizuku, a provider, the network or Pilot readiness.
/// Typing works with the microphone denied or speech missing.
#[component]
fn AssistantPanel(mut app: Signal<AppModel>, mut overlay: Signal<Overlay>) -> Element {
    use_effect(|| bridge::send_body(ClientBody::AssistantRefresh));
    let view = app.read().assistant.clone();
    let floating = view.floating_mic;
    let overlay_ok = view.overlay == mesa_proto::ASSISTANT_ALLOWED;
    let mic_ok = view.mic == mesa_proto::ASSISTANT_ALLOWED;
    let local_pick = app
        .read()
        .model_options()
        .into_iter()
        .find(|group| group.provider_id == LOCAL_GGUF_PROVIDER_ID)
        .and_then(|group| group.models.into_iter().next())
        .map(|model| (LOCAL_GGUF_PROVIDER_ID.to_owned(), model));
    let on_device = local_pick.as_ref().is_some_and(|pick| {
        let selection = &app.read().selection;
        selection.provider_id == pick.0 && selection.model_id == pick.1
    });
    let overlay_note = if overlay_ok {
        "Display over other apps: allowed"
    } else {
        "Display over other apps: not allowed yet"
    };
    let mic = if mic_ok {
        "Microphone: allowed"
    } else {
        "Microphone: Android asks when you tap the mic"
    };
    let speech = if view.speech_ready {
        "Speech: ready on this phone"
    } else {
        "Speech: not set up (typing still works)"
    };
    let role = match view.role.as_str() {
        mesa_proto::ROLE_HELD => "Android assistant: Mesa",
        mesa_proto::ROLE_UNAVAILABLE => "Android assistant: not available on this Android",
        _ => "Android assistant: not Mesa",
    };
    rsx! {
        div { class: "menu-group",
            div { class: "menu-group-title", "Assistant" }
            p { class: "menu-note", "{view.message}" }
            div { class: "row",
                button {
                    class: "btn primary",
                    r#type: "button",
                    onclick: move |_| bridge::send_body(ClientBody::AssistantTry),
                    "Try assistant"
                }
            }
            Group {
                SwitchRow {
                    label: "Floating mic".to_owned(),
                    sub: "A small mic over other apps. Tap it, then say or type Open and an app name."
                        .to_owned(),
                    on: floating,
                    on_toggle: move |_| {
                        bridge::send_body(ClientBody::AssistantSetFloatingMic {
                            enabled: !floating,
                        });
                    },
                }
            }
            p { class: "menu-note", "{overlay_note}" }
            p { class: "menu-note", "{mic}" }
            p { class: "menu-note", "{speech}" }
            p { class: "menu-note", "{role}" }
            if !view.fix.is_empty() {
                p { class: "menu-note", role: "status", "{view.fix}" }
            }
            div { class: "row",
                if !overlay_ok {
                    button {
                        class: "btn ghost",
                        r#type: "button",
                        onclick: move |_| {
                            bridge::send_body(ClientBody::AssistantFix {
                                what: mesa_proto::FIX_OVERLAY.to_owned(),
                            });
                        },
                        "Allow display over apps"
                    }
                }
                if !mic_ok {
                    button {
                        class: "btn ghost",
                        r#type: "button",
                        onclick: move |_| {
                            bridge::send_body(ClientBody::AssistantFix {
                                what: mesa_proto::FIX_MIC.to_owned(),
                            });
                        },
                        "Microphone settings"
                    }
                }
                button {
                    class: "btn ghost",
                    r#type: "button",
                    onclick: move |_| {
                        bridge::send_body(ClientBody::AssistantFix {
                            what: mesa_proto::FIX_ROLE.to_owned(),
                        });
                    },
                    "Choose Android assistant"
                }
                button {
                    class: "btn ghost",
                    r#type: "button",
                    onclick: move |_| bridge::send_body(ClientBody::AssistantRefresh),
                    "Recheck"
                }
            }
            p { class: "menu-note", "{view.wake_note}" }
            p {
                class: "menu-note",
                "Opening an app gives Mesa no screen access and no permission to tap. \
                 Nothing is shared and no AI provider is used for this."
            }
            details { class: "changelog",
                summary { "Advanced · Shizuku and phone tools" }
                ShizukuPanel { app }
            }
            div { class: "menu-group-title", "Model" }
            div { class: "row",
                button {
                    class: "btn ghost",
                    r#type: "button",
                    onclick: move |_| overlay.set(Overlay::ModelPicker),
                    "Choose model"
                }
            }
            p { class: "menu-note",
                "One model for chat and the Assistant. On-device models stay on this phone."
            }
            if let Some((provider_id, model_id)) = local_pick.clone() {
                Group {
                    SwitchRow {
                        label: "On-device only".to_owned(),
                        sub: "Use the model on this phone and never send a request to a cloud provider."
                            .to_owned(),
                        on: on_device,
                        on_toggle: move |_| {
                            if !on_device {
                                app.write().select_model(&provider_id, &model_id);
                            }
                        },
                    }
                }
            }
            p {
                class: "menu-note",
                "Works with one Assistant on the phone: opening apps, reading the screen \
                 and tapping need Shizuku. Chat, voice and models work without it."
            }
        }
    }
}

/// Pilot Live session: one typed task, one model, a reviewed plan and one Run.
///
/// Rust owns the run, the pill, the single read per step and every tap. This
/// panel edits its own task and model choice, sends presses for the run it
/// shows, and displays the state the runtime reports.
#[component]
fn PilotSessionPanel(app: Signal<AppModel>) -> Element {
    let options = app.read().session_model_options();
    let view = app.read().pilot_session.clone();
    // Copied out so the closures below do not move the whole view.
    let speak_on = view.speak_results;
    let speech = app.read().speech_setup.clone();
    let voice = app.read().pilot_voice_test.clone();
    // The choice is the option's stable key (provider and model ids), never a
    // list position. It starts on the chat's model when that one can run here.
    let seed = {
        let model = app.read();
        let selectable = |option: &&SessionModelOption| option.selectable;
        options
            .iter()
            .filter(selectable)
            .find(|option| {
                option.provider_id == model.selection.provider_id
                    && option.model_id == model.selection.model_id
            })
            .or_else(|| options.iter().find(selectable))
            .map(SessionModelOption::key)
            .unwrap_or_default()
    };
    let keyed: Vec<(String, SessionModelOption)> = options
        .iter()
        .map(|option| (option.key(), option.clone()))
        .collect();
    let mut task = use_signal(String::new);
    let mut choice = use_signal(move || seed);
    // Ask for the current state once, so a reattached WebView shows a live run.
    use_effect(|| bridge::send_body(ClientBody::PilotSessionRefresh));
    let active = !view.run_id.is_empty()
        && !matches!(
            view.phase,
            PilotSessionPhase::Idle | PilotSessionPhase::Ended
        );
    let chosen = keyed
        .iter()
        .find(|(key, _)| *key == *choice.read())
        .map(|(_, option)| option.clone())
        .filter(|option| option.selectable);
    let chosen_hands_free = chosen.clone();
    let task_text = task.read().clone();
    let can_start = !active && chosen.is_some() && !task_text.trim().is_empty();
    let buttons = session_buttons(view.phase, !view.check.is_empty());
    let run_id = view.run_id.clone();
    let press_id = view.press_id.clone();
    let choice_value = choice.read().clone();
    let model_ready = chosen.is_some();
    let readiness_lines: Vec<String> = view
        .readiness
        .iter()
        .filter(|row| row.item != "Speech model" && row.item != "Microphone")
        .map(|row| {
            if row.ready {
                format!("{}: ready", row.item)
            } else {
                format!("{}: not ready. {}", row.item, row.fix)
            }
        })
        .collect();
    // Hands-free needs Shizuku, Pill On and a ready speech setup. The microphone
    // never blocks it: Android asks for it when the run starts.
    let rows_ready = !view.readiness.is_empty()
        && ["Shizuku", "Pill On"].iter().all(|item| {
            view.readiness
                .iter()
                .any(|row| row.item == *item && row.ready)
        });
    let hands_free_ready = rows_ready && speech.is_ready();
    let hands_free_state = if hands_free_ready {
        "on. Android asks for the microphone when it starts."
    } else {
        "off. Fix the items above first."
    };
    // A coarse meter: five steps from the accepted samples. Text only.
    let meter: String = (0_u8..5)
        .map(|step| if step < view.level { '█' } else { '░' })
        .collect();
    let live_reason = live_start_reason(active, model_ready, !task_text.trim().is_empty());
    let hands_free_reason = hands_free_start_reason(active, model_ready, &speech, rows_ready);
    rsx! {
        div { class: "pilot-live pilot-session",
            p { class: "menu-note",
                "Type a task or use Hands-free and speak it, then pick a model. Mesa reads the \
                 screen only after you press Use this app on the pill. You review the plan, \
                 then press Run once. Nothing else is tapped."
            }
            label { class: "pilot-live-field",
                span { "Task" }
                textarea {
                    class: "pilot-live-input",
                    maxlength: "1000",
                    value: "{task_text}",
                    oninput: move |event| task.set(event.value()),
                }
            }
            if !active {
                div { class: "row",
                    button {
                        class: "btn primary",
                        r#type: "button",
                        disabled: !can_start,
                        onclick: move |_| {
                            if let Some(option) = chosen.clone() {
                                bridge::send_body(ClientBody::PilotSessionStart {
                                    task: task.read().clone(),
                                    provider_id: option.provider_id,
                                    model_id: option.model_id,
                                    effort: app.read().thinking.as_str().to_owned(),
                                });
                            }
                        },
                        "Start typed task"
                    }
                }
            }
            label { class: "pilot-live-field",
                span { "Model" }
                select {
                    class: "pilot-live-input",
                    value: "{choice_value}",
                    onchange: move |event| choice.set(event.value()),
                    for (key, option) in keyed.iter() {
                        option {
                            key: "{key}",
                            value: "{key}",
                            disabled: !option.selectable,
                            "{option.label}"
                        }
                    }
                }
            }
            div { class: "pilot-live-readiness",
                p { class: "menu-note", "Typed: on. Hands-free: {hands_free_state}" }
                for line in readiness_lines.iter() {
                    p { class: "menu-note", "{line}" }
                }
                if !model_ready {
                    p { class: "menu-note", "Model: pick one first." }
                }
                button {
                    class: "btn ghost",
                    r#type: "button",
                    onclick: move |_| bridge::send_body(ClientBody::PilotSessionRefresh),
                    "Recheck"
                }
                button {
                    class: "btn ghost",
                    r#type: "button",
                    onclick: move |_| {
                        bridge::send_body(ClientBody::SetPilotSpeakResults {
                            enabled: !speak_on,
                        })
                    },
                    {if speak_on { "Speak results: on" } else { "Speak results: off" }}
                }
                p { class: "menu-note",
                    "Speaks only a verified final result, with an installed offline voice."
                }
            }
            SpeechSetupCard { speech: speech.clone() }
            VoiceTestCard { voice: voice.clone() }
            if !active {
                div { class: "row",
                    button {
                        class: "btn primary",
                        r#type: "button",
                        disabled: !hands_free_ready || !model_ready,
                        onclick: move |_| {
                            if let Some(option) = chosen_hands_free.clone() {
                                bridge::send_body(ClientBody::PilotSessionStartHandsFree {
                                    provider_id: option.provider_id,
                                    model_id: option.model_id,
                                    effort: app.read().thinking.as_str().to_owned(),
                                });
                            }
                        },
                        "Start Hands-free"
                    }
                }
            }
            div { class: "row",
                if active {
                    SessionButton {
                        run_id: run_id.clone(),
                        press_id: press_id.clone(),
                        verb: "stop".to_owned(),
                        label: "Stop".to_owned(),
                        danger: true,
                    }
                }
                for (verb, label) in buttons.iter() {
                    SessionButton {
                        key: "{verb}",
                        run_id: run_id.clone(),
                        press_id: press_id.clone(),
                        verb: verb.to_string(),
                        label: label.to_string(),
                        danger: false,
                    }
                }
            }
            if !active && !live_reason.is_empty() {
                p { class: "menu-note", "Start typed task: {live_reason}" }
            }
            if !active && !hands_free_reason.is_empty() {
                p { class: "menu-note", "Start Hands-free: {hands_free_reason}" }
            }
            if !view.message.is_empty() {
                p { class: "menu-note pilot-live-status", role: "status", "{view.message}" }
            }
            if !view.heard.is_empty() {
                p { class: "menu-note pilot-live-heard", "Heard: {view.heard}" }
            }
            if !view.mode.is_empty() {
                p { class: "menu-note", "Mode: {view.mode}" }
            }
            if active && view.mode == "Hands-free" {
                p { class: "menu-note pilot-live-meter", "Level: {meter}" }
            }
            if !view.capture.is_empty() {
                p { class: "menu-note pilot-live-capture", role: "status", "{view.capture}" }
            }
            if !view.route.is_empty() {
                p { class: "menu-note", "Route: {view.route}" }
            }
            if !view.consent.is_empty() {
                p { class: "menu-note pilot-live-status warn", "{view.consent}" }
            }
            for step in view.steps.iter() {
                p { class: "menu-note", "Step: {step}" }
            }
        }
    }
}

/// One press for the run shown, with the id of the view it came from. The
/// runtime ignores a press for any other run, and any press whose id is stale
/// or already used (`stop` needs no id).
#[component]
fn SessionButton(
    run_id: String,
    press_id: String,
    verb: String,
    label: String,
    danger: bool,
) -> Element {
    rsx! {
        button {
            class: if danger { "btn danger" } else { "btn ghost" },
            r#type: "button",
            onclick: move |_| {
                bridge::send_body(ClientBody::PilotSessionAction {
                    run_id: run_id.clone(),
                    verb: verb.clone(),
                    press_id: press_id.clone(),
                });
            },
            "{label}"
        }
    }
}

/// The presses the runtime accepts in each phase, without Stop (shown apart).
/// Keep in step with `actions_for` in `pilot/session_run.rs`.
fn session_buttons(phase: PilotSessionPhase, has_check: bool) -> Vec<(&'static str, &'static str)> {
    match phase {
        PilotSessionPhase::WaitingForConsent => {
            vec![("share", "Share and continue"), ("decline", "Cancel")]
        }
        PilotSessionPhase::Review => vec![("run", "Run"), ("replan", "Plan again")],
        PilotSessionPhase::Blocked => vec![("check", "Check again"), ("replan", "Plan again")],
        PilotSessionPhase::Verifying => vec![("pause", "Pause")],
        PilotSessionPhase::Listening => vec![("finish", "Finish speech"), ("retry", "Try again")],
        PilotSessionPhase::Running => vec![("pause", "Pause")],
        PilotSessionPhase::Paused => vec![("resume", "Resume")],
        PilotSessionPhase::NeedsApproval => vec![("approve", "Approve step")],
        PilotSessionPhase::Finished => {
            let mut buttons = Vec::new();
            if has_check {
                buttons.push(("again", "Scroll down and check again"));
            }
            buttons.push(("replan", "Plan again"));
            buttons
        }
        // Preparing and Transcribing have only Stop, always shown while live.
        PilotSessionPhase::Idle
        | PilotSessionPhase::WaitingForApp
        | PilotSessionPhase::Planning
        | PilotSessionPhase::Preparing
        | PilotSessionPhase::Transcribing
        | PilotSessionPhase::Ended => Vec::new(),
    }
}

/// Why the typed Start is off, or empty when it can start. A typed task is
/// the only thing it needs beyond a model; Hands-free never asks for one.
fn live_start_reason(active: bool, model_ready: bool, has_task: bool) -> &'static str {
    if active {
        "A live session is already running."
    } else if !model_ready {
        "Pick a model first."
    } else if !has_task {
        "Type a task to start, or use Hands-free."
    } else {
        ""
    }
}

/// Why Hands-free is off, or empty when it can start. Speech comes before the
/// readiness rows because its install action sits above the Start buttons.
fn hands_free_start_reason(
    active: bool,
    model_ready: bool,
    speech: &SpeechSetupView,
    rows_ready: bool,
) -> &'static str {
    if active {
        "A live session is already running."
    } else if !model_ready {
        "Pick a model first."
    } else if speech.stage == mesa_proto::STAGE_CHECKING {
        "Speech is still being checked."
    } else if speech.stage == mesa_proto::STAGE_DOWNLOADING {
        "Whisper is downloading. Hands-free starts when it is ready."
    } else if speech.offers_install() {
        "Install Whisper above first."
    } else if !speech.is_ready() {
        "Speech is not ready. See the note above."
    } else if !rows_ready {
        "Fix Shizuku or Pill On above first."
    } else {
        ""
    }
}

/// Speech setup for Hands-free: what Whisper does, the one install action with
/// the download size shown first, live progress, cancel, retry and recheck, and
/// the microphone permission. Every stage is named by its stable id.
/// Test voice only: the microphone and one phrase. No planner, screen read,
/// network or input. Its only button starts or stops the test.
#[component]
fn VoiceTestCard(voice: mesa_proto::PilotVoiceTestView) -> Element {
    let busy = matches!(
        voice.stage.as_str(),
        mesa_proto::VOICE_PREPARING | mesa_proto::VOICE_LISTENING | mesa_proto::VOICE_CHECKING
    );
    let listening = voice.stage == mesa_proto::VOICE_LISTENING;
    let meter: String = (0_u8..5)
        .map(|step| if step < voice.level { '█' } else { '░' })
        .collect();
    rsx! {
        div { class: "pilot-live-readiness",
            p {
                class: "menu-note",
                "Test voice only: the microphone and one phrase. Nothing else runs."
            }
            if busy {
                button {
                    class: "btn ghost",
                    r#type: "button",
                    onclick: move |_| bridge::send_body(ClientBody::PilotVoiceTestStop),
                    "Stop voice test"
                }
            } else {
                button {
                    class: "btn ghost",
                    r#type: "button",
                    onclick: move |_| bridge::send_body(ClientBody::PilotVoiceTestStart),
                    "Test voice only"
                }
                // Clear erases the last result and its transcript. With no test
                // running, Stop only clears the view.
                if !voice.message.is_empty() {
                    button {
                        class: "btn ghost",
                        r#type: "button",
                        onclick: move |_| bridge::send_body(ClientBody::PilotVoiceTestStop),
                        "Clear"
                    }
                }
            }
            if !voice.message.is_empty() {
                p { class: "menu-note", role: "status", "{voice.message}" }
            }
            if listening {
                p { class: "menu-note pilot-live-meter", "Level: {meter}" }
            }
            if !voice.note.is_empty() {
                p { class: "menu-note", "{voice.note}" }
            }
            if !voice.transcript.is_empty() {
                p { class: "menu-note", "Heard: {voice.transcript}" }
            }
        }
    }
}

#[component]
fn SpeechSetupCard(speech: SpeechSetupView) -> Element {
    let downloading = speech.stage == mesa_proto::STAGE_DOWNLOADING;
    let ready = speech.is_ready();
    let offer = speech.offers_install();
    let megabytes = |bytes: u64| (bytes as f64 / 1_000_000.0).round() as u64;
    let size = megabytes(speech.download_bytes);
    let done_mb = megabytes(speech.done);
    let total_mb = megabytes(speech.total);
    let percent = if speech.total > 0 {
        (speech.done.min(speech.total) * 100) / speech.total
    } else {
        0
    };
    let bar = format!("width: {percent}%");
    let install_label = if speech.stage == mesa_proto::STAGE_FAILED {
        "Retry install"
    } else {
        "Install Whisper"
    };
    let mic = match speech.mic.as_str() {
        mesa_proto::MIC_ALLOWED => "Microphone: allowed",
        mesa_proto::MIC_ASK_ON_START => "Microphone: Ask on start",
        _ => "Microphone: checking",
    };
    rsx! {
        div { class: "pilot-speech",
            p { class: "menu-note",
                "Whisper turns your speech into text on this phone. The AI model you pick \
                 still plans the task. Typed tasks work without speech."
            }
            p { class: "menu-note pilot-live-status", role: "status", "{speech.message}" }
            if !speech.fix.is_empty() {
                p { class: "menu-note", "{speech.fix}" }
            }
            if offer {
                p { class: "menu-note", "Download about {size} MB once. It is checked before use." }
            }
            if downloading {
                div { class: "pilot-speech-bar",
                    div { class: "pilot-speech-fill", style: "{bar}" }
                }
                p { class: "menu-note", "Downloading Whisper Base: {done_mb} of {total_mb} MB" }
            }
            if ready {
                p { class: "menu-note", "Whisper Base is ready on this phone." }
            }
            p { class: "menu-note", "{mic}" }
            div { class: "row",
                if offer {
                    button {
                        class: "btn primary",
                        r#type: "button",
                        onclick: move |_| bridge::send_body(ClientBody::SpeechInstall),
                        "{install_label}"
                    }
                }
                if downloading {
                    button {
                        class: "btn ghost",
                        r#type: "button",
                        onclick: move |_| bridge::send_body(ClientBody::SpeechCancel),
                        "Cancel download"
                    }
                }
                button {
                    class: "btn ghost",
                    r#type: "button",
                    onclick: move |_| bridge::send_body(ClientBody::SpeechRecheck),
                    "Recheck speech"
                }
            }
        }
    }
}

/// Status-line class for a runtime tone.
fn live_tone_class(tone: PilotLiveTone) -> &'static str {
    match tone {
        PilotLiveTone::Success => "menu-note pilot-live-status ok",
        PilotLiveTone::Warning => "menu-note pilot-live-status warn",
        PilotLiveTone::Failure => "menu-note pilot-live-status fail",
        PilotLiveTone::Working => "menu-note pilot-live-status working",
        PilotLiveTone::Neutral => "menu-note pilot-live-status",
    }
}

/// Synthetic controls for the Try demo: name and whether it is enabled.
const DEMO_CONTROLS: [(&str, bool); 3] = [("Search", true), ("Settings", true), ("Send", false)];

/// Outcome of one Try demo search, already worded for the panel.
#[derive(Clone, PartialEq)]
struct DemoResult {
    control: Option<usize>,
    tone: PilotLiveTone,
    text: String,
}

/// Run the shared matcher over the synthetic controls. Nothing leaves the
/// device: no permission, microphone, shell, model or connection is used.
fn demo_outcome(raw: &str) -> DemoResult {
    let label = match interpret_live_target(raw) {
        Ok(label) => label,
        Err(err) => {
            return DemoResult {
                control: None,
                tone: PilotLiveTone::Warning,
                text: err.message().to_owned(),
            };
        }
    };
    let candidates: Vec<LiveCandidate> = DEMO_CONTROLS
        .iter()
        .enumerate()
        .map(|(control, (name, enabled))| LiveCandidate {
            control,
            label: (*name).to_owned(),
            enabled: *enabled,
        })
        .collect();
    let (control, outcome) = match match_live_label(&label, &candidates) {
        LiveMatch::One(control) => (Some(control), PilotLiveOutcome::Found),
        LiveMatch::Several(count) => (None, PilotLiveOutcome::Several(count)),
        LiveMatch::Disabled => (None, PilotLiveOutcome::Disabled),
        LiveMatch::None => (None, PilotLiveOutcome::NoMatch),
    };
    let (tone, text) = describe_live_outcome(outcome, &label);
    DemoResult {
        control,
        tone,
        text,
    }
}

/// Try demo: a synthetic screen with a Search button and a short animated
/// outline. Offline and local by construction.
#[component]
fn PilotLiveDemo() -> Element {
    let mut target = use_signal(|| "Search".to_owned());
    let mut result = use_signal(|| None::<DemoResult>);
    let target_text = target.read().clone();
    let snapshot = result.read().clone();
    let (outlined, result_text, tone_class) = match snapshot.as_ref() {
        Some(found) => (
            found.control,
            found.text.clone(),
            live_tone_class(found.tone),
        ),
        None => (None, String::new(), live_tone_class(PilotLiveTone::Neutral)),
    };
    rsx! {
        div { class: "pilot-demo",
            p { class: "menu-note", "Try the demo: a synthetic screen on this phone. Nothing leaves the device." }
            div { class: "pilot-demo-screen",
                for (index, (name, enabled)) in DEMO_CONTROLS.into_iter().enumerate() {
                    div { class: "pilot-demo-slot", key: "{index}",
                        button {
                            class: "pilot-demo-control",
                            r#type: "button",
                            disabled: !enabled,
                            "{name}"
                        }
                        if outlined == Some(index) {
                            span { class: "pilot-demo-outline", "aria-hidden": "true" }
                        }
                    }
                }
            }
            div { class: "row",
                input {
                    class: "pilot-live-input",
                    r#type: "text",
                    value: "{target_text}",
                    oninput: move |event| target.set(event.value()),
                }
                button {
                    class: "btn ghost",
                    r#type: "button",
                    onclick: move |_| {
                        let found = demo_outcome(&target.read());
                        result.set(Some(found));
                    },
                    "Find in demo"
                }
            }
            if !result_text.is_empty() {
                p { class: "{tone_class}", role: "status", "{result_text}" }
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
fn VoicePanel(app: Signal<AppModel>) -> Element {
    let available = app.read().voice_whisper_available;
    let whisper = available && app.read().voice_engine_is_whisper();
    rsx! {
        div { class: "menu-group",
            div { class: "menu-group-title", "Voice Input" }
            Group {
                Row {
                    label: "Android Speech".to_owned(),
                    sub: if whisper {
                        "Instant device recognizer".to_owned()
                    } else {
                        "Active · instant device recognizer".to_owned()
                    },
                    on_tap: move |_| app.write().set_voice_engine("speech"),
                }
                Row {
                    label: "Local Whisper".to_owned(),
                    sub: if !available {
                        "Not installed".to_owned()
                    } else if whisper {
                        "Active · records on-device, transcribes on this phone".to_owned()
                    } else {
                        "Installed · records on-device, transcribes on this phone".to_owned()
                    },
                    on_tap: move |_| {
                        if available {
                            app.write().set_voice_engine("whisper");
                        }
                    },
                }
            }
            if !available {
                p { class: "menu-note",
                    "Whisper is not installed. Install it in Live session, under Hands-free. \
                     Android Speech stays active until then."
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
            crate::model::usage_bucket_line("Today", &s.today),
            crate::model::usage_bucket_line("7-day", &s.last_7_days),
            crate::model::usage_bucket_line("Total", &s.total),
            s.total.cache_hit_percent(),
            s.by_provider
                .iter()
                .map(|row| {
                    format!(
                        "{} — {} · {} turns",
                        row.key,
                        crate::model::format_usd(row.cost_micro_usd),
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
                        crate::model::format_usd(row.cost_micro_usd),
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

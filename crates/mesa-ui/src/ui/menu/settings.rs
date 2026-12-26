//! Settings pages: provider metadata and key management, agent, voice,
//! phone control and usage.
//!
//! The key value only exists in the local password input and is sent straight
//! to the daemon's native vault; it is never persisted in this crate.

use dioxus::prelude::*;
use gloo_timers::future::TimeoutFuture;
use mesa_proto::{AppearanceMode, ClientBody, ProviderInfo, QuotaSettings};

use crate::bridge;
use crate::model::AppModel;
use crate::ui::chat::composer::{queue_by_default, QUEUE_DEFAULT_KEY};
use crate::ui::kit::icons::{Icon, IconName};
use crate::ui::kit::parts::{
    FieldLabel, Group, GroupNote, Row, RowEnd, RowTone, Segmented, StepRow, SwitchRow,
};
use crate::ui::menu::cli::about;
use crate::ui::menu::local_llm_card::LocalLlmCard;
use crate::ui::menu::storage::{FreeStorage, StoragePage};
use crate::ui::menu::updates::UpdatesCard;
use crate::ui::menu::voice_input::{voice_input_summary, VoiceInput};
use crate::ui::shell::nav::{CliPart, MenuRoute, Nav, SettingsPage};

/// One Settings page: the panels that used to share a single long sheet,
/// regrouped by topic.
#[component]
pub fn SettingsPageBody(app: Signal<AppModel>, page: SettingsPage) -> Element {
    let auto_commit = app.read().auto_commit_global;
    rsx! {
        div { class: "page settings-sheet",
            match page {
                SettingsPage::Appearance => rsx! { AppearancePanel { app } },
                SettingsPage::Providers => rsx! { ProvidersPage { app } },
                SettingsPage::Agent => rsx! {
                    MessagesWhileWorkingPanel {}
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
                            summary: voice_input_summary(&app.read()),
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
                SettingsPage::VoiceInput => rsx! { VoiceInput { app } },
                SettingsPage::VoiceOutput => rsx! { SpeechOutput { app } },
                SettingsPage::Local => rsx! { LocalLlmCard { app } },
                SettingsPage::Storage => rsx! { StoragePage { app } },
                SettingsPage::Quota => rsx! { QuotaSaverPanel { app } },
                SettingsPage::QuotaHistory => rsx! { QuotaHistoryPanel { app } },
                SettingsPage::Usage => rsx! { UsagePanel { app } },
                SettingsPage::Updates => rsx! { UpdatesCard { app } },
            }
        }
    }
}

/// Default action when sending a message while a model is working.
#[component]
fn MessagesWhileWorkingPanel() -> Element {
    let mut queue = use_signal(queue_by_default);
    rsx! {
        FieldLabel { text: "Messages while working".to_owned() }
        Segmented {
            options: vec!["Send now".to_owned(), "Queue".to_owned()],
            selected: usize::from(queue()),
            label: "Messages while working".to_owned(),
            on_select: move |index: usize| {
                let is_queue = index == 1;
                bridge::set_pref(QUEUE_DEFAULT_KEY, if is_queue { "queue" } else { "now" });
                queue.set(is_queue);
            },
        }
        GroupNote {
            text: "Choose whether tapping Send interrupts the model between steps or queues your message for after it finishes. The other option stays one tap away beside Send."
                .to_owned(),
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

/// The landscapes to choose from, by the name mesa-scene.js knows them.
const SCENES: [(&str, &str); 5] = [
    ("wallpaper", "Phone"),
    ("plum", "Plum"),
    ("desert", "Desert"),
    ("river", "River"),
    ("night", "Night"),
];

/// The part of a landscape that its small picture shows: sun or moon, and the land.
const PICTURE: &str = "0 90 400 556";

/// Where the colours come from, light or dark, then blur and movement.
#[component]
fn AppearancePanel(mut app: Signal<AppModel>) -> Element {
    let appearance = app.read().appearance;
    let mut scene = use_signal(bridge::scene_choice);
    let mut blur = use_signal(bridge::blur);
    let mut reduced = use_signal(|| bridge::pref("mesa.motion").as_deref() == Some("reduced"));
    let modes = AppearanceMode::ALL;
    rsx! {
        FieldLabel { text: "Colours".to_owned() }
        div { class: "scene-picks", role: "radiogroup", aria_label: "Colours",
            for (name, label) in SCENES {
                button {
                    key: "{name}",
                    class: if scene() == name { "scene-pick on" } else { "scene-pick" },
                    r#type: "button",
                    role: "radio",
                    aria_checked: (scene() == name).to_string(),
                    onclick: move |_| {
                        bridge::set_scene(name);
                        scene.set(name.to_owned());
                    },
                    span {
                        class: "scene-pick-art",
                        style: bridge::scene_tint(name),
                        dangerous_inner_html: if name == "wallpaper" {
                            bridge::scene_art(&bridge::scene_nearest(), PICTURE)
                        } else {
                            bridge::scene_art(name, PICTURE)
                        },
                    }
                    "{label}"
                }
            }
        }
        GroupNote { text: "“Phone” takes its colour from your wallpaper and changes with it.".to_owned() }
        FieldLabel { text: "Brightness".to_owned() }
        Segmented {
            options: modes.iter().map(|mode| mode.label().to_owned()).collect::<Vec<_>>(),
            selected: modes.iter().position(|mode| *mode == appearance).unwrap_or(0),
            label: "Brightness".to_owned(),
            on_select: move |index: usize| {
                if let Some(mode) = modes.get(index) {
                    app.write().set_appearance(*mode);
                }
            },
        }
        Group {
            SwitchRow {
                label: "Blurred glass".to_owned(),
                sub: "Panels show what is behind them, softly".to_owned(),
                on: blur(),
                on_toggle: move |_| {
                    let value = !blur();
                    blur.set(value);
                    bridge::set_blur(value);
                },
            }
            SwitchRow {
                label: "Less movement".to_owned(),
                sub: "Things appear without sliding or springing".to_owned(),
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

/// What the switch does, or how it went.
fn fast_ubuntu_note(state: &mesa_proto::FastUbuntu) -> String {
    let seconds = |ms: u32| f64::from(ms) / 1000.0;
    if state.trying {
        "Mesa tries it on your phone…".to_owned()
    } else if !state.problem.is_empty() {
        format!("Not in use: {}. Ubuntu runs as before.", state.problem)
    } else if state.active && state.proot_ms > 0 && state.fast_ms > 0 {
        format!(
            "On · a small test took {:.1} s before, now {:.1} s",
            seconds(state.proot_ms),
            seconds(state.fast_ms)
        )
    } else if state.active {
        "On".to_owned()
    } else {
        "Commands and CLIs start faster. Mesa tries it on your phone first.".to_owned()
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
        format!("{} · {}", local.backend, local.model)
    } else if local.installed {
        format!("{} on device · Downloads and tuning", local.models.len())
    } else {
        "Native engine unavailable in this build".to_owned()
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
        p { class: "kit-note", "Mesa stores keys in your device keystore." }
        FieldLabel { text: "Command line · Ubuntu".to_owned() }
        Group {
            for id in HarnessId::ALL {
                Row {
                    key: "{id.as_str()}",
                    label: id.name().to_owned(),
                    sub: model.harnesses.get(&id).map_or_else(|| "Set up".to_owned(), about),
                    end: RowEnd::Chevron,
                    on_tap: move |_| nav.push(MenuRoute::Cli(id, CliPart::Home)),
                }
            }
            SwitchRow {
                label: "Faster Ubuntu".to_owned(),
                sub: fast_ubuntu_note(&model.fast_ubuntu),
                on: model.fast_ubuntu.wanted,
                on_toggle: {
                    let enabled = !model.fast_ubuntu.wanted;
                    move |_| bridge::send_body(ClientBody::SetFastUbuntu { enabled })
                },
            }
        }
        p { class: "kit-note",
            "Faster Ubuntu uses vroot in place of PRoot. If something in Ubuntu fails, turn it off."
        }
        if let Some(models_notice) = notice.as_ref().filter(|n| n.scope == "models") {
            span {
                class: if models_notice.ok { "status-badge ok" } else { "field-warn" },
                "{models_notice.text}"
            }
        }
    }
}

/// Commit after every turn, unless a project says otherwise.
#[component]
fn AutoCommitPanel(auto_commit: bool) -> Element {
    rsx! {
        Group {
            SwitchRow {
                label: "Commit after each turn".to_owned(),
                sub: "A project can override this in Git. The message costs no model call.".to_owned(),
                on: auto_commit,
                on_toggle: move |_| bridge::send_body(ClientBody::SetAutoCommitGlobal {
                    enabled: !auto_commit,
                }),
            }
        }
    }
}

/// Change one of the quota settings and keep the others.
fn change_quota(mut app: Signal<AppModel>, change: impl FnOnce(&mut QuotaSettings)) {
    let mut settings = app.peek().quota_settings.clone();
    change(&mut settings);
    app.write().set_quota_settings(settings);
}

/// Prompt-cache breakpoints and tool-output compaction.
#[component]
fn QuotaSaverPanel(app: Signal<AppModel>) -> Element {
    const CAP: std::ops::RangeInclusive<u32> = 2048..=32_768;
    let settings = app.read().quota_settings.clone();
    let cache = settings.cache_breakpoints;
    let pictures = settings.prune_images_keep_turns;
    let cap = settings.tool_output_cap_bytes;
    rsx! {
        Group {
            SwitchRow {
                label: "Prompt cache".to_owned(),
                sub: "Marks system, tools and the newest turn (Anthropic and gateway)".to_owned(),
                on: cache,
                on_toggle: move |_| change_quota(app, |quota| quota.cache_breakpoints = !cache),
            }
            StepRow {
                label: "Keep screenshots".to_owned(),
                sub: "Newest turns that still show their pictures".to_owned(),
                value: pictures,
                can_decrease: pictures > 0,
                can_increase: pictures < 10,
                on_decrease: move |()| change_quota(app, |quota| {
                    quota.prune_images_keep_turns = pictures.saturating_sub(1);
                }),
                on_increase: move |()| change_quota(app, |quota| {
                    quota.prune_images_keep_turns = pictures.saturating_add(1).min(10);
                }),
            }
            StepRow {
                label: "Tool output limit".to_owned(),
                sub: "Bytes of each result, 2048 to 32768".to_owned(),
                value: cap,
                can_decrease: cap > *CAP.start(),
                can_increase: cap < *CAP.end(),
                on_decrease: move |()| change_quota(app, |quota| {
                    quota.tool_output_cap_bytes = cap.saturating_sub(1024).max(*CAP.start());
                }),
                on_increase: move |()| change_quota(app, |quota| {
                    quota.tool_output_cap_bytes = cap.saturating_add(1024).min(*CAP.end());
                }),
            }
        }
    }
}

/// Rolling history digests and the auto-commit message style.
#[component]
fn QuotaHistoryPanel(app: Signal<AppModel>) -> Element {
    let settings = app.read().quota_settings.clone();
    let digest = settings.digest_after_tool_turns;
    let written = settings.llm_commit_messages;
    let turns = settings.max_tool_turns;
    rsx! {
        Group {
            StepRow {
                label: "Shorten old results".to_owned(),
                sub: "After this many tool turns".to_owned(),
                value: digest,
                can_decrease: digest > 0,
                can_increase: digest < 20,
                on_decrease: move |()| change_quota(app, |quota| {
                    quota.digest_after_tool_turns = digest.saturating_sub(1);
                }),
                on_increase: move |()| change_quota(app, |quota| {
                    quota.digest_after_tool_turns = digest.saturating_add(1).min(20);
                }),
            }
            StepRow {
                label: "Tool loop limit".to_owned(),
                sub: "10 to 100. The hard limit is ten times this, at least 1000 turns".to_owned(),
                value: turns,
                can_decrease: turns > 10,
                can_increase: turns < 100,
                on_decrease: move |()| change_quota(app, |quota| {
                    quota.max_tool_turns = turns.saturating_sub(5).max(10);
                }),
                on_increase: move |()| change_quota(app, |quota| {
                    quota.max_tool_turns = turns.saturating_add(5).min(100);
                }),
            }
            SwitchRow {
                label: "Written commit messages".to_owned(),
                sub: "The model writes them from your prompt. Off costs no extra call".to_owned(),
                on: written,
                on_toggle: move |_| change_quota(app, |quota| quota.llm_commit_messages = !written),
            }
        }
        GroupNote { text: "A long task is never cut off; only a stuck model reaches the limit.".to_owned() }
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
                    "Run background check"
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
            p { class: "menu-note", "Phone control runs through Shizuku on Android." }
            Group {
                SwitchRow {
                    label: "Show steps over other apps".to_owned(),
                    sub: "A small floating pill. It hides during screenshots.".to_owned(),
                    on: overlay_on,
                    on_toggle: move |_| bridge::send_body(ClientBody::SetPilotOverlay {
                        enabled: !overlay_on,
                    }),
                }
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

/// The voice that reads answers aloud.
#[component]
fn SpeechOutput(app: Signal<AppModel>) -> Element {
    let voice_notice = app
        .read()
        .notice
        .clone()
        .filter(|note| note.scope == "voice");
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
    let tts_download = app.read().tts_download.clone();
    let tts_error = app.read().tts_error.clone();
    let tts_voices = [
        (
            "piper-en-amy",
            "Amy (US English · Piper)",
            "67 MB · fast & warm",
        ),
        (
            "piper-en-lessac",
            "Lessac (US English · Piper)",
            "67 MB · crisp",
        ),
        (
            "piper-en-alba",
            "Alba (UK English · Piper)",
            "67 MB · British",
        ),
        (
            "piper-ar-kareem",
            "Kareem (Arabic · Piper)",
            "67 MB · Arabic",
        ),
        (
            "kokoro-en-v1",
            "Kokoro 82M (English)",
            "~320 MB · studio quality",
        ),
    ];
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
                        "Preparing the selected voice…".to_owned()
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
            FreeStorage { app }
            if !tts_available {
                p { class: "voice-install-note",
                    "The first voice also downloads a 29 MB speech engine. Playback works offline."
                }
            }
            if !tts_error.is_empty() {
                div { class: "voice-install-note failed", role: "alert", "{tts_error}" }
            }
            Group {
                for (id, label, desc) in tts_voices {
                    {
                        let id_sel = id.to_owned();
                        let id_inst = id.to_owned();
                        let id_prev = id.to_owned();
                        let id_del = id.to_owned();
                        let is_installed = tts_installed.iter().any(|v| v == id);
                        let is_selected = is_installed && tts_voice == id;
                        let loading = tts_installing && id == tts_download;
                        let retry = !tts_error.is_empty() && id == tts_download;
                        let sub = if is_installed && is_selected {
                            format!("{desc} · active")
                        } else if is_installed {
                            format!("{desc} · installed")
                        } else {
                            desc.to_owned()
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
                                            if loading {
                                                "Installing…"
                                            } else if retry {
                                                "Retry"
                                            } else {
                                                "Install"
                                            }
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
    use crate::ui::menu::plan_usage::PlanCards;
    let mut window = use_signal(|| 0usize);
    let mut breakdown = use_signal(|| 0usize);
    use_effect(move || bridge::send_body(ClientBody::RequestUsageSummary));
    let model = app.read();
    let footer = model.usage_footer_enabled;
    rsx! {
        div { class: "usage-panel",
            PlanCards { app }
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

#[cfg(test)]
mod tests {
    use super::fast_ubuntu_note;
    use mesa_proto::FastUbuntu;

    #[test]
    fn the_ubuntu_switch_says_how_it_went() {
        let mut state = FastUbuntu {
            wanted: true,
            trying: true,
            ..FastUbuntu::default()
        };
        assert_eq!(fast_ubuntu_note(&state), "Mesa tries it on your phone…");
        state.trying = false;
        state.problem = "Git doesn't work".to_owned();
        assert_eq!(
            fast_ubuntu_note(&state),
            "Not in use: Git doesn't work. Ubuntu runs as before."
        );
        state.problem.clear();
        state.active = true;
        assert_eq!(fast_ubuntu_note(&state), "On");
        (state.proot_ms, state.fast_ms) = (1240, 370);
        assert_eq!(
            fast_ubuntu_note(&state),
            "On · a small test took 1.2 s before, now 0.4 s"
        );
    }
}

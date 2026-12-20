//! Mesa Assistant. Session controls stay reachable while the sheet body scrolls.
//! Pickers and history use the sheet's own Back stack, never a nested overlay.

mod pickers;
mod workflows;

use dioxus::prelude::*;
use mesa_proto::{
    AssistantBackendKind, AssistantConfirmPrompt, AssistantMode, AssistantSettings, ClientBody,
};

use crate::bridge;
use crate::model::AppModel;
use crate::ui::kit::icons::{Icon, IconName};
use crate::ui::kit::parts::{Group, PageHead, Row, RowEnd, Segmented, SwitchRow};
use crate::ui::shell::nav::use_back_layer;
use crate::ui::shell::overlay::Overlay;

use self::pickers::{capture_label, Choices, Models};
use self::workflows::Workflows;

/// All potential recipients are visible at first use. Consent is recorded
/// only for the vendor(s) required by the selected configuration.
const DATA_RECEIVERS: [(&str, &str); 4] = [
    (
        "google",
        "Google · Gemini Live can receive screen frames and microphone audio.",
    ),
    (
        "openai",
        "OpenAI · Realtime can receive screen frames, crops and microphone audio.",
    ),
    (
        "mesa",
        "Mesa Planner · Your selected provider can receive tasks, screen text and images.",
    ),
    (
        "local",
        "This device · Mesa processes frames and audio on your phone.",
    ),
];

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
enum Page {
    #[default]
    Home,
    Engine,
    Model,
    Capture,
    History,
    Workflows,
}

impl Page {
    fn title(self) -> &'static str {
        match self {
            Self::Home => "Mesa Assistant",
            Self::Engine => "Choose engine",
            Self::Model => "Planner model",
            Self::Capture => "Screen capture",
            Self::History => "Recent activity",
            Self::Workflows => "Workflows",
        }
    }

    fn visible(self, running: bool, confirming: bool) -> Self {
        if confirming || (running && matches!(self, Self::Engine | Self::Capture | Self::Model)) {
            Self::Home
        } else {
            self
        }
    }
}

#[component]
pub fn AssistantSheet(app: Signal<AppModel>, mut overlay: Signal<Overlay>) -> Element {
    let mut page = use_signal(Page::default);
    use_effect(move || bridge::send_body(ClientBody::ListAssistantWorkflows));
    let running = app.read().assistant.status.running;
    let confirm = app.read().assistant.confirm.clone();
    let current = page().visible(running, confirm.is_some());
    let home = current == Page::Home;
    let back = use_callback(move |()| page.set(Page::Home));
    use_back_layer(!home, back);
    // A dock-initiated run or a review may interrupt a picker. Do not reopen
    // that picker automatically after the review or a later stop.
    use_effect(use_reactive!(|current| {
        if *page.peek() != current {
            page.set(current);
        }
    }));
    let body_key = if let Some(card) = &confirm {
        format!("review-{}", card.confirm_id)
    } else {
        format!("{current:?}-{running}")
    };
    rsx! {
        div { class: "scrim", onclick: move |_| overlay.set(Overlay::None) }
        section {
            class: "sheet assistant-sheet",
            role: "dialog",
            aria_label: current.title(),
            span { class: "sheet-edge e1" }
            span { class: "sheet-edge e2" }
            div { class: "sheet-grab", div { class: "sheet-grabber" } }
            PageHead {
                title: current.title().to_owned(),
                back: !home,
                confirm: false,
                on_close: move |_| {
                    if home {
                        overlay.set(Overlay::None);
                    } else {
                        back.call(());
                    }
                },
                on_confirm: move |_| {},
            }
            if home || running {
                SessionBar { app, page }
            }
            div { key: "{body_key}", class: "sheet-body assistant-page",
                if let Some(card) = confirm {
                    Review { key: "{card.confirm_id}", card }
                } else {
                    match current {
                        Page::Home => rsx! { Home { app, page } },
                        Page::Model => rsx! { Models { app, overlay, back } },
                        Page::Engine | Page::Capture => rsx! { Choices { app, current, back } },
                        Page::History => rsx! { Transcript { app, compact: false } },
                        Page::Workflows => rsx! { Workflows { app } },
                    }
                }
            }
        }
    }
}

#[component]
fn SessionBar(app: Signal<AppModel>, mut page: Signal<Page>) -> Element {
    let model = app.read();
    let state = &model.assistant;
    let settings = &state.settings;
    let running = state.status.running;
    let active = model
        .active_session()
        .map_or("", |s| s.provider_id.as_str());
    let mode = if running {
        state.status.mode
    } else {
        settings.mode
    };
    let backend = if running {
        state.status.backend
    } else {
        settings.backend
    };
    let needs_model = !running
        && backend == AssistantBackendKind::Planner
        && settings.provider_id.is_empty()
        && active.is_empty()
        && !model.is_generating();
    let can_start = state.can_start(active);
    let status = if state.confirm.is_some() {
        "Review needed"
    } else if state.saving && !running {
        "Saving…"
    } else if running {
        if state.status.label.is_empty() {
            "Running"
        } else {
            state.status.label.as_str()
        }
    } else if !state.status.error.is_empty() {
        "Check settings"
    } else if needs_model {
        "Choose a model"
    } else if !can_start {
        "Review access"
    } else {
        "Idle"
    };
    rsx! {
        div { class: "assistant-controls",
            div { class: "kit-row-text", role: "status",
                strong {
                    if running {
                        span { class: "assistant-live-dot" }
                    }
                    "{status}"
                }
                span { class: "assistant-caption", "{mode_name(mode)} · {backend.label()}" }
            }
            button {
                class: if running { "btn danger" } else { "btn primary" },
                r#type: "button",
                disabled: !running && (state.saving || (!needs_model && !can_start)),
                onclick: move |_| {
                    if running {
                        bridge::send_body(ClientBody::StopAssistant);
                    } else if needs_model {
                        page.set(Page::Model);
                    } else if can_start {
                        bridge::send_body(ClientBody::StartAssistant {
                            mode,
                            backend,
                            prompt: String::new(),
                        });
                    }
                },
                if running { "Stop" } else if needs_model { "Models" } else { "Start" }
            }
        }
    }
}

#[component]
fn Home(app: Signal<AppModel>, mut page: Signal<Page>) -> Element {
    let model = app.read();
    let state = &model.assistant;
    let settings = &state.settings;
    let running = state.status.running;
    let active = model
        .active_session()
        .map_or("", |s| s.provider_id.as_str());
    let workflow_count = state.workflows.len();
    let history_count = state.transcript.len();
    rsx! {
        if !state.status.error.is_empty() {
            p { class: "assistant-error", role: "alert", "{state.status.error}" }
        }
        if running {
            if state.input_enabled {
                TaskInput { app }
            } else if state.status.error.is_empty() {
                p { class: "assistant-caption", "Waiting for the assistant to be ready." }
            }
            if history_count > 0 {
                Transcript { app, compact: true }
            } else if state.input_enabled {
                p { class: "assistant-caption",
                    "Type a task or tap the microphone to talk. Hold the floating button to stop."
                }
            }
        } else {
            if !settings.disclosure_accepted || !state.missing_vendors(active).is_empty() {
                Disclosure { app }
            }
            Setup { app, page }
        }
        Group {
            if settings.backend == AssistantBackendKind::GeminiLiveDuplex1 {
                div { class: "kit-row static", "Spoken replies are always on in duplex mode." }
            } else {
                SwitchRow {
                    label: "Spoken replies".to_owned(),
                    on: settings.spoken_replies,
                    on_toggle: move |_| {
                        update_settings(app, |s| s.spoken_replies = !s.spoken_replies);
                    },
                }
            }
            if !running {
                SwitchRow {
                    label: "Ask before risky actions".to_owned(),
                    on: settings.confirmations,
                    on_toggle: move |_| {
                        update_settings(app, |s| s.confirmations = !s.confirmations);
                    },
                }
            }
        }
        if running {
            p { class: "assistant-caption",
                "Stop to change the mode, engine, capture or approval settings."
            }
        }
        if workflow_count > 0 || state.workflow_saveable || history_count > 0 {
            Group {
                if history_count > 0 {
                    Row {
                        label: "Recent activity".to_owned(),
                        value: history_count.to_string(),
                        end: RowEnd::Chevron,
                        on_tap: move |_| page.set(Page::History),
                    }
                }
                if workflow_count > 0 || state.workflow_saveable {
                    Row {
                        label: "Workflows".to_owned(),
                        value: if state.workflow_saveable {
                            "Save last task".to_owned()
                        } else {
                            workflow_count.to_string()
                        },
                        end: RowEnd::Chevron,
                        on_tap: move |_| page.set(Page::Workflows),
                    }
                }
            }
        }
    }
}

#[component]
fn Disclosure(mut app: Signal<AppModel>) -> Element {
    let model = app.read();
    let state = &model.assistant;
    let active = model
        .active_session()
        .map_or("", |s| s.provider_id.as_str());
    let vendors = state.missing_vendors(active);
    let names = vendors.join(", ");
    let action = if names.is_empty() {
        "I understand".to_owned()
    } else {
        format!("Allow {names}")
    };
    rsx! {
        div { class: "assistant-disclosure",
            strong { "Before you start" }
            if !state.settings.disclosure_accepted {
                p { "Mesa can see your screen and hear your microphone during a session." }
                for (_, line) in DATA_RECEIVERS {
                    p { "{line}" }
                }
            }
            if !names.is_empty() {
                p { "Your selection shares screen content, tasks and voice input with {names}." }
            }
            strong { "Avoid passwords, payment screens and other secrets." }
            button {
                class: "btn primary",
                r#type: "button",
                disabled: state.saving,
                onclick: move |_| {
                    app.write().assistant.saving = true;
                    bridge::send_body(ClientBody::AcceptAssistantDisclosure {
                        providers: vendors.clone(),
                    });
                },
                "{action}"
            }
        }
    }
}

const MODES: [AssistantMode; 3] = [
    AssistantMode::Guide,
    AssistantMode::DryRun,
    AssistantMode::Act,
];

fn mode_name(mode: AssistantMode) -> &'static str {
    match mode {
        AssistantMode::DryRun => "Dry run",
        _ => mode.label(),
    }
}

fn mode_hint(mode: AssistantMode) -> &'static str {
    match mode {
        AssistantMode::Guide => "Explains what’s on screen and points out where to tap.",
        AssistantMode::DryRun => "Shows the planned steps without controlling your phone.",
        AssistantMode::Act => "Can tap, type and navigate on your phone.",
    }
}

#[component]
fn Setup(app: Signal<AppModel>, mut page: Signal<Page>) -> Element {
    let model = app.read();
    let settings = &model.assistant.settings;
    let mode = settings.mode;
    let index = MODES.iter().position(|m| *m == mode).unwrap_or(0);
    let selected = if settings.provider_id.is_empty() {
        model.active_session().map_or_else(
            || "Choose a model or open a chat".to_owned(),
            |s| format!("Active chat · {}", s.model_id),
        )
    } else {
        format!("{} · {}", settings.provider_id, settings.model_id)
    };
    rsx! {
        div { class: "assistant-modes", "data-index": "{index}",
            Segmented {
                options: MODES.iter().map(|m| mode_name(*m).to_owned()).collect::<Vec<_>>(),
                selected: index,
                label: "Assistant mode".to_owned(),
                on_select: move |index: usize| {
                    if let Some(&next) = MODES.get(index) {
                        update_settings(app, |s| s.mode = next);
                    }
                },
            }
            p { key: "{index}", class: "assistant-caption", role: "status", "{mode_hint(mode)}" }
        }
        Group {
            Row {
                label: "Engine".to_owned(),
                sub: settings.backend.label().to_owned(),
                end: RowEnd::Chevron,
                on_tap: move |_| page.set(Page::Engine),
            }
            if settings.backend == AssistantBackendKind::Planner {
                Row {
                    label: "Model".to_owned(),
                    sub: selected,
                    end: RowEnd::Chevron,
                    on_tap: move |_| page.set(Page::Model),
                }
            }
            Row {
                label: "Screen capture".to_owned(),
                value: capture_label(settings.capture_source).to_owned(),
                end: RowEnd::Chevron,
                on_tap: move |_| page.set(Page::Capture),
            }
        }
    }
}

#[component]
fn TaskInput(mut app: Signal<AppModel>) -> Element {
    let model = app.read();
    let state = &model.assistant;
    let voice = state.voice_on;
    let mic_label = if voice {
        "Mute microphone"
    } else {
        "Turn on microphone"
    };
    rsx! {
        form {
            class: "assistant-task",
            onsubmit: move |event| {
                event.prevent_default();
                let mut model = app.write();
                let state = &mut model.assistant;
                let text = state.task_draft.trim().to_owned();
                if state.input_enabled && state.confirm.is_none() && !text.is_empty() {
                    bridge::send_body(ClientBody::AssistantSendText { text });
                    state.task_draft.clear();
                }
            },
            input {
                class: "assistant-task-input",
                r#type: "text",
                aria_label: "Assistant task",
                placeholder: "Ask or give a task",
                "enterkeyhint": "send",
                value: "{state.task_draft}",
                oninput: move |event| app.write().assistant.task_draft = event.value(),
            }
            button {
                class: "icon-btn assistant-mic",
                r#type: "button",
                title: mic_label,
                aria_label: mic_label,
                aria_pressed: voice.to_string(),
                onclick: move |_| bridge::send_body(ClientBody::AssistantToggleMic),
                Icon { name: if voice { IconName::VoiceWave } else { IconName::Mic }, size: 22 }
            }
            button {
                class: "icon-btn assistant-send",
                r#type: "submit",
                aria_label: "Send task",
                disabled: state.task_draft.trim().is_empty(),
                Icon { name: IconName::ArrowUp, size: 22 }
            }
        }
    }
}

#[component]
fn Review(card: AssistantConfirmPrompt) -> Element {
    let mut answered = use_signal(|| false);
    let id = card.confirm_id.clone();
    let reply = use_callback(move |approved: bool| {
        if !answered() {
            answered.set(true);
            bridge::send_body(ClientBody::AssistantConfirmReply {
                confirm_id: id.clone(),
                approved,
            });
        }
    });
    rsx! {
        div { class: "assistant-review",
            div { role: "alert",
                strong { "Allow this action?" }
                p { dir: "auto", "{card.summary}" }
                p { class: "assistant-caption", dir: "auto", "{card.reason}" }
            }
            p { class: "assistant-caption",
                "If you don’t answer in time, Mesa denies the action."
            }
            div { class: "assistant-actions",
                button {
                    class: "btn",
                    r#type: "button",
                    disabled: answered(),
                    onclick: move |_| reply.call(false),
                    "Deny"
                }
                button {
                    class: "btn primary",
                    r#type: "button",
                    disabled: answered(),
                    onclick: move |_| reply.call(true),
                    "Approve"
                }
            }
        }
    }
}

#[component]
fn Transcript(app: Signal<AppModel>, compact: bool) -> Element {
    let model = app.read();
    let entries = &model.assistant.transcript;
    let limit = if compact { 2 } else { entries.len() };
    rsx! {
        div { class: if compact { "assistant-transcript compact" } else { "assistant-transcript" },
            if !compact {
                p { class: "assistant-caption", "Newest first · Up to 50 entries" }
            }
            for (role, text) in entries.iter().rev().take(limit) {
                div {
                    class: match role.as_str() {
                        "user" => "assistant-msg role-user",
                        "assistant" => "assistant-msg role-assistant",
                        _ => "assistant-msg role-system",
                    },
                    strong { class: "assistant-role",
                        match role.as_str() {
                            "user" => "You",
                            "assistant" => "Mesa",
                            _ => "Activity",
                        }
                    }
                    p { dir: "auto", "{text}" }
                }
            }
        }
    }
}

/// Only the daemon sets consent and decides which settings can change mid-run.
fn update_settings(mut app: Signal<AppModel>, edit: impl FnOnce(&mut AssistantSettings)) {
    let mut model = app.write();
    let state = &mut model.assistant;
    if state.saving {
        return;
    }
    let mut settings = state.settings.clone();
    edit(&mut settings);
    if settings == state.settings {
        return;
    }
    state.saving = true;
    if !state.status.running {
        state.clear_error();
    }
    bridge::send_body(ClientBody::SetAssistantSettings(settings));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_backend_vendor_is_named_in_the_disclosure() {
        for kind in pickers::BACKENDS {
            assert!(DATA_RECEIVERS.iter().any(|(id, _)| *id == kind.vendor()));
        }
        for (_, line) in DATA_RECEIVERS {
            assert!(line.contains("screen") || line.contains("audio") || line.contains("frames"));
        }
    }

    #[test]
    fn configuration_pages_close_on_start_and_reviews_take_priority() {
        assert_eq!(Page::default(), Page::Home);
        for page in [Page::Model, Page::Engine, Page::Capture] {
            assert_eq!(page.visible(false, false), page);
            assert_eq!(page.visible(true, false), Page::Home);
        }
        for page in [Page::History, Page::Workflows] {
            assert_eq!(page.visible(true, false), page);
            assert_eq!(page.visible(true, true), Page::Home);
        }
    }

    #[test]
    fn mode_options_describe_every_choice() {
        assert_eq!(
            MODES,
            [
                AssistantMode::Guide,
                AssistantMode::DryRun,
                AssistantMode::Act
            ]
        );
        for mode in MODES {
            assert!(!mode_name(mode).is_empty());
            assert!(!mode_hint(mode).is_empty());
        }
    }
}

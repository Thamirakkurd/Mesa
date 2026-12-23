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
use crate::ui::kit::icons::{Icon, IconName, VOICE_SHAPE};
use crate::ui::kit::parts::{Group, PageHead, Row, RowEnd, Segmented, SwitchRow};
use crate::ui::kit::stack::use_page_stack;
use crate::ui::shell::nav::{use_back_layer, Nav};
use crate::ui::shell::overlay::Overlay;

use self::pickers::{capture_label, Choices, Models};
use self::workflows::{Editor, Workflows};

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
    Provider,
    Preferences,
    Capture,
    History,
    Workflows,
    Workflow,
}

impl Page {
    fn title(self) -> &'static str {
        match self {
            Self::Home => "Mesa Assistant",
            Self::Engine => "Choose engine",
            Self::Model => "Planner model",
            Self::Provider => "Choose model",
            Self::Preferences => "Voice & safety",
            Self::Capture => "Screen capture",
            Self::History => "Recent activity",
            Self::Workflows => "Workflows",
            Self::Workflow => "Workflow details",
        }
    }

    fn parent(self) -> Self {
        match self {
            Self::Provider => Self::Model,
            Self::Workflow => Self::Workflows,
            _ => Self::Home,
        }
    }

    fn path(self) -> Vec<Self> {
        match self {
            Self::Home => vec![Self::Home],
            Self::Provider | Self::Workflow => vec![Self::Home, self.parent(), self],
            _ => vec![Self::Home, self],
        }
    }

    fn visible(self, running: bool, confirming: bool) -> Self {
        let setup = matches!(
            self,
            Self::Engine | Self::Capture | Self::Model | Self::Provider
        );
        if confirming || (running && setup) {
            Self::Home
        } else {
            self
        }
    }
}

#[component]
pub fn AssistantSheet(app: Signal<AppModel>, mut overlay: Signal<Overlay>) -> Element {
    let nav = use_context::<Nav>();
    let mut page = use_signal(Page::default);
    let mut provider = use_signal(String::new);
    let mut selected = use_signal(String::new);
    use_effect(move || {
        bridge::send_body(ClientBody::AssistantSheetOpen(true));
        bridge::send_body(ClientBody::ListAssistantWorkflows);
    });
    use_drop(|| bridge::send_body(ClientBody::AssistantSheetOpen(false)));
    let running = app.read().assistant.status.running;
    let confirm = app.read().assistant.confirm.clone();
    let selected_id = selected();
    let workflow = app
        .read()
        .assistant
        .workflows
        .iter()
        .find(|wf| wf.id == selected_id)
        .cloned();
    let mut current = page().visible(running, confirm.is_some());
    if current == Page::Workflow && workflow.is_none() {
        current = Page::Workflows;
    }
    // A review must take over immediately, even midway through a slide.
    let layers = use_page_stack(if confirm.is_some() {
        Vec::new()
    } else {
        current.path()
    });
    let home = current == Page::Home;
    let home_page = use_callback(move |()| page.set(Page::Home));
    let back = use_callback(move |()| {
        let parent = page.peek().parent();
        page.set(parent);
    });
    use_back_layer(!home, back);
    // A dock-initiated run or a review may interrupt a picker. Do not reopen
    // that picker automatically after the review or a later stop.
    use_effect(use_reactive!(|current| {
        if *page.peek() != current {
            page.set(current);
        }
    }));
    rsx! {
        div { class: "scrim", onclick: move |_| overlay.set(Overlay::None) }
        section {
            class: "sheet assistant-sheet",
            role: "dialog",
            aria_label: current.title(),
            div { class: "sheet-grab", div { class: "sheet-grabber" } }
            PageHead {
                title: current.title().to_owned(),
                back: !home,
                confirm: false,
                on_close: move |_| {
                    if home {
                        overlay.set(Overlay::None);
                    } else if !nav.pop_layer() {
                        back.call(());
                    }
                },
                on_dismiss: move |_| overlay.set(Overlay::None),
                on_confirm: move |_| {},
            }
            if running || confirm.is_some() {
                SessionBar { app, page }
            }
            if let Some(card) = confirm {
                div { class: "sheet-body assistant-page",
                    Review { key: "{card.confirm_id}", card }
                }
            } else {
                div { class: "sheet-stack",
                    for layer in layers {
                        div {
                            key: "{layer.page:?}",
                            class: "stack-page {layer.class}",
                            "data-panel": "{layer.page:?}",
                            aria_hidden: (!layer.active).to_string(),
                            "inert": if !layer.active { "" },
                            if layer.page == Page::Home && !running {
                                SessionBar { app, page }
                            }
                            div { class: "sheet-body assistant-page",
                                match layer.page {
                                    Page::Home => rsx! { Home { key: "{running}", app, page } },
                                    Page::Model | Page::Provider => rsx! {
                                        Models {
                                            app,
                                            overlay,
                                            scope: if layer.page == Page::Provider { provider() } else { String::new() },
                                            browse: move |id| {
                                                provider.set(id);
                                                page.set(Page::Provider);
                                            },
                                            done: home_page,
                                        }
                                    },
                                    Page::Preferences => rsx! { Preferences { app } },
                                    Page::Engine | Page::Capture => rsx! {
                                        Choices { app, current: layer.page, back }
                                    },
                                    Page::History => rsx! { Transcript { app, compact: false, home_page } },
                                    Page::Workflows => rsx! {
                                        Workflows {
                                            app,
                                            open: move |id| {
                                                selected.set(id);
                                                page.set(Page::Workflow);
                                            },
                                        }
                                    },
                                    Page::Workflow => rsx! {
                                        if let Some(wf) = &workflow {
                                            Editor {
                                                key: "{wf.id}",
                                                workflow: wf.clone(),
                                                cancel: back,
                                                active: layer.active,
                                            }
                                        }
                                    },
                                }
                            }
                        }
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
    let local = state.on_device(active);
    let needs_model = !running
        && backend == AssistantBackendKind::Planner
        && settings.provider_id.is_empty()
        && active.is_empty()
        && !model.is_generating();
    let can_start = state.can_start(active);
    let status = if state.confirm.is_some() {
        "Review needed"
    } else if state.speech_testing {
        "Testing speech…"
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
        "Ready"
    };
    rsx! {
        div { class: "assistant-controls", "data-mode": "{mode:?}",
            span {
                class: if running && state.status.label != "Listening" { "voice-shape busy" } else { "voice-shape" },
                aria_hidden: "true",
                span { dangerous_inner_html: VOICE_SHAPE }
                Icon { name: IconName::Mic, size: 26 }
            }
            div { class: "kit-row-text", role: "status",
                strong {
                    "{status}"
                }
                span { class: "assistant-caption",
                    if local {
                        "{mode_name(mode)} · On device"
                    } else {
                        "{mode_name(mode)} · {backend.label()}"
                    }
                }
            }
            button {
                class: if running { "btn danger" } else { "btn primary" },
                r#type: "button",
                disabled: !running && (state.speech_testing || state.saving || (!needs_model && !can_start)),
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
            if state.status.error.lines().count() > 4 || state.status.error.chars().count() > 260 {
                details { class: "assistant-error diagnostic-details",
                    summary { "Assistant stopped · Show details" }
                    pre { dir: "ltr", "{state.status.error}" }
                }
            } else {
                p { class: "assistant-error", role: "alert", "{state.status.error}" }
            }
        }
        if running {
            if !state.preview.is_empty() {
                div { class: "assistant-preview",
                    img { src: "data:image/jpeg;base64,{state.preview}", alt: "What the assistant is doing in the background" }
                    div {
                        strong { "Working in the background" }
                        p { class: "assistant-caption", "Take over to continue this app yourself." }
                        button {
                            r#type: "button",
                            class: "btn",
                            onclick: move |_| bridge::send_body(ClientBody::TakeOverAssistant),
                            "Take over"
                        }
                    }
                }
            }
            if state.input_enabled {
                if state.voice_on && state.speech_installed && settings.backend == AssistantBackendKind::Planner {
                    div { class: "assistant-hearing", role: "status",
                        strong { "{state.speech_note}" }
                        if state.npu_paused {
                            p { "NPU paused. See Voice & safety for details." }
                        }
                        if !state.draft_speech.is_empty() {
                            p { "{state.draft_speech}" }
                        }
                    }
                } else if !state.draft_speech.is_empty() {
                    div { class: "assistant-hearing", role: "status",
                        p { "{state.draft_speech}" }
                    }
                }
                TaskInput { app }
                if settings.backend == AssistantBackendKind::Planner {
                    if state.status.label == "Paused" {
                        button {
                            class: "btn primary",
                            onclick: move |_| bridge::send_body(ClientBody::AssistantSendText { text: "Continue".into() }),
                            "Continue task"
                        }
                    } else if state.status.label == "Thinking" {
                        div { class: "assistant-quick",
                            for label in ["Pause", "Faster"] {
                                button {
                                    key: "{label}",
                                    onclick: move |_| bridge::send_body(ClientBody::AssistantSendText { text: label.into() }),
                                    "{label}"
                                }
                            }
                        }
                    }
                }
                if state.status.mode == AssistantMode::Act && state.status.backend == AssistantBackendKind::Planner && state.status.label != "Paused" {
                    div { class: "assistant-quick", role: "group", aria_label: "Quick actions",
                        for (label, icon, step) in [
                            ("Back", IconName::Back, "/key back"),
                            ("Scroll down", IconName::ArrowDown, "/scroll down"),
                            ("Scroll up", IconName::ArrowUp, "/scroll up"),
                        ] {
                            button {
                                key: "{label}",
                                r#type: "button",
                                onclick: move |_| bridge::send_body(ClientBody::AssistantSendText { text: step.to_owned() }),
                                Icon { name: icon, size: 16 }
                                "{label}"
                            }
                        }
                    }
                }
            } else if state.status.error.is_empty() {
                p { class: "assistant-caption", "Waiting for the assistant to be ready." }
            }
            if !state.status.timing.is_empty() {
                p { class: "assistant-caption", "Last task: {state.status.timing}" }
            }
            if history_count > 0 {
                Transcript { app, compact: true, home_page: move |_| page.set(Page::Home) }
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
        if running {
            Group {
                PreferencesLink { app, page }
            }
            p { class: "assistant-caption",
                "Stop to change the mode, engine, capture or approval settings."
            }
        }
        div { class: "assistant-library",
            button {
                r#type: "button",
                onclick: move |_| page.set(Page::History),
                Icon { name: IconName::Chat, size: 20 }
                strong { "Recent activity" }
                span { class: "assistant-caption",
                    if history_count == 0 { "No activity yet" }
                    else if history_count == 1 { "1 entry" }
                    else { "{history_count} entries" }
                }
            }
            button {
                r#type: "button",
                onclick: move |_| page.set(Page::Workflows),
                Icon { name: IconName::Layers, size: 20 }
                strong { "Workflows" }
                span { class: "assistant-caption",
                    if state.workflow_saveable { "Save last task" }
                    else { "{workflow_count} saved" }
                }
            }
        }
    }
}

#[component]
fn PreferencesLink(app: Signal<AppModel>, mut page: Signal<Page>) -> Element {
    let model = app.read();
    let settings = &model.assistant.settings;
    let spoken = settings.spoken_replies || settings.backend != AssistantBackendKind::Planner;
    let voice = if spoken {
        "Spoken replies"
    } else {
        "Text replies"
    };
    let safety = if settings.confirmations {
        "Ask before risky actions"
    } else {
        "Confirmations off"
    };
    rsx! {
        Row {
            label: "Voice & safety".to_owned(),
            sub: format!("{voice} · {safety}"),
            end: RowEnd::Chevron,
            on_tap: move |_| page.set(Page::Preferences),
        }
    }
}

#[component]
fn VoiceSwitch(app: Signal<AppModel>) -> Element {
    let model = app.read();
    let settings = &model.assistant.settings;
    rsx! {
        if settings.backend != AssistantBackendKind::Planner {
            div { class: "kit-row static", "Live voices always speak." }
        } else {
            SwitchRow {
                label: "Spoken replies".to_owned(),
                on: settings.spoken_replies,
                on_toggle: move |_| {
                    update_settings(app, |s| s.spoken_replies = !s.spoken_replies);
                },
            }
        }
    }
}

#[component]
fn EnglishSpeech(app: Signal<AppModel>) -> Element {
    let model = app.read();
    let state = &model.assistant;
    let cpu = state.speech_installed;
    let npu = state.speech_npu;
    let testing = state.speech_testing;
    let locked = state.voice_on || state.speech_busy || testing;
    rsx! {
        section { class: "assistant-hearing",
            strong { "Live English transcription" }
            if cpu {
                p { "Speak naturally. Say “wait”, “continue”, “faster” or “stop”. Begin a correction with “actually”." }
            } else {
                p { "Nemotron English runs on your phone. See words while you speak and interrupt tasks by voice. Without it, Planner uses Whisper." }
            }
            if !state.speech_note.is_empty() {
                span { role: "status", "{state.speech_note}" }
            }
            if cpu && npu {
                if !testing && !state.speech_report.is_empty() {
                    div { role: "status",
                        for line in state.speech_report.lines() {
                            p { "{line}" }
                        }
                    }
                }
                if state.npu_paused && !testing {
                    p { "Voice uses the CPU, because it was faster or the NPU failed. Run Test NPU to try again." }
                }
                if state.status.running {
                    p { "Stop the Assistant to test speech." }
                } else {
                    p { "Compare startup and recognition times offline. No microphone or commands. Lower times are faster." }
                    button {
                        class: "btn primary",
                        disabled: state.voice_on || state.speech_busy,
                        onclick: move |_| bridge::send_body(ClientBody::TestAssistantNpu { cancel: testing }),
                        if testing { "Cancel test" } else { "Test NPU" }
                    }
                }
            }
            if state.voice_on {
                p { "Mute the microphone to manage downloads." }
            }
            if !npu {
                button {
                    class: "btn",
                    disabled: locked,
                    onclick: move |_| bridge::send_body(ClientBody::AssistantSpeechPack { npu: false, remove: cpu }),
                    if cpu { "Remove English speech" } else { "Download English · 464 MB" }
                }
            }
            if cpu {
                p { "Optional Qualcomm acceleration. Mesa uses the CPU if the NPU cannot start." }
                if npu && !state.speech_newest {
                    p { "There is a faster version. It hands over words twice as often and is just as accurate. Your current one stays until you delete it." }
                    button {
                        class: "btn primary",
                        disabled: locked,
                        onclick: move |_| bridge::send_body(ClientBody::AssistantSpeechPack { npu: true, remove: false }),
                        "Get the faster version · 422 MB"
                    }
                }
                if npu && state.speech_newest && state.speech_older {
                    p { "You use the faster version now." }
                    button {
                        class: "btn",
                        disabled: locked,
                        onclick: move |_| bridge::send_body(ClientBody::RemoveOlderSpeech),
                        "Delete the older version · 473 MB"
                    }
                }
                button {
                    class: "btn",
                    disabled: locked,
                    onclick: move |_| bridge::send_body(ClientBody::AssistantSpeechPack { npu: true, remove: npu }),
                    if npu { "Remove NPU acceleration" } else { "Download NPU pack · 473 MB" }
                }
            }
        }
    }
}

/// The sentence to read aloud now, while Mesa learns a voice.
#[component]
fn VoiceLesson(app: Signal<AppModel>) -> Element {
    let model = app.read();
    let state = &model.assistant;
    rsx! {
        section { class: "assistant-hearing",
            strong { "Read this aloud · {state.lesson} of {state.lessons}" }
            p { class: "assistant-lesson", "“{state.lesson_sentence}”" }
            span { role: "status", "{state.lesson_note}" }
            if !state.draft_speech.is_empty() {
                p { class: "assistant-caption", "I hear: {state.draft_speech}" }
            }
            button {
                r#type: "button",
                class: "btn",
                onclick: move |_| bridge::send_body(ClientBody::TeachVoice { cancel: true }),
                "Cancel"
            }
        }
    }
}

/// Listening to nobody but the owner, once Mesa knows how that sounds.
#[component]
fn OnlyMyVoice(app: Signal<AppModel>) -> Element {
    let model = app.read();
    let state = &model.assistant;
    let locked = state.speech_busy || state.speech_testing || state.saving;
    let teach = move |()| bridge::send_body(ClientBody::TeachVoice { cancel: false });
    // What Mesa downloads for it, or why that failed, stands where it was asked for.
    let about = |usual: &str| match state.lesson_note.as_str() {
        "" => usual.to_owned(),
        note => note.to_owned(),
    };
    rsx! {
        if state.voice_known {
            SwitchRow {
                label: "Only my voice".to_owned(),
                sub: "Other people, TV and music are ignored. “Stop” works for everyone.".to_owned(),
                on: state.settings.only_my_voice,
                on_toggle: move |_| {
                    update_settings(app, |s| s.only_my_voice = !s.only_my_voice);
                },
            }
            ActionRow {
                label: "My voice",
                sub: about("Learned on this phone, and stays on it."),
                action: "Teach again",
                disabled: locked,
                on_tap: teach,
            }
        } else {
            ActionRow {
                label: "Only my voice",
                sub: about("Ignore everyone else. Mesa has to learn your voice first."),
                action: "Teach",
                disabled: locked,
                on_tap: teach,
            }
        }
    }
}

/// A row with a small button at its end.
#[component]
fn ActionRow(
    label: &'static str,
    sub: String,
    action: &'static str,
    disabled: bool,
    on_tap: EventHandler<()>,
) -> Element {
    rsx! {
        div { class: "kit-row static",
            div { class: "kit-row-text",
                span { class: "kit-row-label", "{label}" }
                span { class: "kit-row-sub", "{sub}" }
            }
            button {
                r#type: "button",
                class: "btn ghost",
                disabled,
                onclick: move |_| on_tap.call(()),
                "{action}"
            }
        }
    }
}

/// How Mesa may touch the screen, and the way to change it.
#[component]
fn PhoneControl(app: Signal<AppModel>) -> Element {
    let control = app.read().assistant.status.control.clone();
    let about = match control.as_str() {
        "Shizuku" => "On, through Shizuku.",
        "Accessibility" => {
            "On, through Android's accessibility service. Android hides a few sensitive \
             switches from it, such as airplane mode; start Shizuku to reach those too."
        }
        _ => "Off. Start Shizuku, or turn on Mesa in Android's accessibility settings.",
    };
    rsx! {
        div { class: "kit-row static",
            div { class: "kit-row-text",
                span { class: "kit-row-label", "Phone control" }
                span { class: "kit-row-sub", "{about}" }
            }
            if control != "Shizuku" {
                button {
                    r#type: "button",
                    class: "btn ghost",
                    onclick: move |_| bridge::send_body(ClientBody::OpenAccessibilitySettings),
                    "Settings"
                }
            }
        }
    }
}

#[component]
fn Preferences(app: Signal<AppModel>) -> Element {
    let model = app.read();
    let state = &model.assistant;
    let settings = &state.settings;
    let providers = settings.disclosed_providers.join(", ");
    // The live voices of a provider bring their own ears.
    let hears = settings.backend == AssistantBackendKind::Planner;
    rsx! {
        if state.lesson > 0 {
            VoiceLesson { app }
        } else if hears {
            EnglishSpeech { app }
        }
        Group {
            if hears && state.speech_installed && state.lesson == 0 {
                OnlyMyVoice { app }
            }
            PhoneControl { app }
            VoiceSwitch { app }
            SwitchRow {
                label: "Show element numbers".to_owned(),
                sub: "Overlay numbered badges on screen so you can say \"tap 7\".".to_owned(),
                on: settings.show_numbers,
                on_toggle: move |_| {
                    update_settings(app, |s| s.show_numbers = !s.show_numbers);
                },
            }
            SwitchRow {
                label: "Background display".to_owned(),
                sub: "Run automation on an off-screen virtual display while Mesa stays in front."
                    .to_owned(),
                on: settings.background_display,
                on_toggle: move |_| {
                    update_settings(app, |s| s.background_display = !s.background_display);
                },
            }
            SwitchRow {
                label: "Action memory".to_owned(),
                sub: "Replay verified recurring steps locally with zero extra model turns."
                    .to_owned(),
                on: settings.action_memory_enabled,
                on_toggle: move |_| {
                    update_settings(app, |s| {
                        s.action_memory_enabled = !s.action_memory_enabled;
                    });
                },
            }
            if settings.action_memory_enabled {
                div { class: "kit-row static",
                    div { class: "kit-row-text",
                        span { class: "kit-row-label", "Learned actions" }
                        span { class: "kit-row-sub",
                            "Forget all locally learned screen shortcuts."
                        }
                    }
                    button {
                        r#type: "button",
                        class: "btn ghost",
                        onclick: move |_| {
                            bridge::send_body(ClientBody::ClearAssistantActionMemory);
                        },
                        "Clear"
                    }
                }
            }
            if !state.status.running {
                SwitchRow {
                    label: "Ask before risky actions".to_owned(),
                    sub: "Pause for your approval before proceeding.".to_owned(),
                    on: settings.confirmations,
                    on_toggle: move |_| {
                        update_settings(app, |s| s.confirmations = !s.confirmations);
                    },
                }
            } else {
                div { class: "kit-row static", "Stop the session to change confirmations." }
            }
        }
        div { class: "assistant-disclosure",
            strong { "Screen and microphone" }
            p { "Mesa can see your screen and hear your microphone during a session. Avoid entering secrets." }
            p { class: "assistant-caption",
                if providers.is_empty() { "No providers approved yet." }
                else { "Previously approved providers · {providers}" }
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
                if state.settings.backend == AssistantBackendKind::Planner {
                    p { "Planner transcribes your voice on this phone. Your chosen provider can receive task text and screen context." }
                } else {
                    p { "Your selection shares screen content, tasks and voice input with {names}." }
                }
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
        AssistantMode::Guide => "Explains the screen and shows where to tap.",
        AssistantMode::DryRun => "Previews each step without taking action.",
        AssistantMode::Act => "Taps, types and scrolls. Quick actions skip model loading.",
    }
}

#[component]
fn Setup(app: Signal<AppModel>, mut page: Signal<Page>) -> Element {
    let model = app.read();
    let settings = &model.assistant.settings;
    let mode = settings.mode;
    let index = MODES.iter().position(|m| *m == mode).unwrap_or(0);
    let selected = if model.assistant.on_device("") {
        format!("On device · {}", settings.model_id)
    } else if settings.provider_id.is_empty() {
        model.active_session().map_or_else(
            || "Choose a model or open a chat".to_owned(),
            |s| format!("Active chat · {}", s.model_id),
        )
    } else {
        format!("{} · {}", settings.provider_id, settings.model_id)
    };
    rsx! {
        div { class: "assistant-modes", "data-mode": "{mode:?}",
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
            div { class: "mode-hints", role: "status",
                for candidate in MODES {
                    p {
                        key: "{candidate:?}",
                        class: "assistant-caption",
                        aria_hidden: (mode != candidate).to_string(),
                        "{mode_hint(candidate)}"
                    }
                }
            }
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
            PreferencesLink { app, page }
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

fn activity_matches(role: &str, text: &str, filter: usize, needle: &str) -> bool {
    let dialogue = matches!(role, "user" | "assistant");
    let include = match filter {
        1 => dialogue,
        2 => !dialogue,
        _ => true,
    };
    include && (needle.is_empty() || text.to_lowercase().contains(needle))
}

#[component]
fn Transcript(mut app: Signal<AppModel>, compact: bool, home_page: EventHandler<()>) -> Element {
    let mut query = use_signal(String::new);
    let mut filter = use_signal(|| 0usize);
    let model = app.read();
    let state = &model.assistant;
    let entries = &state.transcript;
    let needle = query.read().trim().to_lowercase();
    let limit = if compact { 2 } else { entries.len() };
    let results: Vec<_> = entries
        .iter()
        .rev()
        .filter(|(role, text)| activity_matches(role, text, filter(), &needle))
        .take(limit)
        .collect();
    let can_reuse = !compact && state.input_enabled && state.task_draft.is_empty();
    rsx! {
        if !compact && !entries.is_empty() {
            div { class: "activity-filter",
                input {
                    class: "menu-filter",
                    aria_label: "Search recent activity",
                    r#type: "search",
                    placeholder: "Search recent activity",
                    value: "{query}",
                    oninput: move |event| query.set(event.value()),
                }
                Segmented {
                    label: "Activity type".to_owned(),
                    options: vec!["All".to_owned(), "Dialogue".to_owned(), "Events".to_owned()],
                    selected: filter(),
                    on_select: move |index| filter.set(index),
                }
            }
            p { class: "assistant-caption", role: "status",
                "{results.len()} of {entries.len()} · Newest first"
            }
        }
        div { class: if compact { "assistant-transcript compact" } else { "assistant-transcript" },
            if entries.is_empty() {
                p { class: "assistant-caption", "Your last 50 messages and actions will appear here." }
            } else if results.is_empty() {
                p { class: "assistant-caption", "No entries match these filters." }
            }
            for (role, text) in results {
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
                    if can_reuse && role == "user" {
                        button {
                            class: "btn",
                            r#type: "button",
                            onclick: {
                                let task = text.clone();
                                move |_| {
                                    let mut model = app.write();
                                    let assistant = &mut model.assistant;
                                    if assistant.input_enabled && assistant.task_draft.is_empty() && assistant.confirm.is_none() {
                                        assistant.task_draft.clone_from(&task);
                                        drop(model);
                                        home_page.call(());
                                    }
                                }
                            },
                            "Use as draft"
                        }
                    }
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
        assert_eq!(Page::Provider.parent(), Page::Model);
        assert_eq!(Page::Model.parent(), Page::Home);
        for leaf in [Page::Workflow, Page::Provider] {
            let mut path = leaf.path();
            assert_eq!(path.pop(), Some(leaf));
            assert_eq!(path, leaf.parent().path());
        }
        for page in [Page::Model, Page::Provider, Page::Engine, Page::Capture] {
            assert_eq!(page.visible(false, false), page);
            assert_eq!(page.visible(true, false), Page::Home);
        }
        for page in [Page::History, Page::Workflows, Page::Preferences] {
            assert_eq!(page.visible(true, false), page);
            assert_eq!(page.visible(true, true), Page::Home);
        }
    }

    #[test]
    fn activity_filters_keep_dialogue_and_events_separate() {
        assert!(activity_matches("user", "Open Maps", 1, "maps"));
        assert!(activity_matches("assistant", "Done", 1, ""));
        assert!(!activity_matches("user", "Open Maps", 2, ""));
        assert!(!activity_matches("system", "Approved", 1, ""));
        assert!(activity_matches("action", "Approved", 2, "approve"));
        assert!(!activity_matches("action", "Approved", 0, "failed"));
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

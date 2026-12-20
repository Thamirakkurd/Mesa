//! Assistant (Skydive) sheet: consent gate, controls and live status.

use dioxus::prelude::*;
use mesa_proto::{AssistantBackendKind, AssistantCaptureSource, AssistantMode, ClientBody};

use crate::bridge;
use crate::model::AppModel;
use crate::ui::kit::parts::{FieldLabel, Group, Row, RowEnd, SwitchRow};
use crate::ui::kit::sheet::Sheet;
use crate::ui::shell::overlay::Overlay;

/// Every provider that can receive screen frames or microphone audio.
///
/// Named explicitly in the consent gate: the user must see exactly who can
/// see their screen before anything starts.
pub const DATA_RECEIVERS: [(&str, &str); 4] = [
    (
        "google",
        "Google (Gemini Live / Duplex): screen frames, microphone audio",
    ),
    (
        "openai",
        "OpenAI (Realtime): screen frames, microphone audio, changed-region crops",
    ),
    (
        "mesa",
        "Mesa Planner: your configured chat provider receives screen text only",
    ),
    (
        "local",
        "This device: frames and audio are processed locally first",
    ),
];

#[component]
pub fn AssistantSheet(app: Signal<AppModel>, mut overlay: Signal<Overlay>) -> Element {
    let state = app.read().assistant.clone();
    // Refresh saved workflows once when the sheet opens.
    use_effect(move || {
        bridge::send_body(ClientBody::ListAssistantWorkflows);
    });
    let mode = state.settings.mode;
    let backend = state.settings.backend;
    let capture = state.settings.capture_source;
    let spoken = state.settings.spoken_replies;
    let confirmations = state.settings.confirmations;
    let accepted = state.settings.disclosure_accepted;
    let can_start = state.can_start();
    // The vendors the current pick still needs consent for. When the user
    // switches to another cloud provider the sheet re-shows the consent card
    // for it instead of letting Start stall. The id comes from the same helper
    // the start gate uses, so consent can never be recorded for a vendor the
    // daemon does not check.
    let active_chat_provider = app
        .read()
        .active_session()
        .map(|s| s.provider_id.clone())
        .unwrap_or_default();
    let pending_vendors: Vec<String> =
        mesa_proto::required_disclosed_providers(&state.settings, &active_chat_provider)
            .into_iter()
            .filter(|vendor| {
                !vendor.is_empty() && !state.settings.disclosed_providers.contains(vendor)
            })
            .collect();
    let pending_allowed = pending_vendors.join(", ");
    let running = state.status.running;
    let mut task_text = use_signal(String::new);
    // Closed until the user asks for it.
    let mut model_picker = use_signal(ModelPicker::default);
    let mut backend_picker = use_signal(ModelPicker::default);
    let status_line = state.status_line();
    let mode_label = mode.label().to_owned();
    let backend_label = backend.label().to_owned();
    let capture_label = match capture {
        AssistantCaptureSource::Shizuku => "Shizuku",
        AssistantCaptureSource::MediaProjection => "Screen Share",
    };
    let confirm = state.confirm.clone();
    let transcript = state.transcript.clone();
    let error = state.status.error.clone();
    // Every model Mesa can run right now, grouped by provider, plus the
    // realtime voice backends (which are backends, not chat models).
    let model_groups = app.read().model_options();
    let picked_provider = state.settings.provider_id.clone();
    let picked_model = state.settings.model_id.clone();
    let selected_model_label = if backend != AssistantBackendKind::Planner {
        backend_label.clone()
    } else if picked_provider.is_empty() {
        "Active chat model".to_owned()
    } else {
        format!("{} · {}", picked_provider, picked_model)
    };
    rsx! {
        Sheet {
            title: "Assistant".to_string(),
            on_close: move |_| overlay.set(Overlay::None),
            div { class: "assistant-sheet",
                // Status/Error bar ALWAYS first — never hidden behind disclosure
                // copy or scrolled below long Recent replies.
                div { class: "assistant-controls",
                    span {
                        class: if running { "status-badge ok" } else { "status-badge" },
                        if state.status.label.is_empty() {
                            "{status_line}"
                        } else {
                            "{state.status.label}"
                        }
                    }
                    button {
                        class: if running { "btn ghost" } else { "btn primary" },
                        r#type: "button",
                        disabled: !running && !can_start,
                        onclick: move |_| {
                            bridge::send_body(if running {
                                ClientBody::StopAssistant
                            } else {
                                ClientBody::StartAssistant {
                                    mode,
                                    backend,
                                    prompt: String::new(),
                                }
                            });
                        },
                        if running { "Stop" } else { "Start" }
                    }
                }
                if !error.is_empty() {
                    div { class: "assistant-error",
                        p { class: "field-warn", "{error}" }
                    }
                }
                // First-use disclosure: required before any start.
                if !accepted {
                    div { class: "assistant-disclosure",
                        FieldLabel { text: "Before you start".to_owned() }
                        p { class: "menu-note",
                            "The assistant can see your screen and hear your microphone while it runs. \
                             Nothing starts until you accept who may receive that data:"
                        }
                        for (_, line) in DATA_RECEIVERS {
                            p { class: "menu-note", "{line}" }
                        }
                        p { class: "field-warn",
                            "Skip password fields and payment screens: never type a secret for the assistant."
                        }
                        button {
                            class: "btn primary",
                            r#type: "button",
                            onclick: move |_| bridge::send_body(ClientBody::AcceptAssistantDisclosure {
                                providers: DATA_RECEIVERS.iter().map(|(id, _)| (*id).to_owned()).collect(),
                            }),
                            "I understand - allow the assistant"
                        }
                    }
                } else {
                    // A vendor picked after the first consent: re-show the
                    // compact prompt instead of silently blocking Start.
                    if !pending_vendors.is_empty() {
                        div { class: "assistant-disclosure",
                            FieldLabel { text: "New provider".to_owned() }
                            p { class: "menu-note",
                                "The model you picked is hosted by {pending_allowed}. \
                                 Your screen text, typed tasks and voice still go to it while the \
                                 assistant runs."
                            }
                            button {
                                class: "btn primary",
                                r#type: "button",
                                onclick: move |_| bridge::send_body(ClientBody::AcceptAssistantDisclosure {
                                    providers: pending_vendors.clone(),
                                }),
                                "I understand - allow {pending_allowed}"
                            }
                        }
                    }
                    if !can_start && !running {
                        p { class: "menu-note", "Accept the disclosure for this backend first." }
                    }
                    // Steering a live run: typed text (or a dictation
                    // transcript) goes to the same actor the dock uses. The
                    // session stays alive in Listening between tasks, so this
                    // input is what starts the next turn.
                    if running {
                        div { class: "assistant-task",
                            input {
                                class: "assistant-task-input",
                                r#type: "text",
                                placeholder: "Ask or tell the assistant...",
                                value: "{task_text}",
                                oninput: move |event| task_text.set(event.value()),
                                onkeydown: move |event| {
                                    if event.key() == Key::Enter {
                                        let text = task_text().trim().to_owned();
                                        if !text.is_empty() {
                                            bridge::send_body(ClientBody::AssistantSendText { text });
                                            task_text.set(String::new());
                                        }
                                    }
                                },
                            }
                            button {
                                class: "btn outline",
                                r#type: "button",
                                onclick: move |_| {
                                    let text = task_text().trim().to_owned();
                                    if !text.is_empty() {
                                        bridge::send_body(ClientBody::AssistantSendText { text });
                                        task_text.set(String::new());
                                    }
                                },
                                "Send"
                            }
                            // Push-to-talk: the same toggle the floating dock's
                            // mic button uses, so both surfaces share one flow.
                            button {
                                class: "btn outline",
                                r#type: "button",
                                onclick: move |_| {
                                    bridge::send_body(ClientBody::AssistantToggleMic);
                                },
                                "Mic"
                            }
                        }
                    }
                    if !transcript.is_empty() {
                        FieldLabel { text: "Recent".to_owned() }
                        div { class: "assistant-transcript",
                            for (index, (role, text)) in transcript.iter().rev().take(8).enumerate().rev() {
                                div {
                                    key: "{index}-{role}",
                                    class: if role == "user" {
                                        "assistant-msg role-user"
                                    } else if role == "system" {
                                        "assistant-msg role-system"
                                    } else {
                                        "assistant-msg role-assistant"
                                    },
                                    span { class: "assistant-role", "{role}" }
                                    p { class: "assistant-text", "{text}" }
                                }
                            }
                        }
                    }
                    // The whole control surface below: one screen, no long
                    // list to swipe past.
                    if running {
                        p { class: "menu-note",
                            "Stop the current session before changing mode, engine, capture, model, or confirmation policy. Spoken replies can be toggled live."
                        }
                    }
                    Group {
                        Row {
                            label: "Mode".to_owned(),
                            sub: mode_label.clone(),
                            end: RowEnd::Chevron,
                            on_tap: {
                                let provider_id = picked_provider.clone();
                                let model_id = picked_model.clone();
                                move |_| {
                                    if running {
                                        return;
                                    }
                                    let next = match mode {
                                        AssistantMode::Guide => AssistantMode::DryRun,
                                        AssistantMode::DryRun => AssistantMode::Act,
                                        AssistantMode::Act => AssistantMode::Guide,
                                    };
                                    send_settings(app, next, backend, capture, spoken, confirmations, provider_id.clone(), model_id.clone());
                                }
                            },
                        }
                        Row {
                            label: "Capture".to_owned(),
                            sub: capture_label.to_owned(),
                            end: RowEnd::Chevron,
                            on_tap: {
                                let provider_id = picked_provider.clone();
                                let model_id = picked_model.clone();
                                move |_| {
                                    if running {
                                        return;
                                    }
                                    let next = match capture {
                                        AssistantCaptureSource::Shizuku => AssistantCaptureSource::MediaProjection,
                                        AssistantCaptureSource::MediaProjection => AssistantCaptureSource::Shizuku,
                                    };
                                    send_settings(app, mode, backend, next, spoken, confirmations, provider_id.clone(), model_id.clone());
                                }
                            },
                        }
                        // Engine: a real picker (not a dead chevron). Tapping
                        // expands the four backends; picking one applies it,
                        // closes the list and clears stale errors.
                        Row {
                            label: "Engine".to_owned(),
                            sub: format!("{}{}", backend_label.clone(), backend_hint(backend)),
                            end: RowEnd::Chevron,
                            on_tap: move |_| {
                                if running {
                                    return;
                                }
                                let mut picker = backend_picker();
                                picker.toggle();
                                backend_picker.set(picker);
                            },
                        }
                        if !running && backend_picker.read().open {
                            for kind in BACKEND_ORDER {
                                Row {
                                    label: kind.label().to_owned(),
                                    sub: backend_hint(kind).trim().to_owned(),
                                    end: if backend == kind { RowEnd::Check } else { RowEnd::None },
                                    on_tap: {
                                        let provider_id = picked_provider.clone();
                                        let model_id = picked_model.clone();
                                        move |_| {
                                            let mut picker = backend_picker();
                                            picker.picked();
                                            backend_picker.set(picker);
                                            send_settings(app, mode, kind, capture, spoken, confirmations, provider_id.clone(), model_id.clone());
                                        }
                                    },
                                }
                            }
                        }
                        // One compact row instead of dozens of model rows: the
                        // picker is closed by default, so a fast swipe can
                        // never land on a hidden model.
                        Row {
                            label: "Model".to_owned(),
                            sub: selected_model_label.clone(),
                            end: RowEnd::Chevron,
                            on_tap: move |_| {
                                if running {
                                    return;
                                }
                                let mut picker = model_picker();
                                picker.toggle();
                                model_picker.set(picker);
                            },
                        }
                        if !running && model_picker.read().open {
                            Row {
                                label: "Follow Active Chat".to_owned(),
                                sub: "Use the active chat session's model".to_owned(),
                                end: if backend == AssistantBackendKind::Planner
                                    && picked_provider.is_empty()
                                {
                                    RowEnd::Check
                                } else {
                                    RowEnd::None
                                },
                                on_tap: move |_| {
                                    let mut picker = model_picker();
                                    picker.picked();
                                    model_picker.set(picker);
                                    send_settings(
                                        app,
                                        mode,
                                        AssistantBackendKind::Planner,
                                        capture,
                                        spoken,
                                        confirmations,
                                        String::new(),
                                        String::new(),
                                    );
                                },
                            }
                            for group in model_groups.iter() {
                                for model_name in group
                                    .models
                                    .iter()
                                    .filter(|m| crate::model::assistant::AssistantUiState::is_assistant_chat_model(m))
                                {
                                    Row { label: model_name.clone(),
                                        sub: if group.provider_id == mesa_proto::LOCAL_GGUF_PROVIDER_ID { "Local".to_owned() } else { group.label.clone() },
                                        end: if backend == AssistantBackendKind::Planner
                                            && picked_provider == group.provider_id
                                            && picked_model == *model_name
                                        { RowEnd::Check } else { RowEnd::None },
                                        on_tap: {
                                            let provider_id = group.provider_id.clone();
                                            let model_id = model_name.clone();
                                            move |_| {
                                                // Tapping a model closes the list again.
                                                let mut picker = model_picker();
                                                picker.picked();
                                                model_picker.set(picker);
                                                send_settings(
                                                    app,
                                                    mode,
                                                    AssistantBackendKind::Planner,
                                                    capture,
                                                    spoken,
                                                    confirmations,
                                                    provider_id.clone(),
                                                    model_id.clone(),
                                                );
                                            }
                                        },
                                    }
                                }
                            }
                        }
                        SwitchRow {
                            label: "Spoken replies".to_owned(),
                            on: spoken,
                            on_toggle: {
                                let provider_id = picked_provider.clone();
                                let model_id = picked_model.clone();
                                move |_| send_settings(app, mode, backend, capture, !spoken, confirmations, provider_id.clone(), model_id.clone())
                            },
                        }
                        SwitchRow {
                            label: "Ask before risky actions".to_owned(),
                            on: confirmations,
                            on_toggle: {
                                let provider_id = picked_provider.clone();
                                let model_id = picked_model.clone();
                                move |_| {
                                    if running {
                                        return;
                                    }
                                    send_settings(app, mode, backend, capture, spoken, !confirmations, provider_id.clone(), model_id.clone());
                                }
                            },
                        }
                    }
                    if let Some(card) = confirm {
                        div { class: "assistant-confirm",
                            p { class: "menu-note", "{card.summary}" }
                            p { class: "field-warn", "{card.reason}" }
                            div { class: "row-actions",
                                button {
                                    class: "btn ghost",
                                    r#type: "button",
                                    onclick: {
                                        let id = card.confirm_id.clone();
                                        move |_| bridge::send_body(ClientBody::AssistantConfirmReply {
                                            confirm_id: id.clone(),
                                            approved: false,
                                        })
                                    },
                                    "Deny"
                                }
                                button {
                                    class: "btn primary",
                                    r#type: "button",
                                    onclick: {
                                        let id = card.confirm_id.clone();
                                        move |_| bridge::send_body(ClientBody::AssistantConfirmReply {
                                            confirm_id: id.clone(),
                                            approved: true,
                                        })
                                    },
                                    "Approve"
                                }
                            }
                        }
                    }
                    // Saved procedural workflows (strictly explicit save only).
                    {
                        let workflows = app.read().assistant.workflows.clone();
                        let saveable = app.read().assistant.workflow_saveable;
                        if saveable || !workflows.is_empty() {
                            rsx! {
                                FieldLabel { text: "Saved workflows".to_owned() }
                                if saveable {
                                    button {
                                        class: "btn outline",
                                        r#type: "button",
                                        onclick: move |_| bridge::send_body(
                                            ClientBody::SaveLastAssistantWorkflow {
                                                name: String::new(),
                                            },
                                        ),
                                        "Remember last workflow"
                                    }
                                }
                                if !workflows.is_empty() {
                                    Group {
                                        for wf in workflows {
                                            {
                                                let wf_del = wf.id.clone();
                                                let steps_count = wf.steps.len();
                                                let sub = format!("{steps_count} steps · used {}x", wf.use_count);
                                                rsx! {
                                                    div { key: "wf-{wf.id}", class: "row",
                                                        span { class: "mcp-settings-label", "{wf.name}" }
                                                        span { class: "status-badge", "{sub}" }
                                                        button {
                                                            class: "btn ghost",
                                                            r#type: "button",
                                                            onclick: move |_| bridge::send_body(
                                                                ClientBody::DeleteAssistantWorkflow {
                                                                    id: wf_del.clone(),
                                                                },
                                                            ),
                                                            "Delete"
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        } else {
                            rsx! {}
                        }
                    }
                }
            }
        }
    }
}

/// Every backend, in the order the picker lists them.
pub const BACKEND_ORDER: [AssistantBackendKind; 4] = [
    AssistantBackendKind::Planner,
    AssistantBackendKind::GeminiLive1,
    AssistantBackendKind::GeminiLiveDuplex1,
    AssistantBackendKind::OpenAiRealtime,
];

/// A short note on what a backend does, shown under its name.
pub fn backend_hint(kind: AssistantBackendKind) -> &'static str {
    match kind {
        AssistantBackendKind::Planner => " · text planner, continuous voice",
        AssistantBackendKind::GeminiLive1 => " · realtime voice",
        AssistantBackendKind::GeminiLiveDuplex1 => " · realtime voice, duplex",
        AssistantBackendKind::OpenAiRealtime => " · realtime voice",
    }
}

/// Collapsible model picker state.
///
/// Closed by default: the sheet shows one compact row, so the dozens of
/// models are never on screen (and never under a swipe) until asked for.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ModelPicker {
    pub open: bool,
}

impl ModelPicker {
    /// Open or close the list.
    pub fn toggle(&mut self) {
        self.open = !self.open;
    }

    /// Picking a model closes the list again.
    pub fn picked(&mut self) {
        self.open = false;
    }

    /// The row's text, e.g. `Model: Antigravity · claude-sonnet-5-5-low ▸`.
    #[cfg(test)]
    pub fn label(&self, selected: &str) -> String {
        format!(
            "Model: {selected} {}",
            if self.open { "\u{25be}" } else { "\u{25b8}" }
        )
    }
}

/// Send the full settings blob (the daemon replaces it wholesale).
///
/// `provider_id`/`model_id` are the Assistant's explicit model pick; an empty
/// pair means "follow the active chat session", which the daemon resolves.
#[allow(clippy::too_many_arguments)]
fn send_settings(
    mut app: Signal<AppModel>,
    mode: AssistantMode,
    backend: AssistantBackendKind,
    capture: AssistantCaptureSource,
    spoken: bool,
    confirmations: bool,
    provider_id: String,
    model_id: String,
) {
    let mut settings = app.read().assistant.settings.clone();
    settings.mode = mode;
    settings.backend = backend;
    settings.capture_source = capture;
    settings.spoken_replies = spoken;
    settings.confirmations = confirmations;
    settings.provider_id = provider_id;
    settings.model_id = model_id;
    // Changing Model/Backend invalidates whatever error the previous pick
    // raised ("No key for Gemini"), so drop it before the daemon echoes the
    // new status back.
    {
        let mut model = app.write();
        model.assistant.clear_error();
    }
    bridge::send_body(ClientBody::SetAssistantSettings(settings));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_backend_vendor_is_named_in_the_disclosure() {
        let named: Vec<&str> = DATA_RECEIVERS.iter().map(|(id, _)| *id).collect();
        for backend in [
            AssistantBackendKind::Planner,
            AssistantBackendKind::GeminiLive1,
            AssistantBackendKind::GeminiLiveDuplex1,
            AssistantBackendKind::OpenAiRealtime,
        ] {
            assert!(
                named.contains(&backend.vendor()),
                "{} is not named in the disclosure",
                backend.vendor()
            );
        }
    }

    #[test]
    fn every_backend_is_in_the_picker_once() {
        let mut seen = Vec::new();
        for kind in BACKEND_ORDER {
            assert!(!seen.contains(&kind), "{kind:?} is listed twice");
            seen.push(kind);
            assert!(!kind.label().is_empty());
            assert!(!backend_hint(kind).is_empty());
        }
        assert_eq!(seen.len(), 4, "all four backends are pickable");
    }

    #[test]
    fn the_model_list_starts_collapsed() {
        let picker = ModelPicker::default();
        assert!(!picker.open, "the model list is closed until asked for");
        assert_eq!(
            picker.label("Antigravity · claude-sonnet-5-5-low"),
            "Model: Antigravity · claude-sonnet-5-5-low \u{25b8}"
        );
    }

    #[test]
    fn opening_and_picking_keeps_the_list_short() {
        let mut picker = ModelPicker::default();
        picker.toggle();
        assert!(picker.open, "tapping the row expands the list");
        assert!(picker.label("x").ends_with('\u{25be}'));
        picker.picked();
        assert!(!picker.open, "choosing a model collapses it again");
    }

    #[test]
    fn disclosure_lines_name_the_data_they_receive() {
        for (_, line) in DATA_RECEIVERS {
            assert!(
                line.contains("screen") || line.contains("audio") || line.contains("frames"),
                "{line}"
            );
        }
    }
}

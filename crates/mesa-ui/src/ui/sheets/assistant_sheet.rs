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
    let mode = state.settings.mode;
    let backend = state.settings.backend;
    let capture = state.settings.capture_source;
    let spoken = state.settings.spoken_replies;
    let confirmations = state.settings.confirmations;
    let accepted = state.settings.disclosure_accepted;
    let can_start = state.can_start();
    let running = state.status.running;
    let status_line = state.status_line();
    let mode_label = mode.label().to_owned();
    let backend_label = backend.label().to_owned();
    let capture_label = match capture {
        AssistantCaptureSource::Shizuku => "Shizuku",
        AssistantCaptureSource::MediaProjection => "Screen Share",
    };
    let confirm = state.confirm.clone();
    let transcript = state.transcript.clone();
    rsx! {
        Sheet {
            title: "Assistant".to_string(),
            on_close: move |_| overlay.set(Overlay::None),
            div { class: "assistant-sheet",
                // First-use disclosure: required before any start.
                if !accepted {
                    div { class: "assistant-disclosure",
                        FieldLabel { text: "Before you start".to_owned() }
                        p { class: "menu-note",
                            "The assistant can see your screen and hear your microphone while it runs. \\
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
                    Group {
                        Row {
                            label: "Mode".to_owned(),
                            sub: mode_label.clone(),
                            end: RowEnd::Chevron,
                            on_tap: move |_| {
                                let next = match mode {
                                    AssistantMode::Guide => AssistantMode::DryRun,
                                    AssistantMode::DryRun => AssistantMode::Act,
                                    AssistantMode::Act => AssistantMode::Guide,
                                };
                                send_settings(app, next, backend, capture, spoken, confirmations);
                            },
                        }
                        Row {
                            label: "Backend".to_owned(),
                            sub: backend_label.clone(),
                            end: RowEnd::Chevron,
                            on_tap: move |_| {
                                let next = match backend {
                                    AssistantBackendKind::Planner => AssistantBackendKind::GeminiLive1,
                                    AssistantBackendKind::GeminiLive1 => AssistantBackendKind::GeminiLiveDuplex1,
                                    AssistantBackendKind::GeminiLiveDuplex1 => AssistantBackendKind::OpenAiRealtime,
                                    AssistantBackendKind::OpenAiRealtime => AssistantBackendKind::Planner,
                                };
                                send_settings(app, mode, next, capture, spoken, confirmations);
                            },
                        }
                        Row {
                            label: "Capture".to_owned(),
                            sub: capture_label.to_owned(),
                            end: RowEnd::Chevron,
                            on_tap: move |_| {
                                let next = match capture {
                                    AssistantCaptureSource::Shizuku => AssistantCaptureSource::MediaProjection,
                                    AssistantCaptureSource::MediaProjection => AssistantCaptureSource::Shizuku,
                                };
                                send_settings(app, mode, backend, next, spoken, confirmations);
                            },
                        }
                        SwitchRow {
                            label: "Spoken replies".to_owned(),
                            on: spoken,
                            on_toggle: move |_| send_settings(app, mode, backend, capture, !spoken, confirmations),
                        }
                        SwitchRow {
                            label: "Ask before risky actions".to_owned(),
                            on: confirmations,
                            on_toggle: move |_| send_settings(app, mode, backend, capture, spoken, !confirmations),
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
                    div { class: "assistant-controls",
                        span {
                            class: if running { "status-badge ok" } else { "status-badge" },
                            "{status_line}"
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
                    if !can_start && !running {
                        p { class: "menu-note", "Accept the disclosure for this backend first." }
                    }
                    if !transcript.is_empty() {
                        FieldLabel { text: "Recent".to_owned() }
                        div { class: "assistant-transcript",
                            for (index, (role, text)) in transcript.iter().rev().take(8).enumerate().rev() {
                                p { key: "{index}-{role}", class: "menu-note",
                                    b { "{role}: " }
                                    "{text}"
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

/// Send the full settings blob (the daemon replaces it wholesale).
fn send_settings(
    app: Signal<AppModel>,
    mode: AssistantMode,
    backend: AssistantBackendKind,
    capture: AssistantCaptureSource,
    spoken: bool,
    confirmations: bool,
) {
    let mut settings = app.read().assistant.settings.clone();
    settings.mode = mode;
    settings.backend = backend;
    settings.capture_source = capture;
    settings.spoken_replies = spoken;
    settings.confirmations = confirmations;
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
    fn disclosure_lines_name_the_data_they_receive() {
        for (_, line) in DATA_RECEIVERS {
            assert!(
                line.contains("screen") || line.contains("audio") || line.contains("frames"),
                "{line}"
            );
        }
    }
}

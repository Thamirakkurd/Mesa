//! Top-level interactive permission pop-up for hosted CLI approvals.
//!
//! Mounted last in the app shell so it renders above every view and sheet.
//! The queue lives in [`AppModel`]; this component only reads the front
//! prompt and forwards decisions through `AppModel::respond_permission`.

use dioxus::prelude::*;
use mesa_proto::{PermissionDecision, PermissionPrompt};

use crate::app_model::AppModel;

/// Front-prompt modal (or minimized pill when the user deferred).
#[component]
pub fn PermissionModal(app: Signal<AppModel>) -> Element {
    let model = app.read();
    let Some(prompt) = model.front_permission() else {
        return rsx! {};
    };
    let prompt = prompt.clone();
    let total = model.permission_queue.len();
    let index = 1usize;
    let minimized = model.permission_minimized;
    let answers = model.permission_answers.clone();
    let note = model.permission_note.clone();
    drop(model);
    if minimized {
        return rsx! {
            button {
                class: "perm-pill",
                r#type: "button",
                onclick: move |_| {
                    app.write().permission_minimized = false;
                },
                "Approval needed: {prompt.tool_name} ({short_target(&prompt)}) — Tap to review"
            }
        };
    }
    rsx! {
        div {
            class: "perm-scrim",
            div {
                class: "perm-modal",
                role: "dialog",
                "aria-modal": "true",
                "aria-label": "Permission approval",
                header { class: "perm-head",
                    span { class: "perm-badge", "🛡" }
                    div { class: "perm-head-text",
                        span { class: "perm-source", "{prompt.source_label}" }
                        span { class: "perm-summary", "{prompt.summary}" }
                    }
                    span { class: "perm-tool", "{prompt.tool_name}" }
                    if total > 1 {
                        span { class: "perm-counter", "{index} of {total}" }
                    }
                    button {
                        class: "icon-btn perm-min",
                        r#type: "button",
                        title: "Minimize",
                        onclick: move |_| {
                            app.write().permission_minimized = true;
                        },
                        "–"
                    }
                }
                div { class: "perm-body",
                    if !prompt.command_or_target.is_empty() {
                        pre { class: "perm-command", "{prompt.command_or_target}" }
                    }
                    if !prompt.input_preview.is_empty()
                        && prompt.input_preview != prompt.command_or_target
                    {
                        pre { class: "perm-preview", "{prompt.input_preview}" }
                    }
                    {question_cards(app, &prompt, &answers)}
                }
                div { class: "perm-note-row",
                    input {
                        class: "perm-note",
                        r#type: "text",
                        placeholder: "Add note if denying…",
                        value: "{note}",
                        oninput: move |event| {
                            app.write().permission_note = event.value();
                        },
                    }
                }
                footer { class: "perm-actions",
                    button {
                        class: "perm-btn perm-allow",
                        r#type: "button",
                        onclick: {
                            let prompt = prompt.clone();
                            move |_| {
                                allow_once(app, &prompt);
                            }
                        },
                        "Allow once"
                    }
                    if let Some(label) = prompt.session_rule_label.clone() {
                        button {
                            class: "perm-btn perm-session",
                            r#type: "button",
                            onclick: {
                                let prompt = prompt.clone();
                                move |_| {
                                    allow_session(app, &prompt);
                                }
                            },
                            "{label}"
                        }
                    }
                    button {
                        class: "perm-btn perm-deny",
                        r#type: "button",
                        onclick: {
                            let prompt = prompt.clone();
                            move |_| {
                                deny(app, &prompt);
                            }
                        },
                        "Deny"
                    }
                }
            }
        }
    }
}

fn short_target(prompt: &PermissionPrompt) -> String {
    prompt
        .command_or_target
        .chars()
        .take(24)
        .collect::<String>()
        .trim()
        .to_owned()
}

fn allow_once(app: Signal<AppModel>, prompt: &PermissionPrompt) {
    let answers = if prompt.tool_name == "AskUserQuestion" {
        app.read().permission_answer_pairs()
    } else {
        Vec::new()
    };
    let request_id = prompt.request_id.clone();
    app.write().respond_permission(
        &request_id,
        PermissionDecision::AllowOnce,
        None,
        answers,
    );
}

fn allow_session(app: Signal<AppModel>, prompt: &PermissionPrompt) {
    let answers = if prompt.tool_name == "AskUserQuestion" {
        app.read().permission_answer_pairs()
    } else {
        Vec::new()
    };
    let request_id = prompt.request_id.clone();
    app.write().respond_permission(
        &request_id,
        PermissionDecision::AllowForSession,
        None,
        answers,
    );
}

fn deny(app: Signal<AppModel>, prompt: &PermissionPrompt) {
    let reason = {
        let note = app.read().permission_note.trim().to_owned();
        (!note.is_empty()).then_some(note)
    };
    let request_id = prompt.request_id.clone();
    app.write().respond_permission(&request_id, PermissionDecision::Deny, reason, Vec::new());
}

fn question_cards(
    app: Signal<AppModel>,
    prompt: &PermissionPrompt,
    answers: &std::collections::HashMap<String, Vec<String>>,
) -> Element {
    if prompt.questions.is_empty() {
        return rsx! {};
    }
    rsx! {
        div { class: "perm-questions",
            for question in &prompt.questions {
                div { class: "perm-question",
                    div { class: "perm-q-head",
                        if !question.header.is_empty() {
                            span { class: "perm-q-header", "{question.header}" }
                        }
                        span { class: "perm-q-text", "{question.question}" }
                        if question.multi_select {
                            span { class: "perm-q-multi", "multi-select" }
                        }
                    }
                    for option in &question.options {
                        {option_row(app, prompt, question, option, answers)}
                    }
                }
            }
        }
    }
}

fn option_row(
    app: Signal<AppModel>,
    _prompt: &PermissionPrompt,
    question: &mesa_proto::PermissionQuestion,
    option: &str,
    answers: &std::collections::HashMap<String, Vec<String>>,
) -> Element {
    let label = option.split(" — ").next().unwrap_or(option).to_owned();
    let desc = option
        .split_once(" — ")
        .map(|(_, rest)| rest.to_owned())
        .unwrap_or_default();
    let selected = answers
        .get(&question.question)
        .map(|chosen| chosen.iter().any(|value| value == &label))
        .unwrap_or(false);
    let question_text = question.question.clone();
    let multi = question.multi_select;
    let label_value = label.clone();
    rsx! {
        button {
            class: if selected { "perm-option selected" } else { "perm-option" },
            r#type: "button",
            onclick: move |_| {
                app.write()
                    .toggle_permission_answer(&question_text, &label_value, multi);
            },
            span { class: "perm-option-label", "{label}" }
            if !desc.is_empty() {
                span { class: "perm-option-desc", "{desc}" }
            }
        }
    }
}

/// Header-menu action: forget this session's remembered approvals.
pub fn reset_approvals(app: &mut AppModel) {
    app.reset_session_approvals();
}

//! Interactive permission approval for hosted CLI prompts, as a bottom sheet
//! (with a toast in the dock when minimised).
//!
//! The sheet is mounted last in the app shell so it renders above every
//! view and sheet.
//! The queue lives in [`AppModel`]; this component only reads the front
//! prompt and forwards decisions through `AppModel::respond_permission`.

use dioxus::prelude::*;
use mesa_proto::{PermissionDecision, PermissionPrompt};

use crate::app_model::AppModel;
use crate::components::icons::{Icon, IconName};
use crate::components::kit::ToastBar;
use crate::components::sheet::{SheetFrame, SheetSize};

/// Front prompt as a bottom sheet; a minimised prompt shows nothing here
/// (see [`PermissionToast`]).
#[component]
pub fn PermissionModal(app: Signal<AppModel>) -> Element {
    let model = app.read();
    let Some(prompt) = model.front_permission() else {
        return rsx! {};
    };
    if model.permission_minimized {
        return rsx! {};
    }
    let prompt = prompt.clone();
    let total = model.permission_queue.len();
    let answers = model.permission_answers.clone();
    let note = model.permission_note.clone();
    drop(model);
    let title = if total > 1 {
        format!("Approval needed · 1 of {total}")
    } else {
        "Approval needed".to_owned()
    };
    rsx! {
        SheetFrame {
            title,
            size: SheetSize::Auto,
            confirm: false,
            on_close: move |_| {
                app.write().permission_minimized = true;
            },
            on_confirm: move |_| {},
            div { class: "perm-sheet",
                div { class: "perm-who",
                    span { class: "perm-glyph", Icon { name: IconName::Alert, size: 20 } }
                    div { class: "perm-head-text",
                        span { class: "perm-source", "{prompt.source_label}" }
                        span { class: "perm-summary", "{prompt.summary}" }
                    }
                    span { class: "perm-tool", "{prompt.tool_name}" }
                }
                if !prompt.command_or_target.is_empty() {
                    pre { class: "perm-command", "{prompt.command_or_target}" }
                }
                if !prompt.input_preview.is_empty()
                    && prompt.input_preview != prompt.command_or_target
                {
                    pre { class: "perm-preview", "{prompt.input_preview}" }
                }
                {question_cards(app, &prompt, &answers)}
                input {
                    class: "perm-note",
                    r#type: "text",
                    placeholder: "Add note if denying…",
                    value: "{note}",
                    oninput: move |event| {
                        app.write().permission_note = event.value();
                    },
                }
                PermissionButtons { app, prompt }
            }
        }
    }
}

/// Allow (primary), the session rule (secondary) and Deny (ghost).
#[component]
fn PermissionButtons(app: Signal<AppModel>, prompt: PermissionPrompt) -> Element {
    let allow_prompt = prompt.clone();
    let session_prompt = prompt.clone();
    let deny_prompt = prompt.clone();
    rsx! {
        div { class: "perm-actions",
            button {
                class: "pill-btn primary wide",
                r#type: "button",
                onclick: move |_| allow_once(app, &allow_prompt),
                "Allow once"
            }
            if let Some(label) = prompt.session_rule_label.clone() {
                button {
                    class: "pill-btn wide",
                    r#type: "button",
                    onclick: move |_| allow_session(app, &session_prompt),
                    "{label}"
                }
            }
            button {
                class: "pill-btn ghost wide",
                r#type: "button",
                onclick: move |_| deny(app, &deny_prompt),
                "Deny"
            }
        }
    }
}

/// The minimised prompt, shown in the dock above the tab bar.
#[component]
pub fn PermissionToast(mut app: Signal<AppModel>) -> Element {
    let model = app.read();
    let Some(prompt) = model.front_permission() else {
        return rsx! {};
    };
    if !model.permission_minimized {
        return rsx! {};
    }
    let title = format!("{} · {}", prompt.tool_name, short_target(prompt));
    drop(model);
    rsx! {
        ToastBar {
            icon: IconName::Alert,
            title,
            kicker: "Approval needed".to_owned(),
            danger: false,
            on_tap: move |_| {
                app.write().permission_minimized = false;
            },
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

fn allow_once(mut app: Signal<AppModel>, prompt: &PermissionPrompt) {
    let answers = if prompt.tool_name == "AskUserQuestion" {
        app.read().permission_answer_pairs()
    } else {
        Vec::new()
    };
    let request_id = prompt.request_id.clone();
    app.write()
        .respond_permission(&request_id, PermissionDecision::AllowOnce, None, answers);
}

fn allow_session(mut app: Signal<AppModel>, prompt: &PermissionPrompt) {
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

fn deny(mut app: Signal<AppModel>, prompt: &PermissionPrompt) {
    let reason = {
        let note = app.read().permission_note.trim().to_owned();
        (!note.is_empty()).then_some(note)
    };
    let request_id = prompt.request_id.clone();
    app.write()
        .respond_permission(&request_id, PermissionDecision::Deny, reason, Vec::new());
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
    mut app: Signal<AppModel>,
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

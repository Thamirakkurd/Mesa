//! Git sheet: project-scoped guest git actions and PAT status.
//!
//! The token field is write-only; after saving, the UI only receives a boolean
//! (`has_git_pat`) and never reads the secret back.

use dioxus::prelude::*;
use mesa_proto::{ClientBody, GitOp};

use crate::bridge;
use crate::model::AppModel;
use crate::ui::kit::sheet::Sheet;
use crate::ui::shell::overlay::Overlay;

#[component]
pub fn GitSheet(app: Signal<AppModel>, mut overlay: Signal<Overlay>) -> Element {
    let projects = app.read().projects.clone();
    let active = app.read().active_project_id.clone();
    let has_pat = app.read().has_git_pat;
    let result = app.read().git.clone();
    let selected = use_signal(String::new);
    let pat = use_signal(String::new);

    let project_id = {
        let chosen = selected.read().clone();
        if chosen.is_empty() {
            active.clone().unwrap_or_default()
        } else {
            chosen
        }
    };
    let project_name = projects
        .iter()
        .find(|project| project.id == project_id)
        .map(|project| project.name.clone())
        .unwrap_or_else(|| "General".to_owned());
    let choices: Vec<(String, String, bool)> = projects
        .iter()
        .map(|project| {
            (
                project.id.clone(),
                project.name.clone(),
                project.id == project_id,
            )
        })
        .collect();
    let auto_mode = projects
        .iter()
        .find(|project| project.id == project_id)
        .and_then(|project| project.auto_commit);
    let has_project = !project_id.is_empty();

    rsx! {
        Sheet {
            title: "Git".to_string(),
            on_close: move |_| overlay.set(Overlay::None),
            div { class: "diag-section",
                h3 { class: "menu-group-title", "Project: {project_name}" }
                if choices.is_empty() {
                    p { class: "diag-note", "Create a project in the drawer first." }
                } else {
                    div { class: "git-projects",
                        for (id, name, is_active) in choices {
                            ProjectChoice { id, name, is_active, selected }
                        }
                    }
                }
            }
            GitPatSection { has_pat, pat }
            GitAutoCommit { auto_mode, project_id: project_id.clone() }
            if !has_project {
                p { class: "field-warn",
                    "General has no repository. Select a project, or use Clone — \
                     it creates and selects a project automatically."
                }
            }
            div { class: "diag-section",
                h3 { class: "menu-group-title", "Actions" }
                div { class: "diag-actions",
                    GitButton {
                        project_id: project_id.clone(),
                        label: "Status",
                        op: GitOp::Status,
                        disabled: !has_project,
                    }
                    GitButton {
                        project_id: project_id.clone(),
                        label: "Log",
                        op: GitOp::Log,
                        disabled: !has_project,
                    }
                    GitButton {
                        project_id: project_id.clone(),
                        label: "Fetch",
                        op: GitOp::Fetch,
                        disabled: !has_project,
                    }
                    GitButton {
                        project_id: project_id.clone(),
                        label: "Pull",
                        op: GitOp::Pull,
                        disabled: !has_project,
                    }
                    GitButton {
                        project_id: project_id.clone(),
                        label: "Push",
                        op: GitOp::Push,
                        disabled: !has_project,
                    }
                }
                CommitRow { project_id: project_id.clone(), disabled: !has_project }
                CloneRow { project_id }
            }
            if let Some(output) = result {
                div { class: "diag-section",
                    h3 { class: "menu-group-title", "{output.op} — {status(output.ok)}" }
                    pre { class: "git-output", "{output.output}" }
                }
            }
        }
    }
}

/// Per-project auto-commit override; `None` inherits the global default.
#[component]
fn GitAutoCommit(auto_mode: Option<bool>, project_id: String) -> Element {
    if project_id.is_empty() {
        return rsx! {};
    }
    rsx! {
        div { class: "git-auto-commit",
            div { class: "menu-group-title", "Auto-commit after turn" }
            div { class: "pill-row",
                for (mode, label, active) in [
                    (None, "Inherit", auto_mode.is_none()),
                    (Some(true), "On", auto_mode == Some(true)),
                    (Some(false), "Off", auto_mode == Some(false)),
                ] {
                    button {
                        key: "{label}",
                        class: if active { "level-pill on" } else { "level-pill" },
                        r#type: "button",
                        onclick: {
                            let pid = project_id.clone();
                            move |_| bridge::send_body(ClientBody::SetProjectAutoCommit {
                                project_id: pid.clone(),
                                mode,
                            })
                        },
                        "{label}"
                    }
                }
            }
        }
    }
}

/// Write-only GitHub token card; only `has_git_pat` ever comes back from the daemon.
#[component]
fn GitPatSection(has_pat: bool, mut pat: Signal<String>) -> Element {
    rsx! {
        div { class: "diag-section",
            h3 { class: "menu-group-title", "GitHub token" }
            p { class: "diag-note",
                if has_pat {
                    "Saved in device keystore · write-only"
                } else {
                    "No token saved"
                }
            }
            input {
                r#type: "password",
                placeholder: "ghp_…",
                value: "{pat()}",
                oninput: move |event| pat.set(event.value()),
            }
            div { class: "diag-actions",
                button {
                    class: "btn",
                    r#type: "button",
                    onclick: move |_| {
                        // An empty field must never erase the vault token; only
                        // the explicit Remove action clears it.
                        let token = pat.read().trim().to_owned();
                        if !token.is_empty() {
                            bridge::send_body(ClientBody::SetGitPat { pat: token });
                        }
                        pat.set(String::new());
                    },
                    "Save token"
                }
                button {
                    class: "btn danger",
                    r#type: "button",
                    disabled: !has_pat,
                    onclick: move |_| bridge::send_body(ClientBody::SetGitPat {
                        pat: String::new(),
                    }),
                    "Remove token"
                }
            }
        }
    }
}

#[component]
fn ProjectChoice(
    id: String,
    name: String,
    is_active: bool,
    mut selected: Signal<String>,
) -> Element {
    let chosen = id.clone();
    let class = if is_active { "btn active" } else { "btn ghost" };
    rsx! {
        button {
            class,
            r#type: "button",
            onclick: move |_| selected.set(chosen.clone()),
            "{name}"
        }
    }
}

#[component]
fn GitButton(project_id: String, label: &'static str, op: GitOp, disabled: bool) -> Element {
    let id = project_id.clone();
    rsx! {
        button {
            class: "btn",
            r#type: "button",
            disabled,
            onclick: move |_| send_git(&id, op.clone()),
            "{label}"
        }
    }
}

#[component]
fn CommitRow(project_id: String, disabled: bool) -> Element {
    let mut message = use_signal(String::new);
    let id = project_id.clone();
    rsx! {
        div { class: "git-row",
            input {
                r#type: "text",
                placeholder: "Commit message",
                value: "{message()}",
                oninput: move |event| message.set(event.value()),
            }
            button {
                class: "btn",
                r#type: "button",
                disabled,
                onclick: move |_| {
                    send_git(&id, GitOp::Commit { message: message.read().clone() });
                    message.set(String::new());
                },
                "Commit"
            }
        }
    }
}

#[component]
fn CloneRow(project_id: String) -> Element {
    let mut url = use_signal(String::new);
    let id = project_id.clone();
    let can_clone = !url.read().trim().is_empty();
    rsx! {
        div { class: "git-row",
            input {
                r#type: "text",
                placeholder: "https://github.com/owner/repo.git",
                value: "{url()}",
                oninput: move |event| url.set(event.value()),
            }
            button {
                class: "btn",
                r#type: "button",
                disabled: !can_clone,
                onclick: move |_| {
                    send_git(&id, GitOp::Clone { url: url.read().trim().to_owned() });
                    url.set(String::new());
                },
                "Clone"
            }
        }
    }
}

fn send_git(project_id: &str, op: GitOp) {
    bridge::send_body(ClientBody::GitCommand {
        project_id: project_id.to_owned(),
        op,
    });
}

fn status(ok: bool) -> &'static str {
    if ok {
        "ok"
    } else {
        "failed"
    }
}

//! Sectioned Mode controls: enable, waves, auto-run, routing, approvals.

use dioxus::prelude::*;
use mesa_proto::{
    format_harness_model_label, group_harness_models, ClientBody, SectionStatus,
    SectionedRunStatus, SectionedSettings,
};

use super::overlay::Overlay;
use super::sheet::Sheet;
use crate::app_model::AppModel;
use crate::bridge;

fn save(mut settings: SectionedSettings) {
    settings = settings.normalized();
    bridge::send_body(ClientBody::SetSectionedSettings { settings });
}

/// Sectioned-mode settings, live runs, plan approval and conflict controls.
#[component]
pub fn SectionSheet(app: Signal<AppModel>, mut overlay: Signal<Overlay>) -> Element {
    let settings = app.read().sectioned_settings.clone();
    let enabled = settings.enabled;
    let concurrency = settings.concurrency;
    let auto_run = settings.auto_run;
    let role_routing = settings.role_routing;
    let for_enabled = settings.clone();
    let for_decrease = settings.clone();
    let for_increase = settings.clone();
    let for_auto_run = settings.clone();
    let for_routing = settings.clone();
    let runs = app.read().sectioned_runs.clone();
    let mut routing_open = use_signal(|| false);
    rsx! {
        Sheet {
            title: "Sectioned Mode".to_owned(),
            on_close: move |_| overlay.set(Overlay::None),
            div { class: "menu-group",
                div { class: "menu-group-title", "Sections" }
                ToggleRow {
                    label: "Sections enabled",
                    on: enabled,
                    onclick: move |_| {
                        let mut next = for_enabled.clone();
                        next.enabled = !next.enabled;
                        save(next);
                    },
                }
                p { class: "menu-note",
                    "Highlighted in the composer. Parallel sections run in isolated worktrees."
                }
                div { class: "row",
                    span { class: "menu-note", "Parallel concurrency" }
                    button {
                        class: "btn ghost",
                        r#type: "button",
                        disabled: concurrency <= 1,
                        onclick: move |_| {
                            let mut next = for_decrease.clone();
                            next.concurrency = (next.concurrency - 1).clamp(1, 6);
                            save(next);
                        },
                        "−"
                    }
                    span { "{concurrency}" }
                    button {
                        class: "btn ghost",
                        r#type: "button",
                        disabled: concurrency >= 6,
                        onclick: move |_| {
                            let mut next = for_increase.clone();
                            next.concurrency = (next.concurrency + 1).clamp(1, 6);
                            save(next);
                        },
                        "+"
                    }
                }
                ToggleRow {
                    label: "Auto-run",
                    on: auto_run,
                    onclick: move |_| {
                        let mut next = for_auto_run.clone();
                        next.auto_run = !next.auto_run;
                        save(next);
                    },
                }
                p { class: "menu-note",
                    "Off pauses at Plan Approval. On runs hands-off."
                }
                ToggleRow {
                    label: "Role routing & quota fallback",
                    on: role_routing,
                    onclick: move |_| {
                        let mut next = for_routing.clone();
                        next.role_routing = !next.role_routing;
                        save(next);
                    },
                }
                if role_routing {
                    button {
                        class: "btn ghost",
                        r#type: "button",
                        onclick: move |_| routing_open.set(!routing_open()),
                        if routing_open() { "Hide routing pickers" } else { "Show routing pickers" }
                    }
                    if routing_open() {
                        RoutingPickers { app, settings }
                    }
                }
            }
            div { class: "menu-group",
                div { class: "menu-group-title", "Runs" }
                if runs.is_empty() {
                    p { class: "menu-note", "No sectioned runs yet." }
                }
                for run in runs {
                    RunCard { run }
                }
            }
        }
    }
}

/// Label plus on/off pill for one boolean setting.
#[component]
fn ToggleRow(label: String, on: bool, onclick: EventHandler<()>) -> Element {
    rsx! {
        div { class: "row",
            span { class: "menu-note", "{label}" }
            button {
                class: if on { "level-pill on" } else { "level-pill" },
                r#type: "button",
                onclick: move |_| onclick.call(()),
                if on { "On" } else { "Off" }
            }
        }
    }
}

/// Discovered model options (`slug`, picker label) across both CLIs.
fn model_options(app: &Signal<AppModel>) -> Vec<(String, String)> {
    let snapshot = app.read();
    let mut options: Vec<(String, String)> = vec![(String::new(), "Default".to_owned())];
    for info in snapshot.harnesses.values() {
        for group in group_harness_models(&info.discovered_models) {
            for variant in &group.variants {
                let label = format_harness_model_label(&info.discovered_models, &variant.slug);
                if !options.iter().any(|(slug, _)| slug == &variant.slug) {
                    options.push((variant.slug.clone(), label));
                }
            }
        }
    }
    options
}

/// One labelled native model picker writing back into the settings.
#[component]
fn ModelPicker(
    label: String,
    value: String,
    options: Vec<(String, String)>,
    onchange: EventHandler<String>,
) -> Element {
    rsx! {
        label { class: "menu-note",
            "{label}"
            select {
                class: "text-input",
                value: "{value}",
                onchange: move |event| onchange.call(event.value()),
                for (slug, text) in options {
                    option { value: "{slug}", selected: slug == value, "{text}" }
                }
            }
        }
    }
}

/// Planner / executors / reviewer / fallback pickers (routing enabled only).
#[component]
fn RoutingPickers(app: Signal<AppModel>, settings: SectionedSettings) -> Element {
    let options = model_options(&app);
    let planner = settings.planner_model.clone();
    let executor = settings.executor_model.clone();
    let reviewer = settings.reviewer_model.clone();
    let fallback = settings.fallback_model.clone();
    let for_planner = settings.clone();
    let for_executor = settings.clone();
    let for_reviewer = settings.clone();
    let for_fallback = settings.clone();
    rsx! {
        ModelPicker {
            label: "Planner".to_owned(),
            value: planner,
            options: options.clone(),
            onchange: move |slug| {
                let mut next = for_planner.clone();
                next.planner_model = slug;
                save(next);
            },
        }
        ModelPicker {
            label: "Parallel executors".to_owned(),
            value: executor,
            options: options.clone(),
            onchange: move |slug| {
                let mut next = for_executor.clone();
                next.executor_model = slug;
                save(next);
            },
        }
        ModelPicker {
            label: "Conflict review".to_owned(),
            value: reviewer,
            options: options.clone(),
            onchange: move |slug| {
                let mut next = for_reviewer.clone();
                next.reviewer_model = slug;
                save(next);
            },
        }
        ModelPicker {
            label: "Quota fallback".to_owned(),
            value: fallback,
            options,
            onchange: move |slug| {
                let mut next = for_fallback.clone();
                next.fallback_model = slug;
                save(next);
            },
        }
    }
}

/// One run with wave progress, approval and conflict controls.
#[component]
fn RunCard(run: mesa_proto::SectionedRunSummary) -> Element {
    let done = run
        .sections
        .iter()
        .filter(|row| row.status == SectionStatus::Completed)
        .count();
    let running = run
        .sections
        .iter()
        .filter(|row| row.status == SectionStatus::Running)
        .count();
    let awaiting = run.status == SectionedRunStatus::AwaitingApproval;
    let run_id = run.id.clone();
    rsx! {
        div { class: "section-run",
            div { class: "row",
                span { class: "status-badge", "{run.status.as_str()}" }
                span { class: "menu-note",
                    "{done}/{run.sections.len()} sections"
                    if running > 0 {
                        " · {running} running"
                    }
                }
            }
            p { class: "menu-note", "{run.prompt}" }
            for section in run.sections.clone() {
                SectionRow { run_id: run_id.clone(), section, awaiting }
            }
            if awaiting {
                button {
                    class: "btn primary",
                    r#type: "button",
                    onclick: move |_| bridge::send_body(ClientBody::ApproveSectionedRun {
                        run_id: run_id.clone(),
                    }),
                    "Approve & Run"
                }
            }
        }
    }
}

/// One section row with edit/drop (approval) and conflict resolution.
#[component]
fn SectionRow(run_id: String, section: mesa_proto::SectionSummary, awaiting: bool) -> Element {
    let mut editing = use_signal(|| false);
    let mut draft = use_signal(|| section.title.clone());
    let conflict =
        section.status == SectionStatus::Failed && section.error.starts_with("merge conflict");
    let edit_id = section.id.clone();
    let drop_id = section.id.clone();
    let retry_id = section.id.clone();
    let discard_id = section.id.clone();
    let run_for_edit = run_id.clone();
    let run_for_drop = run_id.clone();
    let run_for_retry = run_id.clone();
    let run_for_discard = run_id.clone();
    rsx! {
        div { class: "section-row",
            span { class: "status-badge", "{section.status.as_str()}" }
            if editing() {
                input {
                    class: "text-input",
                    r#type: "text",
                    value: "{draft}",
                    oninput: move |event| draft.set(event.value()),
                }
                button {
                    class: "btn ghost",
                    r#type: "button",
                    onclick: move |_| {
                        bridge::send_body(ClientBody::EditSectionPlan {
                            run_id: run_for_edit.clone(),
                            section_id: edit_id.clone(),
                            title: draft.read().trim().to_owned(),
                        });
                        editing.set(false);
                    },
                    "Save"
                }
            } else {
                span { class: "section-title", "{section.title}" }
            }
            if awaiting && !editing() {
                button {
                    class: "btn ghost",
                    r#type: "button",
                    onclick: move |_| editing.set(true),
                    "Edit"
                }
                button {
                    class: "btn ghost",
                    r#type: "button",
                    onclick: move |_| bridge::send_body(ClientBody::DropSectionPlan {
                        run_id: run_for_drop.clone(),
                        section_id: drop_id.clone(),
                    }),
                    "Drop"
                }
            }
            if conflict {
                span { class: "menu-note", "{section.error}" }
                button {
                    class: "btn primary",
                    r#type: "button",
                    onclick: move |_| bridge::send_body(ClientBody::ResolveSectionConflict {
                        run_id: run_for_retry.clone(),
                        section_id: retry_id.clone(),
                        strategy: "retry".to_owned(),
                    }),
                    "Retry merge"
                }
                button {
                    class: "btn danger",
                    r#type: "button",
                    onclick: move |_| bridge::send_body(ClientBody::ResolveSectionConflict {
                        run_id: run_for_discard.clone(),
                        section_id: discard_id.clone(),
                        strategy: "drop".to_owned(),
                    }),
                    "Drop section"
                }
            }
            if !section.error.is_empty() && !conflict {
                span { class: "menu-note", "{section.error}" }
            }
        }
    }
}

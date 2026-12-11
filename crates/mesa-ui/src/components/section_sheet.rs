//! Orchestrator Mode controls: pipeline picker, run toggles, role routing,
//! live runs, plan approval and conflict controls.
//!
//! Every control reads and writes the one persisted
//! [`SectionedSettings`] on the app model, so this sheet and the composer
//! pill can never disagree about Orchestrator Mode state. Writes go through
//! the canonical fields (`pipeline`, `parallel_concurrency`, `planner`, …);
//! `save` normalizes, which syncs the legacy mirror strings.

use dioxus::prelude::*;
use mesa_proto::{
    ClientBody, OrchestratorPipeline, SectionStatus, SectionedRunStatus, SectionedSettings,
};

use super::overlay::Overlay;
use super::sheet::Sheet;
use crate::app_model::AppModel;
use crate::bridge;

fn save(mut settings: SectionedSettings) {
    settings = settings.normalized();
    bridge::send_body(ClientBody::SetSectionedSettings { settings });
}

/// Orchestrator Mode settings, live runs, plan approval and conflict controls.
///
/// Single Agent (Orchestrator Mode off) shows only the master switch: no
/// pipeline picker, toggles or role pickers are rendered, matching the
/// clean single-agent composer. Run history stays visible when runs exist
/// so an approval is never stranded by toggling the mode off.
#[component]
pub fn SectionSheet(app: Signal<AppModel>, mut overlay: Signal<Overlay>) -> Element {
    let settings = app.read().sectioned_settings.clone();
    let enabled = settings.enabled;
    let for_enabled = settings.clone();
    let runs = app.read().sectioned_runs.clone();
    let show_runs = enabled || !runs.is_empty();
    rsx! {
        Sheet {
            title: "Orchestrator Mode".to_owned(),
            on_close: move |_| overlay.set(Overlay::None),
            div { class: "menu-group",
                div { class: "menu-group-title", "Orchestrator Mode" }
                ToggleRow {
                    label: "Orchestrator Mode".to_owned(),
                    on: enabled,
                    onclick: move |_| {
                        let mut next = for_enabled.clone();
                        next.enabled = !next.enabled;
                        save(next);
                    },
                }
                if enabled {
                    p { class: "menu-note",
                        "Pipelines run in the active project. The composer pill mirrors this \
                         switch."
                    }
                    OrchestratorControls { app, settings }
                } else {
                    p { class: "menu-note",
                        "Single Agent: chats run directly with the selected model, with no \
                         pipeline stages. Turn Orchestrator Mode on to configure pipelines."
                    }
                }
            }
            if show_runs {
                RunsGroup { runs }
            }
        }
    }
}

/// Recent orchestrator runs with approval and conflict controls.
#[component]
fn RunsGroup(runs: Vec<mesa_proto::SectionedRunSummary>) -> Element {
    rsx! {
        div { class: "menu-group",
            div { class: "menu-group-title", "Runs" }
            if runs.is_empty() {
                p { class: "menu-note", "No orchestrator runs yet." }
            }
            for run in runs {
                RunCard { run }
            }
        }
    }
}

/// Pipeline picker, run toggles, steppers and role routing (enabled only).
#[component]
fn OrchestratorControls(app: Signal<AppModel>, settings: SectionedSettings) -> Element {
    let pipeline = settings.pipeline;
    let auto_run = settings.auto_run;
    let auto_fix = settings.auto_fix;
    let max_fix_cycles = settings.max_fix_cycles;
    let read_only = settings.read_only;
    let concurrency = settings.parallel_concurrency;
    let role_routing = settings.role_routing;
    let for_auto_run = settings.clone();
    let for_auto_fix = settings.clone();
    let for_fix_decrease = settings.clone();
    let for_fix_increase = settings.clone();
    let for_read_only = settings.clone();
    let for_conc_decrease = settings.clone();
    let for_conc_increase = settings.clone();
    let for_routing = settings.clone();
    rsx! {
        span { class: "menu-note", "Pipeline" }
        div { class: "pill-row",
            for pipe in OrchestratorPipeline::ALL {
                {pipeline_pill(settings.clone(), pipe, pipe == pipeline)}
            }
        }
        ToggleRow {
            label: "Auto-run".to_owned(),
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
            label: "Auto-fix".to_owned(),
            on: auto_fix,
            onclick: move |_| {
                let mut next = for_auto_fix.clone();
                next.auto_fix = !next.auto_fix;
                save(next);
            },
        }
        p { class: "menu-note",
            "Blocking review findings loop back to the executor or fixer until review \
             passes or the cycle cap is hit."
        }
        StepperRow {
            label: "Max review/fix cycles".to_owned(),
            value: max_fix_cycles,
            decrease_disabled: !auto_fix || max_fix_cycles <= 1,
            increase_disabled: !auto_fix || max_fix_cycles >= 5,
            on_decrease: move |_| {
                let mut next = for_fix_decrease.clone();
                next.max_fix_cycles = next.max_fix_cycles.saturating_sub(1).clamp(1, 5);
                save(next);
            },
            on_increase: move |_| {
                let mut next = for_fix_increase.clone();
                next.max_fix_cycles = (next.max_fix_cycles + 1).clamp(1, 5);
                save(next);
            },
        }
        ToggleRow {
            label: "Read-only".to_owned(),
            on: read_only,
            onclick: move |_| {
                let mut next = for_read_only.clone();
                next.read_only = !next.read_only;
                save(next);
            },
        }
        p { class: "menu-note",
            "Every agent runs read-only: no file writes and no worktree merges."
        }
        StepperRow {
            label: "Parallel concurrency".to_owned(),
            value: concurrency,
            decrease_disabled: concurrency <= 1,
            increase_disabled: concurrency >= 6,
            on_decrease: move |_| {
                let mut next = for_conc_decrease.clone();
                next.parallel_concurrency =
                    next.parallel_concurrency.saturating_sub(1).clamp(1, 6);
                save(next);
            },
            on_increase: move |_| {
                let mut next = for_conc_increase.clone();
                next.parallel_concurrency = (next.parallel_concurrency + 1).clamp(1, 6);
                save(next);
            },
        }
        p { class: "menu-note",
            "Parallel worktrees in flight at once (Parallel Blind Worktrees pipeline)."
        }
        ToggleRow {
            label: "Role routing & quota fallback".to_owned(),
            on: role_routing,
            onclick: move |_| {
                let mut next = for_routing.clone();
                next.role_routing = !next.role_routing;
                save(next);
            },
        }
        if role_routing {
            RoutingPickers { app, settings }
        }
    }
}

/// Display label for one pipeline. The parallel-worktree variant keeps its
/// internal name in storage, so its picker label spells out the mechanism.
fn pipeline_label(pipeline: OrchestratorPipeline) -> &'static str {
    match pipeline {
        OrchestratorPipeline::ExecutorReview => "Executor + Review",
        OrchestratorPipeline::PlannerExecutor => "Planner + Executor",
        OrchestratorPipeline::PlannerExecutorReviewer => "Planner + Executor + Reviewer",
        OrchestratorPipeline::Sectioned => "Parallel Blind Worktrees",
    }
}

/// One pipeline segment; tapping selects it and persists immediately.
fn pipeline_pill(base: SectionedSettings, pipe: OrchestratorPipeline, active: bool) -> Element {
    let label = pipeline_label(pipe);
    let key = pipe.as_str();
    rsx! {
        button {
            key: "{key}",
            class: if active { "level-pill on" } else { "level-pill" },
            r#type: "button",
            onclick: move |_| {
                let mut next = base.clone();
                next.pipeline = pipe;
                save(next);
            },
            "{label}"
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

/// Label plus −/value/+ stepper for one bounded numeric setting.
#[component]
fn StepperRow(
    label: String,
    value: u32,
    decrease_disabled: bool,
    increase_disabled: bool,
    on_decrease: EventHandler<()>,
    on_increase: EventHandler<()>,
) -> Element {
    rsx! {
        div { class: "row",
            span { class: "menu-note", "{label}" }
            button {
                class: "btn ghost",
                r#type: "button",
                disabled: decrease_disabled,
                onclick: move |_| on_decrease.call(()),
                "−"
            }
            span { "{value}" }
            button {
                class: "btn ghost",
                r#type: "button",
                disabled: increase_disabled,
                onclick: move |_| on_increase.call(()),
                "+"
            }
        }
    }
}

/// One labelled native model picker writing back into the settings.
///
/// A stored value with no matching option (a retired model, say) is appended
/// verbatim so the picker shows what is configured instead of silently
/// falling back to the first row.
#[component]
fn ModelPicker(
    label: String,
    value: String,
    options: Vec<(String, String)>,
    onchange: EventHandler<String>,
) -> Element {
    let mut options = options;
    if !value.is_empty() && !options.iter().any(|(slug, _)| slug == &value) {
        options.push((value.clone(), value.clone()));
    }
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

/// Stored picker slug as a canonical role slot: blank means Default.
fn role_slot(slug: String) -> Option<String> {
    let slug = slug.trim().to_owned();
    if slug.is_empty() {
        None
    } else {
        Some(slug)
    }
}

/// Planner / executor / reviewer / fixer / quota-fallback pickers.
///
/// Options come from [`AppModel::role_model_options`] — the header picker
/// list encoded as `provider::model` — and writes target the canonical role
/// fields only. Values are resolved through
/// [`AppModel::resolve_role_value`] so bare legacy slugs display on the
/// option the runtime would route them to.
#[component]
fn RoutingPickers(app: Signal<AppModel>, settings: SectionedSettings) -> Element {
    let (options, planner, executor, reviewer, fixer, fallback) = {
        let snapshot = app.read();
        let options = snapshot.role_model_options();
        let resolve = |slot: &Option<String>| {
            snapshot.resolve_role_value(slot.as_deref().unwrap_or_default())
        };
        (
            options,
            resolve(&settings.planner),
            resolve(&settings.executor),
            resolve(&settings.reviewer),
            resolve(&settings.fixer),
            resolve(&settings.quota_fallback),
        )
    };
    let for_planner = settings.clone();
    let for_executor = settings.clone();
    let for_reviewer = settings.clone();
    let for_fixer = settings.clone();
    let for_fallback = settings.clone();
    rsx! {
        ModelPicker {
            label: "Planner".to_owned(),
            value: planner,
            options: options.clone(),
            onchange: move |slug| {
                let mut next = for_planner.clone();
                next.planner = role_slot(slug);
                next.planner_model = next.planner.clone().unwrap_or_default();
                save(next);
            },
        }
        ModelPicker {
            label: "Executor / Parallel Executors".to_owned(),
            value: executor,
            options: options.clone(),
            onchange: move |slug| {
                let mut next = for_executor.clone();
                next.executor = role_slot(slug);
                next.executor_model = next.executor.clone().unwrap_or_default();
                save(next);
            },
        }
        ModelPicker {
            label: "Reviewer".to_owned(),
            value: reviewer,
            options: options.clone(),
            onchange: move |slug| {
                let mut next = for_reviewer.clone();
                next.reviewer = role_slot(slug);
                next.reviewer_model = next.reviewer.clone().unwrap_or_default();
                save(next);
            },
        }
        ModelPicker {
            label: "Fixer (Auto-fix / Conflict)".to_owned(),
            value: fixer,
            options: options.clone(),
            onchange: move |slug| {
                let mut next = for_fixer.clone();
                next.fixer = role_slot(slug);
                save(next);
            },
        }
        ModelPicker {
            label: "Quota Fallback".to_owned(),
            value: fallback,
            options,
            onchange: move |slug| {
                let mut next = for_fallback.clone();
                next.quota_fallback = role_slot(slug);
                next.fallback_model = next.quota_fallback.clone().unwrap_or_default();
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
    let cancellable = matches!(
        run.status,
        SectionedRunStatus::Running | SectionedRunStatus::AwaitingApproval
    );
    let run_id = run.id.clone();
    let cancel_id = run.id.clone();
    rsx! {
        div { class: "section-run",
            div { class: "row",
                span { class: "status-badge", "{run.status.as_str()}" }
                span { class: "menu-note",
                    "{done}/{run.sections.len()} steps"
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
            if cancellable {
                button {
                    class: "btn danger",
                    r#type: "button",
                    onclick: move |_| bridge::send_body(ClientBody::CancelSectionedRun {
                        run_id: cancel_id.clone(),
                    }),
                    "Cancel run"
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
    let ai_id = section.id.clone();
    let discard_id = section.id.clone();
    let run_for_edit = run_id.clone();
    let run_for_drop = run_id.clone();
    let run_for_retry = run_id.clone();
    let run_for_ai = run_id.clone();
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
                    class: "btn primary",
                    r#type: "button",
                    onclick: move |_| bridge::send_body(ClientBody::ResolveSectionConflict {
                        run_id: run_for_ai.clone(),
                        section_id: ai_id.clone(),
                        strategy: "ai".to_owned(),
                    }),
                    "Resolve with AI"
                }
                button {
                    class: "btn danger",
                    r#type: "button",
                    onclick: move |_| bridge::send_body(ClientBody::ResolveSectionConflict {
                        run_id: run_for_discard.clone(),
                        section_id: discard_id.clone(),
                        strategy: "drop".to_owned(),
                    }),
                    "Drop step"
                }
            }
            if !section.error.is_empty() && !conflict {
                span { class: "menu-note", "{section.error}" }
            }
        }
    }
}

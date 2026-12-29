//! Orchestrator body: pipeline, per-role models and run behaviour.
//!
//! Every control reads and writes the one persisted [`SectionedSettings`]
//! on the app model, so this body and the composer pill can never
//! disagree. Writes go through the canonical fields; `save` normalizes,
//! which syncs the legacy mirror strings.

use dioxus::prelude::*;
use mesa_proto::{
    thinking_level_label, thinking_level_pill, ClientBody, OrchestratorPipeline, SectionedSettings,
    THINKING_LEVELS,
};

use super::pages::effort_label;
use super::{Page, Role};
use crate::bridge;
use crate::model::AppModel;
use crate::ui::kit::parts::{
    FieldLabel, Group, GroupNote, Row, RowEnd, Segmented, StepRow, SwitchRow,
};

/// Apply one change to the local settings copy and persist the result.
///
/// The change always starts from the latest local value (not from the
/// settings captured when the row last rendered), so two quick taps — a
/// double `+` on Fix cycles, or two toggles — accumulate instead of the
/// second overwriting the first with stale data.
pub(super) fn update(mut app: Signal<AppModel>, change: impl FnOnce(&mut SectionedSettings)) {
    let next = {
        let mut state = app.write();
        let mut next = state.sectioned_settings.clone();
        change(&mut next);
        let next = next.normalized();
        state.sectioned_settings = next.clone();
        next
    };
    bridge::send_body(ClientBody::SetSectionedSettings { settings: next });
}

/// Display label for one pipeline (kept for backward-compatible sub-pages).
pub(super) fn pipeline_label(pipeline: OrchestratorPipeline) -> &'static str {
    match pipeline {
        OrchestratorPipeline::ExecutorReview => "Executor + Review",
        OrchestratorPipeline::PlannerExecutor => "Planner + Executor",
        OrchestratorPipeline::PlannerExecutorReviewer => "Planner + Executor + Reviewer",
        OrchestratorPipeline::Sectioned => "Parallel Blind Worktrees",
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

fn slot_of(settings: &SectionedSettings, role: Role) -> Option<&str> {
    match role {
        Role::Planner => settings.planner.as_deref(),
        Role::Executor => settings.executor.as_deref(),
        Role::Reviewer => settings.reviewer.as_deref(),
        Role::Fixer => settings.fixer.as_deref(),
        Role::Fallback => settings.quota_fallback.as_deref(),
    }
}

/// Write one role's model; an empty value means "same as chat".
pub(super) fn set_slot(settings: &mut SectionedSettings, role: Role, value: String) {
    let slot = role_slot(value);
    match role {
        Role::Planner => settings.planner = slot,
        Role::Executor => settings.executor = slot,
        Role::Reviewer => settings.reviewer = slot,
        Role::Fixer => settings.fixer = slot,
        Role::Fallback => settings.quota_fallback = slot,
    }
}

/// The picker value a role currently resolves to (empty = same as chat).
pub(super) fn slot_value(app: &AppModel, settings: &SectionedSettings, role: Role) -> String {
    app.resolve_role_value(slot_of(settings, role).unwrap_or_default())
}

/// Every model a role can route to; the first entry is "Same as chat".
pub(super) fn role_options(app: &AppModel) -> Vec<(String, String)> {
    let mut options = app.role_model_options();
    if let Some(first) = options.first_mut() {
        first.1 = "Same as chat".to_owned();
    }
    options
}

/// Split a trailing effort level (`· Low` … `· Ultra`) off a role option label so
/// the model name stays full-width and the effort badge is never clipped on the
/// right edge.
pub(super) fn split_role_display(label: &str) -> (String, String) {
    for level in THINKING_LEVELS {
        let head = label.strip_suffix(thinking_level_label(level));
        if let Some(head) = head.and_then(|head| head.strip_suffix(" · ")) {
            return (head.to_owned(), thinking_level_pill(level).to_owned());
        }
    }
    (label.to_owned(), String::new())
}

/// Split `"Provider · Model · Level"` into `(model, provider, effort_badge)`.
pub(super) fn split_role_option(label: &str) -> (String, String, String) {
    let (head, effort) = split_role_display(label);
    match head.split_once(" · ") {
        Some((provider, model)) => (model.to_owned(), provider.to_owned(), effort),
        None => (head, String::new(), effort),
    }
}

/// The chat model name and its effort badge, with any effort suffix of the
/// label split off so it is shown once (as the badge), never twice.
pub(super) fn chat_model_parts(app: &AppModel) -> (String, String) {
    if app.selection.model_id.trim().is_empty() {
        return (String::new(), effort_label(app).unwrap_or_default());
    }
    let (name, badge) = split_role_display(&app.selection_label());
    let effort = if badge.is_empty() {
        effort_label(app).unwrap_or_default()
    } else {
        badge
    };
    (name, effort)
}

/// `(sub, effort_badge)` shown on one Orchestrator role row.
#[allow(dead_code)]
fn role_display(app: &AppModel, settings: &SectionedSettings, role: Role) -> (String, String) {
    let value = slot_value(app, settings, role);
    if value.is_empty() {
        let (name, effort) = chat_model_parts(app);
        let sub = if name.is_empty() {
            "Same as chat".to_owned()
        } else {
            format!("Same as chat · {name}")
        };
        return (sub, effort);
    }
    let label = role_options(app)
        .into_iter()
        .find(|(candidate, _)| *candidate == value)
        .map_or(value, |(_, label)| label);
    split_role_display(&label)
}

#[allow(dead_code)]
fn uses_planner(pipeline: OrchestratorPipeline) -> bool {
    pipeline != OrchestratorPipeline::ExecutorReview
}

#[allow(dead_code)]
fn uses_reviewer(pipeline: OrchestratorPipeline) -> bool {
    pipeline != OrchestratorPipeline::PlannerExecutor
}

/// The roles the chosen pipeline and settings actually use.
#[allow(dead_code)]
fn active_roles(settings: &SectionedSettings) -> Vec<Role> {
    let mut roles = Vec::new();
    if uses_planner(settings.pipeline) {
        roles.push(Role::Planner);
    }
    roles.push(Role::Executor);
    if uses_reviewer(settings.pipeline) {
        roles.push(Role::Reviewer);
    }
    if settings.auto_fix {
        roles.push(Role::Fixer);
    }
    roles.push(Role::Fallback);
    roles
}

const APPROVAL_MODES: [&str; 3] = ["per_model", "always", "auto"];
const APPROVAL_LABELS: [&str; 3] = ["Per model", "Always ask", "Auto"];

fn approval_index(mode: &str) -> usize {
    APPROVAL_MODES
        .iter()
        .position(|candidate| *candidate == mode)
        .unwrap_or(0)
}

#[component]
pub fn OrchestratorBody(app: Signal<AppModel>, mut page: Signal<Page>) -> Element {
    let settings = app.read().sectioned_settings.clone();
    let notice = app
        .read()
        .notice
        .clone()
        .filter(|note| note.scope == "sections");
    let (lead_name, lead_effort) = chat_model_parts(&app.read());
    let active_provider = app.read().selection.provider_id.clone();
    let lead_sub = if lead_name.is_empty() {
        "Choose a model".to_owned()
    } else {
        lead_name
    };
    let approval_selected = approval_index(&settings.approval_mode);
    let approval_note = match settings.approval_mode.as_str() {
        "always" => "Asks before every delegated batch.",
        "auto" => "Delegates immediately without asking (respects your prompt).",
        _ => "Asks once per model per chat (Allow for this chat / Allow once / Deny).",
    };
    rsx! {
        div { class: "kit-page",
            if let Some(note) = notice {
                p { class: if note.ok { "kit-note" } else { "kit-note warn" }, "{note.text}" }
            }
            FieldLabel { text: "Coordinator (V3)".to_owned() }
            Group {
                Row {
                    label: "Lead model".to_owned(),
                    sub: lead_sub.clone(),
                    end: RowEnd::Chevron,
                    on_tap: move |_| page.set(Page::LeadModel),
                }
                if !lead_effort.is_empty() && !active_provider.is_empty() {
                    Row {
                        label: "Effort".to_owned(),
                        sub: lead_sub,
                        value: lead_effort,
                        end: RowEnd::Chevron,
                        on_tap: move |_| page.set(Page::Effort),
                    }
                }
            }
            GroupNote {
                text: "Chat normally. Tell the Coordinator whenever you want other models to help — e.g. parallel DeepSeek research on OpenCode Go, Planner→Executor→Reviewer→Fixer roles, or Table mode with a referee."
                    .to_owned(),
            }
            FieldLabel { text: "Delegation approval".to_owned() }
            div { class: "kit-pad",
                Segmented {
                    options: APPROVAL_LABELS.iter().map(|s| (*s).to_owned()).collect(),
                    selected: approval_selected,
                    label: "Delegation approval".to_owned(),
                    on_select: move |index: usize| {
                        if let Some(mode) = APPROVAL_MODES.get(index) {
                            let mode = (*mode).to_owned();
                            update(app, |next| next.approval_mode = mode);
                        }
                    },
                }
            }
            GroupNote { text: approval_note.to_owned() }
            FieldLabel { text: "Behaviour".to_owned() }
            Group {
                {parallel_row(app, &settings)}
                SwitchRow {
                    label: "Research mode".to_owned(),
                    sub: "Allow Reddit, X & YouTube MCPs for Coordinator & research workers"
                        .to_owned(),
                    on: settings.research_mode,
                    on_toggle: move |_| {
                        update(app, |next| next.research_mode = !next.research_mode);
                    },
                }
                SwitchRow {
                    label: "Read-only delegates".to_owned(),
                    sub: "Workers can only research — no worktree edits or merges".to_owned(),
                    on: settings.read_only,
                    on_toggle: move |_| update(app, |next| next.read_only = !next.read_only),
                }
            }
            GroupNote {
                text: "Approved edit workers run in isolated git worktrees and merge automatically after the Coordinator reviews the diff."
                    .to_owned(),
            }
        }
    }
}

fn parallel_row(app: Signal<AppModel>, settings: &SectionedSettings) -> Element {
    let value = settings.parallel_concurrency;
    rsx! {
        StepRow {
            label: "Max parallel workers".to_owned(),
            sub: "Of delegated tasks, 4 work at once (2 with CLI tools). More wait their turn".to_owned(),
            value,
            can_decrease: value > 1,
            can_increase: value < 6,
            on_decrease: move |_| update(app, |next| {
                next.parallel_concurrency = next.parallel_concurrency.saturating_sub(1).clamp(1, 6);
            }),
            on_increase: move |_| update(app, |next| {
                next.parallel_concurrency = (next.parallel_concurrency + 1).clamp(1, 6);
            }),
        }
    }
}

#[cfg(test)]
mod tests {
    use mesa_proto::{OrchestratorPipeline, SectionedSettings};

    use super::{active_roles, role_slot, set_slot, split_role_display, split_role_option, Role};

    #[test]
    fn roles_follow_the_pipeline() {
        let mut settings = SectionedSettings {
            pipeline: OrchestratorPipeline::ExecutorReview,
            ..SectionedSettings::default()
        };
        settings.auto_fix = false;
        assert_eq!(
            active_roles(&settings),
            [Role::Executor, Role::Reviewer, Role::Fallback]
        );
        settings.pipeline = OrchestratorPipeline::PlannerExecutor;
        settings.auto_fix = true;
        assert_eq!(
            active_roles(&settings),
            [Role::Planner, Role::Executor, Role::Fixer, Role::Fallback]
        );
    }

    #[test]
    fn blank_role_value_clears_the_slot() {
        assert_eq!(role_slot("  ".to_owned()), None);
        let mut settings = SectionedSettings::default();
        set_slot(&mut settings, Role::Planner, "anthropic::opus".to_owned());
        assert_eq!(settings.planner.as_deref(), Some("anthropic::opus"));
        set_slot(&mut settings, Role::Planner, String::new());
        assert_eq!(settings.planner, None);
    }

    #[test]
    fn role_display_splits_provider_model_and_effort_badge() {
        assert_eq!(
            split_role_display("Antigravity CLI (agy) · Gemini 4 Neon · Medium"),
            ("Antigravity CLI (agy) · Gemini 4 Neon".into(), "Med".into())
        );
        assert_eq!(
            split_role_display("Antigravity CLI (agy) · Gemini 4 Neon · XHigh"),
            (
                "Antigravity CLI (agy) · Gemini 4 Neon".into(),
                "XHigh".into()
            )
        );
        assert_eq!(
            split_role_display("ChatGPT (Codex) · GPT-6-Sol · Ultra"),
            ("ChatGPT (Codex) · GPT-6-Sol".into(), "Ultra".into())
        );
        assert_eq!(
            split_role_display("OpenCode Go · muse-ember-1.1-free"),
            ("OpenCode Go · muse-ember-1.1-free".into(), String::new())
        );
        assert_eq!(
            split_role_option("Antigravity CLI (agy) · Gemini 4 Neon · High"),
            (
                "Gemini 4 Neon".into(),
                "Antigravity CLI (agy)".into(),
                "High".into()
            )
        );
        assert_eq!(
            split_role_option("Same as chat"),
            ("Same as chat".into(), String::new(), String::new())
        );
    }
}

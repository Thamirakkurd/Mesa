//! Actor wiring for parallel sectioned turns with isolated Git worktrees.

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;

use mesa_core::{new_id, now_ms};
use mesa_proto::{
    ClientBody, DaemonBody, HarnessId, MessageRole, MessageStatus, OrchestratorPipeline,
    ProjectSummary, ReviewOutcome, SectionStatus, SectionSummary, SectionedRunStatus,
    SectionedRunSummary, ThinkingLevel,
};

use super::harness_gen_ops::selected_harness_model;
use super::Session;
use crate::conv_writer::ConvCmd;
use crate::generation::{
    collect_workspace_context, render_workspace_block, run_generation, GenEvent, GenEventKind,
    GenerationJob,
};
use crate::git::checkpoint::GitContext;
use crate::harness::{run as run_harness, HarnessRun};
use crate::provider::{ChatTurn, GenerationRequest, ToolSet, ToolWorkspace};
use crate::sectioned::{self, autofix, pipeline, worktree, worktree::MergeOutcome};

mod execute;
mod failover;
mod fix_cycle;
mod merge;
mod plan;
mod review;
#[cfg(test)]
mod review_flow_tests;

/// One section plus the isolated worktree it runs in.
#[derive(Clone)]
pub(super) struct SectionJob {
    pub(super) row: SectionSummary,
    pub(super) prompt: String,
    pub(super) worktree_dir: PathBuf,
    /// Row ids that must complete before this job may spawn (Planner
    /// `depends_on`, translated to section row ids).
    pub(super) depends_on: Vec<String>,
    /// Planner-supplied verification command replacing the generic hint.
    pub(super) verify_cmd: Option<String>,
    /// Plan/Review-style stages only inspect: they run with plan
    /// permission / read-only tools even inside the Sectioned pipeline
    /// (the Planner stage and post-merge Review rows).
    pub(super) inspect_only: bool,
}

/// Immutable spawn inputs shared by every section in one run.
#[derive(Clone)]
pub(super) struct SectionContext {
    /// Executor provider id (harness slug or API provider id).
    pub(super) provider_id: String,
    pub(super) model: String,
    pub(super) read_only: bool,
    pub(super) launcher: crate::shell::ShellLauncher,
    pub(super) session_id: String,
    pub(super) git: GitContext,
    /// Pipeline selected when the run started (snapshot of the setting).
    pub(super) pipeline: OrchestratorPipeline,
    pub(super) auto_run: bool,
    /// Fix stages appended by the auto-fix loop so far.
    pub(super) fix_cycle: u32,
    /// Effective auto-fix cap (`0` = off), snapshotted at run start.
    pub(super) max_fix_cycles: u32,
    /// Latest reviewer issues, handed to the Fix stage only.
    pub(super) pending_issues: Vec<autofix::ReviewIssue>,
    /// Diff lines captured for the reviewer, handed to the Fix stage.
    pub(super) pending_hunks: Vec<String>,
    /// Settings snapshot from run start; waves and later stages must not
    /// observe edits the user makes to the live settings mid-run.
    pub(super) settings: mesa_proto::SectionedSettings,
    /// Deterministic bullet split kept for the Planner-stage fallback.
    pub(super) fallback_specs: Vec<sectioned::SectionSpec>,
    /// Client-requested section cap, handed to the Planner stage.
    pub(super) section_count: u32,
    /// The merged sections are being reviewed (or auto-fixed) post-merge;
    /// set once when the first post-merge Review row is appended.
    pub(super) post_merge_review_started: bool,
    /// What the user has said since the run began. Every worker that starts later gets it.
    pub(super) added: Vec<String>,
}

/// Completion facts of one finished stage generation, gathered from the
/// live turn before it is dropped.
pub(in crate::session) struct SectionFinish {
    /// The agent's own answer text. Never the display fallback passed
    /// alongside it: a Reviewer's routing reads only this.
    pub(in crate::session) raw: String,
    /// Completed tool calls (diagnostics and tools-only detection).
    pub(in crate::session) tools_used: usize,
    /// Attempt that produced this completion (`0` = first, `1` = retry).
    pub(in crate::session) attempt: u32,
    /// The generation's cancellation token had fired.
    pub(in crate::session) cancelled: bool,
    /// Route (harness slug or API provider id), for diagnostics.
    pub(in crate::session) provider_id: String,
    /// Model id, for diagnostics.
    pub(in crate::session) model_id: String,
}

/// What a finished stage means for the review state machine.
pub(super) enum ReviewStep {
    /// Not a Reviewer stage (or it did not complete): the ordinary path.
    NotReview,
    /// The answer was unusable and the single fresh retry was launched;
    /// the row stays running and nothing else may advance.
    Retrying,
    /// The review is decided (possibly incomplete) and may route onward.
    Settled(ReviewOutcome),
}

/// One planned section awaiting its worktree (approval gate / wave queue).
#[derive(Clone)]
pub(super) struct PendingSection {
    pub(super) row: SectionSummary,
    pub(super) spec: sectioned::SectionSpec,
    /// Row ids that must complete before this section may spawn.
    pub(super) depends_on: Vec<String>,
    /// Planner-supplied verification command replacing the generic hint.
    pub(super) verify_cmd: Option<String>,
}

/// Validated inputs for one orchestrator run, built before dispatch so
/// `start_run` only routes between the sequential and parallel pipelines.
struct RunPrep {
    run_id: String,
    settings: mesa_proto::SectionedSettings,
    exec_ref: pipeline::ModelRef,
    /// Active chat ref: the fallback basis for role resolution.
    active_ref: pipeline::ModelRef,
    section_count: u32,
    context: SectionContext,
    git: GitContext,
    repo_dir: PathBuf,
    specs: Vec<sectioned::SectionSpec>,
}

/// Environment checks every orchestrator run must pass before planning.
struct RunPreflight {
    launcher: crate::shell::ShellLauncher,
    specs: Vec<sectioned::SectionSpec>,
    git: GitContext,
    repo_dir: PathBuf,
    /// No project is active: the run uses a hidden scratch repository and
    /// is forced read-only, so it can answer without touching any files.
    text_only: bool,
}

/// Build the persisted run row plus its pending plan queue, in spec order.
fn plan_sections(
    run_id: &str,
    session_id: &str,
    prompt: &str,
    provider_id: &str,
    model: &str,
    specs: Vec<sectioned::SectionSpec>,
    status: SectionedRunStatus,
) -> (SectionedRunSummary, VecDeque<PendingSection>) {
    let (sections, pending) = sections_and_pending(run_id, session_id, provider_id, model, specs);
    let run = SectionedRunSummary {
        id: run_id.to_owned(),
        session_id: session_id.to_owned(),
        prompt: prompt.to_owned(),
        status,
        sections,
        merged_output: String::new(),
        created_at_ms: now_ms(),
    };
    (run, pending)
}

/// Section rows plus pending queue for deterministic specs (no
/// dependencies, generic verification hint).
fn sections_and_pending(
    run_id: &str,
    session_id: &str,
    provider_id: &str,
    model: &str,
    specs: Vec<sectioned::SectionSpec>,
) -> (Vec<SectionSummary>, VecDeque<PendingSection>) {
    let mut sections = Vec::new();
    let mut pending: VecDeque<PendingSection> = VecDeque::new();
    for spec in specs {
        let row = section_row(run_id, session_id, &spec.title, provider_id, model);
        sections.push(row.clone());
        pending.push_back(PendingSection {
            row,
            spec,
            depends_on: Vec::new(),
            verify_cmd: None,
        });
    }
    (sections, pending)
}

/// Section rows plus pending queue for a parsed Planner plan: planner
/// ids are translated to row ids in `depends_on`, scope files join the
/// section prompt, and `verify_cmd` rides along to spawn time.
fn planned_sections_and_pending(
    run_id: &str,
    session_id: &str,
    provider_id: &str,
    model: &str,
    planned: &[sectioned::PlannedSection],
) -> (Vec<SectionSummary>, VecDeque<PendingSection>) {
    // Strip `depends_on` ids the plan never defined (and self-references):
    // a dangling id would keep its section out of every dependency wave.
    let known: HashSet<&str> = planned.iter().map(|section| section.id.as_str()).collect();
    let sanitized: Vec<sectioned::PlannedSection> = planned
        .iter()
        .map(|section| {
            let mut section = section.clone();
            section
                .depends_on
                .retain(|dep| dep != &section.id && known.contains(dep.as_str()));
            section
        })
        .collect();
    let planned = sanitized.as_slice();
    // Order rows by dependency wave so merges also apply prerequisites
    // first; within a wave the planner's listing order is preserved.
    let wave_order: Vec<String> = sectioned::dependency_waves(planned)
        .into_iter()
        .flatten()
        .collect();
    let ordered: Vec<&sectioned::PlannedSection> = wave_order
        .iter()
        .filter_map(|id| planned.iter().find(|section| &section.id == id))
        .collect();
    let has_cycle = ordered.len() != planned.len();
    let ordered = if !has_cycle {
        ordered
    } else {
        planned.iter().collect()
    };
    let mut sections = Vec::new();
    let mut rows_by_planner: HashMap<String, SectionSummary> = HashMap::new();
    for planned_section in &ordered {
        let row = section_row(
            run_id,
            session_id,
            &planned_section.title,
            provider_id,
            model,
        );
        rows_by_planner.insert(planned_section.id.clone(), row.clone());
        sections.push(row);
    }
    let mut pending: VecDeque<PendingSection> = VecDeque::new();
    for planned_section in &ordered {
        let Some(row) = rows_by_planner.get(&planned_section.id).cloned() else {
            continue;
        };
        let depends_on = if has_cycle {
            // A cyclic dependency graph would deadlock every section in
            // `Running` waiting for a prerequisite that never finishes, so
            // the order falls back to the planner's listing.
            Vec::new()
        } else {
            planned_section
                .depends_on
                .iter()
                .filter_map(|dep| rows_by_planner.get(dep))
                .map(|dep_row| dep_row.id.clone())
                .collect()
        };
        let mut prompt = planned_section.standalone_prompt.clone();
        if !planned_section.scope_files.is_empty() {
            prompt.push_str(&format!(
                "\n\nScope files (stay within these unless essential): {}",
                planned_section.scope_files.join(", ")
            ));
        }
        pending.push_back(PendingSection {
            row,
            spec: sectioned::SectionSpec {
                title: planned_section.title.clone(),
                prompt,
            },
            depends_on,
            verify_cmd: planned_section.verify_cmd.clone(),
        });
    }
    (sections, pending)
}

/// One fresh pending section row for `provider_id`/`model`.
fn section_row(
    run_id: &str,
    session_id: &str,
    title: &str,
    provider_id: &str,
    model: &str,
) -> SectionSummary {
    SectionSummary {
        id: new_id("sec"),
        run_id: run_id.to_owned(),
        session_id: session_id.to_owned(),
        title: title.to_owned(),
        status: SectionStatus::Pending,
        output: String::new(),
        error: String::new(),
        provider_id: provider_id.to_owned(),
        model_id: model.to_owned(),
    }
}

/// One sequential stage row with its role-resolved model.
fn stage_row(
    run_id: &str,
    session_id: &str,
    stage: pipeline::Stage,
    settings: &mesa_proto::SectionedSettings,
    active: &pipeline::ModelRef,
) -> SectionSummary {
    let role = stage.role().unwrap_or(pipeline::Role::Executor);
    let resolved = pipeline::resolve_role(settings, role, active);
    SectionSummary {
        id: new_id("sec"),
        run_id: run_id.to_owned(),
        session_id: session_id.to_owned(),
        title: stage.label().to_owned(),
        status: SectionStatus::Pending,
        output: String::new(),
        error: String::new(),
        provider_id: resolved.provider_id,
        model_id: resolved.model,
    }
}

/// A section the user dropped (after a merge conflict or at plan approval):
/// cancelled on purpose, not a real cancel or failure.
pub(super) fn is_dropped_section(row: &SectionSummary) -> bool {
    row.status == SectionStatus::Cancelled
        && (row.error.starts_with("dropped after merge")
            || row.error.starts_with("dropped at plan approval"))
}

/// Stage of a sequential row, recovered from its title.
///
/// Only the deterministic stage titles count: `Plan`, `Review`, `Fix` and the
/// numbered `Review 1` / `Fix 2` rounds. A work section the planner happened
/// to title "Review auth" or "Fix login" is an Execute section, not a review
/// or auto-fix round.
fn stage_of_title(title: &str) -> pipeline::Stage {
    let title = title.trim();
    let (head, numbered) = match title.split_once(' ') {
        Some((head, rest)) => {
            let rest = rest.trim();
            (
                head,
                !rest.is_empty() && rest.chars().all(|ch| ch.is_ascii_digit()),
            )
        }
        None => (title, true),
    };
    if !numbered {
        return pipeline::Stage::Execute;
    }
    match head {
        "Plan" => pipeline::Stage::Plan,
        "Review" => pipeline::Stage::Review,
        "Fix" => pipeline::Stage::Fix,
        _ => pipeline::Stage::Execute,
    }
}

/// Deterministic verification hint; no model call is involved.
fn verify_hint(title: &str) -> String {
    format!("Confirm the changes for '{title}' build and pass their checks.")
}

#[cfg(test)]
mod tests {
    use super::stage_of_title;
    use crate::sectioned::pipeline::Stage;

    #[test]
    fn stage_titles_are_classified_only_when_deterministic() {
        assert_eq!(stage_of_title("Plan"), Stage::Plan);
        assert_eq!(stage_of_title("Review"), Stage::Review);
        assert_eq!(stage_of_title("Review 2"), Stage::Review);
        assert_eq!(stage_of_title("Fix 3"), Stage::Fix);
        // A work section the planner titled like a stage is still Execute.
        assert_eq!(stage_of_title("Review auth"), Stage::Execute);
        assert_eq!(stage_of_title("Fix login"), Stage::Execute);
        assert_eq!(stage_of_title("Plan the migration"), Stage::Execute);
        assert_eq!(stage_of_title("Fix 12 bugs"), Stage::Execute);
        assert_eq!(stage_of_title("Execute"), Stage::Execute);
        assert_eq!(stage_of_title(""), Stage::Execute);
    }
}

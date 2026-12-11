//! Actor wiring for parallel sectioned turns with isolated Git worktrees.

use std::collections::VecDeque;
use std::path::PathBuf;

use mesa_core::{new_id, now_ms};
use mesa_proto::{
    ClientBody, DaemonBody, HarnessId, MessageRole, MessageStatus, OrchestratorPipeline,
    SectionStatus, SectionSummary, SectionedRunStatus, SectionedRunSummary, ThinkingLevel,
};
use tokio_util::sync::CancellationToken;

use super::harness_gen_ops::selected_harness_model;
use super::Session;
use crate::conv_writer::ConvCmd;
use crate::generation::{run_generation, GenEvent, GenEventKind, GenerationJob};
use crate::git::checkpoint::GitContext;
use crate::harness::{run as run_harness, HarnessRun};
use crate::provider::{ChatTurn, GenerationRequest, ToolSet, ToolWorkspace};
use crate::sectioned::{self, autofix, pipeline, worktree, worktree::MergeOutcome};

/// One section plus the isolated worktree it runs in.
#[derive(Clone)]
pub(super) struct SectionJob {
    pub(super) row: SectionSummary,
    pub(super) prompt: String,
    pub(super) worktree_dir: PathBuf,
}

/// Immutable spawn inputs shared by every section in one run.
#[derive(Clone)]
pub(super) struct SectionContext {
    /// Executor harness when the run's Executor role resolved to a CLI;
    /// `None` when it resolved to an API provider (the API tool loop).
    pub(super) harness: Option<HarnessId>,
    /// Executor provider id (harness slug or API provider id).
    pub(super) provider_id: String,
    pub(super) model: String,
    pub(super) permission_mode: String,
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
}

/// One planned section awaiting its worktree (approval gate / wave queue).
#[derive(Clone)]
pub(super) struct PendingSection {
    pub(super) row: SectionSummary,
    pub(super) spec: sectioned::SectionSpec,
}

/// Validated inputs for one orchestrator run, built before dispatch so
/// `start_run` only routes between the sequential and parallel pipelines.
struct RunPrep {
    run_id: String,
    settings: mesa_proto::SectionedSettings,
    exec_ref: pipeline::ModelRef,
    context: SectionContext,
    git: GitContext,
    repo_dir: PathBuf,
    specs: Vec<sectioned::SectionSpec>,
}

impl Session {
    /// Dispatch sectioned-run control bodies.
    pub(super) async fn on_section_command(&mut self, body: ClientBody) {
        match body {
            ClientBody::StartSectionedTurn {
                session_id,
                prompt,
                provider_id,
                model_id,
                section_count,
            } => {
                self.start_run(&session_id, &prompt, &provider_id, &model_id, section_count)
                    .await;
            }
            ClientBody::CancelSectionedRun { run_id } => self.cancel_run(&run_id).await,
            ClientBody::SetSectionedSettings { settings } => {
                let settings = settings.normalized();
                self.sectioned_settings = settings.clone();
                self.conv(ConvCmd::SetSectionedSettings(settings));
                self.send_app_snapshot().await;
            }
            ClientBody::ApproveSectionedRun { run_id } => {
                self.approve_sectioned_run(&run_id).await;
            }
            ClientBody::EditSectionPlan {
                run_id,
                section_id,
                title,
            } => self.edit_section_plan(&run_id, &section_id, &title).await,
            ClientBody::DropSectionPlan { run_id, section_id } => {
                self.drop_section_plan(&run_id, &section_id).await
            }
            ClientBody::ResolveSectionConflict {
                run_id,
                section_id,
                strategy,
            } => {
                self.resolve_section_conflict(&run_id, &section_id, &strategy)
                    .await
            }
            _ => {}
        }
    }

    /// Plan, persist and spawn every section of one turn in its own worktree.
    pub(super) async fn start_run(
        &mut self,
        session_id: &str,
        prompt: &str,
        provider_id: &str,
        model_id: &str,
        section_count: u32,
    ) {
        if session_id.trim().is_empty() {
            self.emit_notice("sections", false, "Select a chat session first")
                .await;
            return;
        }
        if self.gens.values().any(|gen| gen.session_id == session_id) {
            self.emit_notice("sections", false, "Session is busy; wait for its turn")
                .await;
            return;
        }
        if !self.sectioned_settings.enabled {
            self.emit_notice(
                "sections",
                false,
                "Sections is off — enable it in Sectioned Mode or the composer pill",
            )
            .await;
            return;
        }
        let launcher = self.shared.launcher();
        let project = self.active_project_dir().await;
        let (Some(launcher), Some(project)) = (launcher, project) else {
            self.emit_notice("sections", false, "Shell launcher or project unavailable")
                .await;
            return;
        };
        let specs = sectioned::split_sections(prompt, section_count);
        if specs.is_empty() {
            self.emit_notice("sections", false, "Nothing to split into sections")
                .await;
            return;
        }
        let settings = self.sectioned_settings.clone();
        let git = GitContext::new(launcher.clone(), self.shared.workspace_root());
        let repo_dir = git.workspace().join(&project);
        if !repo_dir.join(".git").is_dir() {
            self.emit_notice("sections", false, "Active project is not a Git repo")
                .await;
            return;
        }
        let run_id = new_id("run");
        // Read-only runs never merge, so no pre-merge checkpoint either.
        if !settings.read_only && !self.save_merge_ref(&git, &repo_dir, &run_id).await {
            return;
        }
        let active = pipeline::ModelRef::new(provider_id, &selected_harness_model(model_id, ""));
        let exec_ref = pipeline::resolve_role(&settings, pipeline::Role::Executor, &active);
        // Every role may execute on a CLI harness or on any configured
        // API provider (including local-gguf): `spawn_section` dispatches
        // on each row's resolved ref, so no harness is required here.
        let harness = exec_ref.harness();
        let context =
            self.section_context(&settings, &exec_ref, harness, launcher, session_id, &git);
        if settings.pipeline != OrchestratorPipeline::Sectioned {
            self.start_sequential_run(
                &run_id, session_id, prompt, &active, &settings, context, git, repo_dir,
            )
            .await;
            return;
        }
        let prep = RunPrep {
            run_id,
            settings,
            exec_ref,
            context,
            git,
            repo_dir,
            specs,
        };
        self.start_parallel_run(prep, session_id, prompt).await;
    }

    /// Persist and spawn the parallel-blind-worktree (Sectioned) pipeline.
    async fn start_parallel_run(&mut self, prep: RunPrep, session_id: &str, prompt: &str) {
        let RunPrep {
            run_id,
            settings,
            exec_ref,
            context,
            git,
            repo_dir,
            specs,
        } = prep;
        let status = if pipeline::pauses_for_approval(settings.pipeline, settings.auto_run) {
            SectionedRunStatus::AwaitingApproval
        } else {
            SectionedRunStatus::Running
        };
        let (run, pending) = plan_sections(
            &run_id,
            session_id,
            prompt,
            &exec_ref.provider_id,
            &exec_ref.model,
            specs,
            status,
        );
        self.conv(ConvCmd::UpsertSectionedRun { run: run.clone() });
        for section in &run.sections {
            self.conv(ConvCmd::UpsertSection {
                section: section.clone(),
            });
        }
        self.emit_run(&run).await;
        self.section_runs.insert(run_id.clone(), run);
        self.section_git.insert(run_id.clone(), (git, repo_dir));
        self.section_contexts.insert(run_id.clone(), context);
        self.section_pending.insert(run_id.clone(), pending);
        if settings.auto_run {
            self.begin_run_worktrees(&run_id).await;
        } else {
            self.emit_notice(
                "sections",
                true,
                "Plan approval needed — review sections, then Approve & Run",
            )
            .await;
        }
    }

    /// Snapshot spawn inputs for one run from the settings at start time.
    fn section_context(
        &self,
        settings: &mesa_proto::SectionedSettings,
        exec_ref: &pipeline::ModelRef,
        harness: Option<HarnessId>,
        launcher: crate::shell::ShellLauncher,
        session_id: &str,
        git: &GitContext,
    ) -> SectionContext {
        SectionContext {
            harness,
            provider_id: exec_ref.provider_id.clone(),
            model: exec_ref.model.clone(),
            permission_mode: harness.map_or_else(String::new, |id| {
                self.harness_prefs.get(id).permission_mode.clone()
            }),
            read_only: settings.read_only,
            launcher,
            session_id: session_id.to_owned(),
            git: git.clone(),
            pipeline: settings.pipeline,
            auto_run: settings.auto_run,
            fix_cycle: 0,
            max_fix_cycles: autofix::effective_max_cycles(settings),
            pending_issues: Vec::new(),
            pending_hunks: Vec::new(),
            settings: settings.clone(),
        }
    }

    /// Start a sequential pipeline (Executor+Review, Planner+Executor,
    /// Planner+Executor+Reviewer): one row per stage, run in order inside
    /// the project checkout. Approval pauses after the Plan stage.
    #[allow(clippy::too_many_arguments)]
    async fn start_sequential_run(
        &mut self,
        run_id: &str,
        session_id: &str,
        prompt: &str,
        active: &pipeline::ModelRef,
        settings: &mesa_proto::SectionedSettings,
        context: SectionContext,
        git: GitContext,
        repo_dir: PathBuf,
    ) {
        let stages = pipeline::steps_for(settings.pipeline, settings.auto_run, settings.read_only);
        let mut run = SectionedRunSummary {
            id: run_id.to_owned(),
            session_id: session_id.to_owned(),
            prompt: prompt.to_owned(),
            status: SectionedRunStatus::Running,
            sections: Vec::new(),
            merged_output: String::new(),
            created_at_ms: now_ms(),
        };
        for stage in stages
            .iter()
            .filter(|stage| **stage != pipeline::Stage::Approve)
        {
            run.sections
                .push(stage_row(run_id, session_id, *stage, settings, active));
        }
        self.conv(ConvCmd::UpsertSectionedRun { run: run.clone() });
        for section in &run.sections {
            self.conv(ConvCmd::UpsertSection {
                section: section.clone(),
            });
        }
        self.emit_run(&run).await;
        self.section_runs.insert(run_id.to_owned(), run);
        self.section_git.insert(run_id.to_owned(), (git, repo_dir));
        self.section_contexts.insert(run_id.to_owned(), context);
        self.emit_notice(
            "sections",
            true,
            format!("Orchestrator run started ({})", settings.pipeline.label()),
        )
        .await;
        self.spawn_next_stage(run_id).await;
    }

    /// Spawn the first pending stage row of a sequential run, if any.
    async fn spawn_next_stage(&mut self, run_id: &str) -> bool {
        let Some(context) = self.section_contexts.get(run_id).cloned() else {
            return false;
        };
        let Some(row) = self.section_runs.get(run_id).and_then(|run| {
            run.sections
                .iter()
                .find(|row| row.status == SectionStatus::Pending)
                .cloned()
        }) else {
            return false;
        };
        let repo_dir = self
            .section_git
            .get(run_id)
            .map(|(_, dir)| dir.clone())
            .unwrap_or_default();
        let prompt = self.stage_prompt(run_id, &context, &row, &repo_dir).await;
        let job = SectionJob {
            row: row.clone(),
            prompt,
            worktree_dir: repo_dir,
        };
        self.section_jobs.insert(row.id.clone(), job.clone());
        self.spawn_section(job, &context, None).await;
        true
    }

    /// Build the prompt for one sequential stage row.
    async fn stage_prompt(
        &mut self,
        run_id: &str,
        context: &SectionContext,
        row: &SectionSummary,
        repo_dir: &std::path::Path,
    ) -> String {
        let run_prompt = self
            .section_runs
            .get(run_id)
            .map(|run| run.prompt.clone())
            .unwrap_or_default();
        match stage_of_title(&row.title) {
            pipeline::Stage::Plan => pipeline::planner_prompt(&run_prompt),
            pipeline::Stage::Execute => {
                let plan = self.section_runs.get(run_id).and_then(|run| {
                    run.sections
                        .iter()
                        .find(|row| row.title.starts_with("Plan"))
                        .map(|row| row.output.clone())
                });
                pipeline::executor_prompt(&run_prompt, plan.as_deref())
            }
            pipeline::Stage::Fix => {
                autofix::fix_prompt(&context.pending_issues, &context.pending_hunks)
            }
            pipeline::Stage::Review => {
                let git = context.git.clone();
                let repo = repo_dir.to_path_buf();
                let diff =
                    tokio::task::spawn_blocking(move || worktree::bounded_diff_text(&git, &repo))
                        .await
                        .ok()
                        .and_then(Result::ok)
                        .unwrap_or_default();
                if let Some(ctx) = self.section_contexts.get_mut(run_id) {
                    ctx.pending_hunks = diff.lines().map(str::to_owned).collect();
                }
                let verification = self
                    .section_runs
                    .get(run_id)
                    .map(|run| {
                        run.sections
                            .iter()
                            .filter(|row| {
                                row.title.starts_with("Execute") || row.title.starts_with("Fix")
                            })
                            .map(|row| row.output.as_str())
                            .collect::<Vec<_>>()
                            .join("\n\n")
                    })
                    .unwrap_or_default();
                let shown = if diff.trim().is_empty() {
                    "(no tracked diff)".to_owned()
                } else {
                    diff
                };
                autofix::review_prompt(&shown, &verification)
            }
            _ => run_prompt,
        }
    }

    /// Advance a sequential run after one stage row reached a terminal state.
    async fn finish_sequential_stage(
        &mut self,
        run_id: &str,
        section_id: &str,
        status: MessageStatus,
    ) {
        let Some(context) = self.section_contexts.get(run_id).cloned() else {
            return;
        };
        let title = self
            .section_runs
            .get(run_id)
            .and_then(|run| run.sections.iter().find(|row| row.id == section_id))
            .map(|row| row.title.clone())
            .unwrap_or_default();
        let stage = stage_of_title(&title);
        if status == MessageStatus::Cancelled {
            self.finish_sequential_run(run_id, SectionedRunStatus::Cancelled, None)
                .await;
            return;
        }
        if status != MessageStatus::Complete {
            self.finish_sequential_run(run_id, SectionedRunStatus::Failed, None)
                .await;
            return;
        }
        match stage {
            pipeline::Stage::Plan
                if pipeline::pauses_for_approval(context.pipeline, context.auto_run) =>
            {
                let updated = {
                    let Some(run) = self.section_runs.get_mut(run_id) else {
                        return;
                    };
                    run.status = SectionedRunStatus::AwaitingApproval;
                    run.clone()
                };
                self.conv(ConvCmd::UpsertSectionedRun {
                    run: updated.clone(),
                });
                self.emit_run(&updated).await;
                self.emit_notice(
                    "sections",
                    true,
                    "Plan ready — review it, then Approve to execute",
                )
                .await;
            }
            pipeline::Stage::Review => self.finish_review_stage(run_id, section_id).await,
            _ => {
                if !self.spawn_next_stage(run_id).await {
                    self.finish_sequential_run(run_id, SectionedRunStatus::Completed, None)
                        .await;
                }
            }
        }
    }

    /// Apply the auto-fix loop decision after a Review stage finishes.
    async fn finish_review_stage(&mut self, run_id: &str, section_id: &str) {
        let (output, cycle, max_cycles, active_ref, settings, session_id) = {
            let Some(context) = self.section_contexts.get(run_id) else {
                return;
            };
            let Some(run) = self.section_runs.get(run_id) else {
                return;
            };
            let Some(row) = run.sections.iter().find(|row| row.id == section_id) else {
                return;
            };
            (
                row.output.clone(),
                context.fix_cycle,
                context.max_fix_cycles,
                // Roles without a slug fall back to the run's Executor ref
                // (provider + model captured at start), never to whichever
                // model the Reviewer itself happened to run on.
                pipeline::ModelRef::new(&context.provider_id, &context.model),
                context.settings.clone(),
                run.session_id.clone(),
            )
        };
        let verdict = autofix::parse_verdict(&output);
        if autofix::next_after_review(&verdict, cycle, max_cycles) != pipeline::Stage::Fix {
            let status = if verdict.pass {
                SectionedRunStatus::Completed
            } else {
                SectionedRunStatus::Failed
            };
            let merged = self.sequential_summary(run_id, &verdict);
            self.finish_sequential_run(run_id, status, Some(merged))
                .await;
            return;
        }
        let next_cycle = cycle + 1;
        if let Some(ctx) = self.section_contexts.get_mut(run_id) {
            ctx.fix_cycle = next_cycle;
            ctx.pending_issues.clone_from(&verdict.issues);
        }
        let fix_ref = pipeline::resolve_role(&settings, autofix::fix_role(&settings), &active_ref);
        let review_ref2 = pipeline::resolve_role(&settings, pipeline::Role::Reviewer, &active_ref);
        let mut fix_row = stage_row(
            run_id,
            &session_id,
            pipeline::Stage::Fix,
            &settings,
            &fix_ref,
        );
        fix_row.title = format!("Fix {next_cycle}");
        let mut review_row = stage_row(
            run_id,
            &session_id,
            pipeline::Stage::Review,
            &settings,
            &review_ref2,
        );
        review_row.title = format!("Review {}", next_cycle + 1);
        if let Some(run) = self.section_runs.get_mut(run_id) {
            run.sections.push(fix_row.clone());
            run.sections.push(review_row.clone());
        }
        self.persist_and_emit_section(fix_row).await;
        self.persist_and_emit_section(review_row).await;
        if let Some(run) = self.section_runs.get(run_id).cloned() {
            self.emit_run(&run).await;
        }
        self.emit_notice(
            "sections",
            false,
            format!(
                "Reviewer flagged {} issue(s) — auto-fix {next_cycle}",
                verdict.issues.len()
            ),
        )
        .await;
        self.spawn_next_stage(run_id).await;
    }

    /// Executor/Fix outputs plus the verdict summary, for `merged_output`.
    fn sequential_summary(&self, run_id: &str, verdict: &autofix::ReviewVerdict) -> String {
        let mut text = self
            .section_runs
            .get(run_id)
            .map(|run| {
                run.sections
                    .iter()
                    .filter(|row| row.title.starts_with("Execute") || row.title.starts_with("Fix"))
                    .map(|row| format!("## {}\n\n{}", row.title, row.output))
                    .collect::<Vec<_>>()
                    .join("\n\n")
            })
            .unwrap_or_default();
        if !text.is_empty() {
            text.push_str("\n\n");
        }
        text.push_str(&verdict.summary());
        text
    }

    /// Terminal transition for a sequential run: persist, emit, clean up.
    async fn finish_sequential_run(
        &mut self,
        run_id: &str,
        status: SectionedRunStatus,
        merged_output: Option<String>,
    ) {
        let final_run = {
            let Some(run) = self.section_runs.get_mut(run_id) else {
                return;
            };
            run.status = status;
            match merged_output {
                Some(text) => run.merged_output = text,
                None => {
                    if run.merged_output.is_empty() {
                        run.merged_output = sectioned::merge_sections(&run.sections);
                    }
                }
            }
            run.clone()
        };
        self.conv(ConvCmd::UpsertSectionedRun {
            run: final_run.clone(),
        });
        self.emit_run(&final_run).await;
        self.section_runs.remove(run_id);
        self.forget_run(run_id);
        let ok = status == SectionedRunStatus::Completed;
        let text = match status {
            SectionedRunStatus::Completed => "Orchestrator run finished",
            SectionedRunStatus::Cancelled => "Orchestrator run cancelled",
            _ => "Orchestrator run failed",
        };
        self.emit_notice("sections", ok, text).await;
        self.send_app_snapshot().await;
        self.drain_session(&final_run.session_id).await;
    }

    /// Persist the target branch HEAD so a conflict can be rolled back.
    async fn save_merge_ref(
        &self,
        git: &GitContext,
        repo_dir: &std::path::Path,
        run_id: &str,
    ) -> bool {
        let ctx = git.clone();
        let path = repo_dir.to_path_buf();
        let id = run_id.to_owned();
        let saved = tokio::task::spawn_blocking(move || {
            worktree::save_pre_merge_checkpoint(&ctx, &path, &id)
        })
        .await;
        match saved {
            Ok(Ok(_)) => true,
            _ => {
                self.emit_notice("sections", false, "Could not snapshot the target branch")
                    .await;
                false
            }
        }
    }

    /// Approve a paused plan: flip to Running and create worktrees + waves.
    async fn approve_sectioned_run(&mut self, run_id: &str) {
        let status = self.section_runs.get(run_id).map(|run| run.status);
        let sequential = self
            .section_contexts
            .get(run_id)
            .is_some_and(|ctx| ctx.pipeline != OrchestratorPipeline::Sectioned);
        if sequential {
            if status != Some(SectionedRunStatus::AwaitingApproval) {
                self.emit_notice("sections", false, "Run is not awaiting approval")
                    .await;
                return;
            }
            if let Some(run) = self.section_runs.get_mut(run_id) {
                run.status = SectionedRunStatus::Running;
                let run = run.clone();
                self.conv(ConvCmd::UpsertSectionedRun { run: run.clone() });
                self.emit_run(&run).await;
            }
            self.spawn_next_stage(run_id).await;
            return;
        }
        if status != Some(SectionedRunStatus::AwaitingApproval) {
            self.emit_notice("sections", false, "Run is not awaiting approval")
                .await;
            return;
        }
        let pending_left = self
            .section_pending
            .get(run_id)
            .is_some_and(|queue| !queue.is_empty());
        if !pending_left {
            let updated = {
                let Some(run) = self.section_runs.get_mut(run_id) else {
                    return;
                };
                run.status = SectionedRunStatus::Cancelled;
                run.clone()
            };
            self.conv(ConvCmd::UpsertSectionedRun {
                run: updated.clone(),
            });
            self.emit_run(&updated).await;
            self.forget_run(run_id);
            self.emit_notice("sections", false, "All sections were dropped")
                .await;
            self.send_app_snapshot().await;
            return;
        }
        if let Some(run) = self.section_runs.get_mut(run_id) {
            run.status = SectionedRunStatus::Running;
            let run = run.clone();
            self.conv(ConvCmd::UpsertSectionedRun { run: run.clone() });
            self.emit_run(&run).await;
        }
        self.begin_run_worktrees(run_id).await;
    }

    /// Whether a live run follows a sequential (non-Sectioned) pipeline.
    fn is_sequential(&self, run_id: &str) -> bool {
        self.section_contexts
            .get(run_id)
            .is_some_and(|ctx| ctx.pipeline != OrchestratorPipeline::Sectioned)
    }

    /// Rename one section of a plan that is still awaiting approval.
    async fn edit_section_plan(&mut self, run_id: &str, section_id: &str, title: &str) {
        // Sequential stage rows encode their stage in the title; never rename.
        if self.is_sequential(run_id) {
            return;
        }
        let title: String = title.trim().chars().take(80).collect();
        if title.is_empty() {
            return;
        }
        let (changed, run_prompt) = {
            let Some(run) = self.section_runs.get_mut(run_id) else {
                return;
            };
            if run.status != SectionedRunStatus::AwaitingApproval {
                return;
            }
            let Some(row) = run.sections.iter_mut().find(|row| row.id == section_id) else {
                return;
            };
            row.title = title.clone();
            (row.clone(), run.prompt.clone())
        };
        if let Some(queue) = self.section_pending.get_mut(run_id) {
            for pending in queue.iter_mut() {
                if pending.row.id == section_id {
                    pending.row.title.clone_from(&title);
                    pending.spec.title = title.clone();
                    pending.spec.prompt = format!("{run_prompt}\n\nSection: {title}");
                }
            }
        }
        self.persist_and_emit_section(changed).await;
        if let Some(run) = self.section_runs.get(run_id).cloned() {
            self.emit_run(&run).await;
        }
    }

    /// Drop one section of a plan awaiting approval (row stays, cancelled,
    /// so worktree numbering for the surviving sections never shifts).
    async fn drop_section_plan(&mut self, run_id: &str, section_id: &str) {
        if self.is_sequential(run_id) {
            return;
        }
        if let Some(queue) = self.section_pending.get_mut(run_id) {
            queue.retain(|pending| pending.row.id != section_id);
        }
        let changed = {
            let Some(run) = self.section_runs.get_mut(run_id) else {
                return;
            };
            if run.status != SectionedRunStatus::AwaitingApproval {
                return;
            }
            let Some(row) = run.sections.iter_mut().find(|row| row.id == section_id) else {
                return;
            };
            row.status = SectionStatus::Cancelled;
            row.error = "dropped at plan approval".to_owned();
            row.clone()
        };
        self.persist_and_emit_section(changed).await;
        if let Some(run) = self.section_runs.get(run_id).cloned() {
            self.emit_run(&run).await;
        }
    }

    /// Create isolated worktrees for every planned section, then start the
    /// first concurrency wave. Rows keep plan order (`sec-<n>` alignment).
    async fn begin_run_worktrees(&mut self, run_id: &str) {
        let Some((git, repo_dir)) = self.section_git.get(run_id).cloned() else {
            return;
        };
        let pending: Vec<PendingSection> = self
            .section_pending
            .remove(run_id)
            .map(|queue| queue.into_iter().collect())
            .unwrap_or_default();
        let mut jobs: VecDeque<SectionJob> = VecDeque::new();
        // Read-only safety switch: no worktrees; sections run in the
        // main checkout and are never merged.
        let read_only = self
            .section_contexts
            .get(run_id)
            .is_some_and(|ctx| ctx.read_only);
        for pending in pending {
            let number = self
                .section_runs
                .get(run_id)
                .and_then(|run| run.sections.iter().position(|row| row.id == pending.row.id))
                .map(|index| index as u32 + 1)
                .unwrap_or(0);
            if number == 0 {
                continue;
            }
            if read_only {
                jobs.push_back(SectionJob {
                    row: pending.row,
                    prompt: pending.spec.prompt,
                    worktree_dir: repo_dir.clone(),
                });
                continue;
            }
            let branch = worktree::section_branch(run_id, number);
            let dir = worktree::worktree_dir(git.workspace(), run_id, number);
            let ctx = git.clone();
            let repo = repo_dir.clone();
            let wt = dir.clone();
            let br = branch.clone();
            let created = tokio::task::spawn_blocking(move || {
                worktree::create_worktree(&ctx, &repo, &wt, &br, "HEAD")
            })
            .await;
            if created.is_ok_and(|result| result.is_ok()) {
                jobs.push_back(SectionJob {
                    row: pending.row,
                    prompt: pending.spec.prompt,
                    worktree_dir: dir,
                });
            } else if let Some(run) = self.section_runs.get_mut(run_id) {
                if let Some(row) = run.sections.iter_mut().find(|row| row.id == pending.row.id) {
                    row.status = SectionStatus::Failed;
                    row.error = "could not create worktree".to_owned();
                }
            }
        }
        if let Some(run) = self.section_runs.get(run_id).cloned() {
            for section in &run.sections {
                self.conv(ConvCmd::UpsertSection {
                    section: section.clone(),
                });
            }
            self.emit_run(&run).await;
        }
        if jobs.is_empty() {
            self.fail_run_without_jobs(run_id).await;
            return;
        }
        self.section_ready.insert(run_id.to_owned(), jobs);
        self.spawn_wave(run_id).await;
    }

    /// Fail a run whose worktrees could not be created (never leave it live).
    async fn fail_run_without_jobs(&mut self, run_id: &str) {
        if let Some(mut run) = self.section_runs.remove(run_id) {
            run.status = SectionedRunStatus::Failed;
            self.conv(ConvCmd::UpsertSectionedRun { run: run.clone() });
            self.emit_run(&run).await;
            let session_id = run.session_id.clone();
            self.forget_run(run_id);
            self.emit_notice("sections", false, "No section worktree could be created")
                .await;
            self.send_app_snapshot().await;
            self.drain_session(&session_id).await;
        }
    }

    /// Spawn sections until the configured concurrency wave is full.
    async fn spawn_wave(&mut self, run_id: &str) {
        let Some(context) = self.section_contexts.get(run_id).cloned() else {
            return;
        };
        let limit = pipeline::parallel_limit(&context.settings) as usize;
        loop {
            let running = self
                .section_runs
                .get(run_id)
                .map(|run| {
                    run.sections
                        .iter()
                        .filter(|row| row.status == SectionStatus::Running)
                        .count()
                })
                .unwrap_or(0);
            if running >= limit {
                return;
            }
            let job = self
                .section_ready
                .get_mut(run_id)
                .and_then(VecDeque::pop_front);
            let Some(job) = job else { return };
            self.section_jobs.insert(job.row.id.clone(), job.clone());
            self.spawn_section(job, &context, None).await;
        }
    }

    /// Respawn a quota-failed section once on the quota-fallback model.
    async fn try_section_fallback(&mut self, run_id: &str, section_id: &str, error: &str) -> bool {
        if !pipeline::is_quota_error(error) {
            return false;
        }
        if self.section_fallback_used.contains(section_id) {
            return false;
        }
        let (Some(job), Some(context)) = (
            self.section_jobs.get(section_id).cloned(),
            self.section_contexts.get(run_id).cloned(),
        ) else {
            return false;
        };
        let current = pipeline::ModelRef::new(&job.row.provider_id, &job.row.model_id);
        let Some(fallback) = pipeline::resolve_quota_fallback(&context.settings, &current, false)
        else {
            return false;
        };
        self.section_fallback_used.insert(section_id.to_owned());
        if let Some(run) = self.section_runs.get_mut(run_id) {
            if let Some(row) = run.sections.iter_mut().find(|row| row.id == section_id) {
                row.provider_id.clone_from(&fallback.provider_id);
                row.model_id.clone_from(&fallback.model);
            }
        }
        self.spawn_section(job, &context, Some(fallback)).await;
        true
    }

    /// Drop every in-memory trace of a finished run.
    fn forget_run(&mut self, run_id: &str) {
        self.section_git.remove(run_id);
        self.section_contexts.remove(run_id);
        self.section_pending.remove(run_id);
        self.section_ready.remove(run_id);
        let spent: Vec<String> = self
            .section_jobs
            .iter()
            .filter(|(_, job)| job.row.run_id == run_id)
            .map(|(id, _)| id.clone())
            .collect();
        for section_id in spent {
            self.section_fallback_used.remove(&section_id);
        }
        self.section_jobs.retain(|_, job| job.row.run_id != run_id);
    }

    /// Start one CLI harness in the section's worktree with no resumed history.
    async fn spawn_section(
        &mut self,
        job: SectionJob,
        context: &SectionContext,
        model_override: Option<pipeline::ModelRef>,
    ) {
        let section_id = job.row.id.clone();
        let token = self.insert_live_gen(
            &section_id,
            &context.session_id,
            &job.row.provider_id,
            &job.row.model_id,
        );
        if let Some(gen) = self.gens.get_mut(&section_id) {
            gen.section_run_id = Some(job.row.run_id.clone());
            gen.prompt_hint = job.row.title.clone();
        }
        if let Some(changed) = self.mark_section_running(&job.row.run_id, &section_id) {
            self.persist_and_emit_section(changed).await;
        }
        // Plan/Review stage prompts are self-contained (fresh contexts);
        // executor sections get the deterministic verification hint.
        let prompt = if job.row.title.starts_with("Plan") || job.row.title.starts_with("Review") {
            job.prompt.clone()
        } else {
            format!(
                "{}\n\nVerify with: {}",
                job.prompt,
                verify_hint(&job.row.title)
            )
        };
        let model_ref = model_override.unwrap_or_else(|| {
            pipeline::ModelRef::new(
                &job.row.provider_id,
                if job.row.model_id.trim().is_empty() {
                    &context.model
                } else {
                    &job.row.model_id
                },
            )
        });
        // API-provider roles (including local-gguf) run on Mesa's own
        // tool loop scoped to this section's worktree; harness roles keep
        // spawning the CLI process. Terminal events flow through `gen_tx`
        // either way, so `finish_section` handles both unchanged.
        let harness_id = match model_ref.dispatch() {
            pipeline::Dispatch::Api => {
                self.spawn_section_api(&job, context, model_ref, prompt, token).await;
                return;
            }
            pipeline::Dispatch::Harness(id) => id,
        };
        let run = HarnessRun {
            id: harness_id,
            message_id: section_id,
            token,
            events: self.gen_tx.clone(),
            launcher: context.launcher.clone(),
            workspace: Some(context.git.workspace().to_path_buf()),
            guest_cwd: Some(context.git.guest_path(&job.worktree_dir)),
            prompt,
            model: model_ref.model,
            // Sequential Planner/Reviewer stages only inspect: they always
            // run in plan mode, never with the Executor's write permission.
            // (Parallel sections are executor work even when a section
            // title happens to start with "Plan".)
            permission_mode: if context.pipeline != OrchestratorPipeline::Sectioned
                && (job.row.title.starts_with("Plan") || job.row.title.starts_with("Review"))
            {
                "plan".to_owned()
            } else {
                context.permission_mode.clone()
            },
            read_only: context.read_only,
            resume: None,
            extra_env: crate::git::github_env(self.shared.provider_key("git_pat").as_deref()),
        };
        tokio::spawn(run_harness(run));
    }

    /// Run one section on an API provider through Mesa's tool loop,
    /// scoped to the section's worktree (the API twin of the harness
    /// spawn above). Shares the live-gen token `spawn_section` already
    /// inserted, so `finish_section` treats both routes identically.
    async fn spawn_section_api(
        &mut self,
        job: &SectionJob,
        context: &SectionContext,
        model_ref: pipeline::ModelRef,
        prompt: String,
        token: CancellationToken,
    ) {
        let provider_id = model_ref.provider_id.clone();
        let ctx = self
            .load_generation_context(&context.session_id, &provider_id)
            .await;
        let provider = ctx.provider.clone().unwrap_or_default();
        if mesa_proto::provider_needs_api_key(&provider_id)
            && !self.shared.has_provider_key(&provider_id)
        {
            let display = if provider.display_name.trim().is_empty() {
                provider_id.as_str()
            } else {
                provider.display_name.as_str()
            };
            self.fail_section_event(
                &job.row.id,
                format!("No API key set for {display}. Open Providers & Models to add a key."),
            );
            return;
        }
        let inspect_only = context.read_only || is_inspect_stage(context, &job.row.title);
        let mut tool_set = if inspect_only {
            ToolSet::read_only()
        } else {
            ToolSet::writable()
        };
        tool_set.tool_output_cap_bytes = self.quota_settings.tool_output_cap_bytes as usize;
        tool_set.gen_tag = Some(job.row.id.clone());
        let tool_workspace = ToolWorkspace {
            workspace: self.shared.workspace_root(),
            root_path: section_root_path(context, &job.worktree_dir),
            launcher: Some(context.launcher.clone()),
            extra_env: crate::git::github_env(self.shared.provider_key("git_pat").as_deref()),
        };
        let mut request = GenerationRequest {
            provider_id,
            base_url: provider.base_url.clone(),
            api_key: self.shared.provider_key(&model_ref.provider_id).unwrap_or_default(),
            model: model_ref.model.clone(),
            thinking: ThinkingLevel::default(),
            turns: vec![ChatTurn::new(MessageRole::User, prompt)],
            session_id: context.session_id.clone(),
            extra_headers: Vec::new(),
            attachments: Vec::new(),
            tool_set: Some(tool_set),
            max_iterations: self.tool_loop_cap,
            quota: self.quota_settings.clone(),
        };
        let local_llm = self.prepare_local_llm(&mut request);
        let generation = GenerationJob {
            message_id: job.row.id.clone(),
            request,
            client: self.http_client(),
            token,
            events: self.gen_tx.clone(),
            tool_workspace: Some(tool_workspace),
            pilot: None,
            local_llm,
        };
        tokio::spawn(run_generation(generation));
    }

    /// Fail one section through the ordinary terminal-event path before
    /// any task was spawned (missing provider key).
    fn fail_section_event(&self, section_id: &str, error: String) {
        let _ = self.gen_tx.send(GenEvent {
            message_id: section_id.to_owned(),
            kind: GenEventKind::Finished {
                status: MessageStatus::Error,
                error_text: Some(error),
            },
        });
    }

    /// Apply one section's terminal event and merge it into the target branch.
    pub(super) async fn finish_section(
        &mut self,
        run_id: &str,
        section_id: &str,
        status: MessageStatus,
        error_text: Option<String>,
        output: String,
    ) {
        // One-shot AI conflict resolver: its output is not section output;
        // success re-runs the merge, failure restores the conflict state.
        let is_resolver = self
            .section_jobs
            .get(section_id)
            .is_some_and(|job| job.prompt.starts_with(autofix::RESOLVER_PREFIX));
        if is_resolver {
            self.finish_resolver(run_id, section_id, status).await;
            return;
        }
        let section_status = match status {
            MessageStatus::Complete => SectionStatus::Completed,
            MessageStatus::Cancelled => SectionStatus::Cancelled,
            _ => SectionStatus::Failed,
        };
        let error = error_text.unwrap_or_default();
        let mut row = None;
        if let Some(run) = self.section_runs.get_mut(run_id) {
            if let Some(section) = run.sections.iter_mut().find(|row| row.id == section_id) {
                section.status = section_status;
                section.output = output;
                section.error.clone_from(&error);
                row = Some(section.clone());
            }
        }
        if let Some(row) = row {
            self.persist_and_emit_section(row).await;
        }
        if section_status == SectionStatus::Failed
            && self.try_section_fallback(run_id, section_id, &error).await
        {
            return;
        }
        let sequential = self
            .section_contexts
            .get(run_id)
            .is_some_and(|ctx| ctx.pipeline != OrchestratorPipeline::Sectioned);
        if sequential {
            self.finish_sequential_stage(run_id, section_id, status)
                .await;
            return;
        }
        self.spawn_wave(run_id).await;
        self.finalize_if_complete(run_id).await;
    }

    /// Merge one finished section and refresh its row from the actor state.
    async fn finalize_if_complete(&mut self, run_id: &str) {
        let done = self
            .section_runs
            .get(run_id)
            .is_some_and(|run| sectioned::all_terminal(&run.sections));
        if !done
            || self
                .section_runs
                .get(run_id)
                .is_some_and(|run| run.status == SectionedRunStatus::Cancelled)
        {
            return;
        }
        self.merge_completed_sections(run_id).await;
        if self.has_merge_conflicts(run_id) {
            self.hold_for_conflict_resolution(run_id).await;
            return;
        }
        let all_ok = self.section_runs.get(run_id).is_some_and(|run| {
            run.sections
                .iter()
                .all(|row| row.status == SectionStatus::Completed)
        });
        let final_run = {
            let Some(run) = self.section_runs.get_mut(run_id) else {
                return;
            };
            run.status = if all_ok {
                SectionedRunStatus::Completed
            } else {
                SectionedRunStatus::Failed
            };
            run.merged_output = sectioned::merge_sections(&run.sections);
            run.clone()
        };
        self.conv(ConvCmd::UpsertSectionedRun {
            run: final_run.clone(),
        });
        self.emit_run(&final_run).await;
        self.section_runs.remove(run_id);
        self.forget_run(run_id);
        self.emit_notice("sections", all_ok, "Sectioned turn finished")
            .await;
        self.send_app_snapshot().await;
        self.drain_session(&final_run.session_id).await;
    }

    /// Finish the one-shot AI resolver for one conflicted section.
    ///
    /// The stored resolver prompt is consumed either way, so the action
    /// can never loop: success retries the merge once, failure restores
    /// the conflict-failed row for manual retry/drop in the sheet.
    async fn finish_resolver(&mut self, run_id: &str, section_id: &str, status: MessageStatus) {
        if let Some(job) = self.section_jobs.get_mut(section_id) {
            job.prompt.clear();
        }
        if status != MessageStatus::Complete {
            if let Some(changed) = self.section_runs.get_mut(run_id).and_then(|run| {
                run.sections
                    .iter_mut()
                    .find(|row| row.id == section_id)
                    .map(|row| {
                        row.status = SectionStatus::Failed;
                        row.clone()
                    })
            }) {
                self.persist_and_emit_section(changed).await;
            }
            self.emit_notice(
                "sections",
                false,
                "AI conflict resolver could not resolve the merge",
            )
            .await;
            return;
        }
        self.emit_notice("sections", true, "Resolver finished — retrying the merge")
            .await;
        if let Some(changed) = self.retry_section_merge(run_id, section_id).await {
            self.persist_and_emit_section(changed).await;
        }
        if self.has_merge_conflicts(run_id) {
            if let Some(run) = self.section_runs.get(run_id).cloned() {
                self.emit_run(&run).await;
            }
            return;
        }
        self.finalize_resolved_run(run_id).await;
    }

    /// Re-commit and re-merge one section branch; returns its updated row.
    async fn retry_section_merge(
        &mut self,
        run_id: &str,
        section_id: &str,
    ) -> Option<SectionSummary> {
        let (git, repo_dir) = self.section_git.get(run_id).cloned()?;
        let (index, title) = self.section_runs.get(run_id).and_then(|run| {
            run.sections
                .iter()
                .position(|row| row.id == section_id)
                .map(|index| (index as u32 + 1, run.sections[index].title.clone()))
        })?;
        let ctx = git.clone();
        let repo = repo_dir.clone();
        let dir = worktree::worktree_dir(git.workspace(), run_id, index);
        let branch = worktree::section_branch(run_id, index);
        let outcome = tokio::task::spawn_blocking(move || {
            let _ = worktree::commit_section_changes(&ctx, &dir, &title)?;
            worktree::merge_section_branch(&ctx, &repo, &dir, &branch, &title)
        })
        .await;
        match self.apply_merge_outcome(run_id, section_id, outcome) {
            Some(row) => Some(row),
            None => {
                // Merged cleanly: the section now counts as completed.
                let run = self.section_runs.get_mut(run_id)?;
                let row = run.sections.iter_mut().find(|row| row.id == section_id)?;
                row.status = SectionStatus::Completed;
                row.error.clear();
                Some(row.clone())
            }
        }
    }

    /// Finalize a run whose conflicts were resolved (completed or failed).
    async fn finalize_resolved_run(&mut self, run_id: &str) {
        let final_run = {
            let Some(run) = self.section_runs.get_mut(run_id) else {
                return;
            };
            let all_ok = run
                .sections
                .iter()
                .all(|row| row.status == SectionStatus::Completed);
            run.status = if all_ok {
                SectionedRunStatus::Completed
            } else {
                SectionedRunStatus::Failed
            };
            run.merged_output = sectioned::merge_sections(&run.sections);
            run.clone()
        };
        self.conv(ConvCmd::UpsertSectionedRun {
            run: final_run.clone(),
        });
        self.emit_run(&final_run).await;
        self.section_runs.remove(run_id);
        self.forget_run(run_id);
        self.send_app_snapshot().await;
        self.drain_session(&final_run.session_id).await;
    }

    /// Merge completed section branches one at a time with token-free git.
    async fn merge_completed_sections(&mut self, run_id: &str) {
        // Read-only runs skip worktrees and merges entirely.
        if self
            .section_contexts
            .get(run_id)
            .is_some_and(|ctx| ctx.read_only)
        {
            return;
        }
        let Some((git, repo_dir)) = self.section_git.get(run_id).cloned() else {
            return;
        };
        let ready: Vec<(u32, String, String)> = self
            .section_runs
            .get(run_id)
            .map(|run| {
                run.sections
                    .iter()
                    .enumerate()
                    .filter(|(_, row)| row.status == SectionStatus::Completed)
                    .map(|(index, row)| (index as u32 + 1, row.id.clone(), row.title.clone()))
                    .collect()
            })
            .unwrap_or_default();
        for (index, section_id, title) in ready {
            let ctx = git.clone();
            let repo = repo_dir.clone();
            let dir = worktree::worktree_dir(git.workspace(), run_id, index);
            let branch = worktree::section_branch(run_id, index);
            let outcome = tokio::task::spawn_blocking(move || {
                let _ = worktree::commit_section_changes(&ctx, &dir, &title)?;
                worktree::merge_section_branch(&ctx, &repo, &dir, &branch, &title)
            })
            .await;
            if let Some(changed) = self.apply_merge_outcome(run_id, &section_id, outcome) {
                self.persist_and_emit_section(changed).await;
            }
        }
        // `section_git` stays until `forget_run`: a conflicted run is held
        // in memory so its merge can be retried from the sheet.
    }

    /// Store the one-shot hunk-only resolver prompt on the section job.
    fn stash_resolver_prompt(
        &mut self,
        run_id: &str,
        section_id: &str,
        files: &[String],
        hunks: &[String],
    ) {
        let index = self.section_runs.get(run_id).and_then(|run| {
            run.sections
                .iter()
                .position(|row| row.id == section_id)
                .map(|index| index as u32 + 1)
        });
        if let (Some(index), Some(job)) = (index, self.section_jobs.get_mut(section_id)) {
            job.prompt =
                autofix::resolver_prompt(&worktree::section_branch(run_id, index), files, hunks);
        }
    }

    /// Mark a conflicting section failed with a bounded, secret-free detail.
    fn apply_merge_outcome(
        &mut self,
        run_id: &str,
        section_id: &str,
        outcome: Result<Result<MergeOutcome, String>, tokio::task::JoinError>,
    ) -> Option<SectionSummary> {
        let detail = match outcome {
            Ok(Ok(MergeOutcome::Merged { .. })) => return None,
            Ok(Ok(MergeOutcome::Conflict { files, hunks })) => {
                self.stash_resolver_prompt(run_id, section_id, &files, &hunks);
                format!("merge conflict in {}", files.join(", "))
            }
            Ok(Err(err)) => err.chars().take(240).collect(),
            Err(_) => "merge task failed".to_owned(),
        };
        if let Some(run) = self.section_runs.get_mut(run_id) {
            if let Some(row) = run.sections.iter_mut().find(|row| row.id == section_id) {
                row.status = SectionStatus::Failed;
                row.error = detail;
                return Some(row.clone());
            }
        }
        None
    }

    /// Whether any section is failed on a merge conflict awaiting resolution.
    fn has_merge_conflicts(&self, run_id: &str) -> bool {
        self.section_runs.get(run_id).is_some_and(|run| {
            run.sections.iter().any(|row| {
                row.status == SectionStatus::Failed && row.error.starts_with("merge conflict")
            })
        })
    }

    /// Park a conflicted run as Failed (kept in memory) for the sheet controls.
    async fn hold_for_conflict_resolution(&mut self, run_id: &str) {
        let held = {
            let Some(run) = self.section_runs.get_mut(run_id) else {
                return;
            };
            run.status = SectionedRunStatus::Failed;
            run.clone()
        };
        self.conv(ConvCmd::UpsertSectionedRun { run: held.clone() });
        self.emit_run(&held).await;
        self.emit_notice(
            "sections",
            false,
            "Merge conflict — retry the merge or drop the section in Sectioned Mode",
        )
        .await;
        let session_id = held.session_id.clone();
        self.send_app_snapshot().await;
        self.drain_session(&session_id).await;
    }

    /// Resolve one conflicted section: `retry` re-merges, `drop` discards
    /// it, `ai` spends the one-shot hunk-only resolver on the Fixer role.
    async fn resolve_section_conflict(&mut self, run_id: &str, section_id: &str, strategy: &str) {
        if !self.section_git.contains_key(run_id) {
            self.emit_notice("sections", false, "Run is no longer live")
                .await;
            return;
        }
        if strategy == "ai" {
            self.spawn_conflict_resolver(run_id, section_id).await;
            return;
        }
        let changed = match strategy {
            "drop" => {
                let Some(run) = self.section_runs.get_mut(run_id) else {
                    return;
                };
                let Some(row) = run.sections.iter_mut().find(|row| row.id == section_id) else {
                    return;
                };
                row.status = SectionStatus::Cancelled;
                row.error = "dropped after merge conflict".to_owned();
                row.clone()
            }
            "retry" => match self.retry_section_merge(run_id, section_id).await {
                Some(row) => row,
                None => return,
            },
            _ => {
                self.emit_notice("sections", false, "Unknown conflict strategy")
                    .await;
                return;
            }
        };
        self.persist_and_emit_section(changed).await;
        if self.has_merge_conflicts(run_id) {
            if let Some(run) = self.section_runs.get(run_id).cloned() {
                self.emit_run(&run).await;
            }
            return;
        }
        self.finalize_resolved_run(run_id).await;
    }

    /// Spawn the stored one-shot resolver prompt on the Fixer/Executor role.
    async fn spawn_conflict_resolver(&mut self, run_id: &str, section_id: &str) {
        let Some(job) = self.section_jobs.get(section_id).cloned() else {
            self.emit_notice(
                "sections",
                false,
                "No conflict hunks stored for this section",
            )
            .await;
            return;
        };
        if !job.prompt.starts_with(autofix::RESOLVER_PREFIX) {
            self.emit_notice(
                "sections",
                false,
                "AI resolver already used — retry the merge or drop the section",
            )
            .await;
            return;
        }
        let Some(context) = self.section_contexts.get(run_id).cloned() else {
            return;
        };
        let settings = self.sectioned_settings.clone();
        let active = pipeline::ModelRef::new(&job.row.provider_id, &job.row.model_id);
        let fixer = pipeline::resolve_role(&settings, autofix::fix_role(&settings), &active);
        self.spawn_section(job, &context, Some(fixer)).await;
    }

    /// Cancel only the sections of this run, leaving sibling waves untouched.
    async fn cancel_run(&mut self, run_id: &str) {
        let ids: Vec<String> = self
            .section_runs
            .get(run_id)
            .map(|run| run.sections.iter().map(|row| row.id.clone()).collect())
            .unwrap_or_default();
        for id in ids {
            if let Some(gen) = self.gens.get(&id) {
                gen.token.cancel();
            }
        }
        let updated = {
            let Some(run) = self.section_runs.get_mut(run_id) else {
                return;
            };
            run.status = SectionedRunStatus::Cancelled;
            for row in &mut run.sections {
                if !sectioned::all_terminal(std::slice::from_ref(row)) {
                    row.status = SectionStatus::Cancelled;
                }
            }
            run.clone()
        };
        self.conv(ConvCmd::UpsertSectionedRun {
            run: updated.clone(),
        });
        for row in &updated.sections {
            self.conv(ConvCmd::UpsertSection {
                section: row.clone(),
            });
        }
        self.emit_run(&updated).await;
        self.cleanup_run_worktrees(run_id, updated.sections.len())
            .await;
        self.section_runs.remove(run_id);
        self.forget_run(run_id);
        self.send_app_snapshot().await;
    }

    /// Best-effort removal of a cancelled run's worktrees and branches.
    async fn cleanup_run_worktrees(&mut self, run_id: &str, section_count: usize) {
        let Some((git, repo_dir)) = self.section_git.get(run_id).cloned() else {
            return;
        };
        let run_id = run_id.to_owned();
        let _ = tokio::task::spawn_blocking(move || {
            for index in 1..=section_count as u32 {
                let dir = worktree::worktree_dir(git.workspace(), &run_id, index);
                let _ = worktree::remove_worktree(&git, &repo_dir, &dir);
                let branch = worktree::section_branch(&run_id, index);
                let _ = git.run(&repo_dir, None, &["branch", "-D", branch.as_str()]);
            }
        })
        .await;
    }

    /// Flip one section to running and return its updated wire row.
    fn mark_section_running(&mut self, run_id: &str, section_id: &str) -> Option<SectionSummary> {
        let run = self.section_runs.get_mut(run_id)?;
        let row = run.sections.iter_mut().find(|row| row.id == section_id)?;
        row.status = SectionStatus::Running;
        Some(row.clone())
    }

    async fn persist_and_emit_section(&self, section: SectionSummary) {
        self.conv(ConvCmd::UpsertSection {
            section: section.clone(),
        });
        self.emit(DaemonBody::SectionUpdated {
            run_id: section.run_id.clone(),
            section,
        })
        .await;
    }

    /// Publish one sectioned run.
    async fn emit_run(&self, run: &SectionedRunSummary) {
        self.emit(DaemonBody::SectionedRunUpdated(run.clone()))
            .await;
    }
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
    let mut run = SectionedRunSummary {
        id: run_id.to_owned(),
        session_id: session_id.to_owned(),
        prompt: prompt.to_owned(),
        status,
        sections: Vec::new(),
        merged_output: String::new(),
        created_at_ms: now_ms(),
    };
    let mut pending: VecDeque<PendingSection> = VecDeque::new();
    for spec in specs {
        let row = SectionSummary {
            id: new_id("sec"),
            run_id: run_id.to_owned(),
            session_id: session_id.to_owned(),
            title: spec.title.clone(),
            status: SectionStatus::Pending,
            output: String::new(),
            error: String::new(),
            provider_id: provider_id.to_owned(),
            model_id: model.to_owned(),
        };
        run.sections.push(row.clone());
        pending.push_back(PendingSection { row, spec });
    }
    (run, pending)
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

/// Whether a sequential stage only inspects the repo (Plan/Review): it
/// must never receive mutating tools, mirroring the harness `plan`
/// permission mapping. Parallel section titles are executor work even
/// when they happen to start with "Plan".
fn is_inspect_stage(context: &SectionContext, title: &str) -> bool {
    context.pipeline != OrchestratorPipeline::Sectioned
        && (title.starts_with("Plan") || title.starts_with("Review"))
}

/// Workspace-relative root of one section worktree, so the tool
/// executor's derived guest cwd is exactly
/// `context.git.guest_path(worktree_dir)` (PRoot `/workspace/...` mount
/// or the Direct host path), and host file tools stay confined to the
/// worktree itself.
fn section_root_path(context: &SectionContext, worktree_dir: &std::path::Path) -> String {
    if let Ok(relative) = worktree_dir.strip_prefix(context.git.workspace()) {
        return relative.to_string_lossy().trim_matches('/').to_owned();
    }
    let guest = context.git.guest_path(worktree_dir);
    guest
        .strip_prefix("/workspace/")
        .unwrap_or_else(|| guest.trim_start_matches('/'))
        .trim_matches('/')
        .to_owned()
}

/// Stage of a sequential row, recovered from its title prefix.
fn stage_of_title(title: &str) -> pipeline::Stage {
    if title.starts_with("Plan") {
        pipeline::Stage::Plan
    } else if title.starts_with("Review") {
        pipeline::Stage::Review
    } else if title.starts_with("Fix") {
        pipeline::Stage::Fix
    } else {
        pipeline::Stage::Execute
    }
}

/// Deterministic verification hint; no model call is involved.
fn verify_hint(title: &str) -> String {
    format!("Confirm the changes for '{title}' build and pass their checks.")
}

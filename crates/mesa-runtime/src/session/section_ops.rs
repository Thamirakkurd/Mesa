//! Actor wiring for parallel sectioned turns with isolated Git worktrees.

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;

use mesa_core::{new_id, now_ms};
use mesa_proto::{
    ClientBody, DaemonBody, HarnessId, MessageRole, MessageStatus, OrchestratorPipeline,
    ProjectSummary, SectionStatus, SectionSummary, SectionedRunStatus, SectionedRunSummary,
    ThinkingLevel,
};
use tokio_util::sync::CancellationToken;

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
    /// Deterministic bullet split kept for the Planner-stage fallback.
    pub(super) fallback_specs: Vec<sectioned::SectionSpec>,
    /// Client-requested section cap, handed to the Planner stage.
    pub(super) section_count: u32,
    /// The merged sections are being reviewed (or auto-fixed) post-merge;
    /// set once when the first post-merge Review row is appended.
    pub(super) post_merge_review_started: bool,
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
                self.section.settings = settings.clone();
                let value_json = serde_json::to_string(&settings).unwrap_or_default();
                self.conv(ConvCmd::SetSectionedSettings(settings));
                if value_json.is_empty() {
                    self.send_app_snapshot().await;
                } else {
                    self.emit_setting_patch("sectioned_settings", value_json)
                        .await;
                }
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
        // A fresh "New chat" carries no session id yet (the drawer only
        // deselects). Like Single mode, create + select the session on
        // first send and broadcast a snapshot so the UI adopts it before
        // any streamed output arrives, instead of rejecting the send
        // with "Select a chat session first" and showing no output.
        let created_session = if session_id.trim().is_empty() {
            match self
                .resolve_session(
                    session_id,
                    prompt,
                    provider_id,
                    model_id,
                    ThinkingLevel::Medium,
                )
                .await
            {
                Some(id) => Some(id),
                None => {
                    self.emit_notice("sections", false, "Could not create a chat session")
                        .await;
                    return;
                }
            }
        } else {
            None
        };
        let session_id = created_session.as_deref().unwrap_or(session_id);
        if self.gens.values().any(|gen| gen.session_id == session_id) {
            self.emit_notice("sections", false, "Session is busy; wait for its turn")
                .await;
            return;
        }
        let preflight = match self.run_preflight(prompt, section_count).await {
            Ok(preflight) => preflight,
            Err(reason) => {
                self.fail_run_inline(session_id, prompt, reason).await;
                return;
            }
        };
        let RunPreflight {
            launcher,
            specs,
            git,
            repo_dir,
        } = preflight;
        let settings = self.section.settings.clone();
        let run_id = new_id("run");
        // Read-only runs never merge, so no pre-merge checkpoint either.
        if !settings.read_only && !self.save_merge_ref(&git, &repo_dir, &run_id).await {
            let reason = "Could not snapshot the target branch — make sure the project has \
                          at least one commit (or turn on Read-only), then resend.";
            self.fail_run_inline(session_id, prompt, reason).await;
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
            active_ref: active,
            section_count,
            context,
            git,
            repo_dir,
            specs,
        };
        self.start_parallel_run(prep, session_id, prompt).await;
    }

    /// Check Orchestrator is on and the active project is a usable Git
    /// checkout; the error is a user-facing reason shown in the chat.
    async fn run_preflight(
        &self,
        prompt: &str,
        section_count: u32,
    ) -> Result<RunPreflight, &'static str> {
        if !self.section.settings.enabled {
            return Err("Orchestrator is off — pick Orchestrator in the run-mode menu.");
        }
        let Some(launcher) = self.shared.launcher() else {
            return Err("The Linux shell is not ready yet — wait for it to start, then resend.");
        };
        let Some(project) = self.active_project_dir().await else {
            return Err(
                "Orchestrator runs inside a project — open a Git project from the \
                        drawer (General has no repository), then resend.",
            );
        };
        let specs = sectioned::split_sections(prompt, section_count);
        if specs.is_empty() {
            return Err("Nothing to split into sections — write a task first.");
        }
        let git = GitContext::new(launcher.clone(), self.shared.workspace_root());
        let repo_dir = git.workspace().join(&project);
        if !repo_dir.join(".git").is_dir() {
            return Err(
                "The active project is not a Git repository — run `git init` in \
                        it (or clone a repo) so Orchestrator can use worktrees, then resend.",
            );
        }
        Ok(RunPreflight {
            launcher,
            specs,
            git,
            repo_dir,
        })
    }

    /// Show a run that could not start inline in the chat: the prompt plus
    /// a failed card naming the reason, persisted like any other run. A
    /// send — especially the first one, which just created the chat —
    /// never lands in an empty conversation with only a transient notice.
    async fn fail_run_inline(&self, session_id: &str, prompt: &str, reason: &str) {
        let run = SectionedRunSummary {
            id: new_id("run"),
            session_id: session_id.to_owned(),
            prompt: prompt.to_owned(),
            status: SectionedRunStatus::Failed,
            sections: Vec::new(),
            merged_output: format!("**Orchestrator could not start.** {reason}"),
            created_at_ms: now_ms(),
        };
        self.conv(ConvCmd::UpsertSectionedRun { run: run.clone() });
        self.emit_run(&run).await;
        self.emit_notice("sections", false, reason).await;
    }

    /// Persist and spawn the parallel-blind-worktree (Sectioned) pipeline.
    ///
    /// The configured Planner role first splits the task into structured
    /// JSON sections (see [`crate::sectioned::planner_prompt`]); a missing
    /// planner or an unusable reply falls back to the deterministic
    /// bullet split computed in `start_run`.
    async fn start_parallel_run(&mut self, prep: RunPrep, session_id: &str, prompt: &str) {
        let RunPrep {
            run_id,
            settings,
            exec_ref,
            active_ref,
            section_count,
            mut context,
            git,
            repo_dir,
            specs,
        } = prep;
        context.fallback_specs.clone_from(&specs);
        context.section_count = section_count;
        let planner_ref = pipeline::resolve_role(&settings, pipeline::Role::Planner, &active_ref);
        let has_planner =
            !planner_ref.provider_id.trim().is_empty() && !planner_ref.model.trim().is_empty();
        if has_planner {
            self.start_planner_stage(
                &run_id,
                session_id,
                prompt,
                &settings,
                &active_ref,
                section_count,
                context,
                git,
                repo_dir,
            )
            .await;
            return;
        }
        self.start_parallel_deterministic(
            run_id, session_id, prompt, &settings, &exec_ref, context, git, repo_dir, specs,
        )
        .await;
    }

    /// Spawn the Planner stage: one `Plan` row in the main checkout,
    /// read-only, whose JSON reply becomes the section plan.
    #[allow(clippy::too_many_arguments)]
    async fn start_planner_stage(
        &mut self,
        run_id: &str,
        session_id: &str,
        prompt: &str,
        settings: &mesa_proto::SectionedSettings,
        active_ref: &pipeline::ModelRef,
        section_count: u32,
        context: SectionContext,
        git: GitContext,
        repo_dir: PathBuf,
    ) {
        let row = stage_row(
            run_id,
            session_id,
            pipeline::Stage::Plan,
            settings,
            active_ref,
        );
        let run = SectionedRunSummary {
            id: run_id.to_owned(),
            session_id: session_id.to_owned(),
            prompt: prompt.to_owned(),
            status: SectionedRunStatus::Running,
            sections: vec![row.clone()],
            merged_output: String::new(),
            created_at_ms: now_ms(),
        };
        let summary = self.planner_workspace_summary(&context, &repo_dir).await;
        let planner_prompt = sectioned::planner_prompt(prompt, section_count, &summary);
        self.conv(ConvCmd::UpsertSectionedRun { run: run.clone() });
        self.persist_and_emit_section(row.clone()).await;
        self.emit_run(&run).await;
        self.section.runs.insert(run_id.to_owned(), run);
        self.section
            .git
            .insert(run_id.to_owned(), (git, repo_dir.clone()));
        self.section
            .contexts
            .insert(run_id.to_owned(), context.clone());
        self.section
            .pending
            .insert(run_id.to_owned(), VecDeque::new());
        let job = SectionJob {
            row,
            prompt: planner_prompt,
            worktree_dir: repo_dir,
            depends_on: Vec::new(),
            verify_cmd: None,
            inspect_only: true,
        };
        self.section.jobs.insert(job.row.id.clone(), job.clone());
        self.emit_notice(
            "sections",
            true,
            "Planner is splitting the turn into sections",
        )
        .await;
        self.spawn_section(job, &context, None).await;
    }

    /// Bounded workspace snapshot for the Planner prompt, via the same
    /// collector direct API turns use (host listing when guest is down).
    async fn planner_workspace_summary(
        &self,
        context: &SectionContext,
        repo_dir: &std::path::Path,
    ) -> String {
        let root_path = repo_dir
            .strip_prefix(context.git.workspace())
            .unwrap_or(repo_dir)
            .to_string_lossy()
            .trim_matches('/')
            .to_owned();
        let name = repo_dir
            .file_name()
            .map(|value| value.to_string_lossy().into_owned())
            .unwrap_or_else(|| root_path.clone());
        if root_path.is_empty() || root_path.eq_ignore_ascii_case("general") {
            return format!("Project: {name}");
        }
        let project = ProjectSummary {
            name,
            root_path,
            ..ProjectSummary::default()
        };
        let workspace = context.git.workspace().to_path_buf();
        match collect_workspace_context(Some(&context.launcher), &workspace, &project).await {
            Some(ctx) => render_workspace_block(&ctx, false, false),
            None => format!("Working directory: {}", context.git.guest_path(repo_dir)),
        }
    }

    /// The original deterministic Sectioned start, kept for runs with no
    /// Planner configured: bullet sections straight to approval/worktrees.
    #[allow(clippy::too_many_arguments)]
    async fn start_parallel_deterministic(
        &mut self,
        run_id: String,
        session_id: &str,
        prompt: &str,
        settings: &mesa_proto::SectionedSettings,
        exec_ref: &pipeline::ModelRef,
        context: SectionContext,
        git: GitContext,
        repo_dir: PathBuf,
        specs: Vec<sectioned::SectionSpec>,
    ) {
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
        self.section.runs.insert(run_id.clone(), run);
        self.section.git.insert(run_id.clone(), (git, repo_dir));
        self.section.contexts.insert(run_id.clone(), context);
        self.section.pending.insert(run_id.clone(), pending);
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
            fallback_specs: Vec::new(),
            section_count: 0,
            post_merge_review_started: false,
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
        self.section.runs.insert(run_id.to_owned(), run);
        self.section.git.insert(run_id.to_owned(), (git, repo_dir));
        self.section.contexts.insert(run_id.to_owned(), context);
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
        let Some(context) = self.section.contexts.get(run_id).cloned() else {
            return false;
        };
        let Some(row) = self.section.runs.get(run_id).and_then(|run| {
            run.sections
                .iter()
                .find(|row| row.status == SectionStatus::Pending)
                .cloned()
        }) else {
            return false;
        };
        let repo_dir = self
            .section
            .git
            .get(run_id)
            .map(|(_, dir)| dir.clone())
            .unwrap_or_default();
        let prompt = self.stage_prompt(run_id, &context, &row, &repo_dir).await;
        let inspect_only = matches!(
            stage_of_title(&row.title),
            pipeline::Stage::Plan | pipeline::Stage::Review
        );
        let job = SectionJob {
            row: row.clone(),
            prompt,
            worktree_dir: repo_dir,
            depends_on: Vec::new(),
            verify_cmd: None,
            inspect_only,
        };
        self.section.jobs.insert(row.id.clone(), job.clone());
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
            .section
            .runs
            .get(run_id)
            .map(|run| run.prompt.clone())
            .unwrap_or_default();
        match stage_of_title(&row.title) {
            pipeline::Stage::Plan => pipeline::planner_prompt(&run_prompt),
            pipeline::Stage::Execute => {
                let plan = self.section.runs.get(run_id).and_then(|run| {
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
                // Post-merge reviews (Sectioned pipeline) audit the merged
                // commits against the pre-merge checkpoint and every
                // section's verification output; sequential reviews audit
                // the executor's uncommitted diff in the main checkout.
                let post_merge = context.pipeline == OrchestratorPipeline::Sectioned;
                let diff = if post_merge {
                    self.post_merge_diff_text(run_id, context, repo_dir).await
                } else {
                    let git = context.git.clone();
                    let repo = repo_dir.to_path_buf();
                    tokio::task::spawn_blocking(move || worktree::bounded_diff_text(&git, &repo))
                        .await
                        .ok()
                        .and_then(Result::ok)
                        .unwrap_or_default()
                };
                if let Some(ctx) = self.section.contexts.get_mut(run_id) {
                    ctx.pending_hunks = diff.lines().map(str::to_owned).collect();
                }
                let verification = self
                    .section
                    .runs
                    .get(run_id)
                    .map(|run| {
                        run.sections
                            .iter()
                            .filter(|row| {
                                if post_merge {
                                    !(row.title.starts_with("Review")
                                        || row.title.starts_with("Plan"))
                                } else {
                                    row.title.starts_with("Execute") || row.title.starts_with("Fix")
                                }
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

    /// Diff the reviewer audits post-merge: the working tree (merged
    /// section commits plus any uncommitted Fix edits) against the
    /// pre-merge checkpoint saved at run start. Falls back to the plain
    /// working-tree diff when no checkpoint exists (read-only runs).
    async fn post_merge_diff_text(
        &self,
        run_id: &str,
        context: &SectionContext,
        repo_dir: &std::path::Path,
    ) -> String {
        let reference = format!("refs/mesa/pre-merge/{run_id}");
        let git = context.git.clone();
        let repo = repo_dir.to_path_buf();
        let merged = tokio::task::spawn_blocking(move || {
            git.run_capped(
                &repo,
                &["diff", "--no-color", "--unified=3", reference.as_str()],
                256 * 1024,
            )
        })
        .await;
        if let Ok(Ok(diff)) = merged {
            if !diff.trim().is_empty() {
                return diff;
            }
        }
        let git = context.git.clone();
        let repo = repo_dir.to_path_buf();
        tokio::task::spawn_blocking(move || worktree::bounded_diff_text(&git, &repo))
            .await
            .ok()
            .and_then(Result::ok)
            .unwrap_or_default()
    }

    /// Advance a sequential run after one stage row reached a terminal state.
    async fn finish_sequential_stage(
        &mut self,
        run_id: &str,
        section_id: &str,
        status: MessageStatus,
    ) {
        let Some(context) = self.section.contexts.get(run_id).cloned() else {
            return;
        };
        let title = self
            .section
            .runs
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
                    let Some(run) = self.section.runs.get_mut(run_id) else {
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

    /// Shared inputs for a finished Review row: its output, the fix-cycle
    /// bookkeeping, the Executor ref roles fall back to, the settings
    /// snapshot and the read-only flag. Roles without a slug fall back to
    /// the run's Executor ref (provider + model captured at start), never
    /// to whichever model the Reviewer itself happened to run on.
    #[allow(clippy::type_complexity)]
    fn review_inputs(
        &self,
        run_id: &str,
        section_id: &str,
    ) -> Option<(
        String,
        u32,
        u32,
        pipeline::ModelRef,
        mesa_proto::SectionedSettings,
        String,
        bool,
    )> {
        let context = self.section.contexts.get(run_id)?;
        let run = self.section.runs.get(run_id)?;
        let row = run.sections.iter().find(|row| row.id == section_id)?;
        Some((
            row.output.clone(),
            context.fix_cycle,
            context.max_fix_cycles,
            pipeline::ModelRef::new(&context.provider_id, &context.model),
            context.settings.clone(),
            run.session_id.clone(),
            context.read_only,
        ))
    }

    /// Append the next `Fix n` + `Review n+1` rows, hand the issues to
    /// the Fix stage and announce the cycle. Shared by the sequential
    /// auto-fix loop and the Sectioned post-merge loop; the caller spawns
    /// the Fix row next via `spawn_next_stage`.
    async fn append_fix_review_rows(
        &mut self,
        run_id: &str,
        session_id: &str,
        settings: &mesa_proto::SectionedSettings,
        active_ref: &pipeline::ModelRef,
        next_cycle: u32,
        issues: &[autofix::ReviewIssue],
    ) {
        if let Some(ctx) = self.section.contexts.get_mut(run_id) {
            ctx.fix_cycle = next_cycle;
            ctx.pending_issues = issues.to_vec();
        }
        let fix_ref = pipeline::resolve_role(settings, autofix::fix_role(settings), active_ref);
        let review_ref = pipeline::resolve_role(settings, pipeline::Role::Reviewer, active_ref);
        let mut fix_row = stage_row(run_id, session_id, pipeline::Stage::Fix, settings, &fix_ref);
        fix_row.title = format!("Fix {next_cycle}");
        let mut review_row = stage_row(
            run_id,
            session_id,
            pipeline::Stage::Review,
            settings,
            &review_ref,
        );
        review_row.title = format!("Review {}", next_cycle + 1);
        if let Some(run) = self.section.runs.get_mut(run_id) {
            run.sections.push(fix_row.clone());
            run.sections.push(review_row.clone());
        }
        self.persist_and_emit_section(fix_row).await;
        self.persist_and_emit_section(review_row).await;
        if let Some(run) = self.section.runs.get(run_id).cloned() {
            self.emit_run(&run).await;
        }
        self.emit_notice(
            "sections",
            false,
            format!(
                "Reviewer flagged {} issue(s) — auto-fix {next_cycle}",
                issues.len()
            ),
        )
        .await;
    }

    /// Apply the auto-fix loop decision after a Review stage finishes.
    async fn finish_review_stage(&mut self, run_id: &str, section_id: &str) {
        let Some((output, cycle, max_cycles, active_ref, settings, session_id, _)) =
            self.review_inputs(run_id, section_id)
        else {
            return;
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
        let issues = verdict.issues.clone();
        self.append_fix_review_rows(
            run_id,
            &session_id,
            &settings,
            &active_ref,
            next_cycle,
            &issues,
        )
        .await;
        self.spawn_next_stage(run_id).await;
    }

    /// Executor/Fix outputs plus the verdict summary, for `merged_output`.
    fn sequential_summary(&self, run_id: &str, verdict: &autofix::ReviewVerdict) -> String {
        let mut text = self
            .section
            .runs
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
            let Some(run) = self.section.runs.get_mut(run_id) else {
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
        self.section.runs.remove(run_id);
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
        // The caller reports a failure inline in the chat.
        matches!(saved, Ok(Ok(_)))
    }

    /// Approve a paused plan: flip to Running and create worktrees + waves.
    async fn approve_sectioned_run(&mut self, run_id: &str) {
        let status = self.section.runs.get(run_id).map(|run| run.status);
        let sequential = self
            .section
            .contexts
            .get(run_id)
            .is_some_and(|ctx| ctx.pipeline != OrchestratorPipeline::Sectioned);
        if sequential {
            if status != Some(SectionedRunStatus::AwaitingApproval) {
                self.emit_notice("sections", false, "Run is not awaiting approval")
                    .await;
                return;
            }
            if let Some(run) = self.section.runs.get_mut(run_id) {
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
            .section
            .pending
            .get(run_id)
            .is_some_and(|queue| !queue.is_empty());
        if !pending_left {
            let updated = {
                let Some(run) = self.section.runs.get_mut(run_id) else {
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
        if let Some(run) = self.section.runs.get_mut(run_id) {
            run.status = SectionedRunStatus::Running;
            let run = run.clone();
            self.conv(ConvCmd::UpsertSectionedRun { run: run.clone() });
            self.emit_run(&run).await;
        }
        self.begin_run_worktrees(run_id).await;
    }

    /// Whether a live run follows a sequential (non-Sectioned) pipeline.
    fn is_sequential(&self, run_id: &str) -> bool {
        self.section
            .contexts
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
            let Some(run) = self.section.runs.get_mut(run_id) else {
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
        if let Some(queue) = self.section.pending.get_mut(run_id) {
            for pending in queue.iter_mut() {
                if pending.row.id == section_id {
                    pending.row.title.clone_from(&title);
                    pending.spec.title = title.clone();
                    pending.spec.prompt = format!("{run_prompt}\n\nSection: {title}");
                }
            }
        }
        self.persist_and_emit_section(changed).await;
        if let Some(run) = self.section.runs.get(run_id).cloned() {
            self.emit_run(&run).await;
        }
    }

    /// Drop one section of a plan awaiting approval (row stays, cancelled,
    /// so worktree numbering for the surviving sections never shifts).
    async fn drop_section_plan(&mut self, run_id: &str, section_id: &str) {
        if self.is_sequential(run_id) {
            return;
        }
        if let Some(queue) = self.section.pending.get_mut(run_id) {
            queue.retain(|pending| pending.row.id != section_id);
        }
        let changed = {
            let Some(run) = self.section.runs.get_mut(run_id) else {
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
        if let Some(run) = self.section.runs.get(run_id).cloned() {
            self.emit_run(&run).await;
        }
    }

    /// Create isolated worktrees for every planned section, then start the
    /// first concurrency wave. Rows keep plan order (`sec-<n>` alignment).
    async fn begin_run_worktrees(&mut self, run_id: &str) {
        let Some((git, repo_dir)) = self.section.git.get(run_id).cloned() else {
            return;
        };
        let pending: Vec<PendingSection> = self
            .section
            .pending
            .remove(run_id)
            .map(|queue| queue.into_iter().collect())
            .unwrap_or_default();
        let mut jobs: VecDeque<SectionJob> = VecDeque::new();
        // Read-only safety switch: no worktrees; sections run in the
        // main checkout and are never merged.
        let read_only = self
            .section
            .contexts
            .get(run_id)
            .is_some_and(|ctx| ctx.read_only);
        for pending in pending {
            let number = self
                .section
                .runs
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
                    depends_on: pending.depends_on,
                    verify_cmd: pending.verify_cmd,
                    inspect_only: false,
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
                    depends_on: pending.depends_on,
                    verify_cmd: pending.verify_cmd,
                    inspect_only: false,
                });
            } else if let Some(run) = self.section.runs.get_mut(run_id) {
                if let Some(row) = run.sections.iter_mut().find(|row| row.id == pending.row.id) {
                    row.status = SectionStatus::Failed;
                    row.error = "could not create worktree".to_owned();
                }
            }
        }
        if let Some(run) = self.section.runs.get(run_id).cloned() {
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
        self.section.ready.insert(run_id.to_owned(), jobs);
        self.spawn_wave(run_id).await;
    }

    /// Fail a run whose worktrees could not be created (never leave it live).
    async fn fail_run_without_jobs(&mut self, run_id: &str) {
        if let Some(mut run) = self.section.runs.remove(run_id) {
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
    ///
    /// Planner `depends_on` gates eligibility: a job spawns only once
    /// every prerequisite section completed, and a job whose prerequisite
    /// reached a non-completed terminal state is failed without spawning
    /// (cascading through `finalize_if_complete`).
    async fn spawn_wave(&mut self, run_id: &str) {
        let Some(context) = self.section.contexts.get(run_id).cloned() else {
            return;
        };
        self.fail_dependency_blocked(run_id).await;
        let limit = pipeline::parallel_limit(&context.settings) as usize;
        loop {
            let running = self
                .section
                .runs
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
            let Some(job) = self.pop_eligible_job(run_id) else {
                return;
            };
            let job = self.with_dependency_context(run_id, job);
            self.section.jobs.insert(job.row.id.clone(), job.clone());
            self.spawn_section(job, &context, None).await;
        }
    }

    /// Pop the first queued job whose dependencies all completed.
    fn pop_eligible_job(&mut self, run_id: &str) -> Option<SectionJob> {
        let completed: HashSet<String> = self
            .section
            .runs
            .get(run_id)
            .map(|run| {
                run.sections
                    .iter()
                    .filter(|row| row.status == SectionStatus::Completed)
                    .map(|row| row.id.clone())
                    .collect()
            })
            .unwrap_or_default();
        let queue = self.section.ready.get_mut(run_id)?;
        let position = queue
            .iter()
            .position(|job| job.depends_on.iter().all(|dep| completed.contains(dep)))?;
        queue.remove(position)
    }

    /// Fail queued jobs whose prerequisite finished without completing,
    /// so dependent sections can never deadlock the run.
    async fn fail_dependency_blocked(&mut self, run_id: &str) {
        let blocked: Vec<String> = {
            let Some(run) = self.section.runs.get(run_id) else {
                return;
            };
            let Some(queue) = self.section.ready.get(run_id) else {
                return;
            };
            queue
                .iter()
                .filter(|job| {
                    job.depends_on.iter().any(|dep| {
                        run.sections.iter().any(|row| {
                            &row.id == dep
                                && matches!(
                                    row.status,
                                    SectionStatus::Failed | SectionStatus::Cancelled
                                )
                        })
                    })
                })
                .map(|job| job.row.id.clone())
                .collect()
        };
        for section_id in blocked {
            if let Some(queue) = self.section.ready.get_mut(run_id) {
                queue.retain(|job| job.row.id != section_id);
            }
            let changed = {
                let Some(run) = self.section.runs.get_mut(run_id) else {
                    continue;
                };
                let Some(row) = run.sections.iter_mut().find(|row| row.id == section_id) else {
                    continue;
                };
                row.status = SectionStatus::Failed;
                row.error = "A section it depends on did not complete".to_owned();
                row.clone()
            };
            self.persist_and_emit_section(changed).await;
        }
    }

    /// Append completed prerequisite outputs to a dependent section's
    /// prompt: its worktree branched from pre-run HEAD, so the summaries
    /// are how it learns what its prerequisites produced.
    fn with_dependency_context(&self, run_id: &str, mut job: SectionJob) -> SectionJob {
        if job.depends_on.is_empty() {
            return job;
        }
        let Some(run) = self.section.runs.get(run_id) else {
            return job;
        };
        let mut notes = String::from("\n\nPrerequisite sections have completed:\n");
        for dep in &job.depends_on {
            if let Some(row) = run.sections.iter().find(|row| &row.id == dep) {
                let output: String = row.output.chars().take(2_000).collect();
                notes.push_str(&format!("\n## {}\n{output}\n", row.title));
            }
        }
        job.prompt.push_str(&notes);
        job
    }

    /// Respawn a quota-failed section once on the quota-fallback model.
    async fn try_section_fallback(&mut self, run_id: &str, section_id: &str, error: &str) -> bool {
        if !pipeline::is_quota_error(error) {
            return false;
        }
        if self.section.fallback_used.contains(section_id) {
            return false;
        }
        let (Some(job), Some(context)) = (
            self.section.jobs.get(section_id).cloned(),
            self.section.contexts.get(run_id).cloned(),
        ) else {
            return false;
        };
        let current = pipeline::ModelRef::new(&job.row.provider_id, &job.row.model_id);
        let Some(fallback) = pipeline::resolve_quota_fallback(&context.settings, &current, false)
        else {
            return false;
        };
        self.section.fallback_used.insert(section_id.to_owned());
        if let Some(run) = self.section.runs.get_mut(run_id) {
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
        self.section.forget_run(run_id);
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
        // executor sections get the Planner's verify_cmd when present,
        // else the deterministic verification hint.
        let prompt = if job.inspect_only
            || job.row.title.starts_with("Plan")
            || job.row.title.starts_with("Review")
        {
            job.prompt.clone()
        } else if let Some(cmd) = job
            .verify_cmd
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
        {
            format!("{}\n\nVerify with: {cmd}", job.prompt)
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
                self.spawn_section_api(&job, context, model_ref, prompt, token)
                    .await;
                return;
            }
            pipeline::Dispatch::Harness(id) => id,
        };
        let stage_permission_mode = if job.inspect_only
            || (context.pipeline != OrchestratorPipeline::Sectioned
                && (job.row.title.starts_with("Plan") || job.row.title.starts_with("Review")))
        {
            "plan".to_owned()
        } else {
            context.permission_mode.clone()
        };
        let stage_plan = job.inspect_only
            || context.read_only
            || crate::harness::effective_perm_mode(&stage_permission_mode, false)
                == Some(crate::harness::PermMode::Plan);
        let stage_tx = if harness_id == HarnessId::Claude
            && crate::harness::effective_perm_mode(&stage_permission_mode, context.read_only)
                != Some(crate::harness::PermMode::Auto)
        {
            Some(self.permission_tx())
        } else {
            None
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
            model: model_ref.model.clone(),
            // Planner/Reviewer stages only inspect: they always run in
            // plan mode, never with the Executor's write permission. The
            // explicit `inspect_only` flag covers the Sectioned pipeline's
            // Planner stage and post-merge Review rows; sequential stages
            // keep the title-prefix rule. (Parallel executor sections are
            // work even when a title happens to start with "Plan".)
            permission_mode: stage_permission_mode,
            read_only: context.read_only,
            resume: None,
            extra_env: crate::git::github_env(self.shared.provider_key("git_pat").as_deref()),
            permission_tx: stage_tx,
            chat_session_id: context.session_id.clone(),
            source_label: format!("Orchestrator · {}", job.row.title),
            plan_mode: stage_plan,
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
        // API roles get Mesa's PRoot tool loop scoped to the stage's
        // checkout/worktree, exactly like a direct-API chat turn: without
        // tools an Executor/Fixer could only describe changes, never make
        // them. Plan/Review stages and global Read-only get the read-only set.
        let (tool_set, tool_workspace) = self.section_api_tools(job, context);
        let mut request = GenerationRequest {
            provider_id,
            base_url: provider.base_url.clone(),
            api_key: self
                .shared
                .provider_key(&model_ref.provider_id)
                .unwrap_or_default(),
            model: model_ref.model.clone(),
            thinking: ThinkingLevel::default(),
            turns: vec![ChatTurn::new(MessageRole::User, prompt)],
            session_id: context.session_id.clone(),
            extra_headers: Vec::new(),
            attachments: Vec::new(),
            tool_set,
            auto_continue_limit: crate::provider::tool_loop::DEFAULT_AUTO_CONTINUE_LIMIT,
            quota: self.quota_settings.clone(),
        };
        let local_llm = self.prepare_local_llm(&mut request);
        let generation = GenerationJob {
            message_id: job.row.id.clone(),
            request,
            client: self.http_client(),
            token,
            events: self.gen_tx.clone(),
            tool_workspace,
            pilot: None,
            local_llm,
        };
        tokio::spawn(run_generation(generation));
    }

    /// Builtin tool set + workspace for one API-routed stage, confined to
    /// the stage's checkout (sequential stages) or section worktree.
    fn section_api_tools(
        &self,
        job: &SectionJob,
        context: &SectionContext,
    ) -> (Option<ToolSet>, Option<ToolWorkspace>) {
        let inspect_only = job.inspect_only
            || (context.pipeline != OrchestratorPipeline::Sectioned
                && (job.row.title.starts_with("Plan") || job.row.title.starts_with("Review")));
        let mut set = if inspect_only || context.read_only {
            ToolSet::read_only()
        } else {
            ToolSet::writable()
        };
        set.tool_output_cap_bytes = self.quota_settings.tool_output_cap_bytes as usize;
        set.gen_tag = Some(job.row.id.clone());
        let workspace = context.git.workspace().to_path_buf();
        let root_path = job
            .worktree_dir
            .strip_prefix(&workspace)
            .unwrap_or(&job.worktree_dir)
            .to_string_lossy()
            .trim_matches('/')
            .to_owned();
        let tool_workspace = ToolWorkspace {
            workspace,
            root_path,
            launcher: Some(context.launcher.clone()),
            extra_env: crate::git::github_env(self.shared.provider_key("git_pat").as_deref()),
        };
        (Some(set), Some(tool_workspace))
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
            .section
            .jobs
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
        if let Some(run) = self.section.runs.get_mut(run_id) {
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
        // The Sectioned Planner stage turns into the section plan (or
        // its deterministic fallback); post-merge Review/Fix rows drive
        // the review loop instead of the worktree wave machinery.
        if self.is_sectioned_planner(run_id, section_id) {
            self.finish_planner_stage(run_id, section_id, status).await;
            return;
        }
        if self.is_post_merge_stage(run_id, section_id) {
            self.finish_post_merge_stage(run_id, section_id, status)
                .await;
            return;
        }
        let sequential = self
            .section
            .contexts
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

    /// Whether this row is the Sectioned pipeline's Planner stage.
    fn is_sectioned_planner(&self, run_id: &str, section_id: &str) -> bool {
        let sectioned = self
            .section
            .contexts
            .get(run_id)
            .is_some_and(|ctx| ctx.pipeline == OrchestratorPipeline::Sectioned);
        let inspect = self
            .section
            .jobs
            .get(section_id)
            .is_some_and(|job| job.inspect_only);
        let titled = self
            .section
            .runs
            .get(run_id)
            .and_then(|run| run.sections.iter().find(|row| row.id == section_id))
            .is_some_and(|row| row.title == "Plan");
        sectioned && inspect && titled
    }

    /// Whether this row is a post-merge Review/Fix stage of a Sectioned run.
    fn is_post_merge_stage(&self, run_id: &str, section_id: &str) -> bool {
        let started = self.section.contexts.get(run_id).is_some_and(|ctx| {
            ctx.pipeline == OrchestratorPipeline::Sectioned && ctx.post_merge_review_started
        });
        let stage_row = self
            .section
            .runs
            .get(run_id)
            .and_then(|run| run.sections.iter().find(|row| row.id == section_id))
            .is_some_and(|row| row.title.starts_with("Review") || row.title.starts_with("Fix"));
        started && stage_row
    }

    /// Turn the Planner stage's terminal event into section rows: the
    /// parsed JSON plan when usable, otherwise the deterministic split.
    /// Cancellation aborts the run instead of falling back.
    async fn finish_planner_stage(
        &mut self,
        run_id: &str,
        section_id: &str,
        status: MessageStatus,
    ) {
        if status == MessageStatus::Cancelled {
            self.cancel_run(run_id).await;
            return;
        }
        let Some(context) = self.section.contexts.get(run_id).cloned() else {
            return;
        };
        let Some(run) = self.section.runs.get(run_id).cloned() else {
            return;
        };
        let output = run
            .sections
            .iter()
            .find(|row| row.id == section_id)
            .map(|row| row.output.clone())
            .unwrap_or_default();
        let planned = if status == MessageStatus::Complete {
            sectioned::parse_planner_sections(&output, context.section_count)
        } else {
            None
        };
        let (sections, pending) = match planned {
            Some(planned) => {
                self.emit_notice(
                    "sections",
                    true,
                    format!("Planner split the turn into {} section(s)", planned.len()),
                )
                .await;
                planned_sections_and_pending(
                    run_id,
                    &run.session_id,
                    &context.provider_id,
                    &context.model,
                    &planned,
                )
            }
            None => {
                self.emit_notice(
                    "sections",
                    false,
                    "Planner output could not be used — fell back to the deterministic split",
                )
                .await;
                sections_and_pending(
                    run_id,
                    &run.session_id,
                    &context.provider_id,
                    &context.model,
                    context.fallback_specs.clone(),
                )
            }
        };
        self.install_section_plan(run_id, sections, pending).await;
    }

    /// Replace the Planner row with the planned section rows, persist,
    /// then either pause for approval or create the worktrees.
    async fn install_section_plan(
        &mut self,
        run_id: &str,
        sections: Vec<SectionSummary>,
        pending: VecDeque<PendingSection>,
    ) {
        let updated = {
            let Some(context) = self.section.contexts.get(run_id).cloned() else {
                return;
            };
            let Some(run) = self.section.runs.get_mut(run_id) else {
                return;
            };
            run.sections = sections;
            run.status = if pipeline::pauses_for_approval(context.pipeline, context.auto_run) {
                SectionedRunStatus::AwaitingApproval
            } else {
                SectionedRunStatus::Running
            };
            run.clone()
        };
        let awaiting = updated.status == SectionedRunStatus::AwaitingApproval;
        self.conv(ConvCmd::UpsertSectionedRun {
            run: updated.clone(),
        });
        for section in &updated.sections {
            self.persist_and_emit_section(section.clone()).await;
        }
        self.emit_run(&updated).await;
        self.section.pending.insert(run_id.to_owned(), pending);
        if awaiting {
            self.emit_notice(
                "sections",
                true,
                "Plan ready — review sections, then Approve & Run",
            )
            .await;
        } else {
            self.begin_run_worktrees(run_id).await;
        }
    }

    /// Advance a post-merge Review/Fix row of a Sectioned run.
    async fn finish_post_merge_stage(
        &mut self,
        run_id: &str,
        section_id: &str,
        status: MessageStatus,
    ) {
        if status == MessageStatus::Cancelled {
            self.cancel_run(run_id).await;
            return;
        }
        if status != MessageStatus::Complete {
            self.finish_parallel_run(run_id, SectionedRunStatus::Failed, None)
                .await;
            return;
        }
        let title = self
            .section
            .runs
            .get(run_id)
            .and_then(|run| run.sections.iter().find(|row| row.id == section_id))
            .map(|row| row.title.clone())
            .unwrap_or_default();
        match stage_of_title(&title) {
            pipeline::Stage::Review => self.finish_post_merge_review(run_id, section_id).await,
            pipeline::Stage::Fix => {
                if !self.spawn_next_stage(run_id).await {
                    self.finish_parallel_run(run_id, SectionedRunStatus::Failed, None)
                        .await;
                }
            }
            _ => {}
        }
    }

    /// Post-merge auto-fix decision, sharing `finish_review_stage`'s
    /// inputs and row appending. Read-only runs keep the review but
    /// never fix (the cycle cap is forced to zero).
    async fn finish_post_merge_review(&mut self, run_id: &str, section_id: &str) {
        let Some((output, cycle, max_cycles, active_ref, settings, session_id, read_only)) =
            self.review_inputs(run_id, section_id)
        else {
            return;
        };
        let verdict = autofix::parse_verdict(&output);
        let cap = if read_only { 0 } else { max_cycles };
        if autofix::next_after_review(&verdict, cycle, cap) != pipeline::Stage::Fix {
            let status = if verdict.pass && self.all_non_review_completed(run_id) {
                SectionedRunStatus::Completed
            } else {
                SectionedRunStatus::Failed
            };
            let merged = self.post_merge_summary(run_id, &verdict);
            self.finish_parallel_run(run_id, status, Some(merged)).await;
            return;
        }
        let next_cycle = cycle + 1;
        let issues = verdict.issues.clone();
        self.append_fix_review_rows(
            run_id,
            &session_id,
            &settings,
            &active_ref,
            next_cycle,
            &issues,
        )
        .await;
        self.spawn_next_stage(run_id).await;
    }

    /// Whether every non-Review section (executors and fixes) completed.
    fn all_non_review_completed(&self, run_id: &str) -> bool {
        self.section.runs.get(run_id).is_some_and(|run| {
            run.sections
                .iter()
                .filter(|row| !row.title.starts_with("Review"))
                .all(|row| row.status == SectionStatus::Completed)
        })
    }

    /// Executor/Fix outputs plus the verdict summary, for `merged_output`.
    fn post_merge_summary(&self, run_id: &str, verdict: &autofix::ReviewVerdict) -> String {
        let sections: Vec<SectionSummary> = self
            .section
            .runs
            .get(run_id)
            .map(|run| {
                run.sections
                    .iter()
                    .filter(|row| !row.title.starts_with("Review"))
                    .cloned()
                    .collect()
            })
            .unwrap_or_default();
        let mut text = sectioned::merge_sections(&sections);
        if !text.is_empty() {
            text.push_str("\n\n");
        }
        text.push_str(&verdict.summary());
        text
    }

    /// Terminal transition for a parallel (Sectioned) run: persist, emit,
    /// clean up. Shared by the plain, conflict-resolved and post-merge
    /// review finish paths.
    async fn finish_parallel_run(
        &mut self,
        run_id: &str,
        status: SectionedRunStatus,
        merged_output: Option<String>,
    ) {
        let final_run = {
            let Some(run) = self.section.runs.get_mut(run_id) else {
                return;
            };
            run.status = status;
            run.merged_output = match merged_output {
                Some(text) => text,
                None => sectioned::merge_sections(&run.sections),
            };
            run.clone()
        };
        self.conv(ConvCmd::UpsertSectionedRun {
            run: final_run.clone(),
        });
        self.emit_run(&final_run).await;
        self.section.runs.remove(run_id);
        self.forget_run(run_id);
        self.emit_notice(
            "sections",
            status == SectionedRunStatus::Completed,
            "Sectioned turn finished",
        )
        .await;
        self.send_app_snapshot().await;
        self.drain_session(&final_run.session_id).await;
    }

    /// After a successful merge: run the post-merge Reviewer (and the
    /// auto-fix loop via `finish_post_merge_stage`) when enabled, else
    /// finish the run terminally. Read-only runs skip the merge but
    /// still reach this gate and keep their review.
    async fn complete_after_merge(&mut self, run_id: &str) {
        let review_enabled = self.section.contexts.get(run_id).is_some_and(|ctx| {
            autofix::post_merge_review_enabled(&ctx.settings) && !ctx.post_merge_review_started
        });
        if review_enabled {
            self.begin_post_merge_review(run_id).await;
            return;
        }
        let all_ok = self.section.runs.get(run_id).is_some_and(|run| {
            run.sections
                .iter()
                .all(|row| row.status == SectionStatus::Completed)
        });
        let status = if all_ok {
            SectionedRunStatus::Completed
        } else {
            SectionedRunStatus::Failed
        };
        self.finish_parallel_run(run_id, status, None).await;
    }

    /// Append the first post-merge Review row and spawn it on the merged
    /// target branch (main checkout) through the sequential driver.
    async fn begin_post_merge_review(&mut self, run_id: &str) {
        let Some(context) = self.section.contexts.get(run_id).cloned() else {
            return;
        };
        if context.post_merge_review_started {
            return;
        }
        let Some(session_id) = self
            .section
            .runs
            .get(run_id)
            .map(|run| run.session_id.clone())
        else {
            return;
        };
        if let Some(ctx) = self.section.contexts.get_mut(run_id) {
            ctx.post_merge_review_started = true;
        }
        let active_ref = pipeline::ModelRef::new(&context.provider_id, &context.model);
        let mut review_row = stage_row(
            run_id,
            &session_id,
            pipeline::Stage::Review,
            &context.settings,
            &active_ref,
        );
        review_row.title = "Review 1".to_owned();
        if let Some(run) = self.section.runs.get_mut(run_id) {
            run.sections.push(review_row.clone());
        }
        self.persist_and_emit_section(review_row).await;
        if let Some(run) = self.section.runs.get(run_id).cloned() {
            self.emit_run(&run).await;
        }
        let notice = if context.read_only {
            "Reviewer is auditing the finished sections"
        } else {
            "Merged — reviewer is auditing the result"
        };
        self.emit_notice("sections", true, notice).await;
        self.spawn_next_stage(run_id).await;
    }

    /// Merge one finished section and refresh its row from the actor state.
    async fn finalize_if_complete(&mut self, run_id: &str) {
        // Once post-merge stages exist they finish through
        // `finish_post_merge_stage`; never re-merge for them.
        if self
            .section
            .contexts
            .get(run_id)
            .is_some_and(|ctx| ctx.post_merge_review_started)
        {
            return;
        }
        let done = self
            .section
            .runs
            .get(run_id)
            .is_some_and(|run| sectioned::all_terminal(&run.sections));
        if !done
            || self
                .section
                .runs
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
        self.complete_after_merge(run_id).await;
    }

    /// Finish the one-shot AI resolver for one conflicted section.
    ///
    /// The stored resolver prompt is consumed either way, so the action
    /// can never loop: success retries the merge once, failure restores
    /// the conflict-failed row for manual retry/drop in the sheet.
    async fn finish_resolver(&mut self, run_id: &str, section_id: &str, status: MessageStatus) {
        if let Some(job) = self.section.jobs.get_mut(section_id) {
            job.prompt.clear();
        }
        if status != MessageStatus::Complete {
            if let Some(changed) = self.section.runs.get_mut(run_id).and_then(|run| {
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
            if let Some(run) = self.section.runs.get(run_id).cloned() {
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
        let (git, repo_dir) = self.section.git.get(run_id).cloned()?;
        let (index, title) = self.section.runs.get(run_id).and_then(|run| {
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
                let run = self.section.runs.get_mut(run_id)?;
                let row = run.sections.iter_mut().find(|row| row.id == section_id)?;
                row.status = SectionStatus::Completed;
                row.error.clear();
                Some(row.clone())
            }
        }
    }

    /// Finalize a run whose conflicts were resolved (completed or
    /// failed), through the same post-merge review gate as a clean merge.
    async fn finalize_resolved_run(&mut self, run_id: &str) {
        self.complete_after_merge(run_id).await;
    }

    /// Merge completed section branches one at a time with token-free git.
    async fn merge_completed_sections(&mut self, run_id: &str) {
        // Read-only runs skip worktrees and merges entirely.
        if self
            .section
            .contexts
            .get(run_id)
            .is_some_and(|ctx| ctx.read_only)
        {
            return;
        }
        let Some((git, repo_dir)) = self.section.git.get(run_id).cloned() else {
            return;
        };
        let ready: Vec<(u32, String, String)> = self
            .section
            .runs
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
        let index = self.section.runs.get(run_id).and_then(|run| {
            run.sections
                .iter()
                .position(|row| row.id == section_id)
                .map(|index| index as u32 + 1)
        });
        if let (Some(index), Some(job)) = (index, self.section.jobs.get_mut(section_id)) {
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
        if let Some(run) = self.section.runs.get_mut(run_id) {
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
        self.section.runs.get(run_id).is_some_and(|run| {
            run.sections.iter().any(|row| {
                row.status == SectionStatus::Failed && row.error.starts_with("merge conflict")
            })
        })
    }

    /// Park a conflicted run as Failed (kept in memory) for the sheet controls.
    async fn hold_for_conflict_resolution(&mut self, run_id: &str) {
        let held = {
            let Some(run) = self.section.runs.get_mut(run_id) else {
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
        if !self.section.git.contains_key(run_id) {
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
                let Some(run) = self.section.runs.get_mut(run_id) else {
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
            if let Some(run) = self.section.runs.get(run_id).cloned() {
                self.emit_run(&run).await;
            }
            return;
        }
        self.finalize_resolved_run(run_id).await;
    }

    /// Spawn the stored one-shot resolver prompt on the Fixer/Executor role.
    async fn spawn_conflict_resolver(&mut self, run_id: &str, section_id: &str) {
        let Some(job) = self.section.jobs.get(section_id).cloned() else {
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
        let Some(context) = self.section.contexts.get(run_id).cloned() else {
            return;
        };
        let settings = self.section.settings.clone();
        let active = pipeline::ModelRef::new(&job.row.provider_id, &job.row.model_id);
        let fixer = pipeline::resolve_role(&settings, autofix::fix_role(&settings), &active);
        self.spawn_section(job, &context, Some(fixer)).await;
    }

    /// Cancel only the sections of this run, leaving sibling waves untouched.
    async fn cancel_run(&mut self, run_id: &str) {
        let ids: Vec<String> = self
            .section
            .runs
            .get(run_id)
            .map(|run| run.sections.iter().map(|row| row.id.clone()).collect())
            .unwrap_or_default();
        for id in ids {
            if let Some(gen) = self.gens.get(&id) {
                gen.token.cancel();
            }
        }
        let updated = {
            let Some(run) = self.section.runs.get_mut(run_id) else {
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
        self.section.runs.remove(run_id);
        self.forget_run(run_id);
        self.send_app_snapshot().await;
    }

    /// Best-effort removal of a cancelled run's worktrees and branches.
    async fn cleanup_run_worktrees(&mut self, run_id: &str, section_count: usize) {
        let Some((git, repo_dir)) = self.section.git.get(run_id).cloned() else {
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
        let run = self.section.runs.get_mut(run_id)?;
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
    let ordered = if ordered.len() == planned.len() {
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
        let depends_on = planned_section
            .depends_on
            .iter()
            .filter_map(|dep| rows_by_planner.get(dep))
            .map(|dep_row| dep_row.id.clone())
            .collect();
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

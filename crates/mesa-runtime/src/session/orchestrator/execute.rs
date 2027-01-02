//! Run start, wave scheduling, section spawning, events and cancel.

use super::*;

impl Session {
    /// Dispatch sectioned-run control bodies.
    pub(in crate::session) async fn on_section_command(&mut self, body: ClientBody) {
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
            ClientBody::CancelSectionedRun { run_id } => {
                if run_id.starts_with("v3run") {
                    self.shared.agents().cancel_run(&run_id);
                } else {
                    self.cancel_run(&run_id).await;
                }
            }
            ClientBody::SetSectionedSettings { settings } => {
                let settings = settings.normalized();
                let mcp_changed = self.section.settings.enabled != settings.enabled
                    || self.section.settings.research_mode != settings.research_mode;
                self.section.settings = settings.clone();
                let value_json = serde_json::to_string(&settings).unwrap_or_default();
                self.conv(ConvCmd::SetSectionedSettings(settings));
                if mcp_changed {
                    self.sync_mcp_configs().await;
                }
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
    pub(in crate::session) async fn start_run(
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
            text_only,
        } = preflight;
        let mut settings = self.section.settings.clone();
        if text_only {
            settings.read_only = true;
        }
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
        let context = self.section_context(&settings, &exec_ref, launcher, session_id, &git);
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
    pub(super) async fn run_preflight(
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
        let project = self.active_project_dir().await;
        let specs = sectioned::split_sections(prompt, section_count);
        if specs.is_empty() {
            return Err("Nothing to split into sections — write a task first.");
        }
        let git = GitContext::new(launcher.clone(), self.shared.workspace_root());
        let text_only = project.is_none();
        let repo_dir = match project {
            Some(project) => git.workspace().join(project),
            None => ensure_scratch_repo(&launcher, git.workspace()).await?,
        };
        if !text_only && !has_project_files(&repo_dir) {
            return Err(NOT_DOWNLOADED);
        }
        if !text_only && !repo_dir.join(".git").is_dir() {
            return Err(NOT_A_REPO);
        }
        Ok(RunPreflight {
            launcher,
            specs,
            git,
            repo_dir,
            text_only,
        })
    }

    /// Show a run that could not start inline in the chat: the prompt plus
    /// a failed card naming the reason, persisted like any other run. A
    /// send — especially the first one, which just created the chat —
    /// never lands in an empty conversation with only a transient notice.
    pub(super) async fn fail_run_inline(&self, session_id: &str, prompt: &str, reason: &str) {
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
    pub(super) async fn start_parallel_run(
        &mut self,
        prep: RunPrep,
        session_id: &str,
        prompt: &str,
    ) {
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

    /// The original deterministic Sectioned start, kept for runs with no
    /// Planner configured: bullet sections straight to approval/worktrees.
    #[allow(clippy::too_many_arguments)]
    pub(super) async fn start_parallel_deterministic(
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
        let prior = self
            .prior_chat_context(session_id, &exec_ref.provider_id, None, None)
            .await;
        let specs = if prior.is_empty() {
            specs
        } else {
            specs
                .into_iter()
                .map(|mut spec| {
                    spec.prompt = format!("{prior}\n\n[Current task]\n{}", spec.prompt);
                    spec
                })
                .collect()
        };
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
    pub(super) fn section_context(
        &self,
        settings: &mesa_proto::SectionedSettings,
        exec_ref: &pipeline::ModelRef,
        launcher: crate::shell::ShellLauncher,
        session_id: &str,
        git: &GitContext,
    ) -> SectionContext {
        SectionContext {
            provider_id: exec_ref.provider_id.clone(),
            model: exec_ref.model.clone(),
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
            added: Vec::new(),
        }
    }

    /// Start a sequential pipeline (Executor+Review, Planner+Executor,
    /// Planner+Executor+Reviewer): one row per stage, run in order inside
    /// the project checkout. Approval pauses after the Plan stage.
    #[allow(clippy::too_many_arguments)]
    pub(super) async fn start_sequential_run(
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
        self.spawn_next_stage_with_arm(run_id, true).await;
    }

    /// Spawn the first pending stage row of a sequential run, if any.
    pub(super) async fn spawn_next_stage(&mut self, run_id: &str) -> bool {
        self.spawn_next_stage_with_arm(run_id, false).await
    }

    /// [`Self::spawn_next_stage`], allowing bridge re-arming only for an
    /// explicit user-initiated start or approval.
    async fn spawn_next_stage_with_arm(&mut self, run_id: &str, allow_pilot_arm: bool) -> bool {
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
        self.spawn_section_with_arm(job, &context, None, allow_pilot_arm)
            .await;
        true
    }

    /// Build the prompt for one sequential stage row.
    pub(super) async fn stage_prompt(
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
        let prior = self
            .prior_chat_context(&context.session_id, &row.provider_id, None, None)
            .await;
        let task_prompt = if prior.is_empty() {
            run_prompt
        } else {
            format!("{prior}\n\n[Current task]\n{run_prompt}")
        };
        match stage_of_title(&row.title) {
            pipeline::Stage::Plan => pipeline::planner_prompt(&task_prompt),
            pipeline::Stage::Execute => {
                let plan = self.section.runs.get(run_id).and_then(|run| {
                    run.sections
                        .iter()
                        .find(|row| stage_of_title(&row.title) == pipeline::Stage::Plan)
                        .map(|row| row.output.clone())
                });
                pipeline::executor_prompt(&task_prompt, plan.as_deref())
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
                    ctx.pending_hunks = autofix::file_hunks(&diff);
                }
                let verification = self
                    .section
                    .runs
                    .get(run_id)
                    .map(|run| {
                        run.sections
                            .iter()
                            .filter(|row| {
                                let stage = stage_of_title(&row.title);
                                if post_merge {
                                    !matches!(
                                        stage,
                                        pipeline::Stage::Review | pipeline::Stage::Plan
                                    )
                                } else {
                                    matches!(stage, pipeline::Stage::Execute | pipeline::Stage::Fix)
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
                autofix::review_prompt(&task_prompt, &shown, &verification)
            }
            _ => task_prompt,
        }
    }

    /// Approve a paused plan: flip to Running and create worktrees + waves.
    pub(super) async fn approve_sectioned_run(&mut self, run_id: &str) {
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
            self.spawn_next_stage_with_arm(run_id, true).await;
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
        self.begin_run_worktrees_with_arm(run_id, true).await;
    }

    /// Whether a live run follows a sequential (non-Sectioned) pipeline.
    pub(super) fn is_sequential(&self, run_id: &str) -> bool {
        self.section
            .contexts
            .get(run_id)
            .is_some_and(|ctx| ctx.pipeline != OrchestratorPipeline::Sectioned)
    }

    /// Create isolated worktrees for every planned section, then start the
    /// first concurrency wave. Rows keep plan order (`sec-<n>` alignment).
    pub(super) async fn begin_run_worktrees(&mut self, run_id: &str) {
        self.begin_run_worktrees_with_arm(run_id, false).await;
    }

    async fn begin_run_worktrees_with_arm(&mut self, run_id: &str, allow_pilot_arm: bool) {
        // Worktree creation precedes the first section slot, so hold the
        // keep-alive across setup and hand it to spawn_wave without a gap.
        self.keepalive_begin();
        let result = self
            .begin_run_worktrees_inner(run_id, allow_pilot_arm)
            .await;
        self.keepalive_end();
        result
    }

    async fn begin_run_worktrees_inner(&mut self, run_id: &str, allow_pilot_arm: bool) {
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
        self.spawn_wave_with_arm(run_id, allow_pilot_arm).await;
    }

    /// Fail a run whose worktrees could not be created (never leave it live).
    pub(super) async fn fail_run_without_jobs(&mut self, run_id: &str) {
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
    pub(super) async fn spawn_wave(&mut self, run_id: &str) {
        self.spawn_wave_with_arm(run_id, false).await;
    }

    async fn spawn_wave_with_arm(&mut self, run_id: &str, allow_pilot_arm: bool) {
        let Some(context) = self.section.contexts.get(run_id).cloned() else {
            return;
        };
        self.fail_dependency_blocked(run_id).await;
        let limit = pipeline::parallel_limit(&context.settings) as usize;
        let mut first = true;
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
            let taken_in = self.take_in_prerequisites(run_id, &job).await;
            let job = self.with_dependency_context(run_id, job, &taken_in);
            self.section.jobs.insert(job.row.id.clone(), job.clone());
            self.spawn_section_with_arm(job, &context, None, allow_pilot_arm && first)
                .await;
            first = false;
        }
    }

    /// Pop the first queued job whose dependencies all completed.
    pub(super) fn pop_eligible_job(&mut self, run_id: &str) -> Option<SectionJob> {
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
    pub(super) async fn fail_dependency_blocked(&mut self, run_id: &str) {
        // Each round may block the sections that wait for the ones it failed.
        while self.fail_next_blocked(run_id).await {}
    }

    async fn fail_next_blocked(&mut self, run_id: &str) -> bool {
        let blocked: Vec<String> = {
            let Some(run) = self.section.runs.get(run_id) else {
                return false;
            };
            let Some(queue) = self.section.ready.get(run_id) else {
                return false;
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
        let found = !blocked.is_empty();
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
        found
    }

    /// Bring the changes of a section's prerequisites into its worktree, which
    /// was created before they existed. Returns the row ids whose changes are in.
    async fn take_in_prerequisites(&self, run_id: &str, job: &SectionJob) -> HashSet<String> {
        let read_only = self
            .section
            .contexts
            .get(run_id)
            .is_none_or(|context| context.read_only);
        let (Some((git, _)), Some(run)) = (
            self.section.git.get(run_id).cloned(),
            self.section.runs.get(run_id),
        ) else {
            return HashSet::new();
        };
        if read_only || job.depends_on.is_empty() {
            return HashSet::new();
        }
        let wanted: Vec<(String, String, PathBuf, String)> = run
            .sections
            .iter()
            .enumerate()
            .filter(|(_, row)| job.depends_on.contains(&row.id))
            .map(|(index, row)| {
                let number = index as u32 + 1;
                (
                    row.id.clone(),
                    row.title.clone(),
                    worktree::worktree_dir(git.workspace(), run_id, number),
                    worktree::section_branch(run_id, number),
                )
            })
            .collect();
        let own = job.worktree_dir.clone();
        tokio::task::spawn_blocking(move || {
            wanted
                .into_iter()
                .filter(|(_, title, dir, branch)| {
                    let taken = worktree::commit_section_changes(&git, dir, title)
                        .and_then(|_| worktree::take_in_branch(&git, &own, branch));
                    if let Err(reason) = &taken {
                        log::warn!("a prerequisite could not be taken in: {reason}");
                    }
                    taken.is_ok()
                })
                .map(|(id, ..)| id)
                .collect()
        })
        .await
        .unwrap_or_default()
    }

    /// Append completed prerequisite outputs to a dependent section's prompt.
    /// `taken_in` names those whose changes are in its worktree already.
    pub(super) fn with_dependency_context(
        &self,
        run_id: &str,
        mut job: SectionJob,
        taken_in: &HashSet<String>,
    ) -> SectionJob {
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
                let place = if taken_in.contains(dep) {
                    "Its changes are already in this folder."
                } else {
                    "Its changes are not in this folder."
                };
                notes.push_str(&format!("\n## {}\n{place}\n{output}\n", row.title));
            }
        }
        job.prompt.push_str(&notes);
        job
    }

    /// Drop every in-memory trace of a finished run.
    pub(super) fn forget_run(&mut self, run_id: &str) {
        self.section.forget_run(run_id);
    }

    /// Start one CLI harness in the section's worktree with no resumed history.
    pub(super) async fn spawn_section(
        &mut self,
        job: SectionJob,
        context: &SectionContext,
        model_override: Option<pipeline::ModelRef>,
    ) {
        self.spawn_section_with_arm(job, context, model_override, false)
            .await;
    }

    pub(super) async fn spawn_section_with_arm(
        &mut self,
        job: SectionJob,
        context: &SectionContext,
        model_override: Option<pipeline::ModelRef>,
        allow_pilot_arm: bool,
    ) {
        let section_id = job.row.id.clone();
        if self.gens.contains_key(&section_id) {
            self.clear_permissions_for_message(&section_id).await;
        }
        let handle = self.insert_live_gen(
            &section_id,
            &context.session_id,
            &job.row.provider_id,
            &job.row.model_id,
        );
        if let Some(gen) = self.gens.get_mut(&section_id) {
            gen.section_run_id = Some(job.row.run_id.clone());
            gen.section_attempt = self
                .section
                .review_attempts
                .get(&section_id)
                .copied()
                .unwrap_or(0);
            gen.prompt_hint = job.row.title.clone();
        }
        if let Some(changed) = self.mark_section_running(&job.row.run_id, &section_id) {
            self.persist_and_emit_section(changed).await;
        }
        let added = self.added_words(&job.row.run_id, &context.session_id).await;
        let inspect_only = is_inspect_job(&job, context);
        self.record_write_baseline(&job, context, inspect_only)
            .await;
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
                let prompt = section_stage_prompt(&job, inspect_only, false) + &added;
                self.spawn_section_api(&job, context, model_ref, prompt, handle)
                    .await;
                return;
            }
            pipeline::Dispatch::Harness(id) => id,
        };
        let saved_mode = self.harness_prefs.get(harness_id).permission_mode.clone();
        let stage_permission_mode = pipeline::stage_harness_permission_mode(
            harness_id,
            &saved_mode,
            inspect_only,
            context.read_only,
        );
        let agy_auto_inspect =
            inspect_only && harness_id == HarnessId::Agy && stage_permission_mode == "auto";
        let prompt = section_stage_prompt(&job, inspect_only, agy_auto_inspect) + &added;
        let stage_plan = inspect_only
            || context.read_only
            || crate::harness::effective_perm_mode(&stage_permission_mode, false)
                == Some(crate::harness::PermMode::Plan);
        let stage_tx = if harness_id.asks()
            && crate::harness::effective_perm_mode(&stage_permission_mode, context.read_only)
                != Some(crate::harness::PermMode::Auto)
        {
            Some(self.permission_tx())
        } else {
            None
        };
        let (model, role_effort) = model_ref.split_effort();
        let session_effort = self
            .session_harness_effort(harness_id, &context.session_id)
            .await;
        let effort = role_effort.or(session_effort);
        // Conflict resolvers edit the conflicts left in the **main**
        // checkout by the merge step: retarget the job's worktree there
        // so the agent actually edits the conflicted files (spawned in
        // the section worktree it would edit a different copy and the
        // conflict would survive — the reason Orchestrator runs left
        // "nothing to commit" behind).
        let effective_dir = self.resolver_working_dir(&job);
        let pilot_registered =
            !context.read_only && !inspect_only && self.is_pilot_capable_harness().await;
        if pilot_registered {
            self.shared.pilot().register_harness(
                &section_id,
                handle.generation_id,
                handle.token.clone(),
                allow_pilot_arm,
            );
        }
        let run = HarnessRun {
            id: harness_id,
            message_id: section_id,
            generation_id: handle.generation_id,
            token: handle.token,
            events: self.gen_tx.clone(),
            launcher: context.launcher.clone(),
            workspace: Some(context.git.workspace().to_path_buf()),
            guest_cwd: Some(context.git.guest_path(&effective_dir)),
            prompt,
            model,
            permission_mode: stage_permission_mode,
            read_only: context.read_only,
            resume: None,
            fresh_prompt: None,
            steer: None,
            extra_env: crate::git::github_env(self.shared.provider_key("git_pat").as_deref()),
            permission_tx: stage_tx,
            chat_session_id: context.session_id.clone(),
            source_label: format!("Orchestrator · {}", job.row.title),
            plan_mode: stage_plan,
            effort,
            agy_settings: None,
            pilot: pilot_registered.then(|| self.shared.pilot()),
        };
        tokio::spawn(run_harness(run));
    }

    /// What the user has said since the run began, for a worker that starts now. New words
    /// go into the chat here: from now on they are being worked on.
    async fn added_words(&mut self, run_id: &str, session_id: &str) -> String {
        let said = self.take_said(session_id);
        if !said.is_empty() {
            self.emit_queue(session_id).await;
        }
        for mut turn in said {
            turn.attachments = self.adopt_attachments(session_id, turn.attachments).await;
            let text = self
                .harness_prompt(
                    session_id,
                    &turn.provider_id,
                    &turn.model_id,
                    &turn.text,
                    &turn.attachments,
                )
                .await;
            if self.project_of_chat(session_id).await.is_none() && !turn.attachments.is_empty() {
                self.mirror_general_attachments_to_shared_workspace(session_id, &turn.attachments)
                    .await;
            }
            self.pending_turn_attachments = turn.attachments;
            self.insert_user_words(session_id, &turn.text, mesa_core::now_ms())
                .await;
            self.pending_turn_attachments.clear();
            if let Some(context) = self.section.contexts.get_mut(run_id) {
                context.added.push(text);
            }
        }
        let context = self.section.contexts.get(run_id);
        context.map_or_else(String::new, |context| added_block(&context.added))
    }

    /// Run one section on an API provider through Mesa's tool loop,
    /// scoped to the section's worktree (the API twin of the harness
    /// spawn above). Shares the live-gen token `spawn_section` already
    /// inserted, so `finish_section` treats both routes identically.
    pub(super) async fn spawn_section_api(
        &mut self,
        job: &SectionJob,
        context: &SectionContext,
        model_ref: pipeline::ModelRef,
        prompt: String,
        handle: crate::session::gen_ops::LiveGenHandle,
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
                handle.generation_id,
                format!("No API key set for {display}. Open Providers & Models to add a key."),
            );
            return;
        }
        // API roles get Mesa's vroot tool loop scoped to the stage's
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
            generation_id: handle.generation_id,
            request,
            client: self.http_client(),
            token: handle.token,
            events: self.gen_tx.clone(),
            tool_workspace,
            pilot: None,
            kling: None,
            web_mcp: None,
            agents: None,
            local_llm,
            unattended: true,
            words: None,
        };
        tokio::spawn(run_generation(generation));
    }

    /// Builtin tool set + workspace for one API-routed stage, confined to
    /// the stage's checkout (sequential stages) or section worktree.
    pub(super) fn section_api_tools(
        &self,
        job: &SectionJob,
        context: &SectionContext,
    ) -> (Option<ToolSet>, Option<ToolWorkspace>) {
        let inspect_only = job.inspect_only
            || (context.pipeline != OrchestratorPipeline::Sectioned
                && matches!(
                    stage_of_title(&job.row.title),
                    pipeline::Stage::Plan | pipeline::Stage::Review
                ));
        let mut set = if inspect_only || context.read_only {
            ToolSet::read_only()
        } else {
            ToolSet::writable()
        };
        set.tool_output_cap_bytes = self.quota_settings.tool_output_cap_bytes as usize;
        set.gen_tag = Some(job.row.id.clone());
        let workspace = context.git.workspace().to_path_buf();
        // Conflict resolvers must edit the main checkout (where the merge
        // conflict sits), not the section worktree: `resolver_working_dir`
        // retargets only resolver prompts, a no-op otherwise.
        let effective_dir = self.resolver_working_dir(job);
        // Both sides are canonicalized before `strip_prefix`: worktrees under
        // `/var/...` vs `/private/var/...` (or a trailing symlink) would
        // otherwise never match and the root would leak an absolute path.
        // Raw paths remain the fallback when either side cannot resolve.
        let canonical_workspace = workspace
            .canonicalize()
            .unwrap_or_else(|_| workspace.clone());
        let canonical_effective = effective_dir
            .canonicalize()
            .unwrap_or_else(|_| effective_dir.clone());
        let root_path = canonical_effective
            .strip_prefix(&canonical_workspace)
            .unwrap_or(&canonical_effective)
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
    pub(super) fn fail_section_event(&self, section_id: &str, generation_id: u64, error: String) {
        let _ = self.gen_tx.send(GenEvent {
            message_id: section_id.to_owned(),
            generation_id,
            kind: GenEventKind::Finished {
                status: MessageStatus::Error,
                error_text: Some(error),
            },
        });
    }

    /// Apply one section's terminal event and merge it into the target branch.
    pub(in crate::session) async fn finish_section(
        &mut self,
        run_id: &str,
        section_id: &str,
        status: MessageStatus,
        error_text: Option<String>,
        output: String,
        finish: SectionFinish,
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
        // A completion from an attempt that was already replaced (or whose
        // run was cleaned up) must not touch the live stage.
        let current_attempt = self
            .section
            .review_attempts
            .get(section_id)
            .copied()
            .unwrap_or(0);
        if finish.attempt != current_attempt {
            log::debug!("ignoring stale stage completion: stage={section_id}");
            return;
        }
        // A Reviewer's routing reads its raw answer, never the display
        // fallback; an unusable answer gets one fresh retry before the
        // generic empty-inspection error path below can end the run.
        let step = self
            .settle_review(run_id, section_id, status, &finish)
            .await;
        let review = match step {
            ReviewStep::Retrying => return,
            ReviewStep::Settled(outcome) => Some(outcome),
            ReviewStep::NotReview => None,
        };
        let review_incomplete = review
            .as_ref()
            .filter(|outcome| outcome.incomplete_reason().is_some())
            .map(ReviewOutcome::summary);
        let review_settled = review.is_some();
        if let Some(outcome) = review {
            self.section
                .review_outcomes
                .insert(section_id.to_owned(), outcome);
        }
        let empty_inspect = status == MessageStatus::Complete
            && !review_settled
            && output.trim().is_empty()
            && self.is_inspect_stage(run_id, section_id);
        // A writable stage that left its checkout untouched is flagged, not
        // failed: "already done" / answer-only tasks are legitimate, but the
        // user must see that nothing landed on disk before trying to commit.
        let mut output = output;
        if status == MessageStatus::Complete && !empty_inspect {
            if let Some(warning) = self.wrote_nothing(run_id, section_id).await {
                output = format!("> ⚠ {warning}\n\n{output}");
            }
        }
        let status = if empty_inspect {
            MessageStatus::Error
        } else {
            status
        };
        // An incomplete review is a non-success row with a precise reason,
        // but it still routes as a finished review (see `settle_review`).
        let section_status = if review_incomplete.is_some() {
            SectionStatus::Failed
        } else {
            match status {
                MessageStatus::Complete => SectionStatus::Completed,
                MessageStatus::Cancelled => SectionStatus::Cancelled,
                _ => SectionStatus::Failed,
            }
        };
        let error = if let Some(summary) = review_incomplete {
            summary
        } else if empty_inspect {
            "Stage finished with no output (check permissions or model response).".to_owned()
        } else {
            error_text.unwrap_or_default()
        };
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
            && !review_settled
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

    /// Cancel only the sections of this run, leaving sibling waves untouched.
    pub(super) async fn cancel_run(&mut self, run_id: &str) {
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
        let section_count = self
            .section
            .runs
            .get(run_id)
            .map_or(0, |run| run.sections.len());
        let session_id = self
            .section
            .runs
            .get(run_id)
            .map(|run| run.session_id.clone());
        // A cancelled AI resolver leaves its merge half-done in the checkout.
        if let Some((git, repo)) = self.section.git.get(run_id).cloned() {
            let _ = tokio::task::spawn_blocking(move || worktree::abort_merge(&git, &repo)).await;
        }
        let kept = self.cleanup_run_worktrees(run_id, section_count).await;
        let report = self.change_report(run_id).await;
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
            append_run_footer(&mut run.merged_output, &report, &kept);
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
        self.section.runs.remove(run_id);
        self.forget_run(run_id);
        self.send_app_snapshot().await;
        if let Some(session_id) = session_id {
            self.drain_session(&session_id).await;
        }
    }

    /// Remove a finished run's section worktrees without destroying work.
    ///
    /// Any uncommitted edits left in a section worktree (a failed, timed
    /// out or cancelled section, or one whose merge failed) are committed
    /// onto its `mesa/<run>/sec-<n>` branch first. Branches that still hold
    /// commits not on the target branch are kept and returned so the run
    /// summary can name them; only fully merged/empty branches are deleted.
    pub(super) async fn cleanup_run_worktrees(
        &mut self,
        run_id: &str,
        section_count: usize,
    ) -> Vec<String> {
        let Some((git, repo_dir)) = self.section.git.get(run_id).cloned() else {
            return Vec::new();
        };
        let run_id = run_id.to_owned();
        tokio::task::spawn_blocking(move || {
            let mut kept = Vec::new();
            for index in 1..=section_count as u32 {
                let dir = worktree::worktree_dir(git.workspace(), &run_id, index);
                let branch = worktree::section_branch(&run_id, index);
                if dir.is_dir() {
                    let title = format!("unmerged work from section {index}");
                    let _ = worktree::commit_section_changes(&git, &dir, &title);
                }
                let range = format!("HEAD..{branch}");
                let ahead = git
                    .run(&repo_dir, None, &["rev-list", "--count", range.as_str()])
                    .ok()
                    .and_then(|count| count.trim().parse::<u32>().ok())
                    .unwrap_or(0);
                let _ = worktree::remove_worktree(&git, &repo_dir, &dir);
                if ahead > 0 {
                    kept.push(branch);
                } else {
                    let _ = git.run(&repo_dir, None, &["branch", "-D", branch.as_str()]);
                }
            }
            kept
        })
        .await
        .unwrap_or_default()
    }

    /// Markdown record of what this run actually left on disk, compared
    /// with the commit it started from (`refs/mesa/pre-merge/<run>`). It is
    /// appended to the run summary, so the chat, later turns and whoever
    /// commits next can see whether anything landed. Empty for read-only
    /// runs, which never write.
    pub(super) async fn change_report(&self, run_id: &str) -> String {
        if self
            .section
            .contexts
            .get(run_id)
            .is_some_and(|ctx| ctx.read_only)
        {
            return String::new();
        }
        let Some((git, repo_dir)) = self.section.git.get(run_id).cloned() else {
            return String::new();
        };
        let guest = git.guest_path(&repo_dir);
        let reference = format!("refs/mesa/pre-merge/{run_id}");
        let (stat, untracked, dirty) = tokio::task::spawn_blocking(move || {
            let stat = git
                .run_capped(
                    &repo_dir,
                    &["diff", "--stat=100", reference.as_str()],
                    16 * 1024,
                )
                .unwrap_or_default();
            let untracked = git
                .run(
                    &repo_dir,
                    None,
                    &["ls-files", "--others", "--exclude-standard"],
                )
                .unwrap_or_default();
            let dirty = git
                .run(&repo_dir, None, &["status", "--porcelain"])
                .map(|out| !out.trim().is_empty())
                .unwrap_or(false);
            (stat, untracked, dirty)
        })
        .await
        .unwrap_or_default();
        format_change_report(&guest, &stat, &untracked, dirty)
    }

    /// Flip one section to running and return its updated wire row.
    pub(super) fn mark_section_running(
        &mut self,
        run_id: &str,
        section_id: &str,
    ) -> Option<SectionSummary> {
        let run = self.section.runs.get_mut(run_id)?;
        let row = run.sections.iter_mut().find(|row| row.id == section_id)?;
        row.status = SectionStatus::Running;
        Some(row.clone())
    }

    pub(in crate::session) async fn persist_and_emit_section(&self, section: SectionSummary) {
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
    pub(in crate::session) async fn emit_run(&self, run: &SectionedRunSummary) {
        self.emit(DaemonBody::SectionedRunUpdated(run.clone()))
            .await;
    }

    /// Fingerprint a writable job's checkout before it runs, so a stage
    /// that "completes" without touching any file can be caught.
    async fn record_write_baseline(
        &mut self,
        job: &SectionJob,
        context: &SectionContext,
        inspect_only: bool,
    ) {
        let section_id = job.row.id.clone();
        if inspect_only || context.read_only || job.prompt.starts_with(autofix::RESOLVER_PREFIX) {
            self.section.baselines.remove(&section_id);
            return;
        }
        let git = context.git.clone();
        let dir = job.worktree_dir.clone();
        let print = tokio::task::spawn_blocking(move || git.worktree_fingerprint(&dir)).await;
        match print {
            Ok(Ok(print)) => {
                self.section.baselines.insert(section_id, print);
            }
            _ => {
                self.section.baselines.remove(&section_id);
            }
        }
    }

    /// `Some(warning)` when a writable job finished with its checkout
    /// byte-for-byte unchanged: whatever the agent described was never
    /// written to disk, so this stage left nothing to merge or commit.
    async fn wrote_nothing(&mut self, run_id: &str, section_id: &str) -> Option<String> {
        let before = self.section.baselines.remove(section_id)?;
        let dir = self.section.jobs.get(section_id)?.worktree_dir.clone();
        let git = self.section.contexts.get(run_id)?.git.clone();
        let guest = git.guest_path(&dir);
        let after = tokio::task::spawn_blocking(move || git.worktree_fingerprint(&dir))
            .await
            .ok()?
            .ok()?;
        if after != before {
            return None;
        }
        Some(format!(
            "**No files changed.** This stage finished without writing anything to {guest}, so \
             it left nothing to merge or commit. If it claims edits below, check the model's \
             permission mode."
        ))
    }

    /// Whether a running/finishing section is a read-only Plan/Review stage.
    fn is_inspect_stage(&self, run_id: &str, section_id: &str) -> bool {
        if self
            .section
            .jobs
            .get(section_id)
            .is_some_and(|job| job.inspect_only)
        {
            return true;
        }
        self.is_sequential(run_id)
            && self
                .section
                .runs
                .get(run_id)
                .and_then(|run| run.sections.iter().find(|row| row.id == section_id))
                .is_some_and(|row| {
                    matches!(
                        stage_of_title(&row.title),
                        pipeline::Stage::Plan | pipeline::Stage::Review
                    )
                })
    }
}

/// Whether `job` is an inspect-only Plan/Review stage (never an Executor/Fix).
fn is_inspect_job(job: &SectionJob, context: &SectionContext) -> bool {
    job.inspect_only
        || (context.pipeline != OrchestratorPipeline::Sectioned
            && matches!(
                stage_of_title(&job.row.title),
                pipeline::Stage::Plan | pipeline::Stage::Review
            ))
}

/// The user's later words, below the task of a worker.
fn added_block(added: &[String]) -> String {
    if added.is_empty() {
        return String::new();
    }
    let words = added.join("\n\n");
    format!(
        "\n\n[What the user has added since this work began]\n{words}\n\
         This counts more than the task above where the two differ. Do what concerns your part."
    )
}

/// Build the stage prompt: inspect stages stay self-contained (with an
/// explicit read-only guard when headless `agy` runs in `auto`), while
/// Executor/Fix stages carry the Planner's `verify_cmd` or a default hint.
fn section_stage_prompt(job: &SectionJob, inspect_only: bool, agy_auto_inspect: bool) -> String {
    if inspect_only
        || matches!(
            stage_of_title(&job.row.title),
            pipeline::Stage::Plan | pipeline::Stage::Review
        )
    {
        if agy_auto_inspect {
            format!(
                "Read-only stage: inspect files and git status/diff only; \
                 do not edit, write, delete, or commit any files.\n\n{}",
                job.prompt
            )
        } else {
            job.prompt.clone()
        }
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
    }
}

/// Shown when a project folder holds no code yet; the UI offers Get code.
pub(crate) const NOT_DOWNLOADED: &str =
    "This project's code isn't downloaded yet. Get it with Get code, then send again.";

/// Shown when a project has files but no Git; the UI offers to make it one.
pub(crate) const NOT_A_REPO: &str =
    "This project isn't a Git repository yet. Making it one lets every step be undone.";

/// True when `dir` holds anything besides Mesa's own hidden `.mesa` folder.
/// Render [`Session::change_report`]: diff stat, new untracked files and
/// whether the result is still uncommitted.
fn format_change_report(guest: &str, stat: &str, untracked: &str, dirty: bool) -> String {
    let stat = stat.trim_end();
    let new_files: Vec<&str> = untracked
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect();
    if stat.trim().is_empty() && new_files.is_empty() {
        return format!(
            "**No file changes on disk** in `{guest}` since this run started — \
             there is nothing to commit from it."
        );
    }
    let mut out = format!("**Files changed by this run** in `{guest}`:\n\n```text\n");
    if !stat.trim().is_empty() {
        out.push_str(stat);
        out.push('\n');
    }
    for file in new_files.iter().take(30) {
        out.push_str(&format!(" {file} (new, untracked)\n"));
    }
    if new_files.len() > 30 {
        out.push_str(&format!(" … and {} more new files\n", new_files.len() - 30));
    }
    out.push_str("```");
    if dirty {
        out.push_str("\n\nThese changes are **not committed yet**.");
    }
    out
}

/// Append the change report and any kept section branches to a run's
/// summary, below a rule so it never mixes with the agents' own text.
pub(super) fn append_run_footer(merged: &mut String, report: &str, kept: &[String]) {
    let mut footer = report.trim().to_owned();
    if !kept.is_empty() {
        if !footer.is_empty() {
            footer.push_str("\n\n");
        }
        footer.push_str(
            "**Unmerged section work was kept on these branches** \
             (merge or cherry-pick them to use it):",
        );
        for branch in kept {
            footer.push_str(&format!("\n- `{branch}`"));
        }
    }
    if footer.is_empty() {
        return;
    }
    if !merged.trim().is_empty() {
        merged.push_str("\n\n---\n\n");
    }
    merged.push_str(&footer);
}

fn has_project_files(dir: &std::path::Path) -> bool {
    std::fs::read_dir(dir)
        .is_ok_and(|entries| entries.flatten().any(|entry| entry.file_name() != ".mesa"))
}

/// Hidden folder under the workspace used when a run has no project.
const SCRATCH_DIR: &str = ".mesa-text-only";

/// Create (once) the scratch Git repository a text-only run works in.
async fn ensure_scratch_repo(
    launcher: &crate::shell::ShellLauncher,
    workspace: &std::path::Path,
) -> Result<PathBuf, &'static str> {
    const FAILED: &str = "Could not prepare the scratch folder for a text-only run.";
    let dir = workspace.join(SCRATCH_DIR);
    if dir.join(".git").is_dir() {
        return Ok(dir);
    }
    std::fs::create_dir_all(&dir).map_err(|_| FAILED)?;
    let launcher = launcher.clone();
    let workspace = workspace.to_path_buf();
    let result = tokio::task::spawn_blocking(move || {
        crate::git::run_git(
            &launcher,
            &workspace,
            Some(SCRATCH_DIR),
            mesa_proto::GitOp::Init,
            None,
        )
    })
    .await;
    match result {
        Ok(Ok(git)) if git.ok => Ok(dir),
        _ => Err(FAILED),
    }
}

#[cfg(test)]
mod tests {
    use super::{added_block, append_run_footer, format_change_report};

    #[test]
    fn later_words_stand_below_the_task() {
        assert_eq!(added_block(&[]), "");
        let block = added_block(&["Use blue.".to_owned(), "No tests.".to_owned()]);
        assert!(block.starts_with("\n\n[What the user has added"));
        assert!(block.contains("Use blue.\n\nNo tests."));
    }

    #[test]
    fn change_report_says_plainly_when_nothing_landed() {
        let report = format_change_report("/workspace/mesa", "", "\n", false);
        assert!(report.starts_with("**No file changes on disk** in `/workspace/mesa`"));
        assert!(report.contains("nothing to commit"));
    }

    #[test]
    fn change_report_lists_stat_new_files_and_commit_state() {
        let stat = " src/a.rs | 3 ++-\n 1 file changed, 2 insertions(+), 1 deletion(-)\n";
        let report = format_change_report("/workspace/mesa", stat, "notes.md\n", true);
        assert!(report.contains(" src/a.rs | 3 ++-"));
        assert!(report.contains(" notes.md (new, untracked)"));
        assert!(report.ends_with("These changes are **not committed yet**."));
        let committed = format_change_report("/workspace/mesa", stat, "", false);
        assert!(!committed.contains("not committed"));
    }

    #[test]
    fn run_footer_appends_report_and_kept_branches_below_a_rule() {
        let mut merged = "## Execute\n\nDone.".to_owned();
        append_run_footer(
            &mut merged,
            "**Files changed**",
            &["mesa/run_1/sec-2".to_owned()],
        );
        assert!(merged.starts_with("## Execute\n\nDone.\n\n---\n\n**Files changed**"));
        assert!(merged.ends_with("\n- `mesa/run_1/sec-2`"));
        let mut empty = String::new();
        append_run_footer(&mut empty, "", &[]);
        assert!(empty.is_empty());
    }
}

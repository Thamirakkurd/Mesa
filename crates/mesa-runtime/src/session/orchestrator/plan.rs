//! Planner stage: plan generation, install, edit and drop.

use super::*;

impl Session {
    /// Spawn the Planner stage: one `Plan` row in the main checkout,
    /// read-only, whose JSON reply becomes the section plan.
    #[allow(clippy::too_many_arguments)]
    pub(super) async fn start_planner_stage(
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
        // Context collection can take seconds; hold the keep-alive until the
        // planner stage itself has acquired its generation slot.
        self.keepalive_begin();
        let prepared = self
            .prepare_planner_stage(
                run_id,
                session_id,
                prompt,
                settings,
                active_ref,
                section_count,
                context,
                git,
                repo_dir,
            )
            .await;
        if let Some((job, context)) = prepared {
            self.spawn_section(job, &context, None).await;
        }
        self.keepalive_end();
    }

    #[allow(clippy::too_many_arguments)]
    async fn prepare_planner_stage(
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
    ) -> Option<(SectionJob, SectionContext)> {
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
        let prior = self
            .prior_chat_context(session_id, &row.provider_id, None, None)
            .await;
        let task_prompt = if prior.is_empty() {
            prompt.to_owned()
        } else {
            format!("{prior}\n\n[Current task]\n{prompt}")
        };
        let planner_prompt = sectioned::planner_prompt(&task_prompt, section_count, &summary);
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
        Some((job, context))
    }

    /// Bounded workspace snapshot for the Planner prompt, via the same
    /// collector direct API turns use (host listing when guest is down).
    pub(super) async fn planner_workspace_summary(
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

    /// Rename one section of a plan that is still awaiting approval.
    pub(super) async fn edit_section_plan(&mut self, run_id: &str, section_id: &str, title: &str) {
        // Sequential stage rows encode their stage in the title; never rename.
        if self.is_sequential(run_id) {
            return;
        }
        let title: String = title.trim().chars().take(80).collect();
        if title.is_empty() {
            return;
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
            row.title = title.clone();
            row.clone()
        };
        if let Some(queue) = self.section.pending.get_mut(run_id) {
            for pending in queue.iter_mut() {
                if pending.row.id == section_id {
                    // Keep the Planner's standalone prompt: only the
                    // deterministic split embeds the title as a suffix.
                    let old_suffix = format!("Section: {}", pending.spec.title);
                    if let Some(head) = pending.spec.prompt.strip_suffix(&old_suffix) {
                        pending.spec.prompt = format!("{head}Section: {title}");
                    }
                    pending.row.title.clone_from(&title);
                    pending.spec.title = title.clone();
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
    pub(super) async fn drop_section_plan(&mut self, run_id: &str, section_id: &str) {
        if self.is_sequential(run_id) {
            return;
        }
        // Check the run state before mutating the pending queue: dropping is
        // only meaningful while the plan awaits approval, and a stale queue
        // mutation on any other status would desync it from the run.
        if self
            .section
            .runs
            .get(run_id)
            .is_none_or(|run| run.status != SectionedRunStatus::AwaitingApproval)
        {
            return;
        }
        if let Some(queue) = self.section.pending.get_mut(run_id) {
            queue.retain(|pending| pending.row.id != section_id);
            // A dropped section never completes: nothing may wait on it.
            for pending in queue.iter_mut() {
                pending.depends_on.retain(|dep| dep != section_id);
            }
        }
        let changed = {
            let Some(run) = self.section.runs.get_mut(run_id) else {
                return;
            };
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

    /// Whether this row is the Sectioned pipeline's Planner stage.
    pub(super) fn is_sectioned_planner(&self, run_id: &str, section_id: &str) -> bool {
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

    /// Turn the Planner stage's terminal event into section rows: the
    /// parsed JSON plan when usable, otherwise the deterministic split.
    /// Cancellation aborts the run instead of falling back.
    pub(super) async fn finish_planner_stage(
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
    pub(super) async fn install_section_plan(
        &mut self,
        run_id: &str,
        sections: Vec<SectionSummary>,
        pending: VecDeque<PendingSection>,
    ) {
        let mut superseded: Vec<String> = Vec::new();
        let updated = {
            let Some(context) = self.section.contexts.get(run_id).cloned() else {
                return;
            };
            let Some(run) = self.section.runs.get_mut(run_id) else {
                return;
            };
            // The Planner stage row is replaced by the planned rows; delete
            // it so no orphaned `Plan` row stays in SQLite.
            for old in &run.sections {
                if !sections.iter().any(|row| row.id == old.id) {
                    superseded.push(old.id.clone());
                }
            }
            run.sections = sections;
            run.status = if pipeline::pauses_for_approval(context.pipeline, context.auto_run) {
                SectionedRunStatus::AwaitingApproval
            } else {
                SectionedRunStatus::Running
            };
            run.clone()
        };
        let awaiting = updated.status == SectionedRunStatus::AwaitingApproval;
        for id in superseded {
            self.conv(ConvCmd::DeleteSection { id });
        }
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
}

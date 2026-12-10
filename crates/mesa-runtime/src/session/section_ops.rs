//! Actor wiring for parallel sectioned turns with isolated Git worktrees.

use std::collections::VecDeque;
use std::path::PathBuf;

use mesa_core::{new_id, now_ms};
use mesa_proto::{
    ClientBody, DaemonBody, HarnessId, MessageStatus, SectionStatus, SectionSummary,
    SectionedRunStatus, SectionedRunSummary,
};

use super::harness_gen_ops::selected_harness_model;
use super::Session;
use crate::conv_writer::ConvCmd;
use crate::git::checkpoint::GitContext;
use crate::harness::{run as run_harness, HarnessRun};
use crate::sectioned::{self, worktree, worktree::MergeOutcome};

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
    pub(super) harness: HarnessId,
    pub(super) model: String,
    pub(super) permission_mode: String,
    pub(super) read_only: bool,
    pub(super) launcher: crate::shell::ShellLauncher,
    pub(super) session_id: String,
    pub(super) git: GitContext,
}

/// One planned section awaiting its worktree (approval gate / wave queue).
#[derive(Clone)]
pub(super) struct PendingSection {
    pub(super) row: SectionSummary,
    pub(super) spec: sectioned::SectionSpec,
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
        let Some(harness) = HarnessId::parse(provider_id) else {
            self.emit_notice("sections", false, "Sectioned mode needs a CLI harness")
                .await;
            return;
        };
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
        let git = GitContext::new(launcher.clone(), self.shared.workspace_root());
        let repo_dir = git.workspace().join(&project);
        if !repo_dir.join(".git").is_dir() {
            self.emit_notice("sections", false, "Active project is not a Git repo")
                .await;
            return;
        }
        let run_id = new_id("run");
        if !self.save_merge_ref(&git, &repo_dir, &run_id).await {
            return;
        }
        let settings = self.sectioned_settings.clone();
        let routed_model = settings.role_routing.then(|| {
            if !settings.executor_model.trim().is_empty() {
                settings.executor_model.clone()
            } else {
                settings.planner_model.clone()
            }
        });
        let model = routed_model
            .filter(|value| !value.trim().is_empty())
            .unwrap_or_else(|| selected_harness_model(model_id, ""));
        let context = SectionContext {
            harness,
            model: model.clone(),
            permission_mode: self.harness_prefs.get(harness).permission_mode.clone(),
            read_only: settings.read_only,
            launcher,
            session_id: session_id.to_owned(),
            git: git.clone(),
        };
        let status = if settings.auto_run {
            SectionedRunStatus::Running
        } else {
            SectionedRunStatus::AwaitingApproval
        };
        let (run, pending) = plan_sections(
            &run_id,
            session_id,
            prompt,
            provider_id,
            &model,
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

    /// Rename one section of a plan that is still awaiting approval.
    async fn edit_section_plan(&mut self, run_id: &str, section_id: &str, title: &str) {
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
        let limit = self.sectioned_settings.concurrency.max(1) as usize;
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

    /// Respawn a failed section once on the quota-fallback model, if routed.
    async fn try_section_fallback(&mut self, run_id: &str, section_id: &str) -> bool {
        let settings = self.sectioned_settings.clone();
        if !settings.role_routing || settings.fallback_model.trim().is_empty() {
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
        self.section_fallback_used.insert(section_id.to_owned());
        if let Some(run) = self.section_runs.get_mut(run_id) {
            if let Some(row) = run.sections.iter_mut().find(|row| row.id == section_id) {
                row.model_id = settings.fallback_model.clone();
            }
        }
        self.spawn_section(job, &context, Some(settings.fallback_model.clone()))
            .await;
        true
    }

    /// Drop every in-memory trace of a finished run.
    fn forget_run(&mut self, run_id: &str) {
        self.section_git.remove(run_id);
        self.section_contexts.remove(run_id);
        self.section_pending.remove(run_id);
        self.section_ready.remove(run_id);
        self.section_jobs.retain(|_, job| job.row.run_id != run_id);
    }

    /// Start one CLI harness in the section's worktree with no resumed history.
    async fn spawn_section(
        &mut self,
        job: SectionJob,
        context: &SectionContext,
        model_override: Option<String>,
    ) {
        let section_id = job.row.id.clone();
        let token = self.insert_live_gen(&section_id, &context.session_id, &job.row.provider_id);
        if let Some(gen) = self.gens.get_mut(&section_id) {
            gen.section_run_id = Some(job.row.run_id.clone());
            gen.prompt_hint = job.row.title.clone();
        }
        if let Some(changed) = self.mark_section_running(&job.row.run_id, &section_id) {
            self.persist_and_emit_section(changed).await;
        }
        let prompt = format!(
            "{}\n\nVerify with: {}",
            job.prompt,
            verify_hint(&job.row.title)
        );
        let run = HarnessRun {
            id: context.harness,
            message_id: section_id,
            token,
            events: self.gen_tx.clone(),
            launcher: context.launcher.clone(),
            workspace: Some(context.git.workspace().to_path_buf()),
            guest_cwd: Some(context.git.guest_path(&job.worktree_dir)),
            prompt,
            model: model_override.unwrap_or_else(|| context.model.clone()),
            permission_mode: context.permission_mode.clone(),
            read_only: context.read_only,
            resume: None,
        };
        tokio::spawn(run_harness(run));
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
                section.error = error;
                row = Some(section.clone());
            }
        }
        if let Some(row) = row {
            self.persist_and_emit_section(row).await;
        }
        if section_status == SectionStatus::Failed
            && self.try_section_fallback(run_id, section_id).await
        {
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
    }

    /// Merge completed section branches one at a time with token-free git.
    async fn merge_completed_sections(&mut self, run_id: &str) {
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

    /// Mark a conflicting section failed with a bounded, secret-free detail.
    fn apply_merge_outcome(
        &mut self,
        run_id: &str,
        section_id: &str,
        outcome: Result<Result<MergeOutcome, String>, tokio::task::JoinError>,
    ) -> Option<SectionSummary> {
        let detail = match outcome {
            Ok(Ok(MergeOutcome::Merged { .. })) => return None,
            Ok(Ok(MergeOutcome::Conflict { files, .. })) => {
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

    /// Resolve one conflicted section: `retry` re-merges, `drop` discards it.
    async fn resolve_section_conflict(&mut self, run_id: &str, section_id: &str, strategy: &str) {
        let Some((git, repo_dir)) = self.section_git.get(run_id).cloned() else {
            self.emit_notice("sections", false, "Run is no longer live")
                .await;
            return;
        };
        let Some((index, title)) = self.section_runs.get(run_id).and_then(|run| {
            run.sections
                .iter()
                .position(|row| row.id == section_id)
                .map(|index| (index as u32 + 1, run.sections[index].title.clone()))
        }) else {
            return;
        };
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
            "retry" => {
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
                    Some(row) => row,
                    None => {
                        // Merged cleanly: the section now counts as completed.
                        let Some(run) = self.section_runs.get_mut(run_id) else {
                            return;
                        };
                        let Some(row) = run.sections.iter_mut().find(|row| row.id == section_id)
                        else {
                            return;
                        };
                        row.status = SectionStatus::Completed;
                        row.error.clear();
                        row.clone()
                    }
                }
            }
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

/// Deterministic verification hint; no model call is involved.
fn verify_hint(title: &str) -> String {
    format!("Confirm the changes for '{title}' build and pass their checks.")
}

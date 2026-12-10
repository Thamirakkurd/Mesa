//! Actor wiring for parallel sectioned turns with isolated Git worktrees.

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

struct SectionPlan {
    run_id: String,
    session_id: String,
    provider_id: String,
    model_id: String,
    repo_dir: PathBuf,
    specs: Vec<sectioned::SectionSpec>,
}

/// One section plus the isolated worktree it runs in.
#[derive(Clone)]
struct SectionJob {
    row: SectionSummary,
    prompt: String,
    worktree_dir: PathBuf,
}

/// Immutable spawn inputs shared by every section in one run.
struct SectionContext {
    harness: HarnessId,
    model: String,
    permission_mode: String,
    launcher: crate::shell::ShellLauncher,
    session_id: String,
    git: GitContext,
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
        let context = SectionContext {
            harness,
            model: selected_harness_model(model_id, ""),
            permission_mode: self.harness_prefs.get(harness).permission_mode.clone(),
            launcher,
            session_id: session_id.to_owned(),
            git,
        };
        let run = SectionedRunSummary {
            id: run_id.clone(),
            session_id: session_id.to_owned(),
            prompt: prompt.to_owned(),
            status: SectionedRunStatus::Running,
            sections: Vec::new(),
            merged_output: String::new(),
            created_at_ms: now_ms(),
        };
        self.conv(ConvCmd::UpsertSectionedRun { run: run.clone() });
        self.section_runs.insert(run_id.clone(), run);
        self.section_git
            .insert(run_id.clone(), (context.git.clone(), repo_dir.clone()));
        let plan = SectionPlan {
            run_id: run_id.clone(),
            session_id: session_id.to_owned(),
            provider_id: provider_id.to_owned(),
            model_id: model_id.to_owned(),
            repo_dir: repo_dir.clone(),
            specs,
        };
        let jobs = self.build_jobs(plan, &context.git).await;
        if let Some(run) = self.section_runs.get(&run_id).cloned() {
            self.conv(ConvCmd::UpsertSectionedRun { run: run.clone() });
            for section in &run.sections {
                self.conv(ConvCmd::UpsertSection {
                    section: section.clone(),
                });
            }
            self.emit_run(&run).await;
        }
        if jobs.is_empty() {
            // Every worktree creation failed: fail the run now instead of
            // leaving it Running with no generation left to finalize it.
            if let Some(mut run) = self.section_runs.remove(&run_id) {
                run.status = SectionedRunStatus::Failed;
                self.conv(ConvCmd::UpsertSectionedRun { run: run.clone() });
                self.emit_run(&run).await;
            }
            self.section_git.remove(&run_id);
            self.emit_notice("sections", false, "No section worktree could be created")
                .await;
            self.send_app_snapshot().await;
            self.drain_session(session_id).await;
            return;
        }
        for job in jobs {
            self.spawn_section(job, &context).await;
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

    /// Build isolated worktrees and register every section row on the run.
    ///
    /// Rows are registered in spec order (worktree creation failures become
    /// `Failed` rows) so merge-time indexing stays aligned with the
    /// `sec-<n>` worktree numbers created here.
    async fn build_jobs(&mut self, plan: SectionPlan, git: &GitContext) -> Vec<SectionJob> {
        let SectionPlan {
            run_id,
            session_id,
            provider_id,
            model_id,
            repo_dir,
            specs,
        } = plan;
        let mut jobs = Vec::new();
        for (index, spec) in specs.into_iter().enumerate() {
            let id = new_id("sec");
            let mut row = SectionSummary {
                id,
                run_id: run_id.to_owned(),
                session_id: session_id.to_owned(),
                title: spec.title,
                status: SectionStatus::Pending,
                output: String::new(),
                error: String::new(),
                provider_id: provider_id.to_owned(),
                model_id: model_id.to_owned(),
            };
            let number = index as u32 + 1;
            let branch = worktree::section_branch(&run_id, number);
            let dir = worktree::worktree_dir(git.workspace(), &run_id, number);
            let ctx = git.clone();
            let repo = repo_dir.to_path_buf();
            let wt = dir.clone();
            let br = branch.clone();
            let created = tokio::task::spawn_blocking(move || {
                worktree::create_worktree(&ctx, &repo, &wt, &br, "HEAD")
            })
            .await;
            let created_ok = created.is_ok_and(|result| result.is_ok());
            if !created_ok {
                row.status = SectionStatus::Failed;
                row.error = "could not create worktree".to_owned();
            }
            if created_ok {
                jobs.push(SectionJob {
                    row: row.clone(),
                    prompt: spec.prompt,
                    worktree_dir: dir,
                });
            }
            if let Some(run) = self.section_runs.get_mut(&run_id) {
                run.sections.push(row);
            }
        }
        jobs
    }

    /// Start one CLI harness in the section's worktree with no resumed history.
    async fn spawn_section(&mut self, job: SectionJob, context: &SectionContext) {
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
            model: context.model.clone(),
            permission_mode: context.permission_mode.clone(),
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
        self.section_git.remove(run_id);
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
        self.section_git.remove(run_id);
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

/// Deterministic verification hint; no model call is involved.
fn verify_hint(title: &str) -> String {
    format!("Confirm the changes for '{title}' build and pass their checks.")
}

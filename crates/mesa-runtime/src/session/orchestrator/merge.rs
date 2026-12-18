//! Section merges and conflict resolution.

use super::*;

impl Session {
    /// Persist the target branch HEAD so a conflict can be rolled back.
    pub(super) async fn save_merge_ref(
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

    /// Terminal transition for a parallel (Sectioned) run: persist, emit,
    /// clean up. Shared by the plain, conflict-resolved and post-merge
    /// review finish paths.
    pub(super) async fn finish_parallel_run(
        &mut self,
        run_id: &str,
        status: SectionedRunStatus,
        merged_output: Option<String>,
    ) {
        self.finish_parallel_run_noted(run_id, status, merged_output, None)
            .await;
    }

    /// [`Self::finish_parallel_run`] with a precise banner text for a
    /// review that ends the run without approval.
    pub(super) async fn finish_parallel_run_noted(
        &mut self,
        run_id: &str,
        status: SectionedRunStatus,
        merged_output: Option<String>,
        banner: Option<String>,
    ) {
        let section_count = self
            .section
            .runs
            .get(run_id)
            .map_or(0, |run| run.sections.len());
        // Clean up first: leftover section edits are committed onto kept
        // branches, and the summary records what actually landed on disk.
        let kept = self.cleanup_run_worktrees(run_id, section_count).await;
        let report = self.change_report(run_id).await;
        let final_run = {
            let Some(run) = self.section.runs.get_mut(run_id) else {
                return;
            };
            run.status = status;
            run.merged_output = match merged_output {
                Some(text) => text,
                None => sectioned::merge_sections(&run.sections),
            };
            super::execute::append_run_footer(&mut run.merged_output, &report, &kept);
            run.clone()
        };
        self.conv(ConvCmd::UpsertSectionedRun {
            run: final_run.clone(),
        });
        self.emit_run(&final_run).await;
        self.section.runs.remove(run_id);
        self.forget_run(run_id);
        let default = match status {
            SectionedRunStatus::Completed => "Orchestrator run finished",
            SectionedRunStatus::Cancelled => "Orchestrator run cancelled",
            _ => "Orchestrator run failed",
        };
        let notice = banner.unwrap_or_else(|| default.to_owned());
        self.emit_notice("sections", status == SectionedRunStatus::Completed, notice)
            .await;
        if status != SectionedRunStatus::Cancelled && !self.shared.host_status().ui_foreground {
            let body = if status == SectionedRunStatus::Completed {
                "Orchestrator finished"
            } else {
                "Orchestrator failed"
            };
            self.post_notification("Mesa", body).await;
        }
        self.send_app_snapshot().await;
        self.drain_session(&final_run.session_id).await;
    }

    /// After a successful merge: run the post-merge Reviewer (and the
    /// auto-fix loop via `finish_post_merge_stage`) when enabled, else
    /// finish the run terminally. Read-only runs skip the merge but
    /// still reach this gate and keep their review.
    pub(super) async fn complete_after_merge(&mut self, run_id: &str) {
        // A section the user dropped after a merge conflict is marked
        // (`Cancelled` + reason) but must not fail the run or skip review:
        // the remaining sections are already merged.
        let (all_ok, dropped) = self.section.runs.get(run_id).map_or((false, 0), |run| {
            let dropped = run
                .sections
                .iter()
                .filter(|row| is_dropped_section(row))
                .count();
            let landed = run
                .sections
                .iter()
                .filter(|row| row.status == SectionStatus::Completed)
                .count();
            let rest_ok = run
                .sections
                .iter()
                .all(|row| row.status == SectionStatus::Completed || is_dropped_section(row));
            (rest_ok && landed > 0, dropped)
        });
        if all_ok && dropped > 0 {
            self.emit_notice(
                "sections",
                false,
                &format!(
                    "{dropped} section(s) dropped after a merge conflict — \
                     continuing with the merged sections"
                ),
            )
            .await;
        }
        let review_enabled = all_ok
            && self.section.contexts.get(run_id).is_some_and(|ctx| {
                autofix::post_merge_review_enabled(&ctx.settings) && !ctx.post_merge_review_started
            });
        if review_enabled {
            self.begin_post_merge_review(run_id).await;
            return;
        }
        let status = if all_ok {
            SectionedRunStatus::Completed
        } else {
            SectionedRunStatus::Failed
        };
        self.finish_parallel_run(run_id, status, None).await;
    }

    /// Finish the one-shot AI resolver for one conflicted section.
    ///
    /// The stored resolver prompt is consumed either way, so the action
    /// can never loop: success retries the merge once, failure restores
    /// the conflict-failed row for manual retry/drop in the sheet.
    pub(super) async fn finish_resolver(
        &mut self,
        run_id: &str,
        section_id: &str,
        status: MessageStatus,
    ) {
        if let Some(job) = self.section.jobs.get_mut(section_id) {
            job.prompt.clear();
        }
        let git = self.section.git.get(run_id).cloned();
        if status != MessageStatus::Complete {
            // Restore the clean checkout the conflict flow started from.
            if let Some((ctx, repo)) = git {
                let _ =
                    tokio::task::spawn_blocking(move || worktree::abort_merge(&ctx, &repo)).await;
            }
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
        let Some((ctx, repo)) = git else {
            return;
        };
        let index = self.section.runs.get(run_id).and_then(|run| {
            run.sections
                .iter()
                .position(|row| row.id == section_id)
                .map(|index| index as u32 + 1)
        });
        let Some(index) = index else {
            return;
        };
        let dir = worktree::worktree_dir(ctx.workspace(), run_id, index);
        let branch = worktree::section_branch(run_id, index);
        // The resolver edited the in-progress merge: verify, stage and
        // conclude it. Re-running `git merge` here would re-conflict.
        let concluded = tokio::task::spawn_blocking(move || {
            let result = worktree::conclude_resolved_merge(&ctx, &repo, &dir, &branch);
            if result.is_err() {
                worktree::abort_merge(&ctx, &repo);
            }
            result
        })
        .await;
        let failure = match concluded {
            Ok(Ok(_)) => None,
            Ok(Err(err)) => Some(err.chars().take(200).collect::<String>()),
            Err(_) => Some("resolver conclude task failed".to_owned()),
        };
        let changed = self.section.runs.get_mut(run_id).and_then(|run| {
            run.sections
                .iter_mut()
                .find(|row| row.id == section_id)
                .map(|row| {
                    match &failure {
                        None => {
                            row.status = SectionStatus::Completed;
                            row.error.clear();
                        }
                        Some(detail) => {
                            row.status = SectionStatus::Failed;
                            row.error =
                                format!("merge conflict: resolver result rejected ({detail})");
                        }
                    }
                    row.clone()
                })
        });
        if let Some(changed) = changed {
            self.persist_and_emit_section(changed).await;
        }
        if failure.is_some() {
            self.emit_notice(
                "sections",
                false,
                "AI resolver output rejected — retry the merge or drop the section",
            )
            .await;
        } else {
            self.emit_notice("sections", true, "Resolver finished — merge concluded")
                .await;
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
    pub(super) async fn retry_section_merge(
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
    pub(super) async fn finalize_resolved_run(&mut self, run_id: &str) {
        self.complete_after_merge(run_id).await;
    }

    /// Merge completed section branches one at a time with token-free git.
    pub(super) async fn merge_completed_sections(&mut self, run_id: &str) {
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
    pub(super) fn stash_resolver_prompt(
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
    pub(super) fn apply_merge_outcome(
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
    pub(super) fn has_merge_conflicts(&self, run_id: &str) -> bool {
        self.section.runs.get(run_id).is_some_and(|run| {
            run.sections.iter().any(|row| {
                row.status == SectionStatus::Failed && row.error.starts_with("merge conflict")
            })
        })
    }

    /// The directory a section job runs in, with the conflict resolver
    /// retargeted at the **main** checkout. The merge conflict lives in
    /// the main tree (that is where `merge_section_branch` left the
    /// conflicted files), so an agent spawned in the section worktree
    /// edits a different copy and the conflict survives untouched — the
    /// exact reason Orchestrator changes looked like they "never
    /// landed" and a follow-up AI found nothing to commit. Resolver jobs
    /// never spawn in sequential/read-only pipelines (their
    /// `worktree_dir` already *is* the main checkout), so retargeting is
    /// a no-op there.
    pub(super) fn resolver_working_dir(&self, job: &SectionJob) -> PathBuf {
        if !job.prompt.starts_with(autofix::RESOLVER_PREFIX) {
            return job.worktree_dir.clone();
        }
        // `section.git` maps **run id** → (GitContext, main-checkout dir)
        // for every live run; the job's section row names its run. Never
        // fall back to another run's repo (that would resolve conflicts in
        // the wrong checkout) or to the section worktree.
        for (run_id, run) in &self.section.runs {
            if run.sections.iter().any(|row| row.id == job.row.id) {
                if let Some((_, repo_dir)) = self.section.git.get(run_id) {
                    return repo_dir.clone();
                }
            }
        }
        job.worktree_dir.clone()
    }

    /// Park a conflicted run as Failed (kept in memory) for the sheet controls.
    pub(super) async fn hold_for_conflict_resolution(&mut self, run_id: &str) {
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
    pub(super) async fn resolve_section_conflict(
        &mut self,
        run_id: &str,
        section_id: &str,
        strategy: &str,
    ) {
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
    pub(super) async fn spawn_conflict_resolver(&mut self, run_id: &str, section_id: &str) {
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
        let Some((git, repo_dir)) = self.section.git.get(run_id).cloned() else {
            return;
        };
        let Some(index) = self.section.runs.get(run_id).and_then(|run| {
            run.sections
                .iter()
                .position(|row| row.id == section_id)
                .map(|index| index as u32 + 1)
        }) else {
            return;
        };
        // Replay the merge (it was aborted to keep the checkout clean) so
        // the resolver edits real conflict markers in the main checkout.
        // The stored prompt is cleared first: a second tap while the replay
        // runs then hits the "already used" guard above instead of spawning
        // a duplicate resolver. It is restored only if the replay fails.
        if let Some(stored) = self.section.jobs.get_mut(section_id) {
            stored.prompt.clear();
        }
        let branch = worktree::section_branch(run_id, index);
        let begun = tokio::task::spawn_blocking(move || {
            worktree::begin_resolver_merge(&git, &repo_dir, &branch)
        })
        .await;
        match begun {
            Ok(Ok(_)) => {}
            Ok(Err(err)) => {
                if let Some(stored) = self.section.jobs.get_mut(section_id) {
                    stored.prompt = job.prompt.clone();
                }
                let detail: String = err.chars().take(160).collect();
                self.emit_notice(
                    "sections",
                    false,
                    &format!("Could not restart the merge for the resolver: {detail}"),
                )
                .await;
                return;
            }
            Err(_) => {
                if let Some(stored) = self.section.jobs.get_mut(section_id) {
                    stored.prompt = job.prompt.clone();
                }
                return;
            }
        }
        // The run's own snapshot, not the live settings the user may have
        // changed since the run started.
        let settings = context.settings.clone();
        let active = pipeline::ModelRef::new(&job.row.provider_id, &job.row.model_id);
        let fixer = pipeline::resolve_role(&settings, autofix::fix_role(&settings), &active);
        self.spawn_section(job, &context, Some(fixer)).await;
    }
}

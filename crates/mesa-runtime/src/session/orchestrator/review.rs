//! Sequential stages, review and post-merge review.

use super::*;

impl Session {
    /// Diff the reviewer audits post-merge: the working tree (merged
    /// section commits plus any uncommitted Fix edits) against the
    /// pre-merge checkpoint saved at run start. Falls back to the plain
    /// working-tree diff when no checkpoint exists (read-only runs).
    pub(super) async fn post_merge_diff_text(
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
    pub(super) async fn finish_sequential_stage(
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
    pub(super) fn review_inputs(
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

    /// Executor/Fix outputs plus the verdict summary, for `merged_output`.
    pub(super) fn sequential_summary(
        &self,
        run_id: &str,
        verdict: &autofix::ReviewVerdict,
    ) -> String {
        let mut text = self
            .section
            .runs
            .get(run_id)
            .map(|run| {
                run.sections
                    .iter()
                    .filter(|row| {
                        matches!(
                            stage_of_title(&row.title),
                            pipeline::Stage::Execute | pipeline::Stage::Fix
                        )
                    })
                    .map(|row| format!("## {}\n\n{}", row.title, row.output))
                    .collect::<Vec<_>>()
                    .join("\n\n")
            })
            .unwrap_or_default();
        if !text.is_empty() {
            text.push_str("\n\n");
        }
        text.push_str(&review_footer(verdict));
        text
    }

    /// Terminal transition for a sequential run: persist, emit, clean up.
    pub(super) async fn finish_sequential_run(
        &mut self,
        run_id: &str,
        status: SectionedRunStatus,
        merged_output: Option<String>,
    ) {
        self.finish_sequential_run_noted(run_id, status, merged_output, None)
            .await;
    }

    /// [`Self::finish_sequential_run`] with a precise banner text, so an
    /// approval, a code rejection and an incomplete review read differently.
    pub(super) async fn finish_sequential_run_noted(
        &mut self,
        run_id: &str,
        status: SectionedRunStatus,
        merged_output: Option<String>,
        banner: Option<String>,
    ) {
        let report = self.change_report(run_id).await;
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
            super::execute::append_run_footer(&mut run.merged_output, &report, &[]);
            run.clone()
        };
        self.conv(ConvCmd::UpsertSectionedRun {
            run: final_run.clone(),
        });
        self.emit_run(&final_run).await;
        self.section.runs.remove(run_id);
        self.forget_run(run_id);
        let ok = status == SectionedRunStatus::Completed;
        let default = match status {
            SectionedRunStatus::Completed => "Orchestrator run finished",
            SectionedRunStatus::Cancelled => "Orchestrator run cancelled",
            _ => "Orchestrator run failed",
        };
        let text = banner.unwrap_or_else(|| default.to_owned());
        self.emit_notice("sections", ok, text).await;
        if status != SectionedRunStatus::Cancelled && !self.shared.host_status().ui_foreground {
            let body = if ok {
                "Orchestrator finished"
            } else {
                "Orchestrator failed"
            };
            self.post_notification("Mesa", body).await;
        }
        self.send_app_snapshot().await;
        self.drain_session(&final_run.session_id).await;
    }

    /// Whether this row is a post-merge Review/Fix stage of a Sectioned run.
    pub(super) fn is_post_merge_stage(&self, run_id: &str, section_id: &str) -> bool {
        let started = self.section.contexts.get(run_id).is_some_and(|ctx| {
            ctx.pipeline == OrchestratorPipeline::Sectioned && ctx.post_merge_review_started
        });
        let stage_row = self
            .section
            .runs
            .get(run_id)
            .and_then(|run| run.sections.iter().find(|row| row.id == section_id))
            .is_some_and(|row| {
                matches!(
                    stage_of_title(&row.title),
                    pipeline::Stage::Review | pipeline::Stage::Fix
                )
            });
        started && stage_row
    }

    /// Advance a post-merge Review/Fix row of a Sectioned run.
    pub(super) async fn finish_post_merge_stage(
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
    pub(super) async fn finish_post_merge_review(&mut self, run_id: &str, section_id: &str) {
        let Some((output, cycle, max_cycles, active_ref, settings, session_id, read_only)) =
            self.review_inputs(run_id, section_id)
        else {
            return;
        };
        let verdict = self.take_review_outcome(section_id, &output);
        let cap = if read_only { 0 } else { max_cycles };
        if autofix::next_after_review(&verdict, cycle, cap) != pipeline::Stage::Fix {
            let status = if verdict.is_pass() && self.all_non_review_completed(run_id) {
                SectionedRunStatus::Completed
            } else {
                SectionedRunStatus::Failed
            };
            let merged = self.post_merge_summary(run_id, &verdict);
            let banner = review_banner(&verdict, cap, cycle);
            self.finish_parallel_run_noted(run_id, status, Some(merged), banner)
                .await;
            return;
        }
        let next_cycle = cycle + 1;
        let issues = verdict.issues().to_vec();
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

    /// Whether this row is a Reviewer stage whose answer decides routing:
    /// a sequential `Review n` row or a Sectioned post-merge review row.
    pub(super) fn is_review_row(&self, run_id: &str, section_id: &str) -> bool {
        let titled = self
            .section
            .runs
            .get(run_id)
            .and_then(|run| run.sections.iter().find(|row| row.id == section_id))
            .is_some_and(|row| stage_of_title(&row.title) == pipeline::Stage::Review);
        titled && (self.is_sequential(run_id) || self.is_post_merge_stage(run_id, section_id))
    }

    /// Decide a finished Reviewer stage from its raw answer, before the row
    /// is persisted. An unusable answer launches the single fresh retry for
    /// this logical review; a second one settles as incomplete.
    pub(super) async fn settle_review(
        &mut self,
        run_id: &str,
        section_id: &str,
        status: MessageStatus,
        finish: &SectionFinish,
    ) -> ReviewStep {
        if status != MessageStatus::Complete || !self.is_review_row(run_id, section_id) {
            return ReviewStep::NotReview;
        }
        let outcome = mesa_proto::review_outcome(&finish.raw, finish.tools_used);
        let Some(reason) = outcome.incomplete_reason() else {
            return ReviewStep::Settled(outcome);
        };
        // Non-sensitive stage diagnostics only: never the prompt, the
        // transcript, tool arguments or any secret.
        log::warn!(
            "orchestrator review incomplete: reason={reason:?} route={} model={} \
             tools={} text_len={} attempt={}",
            finish.provider_id,
            finish.model_id,
            finish.tools_used,
            finish.raw.trim().len(),
            finish.attempt,
        );
        if self.retry_review(run_id, section_id, finish).await {
            return ReviewStep::Retrying;
        }
        ReviewStep::Settled(outcome)
    }

    /// Launch the one fresh, read-only Reviewer retry of this logical
    /// review on the original bounded diff and verification context. No
    /// Executor rerun, merge or Fixer, and the fix count is untouched.
    /// Refused after cancellation or once a retry was already spent
    /// (fallback and reattach cannot buy a second one).
    async fn retry_review(
        &mut self,
        run_id: &str,
        section_id: &str,
        finish: &SectionFinish,
    ) -> bool {
        if finish.cancelled || self.section.review_retried.contains(section_id) {
            return false;
        }
        let Some(context) = self.section.contexts.get(run_id).cloned() else {
            return false;
        };
        let Some(run) = self.section.runs.get(run_id) else {
            return false;
        };
        if run.status == SectionedRunStatus::Cancelled {
            return false;
        }
        let Some(row) = run.sections.iter().find(|row| row.id == section_id) else {
            return false;
        };
        let row = row.clone();
        let Some(mut job) = self.section.jobs.get(section_id).cloned() else {
            return false;
        };
        // The row may carry the quota-fallback model by now.
        job.row = row;
        job.prompt = autofix::review_retry_prompt(&job.prompt);
        self.section.review_retried.insert(section_id.to_owned());
        self.section
            .review_attempts
            .insert(section_id.to_owned(), finish.attempt + 1);
        self.section.jobs.insert(section_id.to_owned(), job.clone());
        self.emit_notice(
            "sections",
            false,
            "Reviewer gave no usable verdict — retrying once",
        )
        .await;
        self.spawn_section(job, &context, None).await;
        true
    }

    /// The settled decision of a finished review row (the raw-answer
    /// decision made in `settle_review`), never re-derived from display text.
    pub(super) fn take_review_outcome(&mut self, section_id: &str, output: &str) -> ReviewOutcome {
        self.section
            .review_outcomes
            .remove(section_id)
            .unwrap_or_else(|| mesa_proto::review_outcome(output, 0))
    }

    /// Whether every non-Review section (executors and fixes) completed.
    pub(super) fn all_non_review_completed(&self, run_id: &str) -> bool {
        self.section.runs.get(run_id).is_some_and(|run| {
            let mut live = 0usize;
            let all_done = run
                .sections
                .iter()
                .filter(|row| stage_of_title(&row.title) != pipeline::Stage::Review)
                .all(|row| {
                    // A dropped section is done on purpose; it must not keep
                    // the run from finishing, but at least one real section
                    // has to have completed.
                    if is_dropped_section(row) {
                        return true;
                    }
                    if row.status == SectionStatus::Completed {
                        live += 1;
                        return true;
                    }
                    false
                });
            all_done && live > 0
        })
    }

    /// Executor/Fix outputs plus the verdict summary, for `merged_output`.
    pub(super) fn post_merge_summary(
        &self,
        run_id: &str,
        verdict: &autofix::ReviewVerdict,
    ) -> String {
        let sections: Vec<SectionSummary> = self
            .section
            .runs
            .get(run_id)
            .map(|run| {
                run.sections
                    .iter()
                    .filter(|row| stage_of_title(&row.title) != pipeline::Stage::Review)
                    .cloned()
                    .collect()
            })
            .unwrap_or_default();
        let mut text = sectioned::merge_sections(&sections);
        if !text.is_empty() {
            text.push_str("\n\n");
        }
        text.push_str(&review_footer(verdict));
        text
    }

    /// Append the first post-merge Review row and spawn it on the merged
    /// target branch (main checkout) through the sequential driver.
    pub(super) async fn begin_post_merge_review(&mut self, run_id: &str) {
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
    pub(super) async fn finalize_if_complete(&mut self, run_id: &str) {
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
}

/// Verdict summary plus, for an incomplete review, what was not done.
fn review_footer(verdict: &autofix::ReviewVerdict) -> String {
    let mut text = verdict.summary();
    if verdict.incomplete_reason().is_some() {
        text.push_str("\n\nNothing was approved and no fix was started.");
        text.push_str(" The changes are left as they are; review them manually.");
    }
    text
}

/// Banner when a review rejects the changes and no fix cycle can follow.
const REJECTED_NO_FIX: &str = "Review rejected the changes — auto-fix is off or read-only";
/// Banner prefix when the fix cycles ran out with issues remaining.
const REJECTED_AFTER_FIX: &str = "Review still rejects the changes after";

/// Banner for a review that ends the run without approval, so rejection
/// and an incomplete review read differently from success. `None` for a
/// pass (the default banner applies).
pub(super) fn review_banner(verdict: &ReviewOutcome, cap: u32, cycle: u32) -> Option<String> {
    let text = match verdict {
        ReviewOutcome::Pass => return None,
        ReviewOutcome::NeedsChanges(_) if cap == 0 => REJECTED_NO_FIX.to_owned(),
        ReviewOutcome::NeedsChanges(_) => format!("{REJECTED_AFTER_FIX} {cycle} fix cycle(s)"),
        ReviewOutcome::Incomplete(reason) => format!("Review incomplete — {reason}"),
    };
    Some(text)
}

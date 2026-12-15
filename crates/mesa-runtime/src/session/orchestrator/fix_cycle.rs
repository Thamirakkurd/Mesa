//! Review-driven auto-fix cycles.

use super::*;

impl Session {
    /// Append the next `Fix n` + `Review n+1` rows, hand the issues to
    /// the Fix stage and announce the cycle. Shared by the sequential
    /// auto-fix loop and the Sectioned post-merge loop; the caller spawns
    /// the Fix row next via `spawn_next_stage`.
    pub(super) async fn append_fix_review_rows(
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
    pub(super) async fn finish_review_stage(&mut self, run_id: &str, section_id: &str) {
        let Some((output, cycle, max_cycles, active_ref, settings, session_id, read_only)) =
            self.review_inputs(run_id, section_id)
        else {
            return;
        };
        let verdict = self.take_review_outcome(section_id, &output);
        let cap = if read_only { 0 } else { max_cycles };
        if autofix::next_after_review(&verdict, cycle, cap) != pipeline::Stage::Fix {
            let status = if verdict.is_pass() {
                SectionedRunStatus::Completed
            } else {
                SectionedRunStatus::Failed
            };
            let merged = self.sequential_summary(run_id, &verdict);
            let banner = super::review::review_banner(&verdict, cap, cycle);
            self.finish_sequential_run_noted(run_id, status, Some(merged), banner)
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
}

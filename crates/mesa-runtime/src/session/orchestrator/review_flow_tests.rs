//! Review state-machine tests for both orchestrator pipelines.
//!
//! They drive `finish_section` with scripted Reviewer completions: no
//! provider, network or git is involved. A stage that is spawned fails fast
//! on the missing API key without leaving the test, so the retry and the
//! Fixer show up only as live generations in the actor state.

use std::sync::{mpsc as std_mpsc, Arc};

use mesa_proto::decode_daemon_frame;
use tokio::sync::mpsc;

use super::*;
use crate::shared::Shared;
use crate::shell::ShellLauncher;
use crate::transport::RecordingTransport;

const PASS: &str = r#"{"pass":true,"issues":[]}"#;
const FAIL: &str = r#"{"pass":false,"issues":[{"file":"a.rs","line":3,"detail":"panic"}]}"#;
const FLAGGED_PASS: &str = r#"{"pass":true,"issues":[{"file":"a.rs","detail":"bug"}]}"#;
const LOOP_TEXT: &str = "_No final summary was written. Tools used: read_file ×4, run_command ×1._";

fn settings(auto_fix: bool, read_only: bool) -> mesa_proto::SectionedSettings {
    mesa_proto::SectionedSettings {
        pipeline: OrchestratorPipeline::ExecutorReview,
        auto_fix,
        max_fix_cycles: 3,
        read_only,
        ..mesa_proto::SectionedSettings::default()
    }
}

fn finish(raw: &str, tools: usize, attempt: u32) -> SectionFinish {
    SectionFinish {
        raw: raw.to_owned(),
        tools_used: tools,
        attempt,
        cancelled: false,
        provider_id: "anthropic".to_owned(),
        model_id: "claude-test".to_owned(),
    }
}

struct Rig {
    session: Session,
    outbound: mpsc::Receiver<Vec<u8>>,
    seen: Vec<DaemonBody>,
    _dir: tempfile::TempDir,
}

impl Rig {
    fn new() -> Self {
        let transport = Arc::new(RecordingTransport::new());
        let dir = tempfile::tempdir().expect("tempdir");
        let shared = Arc::new(Shared::new(transport, dir.path().to_path_buf()));
        let (writer_tx, writer_rx) = std_mpsc::channel();
        drop(writer_rx);
        let (outbound_tx, outbound) = mpsc::channel(1024);
        Self {
            session: Session::new(shared, writer_tx, outbound_tx),
            outbound,
            seen: Vec::new(),
            _dir: dir,
        }
    }

    /// Seed a live run: a finished work row plus a running Review row.
    /// Returns `(run_id, review_id)`.
    fn seed(
        &mut self,
        settings: &mesa_proto::SectionedSettings,
        work_title: &str,
        review_title: &str,
    ) -> (String, String) {
        let run_id = "run-t".to_owned();
        let session_id = "chat-t".to_owned();
        let active = pipeline::ModelRef::new("anthropic", "claude-test");
        let mut work = stage_row(
            &run_id,
            &session_id,
            pipeline::Stage::Execute,
            settings,
            &active,
        );
        work.title = work_title.to_owned();
        work.status = SectionStatus::Completed;
        work.output = "Implemented the change.".to_owned();
        let mut review = stage_row(
            &run_id,
            &session_id,
            pipeline::Stage::Review,
            settings,
            &active,
        );
        review.title = review_title.to_owned();
        review.status = SectionStatus::Running;
        let run = SectionedRunSummary {
            id: run_id.clone(),
            session_id: session_id.clone(),
            prompt: "task".to_owned(),
            status: SectionedRunStatus::Running,
            sections: vec![work, review.clone()],
            merged_output: String::new(),
            created_at_ms: 0,
        };
        let launcher = ShellLauncher::Direct {
            program: PathBuf::from("/nonexistent/mesa-test-shell"),
            args: Vec::new(),
        };
        let repo = self._dir.path().join("repo");
        let git = GitContext::new(launcher.clone(), repo.clone());
        let context = self
            .session
            .section_context(settings, &active, launcher, &session_id, &git);
        let job = SectionJob {
            row: review.clone(),
            prompt: autofix::review_prompt("+bad line", "cargo test: ok"),
            worktree_dir: repo,
            depends_on: Vec::new(),
            verify_cmd: None,
            inspect_only: true,
        };
        self.session.section.runs.insert(run_id.clone(), run);
        self.session
            .section
            .contexts
            .insert(run_id.clone(), context);
        self.session.section.jobs.insert(review.id.clone(), job);
        (run_id, review.id)
    }

    fn seed_sequential(&mut self, settings: &mesa_proto::SectionedSettings) -> (String, String) {
        self.seed(settings, "Execute", "Review")
    }

    /// Seed a Sectioned run that already merged and started its post-merge
    /// Review row.
    fn seed_post_merge(&mut self, auto_fix: bool) -> (String, String) {
        let mut sectioned = settings(auto_fix, false);
        sectioned.pipeline = OrchestratorPipeline::Sectioned;
        let (run_id, review_id) = self.seed(&sectioned, "Parser section", "Review 1");
        if let Some(context) = self.session.section.contexts.get_mut(&run_id) {
            context.post_merge_review_started = true;
        }
        (run_id, review_id)
    }

    /// Apply one Reviewer completion the way `finalize_gen` does: the
    /// finished generation is gone before its completion is delivered.
    async fn complete(&mut self, run_id: &str, section_id: &str, raw: &str, attempt: u32) {
        let tools = if raw.trim().is_empty() { 5 } else { 0 };
        let display = if tools > 0 {
            LOOP_TEXT.to_owned()
        } else {
            raw.to_owned()
        };
        self.session.gens.remove(section_id);
        let done = finish(raw, tools, attempt);
        let status = MessageStatus::Complete;
        self.session
            .finish_section(run_id, section_id, status, None, display, done)
            .await;
    }

    fn drain(&mut self) {
        while let Ok(bytes) = self.outbound.try_recv() {
            if let Ok(frame) = decode_daemon_frame(&bytes) {
                self.seen.push(frame.body);
            }
        }
    }

    fn last_run(&mut self) -> SectionedRunSummary {
        self.drain();
        self.seen
            .iter()
            .rev()
            .find_map(|body| match body {
                DaemonBody::SectionedRunUpdated(run) => Some(run.clone()),
                _ => None,
            })
            .expect("a run frame was emitted")
    }

    fn banners(&mut self) -> Vec<String> {
        self.drain();
        self.seen
            .iter()
            .filter_map(|body| match body {
                DaemonBody::Notice(notice) => Some(notice.text.clone()),
                _ => None,
            })
            .collect()
    }

    fn has_banner(&mut self, prefix: &str) -> bool {
        let banners = self.banners();
        banners.iter().any(|text| text.starts_with(prefix))
    }

    fn retry_cancelled(&self, id: &str) -> bool {
        let gen = self.session.gens.get(id);
        gen.is_some_and(|gen| gen.token.is_cancelled())
    }

    fn live_titles(&self, run_id: &str) -> Vec<String> {
        let Some(run) = self.session.section.runs.get(run_id) else {
            return Vec::new();
        };
        run.sections.iter().map(|row| row.title.clone()).collect()
    }

    fn assert_clean(&self) {
        let section = &self.session.section;
        assert!(section.runs.is_empty());
        assert!(section.contexts.is_empty());
        assert!(section.jobs.is_empty());
        assert!(section.review_retried.is_empty());
        assert!(section.review_attempts.is_empty());
        assert!(section.review_outcomes.is_empty());
    }
}

#[tokio::test]
async fn incident_replay_ends_incomplete_after_two_attempts_and_no_fixer() {
    let mut rig = Rig::new();
    // Auto-fix on with three cycles available, as in the observed loop.
    let (run_id, review_id) = rig.seed_sequential(&settings(true, false));
    rig.complete(&run_id, &review_id, "", 0).await;
    // First empty answer: exactly one fresh Reviewer retry, nothing else.
    let retry = rig.session.gens.get(&review_id).expect("retry is running");
    assert_eq!(retry.section_attempt, 1);
    assert_eq!(rig.session.gens.len(), 1);
    assert_eq!(rig.live_titles(&run_id), ["Execute", "Review"]);
    let run = &rig.session.section.runs[&run_id];
    assert_eq!(run.sections[1].status, SectionStatus::Running);
    assert_eq!(run.status, SectionedRunStatus::Running);
    // Second empty answer: terminal incomplete review.
    rig.complete(&run_id, &review_id, "", 1).await;
    assert!(rig.session.gens.is_empty(), "no Fixer, Executor or 3rd try");
    rig.assert_clean();
    let run = rig.last_run();
    assert_eq!(run.status, SectionedRunStatus::Failed);
    assert_eq!(run.sections.len(), 2);
    assert_eq!(run.sections[0].status, SectionStatus::Completed);
    assert_eq!(run.sections[1].status, SectionStatus::Failed);
    assert!(run.sections[1].error.starts_with("Review incomplete"));
    assert!(run.merged_output.contains("Implemented the change."));
    assert!(run.merged_output.contains("Review incomplete"));
    assert!(run.merged_output.contains("review them manually"));
    assert!(!run.merged_output.contains("Review: FAIL"));
    assert!(!run.merged_output.contains("Review: PASS"));
    assert!(rig.has_banner("Review incomplete"));
    assert!(!rig.has_banner("Reviewer flagged"));
}

#[tokio::test]
async fn incomplete_then_pass_completes_the_run() {
    let mut rig = Rig::new();
    let (run_id, review_id) = rig.seed_sequential(&settings(true, false));
    rig.complete(&run_id, &review_id, "Looks plausible overall.", 0)
        .await;
    assert_eq!(rig.session.gens[&review_id].section_attempt, 1);
    rig.complete(&run_id, &review_id, PASS, 1).await;
    rig.assert_clean();
    let run = rig.last_run();
    assert_eq!(run.status, SectionedRunStatus::Completed);
    assert_eq!(run.sections[1].status, SectionStatus::Completed);
    assert!(run.merged_output.contains("Review: PASS"));
    assert!(rig.has_banner("Orchestrator run finished"));
}

#[tokio::test]
async fn malformed_then_actionable_fail_starts_one_fix_cycle() {
    let mut rig = Rig::new();
    let (run_id, review_id) = rig.seed_sequential(&settings(true, false));
    rig.complete(&run_id, &review_id, r#"{"pass": true, "issues": ["#, 0)
        .await;
    assert_eq!(rig.live_titles(&run_id), ["Execute", "Review"]);
    rig.complete(&run_id, &review_id, FAIL, 1).await;
    let titles = rig.live_titles(&run_id);
    assert_eq!(titles, ["Execute", "Review", "Fix 1", "Review 2"]);
    let context = &rig.session.section.contexts[&run_id];
    assert_eq!(context.fix_cycle, 1, "the retry never spent a fix cycle");
    assert_eq!(context.pending_issues.len(), 1);
    let fix_id = rig.session.section.runs[&run_id].sections[2].id.clone();
    assert!(rig.session.gens.contains_key(&fix_id));
    assert!(!rig.session.gens.contains_key(&review_id));
}

#[tokio::test]
async fn first_answers_route_by_the_normalised_decision() {
    #[derive(Debug, PartialEq)]
    enum Route {
        Retry,
        Fix,
        Done,
    }
    let cases = [
        ("", Route::Retry),
        ("  \n\t", Route::Retry),
        (r#"{"pass": true, "issues": ["#, Route::Retry),
        (r#"{"pass":false}"#, Route::Retry),
        (r#"{"pass":false,"issues":[]}"#, Route::Retry),
        (r#"{"pass":true,"issues":[""]}"#, Route::Retry),
        (r#"{"pass":true,"verdict":"fail"}"#, Route::Retry),
        ("The change looks reasonable.", Route::Retry),
        (FLAGGED_PASS, Route::Fix),
        (r#"{"pass":false,"issues":["real problem"]}"#, Route::Fix),
        (PASS, Route::Done),
    ];
    for (raw, expected) in cases {
        let mut rig = Rig::new();
        let (run_id, review_id) = rig.seed_sequential(&settings(true, false));
        rig.complete(&run_id, &review_id, raw, 0).await;
        let route = if rig.session.section.runs.is_empty() {
            Route::Done
        } else if rig.session.gens.contains_key(&review_id) {
            Route::Retry
        } else {
            Route::Fix
        };
        assert_eq!(route, expected, "{raw:?}");
    }
}

#[tokio::test]
async fn fix_cycle_limit_read_only_and_auto_fix_off_never_fix() {
    // The configured cycle limit is preserved.
    let mut rig = Rig::new();
    let (run_id, review_id) = rig.seed_sequential(&settings(true, false));
    if let Some(context) = rig.session.section.contexts.get_mut(&run_id) {
        context.fix_cycle = 3;
    }
    rig.complete(&run_id, &review_id, FAIL, 0).await;
    assert!(rig.session.gens.is_empty());
    let run = rig.last_run();
    assert_eq!(run.status, SectionedRunStatus::Failed);
    assert_eq!(run.sections.len(), 2);
    let limit = "Review still rejects the changes after 3 fix cycle(s)";
    assert!(rig.has_banner(limit));
    // Read-only and Auto-fix off both keep the rejection, without a Fixer.
    for (auto_fix, read_only) in [(true, true), (false, false)] {
        let mut rig = Rig::new();
        let (run_id, review_id) = rig.seed_sequential(&settings(auto_fix, read_only));
        rig.complete(&run_id, &review_id, FAIL, 0).await;
        assert!(rig.session.gens.is_empty(), "{auto_fix} {read_only}");
        let run = rig.last_run();
        assert_eq!(run.status, SectionedRunStatus::Failed);
        assert_eq!(run.sections.len(), 2);
        assert!(run.merged_output.contains("Review: FAIL (1 issue(s))"));
        assert!(rig.has_banner("Review rejected"));
    }
}

#[tokio::test]
async fn cancelled_reviewer_is_never_retried() {
    let mut rig = Rig::new();
    let (run_id, review_id) = rig.seed_sequential(&settings(true, false));
    let mut done = finish("", 5, 0);
    done.cancelled = true;
    let status = MessageStatus::Complete;
    let display = LOOP_TEXT.to_owned();
    rig.session
        .finish_section(&run_id, &review_id, status, None, display, done)
        .await;
    assert!(rig.session.gens.is_empty(), "no retry after cancellation");
    assert_eq!(rig.last_run().sections.len(), 2);
}

#[tokio::test]
async fn cancelling_during_the_retry_leaks_nothing_and_ignores_the_late_result() {
    let mut rig = Rig::new();
    let (run_id, review_id) = rig.seed_sequential(&settings(true, false));
    rig.complete(&run_id, &review_id, "", 0).await;
    assert!(rig.session.gens.contains_key(&review_id));
    rig.session.cancel_run(&run_id).await;
    assert!(rig.retry_cancelled(&review_id));
    rig.assert_clean();
    // The cancelled retry's late completion changes nothing.
    rig.complete(&run_id, &review_id, FAIL, 1).await;
    assert!(rig.session.gens.is_empty());
    rig.assert_clean();
    assert_eq!(rig.last_run().status, SectionedRunStatus::Cancelled);
}

#[tokio::test]
async fn stale_first_attempt_completion_is_ignored_during_the_retry() {
    let mut rig = Rig::new();
    let (run_id, review_id) = rig.seed_sequential(&settings(true, false));
    rig.complete(&run_id, &review_id, "", 0).await;
    // A second delivery of the replaced first attempt (now carrying a
    // verdict) must not touch the live retry.
    let status = MessageStatus::Complete;
    let late = finish(FAIL, 0, 0);
    rig.session
        .finish_section(&run_id, &review_id, status, None, FAIL.to_owned(), late)
        .await;
    assert_eq!(rig.session.gens[&review_id].section_attempt, 1);
    assert_eq!(rig.session.gens.len(), 1);
    assert_eq!(rig.live_titles(&run_id), ["Execute", "Review"]);
    let run = &rig.session.section.runs[&run_id];
    assert_eq!(run.sections[1].status, SectionStatus::Running);
    assert_eq!(rig.session.section.review_retried.len(), 1);
}

#[tokio::test]
async fn renderer_reattach_neither_restarts_nor_duplicates_the_retry() {
    let mut rig = Rig::new();
    let (run_id, review_id) = rig.seed_sequential(&settings(true, false));
    rig.complete(&run_id, &review_id, "", 0).await;
    rig.session.on_reattach(2).await;
    assert_eq!(rig.session.gens.len(), 1);
    assert_eq!(rig.session.gens[&review_id].section_attempt, 1);
    assert_eq!(rig.session.section.review_attempts[&review_id], 1);
    rig.complete(&run_id, &review_id, PASS, 1).await;
    assert_eq!(rig.last_run().status, SectionedRunStatus::Completed);
    rig.assert_clean();
}

#[tokio::test]
async fn post_merge_review_follows_the_same_rules() {
    let mut rig = Rig::new();
    let (run_id, review_id) = rig.seed_post_merge(true);
    rig.complete(&run_id, &review_id, "", 0).await;
    assert_eq!(rig.session.gens[&review_id].section_attempt, 1);
    rig.complete(&run_id, &review_id, "", 1).await;
    assert!(rig.session.gens.is_empty());
    rig.assert_clean();
    let run = rig.last_run();
    assert_eq!(run.status, SectionedRunStatus::Failed);
    assert_eq!(run.sections.len(), 2);
    assert!(run.merged_output.contains("Parser section"));
    assert!(run.merged_output.contains("Review incomplete"));
    assert!(rig.has_banner("Review incomplete"));

    // A genuine finding still starts the post-merge fix cycle.
    let mut rig = Rig::new();
    let (run_id, review_id) = rig.seed_post_merge(true);
    rig.complete(&run_id, &review_id, FAIL, 0).await;
    let titles = rig.live_titles(&run_id);
    assert_eq!(titles, ["Parser section", "Review 1", "Fix 1", "Review 2"]);
}

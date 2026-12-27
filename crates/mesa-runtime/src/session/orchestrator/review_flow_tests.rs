//! Review state-machine tests for both orchestrator pipelines.
//!
//! They drive `finish_section` with scripted Reviewer completions: no
//! provider, network or git is involved. A stage that is spawned fails fast
//! on the missing API key without leaving the test, so the retry and the
//! Fixer show up only as live generations in the actor state.

use std::sync::{mpsc as std_mpsc, Arc};

use mesa_proto::decode_daemon_frame;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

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
            prompt: autofix::review_prompt("task", "+bad line", "cargo test: ok"),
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

    /// Seed a sequential run with a live generation inserted for the Review row.
    /// Returns `(run_id, review_id, generation_id)`.
    fn seed_live(&mut self, settings: &mesa_proto::SectionedSettings) -> (String, String, u64) {
        let (run_id, review_id) = self.seed_sequential(settings);
        let handle = self
            .session
            .insert_live_gen(&review_id, "chat-t", "anthropic", "claude-test");
        if let Some(gen) = self.session.gens.get_mut(&review_id) {
            gen.section_run_id = Some(run_id.clone());
            gen.section_attempt = 0;
        }
        (run_id, review_id, handle.generation_id)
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

    /// A writable Execute job on the `cli-agy` harness for `run_id`, launched
    /// through `launcher`, with `mesa-pilot` enabled for CLI harnesses.
    fn cli_stage(&mut self, run_id: &str, launcher: ShellLauncher) -> (SectionJob, SectionContext) {
        let mut row = self.session.section.runs[run_id].sections[0].clone();
        row.status = SectionStatus::Pending;
        row.provider_id = "cli-agy".to_owned();
        row.model_id = "default".to_owned();
        let mut context = self.session.section.contexts[run_id].clone();
        context.launcher = launcher;
        let job = SectionJob {
            row,
            prompt: "write the change".to_owned(),
            worktree_dir: self._dir.path().join("repo"),
            depends_on: Vec::new(),
            verify_cmd: None,
            inspect_only: false,
        };
        self.session
            .section
            .jobs
            .insert(job.row.id.clone(), job.clone());
        self.session.pilot.mcp_enabled = Some(true);
        (job, context)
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
        (r#"{"pass":true} {"pass":false,"issues":["#, Route::Retry),
        (
            r#"Verdict: FAIL — data loss. Example: {"pass":true}"#,
            Route::Retry,
        ),
        ("PASS only if the data loss is fixed.", Route::Retry),
        (r#"{"pass":false,"issues":["N/A"]}"#, Route::Retry),
        (
            r#"{"pass":false,"issues":["No final summary was written."]}"#,
            Route::Retry,
        ),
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

#[tokio::test]
async fn second_incomplete_answer_ends_with_zero_fixers_and_zero_spent_cycles() {
    for raw in [
        r#"{"pass":true} {"pass":false,"issues":["#,
        r#"Verdict: FAIL — data loss. Example: {"pass":true}"#,
        "PASS only if the data loss is fixed.",
        r#"{"pass":false,"issues":["N/A"]}"#,
        r#"{"pass":false,"issues":["No final summary was written."]}"#,
    ] {
        let mut rig = Rig::new();
        let (run_id, review_id) = rig.seed_sequential(&settings(true, false));
        rig.complete(&run_id, &review_id, raw, 0).await;
        assert_eq!(rig.session.gens[&review_id].section_attempt, 1, "{raw}");
        rig.complete(&run_id, &review_id, raw, 1).await;
        assert!(rig.session.gens.is_empty(), "{raw}");
        rig.assert_clean();
        let run = rig.last_run();
        assert_eq!(run.status, SectionedRunStatus::Failed, "{raw}");
        assert_eq!(run.sections.len(), 2, "{raw}");
        assert!(run.merged_output.contains("Review incomplete"), "{raw}");
        assert!(!run.merged_output.contains("Review: PASS"), "{raw}");
        assert!(!run.merged_output.contains("Review: FAIL"), "{raw}");
        assert!(rig.has_banner("Review incomplete"), "{raw}");
    }
}

#[tokio::test]
async fn stale_events_from_replaced_attempt_are_rejected_at_gen_event_entry() {
    let mut rig = Rig::new();
    let (run_id, review_id, gen1) = rig.seed_live(&settings(true, false));
    assert_eq!(rig.session.pilot.keepalive_count, 1);

    // Attempt 0 finishes empty -> retry spawns gen2 with the same section id.
    rig.session
        .on_gen_event(GenEvent {
            message_id: review_id.clone(),
            generation_id: gen1,
            kind: GenEventKind::Finished {
                status: MessageStatus::Complete,
                error_text: None,
            },
        })
        .await;
    let gen2 = rig
        .session
        .gens
        .get(&review_id)
        .expect("retry generation is live")
        .generation_id;
    assert_ne!(gen2, gen1);
    assert_eq!(rig.session.gens[&review_id].section_attempt, 1);
    assert_eq!(rig.session.pilot.keepalive_count, 1);

    // Inject late events from the replaced gen1 through the real entry points.
    rig.session
        .on_gen_event(GenEvent {
            message_id: review_id.clone(),
            generation_id: gen1,
            kind: GenEventKind::Delta {
                text: "STALE-DELTA".to_owned(),
                thinking: "STALE-THINK".to_owned(),
            },
        })
        .await;
    rig.session
        .on_gen_event(GenEvent {
            message_id: review_id.clone(),
            generation_id: gen1,
            kind: GenEventKind::ToolCall(mesa_proto::ToolCallDelta {
                id: "tc-stale".to_owned(),
                name: "read_file".to_owned(),
                arguments: "{}".to_owned(),
                result: Some("ok".to_owned()),
                failed: false,
            }),
        })
        .await;
    rig.session
        .on_gen_event(GenEvent {
            message_id: review_id.clone(),
            generation_id: gen1,
            kind: GenEventKind::Usage {
                input_tokens: Some(500),
                output_tokens: Some(200),
                cached_input_tokens: 10,
                thinking_tokens: 20,
            },
        })
        .await;
    rig.session
        .on_gen_event(GenEvent {
            message_id: review_id.clone(),
            generation_id: gen1,
            kind: GenEventKind::CliSession("stale-cli".to_owned()),
        })
        .await;
    let (reply_tx, reply_rx) = tokio::sync::oneshot::channel();
    rig.session
        .on_permission_request(crate::harness::PermissionRequestMsg {
            pending: crate::harness::PendingTool {
                request_id: "req-stale".to_owned(),
                tool_name: "Bash".to_owned(),
                tool_use_id: "tu-1".to_owned(),
                input: serde_json::json!({"command": "ls"}),
                description: String::new(),
            },
            message_id: review_id.clone(),
            generation_id: gen1,
            chat_session_id: "chat-t".to_owned(),
            source_label: "Orchestrator · Review".to_owned(),
            reply: reply_tx,
        })
        .await;
    let reply = reply_rx.await.expect("stale permission denied");
    assert_eq!(reply.decision, mesa_proto::PermissionDecision::Deny);
    assert!(rig.session.pending_permissions.is_empty());

    rig.session
        .on_gen_event(GenEvent {
            message_id: review_id.clone(),
            generation_id: gen1,
            kind: GenEventKind::Finished {
                status: MessageStatus::Complete,
                error_text: None,
            },
        })
        .await;

    // Live retry gen2 must remain untouched.
    let live = rig
        .session
        .gens
        .get(&review_id)
        .expect("gen2 still running");
    assert_eq!(live.generation_id, gen2);
    assert_eq!(live.section_attempt, 1);
    assert!(live.content.is_empty());
    assert!(live.thinking.is_empty());
    assert!(live.completed_tool_calls.is_empty());
    assert_eq!(live.input_tokens, None);
    assert_eq!(rig.session.gens.len(), 1);
    assert_eq!(rig.session.pilot.keepalive_count, 1);
    assert_eq!(rig.live_titles(&run_id), ["Execute", "Review"]);

    // Now gen2 finishes with its own verdict via on_gen_event.
    rig.session
        .on_gen_event(GenEvent {
            message_id: review_id.clone(),
            generation_id: gen2,
            kind: GenEventKind::Delta {
                text: PASS.to_owned(),
                thinking: String::new(),
            },
        })
        .await;
    rig.session
        .on_gen_event(GenEvent {
            message_id: review_id.clone(),
            generation_id: gen2,
            kind: GenEventKind::Finished {
                status: MessageStatus::Complete,
                error_text: None,
            },
        })
        .await;
    assert!(rig.session.gens.is_empty());
    assert_eq!(rig.session.pilot.keepalive_count, 0);
    rig.assert_clean();
    let run = rig.last_run();
    assert_eq!(run.status, SectionedRunStatus::Completed);
    assert!(run.merged_output.contains("Review: PASS"));
    assert!(!run.merged_output.contains("STALE-DELTA"));
}

#[tokio::test]
async fn stale_events_are_rejected_after_quota_fallback_replacement() {
    let mut cfg = settings(true, false);
    cfg.quota_fallback = Some("openai::gpt-fallback".to_owned());
    let mut rig = Rig::new();
    let (run_id, review_id, gen1) = rig.seed_live(&cfg);

    rig.session
        .on_gen_event(GenEvent {
            message_id: review_id.clone(),
            generation_id: gen1,
            kind: GenEventKind::Finished {
                status: MessageStatus::Error,
                error_text: Some("429 quota exceeded".to_owned()),
            },
        })
        .await;
    let gen2 = rig
        .session
        .gens
        .get(&review_id)
        .expect("fallback generation is live")
        .generation_id;
    assert_ne!(gen2, gen1);
    assert_eq!(rig.session.pilot.keepalive_count, 1);

    // Late delta and Finished from gen1 must not affect the fallback gen2.
    rig.session
        .on_gen_event(GenEvent {
            message_id: review_id.clone(),
            generation_id: gen1,
            kind: GenEventKind::Delta {
                text: FAIL.to_owned(),
                thinking: String::new(),
            },
        })
        .await;
    rig.session
        .on_gen_event(GenEvent {
            message_id: review_id.clone(),
            generation_id: gen1,
            kind: GenEventKind::Finished {
                status: MessageStatus::Complete,
                error_text: None,
            },
        })
        .await;
    assert_eq!(rig.session.gens[&review_id].generation_id, gen2);
    assert!(rig.session.gens[&review_id].content.is_empty());
    assert_eq!(rig.live_titles(&run_id), ["Execute", "Review"]);

    // Fallback gen2 completes cleanly.
    rig.session
        .on_gen_event(GenEvent {
            message_id: review_id.clone(),
            generation_id: gen2,
            kind: GenEventKind::Delta {
                text: PASS.to_owned(),
                thinking: String::new(),
            },
        })
        .await;
    rig.session
        .on_gen_event(GenEvent {
            message_id: review_id.clone(),
            generation_id: gen2,
            kind: GenEventKind::Finished {
                status: MessageStatus::Complete,
                error_text: None,
            },
        })
        .await;
    assert!(rig.session.gens.is_empty());
    assert_eq!(rig.session.pilot.keepalive_count, 0);
    rig.assert_clean();
    assert_eq!(rig.last_run().status, SectionedRunStatus::Completed);
}

#[tokio::test]
async fn stale_events_during_cancelled_retry_leak_no_generation_or_keepalive() {
    let mut rig = Rig::new();
    let (run_id, review_id, gen1) = rig.seed_live(&settings(true, false));

    rig.session
        .on_gen_event(GenEvent {
            message_id: review_id.clone(),
            generation_id: gen1,
            kind: GenEventKind::Finished {
                status: MessageStatus::Complete,
                error_text: None,
            },
        })
        .await;
    let gen2 = rig.session.gens[&review_id].generation_id;
    assert_ne!(gen2, gen1);

    rig.session.cancel_run(&run_id).await;
    assert!(rig.retry_cancelled(&review_id));
    rig.assert_clean();

    // Old gen1 events cannot finalize or alter the cancelled retry.
    rig.session
        .on_gen_event(GenEvent {
            message_id: review_id.clone(),
            generation_id: gen1,
            kind: GenEventKind::Finished {
                status: MessageStatus::Complete,
                error_text: None,
            },
        })
        .await;
    assert_eq!(rig.session.gens[&review_id].generation_id, gen2);
    assert_eq!(rig.session.pilot.keepalive_count, 1);

    // gen2 cancellation event removes the live gen and releases keep-alive.
    rig.session
        .on_gen_event(GenEvent {
            message_id: review_id.clone(),
            generation_id: gen2,
            kind: GenEventKind::Finished {
                status: MessageStatus::Cancelled,
                error_text: None,
            },
        })
        .await;
    assert!(rig.session.gens.is_empty());
    assert_eq!(rig.session.pilot.keepalive_count, 0);
    rig.assert_clean();
    assert_eq!(rig.last_run().status, SectionedRunStatus::Cancelled);
}

#[tokio::test]
async fn api_and_cli_tasks_stamp_their_bound_generation_id_on_every_event() {
    // API path: pre-cancelled GenerationJob emits Finished with its bound id.
    let (tx, mut rx) = mpsc::unbounded_channel();
    let token = CancellationToken::new();
    token.cancel();
    let job = GenerationJob {
        message_id: "api-msg".to_owned(),
        generation_id: 42,
        request: GenerationRequest {
            provider_id: "anthropic".to_owned(),
            base_url: "https://api.anthropic.com".to_owned(),
            api_key: "test".to_owned(),
            model: "claude-test".to_owned(),
            thinking: ThinkingLevel::Off,
            turns: vec![ChatTurn::new(MessageRole::User, "hi")],
            session_id: "s1".to_owned(),
            extra_headers: Vec::new(),
            attachments: Vec::new(),
            tool_set: None,
            auto_continue_limit: 0,
            quota: mesa_proto::QuotaSettings::default(),
        },
        client: reqwest::Client::new(),
        token,
        events: tx,
        tool_workspace: None,
        pilot: None,
        kling: None,
        web_mcp: None,
        agents: None,
        local_llm: None,
        unattended: true,
        words: None,
    };
    run_generation(job).await;
    let api_event = rx.recv().await.expect("api finished event");
    assert_eq!(api_event.generation_id, 42);
    assert!(matches!(
        api_event.kind,
        GenEventKind::Finished {
            status: MessageStatus::Cancelled,
            ..
        }
    ));

    // CLI path: fake claude script emits Delta, PermissionRequestMsg, and Finished with id 77.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().expect("tempdir");
        let script = dir.path().join("fake-claude");
        std::fs::write(
            &script,
            concat!(
                "#!/bin/sh\n",
                "IFS= read -r _prompt\n",
                "printf '%s\\n' '{\"type\":\"control_request\",\"request_id\":\"r1\",",
                "\"request\":{\"subtype\":\"can_use_tool\",\"tool_name\":\"Bash\",",
                "\"tool_use_id\":\"t1\",\"input\":{\"command\":\"echo hi\"}}}'\n",
                "IFS= read -r _reply\n",
                "printf '%s\\n' ",
                "'{\"type\":\"result\",\"subtype\":\"success\",\"result\":\"ok\"}'\n",
            ),
        )
        .expect("write script");
        let mut perms = std::fs::metadata(&script).expect("meta").permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&script, perms).expect("chmod");
        let (tx, mut rx) = mpsc::unbounded_channel();
        let (ptx, mut prx) = mpsc::unbounded_channel();
        let run = HarnessRun {
            id: HarnessId::Claude,
            message_id: "cli-msg".to_owned(),
            generation_id: 77,
            token: CancellationToken::new(),
            events: tx,
            launcher: ShellLauncher::Direct {
                program: PathBuf::from("/bin/sh"),
                args: vec![script.to_string_lossy().into_owned()],
            },
            workspace: None,
            guest_cwd: None,
            prompt: "review".to_owned(),
            model: "default".to_owned(),
            permission_mode: "plan".to_owned(),
            read_only: false,
            resume: None,
            fresh_prompt: None,
            steer: None,
            extra_env: Vec::new(),
            permission_tx: Some(ptx),
            chat_session_id: "s1".to_owned(),
            source_label: "Claude · opus".to_owned(),
            plan_mode: false,
            effort: None,
            agy_settings: None,
            pilot: None,
        };
        let handle = tokio::spawn(run_harness(run));
        let req = tokio::time::timeout(std::time::Duration::from_secs(10), prx.recv())
            .await
            .expect("perm timeout")
            .expect("perm msg");
        assert_eq!(req.generation_id, 77);
        let _ = req.reply.send(crate::harness::PermissionReply::default());
        handle.await.expect("harness task");
        let mut count = 0usize;
        while let Ok(ev) = rx.try_recv() {
            assert_eq!(ev.generation_id, 77);
            count += 1;
        }
        assert!(count >= 1);
    }
}

/// Leave the CLI bridge the way a Stop after one used CLI run does: blocked,
/// with the stopped run already retired.
fn stop_and_retire_a_cli_run(pilot: &Arc<crate::pilot::PilotService>) {
    use crate::pilot::CallScope;

    pilot.register_harness("sec-a", 1, CancellationToken::new(), true);
    drop(
        pilot
            .admit(&CallScope::Bridge(pilot.bridge_lease()))
            .expect("the bridge acts before Stop"),
    );
    assert!(pilot.user_stop());
    assert!(pilot.release_harness("sec-a", 1), "A was stopped");
    assert!(pilot
        .admit(&CallScope::Bridge(pilot.bridge_lease()))
        .is_err());
}

/// Feed events to the session until one matches, and return it **unfed**.
async fn next_gen_event(
    session: &mut Session,
    gen_rx: &mut mpsc::UnboundedReceiver<GenEvent>,
    matches: impl Fn(&GenEvent) -> bool,
) -> GenEvent {
    loop {
        let ev = tokio::time::timeout(std::time::Duration::from_secs(10), gen_rx.recv())
            .await
            .expect("a generation event arrives in time")
            .expect("the generation channel is open");
        if matches(&ev) {
            return ev;
        }
        session.on_gen_event(ev).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn orchestrator_cli_that_fails_to_spawn_keeps_the_stopped_bridge_blocked() {
    use crate::harness::spawn_gate::SpawnGate;
    use crate::pilot::stop::BRIDGE_BLOCKED;
    use crate::pilot::CallScope;

    let mut rig = Rig::new();
    let pilot = rig.session.shared.pilot();
    stop_and_retire_a_cli_run(&pilot);
    let (run_id, _review_id) = rig.seed_sequential(&settings(false, false));
    let missing = rig._dir.path().join("missing-cli-shell");
    let gate = SpawnGate::install(&missing);
    let (job, context) = rig.cli_stage(
        &run_id,
        ShellLauncher::Direct {
            program: missing,
            args: Vec::new(),
        },
    );
    let section_id = job.row.id.clone();
    let mut gen_rx = rig.session.gen_rx.take().expect("generation receiver");

    // An explicit stage launch registers the run and pauses right before spawn.
    rig.session
        .spawn_section_with_arm(job, &context, None, true)
        .await;
    let generation = rig.session.gens[&section_id].generation_id;
    tokio::time::timeout(std::time::Duration::from_secs(5), gate.reached())
        .await
        .expect("the stage reached the pause right before its spawn");
    let during = pilot.bridge_lease();
    assert_eq!(
        pilot.admit(&CallScope::Bridge(during)).err().as_deref(),
        Some(BRIDGE_BLOCKED),
        "a connection during the pending launch acts on nothing"
    );

    // The real spawn fails: no start signal, bridge still shut until cleanup.
    gate.release();
    let finished = next_gen_event(&mut rig.session, &mut gen_rx, |ev| {
        ev.message_id == section_id
            && ev.generation_id == generation
            && matches!(ev.kind, GenEventKind::Finished { .. })
    })
    .await;
    assert!(matches!(
        &finished.kind,
        GenEventKind::Finished {
            status: MessageStatus::Error,
            ..
        }
    ));
    assert!(pilot
        .admit(&CallScope::Bridge(pilot.bridge_lease()))
        .is_err());
    rig.session.on_gen_event(finished).await;
    assert!(!rig.session.gens.contains_key(&section_id), "cleaned up");

    // A fresh connection after cleanup and the one from the pause: denied.
    let after = pilot.bridge_lease();
    for lease in [during, after] {
        assert_eq!(
            pilot.admit(&CallScope::Bridge(lease)).err().as_deref(),
            Some(BRIDGE_BLOCKED)
        );
    }
    assert!(!pilot.is_stoppable());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn orchestrator_cli_whose_guest_program_fails_keeps_the_stopped_bridge_blocked() {
    use crate::harness::fake_guest::GuestCli;

    // The outer launcher spawns, but the guest has no `agy` to find.
    guest_stage_that_never_starts_keeps_the_stopped_bridge_blocked(
        GuestCli::Missing,
        "command not found",
    )
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn orchestrator_cli_that_resolves_but_cannot_execute_keeps_the_stopped_bridge_blocked() {
    use crate::harness::fake_guest::GuestCli;

    // Lookup succeeds (an executable `agy` is on the guest PATH) but its
    // interpreter line names a missing file, so executing it fails.
    guest_stage_that_never_starts_keeps_the_stopped_bridge_blocked(
        GuestCli::BadInterpreter,
        "did not start inside the guest",
    )
    .await;
}

async fn guest_stage_that_never_starts_keeps_the_stopped_bridge_blocked(
    cli: crate::harness::fake_guest::GuestCli,
    expected_error: &str,
) {
    use crate::harness::fake_guest::FakeGuest;
    use crate::pilot::stop::BRIDGE_BLOCKED;
    use crate::pilot::CallScope;

    let mut rig = Rig::new();
    let pilot = rig.session.shared.pilot();
    stop_and_retire_a_cli_run(&pilot);
    let (run_id, _review_id) = rig.seed_sequential(&settings(false, false));
    let guest = FakeGuest::new(rig._dir.path(), cli);
    let (job, context) = rig.cli_stage(&run_id, guest.launcher.clone());
    let section_id = job.row.id.clone();
    let mut gen_rx = rig.session.gen_rx.take().expect("generation receiver");

    rig.session
        .spawn_section_with_arm(job, &context, None, true)
        .await;
    let generation = rig.session.gens[&section_id].generation_id;
    guest.outer_spawned().await;

    // Process everything already queued: the spawn alone authorizes nothing.
    let mut saw_started = false;
    while let Ok(ev) = gen_rx.try_recv() {
        saw_started |= ev.generation_id == generation && ev.kind == GenEventKind::Started;
        rig.session.on_gen_event(ev).await;
    }
    let during = pilot.bridge_lease();
    assert_eq!(
        pilot.admit(&CallScope::Bridge(during)).err().as_deref(),
        Some(BRIDGE_BLOCKED),
        "a connection while only the outer launcher runs acts on nothing"
    );

    // The guest fails: the stage finishes with the launch error.
    guest.run_guest();
    let finished = loop {
        let ev = tokio::time::timeout(std::time::Duration::from_secs(10), gen_rx.recv())
            .await
            .expect("a generation event arrives in time")
            .expect("the generation channel is open");
        if ev.message_id == section_id && ev.generation_id == generation {
            saw_started |= ev.kind == GenEventKind::Started;
            if matches!(ev.kind, GenEventKind::Finished { .. }) {
                break ev;
            }
        }
        rig.session.on_gen_event(ev).await;
    };
    assert!(
        !saw_started,
        "a failing guest program never reports a start"
    );
    match &finished.kind {
        GenEventKind::Finished { status, error_text } => {
            assert_eq!(*status, MessageStatus::Error);
            assert!(
                error_text
                    .as_deref()
                    .unwrap_or_default()
                    .contains(expected_error),
                "the launch error is visible: {error_text:?}"
            );
        }
        other => panic!("unexpected event {other:?}"),
    }
    assert!(pilot
        .admit(&CallScope::Bridge(pilot.bridge_lease()))
        .is_err());
    rig.session.on_gen_event(finished).await;
    assert!(!rig.session.gens.contains_key(&section_id), "cleaned up");

    let after = pilot.bridge_lease();
    for lease in [during, after] {
        assert_eq!(
            pilot.admit(&CallScope::Bridge(lease)).err().as_deref(),
            Some(BRIDGE_BLOCKED)
        );
    }
    assert!(!pilot.is_stoppable());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn orchestrator_cli_start_reopens_the_stopped_bridge_only_after_its_start_signal() {
    use crate::pilot::CallScope;

    let mut rig = Rig::new();
    let pilot = rig.session.shared.pilot();
    stop_and_retire_a_cli_run(&pilot);
    let before_request = pilot.bridge_lease();
    let (run_id, _review_id) = rig.seed_sequential(&settings(false, false));
    let (job, context) = rig.cli_stage(
        &run_id,
        ShellLauncher::Direct {
            program: PathBuf::from("/bin/sh"),
            args: vec!["-c".to_owned(), "sleep 30".to_owned()],
        },
    );
    let section_id = job.row.id.clone();
    let mut gen_rx = rig.session.gen_rx.take().expect("generation receiver");

    rig.session
        .spawn_section_with_arm(job, &context, None, true)
        .await;
    let generation = rig.session.gens[&section_id].generation_id;
    let startup = pilot.bridge_lease();
    assert!(pilot.admit(&CallScope::Bridge(startup)).is_err());

    // A start signal from another generation of the section is ignored.
    rig.session
        .on_gen_event(GenEvent {
            message_id: section_id.clone(),
            generation_id: generation + 1_000,
            kind: GenEventKind::Started,
        })
        .await;
    assert!(pilot.admit(&CallScope::Bridge(startup)).is_err());

    // The section's own positive start signal reopens it for new sockets.
    let started = next_gen_event(&mut rig.session, &mut gen_rx, |ev| {
        ev.message_id == section_id
            && ev.generation_id == generation
            && ev.kind == GenEventKind::Started
    })
    .await;
    assert!(
        pilot.admit(&CallScope::Bridge(startup)).is_err(),
        "the process existing is not enough until the session accepts the signal"
    );
    rig.session.on_gen_event(started).await;
    drop(
        pilot
            .admit(&CallScope::Bridge(startup))
            .expect("a socket from startup acts"),
    );
    drop(
        pilot
            .admit(&CallScope::Bridge(pilot.bridge_lease()))
            .expect("a fresh socket acts"),
    );
    assert!(
        pilot.admit(&CallScope::Bridge(before_request)).is_err(),
        "sockets older than the request stay blocked"
    );
    rig.session.gens[&section_id].token.cancel();
}

#[tokio::test]
async fn a_failed_section_ends_all_that_wait_for_it_and_the_run() {
    let mut rig = Rig::new();
    let mut settings = settings(false, true);
    settings.pipeline = OrchestratorPipeline::Sectioned;
    let (run_id, _) = rig.seed(&settings, "First", "Second");
    let repo = rig._dir.path().join("repo");
    let run = rig.session.section.runs.get_mut(&run_id).expect("run");
    let mut third = run.sections[1].clone();
    third.id = "sec-third".to_owned();
    third.title = "Third".to_owned();
    run.sections.push(third);
    run.sections[0].status = SectionStatus::Failed;
    run.sections[1].status = SectionStatus::Pending;
    run.sections[2].status = SectionStatus::Pending;
    // The third waits for the second, which waits for the first.
    let rows = run.sections.clone();
    let waiting = rows[1..].iter().zip(&rows).map(|(row, before)| SectionJob {
        row: row.clone(),
        prompt: "work".to_owned(),
        worktree_dir: repo.clone(),
        depends_on: vec![before.id.clone()],
        verify_cmd: None,
        inspect_only: false,
    });
    // In this order the third is looked at before the second has failed.
    let waiting = waiting.rev().collect();
    rig.session.section.ready.insert(run_id.clone(), waiting);

    rig.session.spawn_wave(&run_id).await;
    rig.session.finalize_if_complete(&run_id).await;
    assert!(rig.session.gens.is_empty());
    let run = rig.last_run();
    assert_eq!(run.status, SectionedRunStatus::Failed);
    let failed = |row: &SectionSummary| row.status == SectionStatus::Failed;
    assert!(run.sections.iter().all(failed));
}

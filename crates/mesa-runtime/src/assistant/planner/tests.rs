use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex as StdMutex;
use std::time::Instant;

use super::prompt::looks_like_image_rejection;
use super::reply::LineBuffer;
use super::*;

/// Scripted device: fixed activity/elements, recorded commands.
struct MockDevice {
    activity: String,
    elements: Vec<ElementNode>,
    confirm_answer: bool,
    screen_changes: StdMutex<VecDeque<bool>>,
    seq: AtomicU64,
    executed: StdMutex<Vec<String>>,
    confirms: StdMutex<Vec<String>>,
    /// Commands whose execution fails, with the reason.
    failures: StdMutex<Vec<(String, String)>>,
}

impl MockDevice {
    fn new(elements: Vec<ElementNode>) -> Self {
        Self {
            activity: "com.example/.Main".to_owned(),
            elements,
            confirm_answer: true,
            screen_changes: StdMutex::new(VecDeque::new()),
            seq: AtomicU64::new(1),
            executed: StdMutex::new(Vec::new()),
            confirms: StdMutex::new(Vec::new()),
            failures: StdMutex::new(Vec::new()),
        }
    }

    /// Make any command containing `needle` fail with `reason`.
    fn fail_on(&self, needle: &str, reason: &str) -> &Self {
        self.failures
            .lock()
            .unwrap()
            .push((needle.to_owned(), reason.to_owned()));
        self
    }

    fn with_screen(&self, changes: impl IntoIterator<Item = bool>) -> &Self {
        self.screen_changes.lock().unwrap().extend(changes);
        self
    }

    fn executed(&self) -> Vec<String> {
        self.executed.lock().unwrap().clone()
    }
}

impl PlannerDevice for MockDevice {
    fn activity(&self) -> BoxFuture<'_, String> {
        Box::pin(async move { self.activity.clone() })
    }

    fn elements(&self) -> BoxFuture<'_, Vec<ElementNode>> {
        Box::pin(async move { self.elements.clone() })
    }

    fn execute(&self, cmd: AssistantCmd) -> BoxFuture<'_, ExecOutcome> {
        let canonical = cmd.to_canonical();
        self.executed.lock().unwrap().push(canonical.clone());
        self.seq.fetch_add(1, Ordering::SeqCst);
        let failure = self
            .failures
            .lock()
            .unwrap()
            .iter()
            .find(|(needle, _)| canonical.contains(needle.as_str()))
            .map(|(_, reason)| reason.clone());
        Box::pin(async move {
            match failure {
                Some(reason) => ExecOutcome::Failed(reason),
                None => ExecOutcome::Executed,
            }
        })
    }

    fn confirm(
        &self,
        confirm_id: String,
        _summary: String,
        _reason: String,
    ) -> BoxFuture<'_, bool> {
        self.confirms.lock().unwrap().push(confirm_id);
        let answer = self.confirm_answer;
        Box::pin(async move { answer })
    }

    fn frame_seq(&self) -> u64 {
        self.seq.load(Ordering::SeqCst)
    }

    fn wait_screen_change(&self, _after_seq: u64) -> BoxFuture<'_, bool> {
        let next = self
            .screen_changes
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or(true);
        Box::pin(async move { next })
    }
}

/// Streams one scripted reply per turn, in small chunks.
struct MockModel {
    replies: StdMutex<VecDeque<String>>,
    prompts: StdMutex<Vec<String>>,
    chunk: usize,
}

impl MockModel {
    fn new(replies: impl IntoIterator<Item = &'static str>) -> Self {
        Self {
            replies: StdMutex::new(replies.into_iter().map(str::to_owned).collect()),
            prompts: StdMutex::new(Vec::new()),
            chunk: 4,
        }
    }
}

impl PlannerModel for MockModel {
    fn stream<'a>(
        &'a self,
        prompt: String,
        on_delta: &'a mut (dyn FnMut(&str) + Send),
    ) -> BoxFuture<'a, Result<(), String>> {
        self.prompts.lock().unwrap().push(prompt);
        let reply = self.replies.lock().unwrap().pop_front().unwrap_or_default();
        let chunk = self.chunk;
        let reply_chars: Vec<char> = reply.chars().collect();
        Box::pin(async move {
            for part in reply_chars.chunks(chunk.max(1)) {
                let text: String = part.iter().collect();
                on_delta(&text);
            }
            Ok(())
        })
    }
}

/// Fails the first N turns the way a text-only provider rejects images.
struct RejectingModel {
    inner: MockModel,
    rejections: StdMutex<usize>,
    seen: StdMutex<Vec<String>>,
}

impl PlannerModel for RejectingModel {
    fn stream<'a>(
        &'a self,
        prompt: String,
        on_delta: &'a mut (dyn FnMut(&str) + Send),
    ) -> BoxFuture<'a, Result<(), String>> {
        self.seen.lock().unwrap().push(prompt.clone());
        let mut rejections = self.rejections.lock().unwrap();
        if *rejections > 0 {
            *rejections -= 1;
            return Box::pin(async move {
                Err("400 Bad Request: image input is not supported".to_owned())
            });
        }
        drop(rejections);
        self.inner.stream(prompt, on_delta)
    }
}

fn node(index: u32, role: &str, text: &str) -> ElementNode {
    ElementNode {
        ref_id: format!("e{index}"),
        index,
        role: role.to_owned(),
        text: text.to_owned(),
        enabled: true,
        clickable: true,
        cx: 100,
        cy: 100 * index as i32,
        width: 100,
        height: 40,
        ..ElementNode::default()
    }
}

/// Run a planner session and return (events, status).
async fn run(
    mode: AssistantMode,
    device: &MockDevice,
    model: &dyn PlannerModel,
) -> (Vec<PlannerEvent>, AssistantStatus) {
    let cancel = CancellationToken::new();
    let ctx = PlannerContext {
        mode,
        device,
        model,
        ring: None,
        cancel,
        width: 1080,
        height: 2400,
        task: Some("do it"),
    };
    let mut state = PlannerState::new();
    let mut events = Vec::new();
    let mut sink = |event: PlannerEvent| events.push(event);
    let outcome = run_planner(ctx, &mut state, &mut sink).await;
    (events, outcome.status())
}

fn commands(events: &[PlannerEvent]) -> Vec<String> {
    events
        .iter()
        .filter_map(|event| match event {
            PlannerEvent::Command(line) => Some(line.clone()),
            _ => None,
        })
        .collect()
}

struct StreamingNavigation<'a>(&'a MockDevice, &'static str);

impl PlannerModel for StreamingNavigation<'_> {
    fn stream<'a>(
        &'a self,
        _: String,
        on_delta: &'a mut (dyn FnMut(&str) + Send),
    ) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async move {
            on_delta("open You");
            tokio::task::yield_now().await;
            assert!(self.0.executed().is_empty());
            on_delta("Tube\n");
            tokio::task::yield_now().await;
            assert_eq!(self.0.executed(), ["open YouTube"]);
            if self.1.is_empty() {
                return Err("400 Bad Request: image input is not supported".into());
            }
            on_delta(self.1);
            Ok(())
        })
    }
}

#[tokio::test]
async fn completed_navigation_overlaps_generation_and_never_replays() {
    for (tail, expected) in [("done \"Opened\"\n", "Done"), ("", "Error")] {
        let device = MockDevice::new(Vec::new());
        let model = StreamingNavigation(&device, tail);
        let (_, status) = run(AssistantMode::Act, &device, &model).await;
        assert_eq!(status.label, expected);
        assert_eq!(device.executed(), ["open YouTube"]);
    }
}

#[tokio::test]
async fn a_text_only_model_retries_the_turn_from_the_ui_tree() {
    let device = MockDevice::new(vec![node(1, "Button", "Continue")]);
    device.with_screen([true]);
    let ring = FrameRing::default();
    let frame = crate::assistant::screen::tests::sample();
    ring.push_with_thumb(
        frame.jpeg,
        frame.width,
        frame.height,
        vec![
            1;
            (crate::assistant::frame_ring::THUMB_WIDTH * crate::assistant::frame_ring::THUMB_HEIGHT)
                as usize
        ],
        "com.example/.Main".to_owned(),
    );
    let model = RejectingModel {
        inner: MockModel::new(["tap #1\ndone \"finished\"\n"]),
        rejections: StdMutex::new(1),
        seen: StdMutex::new(Vec::new()),
    };
    let cancel = CancellationToken::new();
    let ctx = PlannerContext {
        mode: AssistantMode::Act,
        device: &device,
        model: &model,
        ring: Some(&ring),
        cancel,
        width: 1080,
        height: 2400,
        task: Some("continue"),
    };
    let mut state = PlannerState::new();
    let mut events = Vec::new();
    let mut sink = |event: PlannerEvent| events.push(event);
    let status = run_planner(ctx, &mut state, &mut sink).await.status();
    // The run continues instead of dying on the 400, and remembers it.
    assert!(!state.supports_vision());
    assert_eq!(device.executed(), vec!["tap 100 100".to_owned()]);
    assert_eq!(status.label, "Done");
    assert!(events.iter().any(|event| matches!(
        event,
        PlannerEvent::Notice(note) if note.contains("UI tree")
    )));
    // The retry prompt tells the model to work from #N elements.
    let prompts = model.seen.lock().unwrap();
    assert_eq!(prompts.len(), 2);
    assert!(prompts[1].contains("no screenshot"));
    assert!(prompts[1].contains("#1"));
}

#[test]
fn image_rejections_are_recognised_from_provider_errors() {
    assert!(looks_like_image_rejection(
        "400 Bad Request: image input is not supported by this model"
    ));
    assert!(looks_like_image_rejection(
        "HTTP 400 invalid content type image/jpeg"
    ));
    assert!(looks_like_image_rejection(
        "Unsupported media type (HTTP 415)"
    ));
    assert!(looks_like_image_rejection(
        "HTTP 400: user message content must be a string"
    ));
    assert!(looks_like_image_rejection("HTTP 422: image unsupported"));
    assert!(!looks_like_image_rejection("HTTP 429: 400 image requests"));
    assert!(!looks_like_image_rejection("401 Unauthorized"));
    assert!(!looks_like_image_rejection(
        "400 Bad Request: unknown model"
    ));
}

#[tokio::test]
async fn guide_mode_explains_instead_of_silently_dropping_open() {
    let device = MockDevice::new(vec![node(1, "Button", "YouTube")]);
    let model = MockModel::new(["open YouTube\ndone \"explained\"\n"]);
    let cancel = CancellationToken::new();
    let ctx = PlannerContext {
        mode: AssistantMode::Guide,
        device: &device,
        model: &model,
        ring: None,
        cancel,
        width: 1080,
        height: 2400,
        task: Some("open YouTube"),
    };
    let mut state = PlannerState::new();
    let mut events = Vec::new();
    let mut sink = |event: PlannerEvent| events.push(event);
    let status = run_planner(ctx, &mut state, &mut sink).await.status();
    assert!(device.executed().is_empty(), "Guide must never launch apps");
    assert!(
        events
            .iter()
            .any(|event| matches!(event, PlannerEvent::Notice(text) if text == GUIDE_MODE_REFUSAL)),
        "guide mode must explain why nothing happened: {events:?}"
    );
    assert_eq!(status.label, "Done");
}

#[tokio::test]
async fn guide_mode_refuses_acting_lines() {
    let device = MockDevice::new(vec![node(1, "Button", "Send")]);
    let model = MockModel::new(["tap #1\nsay \"that is the send button\"\ndone \"explained\"\n"]);
    let (events, status) = run(AssistantMode::Guide, &device, &model).await;
    assert!(
        device.executed().is_empty(),
        "Guide must never inject input"
    );
    assert!(events
        .iter()
        .any(|e| matches!(e, PlannerEvent::Notice(n) if n.contains("Guide"))));
    assert!(matches!(events.last(), Some(PlannerEvent::Done(_))));
    assert_eq!(status.label, "Done");
}

#[tokio::test]
async fn act_mode_executes_each_line_in_order() {
    let device = MockDevice::new(vec![node(1, "Button", "Continue")]);
    device.with_screen([true, true]);
    let model = MockModel::new(["tap #1\ntap 10 20\ndone \"finished\"\n"]);
    let (events, status) = run(AssistantMode::Act, &device, &model).await;
    assert_eq!(
        device.executed(),
        vec!["tap 100 100".to_owned(), "tap 10 20".to_owned()]
    );
    assert_eq!(commands(&events), vec!["tap #1", "tap 10 20"]);
    assert_eq!(status.label, "Done");
}

#[tokio::test]
async fn dry_run_plans_without_executing() {
    let device = MockDevice::new(vec![node(1, "Button", "Continue")]);
    let model = MockModel::new(["tap #1\ndone \"planned\"\n"]);
    let (events, _) = run(AssistantMode::DryRun, &device, &model).await;
    assert!(device.executed().is_empty());
    assert_eq!(commands(&events), vec!["tap #1"]);
}

#[tokio::test]
async fn risky_action_waits_for_confirmation() {
    let device = MockDevice::new(vec![node(1, "Button", "Send")]);
    device.with_screen([true]);
    let model = MockModel::new(["tap #1\ndone \"sent\"\n"]);
    let (events, status) = run(AssistantMode::Act, &device, &model).await;
    assert_eq!(device.confirms.lock().unwrap().len(), 1);
    assert!(events
        .iter()
        .any(|e| matches!(e, PlannerEvent::Confirm { .. })));
    assert!(events.iter().any(|e| matches!(e, PlannerEvent::Done(_))));
    assert_eq!(status.label, "Done");
}

#[tokio::test]
async fn a_no_stops_the_task() {
    let mut device = MockDevice::new(vec![node(1, "Button", "Delete")]);
    device.confirm_answer = false;
    let model = MockModel::new(["tap #1\ntap 10 20\ndone \"x\"\n"]);
    let (_, status) = run(AssistantMode::Act, &device, &model).await;
    assert!(device.executed().is_empty(), "denied action must not run");
    assert_eq!(status.label, "Stopped");
}

#[tokio::test]
async fn done_after_a_no_op_action_is_rejected() {
    let device = MockDevice::new(vec![node(1, "Button", "Open")]);
    // The action produced no screen change.
    device.with_screen([false]);
    let model = MockModel::new([
        "tap 10 20\ndone \"opened\"\n",
        "tap 30 40\ndone \"really opened\"\n",
    ]);
    let (events, status) = run(AssistantMode::Act, &device, &model).await;
    assert!(events
        .iter()
        .any(|e| matches!(e, PlannerEvent::Notice(n) if n.contains("no visible change"))));
    assert!(events.iter().any(|e| matches!(e, PlannerEvent::Done(_))));
    assert_eq!(status.label, "Done");
}

#[tokio::test]
async fn malformed_lines_are_reported_and_skipped() {
    let device = MockDevice::new(vec![]);
    let model = MockModel::new(["tap\nkey F13\ndone \"ok\"\n"]);
    let (events, _) = run(AssistantMode::Act, &device, &model).await;
    let notices = events
        .iter()
        .filter(|e| matches!(e, PlannerEvent::Notice(_)))
        .count();
    assert_eq!(notices, 2, "{events:?}");
    assert!(device.executed().is_empty());
}

#[tokio::test]
async fn identical_turns_stop_as_stuck() {
    let device = MockDevice::new(vec![node(1, "Button", "Retry")]);
    device.with_screen([true, true, true]);
    let model = MockModel::new(["tap 10 20\n", "tap 10 20\n", "tap 10 20\n"]);
    let (events, status) = run(AssistantMode::Act, &device, &model).await;
    assert!(events
        .iter()
        .any(|e| matches!(e, PlannerEvent::Finished(r) if r.contains("stuck"))));
    assert_eq!(status.label, "Stopped");
}

#[tokio::test]
async fn cancellation_pauses_the_run() {
    let device = MockDevice::new(vec![]);
    let model = MockModel::new(["say \"hi\"\n"]);
    let cancel = CancellationToken::new();
    cancel.cancel();
    let ctx = PlannerContext {
        mode: AssistantMode::Act,
        device: &device,
        model: &model,
        ring: None,
        cancel,
        width: 1080,
        height: 2400,
        task: Some("say hi"),
    };
    let mut state = PlannerState::new();
    let mut events = Vec::new();
    let mut sink = |event: PlannerEvent| events.push(event);
    let status = run_planner(ctx, &mut state, &mut sink).await.status();
    assert_eq!(status.label, "Paused");
    assert!(events.is_empty());
}

#[test]
fn line_buffer_splits_on_newlines_and_flushes_the_rest() {
    let mut buffer = LineBuffer::default();
    assert!(buffer.push("tap 1").is_empty());
    assert_eq!(
        buffer.push(" 2\ntap 3\n"),
        vec!["tap 1 2\n".to_owned(), "tap 3\n".to_owned()]
    );
    assert_eq!(
        buffer.finish(),
        None,
        "nothing left after a trailing newline"
    );
    let mut buffer = LineBuffer::default();
    buffer.push("done \"tail\"");
    assert_eq!(buffer.finish(), Some("done \"tail\"".to_owned()));
}

/// Hardcoded common commands are removed: every utterance routes to the model.
#[tokio::test]
async fn all_utterances_route_to_model_without_instant_bypass() {
    let device = MockDevice::new(vec![node(1, "Button", "Home")]);
    device.with_screen([true]);
    let model = MockModel::new(["scroll 540 1200 0 600\ndone \"Scrolled down\"\n"]);
    let ctx = PlannerContext {
        mode: AssistantMode::Act,
        device: &device,
        model: &model,
        ring: None,
        cancel: CancellationToken::new(),
        width: 1080,
        height: 2400,
        task: Some("scroll down"),
    };
    let mut state = PlannerState::new();
    let mut events = Vec::new();
    let mut sink = |event: PlannerEvent| events.push(event);
    let outcome = run_planner(ctx, &mut state, &mut sink).await;
    assert_eq!(outcome.status().label, "Done");
    assert_eq!(
        model.prompts.lock().unwrap().len(),
        1,
        "every phrase must reach the model"
    );
    assert_eq!(device.executed().len(), 1, "{events:?}");
}

/// A failed launch surfaces the failure reason to the model and notice stream.
#[tokio::test]
async fn a_failed_action_surfaces_reason_and_continues() {
    let device = MockDevice::new(vec![node(1, "Button", "Home")]);
    device.fail_on("open", "App 'YouTube' is not installed.");
    let model = MockModel::new(["open youtube\n", "done \"YouTube is not installed.\"\n"]);
    let ctx = PlannerContext {
        mode: AssistantMode::Act,
        device: &device,
        model: &model,
        ring: None,
        cancel: CancellationToken::new(),
        width: 1080,
        height: 2400,
        task: Some("open youtube"),
    };
    let mut state = PlannerState::new();
    let mut events = Vec::new();
    let mut sink = |event: PlannerEvent| events.push(event);
    let outcome = run_planner(ctx, &mut state, &mut sink).await;
    assert_eq!(outcome.status().label, "Done");
    assert!(
        events.iter().any(|event| matches!(
            event,
            PlannerEvent::Notice(note) if note.contains("not installed")
        )),
        "the failure reason must reach notices: {events:?}"
    );
    // Small models then searched for the name, pressed a suggestion and called it open.
    assert_eq!(model.prompts.lock().unwrap().len(), 1);
    let said = PlannerEvent::Done("App 'YouTube' is not installed.".to_owned());
    assert!(events.contains(&said), "{events:?}");
}

/// A false "Plan mode is still on" refusal in Act mode triggers one corrective retry.
#[tokio::test]
async fn act_mode_retries_once_on_false_plan_mode_refusal() {
    let device = MockDevice::new(vec![node(1, "Button", "Home")]);
    device.with_screen([true, true]);
    let model = MockModel::new([
        "Plan mode is still on, so I haven't touched the screen.",
        "open com.thamir.mesa\ndone \"Returned to Mesa\"\n",
    ]);
    let ctx = PlannerContext {
        mode: AssistantMode::Act,
        device: &device,
        model: &model,
        ring: None,
        cancel: CancellationToken::new(),
        width: 1080,
        height: 2400,
        task: Some("Go back to Mesa application"),
    };
    let mut state = PlannerState::new();
    let mut events = Vec::new();
    let mut sink = |event: PlannerEvent| events.push(event);
    let outcome = run_planner(ctx, &mut state, &mut sink).await;
    assert_eq!(outcome.status().label, "Done", "{events:?}");
    assert_eq!(device.executed(), ["open com.thamir.mesa"]);
    let prompts = model.prompts.lock().unwrap();
    assert_eq!(prompts.len(), 2);
    assert!(prompts[1].contains("Act mode is ON and Plan mode is OFF"));
}

#[test]
fn turn_limits_follow_the_mode() {
    assert_eq!(max_turns(AssistantMode::Guide), 3);
    assert_eq!(max_turns(AssistantMode::DryRun), 6);
    assert_eq!(max_turns(AssistantMode::Act), 20);
}

/// Starting Planner with nothing to do must cost zero model calls.
#[tokio::test]
async fn an_empty_task_makes_no_model_call() {
    let device = MockDevice::new(vec![node(1, "Button", "Continue")]);
    let model = MockModel::new(["tap #1\ndone \"should not run\"\n"]);
    let cancel = CancellationToken::new();
    let ctx = PlannerContext {
        mode: AssistantMode::Act,
        device: &device,
        model: &model,
        ring: None,
        cancel,
        width: 1080,
        height: 2400,
        // Empty prompt: the run only listens.
        task: None,
    };
    let mut state = PlannerState::new();
    let mut events = Vec::new();
    let mut sink = |event: PlannerEvent| events.push(event);
    let outcome = run_planner(ctx, &mut state, &mut sink).await;
    assert!(model.prompts.lock().unwrap().is_empty(), "no model call");
    assert!(device.executed().is_empty(), "nothing executed");
    assert!(outcome.keeps_listening(), "the session stays alive");
    assert_eq!(outcome.status().label, "Listening");
    assert!(
        !events
            .iter()
            .any(|event| matches!(event, PlannerEvent::Finished(_))),
        "listening is not an ending: {events:?}"
    );
}

/// A prose answer without `say`/`done` is the final reply, not a hang.
#[tokio::test]
async fn plain_prose_ends_the_turn_and_reaches_the_transcript() {
    let device = MockDevice::new(vec![node(1, "Button", "Continue")]);
    let model = MockModel::new([
        "The screen shows a Continue button on a blank page, so this is probably an onboarding step.",
    ]);
    let cancel = CancellationToken::new();
    let ctx = PlannerContext {
        mode: AssistantMode::Act,
        device: &device,
        model: &model,
        ring: None,
        cancel,
        width: 1080,
        height: 2400,
        task: Some("Describe what is on the screen right now."),
    };
    let mut state = PlannerState::new();
    let mut events = Vec::new();
    let mut sink = |event: PlannerEvent| events.push(event);
    let outcome = run_planner(ctx, &mut state, &mut sink).await;
    assert_eq!(model.prompts.lock().unwrap().len(), 1, "one turn only");
    let replies: Vec<&String> = events
        .iter()
        .filter_map(|event| match event {
            PlannerEvent::Reply(text) => Some(text),
            _ => None,
        })
        .collect();
    assert_eq!(replies.len(), 1, "the prose reply is in Recent: {events:?}");
    assert!(replies[0].starts_with("The screen shows a Continue button"));
    assert_eq!(outcome.status().label, "Listening");
    assert!(outcome.keeps_listening());
    // What the sheet and dock are told when the run ends: `Ready`, never a
    // stuck `Thinking`, plus the prose as the summary.
    let (status, summary) = outcome.end_status();
    assert_eq!(status.label, "Ready");
    assert!(!status.running, "a finished run is not still running");
    // The prose already went to Recent; the fallback keeps the status line
    // honest instead of re-printing it or showing nothing.
    assert_eq!(summary, LISTENING_FALLBACK);
}

/// The exact task arrives on turn 1, and the screen is in the prompt.
#[tokio::test]
async fn the_task_is_the_first_prompt_and_carries_the_screen() {
    let device = MockDevice::new(vec![node(1, "Button", "Continue")]);
    let model = MockModel::new(["say \"a Continue button\"\ndone \"described\"\n"]);
    let cancel = CancellationToken::new();
    let ctx = PlannerContext {
        mode: AssistantMode::Act,
        device: &device,
        model: &model,
        ring: None,
        cancel,
        width: 1080,
        height: 2400,
        task: Some("Describe what is on the screen right now."),
    };
    let mut state = PlannerState::new();
    let mut events = Vec::new();
    let mut sink = |event: PlannerEvent| events.push(event);
    let outcome = run_planner(ctx, &mut state, &mut sink).await;
    let prompts = model.prompts.lock().unwrap();
    assert!(
        prompts[0].contains("Describe what is on the screen right now."),
        "turn 1 carries the exact task: {}",
        prompts[0]
    );
    // Foreground activity and numbered elements are part of the prompt.
    assert!(prompts[0].contains("com.example/.Main"));
    assert!(prompts[0].contains("#1"));
    assert!(prompts[0].contains("say \"description\""));
    // Both `say` and `done` land once without duplicate `Reply` events.
    let replies = events
        .iter()
        .filter(|event| matches!(event, PlannerEvent::Say(_) | PlannerEvent::Done(_)))
        .count();
    assert_eq!(replies, 2, "{events:?}");
    assert_eq!(outcome.status().label, "Done");
}

#[tokio::test]
async fn session_history_persists_across_tasks_and_reaches_followup_prompts() {
    let device = MockDevice::new(vec![node(1, "Button", "Feed")]);
    device.with_screen([true, true]);
    let model = MockModel::new([
        "done \"You are on the Feed screen.\"\n",
        "done \"You asked what was on screen.\"\n",
    ]);
    let mut state = PlannerState::new();
    for task in ["What is on screen?", "What did I just ask you?"] {
        state.reset_for_task();
        let ctx = PlannerContext {
            mode: AssistantMode::Act,
            device: &device,
            model: &model,
            ring: None,
            cancel: CancellationToken::new(),
            width: 1080,
            height: 2400,
            task: Some(task),
        };
        let mut events = Vec::new();
        let mut sink = |event: PlannerEvent| events.push(event);
        let outcome = run_planner(ctx, &mut state, &mut sink).await;
        assert_eq!(outcome.status().label, "Done");
    }
    let prompts = model.prompts.lock().unwrap();
    assert_eq!(prompts.len(), 2);
    assert!(
        prompts[0].contains("1080x2400"),
        "real screen geometry must be in prompt: {}",
        prompts[0]
    );
    assert!(
        !prompts[0].contains("the screen size"),
        "literal placeholder must be gone"
    );
    assert!(
        prompts[1].contains("What is on screen?"),
        "follow-up turn must include previous user task: {}",
        prompts[1]
    );
    assert!(
        prompts[1].contains("You are on the Feed screen."),
        "follow-up turn must include previous assistant reply: {}",
        prompts[1]
    );
}

#[tokio::test]
async fn multi_turn_task_feeds_completed_turn_one_actions_into_turn_two() {
    let device = MockDevice::new(vec![node(1, "Button", "Search")]);
    device.with_screen([true, true]);
    let model = MockModel::new(["tap #1\n", "done \"Opened search\"\n"]);
    let (_, status) = run(AssistantMode::Act, &device, &model).await;
    assert_eq!(status.label, "Done");
    let prompts = model.prompts.lock().unwrap();
    assert_eq!(prompts.len(), 2);
    assert!(
        prompts[1].contains("already did for this task: tap \"Search\"."),
        "turn 2 must see turn 1 completed actions: {}",
        prompts[1]
    );
}

#[tokio::test]
async fn inspect_command_attaches_zoom_crop_on_next_turn() {
    let device = MockDevice::new(vec![node(1, "Button", "Tiny")]);
    let ring = FrameRing::default();
    let frame = crate::assistant::screen::tests::sample();
    ring.push_with_thumb(
        frame.jpeg,
        frame.width,
        frame.height,
        vec![
            1;
            (crate::assistant::frame_ring::THUMB_WIDTH * crate::assistant::frame_ring::THUMB_HEIGHT)
                as usize
        ],
        "com.example/.Main".to_owned(),
    );
    let model = MockModel::new(["inspect 100 200 300 400\n", "done \"Read tiny label\"\n"]);
    let ctx = PlannerContext {
        mode: AssistantMode::Act,
        device: &device,
        model: &model,
        ring: Some(&ring),
        cancel: CancellationToken::new(),
        width: 1080,
        height: 2400,
        task: Some("Read the small label"),
    };
    let mut state = PlannerState::new();
    let mut events = Vec::new();
    let mut sink = |event: PlannerEvent| events.push(event);
    let outcome = run_planner(ctx, &mut state, &mut sink).await;
    assert_eq!(outcome.status().label, "Done");
    let prompts = model.prompts.lock().unwrap();
    assert_eq!(prompts.len(), 2);
    assert!(
        prompts[1].contains("High-resolution zoom crop"),
        "turn 2 must include the zoom crop description: {}",
        prompts[1]
    );
}

#[tokio::test]
async fn show_numbers_emits_som_step_badges() {
    let device = MockDevice::new(vec![node(1, "Button", "Continue")]);
    let model = MockModel::new(["done \"Shown\"\n"]);
    let ctx = PlannerContext {
        mode: AssistantMode::Act,
        device: &device,
        model: &model,
        ring: None,
        cancel: CancellationToken::new(),
        width: 1080,
        height: 2400,
        task: Some("show numbers"),
    };
    let mut state = PlannerState::new();
    state.show_numbers = true;
    let mut events = Vec::new();
    let mut sink = |event: PlannerEvent| events.push(event);
    let outcome = run_planner(ctx, &mut state, &mut sink).await;
    assert_eq!(outcome.status().label, "Done");
    let draws: Vec<&AssistantDrawItem> = events
        .iter()
        .filter_map(|event| match event {
            PlannerEvent::Draw(items) => Some(items.iter()),
            _ => None,
        })
        .flatten()
        .collect();
    assert!(draws.iter().any(|item| item.kind == "clear"));
    assert!(draws
        .iter()
        .any(|item| item.kind == "step" && item.step == 1));
}

struct ChangingElementsDevice {
    snapshots: StdMutex<VecDeque<Vec<ElementNode>>>,
}

impl PlannerDevice for ChangingElementsDevice {
    fn activity(&self) -> BoxFuture<'_, String> {
        Box::pin(async { "com.example/.Main".to_owned() })
    }

    fn elements(&self) -> BoxFuture<'_, Vec<ElementNode>> {
        let next = self
            .snapshots
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or_default();
        Box::pin(async move { next })
    }

    fn execute(&self, _cmd: AssistantCmd) -> BoxFuture<'_, ExecOutcome> {
        Box::pin(async { ExecOutcome::Executed })
    }

    fn confirm(&self, _id: String, _summary: String, _reason: String) -> BoxFuture<'_, bool> {
        Box::pin(async { true })
    }

    fn frame_seq(&self) -> u64 {
        1
    }

    fn wait_screen_change(&self, _after_seq: u64) -> BoxFuture<'_, bool> {
        Box::pin(async { false })
    }
}

#[tokio::test]
async fn ui_tree_diff_verifies_done_when_pixels_are_unchanged() {
    let device = ChangingElementsDevice {
        snapshots: StdMutex::new(VecDeque::from([
            vec![node(1, "Switch", "Wi-Fi Off")],
            vec![node(1, "Switch", "Wi-Fi On")],
        ])),
    };
    let model = MockModel::new(["tap #1\ndone \"Turned Wi-Fi on\"\n"]);
    let ctx = PlannerContext {
        mode: AssistantMode::Act,
        device: &device,
        model: &model,
        ring: None,
        cancel: CancellationToken::new(),
        width: 1080,
        height: 2400,
        task: Some("turn on wifi"),
    };
    let mut state = PlannerState::new();
    let mut events = Vec::new();
    let mut sink = |event: PlannerEvent| events.push(event);
    let outcome = run_planner(ctx, &mut state, &mut sink).await;
    assert_eq!(outcome.status().label, "Done", "{events:?}");
    assert_eq!(model.prompts.lock().unwrap().len(), 1);
}

#[derive(Default)]
struct InMemoryActionStore {
    edges: StdMutex<Vec<mesa_core::assistant::ActionEdge>>,
}

impl ActionMemoryStore for InMemoryActionStore {
    fn find_edges(
        &self,
        package: String,
        screen_sig: String,
    ) -> BoxFuture<'_, Vec<mesa_core::assistant::ActionEdge>> {
        let found = self
            .edges
            .lock()
            .unwrap()
            .iter()
            .filter(|e| e.package == package && e.screen_sig == screen_sig)
            .cloned()
            .collect();
        Box::pin(async move { found })
    }

    fn record_edge(&self, edge: mesa_core::assistant::ActionEdge) -> BoxFuture<'_, ()> {
        let mut list = self.edges.lock().unwrap();
        if let Some(existing) = list.iter_mut().find(|e| e.id == edge.id) {
            existing.success_count += 1;
            existing.last_used_ms = edge.last_used_ms;
        } else {
            list.push(edge);
        }
        Box::pin(async {})
    }

    fn bump_edge(&self, id: String, now_ms: i64) -> BoxFuture<'_, ()> {
        if let Some(edge) = self.edges.lock().unwrap().iter_mut().find(|e| e.id == id) {
            edge.success_count += 1;
            edge.last_used_ms = now_ms;
        }
        Box::pin(async {})
    }

    fn delete_edge(&self, id: String) -> BoxFuture<'_, ()> {
        self.edges.lock().unwrap().retain(|e| e.id != id);
        Box::pin(async {})
    }
}

#[tokio::test]
async fn action_memory_learns_step_and_replays_second_run_without_llm_call() {
    let mem = std::sync::Arc::new(InMemoryActionStore::default());
    // Run 1: LLM performs `tap #1` then finishes on turn 2; edge is learned.
    let device1 = MockDevice::new(vec![node(1, "Button", "Search")]);
    device1.with_screen([true, true]);
    let model1 = MockModel::new(["tap #1\n", "done \"Opened search\"\n"]);
    let mut state1 = PlannerState::new();
    state1.memory = Some(mem.clone());
    let ctx1 = PlannerContext {
        mode: AssistantMode::Act,
        device: &device1,
        model: &model1,
        ring: None,
        cancel: CancellationToken::new(),
        width: 1080,
        height: 2400,
        task: Some("Open search"),
    };
    let mut events1 = Vec::new();
    let mut sink1 = |event: PlannerEvent| events1.push(event);
    let out1 = run_planner(ctx1, &mut state1, &mut sink1).await;
    assert_eq!(out1.status().label, "Done");
    assert_eq!(model1.prompts.lock().unwrap().len(), 2);
    assert_eq!(mem.edges.lock().unwrap().len(), 1);

    // Run 2: Turn 1 replays `tap #1` directly from ActionMemory with ZERO LLM call;
    // the LLM is only called once (on turn 2) to finish.
    let device2 = MockDevice::new(vec![node(1, "Button", "Search")]);
    device2.with_screen([true]);
    let model2 = MockModel::new(["done \"Opened search\"\n"]);
    let mut state2 = PlannerState::new();
    state2.memory = Some(mem.clone());
    let ctx2 = PlannerContext {
        mode: AssistantMode::Act,
        device: &device2,
        model: &model2,
        ring: None,
        cancel: CancellationToken::new(),
        width: 1080,
        height: 2400,
        task: Some("Open search"),
    };
    let mut events2 = Vec::new();
    let mut sink2 = |event: PlannerEvent| events2.push(event);
    let out2 = run_planner(ctx2, &mut state2, &mut sink2).await;
    assert_eq!(out2.status().label, "Done");
    assert_eq!(device2.executed(), vec!["tap 100 100".to_owned()]);
    assert_eq!(
        model2.prompts.lock().unwrap().len(),
        1,
        "learned step must skip turn-1 LLM call"
    );
    assert_eq!(mem.edges.lock().unwrap()[0].success_count, 2);
}

#[tokio::test]
async fn action_memory_prunes_stale_edge_and_falls_back_to_llm() {
    let mem = std::sync::Arc::new(InMemoryActionStore::default());
    let elements = vec![node(1, "Button", "Search")];
    let pkg = mesa_core::assistant::memory::extract_package("com.example/.Main");
    let sig = mesa_core::assistant::memory::screen_signature(&pkg, &elements);
    mem.edges
        .lock()
        .unwrap()
        .push(mesa_core::assistant::ActionEdge {
            id: "stale-edge".to_owned(),
            package: pkg,
            screen_sig: sig,
            goal_template: "open search".to_owned(),
            action_template: "tap_target".to_owned(),
            target_sig: "button|search".to_owned(),
            param_slots_json: "[]".to_owned(),
            success_count: 1,
            last_used_ms: 10,
        });

    let device = MockDevice::new(elements);
    // First tap (the stale replayed edge) produces no change; fallback succeeds.
    device.with_screen([false, true]);
    let model = MockModel::new(["tap 200 300\ndone \"Recovered\"\n"]);
    let mut state = PlannerState::new();
    state.memory = Some(mem.clone());
    let ctx = PlannerContext {
        mode: AssistantMode::Act,
        device: &device,
        model: &model,
        ring: None,
        cancel: CancellationToken::new(),
        width: 1080,
        height: 2400,
        task: Some("Open search"),
    };
    let mut events = Vec::new();
    let mut sink = |event: PlannerEvent| events.push(event);
    let out = run_planner(ctx, &mut state, &mut sink).await;
    assert_eq!(out.status().label, "Done");
    assert!(
        !mem.edges
            .lock()
            .unwrap()
            .iter()
            .any(|e| e.id == "stale-edge"),
        "stale edge must be pruned after failing to change the screen"
    );
}

/// A phone whose screen changes with every step.
struct ScriptedPhone {
    screens: StdMutex<VecDeque<(String, Vec<ElementNode>)>>,
    executed: StdMutex<Vec<String>>,
    confirms: StdMutex<Vec<String>>,
    pictures: AtomicU64,
    no_picture: bool,
    /// How many looks after a step still show the screen before it.
    lag: usize,
    old: StdMutex<(usize, Option<Front>)>,
    has_own_screen: bool,
}

/// The app in front and its controls.
type Front = (String, Vec<ElementNode>);

impl ScriptedPhone {
    fn new(screens: impl IntoIterator<Item = (&'static str, Vec<ElementNode>)>) -> Self {
        Self {
            screens: StdMutex::new(
                screens
                    .into_iter()
                    .map(|(app, nodes)| (app.to_owned(), nodes))
                    .collect(),
            ),
            executed: StdMutex::new(Vec::new()),
            confirms: StdMutex::new(Vec::new()),
            pictures: AtomicU64::new(0),
            no_picture: false,
            lag: 0,
            old: StdMutex::default(),
            has_own_screen: false,
        }
    }

    fn front(&self) -> Front {
        let mut old = self.old.lock().unwrap();
        if let (looks @ 1.., Some(screen)) = &mut *old {
            *looks -= 1;
            return screen.clone();
        }
        self.screens.lock().unwrap().front().cloned().unwrap()
    }
}

impl PlannerDevice for ScriptedPhone {
    fn has_own_screen(&self) -> bool {
        self.has_own_screen
    }

    fn activity(&self) -> BoxFuture<'_, String> {
        Box::pin(async { self.front().0 })
    }

    fn elements(&self) -> BoxFuture<'_, Vec<ElementNode>> {
        Box::pin(async { self.front().1 })
    }

    fn execute(&self, cmd: AssistantCmd) -> BoxFuture<'_, ExecOutcome> {
        self.executed.lock().unwrap().push(cmd.to_canonical());
        let mut screens = self.screens.lock().unwrap();
        if screens.len() > 1 {
            *self.old.lock().unwrap() = (self.lag, screens.pop_front());
        }
        Box::pin(async { ExecOutcome::Executed })
    }

    fn confirm(&self, _: String, summary: String, _: String) -> BoxFuture<'_, bool> {
        self.confirms.lock().unwrap().push(summary);
        Box::pin(async { false })
    }

    fn frame_seq(&self) -> u64 {
        1
    }

    fn wait_screen_change(&self, _: u64) -> BoxFuture<'_, bool> {
        Box::pin(async { true })
    }

    fn capture_fresh_frame(&self) -> BoxFuture<'_, Option<ScreenFrame>> {
        let seq = self.pictures.fetch_add(1, Ordering::SeqCst) + 2;
        let frame = (!self.no_picture).then(|| ScreenFrame {
            seq,
            width: 216,
            height: 480,
            jpeg: vec![1],
            captured_at: Instant::now(),
            changed: true,
            diff_score: 0.0,
            activity: self.front().0,
            hold_generation: 0,
        });
        Box::pin(async move { frame })
    }

    fn shows_tip(&self) -> bool {
        matches!(&self.front().1[..], [only] if only.text.starts_with("Tip:"))
    }
}

async fn run_on(
    device: &ScriptedPhone,
    model: &dyn PlannerModel,
    state: &mut PlannerState,
    task: &str,
) -> (RunOutcome, Vec<PlannerEvent>) {
    let ctx = PlannerContext {
        mode: AssistantMode::Act,
        device,
        model,
        ring: None,
        cancel: CancellationToken::new(),
        width: 1080,
        height: 2400,
        task: Some(task),
    };
    let mut events = Vec::new();
    let mut sink = |event: PlannerEvent| events.push(event);
    let outcome = run_planner(ctx, state, &mut sink).await;
    (outcome, events)
}

fn on_phone() -> PlannerState {
    PlannerState::with_screen(ScreenInput {
        local: true,
        ..ScreenInput::default()
    })
}

#[tokio::test]
async fn arithmetic_answers_do_not_send_the_phone_looking_for_a_number() {
    let phone = ScriptedPhone::new([(OWN_SHEET, vec![])]);
    let model = MockModel::new(["open notes"]);
    for (task, answer) in [
        ("What's 7+5?", "12"),
        ("What is seven plus five?", "12"),
        ("What is 13 minus 20?", "-7"),
        ("How much is 8 × 4?", "32"),
        ("What is 70 divided by ten?", "7"),
    ] {
        let (_, events) = run_on(&phone, &model, &mut on_phone(), task).await;
        assert_eq!(events, [PlannerEvent::Reply(answer.into())], "{task}");
    }
    assert!(model.prompts.lock().unwrap().is_empty());
    assert!(phone.executed.lock().unwrap().is_empty());
}

/// "Scroll down a little bit" once went on for 25 seconds: a model that is asked whether
/// something is left to scroll finds that there always is.
#[tokio::test]
async fn scrolling_ends_where_the_user_said() {
    let page = |at: usize| {
        let name = ["One", "Two", "Three", "Four", "Five", "Six"][at.min(5)];
        (
            "com.google.android.youtube/.Home",
            vec![node(1, "Button", name)],
        )
    };
    let mut state = on_phone();
    for (task, way, times, short) in [
        ("Scroll down a little bit", "down", 1, true),
        ("Okay, scroll up again", "up", 1, false),
        ("More more", "up", 2, false),
        ("Scroll down three times", "down", 3, false),
        // Six pages, and then nothing moves any more.
        ("Scroll all the way down", "down", 6, false),
    ] {
        let phone = ScriptedPhone::new((0..6).map(page));
        let reply = ["scroll down\n", "scroll up\n"][usize::from(way == "up")];
        let model = MockModel::new([reply; 8]);
        let (outcome, events) = run_on(&phone, &model, &mut state, task).await;
        assert_eq!(outcome.status().label, "Done", "{task}: {events:?}");
        assert_eq!(model.prompts.lock().unwrap().len(), 1, "{task}");
        let steps = phone.executed.lock().unwrap().clone();
        assert_eq!(steps.len(), times, "{task}: {steps:?}");
        for step in steps {
            let reach: i32 = step.rsplit(' ').next().unwrap().parse().unwrap();
            assert_eq!(reach > 0, way == "down", "{task}: {step}");
            assert_eq!(reach.abs() < 2400 / 4, short, "{task}: {step}");
        }
    }
}

/// One reply carries out a task across several screens. A second one says how it went,
/// once the model has seen where it ended.
#[tokio::test]
async fn one_reply_can_cross_several_screens() {
    let mut focused = node(1, "EditText", "Search YouTube");
    focused.focused = true;
    let phone = ScriptedPhone::new([
        ("com.launcher/.Home", vec![node(1, "Button", "Clock")]),
        (
            "com.google.android.youtube/.Home",
            vec![node(1, "Button", "Cast"), node(2, "Button", "Search")],
        ),
        ("com.google.android.youtube/.Search", vec![focused]),
    ]);
    let model = MockModel::new([
        "open youtube\ntap @\"Search\"\ntype \"cats\"\nkey enter\ndone \"Here are cats.\"",
        "done \"Here are cats.\"",
    ]);
    let (outcome, events) = run_on(&phone, &model, &mut on_phone(), "find cats").await;
    assert_eq!(outcome.status().label, "Done", "{events:?}");
    assert_eq!(
        *phone.executed.lock().unwrap(),
        ["open youtube", "tap 100 200", "type \"cats\"", "key ENTER"]
    );
    assert_eq!(model.prompts.lock().unwrap().len(), 2);
    assert_eq!(phone.pictures.load(Ordering::SeqCst), 0, "no screenshots");
}

/// `search` works in any app: it opens the search field, types and submits.
#[tokio::test]
async fn one_search_command_opens_types_and_submits() {
    let mut field = node(1, "EditText", "Search YouTube");
    field.focused = true;
    let phone = ScriptedPhone::new([
        (
            "com.google.android.youtube/.Home",
            vec![node(1, "Button", "Cast"), node(2, "Button", "Search")],
        ),
        ("com.google.android.youtube/.Search", vec![field]),
    ]);
    let model = MockModel::new([
        "search \"cats\"\ndone \"Here are cats.\"",
        "done \"Here are cats.\"",
    ]);
    let (outcome, events) = run_on(&phone, &model, &mut on_phone(), "find cats").await;
    assert_eq!(outcome.status().label, "Done", "{events:?}");
    assert_eq!(
        *phone.executed.lock().unwrap(),
        ["tap 100 200", "type \"cats\"", "key ENTER"]
    );
}

#[tokio::test]
async fn text_without_a_cursor_goes_into_the_message_box() {
    let phone = ScriptedPhone::new([(
        "com.whatsapp/.Conversation",
        vec![
            node(1, "EditText", "Search"),
            node(2, "EditText", "Message"),
        ],
    )]);
    let model = MockModel::new(["type \"on my way\"\ndone \"Written.\""]);
    let (outcome, _) = run_on(&phone, &model, &mut on_phone(), "write on my way").await;
    assert_eq!(outcome.status().label, "Done");
    assert_eq!(
        *phone.executed.lock().unwrap(),
        ["tap 100 200", "type \"on my way\""]
    );
}

/// In Chrome a model only wrote the words and then waited for results, again and again.
#[tokio::test]
async fn text_in_a_search_field_is_searched_for() {
    let mut field = node(1, "EditText", "Search or type URL");
    field.resource_id = "com.android.chrome:id/url_bar".to_owned();
    field.focused = true;
    let page = || vec![node(1, "TextView", "Sunny, 18 degrees")];
    let steps = |reply: &'static str, task: &'static str| {
        let field = field.clone();
        async move {
            let phone = ScriptedPhone::new([
                ("com.android.chrome/.Main", vec![field.clone()]),
                ("com.android.chrome/.Main", vec![field]),
                ("com.android.chrome/.Main", page()),
            ]);
            let model = MockModel::new([reply, "done \"It is sunny.\""]);
            run_on(&phone, &model, &mut on_phone(), task).await;
            let steps = phone.executed.lock().unwrap().clone();
            steps
        }
    };
    let searched = ["type \"weather\"", "key ENTER"];
    let task = "search for the weather";
    assert_eq!(steps("type \"weather\"", task).await, searched);
    // Enter is pressed once, whether or not the model thinks of it.
    assert_eq!(steps("type \"weather\"\nkey enter", task).await, searched);
    let only = steps("type \"weather\"", "type weather").await;
    assert_eq!(only, searched[..1]);
}

/// On a phone the results took a while, and the model pressed Enter once more. That opened
/// the button that happened to be marked, and the results were gone.
#[tokio::test]
async fn enter_is_only_pressed_in_a_text_box() {
    let home = || {
        let mut home = node(1, "Button", "Home");
        home.focused = true;
        vec![home, node(2, "Button", "Shorts"), node(3, "Button", "You")]
    };
    let mut empty = node(1, "EditText", "");
    empty.hint = "Search".to_owned();
    empty.focused = true;
    for page in [home(), vec![empty]] {
        let phone = ScriptedPhone::new([("com.tube/.Main", page)]);
        let model = MockModel::new(["key enter", "done \"Nothing is playing.\""]);
        run_on(&phone, &model, &mut on_phone(), "is anything playing").await;
        assert!(phone.executed.lock().unwrap().is_empty());
        assert!(phone.confirms.lock().unwrap().is_empty());
        let prompts = model.prompts.lock().unwrap();
        assert!(prompts[1].contains("box"), "{}", prompts[1]);
    }
}

/// Most apps show a button first, and the box only after it is pressed.
#[tokio::test]
async fn text_for_a_page_with_only_a_search_button_is_searched_for() {
    let mut field = node(1, "EditText", "Search YouTube");
    field.focused = true;
    let phone = ScriptedPhone::new([
        (
            "com.google.android.youtube/.Home",
            vec![node(1, "Button", "Cast"), node(2, "Button", "Search")],
        ),
        ("com.google.android.youtube/.Search", vec![field]),
    ]);
    let model = MockModel::new(["type \"earth song\"\nkey enter", "done \"Found it.\""]);
    run_on(&phone, &model, &mut on_phone(), "play earth song").await;
    let steps = phone.executed.lock().unwrap();
    let wanted = ["tap 100 200", "type \"earth song\"", "key ENTER"];
    assert_eq!(*steps, wanted);
}

/// "Open shorts" is about a tab when no app is called that.
#[tokio::test]
async fn a_tab_is_opened_when_no_app_has_its_name() {
    let mut tab = node(2, "Button", "Shorts");
    tab.clickable = true;
    let page = vec![node(1, "Button", "Home"), tab];
    let device = MockDevice::new(page);
    device.fail_on("open", "App 'shorts' is not installed.");
    let model = MockModel::new(["open shorts", "done \"Shorts is open.\""]);
    let ctx = PlannerContext {
        mode: AssistantMode::Act,
        device: &device,
        model: &model,
        ring: None,
        cancel: CancellationToken::new(),
        width: 1080,
        height: 2400,
        task: Some("open shorts"),
    };
    run_planner(ctx, &mut on_phone(), &mut |_| {}).await;
    assert_eq!(device.executed(), ["open shorts", "tap 100 200"]);
}

/// "Font size added to Quick Settings": until such a hint is closed, nothing else can be
/// read or pressed, and every later task failed.
#[tokio::test]
async fn a_hint_that_covers_the_page_is_closed() {
    let phone = ScriptedPhone::new([
        (
            "com.android.settings/.Settings",
            vec![node(
                1,
                "TextView",
                "Tip: swipe down to change the font size",
            )],
        ),
        (
            "com.android.settings/.Settings",
            vec![node(1, "Button", "Sound"), node(2, "Button", "Display")],
        ),
    ]);
    let model = MockModel::new(["done \"The page has Sound and Display.\""]);
    run_on(&phone, &model, &mut on_phone(), "what is on this page").await;
    assert_eq!(*phone.executed.lock().unwrap(), ["key BACK"]);
    let prompts = model.prompts.lock().unwrap();
    assert!(prompts[0].contains("- Display"), "{}", prompts[0]);
}

/// Pressing play or making it louder is done after one step.
#[tokio::test]
async fn sound_keys_need_one_question() {
    for (task, step, key) in [
        ("pause it", "key pause", "key MEDIA_PAUSE"),
        ("make it louder", "key volume up", "key VOLUME_UP"),
    ] {
        let phone = ScriptedPhone::new([("com.tube/.Watch", vec![node(1, "Button", "Like")])]);
        let model = MockModel::new([step]);
        let (outcome, _) = run_on(&phone, &model, &mut on_phone(), task).await;
        assert_eq!(outcome.status().label, "Done");
        assert_eq!(*phone.executed.lock().unwrap(), [key]);
        assert_eq!(model.prompts.lock().unwrap().len(), 1, "{task}");
    }
}

/// The user hears that the timer runs, although no page shows it.
#[tokio::test]
async fn a_timer_is_one_step_and_is_reported() {
    let phone = ScriptedPhone::new([("com.launcher/.Home", vec![node(1, "Button", "Clock")])]);
    let model = MockModel::new(["timer 5 minutes"]);
    let task = "start a 5 minute timer";
    let (_, events) = run_on(&phone, &model, &mut on_phone(), task).await;
    assert_eq!(*phone.executed.lock().unwrap(), ["timer 5 minutes"]);
    let said = PlannerEvent::Done("Timer started: 5 minutes.".to_owned());
    assert!(events.contains(&said), "{events:?}");
}

/// A dialer calls its box "Add contact". Behind a search button it still only searches, so
/// nobody has to approve it.
#[tokio::test]
async fn a_box_behind_a_search_button_needs_no_approval() {
    let mut field = node(1, "EditText", "Names and numbers");
    field.focused = true;
    let phone = ScriptedPhone::new([
        (
            "com.dialer/.Main",
            vec![node(1, "Button", "Keypad"), node(2, "Button", "Search")],
        ),
        ("com.dialer/.Search", vec![field]),
    ]);
    let model = MockModel::new(["search \"Sara\"", "done \"There is no Sara.\""]);
    run_on(&phone, &model, &mut on_phone(), "look up Sara").await;
    assert!(phone.confirms.lock().unwrap().is_empty());
    assert_eq!(phone.executed.lock().unwrap().last().unwrap(), "key ENTER");
}

/// The app would take the microphone and hear what is said to Mesa.
#[tokio::test]
async fn another_app_is_not_told_to_listen() {
    let mut voice = node(2, "Button", "Search with your voice");
    voice.resource_id = "com.google.android.youtube:id/voice_search".to_owned();
    let page = vec![node(1, "Button", "Earth Song"), voice];
    let phone = ScriptedPhone::new([("com.google.android.youtube/.Results", page)]);
    let model = MockModel::new([
        "search \"smooth criminal\"",
        "tap \"Search with your voice\"",
        "say \"I cannot search here.\"",
    ]);
    run_on(&phone, &model, &mut on_phone(), "play smooth criminal").await;
    // It only went back to look for a search field.
    assert_eq!(*phone.executed.lock().unwrap(), ["key BACK"]);
    let prompts = model.prompts.lock().unwrap();
    assert!(prompts[1].contains("There is no search field"));
    assert!(prompts[2].contains("makes the app listen"));
}

/// The same model drew a far better cat through Pilot, which had curves.
#[tokio::test]
async fn a_drawing_is_many_strokes_and_one_note() {
    let page = || {
        (
            "com.notes/.Draw",
            vec![node(1, "Button", "Pen"), node(2, "Button", "Red")],
        )
    };
    let phone = ScriptedPhone::new([page()]);
    let model = MockModel::new([
        "stroke oval 500 900 200 180\nstroke curve 350 780 330 600 430 730\n\
         tap #2\nstroke 400 950 200 930",
        "done \"Here is your cat.\"",
    ]);
    let task = "draw a cat";
    let (outcome, events) = run_on(&phone, &model, &mut PlannerState::new(), task).await;
    assert_eq!(outcome.status().label, "Done");
    assert_eq!(phone.executed.lock().unwrap().len(), 4);
    let shown = commands(&events);
    assert_eq!(shown.len(), 3, "{shown:?}");
    let prompts = model.prompts.lock().unwrap();
    let noted = "already did for this task: strokes, tap \"Red\", strokes.";
    assert!(prompts[1].contains(noted), "{}", prompts[1]);
}

/// Someone who returns to Mesa in the middle of a task wants the phone back.
#[tokio::test]
async fn coming_back_to_mesa_ends_the_task() {
    let phone = ScriptedPhone::new([
        ("com.launcher/.Home", vec![node(1, "Button", "Clock")]),
        ("com.shop/.Main", vec![node(1, "Button", "Offers")]),
        (OWN_SHEET, Vec::new()),
    ]);
    let model = MockModel::new(["open shop", "tap \"Offers\"", "tap \"Offers\""]);
    let (outcome, events) = run_on(&phone, &model, &mut on_phone(), "find a cheap phone").await;
    assert_eq!(
        outcome.status().error,
        "You came back to Mesa, so I stopped.",
        "{events:?}"
    );
    assert_eq!(model.prompts.lock().unwrap().len(), 2);
}

/// The cursor stays where the name was typed. The number belongs somewhere else.
#[tokio::test]
async fn a_second_text_never_replaces_the_first() {
    let mut empty = node(1, "EditText", "First name");
    empty.focused = true;
    let mut filled = node(1, "EditText", "Sara");
    filled.focused = true;
    let form = |first: ElementNode| vec![first, node(2, "EditText", "Phone")];
    let page = "com.android.contacts/.Editor";
    let phone = ScriptedPhone::new([(page, form(empty)), (page, form(filled))]);
    let model = MockModel::new([
        "type \"Sara\"\ntype \"0750\"",
        "done \"Sara is ready.\"",
        "done \"Sara is ready.\"",
    ]);
    let (_, events) = run_on(
        &phone,
        &model,
        &mut on_phone(),
        "new contact sara with the number 0750",
    )
    .await;
    assert_eq!(*phone.executed.lock().unwrap(), ["type \"Sara\""]);
    let prompts = model.prompts.lock().unwrap();
    assert!(
        prompts[1].contains("Tap the box for \"0750\" first: Phone."),
        "{prompts:?} {events:?}"
    );
}

/// A small model likes to press a switch even if it is already right.
#[tokio::test]
async fn a_switch_is_never_undone() {
    let mut switch = node(1, "Switch", "Bluetooth");
    switch.checked = true;
    let phone = ScriptedPhone::new([("com.android.settings/.Bluetooth", vec![switch])]);
    let model = MockModel::new(["tap \"Bluetooth\"\ndone \"Bluetooth is on.\""]);
    let (outcome, _) = run_on(&phone, &model, &mut on_phone(), "turn on bluetooth").await;
    assert_eq!(outcome.status().label, "Done");
    assert!(phone.executed.lock().unwrap().is_empty());
}

/// A real model typed its task into the box that the user gives tasks in.
#[tokio::test]
async fn nothing_is_typed_into_the_assistant_itself() {
    let phone = ScriptedPhone::new([
        (OWN_SHEET, Vec::new()),
        ("com.notes/.Main", vec![node(1, "EditText", "Note")]),
    ]);
    let model = MockModel::new([
        "type \"milk\"",
        "open notes\ntype \"milk\"",
        "done \"Written.\"",
    ]);
    let (outcome, _) = run_on(&phone, &model, &mut on_phone(), "note that i need milk").await;
    assert_eq!(outcome.status().label, "Done");
    assert_eq!(
        *phone.executed.lock().unwrap(),
        ["open notes", "tap 100 100", "type \"milk\""]
    );
}

/// The app closed itself, or the second screen was lost and made again.
#[tokio::test]
async fn an_empty_second_screen_does_not_end_the_task() {
    let notes = (
        "com.example.notes/.List",
        vec![node(1, "Button", "New note")],
    );
    let mut phone = ScriptedPhone::new([
        (OWN_SHEET, Vec::new()),
        notes.clone(),
        (OWN_SHEET, Vec::new()),
        notes,
    ]);
    phone.has_own_screen = true;
    let model = MockModel::new([
        "open notes",
        "tap \"New note\"",
        "open notes",
        "done \"There it is.\"",
    ]);
    let (outcome, _) = run_on(&phone, &model, &mut PlannerState::default(), "a note").await;
    assert_eq!(outcome.status().label, "Done");
    let prompts = model.prompts.lock().unwrap();
    let told = "No app is open on your screen. Open one first.";
    assert!(prompts[2].contains(told), "{}", prompts[2]);
    assert!(!prompts[3].contains(told), "{}", prompts[3]);
}

/// Mesa's own window would only show the model its own conversation.
#[tokio::test]
async fn the_assistant_never_photographs_or_waits_for_its_own_sheet() {
    let phone = ScriptedPhone::new([(OWN_SHEET, Vec::new())]);
    let model = MockModel::new(["done \"Hello.\""]);
    let began = Instant::now();
    run_on(&phone, &model, &mut on_phone(), "hello").await;
    assert_eq!(phone.pictures.load(Ordering::SeqCst), 0);
    assert!(began.elapsed() < Duration::from_secs(1));
}

/// What a real model did: it reported success without having touched the switch.
#[tokio::test]
async fn a_false_done_is_caught_by_the_switch() {
    let page = |checked| {
        let mut switch = node(1, "Switch", "Airplane mode");
        switch.checked = checked;
        ("com.android.settings/.Network", vec![switch])
    };
    let phone = ScriptedPhone::new([page(false), page(false), page(true)]);
    let model = MockModel::new([
        "scroll down\ndone \"Airplane mode is now on.\"",
        "tap \"Airplane mode\"\ndone \"Airplane mode is on.\"",
    ]);
    let task = "open settings and turn on airplane mode";
    let (outcome, events) = run_on(&phone, &model, &mut on_phone(), task).await;
    assert_eq!(outcome.status().label, "Done");
    let said = |text: &str| events.contains(&PlannerEvent::Done(text.to_owned()));
    assert!(!said("Airplane mode is now on."), "{events:?}");
    assert!(said("Airplane mode is on."), "{events:?}");
    let prompts = model.prompts.lock().unwrap();
    assert!(prompts[1].contains("Airplane mode [off]"), "{}", prompts[1]);
    assert!(
        prompts[1].contains("Airplane mode is still off"),
        "{}",
        prompts[1]
    );
}

/// The model writes "open settings" and "done" at once, before it has seen the settings.
#[tokio::test]
async fn a_claim_about_an_unseen_page_does_not_count() {
    let phone = ScriptedPhone::new([
        (OWN_SHEET, Vec::new()),
        (
            "com.android.settings/.Settings",
            vec![node(1, "TextView", "About phone, Android 16")],
        ),
    ]);
    let model = MockModel::new([
        "open settings\ndone \"Android version is 13.\"",
        "done \"It is Android 13.\"",
        "done \"It is Android 16.\"",
    ]);
    let task = "open settings and show me the android version";
    let (outcome, events) = run_on(&phone, &model, &mut on_phone(), task).await;
    assert_eq!(outcome.status().label, "Done");
    let done: Vec<_> = events
        .iter()
        .filter(|event| matches!(event, PlannerEvent::Done(_)))
        .collect();
    assert_eq!(done, [&PlannerEvent::Done("It is Android 16.".to_owned())]);
    let prompts = model.prompts.lock().unwrap();
    assert!(
        prompts[2].contains("13 was not on the screen"),
        "{}",
        prompts[2]
    );
}

/// Nobody asks whether "open the clock" is finished once the clock is open.
#[tokio::test]
async fn a_task_of_one_step_takes_one_question() {
    for reply in ["open clock", "open clock\ndone \"The clock is open.\""] {
        let phone = ScriptedPhone::new([
            (OWN_SHEET, Vec::new()),
            ("com.clock/.Main", vec![node(1, "Button", "Alarm")]),
        ]);
        let model = MockModel::new([reply]);
        let (outcome, _) = run_on(&phone, &model, &mut on_phone(), "open the clock app").await;
        assert_eq!(outcome.status().label, "Done");
        assert_eq!(model.prompts.lock().unwrap().len(), 1);
    }
}

/// Scrolling again is progress as long as the page moves.
#[tokio::test]
async fn the_same_step_on_a_moving_page_is_not_a_loop() {
    let page = |name: &str| ("a/.List", vec![node(1, "TextView", name)]);
    let phone = ScriptedPhone::new([
        page("Adam"),
        page("Bilal"),
        page("Dana"),
        page("Omar"),
        page("Peter"),
    ]);
    let model = MockModel::new([
        "scroll down",
        "scroll down",
        "scroll down",
        "scroll down",
        "done \"Here is Peter.\"",
    ]);
    let (outcome, _) = run_on(&phone, &model, &mut on_phone(), "show me peter").await;
    assert_eq!(outcome.status().label, "Done");
    assert_eq!(phone.executed.lock().unwrap().len(), 4);
}

#[tokio::test]
async fn buttons_and_spoken_numbers_need_no_model() {
    let phone = ScriptedPhone::new([(
        "a/.One",
        vec![node(1, "Button", "Next"), node(2, "Button", "Help")],
    )]);
    let model = MockModel::new([]);
    let mut state = on_phone();
    state.show_numbers = true;
    for task in ["/key back", "tap number two"] {
        let (outcome, events) = run_on(&phone, &model, &mut state, task).await;
        assert_eq!(outcome.status().label, "Done", "{task}: {events:?}");
        assert!(state.timing.contains("no model needed"), "{}", state.timing);
    }
    assert_eq!(*phone.executed.lock().unwrap(), ["key BACK", "tap 100 200"]);
    // A refused step is neither "Done" nor a question for the model.
    let (outcome, _) = run_on(&phone, &model, &mut state, "/intent nonsense").await;
    assert_eq!(outcome.status().label, "Stopped");
    assert!(!outcome.status().error.is_empty());
    assert!(model.prompts.lock().unwrap().is_empty());
}

/// Item numbers belong to the screen the model saw.
#[tokio::test]
async fn numbers_from_an_old_screen_are_never_tapped() {
    let phone = ScriptedPhone::new([
        (
            "a/.One",
            vec![node(1, "Button", "Next"), node(2, "Button", "Help")],
        ),
        (
            "a/.Two",
            vec![node(1, "Button", "Back"), node(2, "Button", "Delete all")],
        ),
    ]);
    let model = MockModel::new(["tap #1\ntap #2\n", "done \"stopped in time\"\n"]);
    let (outcome, _) = run_on(&phone, &model, &mut PlannerState::new(), "go on").await;
    assert_eq!(outcome.status().label, "Done");
    assert_eq!(*phone.executed.lock().unwrap(), ["tap 100 100"]);
    let prompts = model.prompts.lock().unwrap();
    assert!(
        prompts[1].contains("must be chosen again"),
        "{}",
        prompts[1]
    );
}

/// Plain coordinates must not slip past the confirmation card.
#[tokio::test]
async fn coordinates_on_a_risky_button_ask_first() {
    let phone = ScriptedPhone::new([("a/.Chat", vec![node(1, "Button", "Send")])]);
    let model = MockModel::new(["tap 110 105\ndone \"sent\"\n"]);
    let (outcome, _) = run_on(&phone, &model, &mut PlannerState::new(), "send it").await;
    assert_eq!(outcome.status().label, "Stopped");
    assert_eq!(*phone.confirms.lock().unwrap(), ["tap \"Send\""]);
    assert!(phone.executed.lock().unwrap().is_empty());
}

/// A long page with these rows in view.
fn list_page(rows: &[&str]) -> (&'static str, Vec<ElementNode>) {
    let mut nodes = vec![ElementNode {
        scrollable: true,
        clickable: false,
        cx: 540,
        cy: 1200,
        width: 1080,
        height: 2000,
        ..node(1, "RecyclerView", "")
    }];
    let rows = rows.iter().zip(2..);
    nodes.extend(rows.map(|(text, index)| node(index, "TextView", text)));
    ("com.android.settings/.Settings", nodes)
}

#[tokio::test]
async fn a_row_below_the_screen_is_scrolled_into_view() {
    let phone = ScriptedPhone::new([
        list_page(&["Network", "Sound"]),
        list_page(&["Sound", "Battery"]),
        list_page(&["Battery", "Location"]),
        (
            "com.android.settings/.Location",
            vec![node(1, "Switch", "Use location")],
        ),
    ]);
    let model = MockModel::new(["tap \"Location\"\ndone \"Location is open.\""]);
    let (outcome, _) = run_on(&phone, &model, &mut PlannerState::new(), "open location").await;
    assert_eq!(outcome.status().label, "Done");
    let down = "swipe 540 1700 540 700 500";
    assert_eq!(*phone.executed.lock().unwrap(), [down, down, "tap 100 300"]);
}

/// The box for the number was below the screen, so a real model wrote it into "Last name".
#[tokio::test]
async fn a_phone_number_finds_its_box_further_down() {
    let form = |boxes: &[(&str, bool)]| {
        let (app, mut nodes) = list_page(&[]);
        let boxes = boxes.iter().zip(2..);
        nodes.extend(boxes.map(|((text, focused), index)| ElementNode {
            focused: *focused,
            ..node(index, "EditText", text)
        }));
        (app, nodes)
    };
    let phone = ScriptedPhone::new([
        form(&[("First name", true), ("Last name", false)]),
        form(&[("Sara", true), ("Last name", false)]),
        form(&[("Last name", false), ("Phone", false)]),
        form(&[("Last name", false), ("Phone", true)]),
    ]);
    let model = MockModel::new([
        "type \"Sara\"\ntype \"07501234567\"",
        "done \"Sara is ready.\"",
        "done \"Sara is ready.\"",
    ]);
    let task = "new contact sara with the number 07501234567";
    run_on(&phone, &model, &mut on_phone(), task).await;
    let steps = [
        "type \"Sara\"",
        "swipe 540 1700 540 700 500",
        "tap 100 300",
        "type \"07501234567\"",
    ];
    assert_eq!(*phone.executed.lock().unwrap(), steps);
}

#[tokio::test]
async fn an_answer_further_down_the_page_is_found() {
    let phone = ScriptedPhone::new([
        list_page(&["Device name, Magic7", "IMEI"]),
        list_page(&["IMEI", "Android version, 16"]),
    ]);
    let model = MockModel::new([
        "done \"The list does not show the version.\"",
        "done \"Android 16.\"",
    ]);
    let task = "what android version do i have";
    let (outcome, events) = run_on(&phone, &model, &mut on_phone(), task).await;
    assert_eq!(outcome.status().label, "Done");
    assert!(matches!(events.last(), Some(PlannerEvent::Done(text)) if text == "Android 16."));
    assert_eq!(phone.executed.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn the_search_for_a_row_ends_with_the_list() {
    let phone = ScriptedPhone::new([list_page(&["Network", "Sound"])]);
    let model = MockModel::new(["tap \"Printer\"", "say \"There is none.\""]);
    let (_, _) = run_on(&phone, &model, &mut PlannerState::new(), "open printer").await;
    assert_eq!(phone.executed.lock().unwrap().len(), 1);
    let prompts = model.prompts.lock().unwrap();
    assert!(prompts[1].contains("Could not find \"Printer\""));
}

/// A small model opened the timer, did not notice, and went on to the stopwatch.
#[tokio::test]
async fn a_task_ends_where_it_was_meant_to_go() {
    let tabs = || vec![node(1, "Button", "Timer"), node(2, "Button", "Stopwatch")];
    let mut open = tabs();
    open[0].selected = true;
    let phone = ScriptedPhone::new([
        (OWN_SHEET, Vec::new()),
        ("com.clock/.Main", tabs()),
        ("com.clock/.Main", open),
    ]);
    let model = MockModel::new(["open clock", "tap \"Timer\"", "tap \"Stopwatch\""]);
    let task = "open clock and go to the timer";
    let (outcome, events) = run_on(&phone, &model, &mut on_phone(), task).await;
    assert_eq!(outcome.status().label, "Done");
    assert!(matches!(events.last(), Some(PlannerEvent::Done(text)) if text == "Timer is open."));
    assert_eq!(phone.executed.lock().unwrap().len(), 2);
    assert_eq!(model.prompts.lock().unwrap().len(), 2);
}

/// Nothing to do is no reason to press anything.
#[tokio::test]
async fn a_switch_that_is_right_already_ends_the_task() {
    let mut switch = node(1, "Switch", "Use Dark theme");
    switch.checked = true;
    let phone = ScriptedPhone::new([("com.android.settings/.Dark", vec![switch])]);
    let model = MockModel::new(["tap \"Dark theme\""]);
    let task = "open settings and turn on dark theme";
    let (outcome, events) = run_on(&phone, &model, &mut on_phone(), task).await;
    assert_eq!(outcome.status().label, "Done");
    assert!(matches!(events.last(), Some(PlannerEvent::Done(text)) if text == "Dark theme is on."));
    assert!(phone.executed.lock().unwrap().is_empty());
    assert!(model.prompts.lock().unwrap().is_empty());
}

/// The model pressed the title of the page again and again.
#[tokio::test]
async fn the_switch_is_meant_and_not_the_title() {
    let page = |on| {
        let switch = ElementNode {
            checked: on,
            ..node(2, "Switch", "Use location")
        };
        let rows = vec![node(1, "TextView", "Location"), switch];
        ("com.android.settings/.Location", rows)
    };
    let phone = ScriptedPhone::new([page(true), page(false)]);
    let model = MockModel::new(["tap \"Location\""]);
    let (outcome, _) = run_on(&phone, &model, &mut on_phone(), "turn off location").await;
    assert_eq!(outcome.status().label, "Done");
    assert_eq!(*phone.executed.lock().unwrap(), ["tap 100 200"]);
}

/// With no app open, the answer is somewhere else.
#[tokio::test]
async fn an_answer_that_needs_an_app_opens_one() {
    let phone = ScriptedPhone::new([
        (OWN_SHEET, Vec::new()),
        (
            "com.weather/.Main",
            vec![node(1, "TextView", "Tomorrow, 21 degrees")],
        ),
    ]);
    let model = MockModel::new([
        "done \"The list does not show the weather.\"",
        "open weather",
        "done \"21 degrees tomorrow.\"",
    ]);
    let task = "what is the weather tomorrow";
    let (outcome, _) = run_on(&phone, &model, &mut on_phone(), task).await;
    assert_eq!(outcome.status().label, "Done");
    assert_eq!(*phone.executed.lock().unwrap(), ["open weather"]);
}

/// "Location is off" is worth nothing on a page without a location switch.
#[tokio::test]
async fn a_switch_that_is_nowhere_in_sight_was_not_turned() {
    let page = |rows: Vec<ElementNode>| ("com.android.settings/.Settings", rows);
    let switch = |on| ElementNode {
        checked: on,
        ..node(1, "Switch", "Use location")
    };
    let phone = ScriptedPhone::new([
        page(vec![
            node(1, "Button", "Sound"),
            node(2, "Button", "Location"),
        ]),
        page(vec![switch(true)]),
        page(vec![switch(false)]),
    ]);
    let model = MockModel::new([
        "done \"Location is off.\"",
        "tap \"Location\"",
        "tap \"Use location\"",
        "done \"Location is off.\"",
    ]);
    let (outcome, _) = run_on(&phone, &model, &mut on_phone(), "turn off location").await;
    assert_eq!(outcome.status().label, "Done");
    assert_eq!(phone.executed.lock().unwrap().len(), 2);
    assert!(model.prompts.lock().unwrap()[1].contains("no such switch"));
}

/// Turning location off brings up a page that offers to turn it on again. A real model
/// pressed that.
#[tokio::test]
async fn an_offer_to_undo_the_task_ends_it() {
    let mut switch = node(1, "Switch", "Use location");
    switch.checked = true;
    let warning = vec![
        node(1, "Button", "Close"),
        node(2, "Button", "Turn on location"),
    ];
    let phone = ScriptedPhone::new([
        ("com.android.settings/.Location", vec![switch]),
        ("com.google.android.gms/.Warning", warning),
    ]);
    let model = MockModel::new(["tap \"Location\"", "tap \"Turn on location\""]);
    let (outcome, events) = run_on(&phone, &model, &mut on_phone(), "turn off location").await;
    assert_eq!(outcome.status().label, "Done");
    assert!(matches!(events.last(), Some(PlannerEvent::Done(text)) if text == "Location is off."));
    assert_eq!(*phone.executed.lock().unwrap(), ["tap 100 100"]);
}

/// The settings hide most switches a few pages deep, but Android can open those pages.
#[tokio::test]
async fn a_setting_that_is_not_on_the_page_is_opened() {
    let app = "com.android.settings/.Settings";
    let page = |on| {
        let mut switch = node(3, "Switch", "Airplane mode");
        switch.checked = on;
        (app, vec![switch])
    };
    let start = || (app, vec![node(2, "Button", "System")]);
    let phone = ScriptedPhone::new([start(), page(false), page(true)]);
    let model = MockModel::new(["tap \"Airplane mode\"", "tap \"Airplane mode\""]);
    let task = "turn on airplane mode";
    let (outcome, events) = run_on(&phone, &model, &mut on_phone(), task).await;
    assert_eq!(outcome.status().label, "Done", "{events:?}");
    let steps = phone.executed.lock().unwrap().clone();
    assert_eq!(steps, ["open Airplane mode", "tap 100 300"]);

    // Nobody asked for airplane mode here.
    let phone = ScriptedPhone::new([start()]);
    let model = MockModel::new(["tap \"Airplane mode\"", "say \"No.\""]);
    run_on(&phone, &model, &mut on_phone(), "turn on dark theme").await;
    assert!(phone.executed.lock().unwrap().is_empty());
}

/// A real model pressed the box that held its own search instead of the result.
#[tokio::test]
async fn a_search_result_is_waited_for() {
    let app = "com.shop/.Search";
    let empty = vec![node(1, "EditText", "Search")];
    let mut results = vec![node(1, "EditText", "green jacket")];
    results[0].focused = true;
    let typed = results.clone();
    results.push(node(2, "Button", "Green jacket, 40 dollars"));
    let phone = ScriptedPhone::new([
        (app, empty.clone()),
        (app, empty),
        (app, typed),
        (app, results),
        ("com.shop/.Item", vec![node(1, "TextView", "Green jacket")]),
    ]);
    let model = MockModel::new([
        "search \"green jacket\"\ntap \"Green jacket\"",
        "done \"Here is the green jacket.\"",
    ]);
    let task = "find the green jacket";
    let (outcome, events) = run_on(&phone, &model, &mut on_phone(), task).await;
    assert_eq!(outcome.status().label, "Done", "{events:?}");
    let steps = phone.executed.lock().unwrap().clone();
    let search = ["tap 100 100", "type \"green jacket\"", "key ENTER"];
    assert_eq!(steps[..3], search, "Enter in a search asks nobody");
    assert_eq!(steps[3..], ["tap 100 200"]);
}

/// Asked for the Android version, a real model began to sign in to Google.
#[tokio::test]
async fn nobody_is_signed_in_unasked() {
    let page = || {
        vec![
            node(1, "Button", "Sign in"),
            node(2, "Button", "More options"),
        ]
    };
    let phone = ScriptedPhone::new([("com.google.android.gms/.Main", page())]);
    let model = MockModel::new(["tap \"Sign in\"", "say \"I do not know.\""]);
    let task = "what android version do i have";
    run_on(&phone, &model, &mut on_phone(), task).await;
    assert!(phone.executed.lock().unwrap().is_empty());
    assert!(model.prompts.lock().unwrap()[1].contains("Do not sign in"));

    // When it was asked for, the user still has to approve it.
    let phone = ScriptedPhone::new([("com.google.android.gms/.Main", page())]);
    let model = MockModel::new(["tap \"Sign in\""]);
    let (outcome, _) = run_on(&phone, &model, &mut on_phone(), "sign in to google").await;
    assert_eq!(outcome.status().label, "Stopped");
    assert_eq!(phone.confirms.lock().unwrap().len(), 1);
}

/// Two wrong steps in turn are a loop as well.
#[tokio::test]
async fn going_back_and_forth_is_stopped() {
    let phone = ScriptedPhone::new([("a/.One", vec![node(1, "Button", "Next")])]);
    let model = MockModel::new(["tap \"Inbox\"", "tap \"Outbox\""].repeat(5));
    let (outcome, _) = run_on(&phone, &model, &mut on_phone(), "open the inbox").await;
    assert_eq!(outcome.status().label, "Stopped");
    assert_eq!(model.prompts.lock().unwrap().len(), 5);
}

/// A phone on which an app shows nothing for a while after it was opened.
struct SlowStart(ScriptedPhone, AtomicU64);

impl PlannerDevice for SlowStart {
    fn activity(&self) -> BoxFuture<'_, String> {
        match self.1.load(Ordering::SeqCst) {
            0 => self.0.activity(),
            _ => Box::pin(async { OWN_SHEET.to_owned() }),
        }
    }
    fn elements(&self) -> BoxFuture<'_, Vec<ElementNode>> {
        let left = self.1.load(Ordering::SeqCst);
        if left == 0 {
            return self.0.elements();
        }
        self.1.store(left - 1, Ordering::SeqCst);
        Box::pin(async { Vec::new() })
    }
    fn execute(&self, cmd: AssistantCmd) -> BoxFuture<'_, ExecOutcome> {
        self.1.store(8, Ordering::SeqCst);
        self.0.execute(cmd)
    }
    fn confirm(&self, a: String, b: String, c: String) -> BoxFuture<'_, bool> {
        self.0.confirm(a, b, c)
    }
    fn frame_seq(&self) -> u64 {
        1
    }
    fn wait_screen_change(&self, _: u64) -> BoxFuture<'_, bool> {
        Box::pin(async { true })
    }
}

/// On a background display, a real model was shown "no app is open" three times while
/// the settings were still opening, and opened them again each time.
#[tokio::test]
async fn an_app_that_opens_slowly_is_waited_for() {
    let phone = SlowStart(
        ScriptedPhone::new([
            (OWN_SHEET, Vec::new()),
            (
                "com.android.settings/.Settings",
                vec![node(1, "Button", "Sound")],
            ),
        ]),
        AtomicU64::new(0),
    );
    let model = MockModel::new(["open settings", "done \"Here is Sound.\""]);
    let ctx = PlannerContext {
        mode: AssistantMode::Act,
        device: &phone,
        model: &model,
        ring: None,
        cancel: CancellationToken::new(),
        width: 1080,
        height: 2400,
        task: Some("open settings and find sound"),
    };
    run_planner(ctx, &mut on_phone(), &mut |_| {}).await;
    let prompts = model.prompts.lock().unwrap();
    assert!(prompts[1].contains("- Sound"), "{}", prompts[1]);
}

#[tokio::test]
async fn pressing_the_open_tab_is_enough() {
    let mut tab = node(1, "Button", "Timer");
    tab.selected = true;
    let device = MockDevice::new(vec![tab]);
    device.with_screen([false]);
    let model = MockModel::new(["tap \"Timer\"\ndone \"The timer is open.\""]);
    let (_, status) = run(AssistantMode::Act, &device, &model).await;
    assert_eq!(status.label, "Done");
    assert_eq!(model.prompts.lock().unwrap().len(), 1);
}

/// Android adds rows a moment after a page opens. The reply below was written without
/// the row that the user asked for.
#[tokio::test]
async fn a_row_that_appears_late_gets_a_second_look() {
    struct Late(ScriptedPhone, AtomicU64);
    impl PlannerDevice for Late {
        fn activity(&self) -> BoxFuture<'_, String> {
            self.0.activity()
        }
        fn elements(&self) -> BoxFuture<'_, Vec<ElementNode>> {
            let first = self.1.fetch_add(1, Ordering::SeqCst) == 0;
            Box::pin(async move {
                let mut rows = self.0.elements().await;
                if first {
                    rows.pop();
                }
                rows
            })
        }
        fn execute(&self, cmd: AssistantCmd) -> BoxFuture<'_, ExecOutcome> {
            self.0.execute(cmd)
        }
        fn confirm(&self, a: String, b: String, c: String) -> BoxFuture<'_, bool> {
            self.0.confirm(a, b, c)
        }
        fn frame_seq(&self) -> u64 {
            1
        }
        fn wait_screen_change(&self, _: u64) -> BoxFuture<'_, bool> {
            Box::pin(async { true })
        }
    }
    let page = |on| {
        let mut switch = node(2, "Switch", "Airplane mode");
        switch.checked = on;
        let rows = vec![node(1, "TextView", "Mobile network security"), switch];
        ("com.android.settings/.Network", rows)
    };
    let phone = Late(
        ScriptedPhone::new([page(false), page(true)]),
        AtomicU64::new(0),
    );
    let model = MockModel::new([
        "tap \"Mobile network security\"",
        "tap \"Airplane mode\"\ndone \"Airplane mode is on.\"",
    ]);
    let ctx = PlannerContext {
        mode: AssistantMode::Act,
        device: &phone,
        model: &model,
        ring: None,
        cancel: CancellationToken::new(),
        width: 1080,
        height: 2400,
        task: Some("turn on airplane mode"),
    };
    let outcome = run_planner(ctx, &mut on_phone(), &mut |_| {}).await;
    assert_eq!(outcome.status().label, "Done");
    assert_eq!(*phone.0.executed.lock().unwrap(), ["tap 100 200"]);
}

/// A failed task must leave the assistant ready for the next one.
#[tokio::test]
async fn a_failed_task_keeps_the_session_alive() {
    let phone = ScriptedPhone::new([("a/.One", vec![node(1, "Button", "Next")])]);
    let model = StreamingFailure;
    let (outcome, _) = run_on(&phone, &model, &mut PlannerState::new(), "go").await;
    assert!(outcome.keeps_listening());
    let (status, summary) = outcome.end_status();
    assert_eq!(status.label, "Ready");
    assert!(summary.contains("no network"), "{summary}");
}

struct StreamingFailure;

impl PlannerModel for StreamingFailure {
    fn stream<'a>(
        &'a self,
        _: String,
        _: &'a mut (dyn FnMut(&str) + Send),
    ) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async { Err("no network".to_owned()) })
    }
}

/// The engine is gone the first time, and answers from then on.
struct Restarting(AtomicU64);

impl PlannerModel for Restarting {
    fn stream<'a>(
        &'a self,
        _: String,
        write: &'a mut (dyn FnMut(&str) + Send),
    ) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async move {
            if self.0.fetch_add(1, Ordering::SeqCst) == 0 {
                let gone = crate::local_llm::STOPPED;
                return Err(format!("planner stream failed: {gone}"));
            }
            write("done \"One button.\"");
            Ok(())
        })
    }
}

/// While a video plays, Android may stop the engine to get its memory.
#[tokio::test]
async fn an_engine_that_was_stopped_is_asked_again() {
    let phone = ScriptedPhone::new([("a/.One", vec![node(1, "Button", "Next")])]);
    let model = Restarting(AtomicU64::new(0));
    let (outcome, events) = run_on(&phone, &model, &mut on_phone(), "what is here").await;
    assert_eq!(outcome.status().label, "Done", "{events:?}");
    assert_eq!(model.0.load(Ordering::SeqCst), 2);
}

/// Records what an on-phone model is asked to read, and when.
#[derive(Default)]
struct PhoneModel {
    ahead: StdMutex<Vec<PlannerPrompt>>,
    asked: StdMutex<Vec<PlannerPrompt>>,
}

impl PlannerModel for PhoneModel {
    fn stream<'a>(
        &'a self,
        _: String,
        _: &'a mut (dyn FnMut(&str) + Send),
    ) -> BoxFuture<'a, Result<(), String>> {
        panic!("on-phone models get the structured prompt")
    }

    fn stream_structured<'a>(
        &'a self,
        prompt: PlannerPrompt,
        frame: Option<ScreenFrame>,
        on_delta: &'a mut (dyn FnMut(&str) + Send),
    ) -> BoxFuture<'a, Result<(), String>> {
        assert!(frame.is_none());
        self.asked.lock().unwrap().push(prompt);
        on_delta("done \"ok\"");
        Box::pin(async { Ok(()) })
    }

    fn read_ahead(&self, prompt: PlannerPrompt) -> BoxFuture<'_, ()> {
        self.ahead.lock().unwrap().push(prompt);
        Box::pin(async {})
    }
}

/// Everything except the task itself is read before the task exists.
#[tokio::test]
async fn the_screen_is_read_before_the_task_exists() {
    let phone = ScriptedPhone::new([("com.app/.Main", vec![node(1, "Button", "Next")])]);
    let model = PhoneModel::default();
    let mut state = on_phone();
    let idle = Idle {
        mode: AssistantMode::Act,
        device: &phone,
        model: &model,
        size: (1080, 2400),
    };
    for _ in 0..2 {
        state.read_ahead(&idle).await;
    }
    run_on(&phone, &model, &mut state, "press next").await;
    let ahead = model.ahead.lock().unwrap().clone();
    let asked = model.asked.lock().unwrap().clone();
    assert_eq!(ahead.len(), 1, "an unchanged screen is read once");
    assert_eq!(asked[0].system, ahead[0].system);
    assert_eq!(asked[0].history, ahead[0].history);
    assert_eq!(
        asked[0].user.strip_prefix(&ahead[0].user),
        Some(" press next")
    );
    assert!(asked[0].grammar.as_ref().unwrap().contains("tap ::="));

    // Cloud models have nothing to keep, so nothing is sent early.
    PlannerState::new().read_ahead(&idle).await;
    assert_eq!(model.ahead.lock().unwrap().len(), 1);
}

/// What was worked out while the user was speaking is used once they stop.
#[tokio::test]
async fn a_prepared_reply_saves_the_first_model_call() {
    let phone = ScriptedPhone::new([("com.app/.Main", vec![node(1, "Button", "Next")])]);
    let model = PhoneModel::default();
    let mut state = on_phone();
    let idle = Idle {
        mode: AssistantMode::Act,
        device: &phone,
        model: &model,
        size: (1080, 2400),
    };
    state.think_ahead(&idle, "press next").await;
    assert!(
        phone.executed.lock().unwrap().is_empty(),
        "nothing is done yet"
    );
    let (outcome, _) = run_on(&phone, &model, &mut state, "Press next.").await;
    assert_eq!(outcome.status().label, "Done");
    assert_eq!(model.asked.lock().unwrap().len(), 1, "asked only once");

    // The user went on speaking: what was prepared must not be used.
    state.think_ahead(&idle, "press next").await;
    run_on(&phone, &model, &mut state, "press next and then go back").await;
    let asked = model.asked.lock().unwrap();
    assert_eq!(asked.len(), 3);
    assert!(asked[2].user.ends_with("press next and then go back"));
}

/// A pause before a correction is enough time to plan, never to launch the first app.
#[tokio::test]
async fn a_prepared_launch_waits_for_the_final_app() {
    for (task, expected, calls) in [
        ("Open calculator.", "open calculator", 1),
        ("Open clock.", "open clock", 2),
    ] {
        let phone = ScriptedPhone::new([("com.launcher/.Home", vec![node(1, "Button", "Phone")])]);
        let model = MockModel::new(["open calculator", "open clock"]);
        let mut state = on_phone();
        let idle = Idle {
            mode: AssistantMode::Act,
            device: &phone,
            model: &model,
            size: (1080, 2400),
        };
        state.think_ahead(&idle, "Open calculator").await;
        assert!(phone.executed.lock().unwrap().is_empty());
        run_on(&phone, &model, &mut state, task).await;
        assert_eq!(*phone.executed.lock().unwrap(), [expected]);
        assert_eq!(model.prompts.lock().unwrap().len(), calls);
    }
}

/// The middle of an alarm that is folded out belongs to a row inside it.
#[tokio::test]
async fn a_card_is_pressed_where_nothing_else_is() {
    let mut card = node(1, "Button", "7:30 AM Alarm");
    (card.cx, card.cy, card.width, card.height) = (540, 750, 1000, 700);
    let mut inside = node(2, "Button", "Google Assistant Routine");
    (inside.cx, inside.cy, inside.width, inside.height) = (540, 760, 1000, 120);
    let phone = ScriptedPhone::new([("com.clock/.Alarms", vec![card, inside])]);
    let model = MockModel::new(["tap @\"7:30 AM Alarm\""]);
    run_on(&phone, &model, &mut on_phone(), "show the 7:30 alarm").await;
    let executed = phone.executed.lock().unwrap().clone();
    let mut numbers = executed[0]
        .split(' ')
        .filter_map(|part| part.parse::<i32>().ok());
    let (x, y) = (numbers.next().unwrap(), numbers.next().unwrap());
    assert!((40..=1040).contains(&x) && (400..=1100).contains(&y));
    assert!((y - 760).abs() > 60, "pressed the row inside: {executed:?}");
}

#[tokio::test]
async fn a_change_that_never_happened_is_not_claimed() {
    let mut search = node(1, "EditText", "Search contacts");
    search.focused = true;
    let phone = ScriptedPhone::new([(
        "com.android.contacts/.People",
        vec![
            search,
            node(2, "Button", "Labels"),
            node(3, "Button", "Sara"),
        ],
    )]);
    let model = MockModel::new([
        "search \"07709876543\"",
        "done \"The number has been changed.\"",
        "done \"The number has been changed.\"",
    ]);
    let task = "change her number to 07709876543";
    let (_, events) = run_on(&phone, &model, &mut on_phone(), task).await;
    let done: Vec<&String> = events
        .iter()
        .filter_map(|event| match event {
            PlannerEvent::Done(summary) => Some(summary),
            _ => None,
        })
        .collect();
    assert!(
        done.iter().all(|summary| summary.contains("did not see")),
        "{events:?}"
    );
    assert!(model.prompts.lock().unwrap().len() > 2, "it is asked again");
}

/// A video has no search field. The results behind it do.
#[tokio::test]
async fn a_search_goes_back_to_the_page_that_has_one() {
    let app = "com.google.android.youtube/.Home";
    let mut field = node(1, "EditText", "Search YouTube");
    field.focused = true;
    let phone = ScriptedPhone::new([
        (
            app,
            vec![
                node(1, "Button", "Video player"),
                node(2, "Button", "Like"),
                node(3, "Button", "Share"),
            ],
        ),
        (
            app,
            vec![
                node(1, "Button", "Cast"),
                node(2, "Button", "Search"),
                node(3, "Button", "Home"),
            ],
        ),
        (app, vec![field]),
    ]);
    let model = MockModel::new(["search \"cats\"", "done \"Here are cats.\""]);
    let (_, events) = run_on(&phone, &model, &mut on_phone(), "find cats").await;
    assert_eq!(
        *phone.executed.lock().unwrap(),
        ["key BACK", "tap 100 200", "type \"cats\"", "key ENTER"],
        "{events:?}"
    );
}

/// Chrome sometimes takes no notice of Enter and only offers the words as a suggestion.
#[tokio::test]
async fn a_browser_that_only_suggests_is_helped_along() {
    let browser = "com.android.chrome/.Main";
    let mut bar = node(1, "EditText", "weather in Erbil");
    bar.focused = true;
    bar.resource_id = "com.android.chrome:id/url_bar".to_owned();
    let mut empty = bar.clone();
    empty.text = "Search or type web address".to_owned();
    let waiting = vec![
        bar,
        node(2, "Button", "weather in erbil"),
        node(3, "Button", "weather in erbil tomorrow"),
    ];
    let phone = ScriptedPhone::new([
        (browser, vec![empty, node(2, "Button", "Tabs")]),
        (browser, waiting.clone()),
        (browser, waiting),
        (
            browser,
            vec![node(1, "Button", "Results"), node(2, "Button", "Sunny")],
        ),
    ]);
    let model = MockModel::new(["search \"weather in Erbil\"", "done \"It is sunny.\""]);
    let (_, events) = run_on(
        &phone,
        &model,
        &mut on_phone(),
        "how is the weather in Erbil",
    )
    .await;
    assert_eq!(
        *phone.executed.lock().unwrap(),
        ["type \"weather in Erbil\"", "key ENTER", "tap 100 200"],
        "{events:?}"
    );
}

/// Asked to delete an alarm, a model tapped its time first. That opened a clock to change
/// it, and "Delete" had been on the page before.
#[tokio::test]
async fn a_needless_step_is_taken_back() {
    let clock = "com.android.deskclock/.Main";
    let alarm = || {
        vec![
            node(1, "Button", "7:30 AM"),
            node(2, "Button", "Snooze"),
            node(3, "Button", "Add alarm"),
        ]
    };
    let phone = ScriptedPhone::new([
        (clock, alarm()),
        (
            clock,
            vec![node(1, "Button", "Cancel"), node(2, "Button", "OK")],
        ),
        (clock, alarm()),
        (clock, vec![node(1, "Button", "Add alarm")]),
    ]);
    let model = MockModel::new(["tap \"7:30 AM\"\ntap \"Snooze\"", "done \"Snoozed.\""]);
    run_on(&phone, &model, &mut on_phone(), "snooze that alarm").await;
    assert_eq!(
        *phone.executed.lock().unwrap(),
        ["tap 100 100", "key BACK", "tap 100 200"]
    );
}

/// A model that was asked to change Sara's number wrote it over her name.
#[tokio::test]
async fn a_phone_number_goes_into_its_box() {
    let mut name = node(1, "EditText", "Sara");
    name.focused = true;
    let form = vec![
        name,
        node(2, "EditText", "+1"),
        node(3, "TextView", "Phone (Mobile)"),
        node(4, "Button", "Share"),
    ];
    let phone = ScriptedPhone::new([("com.google.android.contacts/.Editor", form)]);
    let model = MockModel::new(["type \"07501234567\"", "say \"Written.\""]);
    run_on(&phone, &model, &mut on_phone(), "write her number").await;
    assert_eq!(phone.executed.lock().unwrap()[0], "tap 100 200");
}

/// "Turn it off again" says nothing about which switch is meant, so nothing could tell
/// that it was done.
#[tokio::test]
async fn it_is_what_the_last_task_was_about() {
    let page = |button: &'static str| {
        let title = node(1, "TextView", "Do Not Disturb");
        (
            "com.android.settings/.Modes",
            vec![title, node(2, "Button", button)],
        )
    };
    let phone = ScriptedPhone::new([page("Turn off"), page("Turn on now")]);
    let model = MockModel::new(["tap \"Do Not Disturb\""]);
    let mut state = on_phone();
    state.record_exchange("turn on do not disturb", "Not finished.");
    let (_, events) = run_on(&phone, &model, &mut state, "turn it off again").await;
    assert_eq!(*phone.executed.lock().unwrap(), ["tap 100 200"]);
    let done = PlannerEvent::Done("Do Not Disturb is off.".to_owned());
    assert_eq!(events.last(), Some(&done), "{events:?}");
    assert!(model.prompts.lock().unwrap()[0].contains("Task: turn off do not disturb"));
}

#[tokio::test]
async fn a_new_wish_is_not_mixed_with_the_one_it_interrupts() {
    let phone = ScriptedPhone::new([("com.launcher/.Home", vec![node(1, "Button", "Clock")])]);
    let model = MockModel::new(["timer 5 minutes"]);
    let task = format!("start a 5 minute timer{REPLACES}delete that alarm");
    run_on(&phone, &model, &mut on_phone(), &task).await;
    assert_eq!(*phone.executed.lock().unwrap(), ["timer 5 minutes"]);
    assert!(!model.prompts.lock().unwrap()[0].contains("delete that alarm"));
}

#[tokio::test]
async fn a_number_is_typed_on_the_keys_of_a_dial_pad() {
    let mut pad: Vec<ElementNode> = (0..10u32)
        .map(|digit| node(digit + 1, "Button", &digit.to_string()))
        .collect();
    pad.push(node(11, "Button", "Call"));
    let phone = ScriptedPhone::new([("com.dialer/.Pad", pad)]);
    let model = MockModel::new(["type \"104\"\nsay \"Ready.\""]);
    run_on(&phone, &model, &mut on_phone(), "write 104").await;
    assert_eq!(
        *phone.executed.lock().unwrap(),
        ["tap 100 200", "tap 100 100", "tap 100 500"]
    );
}

/// The first start of an app takes seconds, and until then the home screen is still there.
#[tokio::test]
async fn a_pressed_icon_gets_time_to_open_its_app() {
    let mut phone = ScriptedPhone::new([
        ("com.launcher/.Home", vec![node(1, "Button", "Chrome")]),
        (
            "com.android.chrome/.Main",
            vec![node(1, "Button", "New tab")],
        ),
    ]);
    phone.lag = 9;
    let model = MockModel::new(["tap \"Chrome\"", "done \"Here it is.\""]);
    run_on(&phone, &model, &mut on_phone(), "show my tabs in chrome").await;
    let prompts = model.prompts.lock().unwrap();
    assert!(prompts[1].contains("Screen: chrome"), "{}", prompts[1]);
}

/// A model that wants to write must hear that there is nothing to write in, or it does the
/// same again.
#[tokio::test]
async fn a_page_without_a_text_box_is_mentioned() {
    let page = ["Edit contact", "Call", "Share contact"];
    let page = (1..).zip(page).map(|(id, name)| node(id, "Button", name));
    let phone = ScriptedPhone::new([
        ("com.contacts/.List", vec![node(1, "Button", "Sara")]),
        ("com.contacts/.Person", page.collect()),
    ]);
    let model = MockModel::new(["tap \"Sara\"\ntype \"104\"", "done \"Stopped.\""]);
    run_on(&phone, &model, &mut on_phone(), "change her number to 104").await;
    let prompts = model.prompts.lock().unwrap();
    assert!(prompts[1].contains("no text box"), "{}", prompts[1]);
}

/// YouTube was still opening its keyboard when Enter came, and only offered suggestions.
#[tokio::test]
async fn a_missed_enter_is_pressed_again() {
    let app = "com.google.android.youtube/.Search";
    let mut field = node(1, "EditText", "oud music");
    field.focused = true;
    field.resource_id = "com.google.android.youtube:id/search_edit_text".to_owned();
    let mut empty = field.clone();
    empty.text = "Search YouTube".to_owned();
    let waiting = vec![field, node(2, "Button", "oud music")];
    let phone = ScriptedPhone::new([
        (app, vec![empty]),
        (app, waiting.clone()),
        (app, waiting),
        (app, vec![node(1, "Button", "Oud by the river")]),
    ]);
    let model = MockModel::new(["search \"oud music\"", "done \"Here it is.\""]);
    run_on(&phone, &model, &mut on_phone(), "look for oud music").await;
    assert_eq!(
        *phone.executed.lock().unwrap(),
        ["type \"oud music\"", "key ENTER", "key ENTER"]
    );
}

#[tokio::test]
async fn cross_app_storage_to_note_carries_value_and_guides_to_notes() {
    let storage_page = vec![
        node(1, "TextView", "Storage"),
        node(2, "TextView", "168.39 GB free"),
    ];
    let notes_list = vec![node(1, "Button", "Search"), node(2, "Button", "Typed note")];
    let mut editor = node(1, "EditText", "");
    editor.focused = true;
    let editor_page = vec![editor, node(2, "Button", "OK")];
    let phone = ScriptedPhone::new([
        ("com.android.settings/.Storage", storage_page),
        ("com.hihonor.notepad/.NotePadActivity", notes_list),
        (
            "com.hihonor.notepad/.NoteEditorActivity",
            editor_page.clone(),
        ),
        ("com.hihonor.notepad/.NoteEditorActivity", editor_page),
    ]);
    let model = MockModel::new([
        // First turn on Settings: prematurely tries to finish with the reading.
        "done \"168.39 GB free\"",
        // Prompted to open notes, opens Notes (carrying 168.39 GB free across!).
        "open notes",
        // In Notes: taps Typed note, types the carried value, saves, and finishes.
        "tap \"Typed note\"",
        "type \"168.39 GB free\"\ntap \"OK\"\ndone \"Saved 168.39 GB free in a new note.\"",
    ]);
    let (_, events) = run_on(
        &phone,
        &model,
        &mut on_phone(),
        "Check my free storage in Settings, then write it in a new note.",
    )
    .await;
    let prompts = model.prompts.lock().unwrap();
    assert!(
        prompts[1].contains("open notes"),
        "expected redirect to Notes: {}",
        prompts[1]
    );
    assert!(
        prompts[2].contains("168.39 GB free"),
        "expected remembered storage reading inside Notes: {}",
        prompts[2]
    );
    assert!(
        events
            .iter()
            .any(|ev| matches!(ev, PlannerEvent::Done(msg) if msg.contains("168.39 GB free"))),
        "{events:?}"
    );
}

#[tokio::test]
async fn contextual_delete_checks_more_menu_instead_of_backing_out() {
    let open_note = vec![
        node(1, "ImageButton", "Go back"),
        node(2, "TextView", "mesa test 42"),
        node(3, "ImageView", "Share"),
        node(4, "ImageView", "More"),
    ];
    let more_menu = vec![
        node(1, "ViewGroup", "Print"),
        node(2, "ViewGroup", "Delete"),
    ];
    let phone = ScriptedPhone::new([
        ("com.hihonor.notepad/.NoteEditorActivity", open_note),
        ("com.hihonor.notepad/.NoteEditorActivity", more_menu),
    ]);
    let model = MockModel::new([
        // Tries to back out to All notes before checking More -> blocked!
        "tap \"Go back\"",
        // Checks More -> sees Delete -> triggers confirmation and deletes!
        "tap \"More\"",
        "tap \"Delete\"\ndone \"Deleted the note.\"",
    ]);
    let (_, events) = run_on(&phone, &model, &mut on_phone(), "Delete these nodes.").await;
    let prompts = model.prompts.lock().unwrap();
    assert!(
        prompts[1].contains("Try tapping \"More\""),
        "expected More overflow guidance: {}",
        prompts[1]
    );
    assert!(
        events
            .iter()
            .any(|ev| matches!(ev, PlannerEvent::Confirm { .. })),
        "expected Safety Gate Confirm on Delete: {events:?}"
    );
}

fn native_gui_state() -> PlannerState {
    PlannerState::with_screen(ScreenInput {
        direct: true,
        local: true,
        native_gui: true,
        sparing: false,
        reader: None,
    })
}

#[tokio::test]
async fn native_gui_owl_runs_screenshot_coordinate_loop_and_records_history() {
    let phone = ScriptedPhone::new([
        (OWN_SHEET, Vec::new()),
        (
            "com.android.settings/.Settings",
            vec![node(1, "TextView", "Display & brightness")],
        ),
        (
            "com.android.settings/.Display",
            vec![node(1, "TextView", "Sleep, After 5 minutes")],
        ),
    ]);
    let model = MockModel::new([
        "Action: Open Settings.\n<tool_call>\n{\"name\":\"mobile_use\",\"arguments\":{\"action\":\"open\",\"text\":\"Settings\"}}\n</tool_call>",
        "Action: Tap Display & brightness.\n<tool_call>\n{\"name\":\"mobile_use\",\"arguments\":{\"action\":\"click\",\"coordinate\":[500,250]}}\n</tool_call>",
        "Action: Report battery and timeout.\n<tool_call>\n{\"name\":\"mobile_use\",\"arguments\":{\"action\":\"answer\",\"text\":\"Battery is 47% and screen timeout is 5 minutes.\"}}\n</tool_call>",
    ]);
    let (outcome, events) = run_on(
        &phone,
        &model,
        &mut native_gui_state(),
        "Check my battery percentage and screen timeout in Settings.",
    )
    .await;
    assert_eq!(outcome.status().label, "Done", "{events:?}");
    assert_eq!(
        *phone.executed.lock().unwrap(),
        ["open Settings", "tap 540 600"]
    );
    assert!(
        events.iter().any(|ev| matches!(
            ev,
            PlannerEvent::Done(text) if text == "Battery is 47% and screen timeout is 5 minutes."
        )),
        "{events:?}"
    );
    let prompts = model.prompts.lock().unwrap();
    assert!(
        prompts[0].contains("mobile_use") && prompts[0].contains("1000x1000"),
        "expected native mobile_use system prompt: {}",
        prompts[0]
    );
    assert!(
        prompts[1].contains("Step 1: Open Settings."),
        "expected clean Action note in Previous actions: {}",
        prompts[1]
    );
    assert!(
        prompts[2].contains("Step 2: Tap Display & brightness."),
        "expected cumulative Previous actions: {}",
        prompts[2]
    );
    assert!(
        phone.pictures.load(Ordering::SeqCst) >= 3,
        "expected a fresh screenshot on every native GUI turn"
    );
}

#[tokio::test]
async fn native_gui_owl_blocks_taps_on_own_sheet_and_retries_malformed_tool_call() {
    let phone = ScriptedPhone::new([
        (OWN_SHEET, Vec::new()),
        (
            "com.google.android.apps.translate/.Main",
            vec![node(1, "TextView", "Translate anything")],
        ),
    ]);
    let model = MockModel::new([
        // Turn 1: wrongly tries to click Mesa's own overlay -> refused without tapping!
        "Action: Click Google Translate.\n<tool_call>{\"name\":\"mobile_use\",\"arguments\":{\"action\":\"click\",\"coordinate\":[500,500]}}</tool_call>",
        // Turn 2: forgets <tool_call> -> reprompted with FORMAT_RETRY_HINT!
        "I will open Google Translate now.",
        // Turn 3: recovers with valid open tool call!
        "Action: Open Google Translate.\n<tool_call>{\"name\":\"mobile_use\",\"arguments\":{\"action\":\"open\",\"text\":\"Google Translate\"}}</tool_call>",
        // Turn 4: visually clicks non-EditText input & types directly without compact refusal!
        "Action: Type text.\n<tool_call>{\"name\":\"mobile_use\",\"arguments\":{\"action\":\"type\",\"coordinate\":[500,300],\"text\":\"where is the train station\"}}</tool_call>",
        "Action: Finish.\n<tool_call>{\"name\":\"mobile_use\",\"arguments\":{\"action\":\"answer\",\"text\":\"駅はどこですか？\"}}</tool_call>",
    ]);
    let (outcome, events) = run_on(
        &phone,
        &model,
        &mut native_gui_state(),
        "Translate where is the train station to Japanese using Google Translate.",
    )
    .await;
    assert_eq!(outcome.status().label, "Done", "{events:?}");
    assert_eq!(
        *phone.executed.lock().unwrap(),
        [
            "open Google Translate",
            "tap 540 720",
            "wait 250",
            "type \"where is the train station\"",
        ]
    );
    let prompts = model.prompts.lock().unwrap();
    assert!(
        prompts[1].contains("Mesa Assistant overlay is in front"),
        "{}",
        prompts[1]
    );
    assert!(prompts[2].contains("could not be parsed"), "{}", prompts[2]);
}

#[tokio::test]
async fn native_gui_owl_still_enforces_safety_gate_on_risky_coordinate_click() {
    let mut delete_btn = node(1, "Button", "Delete");
    delete_btn.cx = 540;
    delete_btn.cy = 1200;
    let phone = ScriptedPhone::new([("com.notes/.Editor", vec![delete_btn])]);
    let model = MockModel::new([
        "Action: Tap Delete.\n<tool_call>{\"name\":\"mobile_use\",\"arguments\":{\"action\":\"click\",\"coordinate\":[500,500]}}</tool_call>",
    ]);
    let (outcome, events) =
        run_on(&phone, &model, &mut native_gui_state(), "Delete this note.").await;
    assert_eq!(outcome.status().label, "Stopped", "{events:?}");
    assert_eq!(*phone.confirms.lock().unwrap(), ["tap \"Delete\""]);
    assert!(phone.executed.lock().unwrap().is_empty());
}

#[tokio::test]
async fn native_gui_launches_before_planning_and_rejects_an_unseen_second_app() {
    let phone = ScriptedPhone::new([
        (OWN_SHEET, vec![]),
        (
            "com.hihonor.calculator/.Main",
            vec![node(1, "TextView", "1044")],
        ),
        (
            "com.google.android.apps.translate/.Main",
            vec![node(1, "TextView", "Translate anything")],
        ),
    ]);
    let model = MockModel::new([
        r#"<tool_call>{"action":"terminate","status":"success"}</tool_call>"#,
        r#"<tool_call>{"action":"open","text":"Google Translate"}</tool_call>"#,
        r#"<tool_call>{"action":"answer","text":"Translation visible"}</tool_call>"#,
    ]);
    let (outcome, events) = run_on(&phone, &model, &mut native_gui_state(),
        "Open Calculator, clear the display and calculate 37 times 24 plus 156. Read the result. Then open Google Translate, select English to Spanish.").await;
    assert_eq!(outcome.status().label, "Done", "{events:?}");
    assert_eq!(
        *phone.executed.lock().unwrap(),
        ["open calculator", "open Google Translate"]
    );
    let prompts = model.prompts.lock().unwrap();
    assert!(
        prompts[0].contains("Step 1: Open calculator."),
        "{events:?}"
    );
    assert!(
        prompts[1].contains("google translate has not appeared"),
        "{events:?}"
    );
    assert_eq!(
        events
            .iter()
            .filter(|e| matches!(e, PlannerEvent::Done(_)))
            .count(),
        1
    );
}

#[tokio::test]
async fn native_gui_never_reports_failed_or_interrupted_tasks_as_done() {
    for reply in [
        r#"<tool_call>{"action":"terminate","status":"failure","text":"App unavailable"}</tool_call>"#,
        r#"<tool_call>{"action":"interact","text":"Please take over"}</tool_call>"#,
    ] {
        let phone = ScriptedPhone::new([(OWN_SHEET, vec![])]);
        let (outcome, events) = run_on(
            &phone,
            &MockModel::new([reply]),
            &mut native_gui_state(),
            "Read the result",
        )
        .await;
        assert_eq!(outcome.status().label, "Stopped", "{events:?}");
        assert!(!events.iter().any(|e| matches!(e, PlannerEvent::Done(_))));
    }
}

#[tokio::test]
async fn native_gui_requires_fresh_pixels_before_acting() {
    let mut phone = ScriptedPhone::new([("com.example/.Main", vec![node(1, "Button", "Next")])]);
    phone.no_picture = true;
    let model =
        MockModel::new([r#"<tool_call>{"action":"click","coordinate":[500,500]}</tool_call>"#]);
    let (outcome, events) = run_on(&phone, &model, &mut native_gui_state(), "Tap Next").await;
    assert_eq!(outcome.status().label, "Stopped", "{events:?}");
    assert!(phone.executed.lock().unwrap().is_empty());
    assert!(model.prompts.lock().unwrap().is_empty());
}

#[tokio::test]
async fn native_gui_blocks_launcher_swipes_for_an_explicit_app() {
    let phone = ScriptedPhone::new([(
        "com.hihonor.android.launcher/.Drawer",
        vec![node(1, "TextView", "Search apps")],
    )]);
    let model = MockModel::new([
        r#"<tool_call>{"action":"swipe","coordinate":[500,800],"coordinate2":[500,200]}</tool_call>"#,
        r#"<tool_call>{"action":"swipe","coordinate":[520,850],"coordinate2":[500,220]}</tool_call>"#,
        r#"<tool_call>{"action":"swipe","coordinate":[510,850],"coordinate2":[520,240]}</tool_call>"#,
    ]);
    let (outcome, events) = run_on(
        &phone,
        &model,
        &mut native_gui_state(),
        "Read the screen, then open Google Translate",
    )
    .await;
    assert_eq!(outcome.status().label, "Stopped", "{events:?}");
    assert!(phone.executed.lock().unwrap().is_empty(), "{events:?}");
    assert!(model.prompts.lock().unwrap()[1].contains("instead of swiping"));
}

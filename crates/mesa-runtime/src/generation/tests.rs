use std::future::Future;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use tokio_util::sync::CancellationToken;

use super::{
    append_mid_stream_recovery_turns, classify_pump_outcome, nudge_repeated_failure, read_words,
    retry_turn, tool_loop_ceiling, CollectedTurn, CollectedUsage, EventSink, Failure, GenEventKind,
    PumpTurnError, RetryOutcome, REPEATED_FAILURE_NUDGE, UNATTENDED_AUTO_CONTINUES,
};
use crate::harness::Steer;
use crate::provider::tool_loop::{RunawayGuard, RUNAWAY_FAILURE_THRESHOLD};
use crate::provider::{
    pump_sse, ChunkSource, ParsedToolCall, PumpOutcome, SseEvent, StreamEvent, StreamParser,
    ToolResultData,
};

type FnSource = Box<dyn FnMut() -> Result<Option<Vec<u8>>, String> + Send>;

struct TestSource(FnSource);

impl ChunkSource for TestSource {
    fn next_chunk(&mut self) -> impl Future<Output = Result<Option<Vec<u8>>, String>> + Send {
        let result = (self.0)();
        async move { result }
    }
}

struct TestParser {
    first: Option<String>,
}

impl StreamParser for TestParser {
    fn on_event(&mut self, _event: &SseEvent) -> Vec<StreamEvent> {
        match self.first.take() {
            Some(text) => vec![StreamEvent::Text(text)],
            None => Vec::new(),
        }
    }
}

#[tokio::test]
async fn pre_output_transient_failure_retries_once_and_succeeds() {
    let token = CancellationToken::new();
    let mut client = super::build_client();
    let mut attempts = 0usize;
    let result: Result<CollectedTurn, Failure> =
        retry_turn(&token, &mut client, &|_| {}, &mut |_| {
            attempts += 1;
            let outcome = if attempts == 1 {
                Err(RetryOutcome::Transient(
                    "error sending request: connection reset by peer".to_owned(),
                ))
            } else {
                Ok(CollectedTurn {
                    text: "ok".to_owned(),
                    tool_calls: Vec::new(),
                    thinking_blocks: Vec::new(),
                    finish_reason: None,
                    usage: CollectedUsage::default(),
                    emitted_thinking: false,
                })
            };
            std::future::ready(outcome)
        })
        .await;
    assert_eq!(attempts, 2, "transient pre-output failure must retry once");
    assert_eq!(result.expect("second attempt succeeds").text, "ok");
}

#[tokio::test]
async fn fatal_failure_is_not_retried() {
    let token = CancellationToken::new();
    let mut client = super::build_client();
    let mut attempts = 0usize;
    let result: Result<CollectedTurn, Failure> =
        retry_turn(&token, &mut client, &|_| {}, &mut |_| {
            attempts += 1;
            std::future::ready(Err(RetryOutcome::Fatal(Failure::Error(
                "non-transient".to_owned(),
            ))))
        })
        .await;
    assert_eq!(attempts, 1);
    assert!(result.is_err());
}

#[test]
fn pump_outcome_distinguishes_pre_text_retry_from_mid_stream_drop() {
    let thinking_only = CollectedTurn {
        text: String::new(),
        tool_calls: Vec::new(),
        thinking_blocks: Vec::new(),
        finish_reason: None,
        usage: CollectedUsage::default(),
        emitted_thinking: true,
    };
    let res = classify_pump_outcome(
        PumpOutcome::Failed("connection reset by peer".to_owned()),
        thinking_only,
        false,
    );
    assert!(matches!(res, Err(PumpTurnError::Transient(_))));

    let partial = CollectedTurn {
        text: "partial answer".to_owned(),
        tool_calls: Vec::new(),
        thinking_blocks: Vec::new(),
        finish_reason: None,
        usage: CollectedUsage::default(),
        emitted_thinking: false,
    };
    let res = classify_pump_outcome(
        PumpOutcome::Failed("connection reset by peer".to_owned()),
        partial,
        true,
    );
    match res {
        Err(PumpTurnError::MidStreamDrop { partial, message }) => {
            assert_eq!(partial.text, "partial answer");
            assert_eq!(message, "connection reset by peer");
            let mut turns = Vec::new();
            append_mid_stream_recovery_turns(&mut turns, &partial);
            assert_eq!(turns.len(), 2);
            assert_eq!(turns[0].content, "partial answer");
            assert!(turns[1].content.contains("cut off by a network drop"));
        }
        _ => panic!("expected MidStreamDrop"),
    }
}

#[tokio::test]
async fn stream_drop_after_output_does_not_retry_or_duplicate_text() {
    let calls = Arc::new(AtomicUsize::new(0));
    let seen = calls.clone();
    let mut source = TestSource(Box::new(move || {
        if seen.fetch_add(1, Ordering::SeqCst) == 0 {
            Ok(Some(b"data: hello\n\n".to_vec()))
        } else {
            Err("error sending request: connection reset by peer".to_owned())
        }
    }));
    let token = CancellationToken::new();
    let mut texts = Vec::new();
    let outcome = pump_sse(
        &mut source,
        &mut TestParser {
            first: Some("hello".to_owned()),
        },
        &token,
        Duration::from_millis(10),
        |event| {
            if let StreamEvent::Text(text) = event {
                texts.push(text);
            }
        },
    )
    .await;
    assert!(matches!(outcome, PumpOutcome::Failed(_)));
    assert_eq!(texts, ["hello"]);
    assert_eq!(calls.load(Ordering::SeqCst), 2);
}

#[test]
fn usage_merge_keeps_the_last_value_per_field_within_an_iteration() {
    // Anthropic shape: input + cache reads at message_start, final
    // output count at message_delta (which carries no cache fields).
    let mut usage = CollectedUsage::default();
    assert!(!usage.has_any());
    usage.merge(Some(120), Some(1), 30, 0);
    usage.merge(None, Some(45), 0, 0);
    assert_eq!(usage.input_tokens, Some(120));
    assert_eq!(usage.output_tokens, Some(45));
    assert_eq!(usage.cached_input_tokens, 30);
    assert_eq!(usage.thinking_tokens, 0);
    assert!(usage.has_any());
    // A later cumulative report replaces, never adds.
    usage.merge(Some(200), Some(50), 40, 12);
    assert_eq!(usage.input_tokens, Some(200));
    assert_eq!(usage.output_tokens, Some(50));
    assert_eq!(usage.cached_input_tokens, 40);
    assert_eq!(usage.thinking_tokens, 12);
}

#[test]
fn tool_loop_ceiling_is_far_above_the_configured_cap() {
    // The default of 100 used to end every Orchestrator section, and to
    // pause ordinary chat replies mid-task.
    assert_eq!(tool_loop_ceiling(100), 1_000);
    assert_eq!(tool_loop_ceiling(250), 2_500);
    assert_eq!(tool_loop_ceiling(1), 1_000);
    let chat_continues = crate::provider::tool_loop::DEFAULT_AUTO_CONTINUE_LIMIT;
    assert!(UNATTENDED_AUTO_CONTINUES > chat_continues);
}

#[test]
fn repeated_failure_nudge_starts_at_streak_two_and_never_trips_before_six() {
    let call = ParsedToolCall {
        id: "c1".to_owned(),
        name: "run_command".to_owned(),
        arguments: serde_json::json!({ "command": "cargo test" }),
        thought_signature: None,
    };
    let failing = || ToolResultData {
        id: call.id.clone(),
        name: call.name.clone(),
        content: "error: cannot find crate".to_owned(),
        is_error: true,
        images: Vec::new(),
    };
    let mut guard = RunawayGuard::default();
    // First identical failure: no nudge yet.
    guard.record(std::slice::from_ref(&call), &[failing()]);
    let mut results = [failing()];
    nudge_repeated_failure(&guard, &mut results);
    assert_eq!(results[0].content, "error: cannot find crate");
    // Second identical failure: nudge, guard still open.
    guard.record(std::slice::from_ref(&call), &[failing()]);
    assert_eq!(guard.streak(), 2);
    assert!(!guard.tripped());
    let mut results = [failing()];
    nudge_repeated_failure(&guard, &mut results);
    assert!(results[0].content.ends_with(REPEATED_FAILURE_NUDGE));
    // Nudges keep coming, and the guard only trips on the sixth.
    for streak in 3..RUNAWAY_FAILURE_THRESHOLD {
        guard.record(std::slice::from_ref(&call), &[failing()]);
        assert_eq!(guard.streak(), streak);
        assert!(!guard.tripped(), "streak {streak} must not trip");
        let mut results = [failing()];
        nudge_repeated_failure(&guard, &mut results);
        assert!(results[0].content.ends_with(REPEATED_FAILURE_NUDGE));
    }
    guard.record(std::slice::from_ref(&call), &[failing()]);
    assert!(guard.tripped());
    // Once tripped the turn pauses, so no nudge is appended.
    let mut results = [failing()];
    nudge_repeated_failure(&guard, &mut results);
    assert_eq!(results[0].content, "error: cannot find crate");
}

#[test]
fn words_between_two_steps_follow_the_result_and_are_reported() {
    let (events, mut reported) = tokio::sync::mpsc::unbounded_channel();
    let sink = EventSink {
        message_id: "m",
        generation_id: 7,
        tx: &events,
        local: None,
    };
    let mut request = crate::provider::GenerationRequest {
        provider_id: "openai".to_owned(),
        base_url: String::new(),
        api_key: String::new(),
        model: "m".to_owned(),
        thinking: mesa_core::ThinkingLevel::Off,
        turns: vec![crate::provider::ChatTurn::new(
            mesa_core::MessageRole::User,
            "work",
        )],
        session_id: "s".to_owned(),
        extra_headers: Vec::new(),
        attachments: Vec::new(),
        tool_set: None,
        auto_continue_limit: 0,
        quota: mesa_proto::QuotaSettings::default(),
    };
    let (say, mut words) = tokio::sync::mpsc::unbounded_channel();
    assert!(!read_words(&sink, &mut request, None));
    assert!(!read_words(&sink, &mut request, Some(&mut words)));
    for (id, text) in [("q-1", "left"), ("q-2", "no"), ("q-3", "and up")] {
        let (id, text) = (id.to_owned(), text.to_owned());
        let files = Vec::new();
        assert!(say.send(Steer::Say { id, text, files }).is_ok());
    }
    let id = "q-2".to_owned();
    assert!(say.send(Steer::Unsay { id }).is_ok());
    assert!(read_words(&sink, &mut request, Some(&mut words)));
    let said: Vec<&str> = request.turns.iter().map(|t| t.content.as_str()).collect();
    assert_eq!(said, ["work", "left", "and up"]);
    let mut read = Vec::new();
    while let Ok(event) = reported.try_recv() {
        if let GenEventKind::SteerRead(id) = event.kind {
            read.push(id);
        }
    }
    assert_eq!(read, ["q-1", "q-3"]);
}

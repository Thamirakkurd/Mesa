//! Tests for the live agent and its de-duplication cache.

use super::*;
use crate::assistant::live::traits::LiveEvent;

/// Backend that replays a scripted event list and records what was sent.
#[derive(Default)]
struct ScriptBackend {
    events: VecDeque<LiveEvent>,
    tool_results: Vec<(String, String)>,
    audio_sent: usize,
    frames_sent: Vec<Vec<u8>>,
}

impl ScriptBackend {
    fn with(events: Vec<LiveEvent>) -> Self {
        Self {
            events: events.into(),
            ..Self::default()
        }
    }
}

impl LiveBackend for ScriptBackend {
    fn name(&self) -> &'static str {
        "script"
    }
    fn max_fps(&self) -> f32 {
        1.0
    }
    fn full_duplex(&self) -> bool {
        true
    }
    fn prefers_crops(&self) -> bool {
        false
    }
    fn connect(&mut self) -> crate::assistant::planner::BoxFuture<'_, Result<(), String>> {
        Box::pin(async { Ok(()) })
    }
    fn send_audio(
        &mut self,
        _pcm_16k: Vec<u8>,
    ) -> crate::assistant::planner::BoxFuture<'_, Result<(), String>> {
        self.audio_sent += 1;
        Box::pin(async { Ok(()) })
    }
    fn send_frame(
        &mut self,
        jpeg: Vec<u8>,
        _width: u32,
        _height: u32,
    ) -> crate::assistant::planner::BoxFuture<'_, Result<(), String>> {
        self.frames_sent.push(jpeg);
        Box::pin(async { Ok(()) })
    }
    fn send_text(
        &mut self,
        _text: String,
    ) -> crate::assistant::planner::BoxFuture<'_, Result<(), String>> {
        Box::pin(async { Ok(()) })
    }
    fn send_tool_result(
        &mut self,
        call_id: String,
        output: String,
    ) -> crate::assistant::planner::BoxFuture<'_, Result<(), String>> {
        self.tool_results.push((call_id, output));
        Box::pin(async { Ok(()) })
    }
    fn take_events(&mut self) -> Vec<LiveEvent> {
        self.events.drain(..).collect()
    }
    fn close(&mut self) -> crate::assistant::planner::BoxFuture<'_, ()> {
        Box::pin(async {})
    }
}

/// Tool runner that echoes and counts.
#[derive(Default)]
struct EchoTools {
    ran: std::sync::Mutex<Vec<String>>,
}

impl LiveTools for EchoTools {
    fn run(&self, name: String, args: String) -> crate::assistant::planner::BoxFuture<'_, String> {
        self.ran.lock().unwrap().push(format!("{name}:{args}"));
        Box::pin(async move { format!("ran {name}") })
    }
}

/// Build an agent over a scripted backend, returning the action receiver.
fn agent(
    events: Vec<LiveEvent>,
) -> (
    LiveAgent<ScriptBackend, EchoTools>,
    mpsc::Receiver<AgentAction>,
    CancellationToken,
) {
    let (tx, rx) = mpsc::channel(16);
    let cancel = CancellationToken::new();
    let agent = LiveAgent::new(
        ScriptBackend::with(events),
        Arc::new(EchoTools::default()),
        tx,
        cancel.clone(),
    );
    (agent, rx, cancel)
}

#[tokio::test]
async fn a_busy_live_backend_only_gets_the_latest_screen() {
    let (agent, _actions, _) = agent(Vec::new());
    let (tx, rx) = watch::channel((Vec::new(), 0, 0));
    for id in 1..=5 {
        tx.send((vec![id], 100, 200)).unwrap();
    }
    drop(tx);
    agent.frame_pump(rx).await;
    assert_eq!(agent.backend.lock().await.frames_sent, vec![vec![5]]);
}

/// Drive the event pump once over the scripted events.
async fn drive(
    agent: &LiveAgent<ScriptBackend, EchoTools>,
    rx: &mut mpsc::Receiver<AgentAction>,
) -> Vec<AgentAction> {
    let mut out = Vec::new();
    loop {
        let events = agent.backend.lock().await.take_events();
        if events.is_empty() {
            break;
        }
        for event in events {
            if !agent.handle_event(event).await {
                while let Ok(action) = rx.try_recv() {
                    out.push(action);
                }
                return out;
            }
        }
    }
    while let Ok(action) = rx.try_recv() {
        out.push(action);
    }
    out
}

#[tokio::test]
async fn spoken_stop_is_enforced_and_cancels() {
    for phrase in ["stop", "توقف", "بوەستە"] {
        let (agent, mut rx, cancel) = agent(vec![
            LiveEvent::TranscriptIn {
                text: phrase.to_owned(),
                final_turn: true,
            },
            LiveEvent::ToolCall {
                call_id: "after-stop".to_owned(),
                name: "act".to_owned(),
                args: "{}".to_owned(),
            },
        ]);
        let actions = drive(&agent, &mut rx).await;
        assert!(cancel.is_cancelled(), "{phrase} must cancel the run");
        assert!(
            actions.contains(&AgentAction::SpokenStop),
            "{phrase}: {actions:?}"
        );
        assert!(actions.contains(&AgentAction::FlushAudio));
        assert!(
            agent.tools.ran.lock().unwrap().is_empty(),
            "no tool after stop"
        );
        assert!(agent.flags.lock().await.heard_stop);
    }
}

#[tokio::test]
async fn a_normal_utterance_is_not_a_stop() {
    let (agent, mut rx, cancel) = agent(vec![LiveEvent::TranscriptIn {
        text: "stop the music app and open notes".to_owned(),
        final_turn: true,
    }]);
    let actions = drive(&agent, &mut rx).await;
    assert!(!cancel.is_cancelled());
    assert_eq!(
        actions,
        vec![AgentAction::Transcript {
            role: "user",
            text: "stop the music app and open notes".to_owned()
        }]
    );
}

#[tokio::test]
async fn duplicate_call_ids_run_once() {
    let call = LiveEvent::ToolCall {
        call_id: "c1".to_owned(),
        name: "find".to_owned(),
        args: "{\"target\":\"Send\"}".to_owned(),
    };
    let (agent, mut rx, _cancel) = agent(vec![call.clone(), call]);
    let mut actions = drive(&agent, &mut rx).await;
    // Tool calls run on a spawned task so Stop stays non-blocking; wait briefly
    // for the single permitted call to finish and publish its result.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    while agent.backend.lock().await.tool_results.is_empty()
        && tokio::time::Instant::now() < deadline
    {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    while let Ok(action) = rx.try_recv() {
        actions.push(action);
    }
    assert_eq!(
        agent.tools.ran.lock().unwrap().len(),
        1,
        "the repeat is dropped"
    );
    assert_eq!(agent.backend.lock().await.tool_results.len(), 1);
    assert!(actions
        .iter()
        .any(|a| matches!(a, AgentAction::ToolResult { call_id, .. } if call_id == "c1")));
}

#[tokio::test]
async fn barge_in_flushes_audio() {
    let (agent, mut rx, _cancel) = agent(vec![
        LiveEvent::AudioOut {
            pcm_24k: vec![1, 2],
        },
        LiveEvent::Activity { active: true },
    ]);
    let actions = drive(&agent, &mut rx).await;
    assert_eq!(actions[0], AgentAction::Audio(vec![1, 2]));
    assert!(actions.contains(&AgentAction::FlushAudio));
}

#[tokio::test]
async fn interruption_and_tool_cancel_flush_audio() {
    for event in [
        LiveEvent::Interrupted,
        LiveEvent::ToolCancel {
            ids: vec!["c1".to_owned()],
        },
    ] {
        let (agent, mut rx, _cancel) = agent(vec![event]);
        let actions = drive(&agent, &mut rx).await;
        assert_eq!(actions, vec![AgentAction::FlushAudio]);
    }
}

#[tokio::test]
async fn errors_become_system_transcript_and_close_ends_the_session() {
    let (agent, mut rx, _cancel) = agent(vec![
        LiveEvent::Error("boom".to_owned()),
        LiveEvent::Closed,
        LiveEvent::AudioOut { pcm_24k: vec![9] },
    ]);
    let actions = drive(&agent, &mut rx).await;
    assert_eq!(
        actions[0],
        AgentAction::Transcript {
            role: "system",
            text: "boom".to_owned()
        }
    );
    assert!(
        !actions.iter().any(|a| matches!(a, AgentAction::Audio(_))),
        "nothing after close"
    );
}

#[test]
fn call_id_cache_is_bounded_and_evicts_oldest() {
    let mut cache = CallIdCache::default();
    assert!(cache.is_empty());
    assert!(cache.insert("c0"));
    assert!(!cache.insert("c0"), "duplicate");
    for index in 1..(CALL_ID_CACHE + 5) {
        assert!(cache.insert(&format!("c{index}")));
    }
    assert_eq!(cache.len(), CALL_ID_CACHE, "bounded");
    // The oldest entry was evicted, so it is accepted again.
    assert!(cache.insert("c0"));
}

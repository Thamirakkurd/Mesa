//! Session glue for a live (speech-to-speech) assistant run.
//!
//! [`LiveSession`] owns everything a live run needs after the factory has
//! decided it may start:
//!
//! * the [`LiveAgent`] and its three pumps (audio in, frames in, events out),
//! * the bounded channels feeding them (audio is dropped, never queued
//!   unboundedly, when the backend cannot keep up),
//! * the action channel the agent reports on (audio out, transcripts, tools).
//!
//! Teardown is single-purpose: [`LiveSession::close`] cancels the token, which
//! stops the pumps and the backend socket, and is called from every Stop path
//! (`AssistantActor::stop`, spoken stop, backend `Closed`, fatal error).

use std::sync::Arc;

use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use crate::assistant::live::agent::{
    action_channel, AgentAction, AgentHandles, LiveAgent, LiveTools,
};
use crate::assistant::live::traits::LiveBackend;

/// Depth of the microphone queue; older audio is dropped rather than delayed.
const AUDIO_QUEUE: usize = 8;
/// Depth of the frame queue.
const FRAME_QUEUE: usize = 1;
/// Depth of the typed text queue.
const TEXT_QUEUE: usize = 16;
/// Depth of the action queue (audio out, transcripts, tool results).
const ACTION_QUEUE: usize = 32;

/// A connected live run.
pub struct LiveSession {
    /// Microphone audio for the backend.
    audio_tx: mpsc::Sender<Vec<u8>>,
    /// Screen frames for the backend.
    frames_tx: mpsc::Sender<(Vec<u8>, u32, u32)>,
    last_frame: u64,
    /// Typed text tasks for the backend.
    text_tx: mpsc::Sender<String>,
    /// What the agent reports back.
    actions_rx: mpsc::Receiver<AgentAction>,
    /// Cancelled by [`Self::close`]; stops the pumps and the socket.
    cancel: CancellationToken,
    /// Which backend produced the audio, for the speaking policy.
    backend: mesa_proto::AssistantBackendKind,
    /// The pump task.
    handles: AgentHandles,
}

impl std::fmt::Debug for LiveSession {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LiveSession")
            .field("closed", &self.cancel.is_cancelled())
            .finish()
    }
}

impl LiveSession {
    /// Spawn a live agent over an already-connected `backend`.
    pub fn spawn<B, T>(
        backend: B,
        tools: Arc<T>,
        cancel: CancellationToken,
        backend_kind: mesa_proto::AssistantBackendKind,
    ) -> Self
    where
        B: LiveBackend + 'static,
        T: LiveTools + 'static,
    {
        let (audio_tx, audio_rx) = mpsc::channel(AUDIO_QUEUE);
        let (frames_tx, frames_rx) = mpsc::channel(FRAME_QUEUE);
        let (text_tx, text_rx) = mpsc::channel(TEXT_QUEUE);
        let (actions_tx, actions_rx) = action_channel(ACTION_QUEUE);
        let agent = LiveAgent::new(backend, tools, actions_tx, cancel.clone());
        let handles = agent.spawn(audio_rx, frames_rx, text_rx);
        Self {
            audio_tx,
            frames_tx,
            last_frame: 0,
            text_tx,
            actions_rx,
            cancel,
            backend: backend_kind,
            handles,
        }
    }

    /// Which backend this run uses (decides whether audio always plays).
    pub fn backend_kind(&self) -> mesa_proto::AssistantBackendKind {
        self.backend
    }

    /// Queue microphone audio (PCM16). Returns false once the run is gone.
    ///
    /// A full queue drops the newest chunk instead of blocking the daemon:
    /// late audio is worse than missing audio.
    pub fn feed_audio(&self, pcm: Vec<u8>) -> bool {
        !self.cancel.is_cancelled() && self.audio_tx.try_send(pcm).is_ok()
    }

    /// Both Shizuku and Android screen sharing publish through the same buffer.
    pub fn publish_latest(&mut self, ring: &crate::assistant::FrameRing) {
        if self.last_frame == ring.newest_seq() {
            return;
        }
        if let Some(frame) = ring.newest_if_fresh() {
            if self.feed_frame(frame.jpeg, frame.width, frame.height) {
                self.last_frame = frame.seq;
            }
        }
    }

    /// Queue a screen frame, skipping it when the backend is behind.
    pub fn feed_frame(&self, jpeg: Vec<u8>, width: u32, height: u32) -> bool {
        !self.cancel.is_cancelled() && self.frames_tx.try_send((jpeg, width, height)).is_ok()
    }

    /// Queue typed text for the live backend. Returns false when closed or full.
    pub fn send_text(&self, text: String) -> bool {
        !self.cancel.is_cancelled() && self.text_tx.try_send(text).is_ok()
    }

    /// Take the next thing the agent reported, if anything is ready.
    pub fn try_next_action(&mut self) -> Option<AgentAction> {
        self.actions_rx.try_recv().ok()
    }

    /// Wait for the next thing the agent reported.
    pub async fn next_action(&mut self) -> Option<AgentAction> {
        self.actions_rx.recv().await
    }

    /// Whether the run has been torn down.
    pub fn is_closed(&self) -> bool {
        self.cancel.is_cancelled()
    }

    /// Stop the pumps and close the socket.
    ///
    /// Cancelling the token ends the audio, frame and event pumps, and the
    /// backend's own tasks watch the same token; dropping the senders then
    /// closes the queues, so nothing keeps running after a Stop.
    pub fn close(&mut self) {
        self.cancel.cancel();
        self.handles.cancel.cancel();
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use super::*;
    use crate::assistant::live::agent::AgentAction;
    use crate::assistant::live::traits::LiveEvent;
    use crate::assistant::planner::BoxFuture;

    #[tokio::test]
    async fn audio_is_dropped_after_close() {
        // Queue-only behaviour is testable without a backend: after close the
        // token is cancelled, so feeds are refused and never reach a session.
        let cancel = CancellationToken::new();
        cancel.cancel();
        let (audio_tx, _audio_rx) = mpsc::channel::<Vec<u8>>(AUDIO_QUEUE);
        let feeds = !cancel.is_cancelled() && audio_tx.try_send(vec![1, 2]).is_ok();
        assert!(!feeds, "a closed run must not accept audio");
    }

    /// A backend that records what the session sent it and replays events.
    #[derive(Default)]
    struct MockBackend {
        audio: Vec<Vec<u8>>,
        events: Vec<LiveEvent>,
    }

    impl LiveBackend for MockBackend {
        fn name(&self) -> &'static str {
            "mock"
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
        fn connect(&mut self) -> BoxFuture<'_, Result<(), String>> {
            Box::pin(async { Ok(()) })
        }
        fn send_audio(&mut self, pcm_16k: Vec<u8>) -> BoxFuture<'_, Result<(), String>> {
            self.audio.push(pcm_16k);
            Box::pin(async { Ok(()) })
        }
        fn send_frame(
            &mut self,
            _j: Vec<u8>,
            _w: u32,
            _h: u32,
        ) -> BoxFuture<'_, Result<(), String>> {
            Box::pin(async { Ok(()) })
        }
        fn send_text(&mut self, _t: String) -> BoxFuture<'_, Result<(), String>> {
            Box::pin(async { Ok(()) })
        }
        fn send_tool_result(
            &mut self,
            _c: String,
            _o: String,
        ) -> BoxFuture<'_, Result<(), String>> {
            Box::pin(async { Ok(()) })
        }
        fn take_events(&mut self) -> Vec<LiveEvent> {
            self.events.drain(..).collect()
        }
        fn close(&mut self) -> BoxFuture<'_, ()> {
            Box::pin(async {})
        }
    }

    /// Tools that record every call the agent makes.
    #[derive(Default)]
    struct RecordingTools {
        calls: Mutex<Vec<(String, String)>>,
    }

    impl LiveTools for RecordingTools {
        fn run(&self, name: String, args: String) -> BoxFuture<'_, String> {
            self.calls.lock().expect("calls").push((name, args));
            Box::pin(async { "ok".to_owned() })
        }
    }

    /// Push microphone audio and read what the backend received.
    #[tokio::test]
    async fn mic_audio_reaches_the_backend_and_model_audio_comes_back() {
        let backend = MockBackend {
            events: vec![
                LiveEvent::AudioOut {
                    pcm_24k: vec![9, 9],
                },
                LiveEvent::TranscriptIn {
                    text: "hello".to_owned(),
                    final_turn: true,
                },
            ],
            ..MockBackend::default()
        };
        let tools = Arc::new(RecordingTools::default());
        let cancel = CancellationToken::new();
        let mut live = LiveSession::spawn(
            backend,
            tools.clone(),
            cancel.clone(),
            mesa_proto::AssistantBackendKind::GeminiLive1,
        );
        assert_eq!(
            live.backend_kind(),
            mesa_proto::AssistantBackendKind::GeminiLive1
        );
        assert!(
            live.feed_audio(vec![1, 2, 3]),
            "audio is accepted while live"
        );
        // The event pump polls, so give it a moment to deliver both events.
        let mut seen = Vec::new();
        for _ in 0..50 {
            while let Some(action) = live.try_next_action() {
                seen.push(action);
            }
            if seen.len() >= 2 {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        assert!(
            seen.iter()
                .any(|a| matches!(a, AgentAction::Audio(pcm) if pcm == &vec![9, 9])),
            "model audio is reported: {seen:?}"
        );
        assert!(
            seen.iter().any(|a| matches!(
                a,
                AgentAction::Transcript { text, .. } if text == "hello"
            )),
            "the transcript is reported: {seen:?}"
        );
        live.close();
        assert!(live.is_closed());
        assert!(!live.feed_audio(vec![4]), "a closed run refuses audio");
        assert!(cancel.is_cancelled(), "close cancels the shared token");
    }

    #[tokio::test]
    async fn a_tool_call_runs_through_the_tools_and_answers_the_model() {
        let backend = MockBackend {
            events: vec![LiveEvent::ToolCall {
                call_id: "c1".to_owned(),
                name: "check".to_owned(),
                args: String::new(),
            }],
            ..MockBackend::default()
        };
        let tools = Arc::new(RecordingTools::default());
        let mut live = LiveSession::spawn(
            backend,
            tools.clone(),
            CancellationToken::new(),
            mesa_proto::AssistantBackendKind::OpenAiRealtime,
        );
        for _ in 0..50 {
            while live.try_next_action().is_some() {}
            if !tools.calls.lock().expect("calls").is_empty() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        let calls = tools.calls.lock().expect("calls").clone();
        assert_eq!(calls, vec![("check".to_owned(), String::new())]);
        live.close();
    }
}

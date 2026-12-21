//! The live agent: three pumps moving audio, frames and events between the
//! device, the backend and the tool runner.
//!
//! Everything that is CPU-heavy (image decode, resize, diff, crop) is pushed to
//! `spawn_blocking`, and every decision uses one monotonic clock.

use std::collections::VecDeque;
use std::sync::Arc;
use std::time::{Duration, Instant};

use mesa_core::assistant::safety::is_spoken_stop;
use tokio::sync::{mpsc, watch, Mutex};
use tokio_util::sync::CancellationToken;

use super::traits::{LiveBackend, LiveEvent};

/// How many tool call ids are remembered for de-duplication.
pub const CALL_ID_CACHE: usize = 64;
/// Rate used by the frame pump when deciding whether a frame is new.
pub const FRAME_POLL: Duration = Duration::from_millis(200);

/// A tool the agent can run.
pub trait LiveTools: Send + Sync {
    /// Run one tool call; the returned text goes back to the model.
    fn run(&self, name: String, args: String) -> super::super::planner::BoxFuture<'_, String>;
}

/// What the agent asks the outside world to do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AgentAction {
    /// Play this audio now (24 kHz PCM16).
    Audio(Vec<u8>),
    /// Drop queued audio (barge-in, stop, spoken stop).
    FlushAudio,
    /// Show this text.
    Transcript { role: &'static str, text: String },
    /// A tool finished.
    ToolResult { call_id: String, output: String },
    /// The user said stop.
    SpokenStop,
}

/// Bounded, de-duplicating memory of tool call ids.
#[derive(Debug, Default)]
pub struct CallIdCache {
    order: VecDeque<String>,
    seen: std::collections::HashSet<String>,
}

impl CallIdCache {
    /// Record `id`; returns false when it was already known (a duplicate).
    pub fn insert(&mut self, id: &str) -> bool {
        if self.seen.contains(id) {
            return false;
        }
        if self.order.len() >= CALL_ID_CACHE {
            if let Some(old) = self.order.pop_front() {
                self.seen.remove(&old);
            }
        }
        self.order.push_back(id.to_owned());
        self.seen.insert(id.to_owned());
        true
    }

    pub fn len(&self) -> usize {
        self.order.len()
    }

    pub fn is_empty(&self) -> bool {
        self.order.is_empty()
    }
}

/// Shared flags the pumps read.
#[derive(Debug, Default)]
pub struct AgentFlags {
    /// The user asked to stop; no further tools run.
    pub heard_stop: bool,
    /// A denial latches off further acting tools.
    pub denials: u64,
}

/// One live session's pumps.
pub struct LiveAgent<B: LiveBackend, T: LiveTools> {
    backend: Arc<Mutex<B>>,
    tools: Arc<T>,
    actions: mpsc::Sender<AgentAction>,
    cancel: CancellationToken,
    flags: Arc<Mutex<AgentFlags>>,
    calls: Arc<Mutex<CallIdCache>>,
}

/// Everything a caller needs to observe a running agent.
///
/// The action receiver is created by [`action_channel`] and kept by the caller,
/// so actions are readable while the pumps run.
pub struct AgentHandles {
    pub cancel: CancellationToken,
    pub join: tokio::task::JoinHandle<()>,
}

/// Create the action channel: the sender goes to the agent, the receiver to
/// whoever handles the actions (UI, audio shim, tool runner).
pub fn action_channel(cap: usize) -> (mpsc::Sender<AgentAction>, mpsc::Receiver<AgentAction>) {
    mpsc::channel(cap)
}

impl<B: LiveBackend + 'static, T: LiveTools + 'static> LiveAgent<B, T> {
    pub fn new(
        backend: B,
        tools: Arc<T>,
        actions: mpsc::Sender<AgentAction>,
        cancel: CancellationToken,
    ) -> Self {
        Self {
            backend: Arc::new(Mutex::new(backend)),
            tools,
            actions,
            cancel,
            flags: Arc::new(Mutex::new(AgentFlags::default())),
            calls: Arc::new(Mutex::new(CallIdCache::default())),
        }
    }

    /// Run the four pumps (audio, frames, text, events) until cancelled or closed.
    pub fn spawn(
        self,
        audio: mpsc::Receiver<Vec<u8>>,
        frames: watch::Receiver<(Vec<u8>, u32, u32)>,
        text: mpsc::Receiver<String>,
    ) -> AgentHandles {
        let cancel = self.cancel.clone();
        let actions = self.actions.clone();
        let handles_cancel = cancel.clone();
        let join = tokio::spawn(async move {
            let audio_pump = self.audio_pump(audio);
            let frame_pump = self.frame_pump(frames);
            let text_pump = self.text_pump(text);
            let event_pump = self.event_pump();
            tokio::select! {
                () = audio_pump => {}
                () = frame_pump => {}
                () = text_pump => {}
                () = event_pump => {}
                () = cancel.cancelled() => {}
            }
            let _ = actions.send(AgentAction::FlushAudio).await;
        });
        AgentHandles {
            cancel: handles_cancel,
            join,
        }
    }

    /// Feed microphone audio (including silence needed for backend VAD endpointing).
    async fn audio_pump(&self, mut audio: mpsc::Receiver<Vec<u8>>) {
        while let Some(pcm) = audio.recv().await {
            if self.cancel.is_cancelled() {
                return;
            }
            if pcm.is_empty() {
                continue;
            }
            let mut backend = self.backend.lock().await;
            if let Err(err) = backend.send_audio(pcm).await {
                let _ = self
                    .actions
                    .send(AgentAction::Transcript {
                        role: "system",
                        text: format!("Live audio error: {err}"),
                    })
                    .await;
                return;
            }
        }
    }

    /// Forward typed tasks straight to the live backend.
    async fn text_pump(&self, mut text: mpsc::Receiver<String>) {
        while let Some(msg) = text.recv().await {
            if self.cancel.is_cancelled() {
                return;
            }
            let trimmed = msg.trim();
            if trimmed.is_empty() {
                continue;
            }
            let mut backend = self.backend.lock().await;
            if let Err(err) = backend.send_text(trimmed.to_owned()).await {
                let _ = self
                    .actions
                    .send(AgentAction::Transcript {
                        role: "system",
                        text: format!("Live text error: {err}"),
                    })
                    .await;
                return;
            }
        }
    }

    /// Feed screen frames, respecting the backend's FPS budget.
    async fn frame_pump(&self, mut frames: watch::Receiver<(Vec<u8>, u32, u32)>) {
        let mut last = Instant::now() - Duration::from_secs(10);
        while frames.changed().await.is_ok() {
            let fps = self.backend.lock().await.max_fps();
            let min_gap = Duration::from_secs_f32(1.0 / fps.max(0.1));
            if let Some(delay) = min_gap.checked_sub(last.elapsed()) {
                tokio::time::sleep(delay).await;
            }
            let mut backend = self.backend.lock().await;
            if self.cancel.is_cancelled() {
                return;
            }
            // Sample after throttling and acquiring the socket. No queue of
            // obsolete screens and no watch borrow across network I/O.
            let (jpeg, width, height) = frames.borrow_and_update().clone();
            last = Instant::now();
            if backend.send_frame(jpeg, width, height).await.is_err() {
                return;
            }
        }
    }

    /// Handle backend events: transcripts, audio, tools, barge-in.
    async fn event_pump(&self) {
        loop {
            if self.cancel.is_cancelled() {
                return;
            }
            let events = self.backend.lock().await.take_events();
            for event in events {
                if !self.handle_event(event).await {
                    return;
                }
            }
            tokio::time::sleep(FRAME_POLL).await;
        }
    }

    /// Apply one event. Returns false when the session is over.
    async fn handle_event(&self, event: LiveEvent) -> bool {
        match event {
            LiveEvent::AudioOut { pcm_24k } => {
                let _ = self.actions.send(AgentAction::Audio(pcm_24k)).await;
            }
            LiveEvent::TranscriptOut { text } => {
                let _ = self
                    .actions
                    .send(AgentAction::Transcript {
                        role: "assistant",
                        text,
                    })
                    .await;
            }
            LiveEvent::TranscriptIn { text, .. } => {
                // Spoken stop is enforced in code on EVERY backend.
                if is_spoken_stop(&text) {
                    self.flags.lock().await.heard_stop = true;
                    self.cancel.cancel();
                    let _ = self.actions.send(AgentAction::FlushAudio).await;
                    let _ = self.actions.send(AgentAction::SpokenStop).await;
                    return false;
                }
                let _ = self
                    .actions
                    .send(AgentAction::Transcript { role: "user", text })
                    .await;
            }
            LiveEvent::ToolCall {
                call_id,
                name,
                args,
            } => {
                if !self.calls.lock().await.insert(&call_id) {
                    return true;
                }
                if self.flags.lock().await.heard_stop || self.cancel.is_cancelled() {
                    return true;
                }
                // Run tool execution on its own task so Stop, SpokenStop,
                // Interrupted and Close stay responsive during long actions.
                let tools = Arc::clone(&self.tools);
                let backend = Arc::clone(&self.backend);
                let actions = self.actions.clone();
                let cancel = self.cancel.clone();
                let flags = Arc::clone(&self.flags);
                tokio::spawn(async move {
                    let output = tokio::select! {
                        biased;
                        () = cancel.cancelled() => return,
                        out = tools.run(name, args) => out,
                    };
                    if cancel.is_cancelled() || flags.lock().await.heard_stop {
                        return;
                    }
                    let mut guard = backend.lock().await;
                    let _ = guard
                        .send_tool_result(call_id.clone(), output.clone())
                        .await;
                    drop(guard);
                    let _ = actions
                        .send(AgentAction::ToolResult { call_id, output })
                        .await;
                });
            }
            LiveEvent::ToolCancel { .. } | LiveEvent::Interrupted => {
                let _ = self.actions.send(AgentAction::FlushAudio).await;
            }
            LiveEvent::Activity { active: true } => {
                let _ = self.actions.send(AgentAction::FlushAudio).await;
            }
            LiveEvent::Error(err) => {
                let _ = self
                    .actions
                    .send(AgentAction::Transcript {
                        role: "system",
                        text: err,
                    })
                    .await;
            }
            LiveEvent::Closed => return false,
            LiveEvent::Activity { active: false } | LiveEvent::TurnComplete => {}
        }
        true
    }
}

#[cfg(test)]
mod tests;

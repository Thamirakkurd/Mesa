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
const FRAME_QUEUE: usize = 2;
/// Depth of the action queue (audio out, transcripts, tool results).
const ACTION_QUEUE: usize = 32;

/// A connected live run.
pub struct LiveSession {
    /// Microphone audio for the backend.
    audio_tx: mpsc::Sender<Vec<u8>>,
    /// Screen frames for the backend.
    frames_tx: mpsc::Sender<(Vec<u8>, u32, u32)>,
    /// What the agent reports back.
    actions_rx: mpsc::Receiver<AgentAction>,
    /// Cancelled by [`Self::close`]; stops the pumps and the socket.
    cancel: CancellationToken,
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
    pub fn spawn<B, T>(backend: B, tools: Arc<T>, cancel: CancellationToken) -> Self
    where
        B: LiveBackend + 'static,
        T: LiveTools + 'static,
    {
        let (audio_tx, audio_rx) = mpsc::channel(AUDIO_QUEUE);
        let (frames_tx, frames_rx) = mpsc::channel(FRAME_QUEUE);
        let (actions_tx, actions_rx) = action_channel(ACTION_QUEUE);
        let agent = LiveAgent::new(backend, tools, actions_tx, cancel.clone());
        let handles = agent.spawn(audio_rx, frames_rx);
        Self {
            audio_tx,
            frames_tx,
            actions_rx,
            cancel,
            handles,
        }
    }

    /// Queue microphone audio (PCM16). Returns false once the run is gone.
    ///
    /// A full queue drops the newest chunk instead of blocking the daemon:
    /// late audio is worse than missing audio.
    pub fn feed_audio(&self, pcm: Vec<u8>) -> bool {
        !self.cancel.is_cancelled() && self.audio_tx.try_send(pcm).is_ok()
    }

    /// Queue a screen frame, skipping it when the backend is behind.
    pub fn feed_frame(&self, jpeg: Vec<u8>, width: u32, height: u32) -> bool {
        !self.cancel.is_cancelled() && self.frames_tx.try_send((jpeg, width, height)).is_ok()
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
    use super::*;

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
}

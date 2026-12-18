//! Message handlers for the session actor.

use mesa_core::{now_ms, RunStatus, Transition};
use mesa_proto::{
    decode_client_frame, ChatDeltaBatch, ClientBody, DaemonBody, PtyChunk, StateSnapshot,
};
#[cfg(test)]
use std::sync::atomic::Ordering;

use tokio::sync::oneshot;
use tokio::time::Instant;

use super::Session;
use crate::chat::ChatFlood;
use crate::config::PTY_PRODUCE_BUDGET;
use crate::stats::StatsTail;
use crate::writer::WriterCmd;

impl Session {
    /// Decode, epoch-fence and dispatch one inbound client frame.
    pub async fn on_inbound(&mut self, bytes: Vec<u8>) {
        let frame = match decode_client_frame(&bytes) {
            Ok(frame) => frame,
            Err(err) => {
                self.shared.stats.note_dropped_inbound();
                log::debug!("dropping malformed client frame: {err}");
                return;
            }
        };
        if frame.client_epoch != self.shared.current_epoch() {
            self.shared.stats.note_dropped_stale();
            return;
        }
        match frame.body {
            ClientBody::AckCredits(ack) => {
                self.pty.on_ack(ack.bytes);
                self.drain_pty().await;
            }
            ClientBody::StartChatFlood {
                tokens_per_sec,
                max_tokens,
            } => self.start_chat(tokens_per_sec, max_tokens),
            ClientBody::StartPtyFlood { stream_id } => {
                if self.shell.is_some() {
                    log::info!("ignoring synthetic PTY flood while a real shell is live");
                    return;
                }
                self.pty.stream_id = stream_id;
                self.pty.running = true;
            }
            ClientBody::StopFlood => self.stop_flood(),
            ClientBody::TriggerSyntheticCrash => self.request_crash(),
            ClientBody::RequestSnapshot => self.send_snapshot().await,
            ClientBody::SpawnShell {
                stream_id,
                cols,
                rows,
                no_seccomp,
            } => self.spawn_shell(stream_id, cols, rows, no_seccomp).await,
            ClientBody::PtyInput { stream_id, data } => self.on_pty_input(stream_id, data),
            ClientBody::PtyResize {
                stream_id,
                cols,
                rows,
            } => self.on_pty_resize(stream_id, cols, rows),
            ClientBody::KillShell { .. } => self.on_kill_shell().await,
            ClientBody::HostAction(action) => self.on_host_action(action),
            other => self.on_app_command(other).await,
        }
    }

    fn start_chat(&mut self, tokens_per_sec: u32, max_tokens: u32) {
        if let Some(active) = self.chat.take() {
            // A second start must close the previous run before opening a new
            // one, otherwise two runs stay `Running` in the snapshot.
            self.finish_chat(active.run_id);
        }
        let run_id = self.next_run_id();
        let _ = self.writer_tx.send(WriterCmd::Commit(Transition {
            run_id,
            to: RunStatus::Running,
            at_ms: now_ms(),
        }));
        self.chat = Some(ChatFlood::new(run_id, tokens_per_sec, max_tokens));
    }

    /// Date-based ids stay increasing even for two starts in one millisecond.
    fn next_run_id(&mut self) -> u64 {
        self.last_run_id = self.last_run_id.max(now_ms()) + 1;
        self.last_run_id
    }

    fn finish_chat(&self, run_id: u64) {
        let _ = self.writer_tx.send(WriterCmd::Commit(Transition {
            run_id,
            to: RunStatus::Completed,
            at_ms: now_ms(),
        }));
    }

    fn stop_flood(&mut self) {
        if let Some(chat) = self.chat.take() {
            self.finish_chat(chat.run_id);
        }
        self.pty.running = false;
    }

    fn request_crash(&self) {
        self.shared.stats.note_crash_request();
        let _ = self.writer_tx.send(WriterCmd::Flush);
        if let Err(err) = self.shared.transport.request_renderer_crash() {
            log::error!("renderer crash request failed: {err}");
        }
    }

    /// Emit one coalesced token batch and finish the run when it is complete.
    pub async fn on_chat_tick(&mut self) {
        #[cfg(test)]
        self.probe.chat_ticks.fetch_add(1, Ordering::SeqCst);
        if self.shared.pilot().is_stoppable() != self.pilot.active {
            self.sync_pilot_status().await;
        }
        let elapsed = self.chat_at.elapsed();
        self.chat_at = Instant::now();
        let Some(chat) = self.chat.as_mut() else {
            return;
        };
        let Some(batch) = chat.next_batch(elapsed) else {
            return;
        };
        let run_id = chat.run_id;
        let done = chat.is_done();
        self.shared
            .stats
            .add_chat_tokens(u64::from(batch.token_count));
        let _ = self.writer_tx.send(WriterCmd::Delta {
            run_id,
            text: batch.text.clone(),
        });
        self.emit(DaemonBody::ChatDeltaBatch(ChatDeltaBatch {
            run_id,
            first_token: batch.first_token,
            token_count: batch.token_count,
            text: batch.text,
            sent_at_ms: now_ms(),
        }))
        .await;
        if done {
            self.finish_chat(run_id);
            self.chat = None;
        }
    }

    /// Produce synthetic ANSI bytes, then drain whatever credits allow.
    pub async fn on_pty_tick(&mut self) {
        #[cfg(test)]
        self.probe.pty_ticks.fetch_add(1, Ordering::SeqCst);
        if self.pty.running {
            self.pty.produce(PTY_PRODUCE_BUDGET);
        }
        self.drain_pty().await;
    }

    pub(super) async fn drain_pty(&mut self) {
        let outcome = self.pty.drain(4);
        if outcome.newly_paused {
            self.shared.stats.note_pty_pause();
        }
        for chunk in outcome.chunks {
            self.shared.note_pty_output(&chunk);
            self.shared.stats.add_pty_bytes(chunk.len() as u64);
            self.emit(DaemonBody::PtyChunk(PtyChunk {
                stream_id: self.pty.stream_id,
                data: chunk,
            }))
            .await;
        }
    }

    /// Replay authoritative state and the bounded PTY tail on attach.
    pub async fn on_reattach(&mut self, epoch: u64) {
        log::debug!("replaying daemon state for epoch {epoch}");
        // A fresh WebView must also re-sync the host's system bar icons.
        self.push_host_theme();
        self.send_snapshot().await;
        self.send_app_snapshot().await;
        self.emit_pilot_live().await;
        self.emit_assistant().await;
        self.run_cold_probes().await;
        let tail = self.pty.reattach();
        if !tail.is_empty() {
            self.emit(DaemonBody::PtyChunk(PtyChunk {
                stream_id: self.pty.stream_id,
                data: tail,
            }))
            .await;
        }
        self.emit_health().await;
    }

    /// Publish one telemetry frame with current rates and queue depths.
    pub async fn on_stats_tick(&mut self, elapsed_secs: f64) {
        // MCP tool calls run outside the actor, so diff their live flag here.
        self.sync_pilot_status().await;
        // Idle-stop an unused local `llama-server` on the existing tick.
        self.on_local_llm_tick().await;
        let tail = StatsTail {
            pty_queue_depth: self.pty.ring.unsent() as u32,
            pty_in_flight: self.pty.credits.in_flight(),
            pty_window: self.pty.credits.window(),
            outbound_queue_depth: (self.outbound_tx.max_capacity() - self.outbound_tx.capacity())
                as u32,
        };
        let tick = self.rate.tick(&self.shared.stats, elapsed_secs, tail);
        self.emit(DaemonBody::StatsTick(tick)).await;
    }

    async fn send_snapshot(&self) {
        let (reply, receiver) = oneshot::channel();
        if self.writer_tx.send(WriterCmd::Snapshot(reply)).is_err() {
            log::error!("writer is unavailable for a snapshot request");
            self.emit(empty_snapshot()).await;
            return;
        }
        let snapshot = match receiver.await {
            Ok(Ok(snapshot)) => snapshot,
            Ok(Err(err)) => {
                log::error!("snapshot load failed: {err}");
                StateSnapshot { runs: Vec::new() }
            }
            Err(_) => StateSnapshot { runs: Vec::new() },
        };
        self.emit(DaemonBody::StateSnapshot(snapshot)).await;
    }

    pub(super) async fn emit(&self, body: DaemonBody) {
        match self.shared.stamp(body) {
            Ok(bytes) => {
                if self.outbound_tx.send(bytes).await.is_err() {
                    self.shared.stats.note_dropped_outbound();
                }
            }
            Err(err) => log::error!("failed to stamp daemon frame: {err}"),
        }
    }
}

fn empty_snapshot() -> DaemonBody {
    DaemonBody::StateSnapshot(StateSnapshot { runs: Vec::new() })
}

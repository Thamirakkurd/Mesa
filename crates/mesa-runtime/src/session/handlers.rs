//! Message handlers for the session actor.

use mesa_proto::{decode_client_frame, ClientBody, DaemonBody, PtyChunk};

use super::Session;

impl Session {
    /// Decode, epoch-fence and dispatch one inbound client frame.
    pub async fn on_inbound(&mut self, bytes: Vec<u8>) {
        let frame = match decode_client_frame(&bytes) {
            Ok(frame) => frame,
            Err(err) => {
                log::debug!("dropping malformed client frame: {err}");
                return;
            }
        };
        if frame.client_epoch != self.shared.current_epoch() {
            return;
        }
        match frame.body {
            ClientBody::AckCredits(ack) => {
                self.pty.credits.on_ack(ack.bytes);
                self.drain_pty().await;
            }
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
            other => self.on_app_command(other).await,
        }
    }

    /// What is looked at as often as streamed text is sent.
    pub(super) async fn on_chat_tick(&mut self) {
        if self.shared.pilot().is_stoppable() != self.pilot.active {
            self.sync_pilot_status().await;
        }
        self.flush_generations().await;
        self.on_assistant_tick().await;
    }

    pub(super) async fn drain_pty(&mut self) {
        for chunk in self.pty.drain(4) {
            self.shared.note_pty_output(&chunk);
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
        self.send_app_snapshot().await;
        self.replay_assistant_state().await;
        // The page may have missed something. A new one closes Draft UI by itself.
        if let Some(draft) = &self.draft {
            let live = draft.live.clone();
            self.emit(DaemonBody::Live(live)).await;
            self.look_at_test_app().await;
        }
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

    /// The small jobs of each second.
    pub(super) async fn on_chores_tick(&mut self) {
        // MCP tool calls run outside the actor, so diff their live flag here.
        self.sync_pilot_status().await;
        // Idle-stop an unused local `llama-server`.
        self.on_local_llm_tick().await;
        self.clean_after_installs();
    }

    pub(super) async fn emit(&self, body: DaemonBody) {
        match self.shared.stamp(body) {
            // Closed only while the daemon ends.
            Ok(bytes) => {
                let _ = self.outbound_tx.send(bytes).await;
            }
            Err(err) => log::error!("failed to stamp daemon frame: {err}"),
        }
    }
}

//! Visible per-session send queue and mid-turn steering.
//!
//! Queued turns live only in daemon memory: they are short-lived composer
//! state, not conversation history. Attachments are staged on disk and removed
//! when the turn they belong to is dispatched or cancelled.

use mesa_proto::{ClientBody, DaemonBody, ThinkingLevel};

use super::{QueuedTurn, Session};

const STEER_PREFIX: &str = "Steering instruction (interrupting previous turn): ";

impl Session {
    /// Dispatch all queue and steer control bodies.
    pub(super) async fn on_queue_command(&mut self, body: ClientBody) {
        match body {
            ClientBody::SendTurn {
                session_id,
                text,
                provider_id,
                model_id,
                thinking_level,
                attachment_ids,
            } => {
                self.attachments_for(&attachment_ids).await;
                self.on_send_user_message(session_id, text, provider_id, model_id, thinking_level)
                    .await;
            }
            ClientBody::QueueUserMessage {
                session_id,
                text,
                provider_id,
                model_id,
                thinking_level,
                attachment_ids,
            } => {
                self.attachments_for(&attachment_ids).await;
                self.on_send_user_message(session_id, text, provider_id, model_id, thinking_level)
                    .await;
            }
            ClientBody::EditQueuedMessage {
                session_id,
                queue_id,
                text,
            } => {
                if let Some(rows) = self.queued.get_mut(&session_id) {
                    if let Some(row) = rows.iter_mut().find(|row| row.id == queue_id) {
                        row.text = text;
                    }
                }
                self.emit_queue(&session_id).await;
            }
            ClientBody::ReorderQueuedMessage {
                session_id,
                queue_id,
                up,
            } => self.reorder(&session_id, &queue_id, up).await,
            ClientBody::CancelQueuedMessage {
                session_id,
                queue_id,
            } => self.cancel_queued(&session_id, &queue_id).await,
            ClientBody::SteerGeneration {
                session_id,
                text,
                queue_id,
                provider_id,
                model_id,
                thinking_level,
                attachment_ids,
            } => {
                let attachments = self.take_attachments(&attachment_ids);
                // Chips move onto the sent turn now; never leave them staged.
                self.emit_attachments().await;
                let id = self.new_queue_id();
                let turn = QueuedTurn {
                    id,
                    session_id,
                    text,
                    provider_id,
                    model_id,
                    thinking_level,
                    attachments,
                };
                self.steer(turn, queue_id).await;
            }
            _ => {}
        }
    }

    /// Move the composer's claimed chips into the next turn's attachment set.
    ///
    /// The chip strip is cleared the moment the turn is submitted (the sent
    /// user bubble keeps the names), so a chip can never be resent twice.
    async fn attachments_for(&mut self, ids: &[String]) {
        self.pending_turn_attachments = self.take_attachments(ids);
        self.emit_attachments().await;
    }

    /// Allocate a short, monotonically increasing queue id.
    pub(super) fn new_queue_id(&mut self) -> String {
        self.next_queue_id = self.next_queue_id.wrapping_add(1);
        format!("q-{}", self.next_queue_id)
    }

    /// Enqueue the current pending turn when its session is busy.
    pub(super) async fn enqueue_current(
        &mut self,
        session_id: String,
        text: String,
        provider_id: String,
        model_id: String,
        thinking_level: ThinkingLevel,
    ) {
        let id = self.new_queue_id();
        let attachments = std::mem::take(&mut self.pending_turn_attachments);
        self.enqueue(QueuedTurn {
            id,
            session_id,
            text,
            provider_id,
            model_id,
            thinking_level,
            attachments,
        })
        .await;
    }

    /// Add one turn to the visible queue and publish it.
    async fn enqueue(&mut self, turn: QueuedTurn) {
        let session_id = turn.session_id.clone();
        self.queued
            .entry(session_id.clone())
            .or_default()
            .push(turn);
        self.emit_queue(&session_id).await;
    }

    /// Remove staged chips whose ids were claimed by a queued turn.
    fn take_attachments(&mut self, ids: &[String]) -> Vec<crate::attachments::StagedAttachment> {
        let mut taken = Vec::new();
        self.attachments.retain(|row| {
            if ids.contains(&row.id) {
                taken.push(row.clone());
                false
            } else {
                true
            }
        });
        taken
    }

    /// Swap one queued turn with its neighbour and publish the new order.
    async fn reorder(&mut self, session_id: &str, queue_id: &str, up: bool) {
        if let Some(rows) = self.queued.get_mut(session_id) {
            if let Some(index) = rows.iter().position(|row| row.id == queue_id) {
                let target = if up {
                    index.saturating_sub(1)
                } else {
                    (index + 1).min(rows.len().saturating_sub(1))
                };
                if index != target {
                    rows.swap(index, target);
                }
            }
        }
        self.emit_queue(session_id).await;
    }

    /// Cancel one queued turn, returning its attachments to the chip strip.
    async fn cancel_queued(&mut self, session_id: &str, queue_id: &str) {
        if let Some(rows) = self.queued.get_mut(session_id) {
            if let Some(index) = rows.iter().position(|row| row.id == queue_id) {
                let removed = rows.remove(index);
                self.attachments.extend(removed.attachments);
            }
        }
        self.emit_queue(session_id).await;
        self.emit_attachments().await;
    }

    /// Interrupt only this session's active turn, then queue the steer for
    /// dispatch as soon as that turn finalizes.
    async fn steer(&mut self, mut turn: QueuedTurn, queue_id: Option<String>) {
        let session_id = turn.session_id.clone();
        if let Some(queue_id) = queue_id {
            self.cancel_queued(&session_id, &queue_id).await;
        }
        turn.text = format!("{STEER_PREFIX}{}", turn.text);
        let busy = self.gens.values().any(|gen| gen.session_id == session_id);
        if busy {
            for gen in self
                .gens
                .values()
                .filter(|gen| gen.session_id == session_id)
            {
                gen.token.cancel();
            }
            self.pending_steer.insert(session_id, turn);
        } else {
            self.dispatch_turn(turn).await;
        }
    }

    /// Start one queued turn through the normal generation path.
    async fn dispatch_turn(&mut self, turn: QueuedTurn) {
        self.pending_turn_attachments = turn.attachments;
        // Boxed: the send path can fail back into `drain_session` (via
        // `fail_without_key`), which dispatches the next turn - an async
        // recursion cycle that needs indirection.
        let send = Box::pin(self.on_send_user_message(
            turn.session_id,
            turn.text,
            turn.provider_id,
            turn.model_id,
            turn.thinking_level,
        ));
        send.await;
        self.pending_turn_attachments.clear();
    }

    /// Start the next steer or queued turn after a generation finishes.
    pub(super) async fn drain_session(&mut self, session_id: &str) {
        // Another live generation owns this session (e.g. sibling sections):
        // dispatching now would just re-enqueue the head item at the tail.
        if self.gens.values().any(|gen| gen.session_id == session_id) {
            return;
        }
        if let Some(steer) = self.pending_steer.remove(session_id) {
            self.dispatch_turn(steer).await;
            return;
        }
        let next = self.queued.get_mut(session_id).and_then(|rows| {
            if rows.is_empty() {
                None
            } else {
                Some(rows.remove(0))
            }
        });
        if let Some(turn) = next {
            self.emit_queue(session_id).await;
            self.dispatch_turn(turn).await;
        }
    }

    /// Publish one session's visible queue.
    pub(super) async fn emit_queue(&self, session_id: &str) {
        let items = self
            .queued
            .get(session_id)
            .map(|rows| rows.iter().map(QueuedTurn::to_summary).collect())
            .unwrap_or_default();
        self.emit(DaemonBody::QueueUpdated {
            session_id: session_id.to_owned(),
            items,
        })
        .await;
    }

    /// Publish the current attachment chip strip.
    pub(super) async fn emit_attachments(&self) {
        let items = self
            .attachments
            .iter()
            .map(|row| mesa_proto::AttachmentSummary {
                id: row.id.clone(),
                name: row.name.clone(),
                kind: row.kind.as_str().to_owned(),
                size_bytes: row.size_bytes,
                thumbnail: row.thumbnail.clone(),
            })
            .collect();
        self.emit(DaemonBody::AttachmentsUpdated { items }).await;
    }
}

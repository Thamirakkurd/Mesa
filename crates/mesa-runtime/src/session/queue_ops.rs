//! Visible per-session send queue and mid-turn steering.
//!
//! Queued turns live only in daemon memory: they are short-lived composer
//! state, not conversation history. Attachments are staged on disk and removed
//! when the turn they belong to is dispatched or cancelled.

use mesa_core::new_id;
use mesa_proto::{ClientBody, DaemonBody, HarnessId, ThinkingLevel};

use super::harness_gen_ops::selected_harness_model;
use super::{QueuedTurn, Session};
use crate::harness::Steer;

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
                self.on_send_user_message_with_arm(
                    session_id,
                    text,
                    provider_id,
                    model_id,
                    thinking_level,
                    false,
                )
                .await;
            }
            ClientBody::EditQueuedMessage {
                session_id,
                queue_id,
                text,
            } => {
                self.edit_queued(&session_id, &queue_id, text).await;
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
                    pilot_arm_stop_epoch: Some(self.shared.pilot().stop_epoch()),
                    handed_to: None,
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
            pilot_arm_stop_epoch: None,
            handed_to: None,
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
                // What the agent has already comes first, in the order it got it.
                let handed = |at: usize| rows[at].handed_to.is_some();
                if index != target && !handed(index) && !handed(target) {
                    rows.swap(index, target);
                }
            }
        }
        self.emit_queue(session_id).await;
    }

    /// Change the words of one queued turn. The agent gets the new ones instead of the old.
    async fn edit_queued(&mut self, session_id: &str, queue_id: &str, text: String) {
        let rows = self.queued.get_mut(session_id);
        let row = rows.and_then(|rows| rows.iter_mut().find(|row| row.id == queue_id));
        let Some(row) = row else {
            return;
        };
        row.text = text;
        if row.handed_to.is_some() {
            let taken = self.queued.get_mut(session_id).and_then(|rows| {
                let at = rows.iter().position(|row| row.id == queue_id)?;
                Some(rows.remove(at))
            });
            if let Some(mut turn) = taken {
                self.unsay(&turn);
                turn.handed_to = None;
                if let Some(turn) = self.hand_over(turn).await {
                    self.enqueue(turn).await;
                }
            }
        }
        self.emit_queue(session_id).await;
    }

    /// Take words back from the agent that has them already.
    fn unsay(&self, turn: &QueuedTurn) {
        let gen = self
            .gens
            .values()
            .find(|gen| Some(gen.generation_id) == turn.handed_to);
        if let Some(steer) = gen.and_then(|gen| gen.steer.as_ref()) {
            let _ = steer.send(Steer::Unsay {
                id: turn.id.clone(),
            });
        }
    }

    /// Give the words to the agent that works now, which reads them after the current step.
    /// They come back if it cannot take any.
    async fn hand_over(&mut self, mut turn: QueuedTurn) -> Option<QueuedTurn> {
        let Some(harness) = HarnessId::parse(&turn.provider_id) else {
            return Some(turn);
        };
        let model = &self.harness_prefs.get(harness).model_override;
        let model = selected_harness_model(&turn.model_id, model);
        let agent = self.gens.values().find(|gen| {
            gen.session_id == turn.session_id
                && gen.steerable
                && gen.provider_id == turn.provider_id
                && gen.model_id == model
        });
        let Some((generation_id, steer)) =
            agent.and_then(|gen| Some((gen.generation_id, gen.steer.clone()?)))
        else {
            return Some(turn);
        };
        // Claude drops a message whose id its session has seen, and that outlives Mesa.
        turn.id = new_id("q");
        let say = Steer::Say {
            id: turn.id.clone(),
            text: self.harness_prompt(&turn.text, &turn.attachments).await,
        };
        if steer.send(say).is_err() {
            return Some(turn);
        }
        turn.handed_to = Some(generation_id);
        let session_id = turn.session_id.clone();
        let rows = self.queued.entry(session_id.clone()).or_default();
        let at = rows
            .iter()
            .take_while(|row| row.handed_to.is_some())
            .count();
        rows.insert(at, turn);
        self.emit_queue(&session_id).await;
        None
    }

    /// The agent of this chat can take words now: give it those that came too early.
    pub(super) async fn hand_over_waiting(&mut self, session_id: &str) {
        if let Some(turn) = self.pending_steer.remove(session_id) {
            if let Some(turn) = self.hand_over(turn).await {
                self.pending_steer.insert(session_id.to_owned(), turn);
            }
        }
    }

    /// The agent is gone. What it has not read is an ordinary queued turn again.
    pub(super) async fn take_back(&mut self, session_id: &str, generation_id: u64) {
        let mut changed = false;
        for row in self.queued.get_mut(session_id).into_iter().flatten() {
            if row.handed_to == Some(generation_id) {
                row.handed_to = None;
                changed = true;
            }
        }
        if changed {
            self.emit_queue(session_id).await;
        }
    }

    /// Cancel one queued turn, returning its attachments to the chip strip.
    async fn cancel_queued(&mut self, session_id: &str, queue_id: &str) {
        if let Some(rows) = self.queued.get_mut(session_id) {
            if let Some(index) = rows.iter().position(|row| row.id == queue_id) {
                let removed = rows.remove(index);
                self.unsay(&removed);
                self.attachments.extend(removed.attachments);
            }
        }
        self.emit_queue(session_id).await;
        self.emit_attachments().await;
    }

    /// Hand the words to the agent while it works, if it can take them.
    /// Otherwise interrupt only this session's active turn, and queue the
    /// steer for dispatch as soon as that turn finalizes.
    ///
    /// Steering from a queued row consumes that row *with* its attachments,
    /// and a second steer while one is still pending is merged into it
    /// (texts and attachments in order) instead of replacing it.
    async fn steer(&mut self, mut turn: QueuedTurn, queue_id: Option<String>) {
        let session_id = turn.session_id.clone();
        if let Some(queue_id) = queue_id {
            let taken = self.queued.get_mut(&session_id).and_then(|rows| {
                let index = rows.iter().position(|row| row.id == queue_id)?;
                Some(rows.remove(index))
            });
            if let Some(row) = taken {
                let mut attachments = row.attachments;
                attachments.append(&mut turn.attachments);
                turn.attachments = attachments;
            }
            self.emit_queue(&session_id).await;
        }
        let turn = match self.pending_steer.remove(&session_id) {
            Some(first) => merge_steer(first, turn),
            None => turn,
        };
        let Some(turn) = self.hand_over(turn).await else {
            return;
        };
        let starting = self.gens.values().any(|gen| {
            gen.session_id == session_id
                && HarnessId::parse(&gen.provider_id) == Some(HarnessId::Claude)
                && gen.steer.is_some()
                && !gen.steerable
                && gen.content.is_empty()
                && gen.completed_tool_calls.is_empty()
        });
        if starting {
            // An agent that is stopped before it has read its task forgets the task.
            self.pending_steer.insert(session_id, turn);
            return;
        }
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
            self.dispatch_turn(turn, true).await;
        }
    }

    /// Start one queued turn through the normal generation path.
    async fn dispatch_turn(&mut self, turn: QueuedTurn, allow_pilot_arm: bool) {
        self.pending_turn_attachments = turn.attachments;
        // Boxed: the send path can fail back into `drain_session` (via
        // `fail_without_key`), which dispatches the next turn - an async
        // recursion cycle that needs indirection.
        let send = Box::pin(self.on_send_user_message_with_arm(
            turn.session_id,
            turn.text,
            turn.provider_id,
            turn.model_id,
            turn.thinking_level,
            allow_pilot_arm,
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
            let allow_arm = steer.pilot_arm_stop_epoch == Some(self.shared.pilot().stop_epoch());
            self.dispatch_turn(steer, allow_arm).await;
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
            self.dispatch_turn(turn, false).await;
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
                detail: row.detail.clone(),
            })
            .collect();
        self.emit(DaemonBody::AttachmentsUpdated { items }).await;
    }
}

/// Fold a later steer into the one still pending: the first keeps its id,
/// texts join in order, attachments keep their order and the
/// newest model selection wins.
fn merge_steer(mut first: QueuedTurn, next: QueuedTurn) -> QueuedTurn {
    if !next.text.trim().is_empty() {
        first.text.push_str("\n\n");
        first.text.push_str(&next.text);
    }
    first.attachments.extend(next.attachments);
    first.provider_id = next.provider_id;
    first.model_id = next.model_id;
    first.thinking_level = next.thinking_level;
    first.pilot_arm_stop_epoch = next.pilot_arm_stop_epoch;
    first
}

#[cfg(test)]
mod tests {
    use mesa_proto::ThinkingLevel;

    use super::{merge_steer, QueuedTurn};
    use crate::attachments::{AttachmentKind, StagedAttachment};

    fn attachment(id: &str) -> StagedAttachment {
        StagedAttachment {
            id: id.to_owned(),
            name: format!("{id}.txt"),
            mime: "text/plain".to_owned(),
            size_bytes: 1,
            guest_path: String::new(),
            local_path: String::new(),
            thumbnail: String::new(),
            kind: AttachmentKind::File,
            detail: String::new(),
        }
    }

    fn turn(id: &str, text: &str, attachments: Vec<StagedAttachment>) -> QueuedTurn {
        QueuedTurn {
            id: id.to_owned(),
            session_id: "s1".to_owned(),
            text: text.to_owned(),
            provider_id: "p".to_owned(),
            model_id: format!("model-{id}"),
            thinking_level: ThinkingLevel::Off,
            attachments,
            pilot_arm_stop_epoch: None,
            handed_to: None,
        }
    }

    #[test]
    fn a_second_steer_merges_into_the_pending_one_in_order() {
        let first = turn("q-1", "first", vec![attachment("a1")]);
        let second = turn("q-2", "second", vec![attachment("a2"), attachment("a3")]);
        let merged = merge_steer(first, second);
        assert_eq!(merged.id, "q-1");
        assert_eq!(merged.text, "first\n\nsecond");
        let ids: Vec<&str> = merged.attachments.iter().map(|a| a.id.as_str()).collect();
        assert_eq!(ids, ["a1", "a2", "a3"]);
        assert_eq!(merged.model_id, "model-q-2");
    }

    #[test]
    fn an_empty_follow_up_keeps_the_first_text_and_adds_attachments() {
        let merged = merge_steer(
            turn("q-1", "first", Vec::new()),
            turn("q-2", "  ", vec![attachment("a9")]),
        );
        assert_eq!(merged.text, "first");
        assert_eq!(merged.attachments.len(), 1);
    }
}

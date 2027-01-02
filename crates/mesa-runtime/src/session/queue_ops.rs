//! What the user says while a model works, and the visible queue for afterwards.
//!
//! Words for the work that goes on reach it after its current step. An agent that cannot
//! take any makes way there, and goes on with them. A model without steps reads them after
//! its answer. Nothing is ever cut off for them.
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
                    now: true,
                };
                self.say_now(turn, queue_id).await;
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
            now: false,
        })
        .await;
    }

    /// Add one turn to the visible queue and publish it. What was said to the work that
    /// goes on comes before what is for afterwards.
    async fn enqueue(&mut self, turn: QueuedTurn) {
        let session_id = turn.session_id.clone();
        let rows = self.queued.entry(session_id.clone()).or_default();
        let at = match turn.now {
            true => rows.iter().take_while(|row| row.now).count(),
            false => rows.len(),
        };
        rows.insert(at, turn);
        self.emit_queue(&session_id).await;
    }

    /// Take one row out of the queue.
    fn take_row(&mut self, session_id: &str, queue_id: &str) -> Option<QueuedTurn> {
        let rows = self.queued.get_mut(session_id)?;
        let at = rows.iter().position(|row| row.id == queue_id)?;
        Some(rows.remove(at))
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

    /// Give the words to the model that works now, which reads them after the current step.
    /// They come back if it cannot take any.
    async fn hand_over(&mut self, mut turn: QueuedTurn) -> Option<QueuedTurn> {
        let harness = HarnessId::parse(&turn.provider_id);
        let model = match harness {
            Some(harness) => {
                let model = &self.harness_prefs.get(harness).model_override;
                selected_harness_model(&turn.model_id, model)
            }
            None => turn.model_id.clone(),
        };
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
        let id = turn.id.clone();
        turn.attachments = self
            .adopt_attachments(&turn.session_id, turn.attachments)
            .await;
        let say = match harness {
            Some(_) => Steer::Say {
                id,
                text: self
                    .harness_prompt(
                        &turn.session_id,
                        &turn.provider_id,
                        &model,
                        &turn.text,
                        &turn.attachments,
                    )
                    .await,
                files: Vec::new(),
            },
            None => Steer::Say {
                id,
                text: words_with_files(&turn),
                files: turn.attachments.clone(),
            },
        };
        if steer.send(say).is_err() {
            return Some(turn);
        }
        turn.handed_to = Some(generation_id);
        self.enqueue(turn).await;
        None
    }

    /// The agent of this chat can take words now: give it those that came too early.
    pub(super) async fn hand_over_waiting(&mut self, session_id: &str) {
        let rows = self.queued.get(session_id).into_iter().flatten();
        let early = rows.filter(|row| row.now && row.handed_to.is_none());
        let early: Vec<String> = early.map(|row| row.id.clone()).collect();
        for id in early {
            if let Some(turn) = self.take_row(session_id, &id) {
                if let Some(turn) = self.hand_over(turn).await {
                    self.enqueue(turn).await;
                }
            }
        }
    }

    /// Everything that was said to the work in this chat, for one that takes it by itself.
    pub(super) fn take_said(&mut self, session_id: &str) -> Vec<QueuedTurn> {
        let rows = self.queued.entry(session_id.to_owned()).or_default();
        let (said, later) = std::mem::take(rows).into_iter().partition(|row| row.now);
        *rows = later;
        said
    }

    /// A step is done. An agent that cannot take words while it works ends here if the user
    /// has said something, and goes on with that.
    pub(super) fn make_way(&mut self, message_id: &str) {
        let Some(gen) = self.gens.get_mut(message_id) else {
            return;
        };
        let agent = HarnessId::parse(&gen.provider_id).is_some();
        let alone = gen.section_run_id.is_none() && gen.table_run_id.is_none();
        if !agent || !alone || gen.steerable || gen.makes_way {
            return;
        }
        let rows = self.queued.get(&gen.session_id).into_iter().flatten();
        if rows.into_iter().any(|row| row.now) {
            gen.makes_way = true;
            self.broken_off = Some(gen.session_id.clone());
            gen.token.cancel();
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

    /// Say something to the work that goes on, or start with it if there is none.
    async fn say_now(&mut self, mut turn: QueuedTurn, queue_id: Option<String>) {
        let session_id = turn.session_id.clone();
        // A row of the queue takes its files along.
        if let Some(row) = queue_id.and_then(|id| self.take_row(&session_id, &id)) {
            let added = std::mem::replace(&mut turn.attachments, row.attachments);
            turn.attachments.extend(added);
            self.emit_queue(&session_id).await;
        }
        if !self.gens.values().any(|gen| gen.session_id == session_id) {
            self.dispatch_turn(turn, true).await;
        } else if let Some(turn) = self.hand_over(turn).await {
            self.enqueue(turn).await;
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

    /// Start the next queued turn after a generation finishes.
    pub(super) async fn drain_session(&mut self, session_id: &str) {
        // Another live generation owns this session (e.g. sibling sections):
        // dispatching now would just re-enqueue the head item at the tail.
        if self.gens.values().any(|gen| gen.session_id == session_id) {
            return;
        }
        let next = self.queued.get_mut(session_id).and_then(next_turn);
        if let Some(turn) = next {
            self.emit_queue(session_id).await;
            // Only words for the work itself, and only without a Stop since then, may arm it.
            let stop_epoch = Some(self.shared.pilot().stop_epoch());
            let allow_arm = turn.pilot_arm_stop_epoch == stop_epoch;
            self.dispatch_turn(turn, allow_arm).await;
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
            .map(super::picture_ops::summary)
            .collect();
        self.emit(DaemonBody::AttachmentsUpdated { items }).await;
    }
}

/// The first of the queue. All that was said to the work that has ended is one message.
fn next_turn(rows: &mut Vec<QueuedTurn>) -> Option<QueuedTurn> {
    if rows.is_empty() {
        return None;
    }
    let mut turn = rows.remove(0);
    while turn.now && rows.first().is_some_and(|row| row.now) {
        let more = rows.remove(0);
        if !turn.text.trim().is_empty() && !more.text.trim().is_empty() {
            turn.text.push_str("\n\n");
        }
        turn.text.push_str(&more.text);
        turn.attachments.extend(more.attachments);
        turn.pilot_arm_stop_epoch = more.pilot_arm_stop_epoch;
    }
    Some(turn)
}

/// The message as a service gets it: with the words of its text files.
fn words_with_files(turn: &QueuedTurn) -> String {
    let files = turn.attachments.iter();
    let words = files.filter_map(crate::attachments::text::words_of);
    let parts = std::iter::once(turn.text.clone()).chain(words);
    let parts: Vec<String> = parts.filter(|part| !part.trim().is_empty()).collect();
    parts.join("\n\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn turn(text: &str, now: bool) -> QueuedTurn {
        QueuedTurn {
            id: text.to_owned(),
            session_id: "s1".to_owned(),
            text: text.to_owned(),
            provider_id: "p".to_owned(),
            model_id: "m".to_owned(),
            thinking_level: ThinkingLevel::Off,
            attachments: Vec::new(),
            pilot_arm_stop_epoch: None,
            handed_to: None,
            now,
        }
    }

    #[test]
    fn words_for_the_work_are_one_message_and_come_before_later_ones() {
        let mut rows = vec![
            turn("left", true),
            turn("", true),
            turn("and up", true),
            turn("later", false),
            turn("last", false),
        ];
        let next = |rows: &mut Vec<QueuedTurn>| next_turn(rows).map(|turn| turn.text);
        assert_eq!(next(&mut rows).as_deref(), Some("left\n\nand up"));
        assert_eq!(next(&mut rows).as_deref(), Some("later"));
        assert_eq!(next(&mut rows).as_deref(), Some("last"));
        assert_eq!(next(&mut rows), None);
    }
}

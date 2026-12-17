//! Visible per-session send queue and mid-turn steering.
//!
//! Queued turns live only in daemon memory: they are short-lived composer
//! state, not conversation history. Attachments are staged on disk and removed
//! when the turn they belong to is dispatched or cancelled.
//!
//! Every queued or steering turn carries the [`TurnTarget`] it was composed
//! for (session, project id, root, draft activation). The [`QueueBook`] below
//! is a pure state machine: before a turn is popped for dispatch its target is
//! validated against a [`TargetWorld`] snapshot. A mismatch pauses the
//! session's queue (text, attachments, order and model settings untouched)
//! until the user taps Resume (which revalidates) or Cancel. A turn is never
//! redirected to another workspace.

use std::collections::HashMap;

use mesa_proto::{ClientBody, DaemonBody, ThinkingLevel};

use super::gen_ops::SessionLookup;
use super::turn_target::{capture, validate, Mismatch, SessionState, TargetWorld, TurnTarget};
use super::{QueuedTurn, Session};

const STEER_PREFIX: &str = "Steering instruction (interrupting previous turn): ";

/// What the queue wants to do next for one session.
#[derive(Debug)]
pub(super) enum Next {
    /// Nothing is waiting.
    Idle,
    /// The head turn cannot run where it was composed; nothing was removed.
    Paused(Mismatch),
    /// The head turn was validated and removed; dispatch it now. Boxed so the
    /// small `Idle` / `Paused` variants do not pay for a whole turn.
    Dispatch(Box<QueuedTurn>),
}

/// All visible queues, pending steers and pause reasons, keyed by session.
#[derive(Debug, Default)]
pub(super) struct QueueBook {
    queued: HashMap<String, Vec<QueuedTurn>>,
    steer: HashMap<String, QueuedTurn>,
    paused: HashMap<String, Mismatch>,
}

impl QueueBook {
    /// Visible rows of one session, in dispatch order.
    pub(super) fn items(&self, session_id: &str) -> &[QueuedTurn] {
        self.queued
            .get(session_id)
            .map(Vec::as_slice)
            .unwrap_or(&[])
    }

    /// Why this session's queue is paused, if it is.
    pub(super) fn paused_reason(&self, session_id: &str) -> Option<&Mismatch> {
        self.paused.get(session_id)
    }

    /// True when a steer or a queued row is waiting.
    pub(super) fn has_pending(&self, session_id: &str) -> bool {
        self.steer.contains_key(session_id)
            || self
                .queued
                .get(session_id)
                .is_some_and(|rows| !rows.is_empty())
    }

    pub(super) fn push(&mut self, turn: QueuedTurn) {
        self.queued
            .entry(turn.session_id.clone())
            .or_default()
            .push(turn);
    }

    /// True when `queue_id` is a visible row of this session. Stale ids (a row
    /// already dispatched, cancelled or never queued) are not.
    pub(super) fn contains(&self, session_id: &str, queue_id: &str) -> bool {
        self.items(session_id).iter().any(|row| row.id == queue_id)
    }

    /// Change only the text; id, target, attachments and model stay bound.
    /// Returns false (and changes nothing) for a stale id.
    pub(super) fn edit(&mut self, session_id: &str, queue_id: &str, text: String) -> bool {
        let row = self
            .queued
            .get_mut(session_id)
            .and_then(|rows| rows.iter_mut().find(|row| row.id == queue_id));
        match row {
            Some(row) => {
                row.text = text;
                true
            }
            None => false,
        }
    }

    /// Swap one row with its neighbour; rows keep their identity. Returns
    /// false (and changes nothing) for a stale id.
    pub(super) fn reorder(&mut self, session_id: &str, queue_id: &str, up: bool) -> bool {
        let Some(rows) = self.queued.get_mut(session_id) else {
            return false;
        };
        let Some(index) = rows.iter().position(|row| row.id == queue_id) else {
            return false;
        };
        let target = if up {
            index.saturating_sub(1)
        } else {
            (index + 1).min(rows.len().saturating_sub(1))
        };
        if index != target {
            rows.swap(index, target);
        }
        true
    }

    pub(super) fn remove(&mut self, session_id: &str, queue_id: &str) -> Option<QueuedTurn> {
        let rows = self.queued.get_mut(session_id)?;
        let index = rows.iter().position(|row| row.id == queue_id)?;
        let removed = rows.remove(index);
        self.prune(session_id);
        Some(removed)
    }

    /// Buffer a steer until the interrupted generation finalizes.
    ///
    /// A second steer for the same target merges into the pending one. A
    /// steer for a different target is never merged: the earlier instruction
    /// keeps its own target at the head of the queue and the new one becomes
    /// the pending steer.
    pub(super) fn add_steer(&mut self, turn: QueuedTurn) {
        let session_id = turn.session_id.clone();
        match self.steer.remove(&session_id) {
            Some(first) if first.target == turn.target => {
                self.steer.insert(session_id, merge_steer(first, turn));
            }
            Some(first) => {
                self.queued
                    .entry(session_id.clone())
                    .or_default()
                    .insert(0, first);
                self.steer.insert(session_id, prefixed(turn));
            }
            None => {
                self.steer.insert(session_id, prefixed(turn));
            }
        }
    }

    fn head_target(&self, session_id: &str) -> Option<&TurnTarget> {
        self.steer
            .get(session_id)
            .or_else(|| self.queued.get(session_id).and_then(|rows| rows.first()))
            .map(|turn| &turn.target)
    }

    /// Pause the session. A pending steer moves to the head of the queue so
    /// it stays visible and keeps its priority.
    pub(super) fn pause(&mut self, session_id: &str, reason: Mismatch) {
        if let Some(steer) = self.steer.remove(session_id) {
            self.queued
                .entry(session_id.to_owned())
                .or_default()
                .insert(0, steer);
        }
        self.paused.insert(session_id.to_owned(), reason);
    }

    /// Validate and pop the next turn. A paused session never dispatches
    /// until [`Self::revalidate`] clears the pause.
    pub(super) fn next(&mut self, session_id: &str, world: &TargetWorld) -> Next {
        if self.head_target(session_id).is_none() {
            self.paused.remove(session_id);
            return Next::Idle;
        }
        if let Some(reason) = self.paused.get(session_id) {
            return Next::Paused(reason.clone());
        }
        let verdict = match self.head_target(session_id) {
            Some(target) => validate(target, world),
            None => return Next::Idle,
        };
        if let Err(reason) = verdict {
            self.pause(session_id, reason.clone());
            return Next::Paused(reason);
        }
        if let Some(turn) = self.steer.remove(session_id) {
            self.prune(session_id);
            return Next::Dispatch(Box::new(turn));
        }
        let turn = self
            .queued
            .get_mut(session_id)
            .filter(|rows| !rows.is_empty())
            .map(|rows| rows.remove(0));
        self.prune(session_id);
        match turn {
            Some(turn) => Next::Dispatch(Box::new(turn)),
            None => Next::Idle,
        }
    }

    /// Resume: drop the pause, then check the head again against `world`.
    /// Returns the new reason when it is still blocked.
    ///
    /// A successful resume is an explicit user action on an old turn, never a
    /// fresh send: every waiting turn loses its Pilot re-arm epoch so neither
    /// this dispatch nor a deferred one can re-arm a stopped Pilot bridge.
    pub(super) fn revalidate(&mut self, session_id: &str, world: &TargetWorld) -> Option<Mismatch> {
        self.paused.remove(session_id);
        let verdict = validate(self.head_target(session_id)?, world);
        if let Err(reason) = verdict {
            self.pause(session_id, reason.clone());
            return Some(reason);
        }
        if let Some(steer) = self.steer.get_mut(session_id) {
            steer.pilot_arm_stop_epoch = None;
        }
        if let Some(rows) = self.queued.get_mut(session_id) {
            for row in rows {
                row.pilot_arm_stop_epoch = None;
            }
        }
        None
    }

    /// Put a popped turn back at the head, unchanged, and pause the session:
    /// dispatch could not accept it, so it must stay visible and in order.
    pub(super) fn hold(&mut self, turn: QueuedTurn, reason: Mismatch) {
        let session_id = turn.session_id.clone();
        self.queued
            .entry(session_id.clone())
            .or_default()
            .insert(0, turn);
        self.paused.insert(session_id, reason);
    }

    /// Remove every waiting turn (steer first, then rows in order).
    pub(super) fn take_all(&mut self, session_id: &str) -> Vec<QueuedTurn> {
        let mut all: Vec<QueuedTurn> = self.steer.remove(session_id).into_iter().collect();
        all.extend(self.queued.remove(session_id).unwrap_or_default());
        self.paused.remove(session_id);
        all
    }

    pub(super) fn clear(&mut self) {
        self.queued.clear();
        self.steer.clear();
        self.paused.clear();
    }

    fn prune(&mut self, session_id: &str) {
        if self.queued.get(session_id).is_some_and(Vec::is_empty) {
            self.queued.remove(session_id);
        }
        if !self.has_pending(session_id) {
            self.paused.remove(session_id);
        }
    }
}

/// Mark a turn as an interrupting steer for the model.
fn prefixed(mut turn: QueuedTurn) -> QueuedTurn {
    turn.text = format!("{STEER_PREFIX}{}", turn.text);
    turn
}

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
                // Validate the target before the chips are consumed.
                let Some(target) = self.capture_or_notice(&session_id).await else {
                    return;
                };
                self.attachments_for(&attachment_ids).await;
                self.send_with_target(
                    session_id,
                    text,
                    provider_id,
                    model_id,
                    thinking_level,
                    true,
                    target,
                )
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
                let Some(target) = self.capture_or_notice(&session_id).await else {
                    return;
                };
                self.attachments_for(&attachment_ids).await;
                self.send_with_target(
                    session_id,
                    text,
                    provider_id,
                    model_id,
                    thinking_level,
                    false,
                    target,
                )
                .await;
            }
            ClientBody::EditQueuedMessage {
                session_id,
                queue_id,
                text,
            } => {
                if !self.book.edit(&session_id, &queue_id, text) {
                    self.reject_stale(&session_id).await;
                    return;
                }
                self.emit_queue(&session_id).await;
            }
            ClientBody::ReorderQueuedMessage {
                session_id,
                queue_id,
                up,
            } => {
                if !self.book.reorder(&session_id, &queue_id, up) {
                    self.reject_stale(&session_id).await;
                    return;
                }
                self.emit_queue(&session_id).await;
            }
            ClientBody::CancelQueuedMessage {
                session_id,
                queue_id,
            } => self.cancel_queued(&session_id, &queue_id).await,
            ClientBody::ResumeQueue { session_id } => self.resume_queue(&session_id).await,
            ClientBody::CancelPausedQueue { session_id } => {
                self.cancel_paused_queue(&session_id).await;
            }
            ClientBody::SteerGeneration {
                session_id,
                text,
                queue_id,
                provider_id,
                model_id,
                thinking_level,
                attachment_ids,
            } => {
                // A stale queue id is rejected before anything is consumed,
                // validated or interrupted.
                if queue_id
                    .as_deref()
                    .is_some_and(|id| !self.book.contains(&session_id, id))
                {
                    self.reject_stale(&session_id).await;
                    return;
                }
                let world = self.target_world(&session_id).await;
                // A steer from a queued row keeps that row's target; it is
                // validated before anything is consumed or interrupted.
                let row_target = queue_id.as_deref().and_then(|id| {
                    self.book
                        .items(&session_id)
                        .iter()
                        .find(|row| row.id == id)
                        .map(|row| row.target.clone())
                });
                let target = match row_target {
                    Some(bound) => {
                        if let Err(reason) = validate(&bound, &world) {
                            self.book.pause(&session_id, reason);
                            self.emit_queue(&session_id).await;
                            return;
                        }
                        bound
                    }
                    None => match capture(&session_id, &world) {
                        Ok(target) => target,
                        Err(reason) => {
                            self.emit_target_gone(&reason).await;
                            return;
                        }
                    },
                };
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
                    target,
                };
                self.steer(turn, queue_id).await;
            }
            _ => {}
        }
    }

    /// Snapshot of what is live right now, for target validation. A failed
    /// database read sets `lookup_failed`; it is never turned into "General",
    /// "no projects" or "chat deleted".
    pub(super) async fn target_world(&self, session_id: &str) -> TargetWorld {
        let mut lookup_failed = false;
        let session = if session_id.is_empty() {
            SessionState::New
        } else {
            match self.lookup_session(session_id).await {
                SessionLookup::Found(found) => SessionState::Exists {
                    project_id: found.project_id,
                },
                SessionLookup::Missing => SessionState::Missing,
                SessionLookup::Failed => {
                    lookup_failed = true;
                    SessionState::Missing
                }
            }
        };
        // One successful app snapshot supplies both the active project and
        // the project roots, so they can never disagree with each other.
        let (active_project_id, projects) = match self.load_app_data().await {
            Some(data) => (
                data.active_project_id,
                data.projects
                    .into_iter()
                    .map(|project| (project.id, project.root_path))
                    .collect(),
            ),
            None => {
                lookup_failed = true;
                (None, Vec::new())
            }
        };
        TargetWorld {
            session,
            lookup_failed,
            active_project_id,
            projects,
            draft: self.ui_draft.live_binding(),
        }
    }

    /// Bind a new turn to the live workspace; tell the user when it is gone.
    pub(super) async fn capture_or_notice(&self, session_id: &str) -> Option<TurnTarget> {
        let world = self.target_world(session_id).await;
        match capture(session_id, &world) {
            Ok(target) => Some(target),
            Err(reason) => {
                self.emit_target_gone(&reason).await;
                None
            }
        }
    }

    /// Tell the user a new send was refused and why (nothing was queued).
    pub(super) async fn emit_target_gone(&self, reason: &Mismatch) {
        self.emit_notice("queue", false, reason.send_message())
            .await;
    }

    /// A control frame named a queue row that is no longer waiting. Nothing
    /// was changed, consumed or cancelled; resync the strip and say so.
    async fn reject_stale(&self, session_id: &str) {
        self.emit_queue(session_id).await;
        let text = "That queued message is no longer waiting.";
        self.emit_notice("queue", false, text).await;
    }

    /// Hand chips claimed for a turn that never started back to the composer.
    pub(super) async fn restore_pending_attachments(&mut self) {
        let held = std::mem::take(&mut self.pending_turn_attachments);
        if held.is_empty() {
            return;
        }
        self.attachments.extend(held);
        self.emit_attachments().await;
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
        target: TurnTarget,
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
            target,
        })
        .await;
    }

    /// Add one turn to the visible queue and publish it.
    async fn enqueue(&mut self, turn: QueuedTurn) {
        let session_id = turn.session_id.clone();
        self.book.push(turn);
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

    /// Give a removed turn's attachments back: to the chip strip when the
    /// turn's workspace is the live one, otherwise delete the staged copies
    /// so another project's files never appear in this composer.
    async fn release_attachments(&mut self, turn: QueuedTurn) {
        if turn.attachments.is_empty() {
            return;
        }
        let world = self.target_world(&turn.session_id).await;
        if validate(&turn.target, &world).is_ok() {
            self.attachments.extend(turn.attachments);
            return;
        }
        let paths: Vec<String> = turn
            .attachments
            .into_iter()
            .map(|attachment| attachment.local_path)
            .collect();
        let _ = tokio::task::spawn_blocking(move || {
            for path in paths.into_iter().filter(|path| !path.is_empty()) {
                let _ = std::fs::remove_file(path);
            }
        })
        .await;
    }

    /// Cancel one queued turn, returning its attachments to the chip strip.
    async fn cancel_queued(&mut self, session_id: &str, queue_id: &str) {
        let Some(removed) = self.book.remove(session_id, queue_id) else {
            self.reject_stale(session_id).await;
            return;
        };
        self.release_attachments(removed).await;
        self.emit_queue(session_id).await;
        self.emit_attachments().await;
    }

    /// Resume a paused queue: revalidate against the live workspace and, if
    /// it now matches and nothing is running, dispatch exactly once.
    async fn resume_queue(&mut self, session_id: &str) {
        if self.book.paused_reason(session_id).is_none() {
            return;
        }
        let world = self.target_world(session_id).await;
        let still_blocked = self.book.revalidate(session_id, &world);
        self.emit_queue(session_id).await;
        if still_blocked.is_some() {
            return;
        }
        self.drain_session(session_id).await;
    }

    /// Cancel a paused queue: every held turn is discarded.
    async fn cancel_paused_queue(&mut self, session_id: &str) {
        if self.book.paused_reason(session_id).is_none() {
            return;
        }
        for turn in self.book.take_all(session_id) {
            self.release_attachments(turn).await;
        }
        self.emit_queue(session_id).await;
        self.emit_attachments().await;
    }

    /// Interrupt only this session's active turn, then queue the steer for
    /// dispatch as soon as that turn finalizes.
    ///
    /// Steering from a queued row consumes that row *with* its attachments,
    /// and a second steer for the same target while one is still pending is
    /// merged into it (texts and attachments in order). A steer never
    /// interrupts a turn that is running for a different target; it queues
    /// behind it instead.
    async fn steer(&mut self, mut turn: QueuedTurn, queue_id: Option<String>) {
        let session_id = turn.session_id.clone();
        if let Some(queue_id) = queue_id {
            if let Some(row) = self.book.remove(&session_id, &queue_id) {
                let mut attachments = row.attachments;
                attachments.append(&mut turn.attachments);
                turn.attachments = attachments;
            }
            self.emit_queue(&session_id).await;
        }
        let busy = self.session_busy(&session_id);
        let foreign = self.gens.values().any(|gen| {
            gen.session_id == session_id
                && gen
                    .target
                    .as_ref()
                    .is_some_and(|running| *running != turn.target)
        });
        if foreign {
            self.book.push(turn);
            self.emit_queue(&session_id).await;
        } else if busy {
            for gen in self
                .gens
                .values()
                .filter(|gen| gen.session_id == session_id)
            {
                gen.token.cancel();
            }
            self.book.add_steer(turn);
        } else {
            self.dispatch_turn(prefixed(turn), true).await;
        }
    }

    /// Start one validated turn through the normal generation path, bound to
    /// the target it was composed for.
    async fn dispatch_turn(&mut self, turn: QueuedTurn, allow_pilot_arm: bool) {
        // Resolve the chat before the turn is consumed. A failed lookup, a
        // deleted chat or a changed owner puts the untouched turn (text,
        // attachments, model, target) back at the head and pauses the queue.
        let resolved = match self.lookup_existing(&turn.session_id).await {
            Ok(existing) => {
                self.apply_session(
                    existing,
                    &turn.text,
                    &turn.provider_id,
                    &turn.model_id,
                    turn.thinking_level,
                    turn.target.project_id.clone(),
                )
                .await
            }
            Err(reason) => Err(reason),
        };
        let session_id = match resolved {
            Ok(id) => id,
            Err(reason) => {
                let session_id = turn.session_id.clone();
                self.book.hold(turn, reason);
                self.emit_queue(&session_id).await;
                return;
            }
        };
        self.pending_turn_attachments = turn.attachments;
        // Boxed: the send path can fail back into `drain_session` (via
        // `fail_without_key`), which dispatches the next turn - an async
        // recursion cycle that needs indirection.
        let send = Box::pin(self.send_resolved(
            session_id,
            turn.text,
            turn.provider_id,
            turn.model_id,
            turn.thinking_level,
            allow_pilot_arm,
            turn.target,
        ));
        send.await;
        self.pending_turn_attachments.clear();
    }

    /// Start the next steer or queued turn after a generation finishes.
    ///
    /// The head turn's target is validated first; on a mismatch the queue
    /// pauses with its contents intact and nothing is dispatched.
    pub(super) async fn drain_session(&mut self, session_id: &str) {
        // Teardown never starts a queued turn: the queue stays as it is.
        if self.tearing_down {
            return;
        }
        // Another live generation owns this session (e.g. sibling sections):
        // dispatching now would just re-enqueue the head item at the tail.
        if self.session_busy(session_id) {
            return;
        }
        if !self.book.has_pending(session_id) {
            return;
        }
        let world = self.target_world(session_id).await;
        match self.book.next(session_id, &world) {
            Next::Idle => {}
            Next::Paused(reason) => {
                log::debug!("queue for {session_id} stays paused: {reason:?}");
                self.emit_queue(session_id).await;
            }
            Next::Dispatch(turn) => {
                self.emit_queue(session_id).await;
                let allow_arm = turn.pilot_arm_stop_epoch == Some(self.shared.pilot().stop_epoch());
                self.dispatch_turn(*turn, allow_arm).await;
            }
        }
    }

    /// Publish one session's visible queue and, when paused, the reason.
    pub(super) async fn emit_queue(&self, session_id: &str) {
        let reason = self
            .book
            .paused_reason(session_id)
            .map(|reason| reason.message().to_owned())
            .unwrap_or_default();
        let items = self
            .book
            .items(session_id)
            .iter()
            .map(|turn| {
                let mut summary = turn.to_summary();
                summary.paused_reason = reason.clone();
                summary
            })
            .collect();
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

/// Fold a later steer into the one still pending: the first keeps its id and
/// steering prefix, texts join in order, attachments keep their order and the
/// newest model selection wins. Callers only merge turns with equal targets.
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

    use super::{merge_steer, Next, QueueBook, STEER_PREFIX};
    use crate::attachments::{AttachmentKind, StagedAttachment};
    use crate::session::turn_target::tests::{draft, world};
    use crate::session::turn_target::{
        capture, DraftBinding, Mismatch, SessionState, TargetKind, TurnTarget,
    };
    use crate::session::QueuedTurn;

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
        }
    }

    fn target_in(active: Option<&str>, binding: Option<DraftBinding>) -> TurnTarget {
        capture("s1", &world(active, binding)).expect("target")
    }

    fn turn(
        id: &str,
        text: &str,
        attachments: Vec<StagedAttachment>,
        target: TurnTarget,
    ) -> QueuedTurn {
        QueuedTurn {
            id: id.to_owned(),
            session_id: "s1".to_owned(),
            text: text.to_owned(),
            provider_id: "p".to_owned(),
            model_id: format!("model-{id}"),
            thinking_level: ThinkingLevel::Off,
            attachments,
            pilot_arm_stop_epoch: None,
            target,
        }
    }

    fn project_a() -> TurnTarget {
        target_in(Some("p-a"), None)
    }

    fn ids(book: &QueueBook) -> Vec<String> {
        book.items("s1").iter().map(|row| row.id.clone()).collect()
    }

    #[test]
    fn a_second_steer_merges_into_the_pending_one_in_order() {
        let first = turn(
            "q-1",
            &format!("{STEER_PREFIX}first"),
            vec![attachment("a1")],
            project_a(),
        );
        let second = turn(
            "q-2",
            "second",
            vec![attachment("a2"), attachment("a3")],
            project_a(),
        );
        let merged = merge_steer(first, second);
        assert_eq!(merged.id, "q-1");
        assert_eq!(merged.text, format!("{STEER_PREFIX}first\n\nsecond"));
        let ids: Vec<&str> = merged.attachments.iter().map(|a| a.id.as_str()).collect();
        assert_eq!(ids, ["a1", "a2", "a3"]);
        assert_eq!(merged.model_id, "model-q-2");
    }

    #[test]
    fn an_empty_follow_up_keeps_the_first_text_and_adds_attachments() {
        let merged = merge_steer(
            turn("q-1", "first", Vec::new(), project_a()),
            turn("q-2", "  ", vec![attachment("a9")], project_a()),
        );
        assert_eq!(merged.text, "first");
        assert_eq!(merged.attachments.len(), 1);
    }

    #[test]
    fn a_queued_edit_with_an_attachment_pauses_when_the_project_switches() {
        let mut book = QueueBook::default();
        book.push(turn("q-1", "draft", vec![attachment("a1")], project_a()));
        book.edit("s1", "q-1", "edited".to_owned());
        // The running generation finishes after the user switched to B.
        let in_b = world(Some("p-b"), None);
        let first = book.next("s1", &in_b);
        assert!(!matches!(first, Next::Dispatch(_)), "no dispatch into B");
        assert!(matches!(first, Next::Paused(Mismatch::ProjectSwitched)));
        // Another finish event still does nothing.
        assert!(matches!(book.next("s1", &in_b), Next::Paused(_)));
        // Exactly one recoverable item, untouched, still bound to A.
        let rows = book.items("s1");
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].id, "q-1");
        assert_eq!(rows[0].text, "edited");
        assert_eq!(rows[0].attachments.len(), 1);
        assert_eq!(rows[0].attachments[0].id, "a1");
        assert_eq!(rows[0].model_id, "model-q-1");
        assert_eq!(rows[0].target, project_a());
        assert_eq!(book.paused_reason("s1"), Some(&Mismatch::ProjectSwitched));
        // Nothing was created or queued for the other project's chat.
        assert!(!book.has_pending("s-b"));
        assert!(book.items("s-b").is_empty());
    }

    #[test]
    fn a_paused_queue_does_not_resume_by_itself() {
        let mut book = QueueBook::default();
        book.push(turn("q-1", "go", Vec::new(), project_a()));
        let _ = book.next("s1", &world(Some("p-b"), None));
        // Switching back alone must not start anything.
        assert!(matches!(
            book.next("s1", &world(Some("p-a"), None)),
            Next::Paused(_)
        ));
        assert_eq!(ids(&book), ["q-1"]);
    }

    #[test]
    fn resume_revalidates_and_dispatches_exactly_once() {
        let mut book = QueueBook::default();
        book.push(turn("q-1", "go", vec![attachment("a1")], project_a()));
        let _ = book.next("s1", &world(Some("p-b"), None));
        // Still in B: Resume keeps it paused with the live reason.
        let still_b = book.revalidate("s1", &world(Some("p-b"), None));
        assert_eq!(still_b, Some(Mismatch::ProjectSwitched));
        assert_eq!(ids(&book), ["q-1"]);
        // Back in A: Resume clears the pause and the turn dispatches.
        let in_a = world(Some("p-a"), None);
        assert_eq!(book.revalidate("s1", &in_a), None);
        let Next::Dispatch(sent) = book.next("s1", &in_a) else {
            panic!("expected one dispatch");
        };
        assert_eq!(sent.id, "q-1");
        assert_eq!(sent.attachments.len(), 1);
        // A duplicate Resume and a duplicate finish event find nothing to run.
        assert_eq!(book.revalidate("s1", &in_a), None);
        assert!(matches!(book.next("s1", &in_a), Next::Idle));
        assert!(book.items("s1").is_empty());
        assert_eq!(book.paused_reason("s1"), None);
    }

    #[test]
    fn a_blocked_head_keeps_order_and_blocks_later_rows() {
        let mut book = QueueBook::default();
        book.push(turn("q-1", "one", Vec::new(), project_a()));
        book.push(turn("q-2", "two", Vec::new(), target_in(Some("p-b"), None)));
        // In B the head (A) blocks even though q-2 is valid for B.
        let in_b = world(Some("p-b"), None);
        assert!(matches!(book.next("s1", &in_b), Next::Paused(_)));
        assert_eq!(ids(&book), ["q-1", "q-2"]);
        book.reorder("s1", "q-2", true);
        assert_eq!(ids(&book), ["q-2", "q-1"]);
        assert_eq!(book.items("s1")[1].target, project_a());
        assert_eq!(book.items("s1")[0].target, target_in(Some("p-b"), None));
    }

    #[test]
    fn general_project_and_draft_turns_do_not_run_in_each_other() {
        let general = target_in(None, None);
        let drafted = target_in(Some("p-a"), Some(draft(1)));
        assert_eq!(general.kind(), TargetKind::General);
        assert_eq!(drafted.kind(), TargetKind::Draft);
        for (bound, live, reason) in [
            (
                general.clone(),
                world(Some("p-a"), None),
                Mismatch::ProjectSwitched,
            ),
            (project_a(), world(None, None), Mismatch::ProjectSwitched),
            (
                project_a(),
                world(Some("p-a"), Some(draft(1))),
                Mismatch::DraftStarted,
            ),
            (
                drafted.clone(),
                world(Some("p-a"), None),
                Mismatch::DraftClosed,
            ),
            (
                drafted.clone(),
                world(Some("p-a"), Some(draft(2))),
                Mismatch::DraftReplaced,
            ),
        ] {
            let mut book = QueueBook::default();
            book.push(turn("q-1", "go", vec![attachment("a1")], bound));
            let Next::Paused(got) = book.next("s1", &live) else {
                panic!("expected pause for {reason:?}");
            };
            assert_eq!(got, reason);
            assert_eq!(book.items("s1").len(), 1);
            assert_eq!(book.items("s1")[0].attachments.len(), 1);
        }
    }

    #[test]
    fn a_draft_turn_still_runs_in_its_own_activation() {
        let mut book = QueueBook::default();
        let drafted = target_in(Some("p-a"), Some(draft(7)));
        book.push(turn("q-1", "go", Vec::new(), drafted));
        let live = world(Some("p-a"), Some(draft(7)));
        assert!(matches!(book.next("s1", &live), Next::Dispatch(_)));
    }

    #[test]
    fn deleted_projects_and_sessions_never_fall_back_to_another_workspace() {
        let mut book = QueueBook::default();
        book.push(turn("q-1", "go", Vec::new(), project_a()));
        let mut gone = world(Some("p-a"), None);
        gone.projects.retain(|(id, _)| id != "p-a");
        let Next::Paused(reason) = book.next("s1", &gone) else {
            panic!("expected pause");
        };
        assert_eq!(reason, Mismatch::ProjectDeleted);

        let mut book = QueueBook::default();
        book.push(turn("q-1", "go", Vec::new(), project_a()));
        let mut no_chat = world(Some("p-a"), None);
        no_chat.session = SessionState::Missing;
        let Next::Paused(reason) = book.next("s1", &no_chat) else {
            panic!("expected pause");
        };
        assert_eq!(reason, Mismatch::SessionDeleted);
        assert_eq!(ids(&book), ["q-1"]);
    }

    #[test]
    fn steers_for_different_targets_are_never_merged() {
        let mut book = QueueBook::default();
        book.add_steer(turn("q-1", "in a", vec![attachment("a1")], project_a()));
        let b = target_in(Some("p-b"), None);
        book.add_steer(turn("q-2", "in b", vec![attachment("a2")], b.clone()));
        // The older instruction keeps its own target at the queue head.
        let rows = book.items("s1");
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].id, "q-1");
        assert_eq!(rows[0].target, project_a());
        assert_eq!(rows[0].attachments[0].id, "a1");
        assert!(rows[0].text.starts_with(STEER_PREFIX));
        assert!(!rows[0].text.contains("in b"));
        // The newer steer is the pending one and carries only its own data.
        let world_b = world(Some("p-b"), None);
        let Next::Dispatch(sent) = book.next("s1", &world_b) else {
            panic!("the B steer is valid in B");
        };
        assert_eq!(sent.id, "q-2");
        assert_eq!(sent.target, b);
        assert_eq!(sent.attachments.len(), 1);
        assert_eq!(sent.attachments[0].id, "a2");
        assert!(!sent.text.contains("in a"));
        // The A instruction stays queued and blocks until A is live again.
        assert!(matches!(book.next("s1", &world_b), Next::Paused(_)));
        assert_eq!(ids(&book), ["q-1"]);
    }

    #[test]
    fn steers_for_the_same_target_merge_and_validate_before_dispatch() {
        let mut book = QueueBook::default();
        book.add_steer(turn("q-1", "first", vec![attachment("a1")], project_a()));
        book.add_steer(turn("q-2", "second", vec![attachment("a2")], project_a()));
        let in_b = world(Some("p-b"), None);
        assert!(matches!(book.next("s1", &in_b), Next::Paused(_)));
        // The merged steer moved to the visible queue head, intact.
        let rows = book.items("s1");
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].text, format!("{STEER_PREFIX}first\n\nsecond"));
        assert_eq!(rows[0].attachments.len(), 2);
        let in_a = world(Some("p-a"), None);
        assert_eq!(book.revalidate("s1", &in_a), None);
        assert!(matches!(book.next("s1", &in_a), Next::Dispatch(_)));
    }

    #[test]
    fn cancelling_a_paused_queue_returns_every_turn_in_order() {
        let mut book = QueueBook::default();
        book.add_steer(turn("q-1", "steer", Vec::new(), project_a()));
        book.push(turn("q-2", "later", vec![attachment("a2")], project_a()));
        let _ = book.next("s1", &world(Some("p-b"), None));
        let taken = book.take_all("s1");
        let order: Vec<&str> = taken.iter().map(|row| row.id.as_str()).collect();
        assert_eq!(order, ["q-1", "q-2"]);
        assert!(!book.has_pending("s1"));
        assert_eq!(book.paused_reason("s1"), None);
    }

    #[test]
    fn removing_the_last_blocked_row_clears_the_pause() {
        let mut book = QueueBook::default();
        book.push(turn("q-1", "go", Vec::new(), project_a()));
        let _ = book.next("s1", &world(Some("p-b"), None));
        assert!(book.remove("s1", "q-1").is_some());
        assert_eq!(book.paused_reason("s1"), None);
        assert!(matches!(
            book.next("s1", &world(Some("p-b"), None)),
            Next::Idle
        ));
    }

    #[test]
    fn clearing_the_book_drops_pauses_and_steers() {
        let mut book = QueueBook::default();
        book.add_steer(turn("q-1", "go", Vec::new(), project_a()));
        let _ = book.next("s1", &world(Some("p-b"), None));
        book.clear();
        assert!(!book.has_pending("s1"));
        assert_eq!(book.paused_reason("s1"), None);
    }
}

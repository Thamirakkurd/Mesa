//! Pending permission prompts + per-session allowlists for harness turns.
//!
//! The run loop in `harness::run` never embeds a reply channel in a
//! `GenEvent` (turn events stay `Copy`-friendly session facts). Each Claude
//! run hands the session one reply sender; this module keeps prompts in
//! arrival order, routes `RespondPermission` back to the waiting run, and
//! clears a turn's prompts on every ending path.
//!
//! Background status goes through the existing `pilot_status` /
//! `pilot_clear` / `notify` host calls — no Kotlin change. The turn's
//! keep-alive slot (held by the live generation) keeps the FGS/WakeLock up
//! while a prompt is pending; harness turns have no idle timeout to pause.

use std::collections::HashMap;

use mesa_proto::{AppPatch, PermissionDecision, PermissionPrompt};
use tokio::sync::oneshot;

use super::Session;
use crate::harness::PendingTool;
use crate::harness::{session_rule, SessionAllowlist};
use crate::pilot::status::PilotStatusUpdate;

/// One pending prompt plus the run blocked on its answer.
pub(crate) struct PendingPermission {
    pub(crate) prompt: PermissionPrompt,
    /// Exact original `input` for the `updatedInput` echo.
    #[allow(dead_code)]
    pub(crate) pending_tool: PendingTool,
    /// Chat session that owns the allowlist entry for this prompt.
    pub(crate) chat_session_id: String,
    /// Set when routed from an Orchestrator/Table stage (kept for labels).
    #[allow(dead_code)]
    pub(crate) stage_label: Option<String>,
    reply: oneshot::Sender<PermissionReply>,
}

/// Decision handed back to the blocked run loop (same type the run holds).
pub(super) type PermissionReply = crate::harness::PermissionReply;

/// Allowlist map type alias kept out of `mod.rs` field noise.
pub(super) type AllowlistMap = HashMap<String, SessionAllowlist>;

impl Session {
    /// All pending wire prompts in arrival order (snapshot replay).
    pub(super) fn pending_permission_prompts(&self) -> Vec<PermissionPrompt> {
        self.pending_permissions
            .iter()
            .map(|entry| entry.prompt.clone())
            .collect()
    }

    /// Register one prompt and emit it to the UI. Returns `false` when the
    /// same `request_id` is already pending (duplicate control line).
    pub(super) async fn register_permission(&mut self, entry: PendingPermission) -> bool {
        if self
            .pending_permissions
            .iter()
            .any(|e| e.prompt.request_id == entry.prompt.request_id)
        {
            return false;
        }
        let prompt = entry.prompt.clone();
        self.pending_permissions.push(entry);
        // The owning turn starts waiting on the user: mirror the UI's phase
        // change so a reattach reports quiet time from this transition.
        self.touch_owner_progress(&prompt.session_id);
        self.show_waiting_permission_status();
        self.emit_patch(AppPatch::PermissionRequest(prompt)).await;
        true
    }

    /// Forward a user decision to the waiting run. Returns whether a
    /// pending prompt matched (the caller emits `PermissionResolved`).
    pub(super) async fn respond_permission(
        &mut self,
        request_id: &str,
        decision: PermissionDecision,
        reason: Option<String>,
        answers: Vec<(String, String)>,
    ) -> bool {
        let Some(index) = self
            .pending_permissions
            .iter()
            .position(|e| e.prompt.request_id == request_id)
        else {
            return false;
        };
        let entry = self.pending_permissions.remove(index);
        self.touch_owner_if_unblocked(&entry.prompt.session_id);
        if decision == PermissionDecision::AllowForSession {
            if let Some(rule) = session_rule(&entry.prompt) {
                self.session_allowlists
                    .entry(entry.chat_session_id.clone())
                    .or_default()
                    .remember(rule);
            }
        }
        let _ = entry.reply.send(PermissionReply {
            decision,
            reason,
            answers,
        });
        self.emit_patch(AppPatch::PermissionResolved {
            request_id: request_id.to_owned(),
        })
        .await;
        if self.pending_permissions.is_empty() {
            self.clear_waiting_permission_status();
        }
        true
    }

    /// Drop every prompt of one turn (`message_id`) without replying: the
    /// run has ended (complete / error / Stop) so no one is listening.
    pub(super) async fn clear_permissions_for_message(&mut self, message_id: &str) {
        self.clear_permissions_where(|e| e.prompt.session_id == message_id)
            .await;
    }

    /// Drop every prompt owned by one chat session (session deletion).
    pub(super) async fn clear_permissions_for_session(&mut self, session_id: &str) {
        self.clear_permissions_where(|e| e.chat_session_id == session_id)
            .await;
    }

    async fn clear_permissions_where<F: Fn(&PendingPermission) -> bool>(&mut self, matches: F) {
        let had_pending = !self.pending_permissions.is_empty();
        let mut cleared: Vec<String> = Vec::new();
        let mut owners: Vec<String> = Vec::new();
        self.pending_permissions.retain(|entry| {
            if matches(entry) {
                cleared.push(entry.prompt.request_id.clone());
                owners.push(entry.prompt.session_id.clone());
                false
            } else {
                true
            }
        });
        for owner in owners {
            self.touch_owner_if_unblocked(&owner);
        }
        for request_id in cleared {
            self.emit_patch(AppPatch::PermissionResolved { request_id })
                .await;
        }
        if had_pending && self.pending_permissions.is_empty() {
            self.clear_waiting_permission_status();
        }
    }

    /// Restart one live turn's quiet time (a real phase change). Unknown or
    /// finished turns are ignored so nothing is ever resurrected.
    fn touch_owner_progress(&mut self, message_id: &str) {
        if let Some(gen) = self.gens.get_mut(message_id) {
            gen.last_progress = tokio::time::Instant::now();
        }
    }

    /// Restart the owner's quiet time once its last prompt is gone.
    fn touch_owner_if_unblocked(&mut self, message_id: &str) {
        let still_waiting = self
            .pending_permissions
            .iter()
            .any(|entry| entry.prompt.session_id == message_id);
        if !still_waiting {
            self.touch_owner_progress(message_id);
        }
    }

    /// Whether the session allowlist for `chat_session_id` covers `prompt`.
    pub(super) fn permission_allowed(
        &self,
        chat_session_id: &str,
        prompt: &PermissionPrompt,
    ) -> bool {
        self.session_allowlists
            .get(chat_session_id)
            .map(|allow| allow.allows(prompt))
            .unwrap_or(false)
    }

    /// Drop one session's remembered rules ("Reset session approvals").
    pub(super) fn clear_session_permissions(&mut self, session_id: &str) {
        self.session_allowlists.remove(session_id);
    }

    /// FGS/live-update text while any prompt is pending, via the existing
    /// `pilot_status` host call (step text only; no Kotlin change).
    fn show_waiting_permission_status(&self) {
        if self.pending_permissions.is_empty() {
            return;
        }
        let update = PilotStatusUpdate::active("Waiting for permission approval");
        self.shared.pilot().emit_status(update);
        let _ = self.shared.transport.host_request(
            "notify",
            "Permission approval needed\nClaude is waiting for your decision",
        );
    }

    fn clear_waiting_permission_status(&self) {
        let pilot = self.shared.pilot();
        if !pilot.is_stoppable() {
            pilot.emit_status(PilotStatusUpdate::cleared());
        }
    }
}

impl Session {
    /// Producer half cloned into a Claude run (see `permission_rx` field).
    pub(super) fn permission_tx(
        &self,
    ) -> tokio::sync::mpsc::UnboundedSender<crate::harness::PermissionRequestMsg> {
        self.permission_tx.clone()
    }

    /// Fold one run's approval request into `pending_permissions`.
    ///
    /// Fast path: the chat session's allowlist already covers the prompt,
    /// so allow immediately without a pop-up. Otherwise register (with
    /// the session rule label) and block the *run* on the reply channel;
    /// this handler itself returns right away.
    pub(super) async fn on_permission_request(
        &mut self,
        req: crate::harness::PermissionRequestMsg,
    ) {
        let live_matches = self
            .gens
            .get(&req.message_id)
            .is_some_and(|gen| gen.generation_id == req.generation_id);
        if !live_matches {
            log::debug!(
                "ignoring stale permission request: id={} req_gen={}",
                req.message_id,
                req.generation_id
            );
            let _ = req.reply.send(crate::harness::PermissionReply::default());
            return;
        }
        let pending = req.pending;
        let mut prompt = crate::harness::prompt_for(&pending, &req.message_id, &req.source_label);
        if self.permission_allowed(&req.chat_session_id, &prompt) {
            let _ = req.reply.send(crate::harness::PermissionReply {
                decision: mesa_proto::PermissionDecision::AllowOnce,
                reason: None,
                answers: Vec::new(),
            });
            return;
        }
        if let Some(rule) = session_rule(&prompt) {
            prompt.session_rule_label = Some(rule.label());
        }
        let entry = PendingPermission {
            prompt,
            pending_tool: pending,
            chat_session_id: req.chat_session_id.clone(),
            stage_label: req.stage_label.clone(),
            reply: req.reply,
        };
        let _ = self.register_permission(entry).await;
    }
}

#[cfg(test)]
mod tests {
    use mesa_proto::PermissionPrompt;
    use serde_json::json;
    use tokio::sync::oneshot;

    use super::{PendingPermission, PermissionReply};
    use crate::harness::PendingTool;

    fn entry(request_id: &str) -> (PendingPermission, oneshot::Receiver<PermissionReply>) {
        let (tx, rx) = oneshot::channel();
        let prompt = PermissionPrompt {
            request_id: request_id.to_owned(),
            session_id: "msg-1".to_owned(),
            ..Default::default()
        };
        let pending = PendingTool {
            request_id: request_id.to_owned(),
            tool_name: "Bash".to_owned(),
            tool_use_id: "t1".to_owned(),
            input: json!({"command": "git status"}),
            description: String::new(),
        };
        (
            PendingPermission {
                prompt,
                pending_tool: pending,
                chat_session_id: "chat-1".to_owned(),
                stage_label: None,
                reply: tx,
            },
            rx,
        )
    }

    #[test]
    fn entries_keep_stage_pending_tool_and_chat_session() {
        let (mut entry, _rx) = entry("r1");
        entry.stage_label = Some("Orchestrator · Executor".to_owned());
        assert_eq!(entry.pending_tool.tool_name, "Bash");
        assert_eq!(entry.chat_session_id, "chat-1");
        assert_eq!(
            entry.stage_label.as_deref(),
            Some("Orchestrator · Executor")
        );
    }
}

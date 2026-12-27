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
use crate::harness::{session_rule, SessionAllowlist};
use crate::pilot::status::PilotStatusUpdate;

/// One pending prompt plus the run blocked on its answer.
pub(crate) struct PendingPermission {
    pub(crate) prompt: PermissionPrompt,
    /// Chat session that owns the allowlist entry for this prompt.
    pub(crate) chat_session_id: String,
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
        self.show_waiting_permission_status();
        self.emit_patch(AppPatch::PermissionRequest(prompt)).await;
        true
    }

    /// Always-ask approval card for a credit-spending Kling MCP tool call.
    pub(super) async fn register_kling_approval(
        &mut self,
        chat_session_id: String,
        tool_name: String,
        summary: String,
        target: String,
        preview: String,
        reply: oneshot::Sender<(bool, Option<String>)>,
    ) {
        let session_id = if chat_session_id.trim().is_empty() {
            self.load_app_data()
                .await
                .and_then(|d| d.active_session_id)
                .unwrap_or_default()
        } else {
            chat_session_id
        };
        let (perm_tx, perm_rx) = oneshot::channel();
        tokio::spawn(async move {
            let outcome = match perm_rx.await {
                Ok(PermissionReply {
                    decision: PermissionDecision::AllowOnce | PermissionDecision::AllowForSession,
                    ..
                }) => (true, None),
                Ok(PermissionReply { reason, .. }) => (false, reason),
                Err(_) => (false, None),
            };
            let _ = reply.send(outcome);
        });
        let prompt = PermissionPrompt {
            request_id: mesa_core::new_id("kling_perm"),
            session_id: session_id.clone(),
            source_label: "Kling AI · Consumer Credits".to_owned(),
            tool_name,
            summary,
            command_or_target: target,
            input_preview: preview,
            // Never allow session-level bypass for credit-spending Kling calls.
            session_rule_label: None,
            questions: Vec::new(),
        };
        let entry = PendingPermission {
            prompt,
            chat_session_id: session_id,
            reply: perm_tx,
        };
        let _ = self.register_permission(entry).await;
    }

    /// Approval card for an Orchestrator V3 (`mesa-agents`) model delegation.
    ///
    /// In `"per_model"` mode (default), tapping "Allow for this chat" stores
    /// `SessionRule::Tool("delegate:<provider>/<model>")` in `session_allowlists`
    /// so subsequent delegations to the same model in this chat pass instantly.
    #[allow(clippy::too_many_arguments)]
    pub(super) async fn register_agent_approval(
        &mut self,
        chat_session_id: String,
        provider_id: String,
        model_id: String,
        mode: crate::agents::DelegateMode,
        role_label: String,
        summary: String,
        preview: String,
        approval_mode: String,
        reply: oneshot::Sender<(bool, Option<String>)>,
    ) {
        let session_id = if chat_session_id.trim().is_empty() {
            self.load_app_data()
                .await
                .and_then(|d| d.active_session_id)
                .unwrap_or_default()
        } else {
            chat_session_id
        };
        let tool_name = format!("delegate:{provider_id}/{model_id}");
        let session_rule_label = if approval_mode == "always" {
            None
        } else {
            Some(format!("Allow {provider_id}/{model_id} in this chat"))
        };
        let prompt = PermissionPrompt {
            request_id: mesa_core::new_id("agent_perm"),
            session_id: session_id.clone(),
            source_label: format!("Orchestrator · {role_label}"),
            tool_name,
            summary,
            command_or_target: format!("{provider_id}/{model_id} ({})", mode.as_str()),
            input_preview: preview,
            session_rule_label,
            questions: Vec::new(),
        };
        // Fast path: already approved for this chat in `per_model` mode.
        if approval_mode != "always" && self.permission_allowed(&session_id, &prompt) {
            let _ = reply.send((true, None));
            return;
        }
        let (perm_tx, perm_rx) = oneshot::channel();
        tokio::spawn(async move {
            let outcome = match perm_rx.await {
                Ok(PermissionReply {
                    decision: PermissionDecision::AllowOnce | PermissionDecision::AllowForSession,
                    ..
                }) => (true, None),
                Ok(PermissionReply { reason, .. }) => (false, reason),
                Err(_) => (false, None),
            };
            let _ = reply.send(outcome);
        });
        let entry = PendingPermission {
            prompt,
            chat_session_id: session_id,
            reply: perm_tx,
        };
        let _ = self.register_permission(entry).await;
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
        self.pending_permissions.retain(|entry| {
            if matches(entry) {
                cleared.push(entry.prompt.request_id.clone());
                false
            } else {
                true
            }
        });
        for request_id in cleared {
            self.emit_patch(AppPatch::PermissionResolved { request_id })
                .await;
        }
        if had_pending && self.pending_permissions.is_empty() {
            self.clear_waiting_permission_status();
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
        let Some(latest) = self.pending_permissions.last() else {
            return;
        };
        let update = PilotStatusUpdate::active("Waiting for permission approval");
        self.shared.pilot().emit_status(update);
        let note = if latest.prompt.source_label.starts_with("Kling") {
            format!("Kling credit approval needed\n{}", latest.prompt.summary)
        } else if latest.prompt.source_label.starts_with("Orchestrator") {
            format!("Orchestrator approval needed\n{}", latest.prompt.summary)
        } else {
            "Permission approval needed\nClaude is waiting for your decision".to_owned()
        };
        let _ = self.shared.transport.host_request("notify", &note);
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
        let message_id = self.message_of(req.message_id.clone(), req.generation_id);
        let live_matches = self
            .gens
            .get(&message_id)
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
        let mut prompt = crate::harness::prompt_for(&pending, &message_id, &req.source_label);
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
            chat_session_id: req.chat_session_id.clone(),
            reply: req.reply,
        };
        let _ = self.register_permission(entry).await;
    }
}

//! Interactive permission prompt queue.

use super::*;

impl AppModel {
    /// Enqueue a new permission prompt (deduped by `request_id`).
    pub fn apply_permission_request(&mut self, prompt: PermissionPrompt) {
        if self
            .permission_queue
            .iter()
            .any(|queued| queued.request_id == prompt.request_id)
        {
            return;
        }
        self.permission_queue.push(prompt);
    }

    /// Drop one prompt after the daemon resolved/cancelled it.
    pub fn apply_permission_resolved(&mut self, request_id: &str) {
        // Answers and the note belong to the front prompt: drop them whenever
        // the front changes so they never leak into the next request.
        let was_front = self
            .permission_queue
            .first()
            .is_some_and(|queued| queued.request_id == request_id);
        self.permission_queue
            .retain(|queued| queued.request_id != request_id);
        if was_front || self.permission_queue.is_empty() {
            self.permission_answers.clear();
            self.permission_note.clear();
        }
        if self.permission_queue.is_empty() {
            self.permission_minimized = false;
        }
    }

    /// Whether a pending prompt belongs to this assistant message. The
    /// prompt's `session_id` carries the owning message id, not the chat id.
    pub fn is_waiting_on(&self, message_id: &str) -> bool {
        self.permission_queue
            .iter()
            .any(|prompt| prompt.session_id == message_id)
    }

    /// Message ids that currently have at least one pending prompt.
    pub fn waiting_owners(&self) -> std::collections::HashSet<String> {
        self.permission_queue
            .iter()
            .map(|prompt| prompt.session_id.clone())
            .collect()
    }

    /// Front prompt of the queue, if any.
    pub fn front_permission(&self) -> Option<&PermissionPrompt> {
        self.permission_queue.first()
    }

    /// Toggle one option for one `AskUserQuestion` question.
    pub fn toggle_permission_answer(&mut self, question: &str, label: &str, multi: bool) {
        let selected = self
            .permission_answers
            .entry(question.to_owned())
            .or_default();
        if multi {
            if let Some(index) = selected.iter().position(|value| value == label) {
                selected.remove(index);
            } else {
                selected.push(label.to_owned());
            }
        } else if selected.len() == 1 && selected[0] == label {
            selected.clear();
        } else {
            *selected = vec![label.to_owned()];
        }
    }

    /// Flatten draft answers into the wire `(question, answer)` pairs.
    pub fn permission_answer_pairs(&self) -> Vec<(String, String)> {
        self.permission_answers
            .iter()
            .flat_map(|(question, answers)| {
                answers
                    .iter()
                    .map(move |answer| (question.clone(), answer.clone()))
            })
            .collect()
    }

    /// Send the user's decision for the front prompt (or `request_id`).
    pub fn respond_permission(
        &mut self,
        request_id: &str,
        decision: PermissionDecision,
        reason: Option<String>,
        answers: Vec<(String, String)>,
    ) {
        self.apply_permission_resolved(request_id);
        bridge::send_body(ClientBody::RespondPermission {
            request_id: request_id.to_owned(),
            decision,
            reason,
            answers,
        });
    }

    /// Forget every session rule for the active chat session.
    pub fn reset_session_approvals(&mut self) {
        if let Some(session_id) = self.active_session_id.clone() {
            bridge::send_body(ClientBody::ClearSessionPermissions { session_id });
        }
    }
}

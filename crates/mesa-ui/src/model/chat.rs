//! Messages, paging, stream merge, sessions and projects, checkpoints.

use super::*;

impl AppModel {
    /// Apply one changed checkpoint row without a full snapshot.
    pub fn apply_checkpoint(&mut self, checkpoint: TurnCheckpointSummary) {
        self.checkpoints
            .retain(|row| row.message_id != checkpoint.message_id);
        self.checkpoints.push(checkpoint);
    }

    /// Show the bounded unified diff of one turn.
    pub fn apply_turn_diff(&mut self, diff: TurnDiff) {
        self.turn_diff = Some(diff);
    }

    /// Look up the checkpoint of one assistant message.
    pub fn checkpoint_for(&self, message_id: &str) -> Option<&TurnCheckpointSummary> {
        self.checkpoints
            .iter()
            .find(|row| row.message_id == message_id)
    }

    /// Sessions belonging to the active project, or general chats when none.
    pub fn visible_sessions(&self) -> Vec<SessionSummary> {
        self.sessions
            .iter()
            .filter(|session| session.project_id.as_deref() == self.active_project_id.as_deref())
            .cloned()
            .collect()
    }

    /// Switch the active project. A chat belongs to one project for life, so
    /// an open chat of another project is closed: the next message starts a
    /// new chat in the new project.
    pub fn switch_project(&self, project_id: &str) {
        let current = self.active_project_id.as_deref().unwrap_or("");
        if current == project_id {
            return;
        }
        bridge::send_body(ClientBody::SelectProject {
            project_id: project_id.to_owned(),
        });
        bridge::send_body(ClientBody::SelectSession {
            session_id: String::new(),
        });
    }

    /// Display name of the selected project, or "General".
    pub fn active_project_name(&self) -> String {
        self.projects
            .iter()
            .find(|project| Some(project.id.as_str()) == self.active_project_id.as_deref())
            .map(|project| project.name.clone())
            .unwrap_or_else(|| "General".to_owned())
    }

    /// Add a freshly persisted turn, ignoring duplicates and inactive sessions.
    pub fn apply_created(&mut self, msg: ChatMessage) {
        if self.active_session_id.as_deref() != Some(msg.session_id.as_str()) {
            return;
        }
        if self.messages.iter().any(|view| view.msg.id == msg.id) {
            return;
        }
        self.messages.push(message_view(msg));
    }

    /// Apply the final lifecycle event and flush any partial markdown
    /// tail. The finished turn's live stream entry (already removed from
    /// `ActiveStreamState` by the caller) is folded into the static view
    /// first, so deltas that only ever touched the stream signal land
    /// here exactly once.
    pub fn apply_finished(&mut self, finished: StreamFinished, stream: Option<&StreamingMessage>) {
        for view in &mut self.messages {
            if view.msg.id == finished.message_id && view.msg.session_id == finished.session_id {
                let live = stream.filter(|entry| {
                    entry.session_id == finished.session_id
                        && entry.status == MessageStatus::Streaming
                });
                if let Some(entry) = live {
                    view.msg.content.clone_from(&entry.content);
                    view.msg.thinking.clone_from(&entry.thinking);
                    view.msg.tool_trace.clone_from(&entry.tool_trace);
                    view.live_trace = None;
                    view.msg.thinking_steps.clone_from(&entry.thinking_steps);
                    view.tool_marks.clone_from(&entry.tool_marks);
                    view.doc = entry.doc.clone();
                }
                view.msg.status = finished.status;
                view.msg.error_text = finished.error_text;
                view.msg.input_tokens = finished.input_tokens;
                view.msg.output_tokens = finished.output_tokens;
                if let Some(cached) = finished.cached_input_tokens {
                    view.msg.cached_input_tokens = cached;
                }
                if let Some(thinking) = finished.thinking_tokens {
                    view.msg.thinking_tokens = thinking;
                }
                if let Some(vision) = finished.vision_images {
                    view.msg.vision_images = vision;
                }
                view.msg.usage_cost_micro_usd = finished.usage_cost_micro_usd;
                view.msg.usage_billing = finished.usage_billing;
                view.tool_capped = finished.capped;
                view.doc.finish();
                return;
            }
        }
    }

    pub(super) fn upsert_session_row(&mut self, row: SessionSummary) {
        if let Some(existing) = self.sessions.iter_mut().find(|item| item.id == row.id) {
            *existing = row;
        } else {
            self.sessions.insert(0, row);
        }
    }

    pub(super) fn upsert_project_row(&mut self, project: ProjectSummary) {
        if let Some(existing) = self.projects.iter_mut().find(|item| item.id == project.id) {
            *existing = project;
        } else {
            self.projects.push(project);
        }
    }

    /// Arm a jump to `message_id` in `session_id` (drawer search hits).
    pub fn jump_to_message(&mut self, session_id: &str, message_id: &str) {
        self.scroll_target = Some((session_id.to_owned(), message_id.to_owned()));
    }

    /// Prepend a page of older messages for replay in the active session.
    pub fn apply_page(&mut self, page: MessagePage) {
        if self.active_session_id.as_deref() != Some(page.session_id.as_str()) {
            return;
        }
        self.has_more = page.has_more;
        // One pass over the loaded rows: a page row already present keeps
        // the loaded copy (overlap), every other row is prepended.
        let mut older: Vec<MessageView> = {
            let loaded: HashSet<&str> = self
                .messages
                .iter()
                .map(|view| view.msg.id.as_str())
                .collect();
            page.messages
                .into_iter()
                .filter(|msg| !loaded.contains(msg.id.as_str()))
                .map(message_view)
                .collect()
        };
        if older.is_empty() {
            return;
        }
        older.extend(std::mem::take(&mut self.messages));
        self.messages = older;
    }

    /// Whether any visible turn is still streaming.
    pub fn is_generating(&self) -> bool {
        self.messages
            .iter()
            .any(|view| view.msg.status == MessageStatus::Streaming)
            || self.running_sectioned_run_id().is_some()
            || self.running_table_run_id().is_some()
    }

    /// Id of a live Orchestrator run in the active session, if any.
    pub fn running_sectioned_run_id(&self) -> Option<String> {
        use mesa_proto::SectionedRunStatus::{AwaitingApproval, Merging, Running};
        let id = self.active_session_id.as_deref()?;
        self.sectioned_runs
            .iter()
            .find(|run| {
                run.session_id == id && matches!(run.status, Running | Merging | AwaitingApproval)
            })
            .map(|run| run.id.clone())
    }

    /// Id of a live Table Mode run in the active session, if any.
    pub fn running_table_run_id(&self) -> Option<String> {
        use mesa_proto::TableRunStatus::{CrossCritique, Running, Synthesizing};
        let id = self.active_session_id.as_deref()?;
        self.table_runs
            .iter()
            .find(|run| {
                run.session_id == id && matches!(run.status, Running | CrossCritique | Synthesizing)
            })
            .map(|run| run.id.clone())
    }

    pub fn active_session(&self) -> Option<&SessionSummary> {
        let id = self.active_session_id.as_deref()?;
        self.sessions.iter().find(|session| session.id == id)
    }
}

//! Saved workflows: remember what worked, and do it again.

use crate::conv_writer::ConvCmd;
use crate::session::assistant_ops::AssistantLifecycleState;
use mesa_proto::DaemonBody;

impl super::Session {
    /// Emit the persisted saved-workflow list plus whether the last trace is saveable.
    pub(super) async fn emit_assistant_workflows(&self) {
        self.emit(DaemonBody::AssistantWorkflows(
            self.assistant.workflows.clone(),
        ))
        .await;
        self.emit(DaemonBody::AssistantWorkflowSaveable(
            !self.assistant.last_trace.is_empty(),
        ))
        .await;
    }

    /// Explicitly save the last completed task trace as a named workflow.
    pub(super) async fn save_last_assistant_workflow(&mut self, requested_name: String) {
        let steps = mesa_core::assistant::distill_trace(&self.assistant.last_trace);
        if steps.is_empty() {
            self.emit_assistant_transcript(
                "assistant",
                "There is no recent workflow to remember yet. Run a task first, then say \"remember this workflow\".".to_owned(),
                true,
            )
            .await;
            return;
        }
        let name = if requested_name.trim().is_empty() {
            mesa_core::assistant::default_workflow_name(&self.assistant.last_task, &steps)
        } else {
            requested_name.trim().to_owned()
        };
        let now = mesa_core::now_ms() as i64;
        let wf = mesa_proto::AssistantWorkflowInfo {
            id: mesa_core::new_id("wf"),
            name: name.clone(),
            trigger_text: self.assistant.last_task.clone(),
            steps,
            use_count: 0,
            created_at_ms: now,
            updated_at_ms: now,
        };
        let step_count = wf.steps.len();
        self.conv(ConvCmd::UpsertAssistantWorkflow(wf.clone()));
        self.assistant.workflows.insert(0, wf);
        self.emit_assistant_workflows().await;
        self.emit_assistant_transcript(
            "assistant",
            format!("Saved workflow \"{name}\" ({step_count} steps)."),
            true,
        )
        .await;
    }

    /// Rename one saved workflow.
    pub(super) async fn rename_assistant_workflow(&mut self, id: String, name: String) {
        let trimmed = name.trim().to_owned();
        if trimmed.is_empty() {
            return;
        }
        let now = mesa_core::now_ms() as i64;
        self.conv(ConvCmd::RenameAssistantWorkflow {
            id: id.clone(),
            name: trimmed.clone(),
            now_ms: now,
        });
        if let Some(wf) = self.assistant.workflows.iter_mut().find(|w| w.id == id) {
            wf.name = trimmed;
            wf.updated_at_ms = now;
        }
        self.emit_assistant_workflows().await;
    }

    /// Delete one saved workflow.
    pub(super) async fn delete_assistant_workflow(&mut self, id: String) {
        self.conv(ConvCmd::DeleteAssistantWorkflow { id: id.clone() });
        self.assistant.workflows.retain(|w| w.id != id);
        self.emit_assistant_workflows().await;
    }

    /// Execute a matched saved workflow using hybrid replay: deterministic
    /// steps (`open`, `key`, `tap_label`) run directly with zero LLM calls,
    /// and dynamic `act_goal` steps are handed as compact focused prompts.
    pub(super) async fn run_saved_workflow(&mut self, wf: mesa_proto::AssistantWorkflowInfo) {
        let now = mesa_core::now_ms() as i64;
        self.conv(ConvCmd::BumpAssistantWorkflowUse {
            id: wf.id.clone(),
            now_ms: now,
        });
        if let Some(entry) = self.assistant.workflows.iter_mut().find(|w| w.id == wf.id) {
            entry.use_count = entry.use_count.saturating_add(1);
            entry.updated_at_ms = now;
        }
        let count = wf.steps.len();
        self.emit_assistant_transcript(
            "system",
            format!("Replaying workflow \"{}\" ({count} steps)", wf.name),
            true,
        )
        .await;
        // Build a compact deterministic-first step plan for the active backend.
        let mut plan_lines = Vec::new();
        let mut all_instant = true;
        for step in &wf.steps {
            match step.kind.as_str() {
                "open" => plan_lines.push(format!("open {}", step.value)),
                "key" => plan_lines.push(format!("key {}", step.value)),
                "tap_label" => plan_lines.push(format!("tap @\"{}\"", step.value)),
                _ => {
                    all_instant = false;
                    plan_lines.push(step.value.clone());
                }
            }
        }
        if all_instant {
            for line in plan_lines {
                if let Some(live) = self.assistant.live.as_ref() {
                    live.type_text(line);
                } else {
                    let _ = self.assistant.enqueue_task(format!("/{line}"));
                }
            }
        } else {
            let prompt = format!(
                "Follow saved workflow \"{}\":\n{}",
                wf.name,
                plan_lines
                    .iter()
                    .enumerate()
                    .map(|(i, s)| format!("{}. {s}", i + 1))
                    .collect::<Vec<_>>()
                    .join("\n")
            );
            if let Some(live) = self.assistant.live.as_ref() {
                live.type_text(prompt);
            } else {
                let _ = self.assistant.enqueue_task(prompt);
            }
        }
        self.assistant
            .transition(AssistantLifecycleState::Thinking, Some(String::new()), None);
        self.emit_assistant_status().await;
    }
}

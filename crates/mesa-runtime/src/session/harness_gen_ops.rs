//! Headless harness turns wired into the normal assistant turn lifecycle.
//!
//! Both CLIs run as native ARM64 binaries inside the Ubuntu PRoot guest. Mesa
//! only relays their NDJSON deltas; it implements no tool loop of its own.

use mesa_proto::{
    ChatMessage, HarnessId, HarnessState, MessageRole, MessageStatus, SectionedRunSummary,
    ThinkingLevel,
};
use tokio::sync::oneshot;

use super::Session;
use crate::attachments::{guest_path_for, AttachmentKind, StagedAttachment};
use crate::conv_writer::ConvCmd;
use crate::harness::{self, HarnessRun};

fn index(id: HarnessId) -> usize {
    match id {
        HarnessId::Agy => 0,
        HarnessId::Claude => 1,
        HarnessId::Deepseek => 2,
    }
}

fn label(id: HarnessId) -> &'static str {
    match id {
        HarnessId::Agy => "Antigravity CLI",
        HarnessId::Claude => "Claude Code",
        HarnessId::Deepseek => "DeepSeek CLI (dsh)",
    }
}

fn harness_source_prefix(id: HarnessId) -> &'static str {
    match id {
        HarnessId::Agy => "Antigravity",
        HarnessId::Claude => "Claude",
        HarnessId::Deepseek => "DeepSeek",
    }
}

fn harness_effort(id: HarnessId, thinking: ThinkingLevel) -> Option<String> {
    if id == HarnessId::Claude {
        harness::claude_effort_value(thinking).map(str::to_owned)
    } else {
        None
    }
}

impl Session {
    /// Effort flag for a harness run outside the composer (Orchestrator
    /// sections, Table seats): reuse the chat session's persisted level.
    pub(super) async fn session_harness_effort(
        &self,
        id: HarnessId,
        session_id: &str,
    ) -> Option<String> {
        if id != HarnessId::Claude {
            return None;
        }
        let level = self.get_session(session_id).await?.thinking_level;
        harness_effort(id, level)
    }

    /// Begin one harness turn after the placeholder row is already inserted.
    #[allow(clippy::too_many_arguments)]
    pub(super) async fn on_send_harness_message(
        &mut self,
        session_id: &str,
        assistant_id: &str,
        provider_id: &str,
        model_id: &str,
        thinking: ThinkingLevel,
        text: &str,
    ) {
        let Some(harness) = HarnessId::parse(provider_id) else {
            return;
        };
        // Chips claimed for this turn must not leak into the next one.
        let attachments = std::mem::take(&mut self.pending_turn_attachments);
        let footer = self.attachment_footer(&attachments).await;
        let mut prompt = text.to_owned();
        if !footer.is_empty() {
            prompt.push_str("\n\n");
            prompt.push_str(&footer);
        }
        let info = &self.harnesses[index(harness)];
        let not_installed =
            !info.accepts_turns() && (!info.installed || info.state == HarnessState::NotInstalled);
        if !info.accepts_turns() {
            let error = if not_installed {
                format!(
                    "{} is not installed. Open Providers & Models to install it.",
                    label(harness)
                )
            } else {
                format!("{} is still setting up. Try again shortly.", label(harness))
            };
            self.fail_without_key(assistant_id, session_id, error).await;
            return;
        }
        if harness == HarnessId::Deepseek {
            // The key reaches the guest only through the mode-0600
            // credentials file, refreshed from the vault for this turn.
            self.apply_deepseek_credentials();
        }
        let prefs = self.harness_prefs.get(harness).clone();
        // Both CLIs persist an opaque conversation/session id: agy sends it in
        // `init`/`result`, Claude in `system`/`result`. Resume on follow-ups.
        // When starting a fresh CLI session in an existing chat (e.g. after
        // switching models or from Orchestrator/API mode), prepend a bounded
        // transcript of the prior messages and runs so context is preserved.
        let resume = self.cli_session_id(session_id, harness).await;
        if resume.is_none() {
            let handoff = self
                .prior_chat_context(session_id, provider_id, Some(assistant_id), Some(text))
                .await;
            if !handoff.is_empty() {
                prompt = format!("{handoff}\n\n[Current message]\n{prompt}");
            }
        }
        let active_proj = self.active_project_id().await;
        let guest_cwd = if let Some(draft_root) = active_proj
            .as_deref()
            .and_then(|id| self.ui_draft.active_guest_root_for(id))
        {
            Some(format!("/workspace/{draft_root}"))
        } else {
            self.active_project_dir()
                .await
                .map(|dir| format!("/workspace/{dir}"))
        };
        let Some(launcher) = self.shared.launcher() else {
            self.fail_without_key(
                assistant_id,
                session_id,
                "Shell launcher unavailable".to_owned(),
            )
            .await;
            return;
        };
        let model = selected_harness_model(model_id, &prefs.model_override);
        let checkpoint = self.begin_checkpoint(assistant_id).await;
        let token = self.insert_live_gen(assistant_id, session_id, provider_id, &model);
        if let Some(gen) = self.gens.get_mut(assistant_id) {
            gen.prompt_hint = text.to_owned();
            gen.checkpoint = checkpoint;
        }
        let read_only = self.section.settings.enabled && self.section.settings.read_only;
        let plan_mode = read_only
            || crate::harness::effective_perm_mode(&prefs.permission_mode, false)
                == Some(crate::harness::PermMode::Plan);
        let permission_tx = if harness == HarnessId::Claude
            && crate::harness::effective_perm_mode(&prefs.permission_mode, read_only)
                != Some(crate::harness::PermMode::Auto)
        {
            Some(self.permission_tx())
        } else {
            None
        };
        let model_label = selected_harness_model(model_id, &prefs.model_override);
        // Quick / General chats (`guest_cwd == None`) never mount `/workspace`
        // so they cannot access any project directory.
        let workspace = guest_cwd.as_ref().map(|_| self.shared.workspace_root());
        let run = HarnessRun {
            id: harness,
            message_id: assistant_id.to_owned(),
            token,
            events: self.gen_tx.clone(),
            launcher,
            workspace,
            guest_cwd,
            prompt,
            model: model_label.clone(),
            permission_mode: prefs.permission_mode,
            // Global Orchestrator safety switch: forces plan-equivalent flags.
            read_only,
            resume,
            extra_env: crate::git::github_env(self.shared.provider_key("git_pat").as_deref()),
            permission_tx,
            chat_session_id: session_id.to_owned(),
            source_label: format!("{} · {model_label}", harness_source_prefix(harness)),
            plan_mode,
            effort: harness_effort(harness, thinking),
        };
        tokio::spawn(harness::run(run));
    }

    /// Reference staged chips by guest path; the CLI reads them itself.
    async fn attachment_footer(&self, attachments: &[StagedAttachment]) -> String {
        if attachments.is_empty() {
            return String::new();
        }
        let project = self.active_project_dir().await.unwrap_or_default();
        let mut lines = vec!["[Attached files]".to_owned()];
        for item in attachments {
            let relative = crate::attachments::attachment_relative(&item.local_path);
            lines.push(format!(
                "- {} ({}, {}): {}",
                item.name,
                item.kind,
                item.mime,
                guest_path_for(&project, &relative)
            ));
        }
        if attachments
            .iter()
            .any(|item| item.kind == AttachmentKind::Video)
        {
            lines.push(VIDEO_HINT.to_owned());
        }
        lines.join("\n")
    }

    /// Read the persisted CLI id used for Claude's `--resume` or agy's
    /// `--conversation` on a follow-up turn in the same chat session.
    async fn cli_session_id(&self, session_id: &str, harness: HarnessId) -> Option<String> {
        let (reply, receiver) = oneshot::channel();
        self.conv(ConvCmd::GetHarnessSession {
            session_id: session_id.to_owned(),
            harness: harness.as_str().to_owned(),
            reply,
        });
        receiver.await.ok().and_then(|result| result.ok()).flatten()
    }

    /// Bounded transcript of recent chat messages and Orchestrator runs in
    /// `session_id`, used when switching models or modes inside the same chat.
    pub(super) async fn prior_chat_context(
        &self,
        session_id: &str,
        provider_id: &str,
        skip_assistant_id: Option<&str>,
        skip_latest_user: Option<&str>,
    ) -> String {
        let ctx = self.load_generation_context(session_id, provider_id).await;
        let runs = self.load_session_runs(session_id).await;
        format_chat_handoff(&ctx.history, &runs, skip_assistant_id, skip_latest_user)
    }
}

/// Format up to 12 recent messages and 3 recent Orchestrator runs into a
/// bounded handoff block (~10 KiB max) for cross-model / cross-mode turns.
pub(crate) fn format_chat_handoff(
    messages: &[ChatMessage],
    runs: &[SectionedRunSummary],
    skip_assistant_id: Option<&str>,
    skip_latest_user: Option<&str>,
) -> String {
    const MAX_MESSAGES: usize = 12;
    const MAX_RUNS: usize = 3;
    const MAX_ITEM_CHARS: usize = 1_200;
    const MAX_TOTAL_CHARS: usize = 10_000;

    let mut filtered: Vec<&ChatMessage> = messages
        .iter()
        .filter(|m| {
            skip_assistant_id != Some(m.id.as_str())
                && m.status != MessageStatus::Streaming
                && !m.content.trim().is_empty()
        })
        .collect();
    // Drop the just-inserted current user message so it isn't duplicated.
    if let Some(current) = skip_latest_user.map(str::trim).filter(|s| !s.is_empty()) {
        if filtered
            .last()
            .is_some_and(|m| m.role == MessageRole::User && m.content.trim() == current)
        {
            filtered.pop();
        }
    }
    let start = filtered.len().saturating_sub(MAX_MESSAGES);
    let mut parts: Vec<String> = Vec::new();
    for msg in &filtered[start..] {
        let role = match msg.role {
            MessageRole::User => "User",
            MessageRole::Assistant => "Assistant",
            MessageRole::System => "System",
        };
        let body: String = msg.content.trim().chars().take(MAX_ITEM_CHARS).collect();
        parts.push(format!("{role}: {body}"));
    }
    let run_start = runs.len().saturating_sub(MAX_RUNS);
    for run in &runs[run_start..] {
        let prompt: String = run.prompt.trim().chars().take(400).collect();
        let output: String = run
            .merged_output
            .trim()
            .chars()
            .take(MAX_ITEM_CHARS)
            .collect();
        if prompt.is_empty() && output.is_empty() {
            continue;
        }
        parts.push(format!(
            "Orchestrator ({}):\nUser: {prompt}\nResult: {output}",
            run.status.as_str()
        ));
    }
    if parts.is_empty() {
        return String::new();
    }
    let mut out = String::from("[Previous conversation in this chat]\n");
    for part in parts {
        if out.len() + part.len() + 2 > MAX_TOTAL_CHARS {
            break;
        }
        out.push_str(&part);
        out.push_str("\n\n");
    }
    out.trim_end().to_owned()
}

/// Footer guidance so any CLI agent can see video motion through still frames.
const VIDEO_HINT: &str = "Videos are pre-sampled into the evenly spaced `-frame-NN.jpg` \
     keyframes listed above: open them in order to follow motion, animation and UI changes. \
     If none are listed, sample frames yourself, e.g. \
     `ffmpeg -i <video> -vf fps=2,scale=768:-2 /tmp/frames/%02d.jpg` (create /tmp/frames first).";

/// Exact `--model` slug for one harness turn.
///
/// A selected discovered slug always reaches the CLI verbatim; `default` (or an
/// empty pick) falls back to the saved override, and only an empty result omits
/// `--model` so the CLI keeps its own default.
pub(crate) fn selected_harness_model(model_id: &str, override_model: &str) -> String {
    match model_id.trim() {
        "" | "default" => override_model.trim().to_owned(),
        picked => picked.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use mesa_proto::{
        ChatMessage, MessageRole, MessageStatus, SectionedRunStatus, SectionedRunSummary,
    };

    use super::{format_chat_handoff, selected_harness_model};

    #[test]
    fn discovered_slugs_reach_the_cli_verbatim() {
        for slug in [
            "gemini-4-neon-xhigh",
            "claude-opus-5-5-high",
            "gemini-pro-orchestrator",
        ] {
            assert_eq!(selected_harness_model(slug, ""), slug);
        }
        let padded = selected_harness_model(" gemini-4-carbon-low ", "sonnet");
        assert_eq!(padded, "gemini-4-carbon-low");
    }

    #[test]
    fn explicit_default_falls_back_to_the_saved_override() {
        assert_eq!(selected_harness_model("default", ""), "");
        assert_eq!(selected_harness_model("", ""), "");
        assert_eq!(selected_harness_model("default", "sonnet"), "sonnet");
        assert_eq!(selected_harness_model("default", "  "), "");
    }

    fn test_message(id: &str, role: MessageRole, content: &str) -> ChatMessage {
        ChatMessage {
            id: id.to_owned(),
            session_id: "s1".to_owned(),
            role,
            content: content.to_owned(),
            thinking: String::new(),
            status: MessageStatus::Complete,
            error_text: None,
            input_tokens: None,
            output_tokens: None,
            created_at_ms: 0,
            attachment_names: Vec::new(),
            tool_trace: Vec::new(),
            thinking_steps: Vec::new(),
            cached_input_tokens: 0,
            thinking_tokens: 0,
            vision_images: 0,
            usage_cost_micro_usd: 0,
            usage_billing: String::new(),
        }
    }

    #[test]
    fn chat_handoff_includes_prior_messages_and_runs_without_duplicating_current() {
        let messages = vec![
            test_message("m1", MessageRole::User, "Check the CSS"),
            test_message("m2", MessageRole::Assistant, "Found the stutter."),
            test_message("m3", MessageRole::User, "Now fix it"),
        ];
        let runs = vec![SectionedRunSummary {
            id: "r1".to_owned(),
            prompt: "Plan the fix".to_owned(),
            status: SectionedRunStatus::Completed,
            merged_output: "Step 1: edit mesa.css".to_owned(),
            ..SectionedRunSummary::default()
        }];
        let handoff = format_chat_handoff(&messages, &runs, Some("m4"), Some("Now fix it"));
        assert!(handoff.contains("User: Check the CSS"));
        assert!(handoff.contains("Assistant: Found the stutter."));
        assert!(!handoff.contains("Now fix it"));
        assert!(handoff.contains("Orchestrator (completed):"));
        assert!(handoff.contains("Step 1: edit mesa.css"));
    }
}

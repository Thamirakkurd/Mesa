//! Headless harness turns wired into the normal assistant turn lifecycle.
//!
//! Both CLIs run as native ARM64 binaries inside the Ubuntu PRoot guest. Mesa
//! only relays their NDJSON deltas; it implements no tool loop of its own.

use mesa_proto::{HarnessId, HarnessState, ThinkingLevel};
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

impl Session {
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
        let resume = self.cli_session_id(session_id, harness).await;
        let guest_cwd = self
            .active_project_dir()
            .await
            .map(|dir| format!("/workspace/{dir}"));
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
        let source_prefix = match harness {
            HarnessId::Agy => "Antigravity",
            HarnessId::Claude => "Claude",
            HarnessId::Deepseek => "DeepSeek",
        };
        let effort = if harness == HarnessId::Claude {
            harness::claude_effort_value(thinking).map(str::to_owned)
        } else {
            None
        };
        let run = HarnessRun {
            id: harness,
            message_id: assistant_id.to_owned(),
            token,
            events: self.gen_tx.clone(),
            launcher,
            workspace: Some(self.shared.workspace_root()),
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
            source_label: format!("{source_prefix} · {model_label}"),
            plan_mode,
            effort,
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
    use super::selected_harness_model;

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
}

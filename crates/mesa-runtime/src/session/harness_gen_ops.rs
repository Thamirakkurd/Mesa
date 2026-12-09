//! Headless harness turns wired into the normal assistant turn lifecycle.
//!
//! Both CLIs run as native ARM64 binaries inside the Ubuntu PRoot guest. Mesa
//! only relays their NDJSON deltas; it implements no tool loop of its own.

use mesa_proto::{HarnessId, HarnessState};
use tokio::sync::oneshot;

use super::Session;
use crate::conv_writer::ConvCmd;
use crate::harness::{self, HarnessRun};

fn index(id: HarnessId) -> usize {
    match id {
        HarnessId::Agy => 0,
        HarnessId::Claude => 1,
    }
}

fn label(id: HarnessId) -> &'static str {
    match id {
        HarnessId::Agy => "Antigravity CLI",
        HarnessId::Claude => "Claude Code",
    }
}

impl Session {
    /// Begin one harness turn after the placeholder row is already inserted.
    pub(super) async fn on_send_harness_message(
        &mut self,
        session_id: &str,
        assistant_id: &str,
        provider_id: &str,
        model_id: &str,
        text: &str,
    ) {
        let Some(harness) = HarnessId::parse(provider_id) else {
            return;
        };
        let info = &self.harnesses[index(harness)];
        if !info.accepts_turns() {
            let error = if !info.installed || info.state == HarnessState::NotInstalled {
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
        let token = self.insert_live_gen(assistant_id, session_id, provider_id);
        let run = HarnessRun {
            id: harness,
            message_id: assistant_id.to_owned(),
            token,
            events: self.gen_tx.clone(),
            launcher,
            workspace: Some(self.shared.workspace_root()),
            guest_cwd,
            prompt: text.to_owned(),
            model,
            permission_mode: prefs.permission_mode,
            resume,
        };
        tokio::spawn(harness::run(run));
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

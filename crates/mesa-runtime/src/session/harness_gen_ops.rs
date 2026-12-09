//! Headless harness turns wired into the normal assistant turn lifecycle.
//!
//! Both CLIs run as native ARM64 binaries inside the Ubuntu PRoot guest. Mesa
//! only relays their NDJSON deltas; it implements no tool loop of its own.

use mesa_proto::{HarnessId, HarnessState, AUTH_REQUIRED_PREFIX};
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
        let state = self.harnesses[index(harness)].state;
        if state != HarnessState::Ready {
            let error = match state {
                HarnessState::NotInstalled => format!(
                    "{} is not installed. Open Providers & Models to install it.",
                    label(harness)
                ),
                HarnessState::Installing | HarnessState::SigningIn => {
                    format!("{} is still setting up. Try again shortly.", label(harness))
                }
                _ => format!(
                    "{}{} Sign in to {} in Providers & Models.",
                    AUTH_REQUIRED_PREFIX,
                    harness.as_str(),
                    label(harness)
                ),
            };
            self.fail_without_key(assistant_id, session_id, error).await;
            return;
        }
        let prefs = self.harness_prefs.get(harness).clone();
        let resume = if harness == HarnessId::Claude {
            self.cli_session_id(session_id, harness).await
        } else {
            None
        };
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
        let model = match model_id.trim() {
            "" | "default" => prefs.model_override,
            picked => picked.to_owned(),
        };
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

    /// Read the persisted CLI session id used for `--resume`.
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

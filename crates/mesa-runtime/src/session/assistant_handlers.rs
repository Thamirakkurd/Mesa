//! Assistant (Skydive) client commands.
//!
//! The session owns the settings and status; a running planner lives in its own
//! task and is reached only through its [`CancellationToken`] and the pending
//! confirmation channel.

use crate::conv_writer::ConvCmd;
use crate::session::assistant_ops::{AssistantActor, SETTINGS_KEY};
use tokio::sync::oneshot;

use mesa_proto::{AssistantBackendKind, AssistantMode, AssistantSettings, ClientBody, DaemonBody};

impl super::Session {
    /// Route every assistant command.
    pub(super) async fn on_assistant_command(&mut self, command: ClientBody) {
        match command {
            ClientBody::StartAssistant {
                mode,
                backend,
                prompt,
            } => {
                self.start_assistant(mode, backend, prompt).await;
            }
            ClientBody::StopAssistant => {
                self.stop_assistant().await;
            }
            ClientBody::AssistantSendText { text } => {
                self.send_assistant_text(text).await;
            }
            ClientBody::AssistantConfirmReply {
                confirm_id,
                approved,
            } => {
                self.answer_assistant_confirm(&confirm_id, approved).await;
            }
            ClientBody::SetAssistantSettings(settings) => {
                self.set_assistant_settings(settings).await;
            }
            ClientBody::AcceptAssistantDisclosure { providers } => {
                self.accept_assistant_disclosure(providers).await;
            }
            _ => log::warn!("assistant handler received a non-assistant command"),
        }
    }

    /// Load persisted settings once on cold start.
    pub(super) async fn load_assistant_settings(&mut self) {
        let (reply, receiver) = oneshot::channel();
        self.conv(ConvCmd::GetMeta {
            key: SETTINGS_KEY.to_owned(),
            reply,
        });
        match receiver.await {
            Ok(Ok(value)) => {
                self.assistant.settings = AssistantActor::settings_from_json(value.as_deref());
            }
            Ok(Err(err)) => log::error!("assistant settings load failed: {err}"),
            Err(_) => log::error!("assistant settings receiver was dropped"),
        }
        self.assistant.status.mode = self.assistant.settings.mode;
        self.assistant.status.backend = self.assistant.settings.backend;
    }

    /// Emit the current assistant state.
    async fn emit_assistant_status(&self) {
        self.emit(DaemonBody::AssistantStatus(self.assistant.status.clone()))
            .await;
    }

    /// Start a run, after the disclosure gate.
    pub(super) async fn start_assistant(
        &mut self,
        mode: AssistantMode,
        backend: AssistantBackendKind,
        prompt: String,
    ) {
        if let Err(refusal) = self.assistant.check_disclosure(backend) {
            self.assistant.status.error = refusal.message();
            self.assistant.status.running = false;
            self.emit_assistant_status().await;
            return;
        }
        if self.assistant.is_running() {
            // A second start replaces the first: stop it cleanly.
            self.stop_assistant().await;
        }
        let cancel = self.assistant.begin(mode, backend);
        self.assistant.status.error.clear();
        self.emit_assistant_status().await;
        self.emit(DaemonBody::AssistantTranscript {
            role: "user".to_owned(),
            text: prompt.clone(),
            final_turn: true,
        })
        .await;
        // The planner task itself is spawned by the assistant runtime; the
        // session only keeps its cancel handle so any Stop can end it.
        crate::assistant::spawn_planner_task(cancel, prompt);
    }

    /// Stop the run, fail-closing any pending confirmation.
    pub(super) async fn stop_assistant(&mut self) {
        let was_running = self.assistant.stop("Paused");
        self.emit(DaemonBody::AssistantDraw(Vec::new())).await;
        if was_running {
            self.emit(DaemonBody::AssistantTranscript {
                role: "assistant".to_owned(),
                text: "Stopped.".to_owned(),
                final_turn: true,
            })
            .await;
        }
        self.emit_assistant_status().await;
    }

    /// Feed typed text to the running assistant.
    async fn send_assistant_text(&mut self, text: String) {
        if !self.assistant.is_running() {
            self.assistant.status.error = "Assistant is not running".to_owned();
            self.emit_assistant_status().await;
            return;
        }
        crate::assistant::send_user_text(text.clone());
        self.emit(DaemonBody::AssistantTranscript {
            role: "user".to_owned(),
            text,
            final_turn: true,
        })
        .await;
    }

    /// Answer a risky-action confirmation.
    pub(super) async fn answer_assistant_confirm(&mut self, confirm_id: &str, approved: bool) {
        match self.assistant.answer_confirm(confirm_id, approved) {
            Some(answer) => {
                self.emit(DaemonBody::AssistantTranscript {
                    role: "system".to_owned(),
                    text: if answer {
                        "Approved".to_owned()
                    } else {
                        "Denied".to_owned()
                    },
                    final_turn: true,
                })
                .await;
            }
            // Unknown or stale id: never approve, never error loudly.
            None => log::debug!("confirmation {confirm_id} is no longer pending"),
        }
    }

    /// Microphone audio from the host shim.
    ///
    /// Dropped unless a run is active: a stopped assistant must never keep the
    /// microphone busy.
    pub(super) async fn on_assistant_audio(&mut self, pcm: Vec<u8>) {
        if !self.assistant.is_running() {
            return;
        }
        crate::assistant::send_audio(pcm);
    }

    /// One MediaProjection frame; pushed into the shared ring.
    pub(super) async fn on_assistant_frame(&mut self, jpeg: Vec<u8>, width: u32, height: u32) {
        if !self.assistant.is_running() {
            return;
        }
        let activity = self.assistant.status.label.clone();
        crate::assistant::push_projection_frame(jpeg, width, height, activity);
    }

    /// Persist and apply new settings.
    async fn set_assistant_settings(&mut self, settings: AssistantSettings) {
        self.assistant.settings = settings;
        self.assistant.status.mode = self.assistant.settings.mode;
        self.assistant.status.backend = self.assistant.settings.backend;
        let json = self.assistant.settings_json();
        self.conv(ConvCmd::SetMeta {
            key: SETTINGS_KEY.to_owned(),
            value: Some(json),
        });
        self.send_app_snapshot().await;
        self.emit_assistant_status().await;
    }

    /// Record an accepted disclosure.
    async fn accept_assistant_disclosure(&mut self, providers: Vec<String>) {
        self.assistant.settings.disclosure_accepted = true;
        self.assistant.settings.disclosed_providers = providers;
        let json = self.assistant.settings_json();
        self.conv(ConvCmd::SetMeta {
            key: SETTINGS_KEY.to_owned(),
            value: Some(json),
        });
        self.send_app_snapshot().await;
    }
}

#[cfg(test)]
mod tests {
    use crate::session::assistant_ops::{AssistantActor, StartRefusal};

    #[test]
    fn disclosure_gate_names_the_missing_vendor() {
        let mut actor = AssistantActor::default();
        actor.settings.disclosure_accepted = true;
        let refusal = actor
            .check_disclosure(mesa_proto::AssistantBackendKind::GeminiLiveDuplex1)
            .expect_err("gated");
        assert_eq!(
            refusal,
            StartRefusal::ProviderNotDisclosed("google".to_owned())
        );
        assert!(refusal.message().contains("google"));
    }
}

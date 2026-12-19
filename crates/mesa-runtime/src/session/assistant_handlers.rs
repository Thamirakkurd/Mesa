//! Assistant (Skydive) client commands.
//!
//! The session owns the settings and status; a running planner lives in its own
//! task and is reached only through its [`CancellationToken`] and the pending
//! confirmation channel.

use crate::assistant::device::{screen_size_from, PilotPlannerDevice};
use crate::assistant::model::ProviderPlannerModel;
use crate::conv_writer::ConvCmd;
use crate::session::assistant_ops::{AssistantActor, SETTINGS_KEY};
use mesa_proto::ShizukuState;
use tokio::sync::oneshot;
use tokio_util::sync::CancellationToken;

use mesa_proto::{
    AssistantBackendKind, AssistantConfirmPrompt, AssistantDrawItem, AssistantMode,
    AssistantSettings, ClientBody, DaemonBody,
};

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
    ///
    /// Besides the wire frame, the host is told directly so the dock and the
    /// tile keep working when no renderer is attached (the same discipline
    /// as the pilot pill).
    async fn emit_assistant_status(&self) {
        let status = &self.assistant.status;
        let payload = format!(
            "{}\t{}\t{}",
            status.label,
            status.mode.label(),
            u8::from(status.running)
        );
        let _ = self
            .shared
            .transport
            .host_request("assistant_status", &payload);
        self.emit(DaemonBody::AssistantStatus(status.clone())).await;
    }

    /// Publish annotations both to the UI and to the host overlay.
    ///
    /// The overlay takes the flat tab-separated lines it paints; the UI takes
    /// the structured items it renders in the sheet.
    pub(super) async fn emit_assistant_draw(&mut self, items: Vec<AssistantDrawItem>) {
        let lines: Vec<String> = items.iter().map(AssistantDrawItem::to_wire_line).collect();
        let _ = self
            .shared
            .transport
            .host_request("assistant_draw", &lines.join("\n"));
        self.emit(DaemonBody::AssistantDraw(items)).await;
    }

    /// Publish the confirmation card to the dock.
    pub(super) async fn emit_assistant_confirm(&mut self, card: Option<AssistantConfirmPrompt>) {
        let payload = card
            .as_ref()
            .map(|card| {
                format!(
                    "{}\t{}\t{}\t{}",
                    card.confirm_id, card.countdown_s, card.summary, card.reason
                )
            })
            .unwrap_or_default();
        let _ = self
            .shared
            .transport
            .host_request("assistant_confirm", &payload);
    }

    /// Spawn the Shizuku capture loop for the current assistant run.
    ///
    /// Any previous loop is cancelled first, so a restart can never leave two
    /// loops (or an orphan) behind. The loop holds its own cancel token, which
    /// `AssistantActor::stop` cancels on every Stop path.
    pub(super) fn start_capture_loop(&mut self) {
        if let Some(previous) = self.assistant.capture_cancel.take() {
            previous.cancel();
        }
        let captures_shizuku = self.assistant.settings.capture_source.captures_shizuku();
        // MediaProjection frames (when fresh) suppress Shizuku polling anyway;
        // without Shizuku as a source there is nothing to spawn.
        if !captures_shizuku || self.shared.pilot().status().state != ShizukuState::Connected {
            return;
        }
        let token = CancellationToken::new();
        let _loop = crate::assistant::capture::spawn_shizuku_capture_loop(
            self.shared.pilot(),
            crate::assistant::projection_ring().clone(),
            std::sync::Arc::new(std::sync::Mutex::new(String::from("assistant"))),
            token.clone(),
        );
        self.assistant.capture_cancel = Some(token);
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
        // Live backends get their key from the provider vault; a missing key
        // is reported instead of silently starting a deaf session.
        if backend != AssistantBackendKind::Planner {
            let vendor = backend.vendor();
            if self.shared.provider_key(vendor).is_none() {
                self.assistant.status.error = format!("No API key for {vendor}");
                self.assistant.status.running = false;
                self.assistant.active_cancel = None;
                self.emit_assistant_status().await;
                return;
            }
        }
        // The planner runs on its own task, driven by the live pilot service.
        let pilot = self.shared.pilot();
        let utterance = prompt.clone();
        match self.planner_model().await {
            Ok((model, width, height)) => {
                // Capture starts only once the run is actually going, and is
                // cancelled by any Stop; a refused start never captures.
                self.start_capture_loop();
                crate::assistant::spawn_planner_task(
                    pilot, mode, cancel, utterance, model, width, height,
                );
            }
            Err(err) => {
                self.assistant.status.error = err;
                self.assistant.status.running = false;
                self.assistant.active_cancel = None;
                self.emit_assistant_status().await;
            }
        }
    }

    /// Build the planner model from the active chat provider.
    ///
    /// Returns the model plus the screen size, or an error naming what is
    /// missing (no chat session, no key, unreadable screen).
    async fn planner_model(
        &mut self,
    ) -> Result<(Box<dyn crate::assistant::planner::PlannerModel>, i32, i32), String> {
        // The most recent in-flight turn names the provider/model to reuse.
        let (provider_id, model_id) = self
            .gens
            .values()
            .max_by_key(|gen| gen.generation_id)
            .map(|gen| (gen.provider_id.clone(), gen.model_id.clone()))
            .ok_or_else(|| {
                "Send a chat message once so the assistant knows which model to use".to_owned()
            })?;
        if !self.shared.has_provider_key(&provider_id) {
            return Err(format!("No API key set for {provider_id}"));
        }
        let api_key = self.shared.provider_key(&provider_id).unwrap_or_default();
        let provider = self
            .load_provider_config(&provider_id)
            .await
            .ok_or_else(|| format!("Unknown provider {provider_id}"))?;
        let request = crate::provider::GenerationRequest {
            provider_id,
            base_url: provider.base_url,
            api_key,
            model: model_id,
            thinking: mesa_core::ThinkingLevel::Off,
            turns: Vec::new(),
            session_id: String::new(),
            extra_headers: Vec::new(),
            attachments: Vec::new(),
            tool_set: None,
            auto_continue_limit: 1,
            quota: self.quota_settings.clone(),
        };
        let (adapter, routed) = crate::provider::resolve_adapter(&request)
            .ok_or_else(|| "Unknown provider for the assistant".to_owned())?;
        // Tiers 2/3 reuse the same routed request; without a key they stay off.
        if let Some(grounding) =
            crate::assistant::grounding::ProviderGroundingClient::from_request(routed.clone())
        {
            self.assistant
                .grounder
                .set_grounding(Some(std::sync::Arc::new(grounding)));
        }
        let device = PilotPlannerDevice::new(self.shared.pilot());
        let elements = device.read_screen_elements().await;
        let (width, height) = screen_size_from(&elements);
        if width <= 0 || height <= 0 {
            return Err("Cannot read the screen size".to_owned());
        }
        Ok((
            Box::new(ProviderPlannerModel::new(adapter, routed)),
            width,
            height,
        ))
    }

    /// Stop the run, fail-closing any pending confirmation.
    pub(super) async fn stop_assistant(&mut self) {
        let was_running = self.assistant.stop("Paused");
        // Every Stop surface (button, tile, spoken stop) lands here: clear the
        // annotations and the confirmation card on the overlay too, not just
        // in the UI stream.
        self.emit_assistant_draw(Vec::new()).await;
        self.emit_assistant_confirm(None).await;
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
        // A planner-task confirmation is parked in the registry; an
        // actor-side one lives in `pending_confirm`. Try the registry first.
        if crate::assistant::resolve_confirm(confirm_id, approved) {
            self.emit(DaemonBody::AssistantTranscript {
                role: "system".to_owned(),
                text: if approved {
                    "Approved".to_owned()
                } else {
                    "Denied".to_owned()
                },
                final_turn: true,
            })
            .await;
            return;
        }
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

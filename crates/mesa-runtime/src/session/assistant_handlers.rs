//! Assistant (Skydive) client commands.
//!
//! The session owns the settings and status; a running planner lives in its own
//! task and is reached only through its [`CancellationToken`] and the pending
//! confirmation channel.

use crate::assistant::device::{screen_size_from, PilotPlannerDevice};
use crate::assistant::live::agent::AgentAction;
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

/// One thing the live agent produced.
///
/// Audio is the only high-rate variant: it is base64 because the host
/// channel is String-only (raw bytes would be corrupted by UTF-16), and
/// the Kotlin shim decodes it before queueing playback.
pub enum LiveAction {
    /// Play this audio now (24 kHz PCM16).
    Audio(Vec<u8>),
    /// Drop queued audio (barge-in, stop, spoken stop).
    FlushAudio,
    /// Show this text in the transcript.
    Transcript { role: &'static str, text: String },
    /// The user said stop.
    SpokenStop,
}

impl From<AgentAction> for LiveAction {
    fn from(action: AgentAction) -> Self {
        match action {
            AgentAction::Audio(pcm) => Self::Audio(pcm),
            AgentAction::FlushAudio => Self::FlushAudio,
            AgentAction::Transcript { role, text } => Self::Transcript { role, text },
            // Tool results already went back to the model inside the agent.
            AgentAction::ToolResult { .. } => Self::Transcript {
                role: "tool",
                text: String::new(),
            },
            AgentAction::SpokenStop => Self::SpokenStop,
        }
    }
}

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
        // Refuse a live start before any microphone or capture work happens.
        // Only whether a key exists is consulted here; the key itself never
        // leaves the provider vault except into the backend's endpoint.
        let settings = self.assistant.settings.clone();
        let has_key = |id: &str| self.shared.provider_key(id).is_some();
        if let Err(refusal) = crate::assistant::live::factory::check(backend, &settings, has_key) {
            self.assistant.status.error = refusal.message(backend);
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
        // A live run connects the backend first: nothing (mic, capture,
        // overlay) starts unless the socket is actually up.
        if backend != AssistantBackendKind::Planner {
            match self.start_live(backend, cancel.clone()).await {
                Ok(()) => return,
                Err(err) => {
                    self.assistant.status.error = err;
                    self.assistant.status.running = false;
                    self.assistant.active_cancel = None;
                    self.emit_assistant_status().await;
                    return;
                }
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

    /// Connect, spawn and start a live backend.
    ///
    /// Order matters and is the whole point: connect first, and only then
    /// announce `assistant_audio_start` (so the microphone never opens for a
    /// backend that failed), start capture, and begin pumping actions.
    async fn start_live(
        &mut self,
        backend: AssistantBackendKind,
        cancel: CancellationToken,
    ) -> Result<(), String> {
        let required = crate::assistant::live::factory::requirement(backend)
            .ok_or_else(|| "not a live backend".to_owned())?;
        let key = self.shared.provider_key(required.key);
        let Some(mut live_backend) =
            crate::assistant::live::factory::backend(backend, key.as_deref())
        else {
            return Err(crate::assistant::live::factory::LiveRefusal::MissingKey.message(backend));
        };
        live_backend
            .connect()
            .await
            .map_err(|err| format!("could not connect: {err}"))?;
        // Connected: now the microphone may open.
        let _ = self
            .shared
            .transport
            .host_request("assistant_audio_start", "");
        self.start_capture_loop();
        let pilot = self.shared.pilot();
        // The live tool surface parses commands on the real pixel grid.
        let device = crate::assistant::device::PilotPlannerDevice::new(pilot.clone());
        let (width, height) = screen_size_from(&device.read_screen_elements().await);
        // Give the live grounder the same tier 2/3 fallback the planner has:
        // a spoken "tap the blue one" needs it exactly like a typed one.
        let mut shared_grounder =
            tokio::sync::RwLock::new(std::mem::take(&mut self.assistant.grounder));
        // Best effort: a live run works without a chat provider; it just
        // loses the model fallback.
        if let Ok((_, routed)) = self.routed_chat_request().await {
            if let Some(grounding) = Self::grounding_client(&routed) {
                shared_grounder.get_mut().set_grounding(Some(grounding));
            }
        }
        // The overlay channel: the agent draws, the session paints and drains.
        let (draw_sink, draw_rx) = tokio::sync::mpsc::channel(16);
        let tools = std::sync::Arc::new(crate::assistant::live::runner::SessionLiveTools {
            width,
            height,
            grounder: std::sync::Arc::new(shared_grounder),
            device: std::sync::Arc::new(device),
            pilot: pilot.clone(),
            draw_sink,
            draw_budget: std::sync::Arc::new(tokio::sync::Mutex::new(
                mesa_core::assistant::DrawBudget::new(),
            )),
            // Delegated tasks reuse the planner model when one is available.
            model: self
                .planner_model()
                .await
                .ok()
                .map(|(model, _, _)| std::sync::Arc::from(model)),
            cancel: cancel.clone(),
        });
        self.live_draw_rx = Some(draw_rx);
        let live = crate::assistant::live::session::LiveSession::spawn(
            live_backend,
            tools,
            cancel,
            backend,
        );
        self.assistant.live = Some(live);
        self.assistant.status.label = "Listening".to_owned();
        self.emit_assistant_status().await;
        Ok(())
    }

    /// Drain everything the live agent has produced so far.
    ///
    /// Called from the session tick, so the pump never blocks the loop: audio
    /// goes out immediately, a spoken stop tears the run down like the Stop
    /// button, and transcripts land in the chat.
    pub(super) async fn pump_live_actions(&mut self) {
        // Collect first so the borrow of `self.assistant.live` ends before
        // anything below needs `&mut self` (transcripts, stop).
        let mut actions = Vec::new();
        let mut closed = false;
        if let Some(live) = self.assistant.live.as_mut() {
            while let Some(action) = live.try_next_action() {
                actions.push(action);
            }
            // The agent cancels this token when the backend reports `Closed`
            // or a fatal error, so a closed session tears down like a Stop.
            closed = live.is_closed();
        }
        let mut stop = false;
        let mut flushed = false;
        for action in actions {
            match LiveAction::from(action) {
                LiveAction::Audio(pcm) => {
                    use base64::{engine::general_purpose::STANDARD, Engine as _};
                    // Spoken replies are a setting; a duplex voice model is
                    // voice-first, so its audio always plays.
                    let backend = self
                        .assistant
                        .live
                        .as_ref()
                        .map(|live| live.backend_kind())
                        .unwrap_or(mesa_proto::AssistantBackendKind::Planner);
                    let speak = self.assistant.settings.spoken_replies
                        || matches!(backend, mesa_proto::AssistantBackendKind::GeminiLiveDuplex1);
                    if speak {
                        let _ = self
                            .shared
                            .transport
                            .host_request("assistant_audio_out", &STANDARD.encode(pcm));
                    }
                }
                LiveAction::FlushAudio => {
                    if !flushed {
                        flushed = true;
                        let _ = self
                            .shared
                            .transport
                            .host_request("assistant_audio_flush", "");
                    }
                }
                LiveAction::Transcript { role, text } => {
                    if text.is_empty() {
                        continue;
                    }
                    self.emit(DaemonBody::AssistantTranscript {
                        role: role.to_owned(),
                        text,
                        final_turn: true,
                    })
                    .await;
                }
                LiveAction::SpokenStop => stop = true,
            }
        }
        if closed {
            stop = true;
        }
        // Overlay items the agent drew: painted through the normal path.
        let mut drawn = Vec::new();
        if let Some(rx) = self.live_draw_rx.as_mut() {
            while let Ok(item) = rx.try_recv() {
                drawn.push(item);
            }
        }
        if !drawn.is_empty() {
            self.emit_assistant_draw(drawn).await;
        }
        if stop {
            self.stop_assistant().await;
        }
    }

    /// The routed request for the assistant's chat provider.
    ///
    /// Shared by the planner model and the grounding client so both talk to
    /// exactly the same provider endpoint.
    async fn routed_chat_request(
        &mut self,
    ) -> Result<
        (
            Box<dyn crate::provider::ProviderAdapter>,
            crate::provider::GenerationRequest,
        ),
        String,
    > {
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
        crate::provider::resolve_adapter(&request)
            .ok_or_else(|| "Unknown provider for the assistant".to_owned())
    }

    /// Tier 2/3 grounding for a routed request, if the provider is usable.
    fn grounding_client(
        request: &crate::provider::GenerationRequest,
    ) -> Option<std::sync::Arc<dyn crate::assistant::grounding::GroundingClient>> {
        let client =
            crate::assistant::grounding::ProviderGroundingClient::from_request(request.clone())?;
        Some(std::sync::Arc::new(client))
    }

    /// Build the planner model from the active chat provider.
    ///
    /// Returns the model plus the screen size, or an error naming what is
    /// missing (no chat session, no key, unreadable screen).
    async fn planner_model(
        &mut self,
    ) -> Result<(Box<dyn crate::assistant::planner::PlannerModel>, i32, i32), String> {
        let (adapter, routed) = self.routed_chat_request().await?;
        // Tiers 2/3 reuse the same routed request; without a key they stay off.
        if let Some(grounding) = Self::grounding_client(&routed) {
            self.assistant.grounder.set_grounding(Some(grounding));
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
        let was_live = self.assistant.live.is_some();
        let was_running = self.assistant.stop("Paused");
        // A live run owns the microphone: close it first so no audio arrives
        // after the backend is gone.
        if was_live {
            let _ = self
                .shared
                .transport
                .host_request("assistant_audio_stop", "");
        }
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
        // A live run consumes audio itself; the planner path uses the static
        // queue. Microphone audio is dropped silently when no live session is
        // active, never buffered.
        match self.assistant.live.as_ref() {
            Some(live) => {
                live.feed_audio(pcm);
            }
            None => crate::assistant::send_audio(pcm),
        }
    }

    /// One MediaProjection frame; pushed into the shared ring.
    pub(super) async fn on_assistant_frame(&mut self, jpeg: Vec<u8>, width: u32, height: u32) {
        if !self.assistant.is_running() {
            return;
        }
        let activity = self.assistant.status.label.clone();
        // A live backend sees frames directly; the ring always gets them.
        if let Some(live) = self.assistant.live.as_ref() {
            live.feed_frame(jpeg.clone(), width, height);
        }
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
            value: Some(json.clone()),
        });
        self.emit_setting_patch(SETTINGS_KEY, json).await;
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
            value: Some(json.clone()),
        });
        self.emit_setting_patch(SETTINGS_KEY, json).await;
        self.send_app_snapshot().await;
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use tokio_util::sync::CancellationToken;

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

    /// A session over a recording transport and a fake rish runner.
    fn live_rig() -> (
        crate::session::Session,
        Arc<crate::transport::RecordingTransport>,
        tempfile::TempDir,
    ) {
        use std::sync::mpsc as std_mpsc;

        let dir = tempfile::tempdir().expect("tempdir");
        let transport = Arc::new(crate::transport::RecordingTransport::new());
        let shared = Arc::new(crate::shared::Shared::new(
            transport.clone(),
            dir.path().to_path_buf(),
        ));
        let (writer_tx, writer_rx) = std_mpsc::channel();
        drop(writer_rx);
        let (outbound_tx, _outbound_rx) = tokio::sync::mpsc::channel(64);
        let session = crate::session::Session::new(shared, writer_tx, outbound_tx);
        (session, transport, dir)
    }

    /// Like [`live_rig`], but handing back the outbound daemon-frame channel.
    fn live_rig_with_outbound() -> (
        crate::session::Session,
        tokio::sync::mpsc::Receiver<Vec<u8>>,
        tempfile::TempDir,
    ) {
        use std::sync::mpsc as std_mpsc;

        let dir = tempfile::tempdir().expect("tempdir");
        let transport = Arc::new(crate::transport::RecordingTransport::new());
        let shared = Arc::new(crate::shared::Shared::new(
            transport,
            dir.path().to_path_buf(),
        ));
        let (writer_tx, writer_rx) = std_mpsc::channel();
        drop(writer_rx);
        let (outbound_tx, outbound_rx) = tokio::sync::mpsc::channel(256);
        let session = crate::session::Session::new(shared, writer_tx, outbound_tx);
        (session, outbound_rx, dir)
    }

    #[tokio::test]
    async fn a_live_start_without_a_key_is_refused_before_anything_starts() {
        use mesa_proto::{AssistantBackendKind, AssistantMode};

        let (mut session, transport, _dir) = live_rig();
        session.assistant.settings.disclosure_accepted = true;
        session.assistant.settings.disclosed_providers = vec!["google".to_owned()];
        // No key is configured in this rig.
        session
            .start_assistant(
                AssistantMode::Act,
                AssistantBackendKind::GeminiLive1,
                "hi".to_owned(),
            )
            .await;
        let requests = transport.host_requests();
        assert!(
            !requests
                .iter()
                .any(|(kind, _)| kind == "assistant_audio_start"),
            "the microphone must not open for a refused start: {requests:?}"
        );
        assert!(!session.assistant.is_running());
        assert!(session.assistant.capture_cancel.is_none());
        assert!(session.assistant.live.is_none());
        assert!(session.assistant.status.error.contains("Gemini"));
    }

    #[tokio::test]
    async fn a_live_start_without_disclosure_is_refused() {
        use mesa_proto::{AssistantBackendKind, AssistantMode};

        let (mut session, transport, _dir) = live_rig();
        session.assistant.settings.disclosure_accepted = false;
        session
            .start_assistant(
                AssistantMode::Act,
                AssistantBackendKind::OpenAiRealtime,
                "hi".to_owned(),
            )
            .await;
        let requests = transport.host_requests();
        assert!(!requests
            .iter()
            .any(|(kind, _)| kind == "assistant_audio_start"));
        assert!(!session.assistant.is_running());
    }

    /// Drain everything a session emitted, decoded back into daemon bodies.
    fn drain_bodies(
        outbound: &mut tokio::sync::mpsc::Receiver<Vec<u8>>,
    ) -> Vec<mesa_proto::DaemonBody> {
        let mut bodies = Vec::new();
        while let Ok(bytes) = outbound.try_recv() {
            if let Ok(frame) = mesa_proto::decode_daemon_frame(&bytes) {
                bodies.push(frame.body);
            }
        }
        bodies
    }

    #[tokio::test]
    async fn accepting_disclosure_broadcasts_the_updated_settings() {
        use mesa_proto::{AppPatch, AssistantBackendKind, DaemonBody};

        let (mut session, mut outbound, _dir) = live_rig_with_outbound();
        session.assistant.settings.backend = AssistantBackendKind::OpenAiRealtime;

        session
            .accept_assistant_disclosure(vec!["openai".to_owned()])
            .await;
        let bodies = drain_bodies(&mut outbound);

        // The actor's cached settings are the source of truth from now on.
        assert!(session.assistant.settings.disclosure_accepted);
        assert_eq!(session.assistant.settings.disclosed_providers, ["openai"]);

        let patched = bodies
            .iter()
            .find_map(|body| match body {
                DaemonBody::AppPatch(AppPatch::SettingChanged { key, value_json })
                    if key == "assistant_settings" =>
                {
                    serde_json::from_str::<mesa_proto::AssistantSettings>(value_json).ok()
                }
                _ => None,
            })
            .expect("an assistant_settings AppPatch is broadcast");
        assert!(patched.disclosure_accepted);
        assert_eq!(patched.disclosed_providers, ["openai"]);

        let snapshot_settings = bodies
            .iter()
            .find_map(|body| match body {
                DaemonBody::AppSnapshot(snapshot) => Some(snapshot.assistant_settings.clone()),
                _ => None,
            })
            .expect("an AppSnapshot follows");
        assert!(
            snapshot_settings.disclosure_accepted,
            "the snapshot must carry the accepted disclosure, not the default"
        );
        assert_eq!(snapshot_settings.disclosed_providers, ["openai"]);
    }

    #[tokio::test]
    async fn setting_assistant_settings_broadcasts_the_updated_settings() {
        use mesa_proto::{AppPatch, AssistantBackendKind, AssistantSettings, DaemonBody};

        let (mut session, mut outbound, _dir) = live_rig_with_outbound();
        let settings = AssistantSettings {
            backend: AssistantBackendKind::OpenAiRealtime,
            disclosure_accepted: true,
            disclosed_providers: vec!["openai".to_owned()],
            ..AssistantSettings::default()
        };
        session.set_assistant_settings(settings.clone()).await;
        let bodies = drain_bodies(&mut outbound);

        assert_eq!(session.assistant.settings.backend, settings.backend);
        assert!(session.assistant.settings.disclosure_accepted);

        let patched = bodies
            .iter()
            .find_map(|body| match body {
                DaemonBody::AppPatch(AppPatch::SettingChanged { key, value_json })
                    if key == "assistant_settings" =>
                {
                    serde_json::from_str::<mesa_proto::AssistantSettings>(value_json).ok()
                }
                _ => None,
            })
            .expect("an assistant_settings AppPatch is broadcast");
        assert!(patched.disclosure_accepted);
        assert_eq!(patched.backend, AssistantBackendKind::OpenAiRealtime);
    }

    #[tokio::test]
    async fn stopping_a_run_closes_the_live_session_and_the_microphone() {
        use mesa_proto::{AssistantBackendKind, AssistantMode};

        let (mut session, transport, _dir) = live_rig();
        session.assistant.settings.disclosure_accepted = true;
        session.assistant.settings.disclosed_providers = vec!["google".to_owned()];
        // A live session that never connected: only its teardown matters here.
        let token = CancellationToken::new();
        session
            .assistant
            .begin(AssistantMode::Act, AssistantBackendKind::GeminiLive1);
        session.assistant.capture_cancel = Some(token.clone());
        session.stop_assistant().await;
        assert!(token.is_cancelled(), "capture must stop with the run");
        assert!(session.assistant.capture_cancel.is_none());
        assert!(!session.assistant.is_running());
        assert!(
            transport
                .host_requests()
                .iter()
                .any(|(kind, _)| kind == "assistant_draw"),
            "the overlay is cleared on Stop"
        );
    }
}

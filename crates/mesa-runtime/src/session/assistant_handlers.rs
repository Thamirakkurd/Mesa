//! Assistant (Skydive) client commands.
//!
//! The session owns the settings and status; a running planner lives in its own
//! task and is reached only through its [`CancellationToken`] and the pending
//! confirmation channel.

use crate::assistant::device::PilotPlannerDevice;
use crate::assistant::live::agent::AgentAction;
use crate::assistant::model::{CliPlannerModel, ProviderPlannerModel};
use crate::assistant::screen::ScreenInput;
use crate::assistant::{AssistantWorkerEvent, PlannerSpawnArgs, RunLabels};
use crate::conv_writer::ConvCmd;
use crate::session::assistant_ops::{AssistantActor, AssistantLifecycleState, SETTINGS_KEY};
use mesa_proto::ShizukuState;
use tokio::sync::oneshot;
use tokio_util::sync::CancellationToken;

use mesa_proto::{
    AssistantBackendKind, AssistantConfirmPrompt, AssistantDrawItem, AssistantMode,
    AssistantSettings, ClientBody, DaemonBody, Notice,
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

/// Longest a start waits to learn the size of the screen.
const SCREEN_SIZE_WAIT: std::time::Duration = std::time::Duration::from_millis(700);
/// Taken when the size is not known in time.
const USUAL_SCREEN: (i32, i32) = (1080, 2400);

struct PreparedPlanner {
    model: Box<dyn crate::assistant::planner::PlannerModel>,
    width: i32,
    height: i32,
    screen: ScreenInput,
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
            ClientBody::TestAssistantNpu { cancel } => {
                self.test_assistant_npu(cancel).await;
            }
            ClientBody::AssistantSpeechPack { npu, remove } => {
                self.change_speech_pack(npu, remove).await;
            }
            ClientBody::AssistantToggleMic => {
                self.toggle_assistant_mic().await;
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
            ClientBody::ListAssistantWorkflows => {
                self.emit_assistant_workflows().await;
            }
            ClientBody::SaveLastAssistantWorkflow { name } => {
                self.save_last_assistant_workflow(name).await;
            }
            ClientBody::RenameAssistantWorkflow { id, name } => {
                self.rename_assistant_workflow(id, name).await;
            }
            ClientBody::DeleteAssistantWorkflow { id } => {
                self.delete_assistant_workflow(id).await;
            }
            ClientBody::ClearAssistantActionMemory => {
                self.conv(ConvCmd::ClearActionEdges);
                self.emit_assistant_transcript(
                    "notice",
                    "Cleared learned action memory.".to_owned(),
                    true,
                )
                .await;
            }
            _ => log::warn!("assistant handler received a non-assistant command"),
        }
    }

    async fn emit_speech_pack(&self) {
        let data = self.shared.data_dir();
        self.emit(DaemonBody::AssistantSpeech {
            installed: crate::assistant::packs::installed(data, false),
            accelerated: crate::assistant::packs::installed(data, true),
            busy: self.assistant.speech_busy,
            note: self.assistant.speech_note.clone(),
        })
        .await;
        self.emit(DaemonBody::AssistantSpeechTest {
            testing: self.assistant.speech_test.is_some(),
            paused: self.assistant.npu_paused,
            report: self.assistant.speech_report.clone(),
        })
        .await;
    }

    /// Silently pre-warm CPU Nemotron in the background when Mesa starts or
    /// resumes, so the first voice tap starts listening immediately.
    pub(super) fn prewarm_assistant_speech(&self) {
        if self.assistant.speech_busy
            || self.assistant.speech_test.is_some()
            || self.assistant.speech.is_some()
            || self.assistant.speech_pool.is_warm()
        {
            return;
        }
        let data = self.shared.data_dir().to_path_buf();
        if crate::assistant::packs::installed(&data, false) {
            self.assistant
                .speech_pool
                .prewarm_cpu(data, self.shared.transport.clone());
        }
    }

    async fn test_assistant_npu(&mut self, cancel: bool) {
        if cancel {
            if let Some(test) = &self.assistant.speech_test {
                test.cancel();
            }
            return;
        }
        let data = self.shared.data_dir().to_path_buf();
        if self.assistant.speech_test.is_some()
            || self.assistant.speech_busy
            || self.assistant.is_running()
            || self.assistant.voice_continuous
            || self.assistant.speech.is_some()
            || !crate::assistant::packs::installed(&data, false)
            || !crate::assistant::packs::installed(&data, true)
        {
            return;
        }
        if self.assistant.speech.is_some() {
            self.assistant.speech_pool.clear();
        } else {
            self.assistant.speech_pool.clear_and_wait().await;
        }
        self.assistant.speech_test = Some(crate::assistant::speech::SpeechTest::start(
            data,
            self.shared.transport.clone(),
            self.assistant_worker_tx.clone(),
        ));
        self.assistant.speech_note = "Testing NPU and CPU with the same English sample…".into();
        self.emit_speech_pack().await;
    }

    async fn change_speech_pack(&mut self, npu: bool, remove: bool) {
        if self.assistant.speech_busy
            || self.assistant.voice_continuous
            || self.assistant.speech_test.is_some()
        {
            return;
        }
        if self.assistant.speech.is_some() {
            self.assistant.speech_pool.clear();
        } else {
            self.assistant.speech_pool.clear_and_wait().await;
        }
        let data = self.shared.data_dir().to_path_buf();
        self.assistant.speech_busy = true;
        self.assistant.speech_note = if remove {
            "Removing…"
        } else {
            "Connecting…"
        }
        .into();
        self.emit_speech_pack().await;
        let tx = self.assistant_worker_tx.clone();
        tokio::spawn(async move {
            let result = crate::assistant::packs::change(data, npu, remove, tx.clone()).await;
            let note = result.unwrap_or_else(|e| e);
            let _ = tx
                .send(AssistantWorkerEvent::Pack { busy: false, note })
                .await;
        });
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
        let (wf_reply, wf_rx) = oneshot::channel();
        self.conv(ConvCmd::ListAssistantWorkflows { reply: wf_reply });
        if let Ok(Ok(list)) = wf_rx.await {
            self.assistant.workflows = list;
        }
        self.assistant.status.mode = self.assistant.settings.mode;
        self.assistant.status.backend = self.assistant.settings.backend;
    }

    /// Emit the current assistant state through the normal Session frame path
    /// plus a structured, versioned `assistant_status` host request.
    pub(super) async fn emit_assistant_status(&self) {
        let status = &self.assistant.status;
        let payload = self.assistant.status_host_payload();
        let _ = self
            .shared
            .transport
            .host_request("assistant_status", &payload);
        self.emit(DaemonBody::AssistantStatus(status.clone())).await;
        self.emit(self.assistant.controls()).await;
    }

    /// Emit one transcript line and retain it in the bounded Recent replay buffer.
    pub(super) async fn emit_assistant_transcript(
        &mut self,
        role: &str,
        text: String,
        final_turn: bool,
    ) {
        let trimmed = text.trim().to_owned();
        if trimmed.is_empty() {
            return;
        }
        self.assistant.push_recent(role, &trimmed, final_turn);
        self.emit(DaemonBody::AssistantTranscript {
            role: role.to_owned(),
            text: trimmed,
            final_turn,
        })
        .await;
    }

    /// Replay active status, retained Recent entries and any pending confirm card
    /// after a renderer reattach.
    pub(super) async fn replay_assistant_state(&self) {
        self.emit_speech_pack().await;
        for entry in self.assistant.recent_entries() {
            self.emit(DaemonBody::AssistantTranscript {
                role: entry.role,
                text: entry.text,
                final_turn: entry.final_turn,
            })
            .await;
        }
        if let Some(prompt) = self.assistant.pending_confirm_prompt() {
            self.emit(DaemonBody::AssistantConfirmRequest(prompt)).await;
        }
        self.emit(DaemonBody::AssistantStatus(self.assistant.status.clone()))
            .await;
        self.emit(self.assistant.controls()).await;
    }

    /// Handle one typed event from an Assistant worker task.
    ///
    /// Events belonging to a stopped or replaced run are discarded immediately.
    pub(super) async fn on_assistant_worker_event(&mut self, event: AssistantWorkerEvent) {
        let active_id = self.assistant.active_run_id();
        if let AssistantWorkerEvent::SpeechTest { results } = event {
            let Some(test) = self.assistant.speech_test.take() else {
                return;
            };
            if let Some(results) = results.filter(|_| !test.cancelled()) {
                let (passed, report) = crate::assistant::speech::test_report(results);
                self.assistant.npu_paused = !passed;
                self.assistant.speech_report = report;
                self.assistant.speech_note = "Speech test complete".into();
            } else {
                self.assistant.speech_note = "Speech test cancelled".into();
            }
            self.emit_speech_pack().await;
            return;
        }
        if let AssistantWorkerEvent::Pack { busy, note } = event {
            if !busy && !crate::assistant::packs::installed(self.shared.data_dir(), true) {
                self.assistant.npu_paused = true;
                self.assistant.speech_report.clear();
            }
            self.assistant.speech_busy = busy;
            self.assistant.speech_note = note;
            self.emit_speech_pack().await;
            return;
        }
        let event = match event {
            AssistantWorkerEvent::Scoped { epoch, event } if !epoch.is_cancelled() => *event,
            AssistantWorkerEvent::Scoped { .. } => return,
            other => other,
        };
        let ev_run = event.run_id();
        if ev_run != active_id || active_id == 0 {
            log::debug!("ignoring stale assistant worker event run={ev_run} active={active_id}");
            return;
        }
        match event {
            AssistantWorkerEvent::Scoped { .. }
            | AssistantWorkerEvent::SpeechTest { .. }
            | AssistantWorkerEvent::Pack { .. } => {}
            AssistantWorkerEvent::NpuFailed {
                reason, started, ..
            } => {
                self.assistant.npu_paused = true;
                self.assistant.speech_report = format!("NPU failed · {reason}");
                self.assistant.speech_note = if started {
                    "Switching to CPU. Please repeat."
                } else {
                    "Starting CPU…"
                }
                .into();
                self.emit_speech_pack().await;
            }
            AssistantWorkerEvent::SpeechStatus { text, .. } => {
                self.assistant.speech_note = text;
                self.emit_speech_pack().await;
            }
            AssistantWorkerEvent::SpeechText { text, done, .. } => {
                if !self.assistant.voice_continuous || self.assistant.denial_latch {
                    return;
                }
                // A partial can only update the preview and pre-capture the screen.
                // It can never authorize a tap before endpointing completes.
                self.emit(DaemonBody::AssistantTranscript {
                    role: "user".into(),
                    text: if done { String::new() } else { text.clone() },
                    final_turn: false,
                })
                .await;
                if !done {
                    if !text.trim().is_empty()
                        && !self.assistant.tts_speaking
                        && self.assistant.pending_confirm.is_none()
                    {
                        self.precapture_for_partial_speech();
                        if let Some(run) = self.assistant.active_run.as_ref() {
                            run.playback.speech.send_replace(text);
                        }
                    }
                    return;
                }
                if let Some(run) = self.assistant.active_run.as_mut() {
                    run.speech_precapture_done = false;
                    run.playback.speech.send_replace(String::new());
                }
                if !text.is_empty() {
                    let steering = crate::assistant::control::parse(&text);
                    if self.assistant.pending_confirm.is_some() || self.assistant.tts_speaking {
                        // No voice approvals and no commands from our own speaker.
                        if steering != Some(crate::assistant::control::Control::Stop) {
                            return;
                        }
                    }
                    self.send_assistant_text(text).await;
                }
            }
            AssistantWorkerEvent::Initialized { .. } => {
                if self.assistant.is_running() {
                    let target = if self.assistant.is_recording() {
                        AssistantLifecycleState::Listening
                    } else {
                        AssistantLifecycleState::Ready
                    };
                    self.assistant.transition(target, Some(String::new()), None);
                    self.emit_assistant_status().await;
                }
            }
            AssistantWorkerEvent::InitFailed { error, .. } => {
                self.stop_assistant_with_error(error).await;
            }
            AssistantWorkerEvent::TaskStarted { task_id, .. } => {
                if let Some(run) = self.assistant.active_run.as_mut() {
                    run.task_id = task_id;
                    if *run.playback.paused.borrow() {
                        run.resume_thinking = true;
                        return;
                    }
                }
                self.assistant.transition(
                    AssistantLifecycleState::Thinking,
                    Some(String::new()),
                    None,
                );
                self.emit_assistant_status().await;
            }
            AssistantWorkerEvent::Reply {
                run_id,
                text,
                final_turn,
                ..
            } => {
                self.emit_assistant_transcript("assistant", text.clone(), final_turn)
                    .await;
                if final_turn
                    && self.assistant.settings.spoken_replies
                    && self.assistant.settings.backend == AssistantBackendKind::Planner
                {
                    self.assistant.tts_speaking = true;
                    if self.voice.tts_engine == "neural" && self.voice.tts_neural_available {
                        let voice = self.voice.tts_voice.clone();
                        self.spawn_neural_tts_speak(voice, text);
                    } else {
                        let _ = self
                            .shared
                            .transport
                            .host_request("assistant_tts_speak", &text);
                    }
                    // Safety net: if Android TTS never reports `tts_done`,
                    // release the gate after 15 s so continuous voice resumes.
                    let worker_tx = self.assistant_worker_tx.clone();
                    let cancel = self
                        .assistant
                        .active_run
                        .as_ref()
                        .map(|r| r.cancel.clone())
                        .unwrap_or_default();
                    tokio::spawn(async move {
                        tokio::select! {
                            biased;
                            () = cancel.cancelled() => {}
                            () = tokio::time::sleep(std::time::Duration::from_secs(15)) => {
                                let _ = worker_tx
                                    .send(AssistantWorkerEvent::TtsTimeout { run_id })
                                    .await;
                            }
                        }
                    });
                }
            }
            AssistantWorkerEvent::Notice { text, .. } => {
                self.emit_assistant_transcript("system", text, false).await;
            }
            AssistantWorkerEvent::RecoverableError { error, .. } => {
                self.emit_assistant_transcript("assistant", error.clone(), true)
                    .await;
                self.assistant
                    .transition(AssistantLifecycleState::Ready, Some(error), None);
                self.emit_assistant_status().await;
            }
            AssistantWorkerEvent::FatalError { error, .. } => {
                self.stop_assistant_with_error(error).await;
            }
            AssistantWorkerEvent::TaskCompleted {
                summary,
                label,
                error,
                keeps_ready,
                ..
            } => {
                if let Some(run) = self.assistant.active_run.as_mut() {
                    if *run.playback.paused.borrow() {
                        run.resume_thinking = false;
                        return;
                    }
                }
                let err_opt = (!error.trim().is_empty()).then_some(error);
                if keeps_ready && !self.assistant.denial_latch {
                    if self.assistant.voice_continuous {
                        if self.assistant.tts_speaking {
                            self.assistant.transition(
                                AssistantLifecycleState::Speaking,
                                err_opt,
                                (!summary.trim().is_empty()).then_some(summary),
                            );
                            self.emit_assistant_status().await;
                        } else {
                            if !summary.trim().is_empty() {
                                self.assistant.last_result = summary.clone();
                                if let Some(run) = self.assistant.active_run.as_mut() {
                                    run.last_result = summary;
                                }
                            }
                            if let Some(err) = err_opt {
                                self.assistant.status.error = err;
                            }
                            self.resume_continuous_voice_listening().await;
                        }
                    } else {
                        self.assistant.transition(
                            AssistantLifecycleState::Ready,
                            err_opt,
                            (!summary.trim().is_empty()).then_some(summary),
                        );
                        self.emit_assistant_status().await;
                    }
                } else if label == "Paused" || self.assistant.denial_latch {
                    self.assistant.speech = None;
                    self.assistant.voice_continuous = false;
                    self.assistant.tts_speaking = false;
                    let _ = self
                        .shared
                        .transport
                        .host_request("assistant_audio", "stop");
                    let _ = self
                        .shared
                        .transport
                        .host_request("assistant_dock_mic_state", "0");
                    self.assistant.transition(
                        AssistantLifecycleState::Paused,
                        err_opt,
                        Some(summary),
                    );
                    self.emit_assistant_status().await;
                } else {
                    self.assistant.transition(
                        AssistantLifecycleState::Ready,
                        err_opt,
                        (!summary.trim().is_empty()).then_some(summary),
                    );
                    self.emit_assistant_status().await;
                }
            }
            AssistantWorkerEvent::ConfirmRequested {
                run_id,
                confirm_id,
                summary,
                reason,
                countdown_s,
                reply,
            } => {
                // Pause utterance buffering while the user reviews a confirm card.
                let _ = self.assistant.finish_recording();
                let _ = self
                    .shared
                    .transport
                    .host_request("assistant_dock_mic_state", "0");
                match self.assistant.install_confirm(
                    run_id,
                    confirm_id,
                    summary,
                    reason,
                    countdown_s,
                    reply,
                ) {
                    Ok(prompt) => {
                        self.emit_assistant_confirm(Some(prompt.clone())).await;
                        self.emit(DaemonBody::AssistantConfirmRequest(prompt)).await;
                        self.emit_assistant_status().await;
                    }
                    Err(reply) => {
                        let _ = reply.send(false);
                    }
                }
            }
            AssistantWorkerEvent::DrawRequested { items, .. } => {
                self.emit_assistant_draw(items).await;
            }
            AssistantWorkerEvent::VoiceTranscribed { text, .. } => {
                if mesa_core::assistant::safety::is_spoken_stop(&text) {
                    self.apply_user_stop().await;
                } else {
                    self.send_assistant_text(text).await;
                }
            }
            AssistantWorkerEvent::VoiceFailed { reason, .. } => {
                let lower = reason.to_ascii_lowercase();
                let transient_silence = lower.contains("no speech recognized")
                    || lower.contains("empty text")
                    || lower.contains("no usable speech");
                if self.assistant.voice_continuous && transient_silence {
                    // Ambient noise / empty utterance in continuous mode: stay
                    // listening silently instead of breaking continuity.
                    self.resume_continuous_voice_listening().await;
                } else {
                    if self.assistant.voice_continuous {
                        self.assistant.speech = None;
                        self.assistant.voice_continuous = false;
                        let _ = self
                            .shared
                            .transport
                            .host_request("assistant_audio", "stop");
                        let _ = self
                            .shared
                            .transport
                            .host_request("assistant_dock_mic_state", "0");
                    }
                    self.report_voice_error(&reason).await;
                }
            }
            AssistantWorkerEvent::TtsTimeout { .. } => {
                if self.assistant.tts_speaking {
                    self.assistant.tts_speaking = false;
                    if self.assistant.voice_continuous
                        && matches!(
                            self.assistant.state,
                            AssistantLifecycleState::Speaking | AssistantLifecycleState::Ready
                        )
                    {
                        self.resume_continuous_voice_listening().await;
                    }
                }
            }
            AssistantWorkerEvent::WorkerExited { .. } => {
                // Never overwrite an already-published result with "Stopped".
                log::debug!("assistant worker exited cleanly for run={ev_run}");
            }
        }
    }

    /// Re-open utterance capture and set dock/sheet status to `Listening` when
    /// continuous Skydive voice mode is active.
    pub(super) async fn resume_continuous_voice_listening(&mut self) {
        if self
            .assistant
            .active_run
            .as_ref()
            .is_some_and(|r| *r.playback.paused.borrow())
        {
            return;
        }
        if self.assistant.resume_continuous_listening() {
            let _ = self
                .shared
                .transport
                .host_request("assistant_dock_mic_state", "1");
            self.emit_assistant_status().await;
        }
    }

    /// Report a lifecycle transition using the authoritative enum — never by
    /// comparing English status label strings.
    pub(super) async fn post_assistant_task_status(&mut self, label: &str, text: &str) {
        let next = match label {
            "Starting" | "Starting..." => AssistantLifecycleState::Starting,
            "Listening" | "Listening..." => AssistantLifecycleState::Listening,
            "Transcribing" | "Transcribing..." => AssistantLifecycleState::Transcribing,
            "Thinking" => AssistantLifecycleState::Thinking,
            "Speaking" => AssistantLifecycleState::Speaking,
            "Confirming" => AssistantLifecycleState::Confirming,
            "Paused" => AssistantLifecycleState::Paused,
            "Error" => AssistantLifecycleState::Error,
            "Idle" | "Stopped" => AssistantLifecycleState::Idle,
            _ => AssistantLifecycleState::Ready,
        };
        let last_result = (!text.trim().is_empty()).then(|| text.trim().to_owned());
        self.assistant.transition(next, None, last_result);
        self.emit_assistant_status().await;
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

    /// Spawn the Shizuku capture loop for the active run.
    ///
    /// Any previous loop is cancelled first, so a restart can never leave two
    /// loops behind. The handle is stored on the active run for cleanup.
    ///
    /// `continuous` is for models that watch the screen. An on-phone model works from
    /// the list of controls and takes a picture only when it needs one, so for it a
    /// loop would only cost battery and speed.
    pub(super) fn start_capture_loop(&mut self, continuous: bool) {
        self.shared.pilot().warm_driver();
        if let Some(previous) = self.assistant.capture_cancel.take() {
            previous.cancel();
        }
        if self.assistant.settings.capture_source
            == mesa_proto::AssistantCaptureSource::MediaProjection
        {
            if let Some(ring) = self.assistant.active_ring() {
                ring.use_projection();
            }
            let _ = self
                .shared
                .transport
                .host_request("assistant_capture_start", "");
        }
        // Keep one source warm per run. Local sampling does not trigger inference.
        let captures_shizuku = self.assistant.settings.capture_source.captures_shizuku();
        let pilot = self.shared.pilot();
        let possible =
            pilot.status().state == ShizukuState::Connected || crate::pilot::a11y::is_enabled();
        if !continuous || !captures_shizuku || !possible {
            return;
        }
        let Some(ring) = self.assistant.active_ring() else {
            return;
        };
        let token = CancellationToken::new();
        let handle = crate::assistant::capture::spawn_shizuku_capture_loop(
            self.shared.pilot(),
            ring,
            std::sync::Arc::new(std::sync::Mutex::new(String::new())),
            token.clone(),
        );
        self.assistant.capture_cancel = Some(token.clone());
        if let Some(run) = self.assistant.active_run.as_mut() {
            run.capture_cancel = Some(token);
            run.capture_handle = Some(handle);
        }
    }

    /// Start a run, after validating configuration and disclosure consent.
    pub(super) async fn start_assistant(
        &mut self,
        mode: AssistantMode,
        backend: AssistantBackendKind,
        prompt: String,
    ) {
        if self.assistant.speech_test.is_some() {
            return;
        }
        let prompt = prompt.trim().to_owned();
        // Resolve the real provider/model BEFORE checking disclosure so
        // Follow Active Chat checks the actual session's vendor instead of "".
        let resolved_hint = if self.assistant.settings.provider_id.is_empty() {
            self.active_chat_provider_model()
                .await
                .map(|(p, _)| crate::provider::canonical_provider_id(&p).to_owned())
                .unwrap_or_default()
        } else {
            crate::provider::canonical_provider_id(&self.assistant.settings.provider_id).to_owned()
        };
        if let Err(refusal) = self.assistant.check_disclosure(backend, &resolved_hint) {
            self.refuse_assistant_start(backend, refusal.message())
                .await;
            return;
        }
        let settings = self.assistant.settings.clone();
        let has_key = |id: &str| self.shared.provider_key(id).is_some();
        if let Err(refusal) = crate::assistant::live::factory::check(backend, &settings, has_key) {
            self.refuse_assistant_start(backend, refusal.message(backend))
                .await;
            return;
        }
        if self.assistant.is_running() {
            self.stop_assistant().await;
        }
        let (run_id, cancel) = self.assistant.begin_run(mode, backend);
        self.shared.set_assistant_run_id(run_id);
        self.shared.pilot().warm_driver();
        self.emit_assistant_status().await;
        if !prompt.is_empty() {
            self.emit_assistant_transcript("user", prompt.clone(), true)
                .await;
        }
        if backend != AssistantBackendKind::Planner {
            match self.start_live(backend, cancel.clone()).await {
                Ok(()) => {
                    if !prompt.is_empty() {
                        if let Some(live) = self.assistant.live.as_ref() {
                            live.send_text(prompt);
                        }
                    }
                    return;
                }
                Err(err) => {
                    self.refuse_assistant_start(backend, err).await;
                    return;
                }
            }
        }
        let (provider_id, model_id) = match self.routed_chat_request_pair().await {
            Ok(pair) => pair,
            Err(err) => {
                self.refuse_assistant_start(backend, err).await;
                return;
            }
        };
        if let Some(run) = self.assistant.active_run.as_mut() {
            run.frozen_provider_id = provider_id;
            run.frozen_model_id = model_id;
        }
        self.assistant.last_task.clone_from(&prompt);
        let initial_task = (!prompt.is_empty()).then_some(prompt);
        match self
            .planner_model(cancel.clone(), initial_task.is_none())
            .await
        {
            Ok(PreparedPlanner {
                model,
                width,
                height,
                screen,
            }) => {
                let Some(ring) = self.assistant.active_ring() else {
                    self.refuse_assistant_start(
                        backend,
                        "Assistant run state could not be initialized".to_owned(),
                    )
                    .await;
                    return;
                };
                let Some(task_rx) = self.assistant.attach_task_channel() else {
                    self.refuse_assistant_start(
                        backend,
                        "Assistant task queue could not be initialized".to_owned(),
                    )
                    .await;
                    return;
                };
                let Some(run) = self.assistant.active_run.as_ref() else {
                    return;
                };
                let playback = run.playback.clone();
                self.start_capture_loop(!screen.local);
                self.show_assistant_dock().await;
                let has_initial = initial_task.is_some();
                let handle = crate::assistant::spawn_planner_task(PlannerSpawnArgs {
                    run_id,
                    pilot: self.shared.pilot(),
                    mode,
                    cancel,
                    initial_task,
                    model,
                    width,
                    height,
                    labels: RunLabels {
                        backend: self.assistant_backend_label.clone(),
                        provider: self.assistant_provider_label.clone(),
                        model: self.assistant_model_label.clone(),
                    },
                    ring,
                    task_rx,
                    playback,
                    worker_tx: self.assistant_worker_tx.clone(),
                    confirmations: self.assistant.settings.confirmations,
                    show_numbers: self.assistant.settings.show_numbers,
                    background_display: self.assistant.settings.background_display,
                    action_memory_enabled: self.assistant.settings.action_memory_enabled,
                    memory: Some(std::sync::Arc::new(
                        crate::assistant::ConvActionMemory::new(self.writer_tx.clone()),
                    )),
                    screen,
                });
                if let Some(run) = self.assistant.active_run.as_mut() {
                    run.planner_handle = Some(handle);
                }
                let next = if has_initial {
                    AssistantLifecycleState::Thinking
                } else {
                    AssistantLifecycleState::Ready
                };
                self.assistant.transition(next, None, None);
                self.emit_assistant_status().await;
                if !self.assistant.speech_busy
                    && self.assistant.speech.is_none()
                    && crate::assistant::packs::installed(self.shared.data_dir(), false)
                {
                    if let Some(run) = self.assistant.active_run.as_ref() {
                        self.assistant.speech_pool.prewarm(
                            self.shared.data_dir().to_path_buf(),
                            self.shared.transport.clone(),
                            run.run_id,
                            self.assistant_worker_tx.clone(),
                            &run.cancel,
                            !self.assistant.npu_paused,
                        );
                    }
                }
            }
            Err(err) => self.refuse_assistant_start(backend, err).await,
        }
    }

    /// Report a refused start on every surface instead of failing silently.
    async fn refuse_assistant_start(&mut self, backend: AssistantBackendKind, message: String) {
        self.shared.set_assistant_run_id(0);
        let _ = self
            .assistant
            .stop_with_handles(AssistantLifecycleState::Error, Some(message.clone()));
        self.assistant.status.running = false;
        self.assistant.status.label = "Error".to_owned();
        self.assistant.status.error = message.clone();
        self.assistant.settings.backend = backend;
        self.emit_assistant_status().await;
        self.emit(DaemonBody::Notice(Notice {
            scope: "assistant".to_owned(),
            ok: false,
            text: message,
        }))
        .await;
    }

    /// Show the floating dock, or say why it cannot be shown.
    async fn show_assistant_dock(&mut self) {
        match self
            .shared
            .transport
            .host_request("assistant_dock_show", "1")
        {
            Ok(_) => {}
            Err(err) => {
                self.emit(DaemonBody::Notice(Notice {
                    scope: "assistant".to_owned(),
                    ok: false,
                    text: format!(
                        "Could not show the Assistant dock ({err}). \
                         Enable 'Display over other apps' for Mesa."
                    ),
                }))
                .await;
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
        // Connected: request Activity-side mic preparation if visible, then open.
        let _ = self
            .shared
            .transport
            .host_request("assistant_audio_prepare", "");
        let _ = self
            .shared
            .transport
            .host_request("assistant_audio_start", "");
        self.start_capture_loop(true);
        let pilot = self.shared.pilot();
        // The live tool surface parses commands on the real pixel grid.
        let ring = self.assistant.active_ring().unwrap_or_default();
        let device = PilotPlannerDevice::new(pilot.clone()).with_run(
            self.assistant.active_run_id(),
            ring.clone(),
            self.assistant_worker_tx.clone(),
            cancel.clone(),
        );
        let (width, height) = device.read_screen_size().await;
        // Give the live grounder the same tier 2/3 fallback the planner has:
        // a spoken "tap the blue one" needs it exactly like a typed one.
        let mut shared_grounder =
            tokio::sync::RwLock::new(std::mem::take(&mut self.assistant.grounder));
        // Accepting a Live vendor does not authorize a second provider to
        // receive the user's screen or delegated tasks.
        let allowed = self
            .resolve_assistant_model()
            .await
            .is_ok_and(|(provider, _)| {
                self.assistant
                    .check_disclosure(AssistantBackendKind::Planner, &provider)
                    .is_ok()
            });
        let delegate = if allowed {
            self.planner_model(cancel.clone(), false).await.ok()
        } else {
            None
        };
        let grounding = if delegate.is_some() {
            self.routed_chat_request()
                .await
                .ok()
                .and_then(|(_, routed)| Self::grounding_client(&routed))
        } else {
            None
        };
        shared_grounder.get_mut().set_grounding(grounding);
        // The overlay channel: the agent draws, the session paints and drains.
        let (draw_sink, draw_rx) = tokio::sync::mpsc::channel(16);
        let tools = std::sync::Arc::new(crate::assistant::live::runner::SessionLiveTools {
            mode: self.assistant.settings.mode,
            confirmations_enabled: self.assistant.settings.confirmations,
            ring,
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
            screen: delegate
                .as_ref()
                .map(|plan| plan.screen.clone())
                .unwrap_or_default(),
            model: delegate.map(|plan| std::sync::Arc::from(plan.model)),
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
        // The host's "started" event owns the transition to Listening.
        self.assistant
            .transition(AssistantLifecycleState::Ready, None, None);
        self.emit_assistant_status().await;
        Ok(())
    }

    /// Drain everything the live agent has produced so far.
    ///
    /// Called from the session tick, so the pump never blocks the loop: audio
    /// goes out immediately, a spoken stop tears the run down like the Stop
    /// button, and transcripts land in the chat.
    pub(super) async fn pump_live_actions(&mut self) {
        // The worker also has a timeout. Retire its prompt on both surfaces
        // even when the user never touches either one.
        if let Some(card) = &self.assistant.pending_confirm {
            if card.expired() {
                let id = card.confirm_id.clone();
                self.answer_assistant_confirm(&id, false).await;
            }
        }

        // Collect first so the borrow of `self.assistant.live` ends before
        // anything below needs `&mut self` (transcripts, stop).
        let mut actions = Vec::new();
        let mut closed = false;
        let ring = self.assistant.active_ring();
        if let Some(live) = self.assistant.live.as_mut() {
            if let Some(ring) = ring {
                live.publish_latest(&ring);
            }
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
        let (provider_id, model_id) = self.resolve_assistant_model().await?;
        if crate::provider::is_local_provider(&provider_id) {
            // Local GGUF models use the worker pipe and have no API key.
            let provider = self
                .load_provider_config(&provider_id)
                .await
                .unwrap_or_else(crate::provider::local_provider_config);
            let request = crate::provider::GenerationRequest {
                provider_id,
                base_url: provider.base_url,
                api_key: String::new(),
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
            return crate::provider::resolve_adapter(&request)
                .ok_or_else(|| "Unknown provider for the assistant".to_owned());
        }
        if matches!(provider_id.as_str(), "deepseek" | "openrouter") {
            let (vault_slot, base_url, display) = if provider_id == "deepseek" {
                (
                    "assistant_http_deepseek",
                    "https://api.deepseek.com/v1",
                    "DeepSeek HTTP",
                )
            } else {
                (
                    "assistant_http_openrouter",
                    "https://openrouter.ai/api/v1",
                    "OpenRouter HTTP",
                )
            };
            let Some(api_key) = self.shared.provider_key(vault_slot) else {
                return Err(format!(
                    "No API key set for {display} (vault slot {vault_slot})"
                ));
            };
            let request = crate::provider::GenerationRequest {
                provider_id: "openai".to_owned(),
                base_url: base_url.to_owned(),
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
            return crate::provider::resolve_adapter(&request)
                .ok_or_else(|| format!("Could not resolve adapter for {display}"));
        }
        if mesa_proto::provider_needs_api_key(&provider_id)
            && !self.shared.has_provider_key(&provider_id)
        {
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

    /// Helper that returns the resolved `(provider_id, model_id)` pair.
    async fn routed_chat_request_pair(&self) -> Result<(String, String), String> {
        self.resolve_assistant_model().await
    }

    /// Active chat session's `(provider_id, model_id)` from SQLite.
    async fn active_chat_provider_model(&self) -> Option<(String, String)> {
        let active_id = self.load_active_session_id().await??;
        let (reply, receiver) = oneshot::channel();
        self.conv(ConvCmd::GetSession {
            id: active_id,
            reply,
        });
        match receiver.await {
            Ok(Ok(Some(session))) if !session.provider_id.is_empty() => {
                Some((session.provider_id, session.model_id))
            }
            _ => None,
        }
    }

    /// Resolve the actual `(provider_id, model_id)` for this run.
    ///
    /// Strict order (never picks a random keyed provider and never substitutes
    /// a provider ID for a model ID):
    /// 1. Explicit frozen run config (when already started).
    /// 2. Explicit Assistant provider + model.
    /// 3. Explicit Assistant provider + its real configured default model.
    /// 4. Follow Active Chat (`load_active_session_id` -> `GetSession`), or
    ///    the most recent in-flight generation when no persisted session exists.
    /// 5. Clear model-selection error.
    async fn resolve_assistant_model(&self) -> Result<(String, String), String> {
        if let Some(run) = self.assistant.active_run.as_ref() {
            if !run.frozen_provider_id.is_empty() && !run.frozen_model_id.is_empty() {
                return Ok((run.frozen_provider_id.clone(), run.frozen_model_id.clone()));
            }
        }
        let settings = &self.assistant.settings;
        if !settings.provider_id.trim().is_empty() {
            let provider_id = settings.provider_id.trim().to_owned();
            let model = if !settings.model_id.trim().is_empty() {
                settings.model_id.trim().to_owned()
            } else {
                self.default_model_for(&provider_id).await?
            };
            return Ok((provider_id, model));
        }
        if let Some((provider_id, model_id)) = self.active_chat_provider_model().await {
            let model = if !model_id.trim().is_empty() {
                model_id
            } else {
                self.default_model_for(&provider_id).await?
            };
            return Ok((provider_id, model));
        }
        if let Some((provider_id, model_id)) = self
            .gens
            .values()
            .max_by_key(|gen| gen.generation_id)
            .map(|gen| (gen.provider_id.clone(), gen.model_id.clone()))
        {
            if !provider_id.is_empty() && !model_id.is_empty() {
                return Ok((provider_id, model_id));
            }
        }
        Err(
            "Select a model in the Assistant sheet (or open a chat session with a model) before starting."
                .to_owned(),
        )
    }

    /// Real configured default model for `provider_id`; never returns the raw
    /// provider ID as a fake model ID.
    async fn default_model_for(&self, provider_id: &str) -> Result<String, String> {
        if crate::provider::is_local_provider(provider_id) {
            return self.resolve_local_model("").ok_or_else(|| {
                "Select a GGUF file in Providers & Models → Local models.".to_owned()
            });
        }
        if let Some(harness) = crate::assistant::model::harness_for_provider(provider_id) {
            return Ok(crate::assistant::model::default_harness_model(harness));
        }
        if let Some(cfg) = self.load_provider_config(provider_id).await {
            if !cfg.default_model.trim().is_empty() {
                return Ok(cfg.default_model);
            }
            if let Some(first) = cfg.custom_models.first().filter(|m| !m.trim().is_empty()) {
                return Ok(first.clone());
            }
        }
        Err(format!(
            "No model selected for {provider_id}. Pick a specific model in the Assistant sheet."
        ))
    }

    /// Tier 2/3 grounding for a routed request, if the provider is usable.
    fn grounding_client(
        request: &crate::provider::GenerationRequest,
    ) -> Option<std::sync::Arc<dyn crate::assistant::grounding::GroundingClient>> {
        // The fallback client posts screenshots over HTTP. Local turns use
        // the on-device element tree and native inference exclusively.
        if crate::provider::is_local_provider(&request.provider_id) {
            return None;
        }
        let client =
            crate::assistant::grounding::ProviderGroundingClient::from_request(request.clone())?;
        Some(std::sync::Arc::new(client))
    }

    /// Pair two explicitly chosen, installed GGUF files. Never fall back to a
    /// different model for a projector, even if a saved selection was removed.
    fn vision_engine(&self) -> Result<Option<crate::local_llm::LocalLlmEnsure>, String> {
        let settings = &self.assistant.settings;
        let model = &settings.screen_model;
        let projector = &settings.screen_projector;
        if model.is_empty() && projector.is_empty() {
            return Ok(None);
        }
        let installed = self.local_llm_status(100, "").models;
        let exists = |name: &str| installed.iter().any(|entry| entry.name == name);
        if model == projector || !exists(model) || !exists(projector) {
            return Err("Choose both GGUF files or clear the pair in Screen capture.".into());
        }
        let mut engine = self
            .local_llm_ensure(model.clone())
            .ok_or("Invalid vision model")?;
        let file = self
            .local_llm_ensure(projector.clone())
            .ok_or("Invalid projector")?;
        engine.request.projector = Some(file.request.path);
        Ok(Some(engine))
    }

    fn screen_input(
        &self,
        provider: &str,
        model: &str,
        _cancel: CancellationToken,
        _warm: bool,
    ) -> Result<ScreenInput, String> {
        let local = crate::provider::is_local_provider(provider);
        let cli = crate::assistant::model::harness_for_provider(provider).is_some();
        let mut screen = ScreenInput {
            local,
            direct: !local && !cli && !self.assistant.settings.describe_only,
            reader: None,
        };
        let Some(engine) = self.vision_engine()? else {
            return Ok(screen);
        };
        if local && engine.request.model_file == model {
            screen.direct = true;
        }
        // Never spawn a separate cold SmolVLM sidecar `LocalLlmService::new()`:
        // direct vision models receive Set-of-Mark screenshots directly, and
        // text-only / CLI models use the 13 ms spatial UI tree without a 15 s stall.
        Ok(screen)
    }

    /// Build the planner model from the active chat provider.
    ///
    /// Returns the model plus the screen size, or an error naming what is
    /// missing (no chat session, no key, unreadable screen).
    async fn planner_model(
        &mut self,
        cancel: CancellationToken,
        warm: bool,
    ) -> Result<PreparedPlanner, String> {
        let (provider_id, model_id) = self.resolve_assistant_model().await?;
        let device = PilotPlannerDevice::new(self.shared.pilot());
        // Only a first guess: every reading of the screen brings its real size.
        let (width, height) = tokio::time::timeout(SCREEN_SIZE_WAIT, device.read_screen_size())
            .await
            .ok()
            .filter(|(width, height)| *width > 0 && *height > 0)
            .unwrap_or(USUAL_SCREEN);
        // Remembered for the start diagnostic (`assistant: started ...`).
        self.assistant_backend_label = "planner".to_owned();
        self.assistant_provider_label = provider_id.clone();
        self.assistant_model_label = model_id.clone();

        let screen = self.screen_input(&provider_id, &model_id, cancel.clone(), warm)?;
        // CLI harnesses authenticate inside the signed-in PRoot CLI, so they
        // are planned by the harness launcher and never need an HTTP key.
        if let Some(harness) = crate::assistant::model::harness_for_provider(&provider_id) {
            let launcher = self
                .shared
                .launcher()
                .ok_or_else(|| "The terminal is not available for the CLI harness".to_owned())?;
            // Assistant Planner uses its plain-text line protocol only, never
            // MCP tools: passing `None` skips unnecessary `mesa-pilot` init.
            let model = CliPlannerModel::new(harness, launcher, None, model_id)
                .with_workspace(None, None)
                .with_cancel(cancel);
            return Ok(PreparedPlanner {
                model: Box::new(model),
                width,
                height,
                screen,
            });
        }

        // Local commands (Back, scroll, open app) must not wait for weights
        // to load. Only turns that actually need inference acquire the worker.
        let mut local_ensure = if screen.local && screen.direct {
            self.vision_engine()?
        } else if screen.local {
            self.resolve_local_model(&model_id)
                .and_then(|name| self.local_llm_ensure(name))
        } else {
            None
        };
        if let Some(engine) = local_ensure.as_mut() {
            // Someone is waiting with the phone in their hand. A chat reply can wait.
            engine.preempt = true;
        }

        let (adapter, routed) = self.routed_chat_request().await?;
        // An empty Start can load weights while the user is speaking. A
        // typed instant action still runs without touching the model.
        if warm {
            if let Some(engine) = local_ensure.as_ref() {
                engine.prewarm(cancel.clone());
            }
        }
        // Clear any earlier provider when switching to a local model.
        self.assistant
            .grounder
            .set_grounding(Self::grounding_client(&routed));
        Ok(PreparedPlanner {
            model: Box::new(
                ProviderPlannerModel::new(adapter, routed)
                    .with_cancel(cancel)
                    .with_local_llm(local_ensure),
            ),
            width,
            height,
            screen,
        })
    }

    /// Stop the run idempotently, releasing every Assistant-owned resource.
    pub(super) async fn stop_assistant(&mut self) {
        self.stop_assistant_inner(AssistantLifecycleState::Idle, None)
            .await;
    }

    /// Stop the run due to a fatal error, preserving that error instead of
    /// overwriting it with `"Stopped"`.
    pub(super) async fn stop_assistant_with_error(&mut self, error: String) {
        self.stop_assistant_inner(AssistantLifecycleState::Error, Some(error))
            .await;
    }

    async fn stop_assistant_inner(
        &mut self,
        final_state: AssistantLifecycleState,
        error: Option<String>,
    ) {
        self.shared.set_assistant_run_id(0);
        self.shared.pilot().stop_driver();
        let (was_running, handles) = self.assistant.stop_with_handles(final_state, error.clone());
        // Always flush playback, stop TTS, stop mic, stop capture, hide dock.
        let _ = self
            .shared
            .transport
            .host_request("assistant_audio_flush", "");
        let _ = self.shared.transport.host_request("assistant_tts_stop", "");
        let _ = self
            .shared
            .transport
            .host_request("assistant_audio_stop", "");
        let _ = self
            .shared
            .transport
            .host_request("assistant_capture_stop", "");
        let _ = self
            .shared
            .transport
            .host_request("assistant_dock_hide", "1");
        self.emit_assistant_draw(Vec::new()).await;
        self.emit_assistant_confirm(None).await;
        if let Some(err) = error {
            self.emit_assistant_transcript("assistant", err, true).await;
        }
        if was_running {
            log::info!("assistant: stopped");
        }
        // Detach bounded worker join off the Session event loop.
        if !handles.is_empty() {
            tokio::spawn(async move {
                for handle in handles {
                    let _ = tokio::time::timeout(std::time::Duration::from_secs(3), handle).await;
                }
            });
        }
        self.emit_assistant_status().await;
    }

    // Whisper consumes a whole capture per utterance. Keep listening for
    // "continue" even while the running task itself is paused.
    fn rearm_legacy_voice(&mut self) {
        if self.assistant.voice_continuous
            && self.assistant.is_running()
            && self.assistant.speech.is_none()
            && self.assistant.capture.is_none()
            && !self.assistant.denial_latch
            && self.assistant.pending_confirm.is_none()
            && !self.assistant.tts_speaking
        {
            self.assistant.start_recording();
            let _ = self
                .shared
                .transport
                .host_request("assistant_dock_mic_state", "1");
        }
    }

    /// Handle controls before any provider, saved workflow or pending task.
    async fn steer_planner(&mut self, text: &str) -> bool {
        use crate::assistant::control::{parse, Control};
        let Some(command) = parse(text) else {
            return false;
        };
        if command == Control::Stop {
            self.apply_user_stop().await;
            return true;
        }
        if self.assistant.pending_confirm.is_some() || self.assistant.denial_latch {
            return true;
        }
        let Some(run) = self.assistant.active_run.as_mut() else {
            return false;
        };
        let (state, notice) = match command {
            Control::Pause => {
                run.ring.set_privacy_hold(Some("Paused".to_owned()));
                if !run.playback.paused.send_replace(true) {
                    run.resume_thinking = self.assistant.state == AssistantLifecycleState::Thinking;
                }
                (
                    AssistantLifecycleState::Paused,
                    "Paused. Say “continue” to resume.",
                )
            }
            Control::Resume if *run.playback.paused.borrow() => {
                run.ring.set_privacy_hold(None);
                run.playback.paused.send_replace(false);
                let next = if run.resume_thinking {
                    AssistantLifecycleState::Thinking
                } else if self.assistant.voice_continuous {
                    AssistantLifecycleState::Listening
                } else {
                    AssistantLifecycleState::Ready
                };
                (next, "Resumed")
            }
            Control::Faster => {
                run.playback.accelerate();
                (self.assistant.state, "Faster actions for this session")
            }
            Control::Correct => {
                // A correction also resumes a paused run with a new task.
                if *run.playback.paused.borrow() {
                    run.ring.set_privacy_hold(None);
                }
                run.playback.replace(&run.cancel);
                self.assistant.tts_speaking = false;
                let _ = self.shared.transport.host_request("assistant_tts_stop", "");
                return false;
            }
            _ => return false,
        };
        self.assistant.tts_speaking = false;
        let _ = self.shared.transport.host_request("assistant_tts_stop", "");
        self.assistant.transition(state, Some(String::new()), None);
        self.emit_assistant_transcript("system", notice.to_owned(), true)
            .await;
        self.emit_assistant_status().await;
        true
    }

    /// The user has started to speak: get the model and the screen ready, so that only
    /// the task itself is left to read when they stop.
    fn precapture_for_partial_speech(&mut self) {
        let Some(run) = self.assistant.active_run.as_mut() else {
            return;
        };
        if run.speech_precapture_done {
            return;
        }
        run.speech_precapture_done = true;
        self.shared.local_llm().advise_resident();
        // An idle on-phone run reads the screen into its model right away.
        run.playback.heard.notify_one();
        if run.capture_cancel.is_none() || run.ring.is_held().is_some() {
            return;
        }
        let recent = std::time::Duration::from_millis(700);
        if run
            .ring
            .newest()
            .is_some_and(|frame| frame.captured_at.elapsed() < recent)
        {
            return;
        }
        let (worker_tx, cancel) = (self.assistant_worker_tx.clone(), run.cancel.clone());
        let device = PilotPlannerDevice::new(self.shared.pilot()).with_run(
            run.run_id,
            run.ring.clone(),
            worker_tx,
            cancel.clone(),
        );
        tokio::spawn(async move {
            tokio::select! {
                biased;
                () = cancel.cancelled() => {}
                _ = device.photograph() => {}
            }
        });
    }

    pub(super) async fn send_assistant_text(&mut self, text: String) {
        let text = text.trim().to_owned();
        if text.is_empty() {
            return;
        }
        let planner = self.assistant.is_running()
            && self.assistant.settings.backend == AssistantBackendKind::Planner;
        if planner && self.steer_planner(&text).await {
            self.rearm_legacy_voice();
            return;
        }
        if planner
            && self
                .assistant
                .active_run
                .as_ref()
                .is_some_and(|r| *r.playback.paused.borrow())
        {
            self.rearm_legacy_voice();
            self.emit_assistant_transcript(
                "system",
                "Say “continue” or begin a correction with “actually”.".to_owned(),
                true,
            )
            .await;
            return;
        }
        // 1. Explicit "remember this workflow [as <name>]" — strictly opt-in!
        if let Some(requested_name) = mesa_core::assistant::parse_remember_workflow(&text) {
            self.emit_assistant_transcript("user", text, true).await;
            self.save_last_assistant_workflow(requested_name).await;
            return;
        }
        if !self.assistant.is_running() {
            self.assistant.status.error = "Assistant is not running".to_owned();
            self.emit_assistant_status().await;
            self.emit(DaemonBody::Notice(Notice {
                scope: "assistant".to_owned(),
                ok: false,
                text: "Start the assistant before sending it a task".to_owned(),
            }))
            .await;
            return;
        }
        // 2. Match saved procedural workflows before hitting any LLM.
        if let Some(wf) =
            mesa_core::assistant::match_workflow(&text, &self.assistant.workflows).cloned()
        {
            self.emit_assistant_transcript("user", text.clone(), true)
                .await;
            self.run_saved_workflow(wf).await;
            return;
        }
        // Live barge-in (#11): if a Planner task is actively executing/thinking
        // (and not paused or awaiting confirmation), any new spoken/typed task
        // interrupts the in-flight turn immediately and pivots to the new goal.
        let mut barge_in = false;
        let replacement = crate::assistant::control::correction(&text).filter(|_| planner);
        if planner
            && replacement.is_none()
            && self.assistant.state == AssistantLifecycleState::Thinking
            && self.assistant.pending_confirm.is_none()
            && !self.assistant.denial_latch
        {
            if let Some(run) = self.assistant.active_run.as_mut() {
                run.playback.replace(&run.cancel);
                self.assistant.tts_speaking = false;
                let _ = self.shared.transport.host_request("assistant_tts_stop", "");
                barge_in = true;
            }
        }
        let redirect_text = replacement.unwrap_or(&text);
        let task = if (replacement.is_some() || barge_in) && !self.assistant.last_task.is_empty() {
            let earlier: String = self.assistant.last_task.chars().take(400).collect();
            format!(
                "Previous request (context only): {earlier}\nReplacement: {redirect_text}\nUse the current screen. Do not repeat completed actions."
            )
        } else {
            text.clone()
        };
        // Track the user request so an explicit later "remember this workflow"
        // captures a clean semantic step trace (never auto-saved).
        self.assistant.last_task = text.clone();
        self.assistant.last_trace.clear();
        self.assistant
            .last_trace
            .push(mesa_core::assistant::RecordedStep::Goal {
                summary: text.clone(),
            });
        self.emit(DaemonBody::AssistantWorkflowSaveable(
            !self.assistant.last_trace.is_empty(),
        ))
        .await;
        // Live backends consume text directly on their own channel.
        if let Some(live) = self.assistant.live.as_ref() {
            live.send_text(text.clone());
            self.emit_assistant_transcript("user", text, true).await;
            return;
        }
        if let Err(err) = self.assistant.enqueue_task(task) {
            self.assistant.status.error = err.to_owned();
            self.emit_assistant_status().await;
            self.emit(DaemonBody::Notice(Notice {
                scope: "assistant".to_owned(),
                ok: false,
                text: err.to_owned(),
            }))
            .await;
            return;
        }
        self.emit_assistant_transcript("user", text, true).await;
        self.assistant
            .transition(AssistantLifecycleState::Thinking, Some(String::new()), None);
        self.emit_assistant_status().await;
    }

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
    async fn rename_assistant_workflow(&mut self, id: String, name: String) {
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
    async fn delete_assistant_workflow(&mut self, id: String) {
        self.conv(ConvCmd::DeleteAssistantWorkflow { id: id.clone() });
        self.assistant.workflows.retain(|w| w.id != id);
        self.emit_assistant_workflows().await;
    }

    /// Execute a matched saved workflow using hybrid replay: deterministic
    /// steps (`open`, `key`, `tap_label`) run directly with zero LLM calls,
    /// and dynamic `act_goal` steps are handed as compact focused prompts.
    async fn run_saved_workflow(&mut self, wf: mesa_proto::AssistantWorkflowInfo) {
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
                    live.send_text(line);
                } else {
                    let _ = self.assistant.enqueue_task(line);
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
                live.send_text(prompt);
            } else {
                let _ = self.assistant.enqueue_task(prompt);
            }
        }
        self.assistant
            .transition(AssistantLifecycleState::Thinking, Some(String::new()), None);
        self.emit_assistant_status().await;
    }

    /// Answer a risky-action confirmation using the single actor registry.
    pub(super) async fn answer_assistant_confirm(&mut self, confirm_id: &str, approved: bool) {
        match self.assistant.answer_confirm(confirm_id, approved) {
            Some(answer) => {
                if !answer {
                    let _ = self
                        .shared
                        .transport
                        .host_request("assistant_audio", "stop");
                    let _ = self
                        .shared
                        .transport
                        .host_request("assistant_dock_mic_state", "0");
                }
                self.emit_assistant_confirm(None).await;
                self.emit_assistant_transcript(
                    "system",
                    if answer {
                        "Approved".to_owned()
                    } else {
                        "Denied".to_owned()
                    },
                    true,
                )
                .await;
                self.emit_assistant_status().await;
            }
            None => log::debug!("confirmation {confirm_id} is no longer pending"),
        }
    }

    /// Handle real Android microphone / AudioRecord state reported via JNI.
    ///
    /// Guarantees `Listening` is shown only after Android confirms capture
    /// actually started, and surfaces permission/promotion/init failures even
    /// when the Activity is detached.
    pub(super) async fn on_assistant_audio_state(
        &mut self,
        run_id: u64,
        _request_id: u64,
        state: String,
        message: String,
    ) {
        let active_id = self.assistant.active_run_id();
        if run_id != 0 && run_id != active_id {
            log::debug!("ignoring stale audio state run={run_id} active={active_id}");
            return;
        }
        if !self.assistant.is_running() {
            return;
        }
        match state.as_str() {
            "prepared" => {
                log::debug!("assistant microphone permission prepared by Activity");
            }
            "started" => {
                if self.assistant.settings.backend == AssistantBackendKind::Planner {
                    self.assistant.voice_continuous = true;
                    let data = self.shared.data_dir().to_path_buf();
                    if crate::assistant::packs::installed(&data, false) {
                        if let Some(run) = self.assistant.active_run.as_ref() {
                            let mic = crate::assistant::speech::Microphone::open(
                                data,
                                self.shared.transport.clone(),
                                self.assistant.speech_pool.clone(),
                                run.run_id,
                                self.assistant_worker_tx.clone(),
                                &run.cancel,
                                !self.assistant.npu_paused,
                            );
                            self.assistant.mic = true;
                            self.assistant.speech = Some(mic);
                            self.assistant.speech_note = "Loading English speech…".into();
                            self.emit_speech_pack().await;
                        }
                    } else {
                        self.assistant.start_recording();
                    }
                } else {
                    self.assistant.mic = true;
                }
                self.assistant.transition(
                    AssistantLifecycleState::Listening,
                    Some(String::new()),
                    None,
                );
                let _ = self
                    .shared
                    .transport
                    .host_request("assistant_dock_mic_state", "1");
                self.emit_assistant_status().await;
            }
            "tts_done" => {
                self.assistant.tts_speaking = false;
                if self.assistant.voice_continuous
                    && matches!(
                        self.assistant.state,
                        AssistantLifecycleState::Speaking | AssistantLifecycleState::Ready
                    )
                {
                    self.resume_continuous_voice_listening().await;
                } else if self.assistant.state == AssistantLifecycleState::Speaking {
                    self.assistant
                        .transition(AssistantLifecycleState::Ready, None, None);
                    self.emit_assistant_status().await;
                }
            }
            "stopped" => {
                self.assistant.mic = false;
                self.assistant.speech = None;
                self.assistant.voice_continuous = false;
                let _ = self
                    .shared
                    .transport
                    .host_request("assistant_dock_mic_state", "0");
                if self.assistant.state == AssistantLifecycleState::Listening {
                    self.assistant
                        .transition(AssistantLifecycleState::Ready, None, None);
                }
                self.emit_assistant_status().await;
            }
            "permission_denied" | "promotion_failed" | "init_failed" | "read_failed" => {
                self.assistant.speech = None;
                self.assistant.voice_continuous = false;
                self.assistant.tts_speaking = false;
                self.assistant.finish_recording();
                let _ = self
                    .shared
                    .transport
                    .host_request("assistant_dock_mic_state", "0");
                let reason = if message.trim().is_empty() {
                    match state.as_str() {
                        "permission_denied" => {
                            "Microphone permission denied. Open Mesa to grant RECORD_AUDIO."
                        }
                        "promotion_failed" => {
                            "Could not start microphone foreground service. Open Mesa and try again."
                        }
                        "init_failed" => "Microphone failed to initialize on this device.",
                        _ => "Microphone read error occurred.",
                    }
                    .to_owned()
                } else {
                    message
                };
                self.report_voice_error(&reason).await;
            }
            _ => log::debug!("unhandled assistant audio state: {state}"),
        }
    }

    /// Microphone audio from the host shim.
    pub(super) async fn on_assistant_audio(&mut self, pcm: Vec<u8>) {
        if !self.assistant.is_running() {
            return;
        }
        if let Some(mic) = self.assistant.speech.as_ref() {
            let protected = self.assistant.pending_confirm.is_some() || self.assistant.tts_speaking;
            match mic.feed(pcm, protected) {
                crate::assistant::speech::FeedOutcome::Sent
                | crate::assistant::speech::FeedOutcome::Closed => {}
                crate::assistant::speech::FeedOutcome::Full => {
                    self.stop_planner_voice().await;
                    self.report_voice_error("Speech could not keep up. Please restart the mic.")
                        .await;
                }
            }
            return;
        }
        if self.assistant.is_recording() {
            if let Some(capture) = self.assistant.push_audio(&pcm, std::time::Instant::now()) {
                // In continuous voice mode keep AudioRecord + MICROPHONE FGS
                // alive across turns so background apps (TikTok, X, ...) never
                // lose mic eligibility; just dim the dock indicator while
                // transcribing/acting.
                if !self.assistant.voice_continuous {
                    let _ = self
                        .shared
                        .transport
                        .host_request("assistant_audio", "stop");
                }
                let _ = self
                    .shared
                    .transport
                    .host_request("assistant_dock_mic_state", "0");
                // Pass the finished capture directly — never take it twice!
                self.finish_planner_voice_capture(capture).await;
            }
            return;
        }
        if let Some(live) = self.assistant.live.as_ref() {
            live.feed_audio(pcm);
        }
    }

    /// One MediaProjection frame; pushed into the active run's isolated ring.
    pub(super) async fn on_assistant_frame(&mut self, jpeg: Vec<u8>, width: u32, height: u32) {
        if !self.assistant.is_running() {
            return;
        }
        if let Some(ring) = self.assistant.active_ring() {
            if ring.projection_only() && ring.is_held().is_none() {
                crate::assistant::capture::note_external_frame();
                crate::assistant::push_external_frame(&ring, jpeg, width, height, String::new())
                    .await;
            }
        }
    }

    /// Persist and apply new settings without ever letting normal settings
    /// writes forge, remove or replace disclosure consent.
    async fn set_assistant_settings(&mut self, mut settings: AssistantSettings) {
        let was_running = self.assistant.is_running();
        let prev = self.assistant.settings.clone();
        // Protect authoritative consent state.
        settings.disclosure_accepted = prev.disclosure_accepted;
        settings.disclosed_providers = prev.disclosed_providers.clone();
        if was_running {
            // Only `spoken_replies` may change while a run is active.
            let mut locked = prev.clone();
            locked.spoken_replies = settings.spoken_replies;
            self.assistant.settings = locked;
            if !self.assistant.settings.spoken_replies {
                self.assistant.tts_speaking = false;
                let _ = self.shared.transport.host_request("assistant_tts_stop", "");
                let _ = self
                    .shared
                    .transport
                    .host_request("assistant_audio_flush", "");
                if self.assistant.state == AssistantLifecycleState::Speaking {
                    if self.assistant.voice_continuous {
                        let _ = self.assistant.resume_continuous_listening();
                        let _ = self
                            .shared
                            .transport
                            .host_request("assistant_dock_mic_state", "1");
                    } else {
                        self.assistant
                            .transition(AssistantLifecycleState::Ready, None, None);
                    }
                }
            }
        } else {
            self.assistant.settings = settings;
            self.assistant.status.mode = self.assistant.settings.mode;
            self.assistant.status.backend = self.assistant.settings.backend;
            self.assistant.status.error.clear();
        }
        let json = self.assistant.settings_json();
        let (reply, receiver) = oneshot::channel();
        self.conv(ConvCmd::SetMetaAck {
            key: SETTINGS_KEY.to_owned(),
            value: Some(json.clone()),
            reply,
        });
        if let Ok(Err(err)) = receiver.await {
            log::error!("assistant settings persist failed: {err}");
            self.assistant.settings = prev;
            self.assistant.status.error = format!("Could not save Assistant settings: {err}");
            self.emit_assistant_status().await;
            return;
        }
        self.emit_setting_patch(SETTINGS_KEY, json).await;
        self.send_app_snapshot().await;
        self.emit_assistant_status().await;
    }

    /// Record an accepted disclosure.
    ///
    /// Vendors are merged, never replaced, so consenting to a new provider
    /// keeps the earlier ones valid. Both the session's cached settings and
    /// the live [`AssistantActor`] are updated, then the merged blob is
    /// persisted and pushed back to the UI.
    async fn accept_assistant_disclosure(&mut self, providers: Vec<String>) {
        let prev = self.assistant.settings.clone();
        let merged = mesa_proto::merge_disclosed_providers(
            &self.assistant.settings.disclosed_providers,
            &providers,
        );
        self.assistant.settings.disclosed_providers = merged;
        self.assistant.settings.disclosure_accepted = true;
        self.assistant.status.error = String::new();
        let json = self.assistant.settings_json();
        let (reply, receiver) = oneshot::channel();
        self.conv(ConvCmd::SetMetaAck {
            key: SETTINGS_KEY.to_owned(),
            value: Some(json.clone()),
            reply,
        });
        if let Ok(Err(err)) = receiver.await {
            log::error!("assistant disclosure persist failed: {err}");
            self.assistant.settings = prev;
            self.assistant.status.error = format!("Could not save disclosure consent: {err}");
            self.emit_assistant_status().await;
            return;
        }
        self.emit_setting_patch(SETTINGS_KEY, json).await;
        self.send_app_snapshot().await;
        self.emit_assistant_status().await;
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
            .check_disclosure(mesa_proto::AssistantBackendKind::GeminiLiveDuplex1, "")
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

    /// Bounded wait used by every fixture assertion: a missing frame fails the
    /// test with the expected description instead of hanging it.
    const WAIT_LIMIT: std::time::Duration = std::time::Duration::from_secs(5);
    const WAIT_STEP: std::time::Duration = std::time::Duration::from_millis(10);

    /// Reusable Assistant fixture: a real Session over a real temporary
    /// SQLite writer, a recording transport and the decoded frame stream.
    ///
    /// [`live_rig`] drops the writer receiver, so nothing it does is durable
    /// and every `conv` command is lost. This fixture keeps
    /// [`crate::writer::spawn_writer`] alive on a temporary database, feeds
    /// real serialized [`mesa_proto::ClientBody`] commands through
    /// [`crate::session::Session::on_inbound`], and decodes what the actor
    /// emits with [`mesa_proto::decode_daemon_frame`].
    struct AssistantRig {
        session: crate::session::Session,
        transport: Arc<crate::transport::RecordingTransport>,
        /// Frames the actor emitted, in order, before decoding.
        outbound: tokio::sync::mpsc::Receiver<Vec<u8>>,
        /// Raw frames already drained from `outbound`.
        seen: Vec<Vec<u8>>,
        writer_tx: std::sync::mpsc::Sender<crate::writer::WriterCmd>,
        writer: Option<std::thread::JoinHandle<()>>,
        _dir: tempfile::TempDir,
        /// Client epoch the fixture's frames are stamped with.
        epoch: u64,
        seq: u64,
    }

    impl AssistantRig {
        fn new() -> Self {
            let dir = tempfile::tempdir().expect("tempdir");
            let db_path = dir.path().join("assistant.sqlite3");
            let store = mesa_core::SqliteStore::open(&db_path).expect("assistant store");
            let (writer_tx, writer) =
                crate::writer::spawn_writer(store, db_path).expect("writer thread");
            let transport = Arc::new(crate::transport::RecordingTransport::new());
            let shared = Arc::new(crate::shared::Shared::new(
                transport.clone(),
                dir.path().to_path_buf(),
            ));
            // The pump normally mints the epoch on attach; the fixture is its
            // own client, so it does that here and fences every command.
            let epoch = shared.bump_epoch();
            let (outbound_tx, outbound) = tokio::sync::mpsc::channel(256);
            let session = crate::session::Session::new(shared, writer_tx.clone(), outbound_tx);
            Self {
                session,
                transport,
                outbound,
                seen: Vec::new(),
                writer_tx,
                writer: Some(writer),
                _dir: dir,
                epoch,
                seq: 0,
            }
        }

        /// Deliver one real client command, exactly as the pump would.
        async fn send(&mut self, body: mesa_proto::ClientBody) {
            self.seq += 1;
            let frame = mesa_proto::ClientFrame {
                client_epoch: self.epoch,
                seq: self.seq,
                body,
            };
            let bytes = mesa_proto::encode_client_frame(&frame).expect("encode client frame");
            self.session.on_inbound(bytes).await;
        }

        /// Move every pending frame into `seen`.
        fn drain(&mut self) {
            while let Ok(bytes) = self.outbound.try_recv() {
                self.seen.push(bytes);
            }
        }

        /// Every emitted daemon frame, decoded from its real bytes.
        fn frames(&mut self) -> Vec<mesa_proto::DaemonFrame> {
            self.drain();
            self.seen
                .iter()
                .filter_map(|bytes| mesa_proto::decode_daemon_frame(bytes).ok())
                .collect()
        }

        /// Every emitted daemon body, in order.
        fn bodies(&mut self) -> Vec<mesa_proto::DaemonBody> {
            self.frames().into_iter().map(|frame| frame.body).collect()
        }

        /// Host requests the transport received: `(kind, payload)`.
        fn host_requests(&self) -> Vec<(String, String)> {
            self.transport.host_requests()
        }

        /// Wait for the first body matching `predicate`, or `None` when the
        /// bounded limit expires: a failed wait can never hang the test.
        async fn try_wait_for_body(
            &mut self,
            limit: std::time::Duration,
            mut predicate: impl FnMut(&mesa_proto::DaemonBody) -> bool,
        ) -> Option<mesa_proto::DaemonBody> {
            let started = std::time::Instant::now();
            loop {
                if let Some(body) = self.bodies().into_iter().find(|body| predicate(body)) {
                    return Some(body);
                }
                if started.elapsed() >= limit {
                    return None;
                }
                tokio::time::sleep(WAIT_STEP).await;
            }
        }

        /// [`Self::try_wait_for_body`] with the fixture's standard limit.
        async fn wait_for_body(
            &mut self,
            what: &str,
            predicate: impl FnMut(&mesa_proto::DaemonBody) -> bool,
        ) -> mesa_proto::DaemonBody {
            self.try_wait_for_body(WAIT_LIMIT, predicate)
                .await
                .unwrap_or_else(|| panic!("timed out waiting for {what}"))
        }

        /// Wait for the first host request of `kind`, or `None` on timeout.
        async fn try_wait_for_host_request(
            &self,
            kind: &str,
            limit: std::time::Duration,
        ) -> Option<(String, String)> {
            let started = std::time::Instant::now();
            loop {
                if let Some(request) = self
                    .host_requests()
                    .into_iter()
                    .find(|(received, _)| received == kind)
                {
                    return Some(request);
                }
                if started.elapsed() >= limit {
                    return None;
                }
                tokio::time::sleep(WAIT_STEP).await;
            }
        }

        /// Stop the writer and join it: no thread outlives the test.
        fn shutdown(&mut self) {
            let _ = self.writer_tx.send(crate::writer::WriterCmd::Shutdown);
            if let Some(handle) = self.writer.take() {
                handle.join().expect("the writer thread exits");
            }
        }
    }

    impl Drop for AssistantRig {
        fn drop(&mut self) {
            let _ = self.writer_tx.send(crate::writer::WriterCmd::Shutdown);
            if let Some(handle) = self.writer.take() {
                let _ = handle.join();
            }
        }
    }

    /// A real command produces real daemon frames with the rig's epoch and
    /// monotonic sequence numbers, plus an inspectable dock request.
    #[tokio::test]
    async fn the_fixture_observes_real_frames_and_host_requests() {
        let mut rig = AssistantRig::new();
        rig.session.assistant.settings.disclosure_accepted = true;
        rig.session.assistant.settings.provider_id = "local-gguf".to_owned();
        rig.session.assistant.settings.model_id = "qwen2.5-3b.gguf".to_owned();
        rig.send(mesa_proto::ClientBody::StartAssistant {
            mode: mesa_proto::AssistantMode::Guide,
            backend: mesa_proto::AssistantBackendKind::Planner,
            prompt: String::new(),
        })
        .await;
        rig.wait_for_body("an AssistantStatus frame", |body| {
            matches!(body, mesa_proto::DaemonBody::AssistantStatus(_))
        })
        .await;
        let frames = rig.frames();
        assert!(
            frames.iter().all(|frame| frame.client_epoch == rig.epoch),
            "every frame carries the client epoch"
        );
        assert!(
            frames.windows(2).all(|pair| pair[0].seq < pair[1].seq),
            "sequence numbers are monotonic"
        );
        assert!(
            rig.try_wait_for_host_request("assistant_dock_show", WAIT_LIMIT)
                .await
                .is_some(),
            "the dock request is inspectable: {:?}",
            rig.host_requests()
        );
        rig.shutdown();
    }

    /// The fixture's writer is a real SQLite thread: settings written through
    /// the actor survive a reload from the database.
    #[tokio::test]
    async fn the_fixture_persists_settings_through_the_real_writer() {
        let mut rig = AssistantRig::new();
        let settings = mesa_proto::AssistantSettings {
            spoken_replies: true,
            provider_id: "local-gguf".to_owned(),
            ..mesa_proto::AssistantSettings::default()
        };
        rig.send(mesa_proto::ClientBody::SetAssistantSettings(settings))
            .await;
        rig.wait_for_body("the assistant_settings AppPatch", |body| {
            matches!(
                body,
                mesa_proto::DaemonBody::AppPatch(mesa_proto::AppPatch::SettingChanged {
                    key,
                    ..
                }) if key == "assistant_settings"
            )
        })
        .await;
        // Forget the cached copy, then read it back the way a cold start does.
        rig.session.assistant.settings = mesa_proto::AssistantSettings::default();
        rig.session.load_assistant_settings().await;
        assert!(
            rig.session.assistant.settings.spoken_replies,
            "the writer thread persisted the settings"
        );
        assert_eq!(rig.session.assistant.settings.provider_id, "local-gguf");
        rig.shutdown();
    }

    /// A command with no active run still yields a real status frame carrying
    /// the error, and the matching host request.
    #[tokio::test]
    async fn a_command_without_a_run_reports_a_real_frame() {
        let mut rig = AssistantRig::new();
        rig.send(mesa_proto::ClientBody::AssistantSendText {
            text: "open Settings".to_owned(),
        })
        .await;
        let status = rig
            .wait_for_body("the refusal status", |body| {
                matches!(
                    body,
                    mesa_proto::DaemonBody::AssistantStatus(status)
                        if status.error.contains("not running")
                )
            })
            .await;
        assert!(matches!(status, mesa_proto::DaemonBody::AssistantStatus(_)));
        assert!(rig
            .host_requests()
            .iter()
            .any(|(kind, _)| kind == "assistant_status"));
        rig.shutdown();
    }

    /// A wait for something that never arrives returns in bounded time.
    #[tokio::test]
    async fn a_failed_wait_times_out_instead_of_hanging() {
        let mut rig = AssistantRig::new();
        let started = std::time::Instant::now();
        let missed = rig
            .try_wait_for_body(std::time::Duration::from_millis(50), |_| false)
            .await;
        assert!(missed.is_none());
        assert!(
            started.elapsed() < std::time::Duration::from_secs(2),
            "the bounded wait gave up promptly"
        );
        rig.shutdown();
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

    #[tokio::test]
    async fn sending_a_task_announces_thinking_and_echoes_it() {
        use mesa_proto::{AssistantBackendKind, AssistantMode, DaemonBody};

        let (mut session, mut outbound, _dir) = live_rig_with_outbound();
        session
            .assistant
            .begin(AssistantMode::Act, AssistantBackendKind::Planner);
        let mut task_rx = session
            .assistant
            .attach_task_channel()
            .expect("run task channel");
        session.assistant.settings.mode = AssistantMode::Act;
        session.assistant.settings.backend = AssistantBackendKind::Planner;

        session.send_assistant_text("open YouTube".to_owned()).await;
        let bodies = drain_bodies(&mut outbound);

        // The user's line is echoed so it shows up in Recent.
        assert!(
            bodies.iter().any(|body| matches!(
                body,
                DaemonBody::AssistantTranscript { role, text, .. }
                    if role == "user" && text == "open YouTube"
            )),
            "the task must be echoed: {bodies:?}"
        );
        // The dock leaves Listening immediately.
        assert_eq!(session.assistant.status.label, "Thinking");
        assert!(session.assistant.status.running);
        assert!(bodies.iter().any(|body| matches!(
            body,
            DaemonBody::AssistantStatus(status) if status.label == "Thinking"
        )));
        // The text reaches this run's isolated task channel.
        assert_eq!(task_rx.try_recv().ok().as_deref(), Some("open YouTube"));
    }

    #[tokio::test]
    async fn speech_test_is_exclusive_and_a_cancelled_result_cannot_enable_npu() {
        use crate::assistant::{packs, AssistantWorkerEvent};
        use mesa_proto::{AssistantBackendKind, AssistantMode};

        let (mut session, _outbound, _dir) = live_rig_with_outbound();
        for npu in [false, true] {
            let dir = packs::directory(session.shared.data_dir(), npu);
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join("ready"), b"160ms").unwrap();
        }
        session.assistant.npu_paused = true;
        session.assistant.speech_pool.seed_for_test("qnn");
        assert!(session.assistant.speech_pool.is_warm());
        session.test_assistant_npu(false).await;
        assert!(!session.assistant.speech_pool.is_warm());
        assert!(session.assistant.speech_test.is_some());
        session.change_speech_pack(true, true).await;
        assert!(!session.assistant.speech_busy);
        session
            .start_assistant(
                AssistantMode::Act,
                AssistantBackendKind::Planner,
                String::new(),
            )
            .await;
        assert!(!session.assistant.is_running());
        session.test_assistant_npu(true).await;
        let success = || AssistantWorkerEvent::SpeechTest {
            results: Some((Ok("warm".into()), Ok("warm".into()))),
        };
        session.on_assistant_worker_event(success()).await;
        assert!(session.assistant.speech_test.is_none());
        assert!(session.assistant.npu_paused);
        session.test_assistant_npu(false).await;
        session.on_assistant_worker_event(success()).await;
        assert!(!session.assistant.npu_paused);
    }

    #[tokio::test]
    async fn npu_failure_survives_cpu_start_and_a_fresh_assistant_run() {
        use crate::assistant::AssistantWorkerEvent;
        use mesa_proto::{AssistantBackendKind, AssistantMode};

        let (mut session, _outbound, _dir) = live_rig_with_outbound();
        session
            .assistant
            .begin(AssistantMode::Act, AssistantBackendKind::Planner);
        let run_id = session.assistant.active_run_id();
        session
            .on_assistant_worker_event(AssistantWorkerEvent::NpuFailed {
                run_id,
                reason: "QNN deviceCreate · code 14001".into(),
                started: false,
            })
            .await;
        session
            .on_assistant_worker_event(AssistantWorkerEvent::SpeechStatus {
                run_id,
                text: "English · CPU".into(),
            })
            .await;
        assert!(session.assistant.speech_report.contains("14001"));
        assert_eq!(session.assistant.speech_note, "English · CPU");
        session.stop_assistant().await;
        session
            .assistant
            .begin(AssistantMode::Act, AssistantBackendKind::Planner);
        assert!(session.assistant.npu_paused);
        session.test_assistant_npu(false).await;
        assert!(session.assistant.speech_test.is_none());
    }

    #[tokio::test]
    async fn voice_controls_do_not_replay_or_submit_unfinished_speech() {
        use crate::assistant::AssistantWorkerEvent;
        use mesa_proto::{AssistantBackendKind, AssistantMode};

        let (mut session, _outbound, _dir) = live_rig_with_outbound();
        session
            .assistant
            .begin(AssistantMode::Act, AssistantBackendKind::Planner);
        let mut tasks = session.assistant.attach_task_channel().unwrap();
        session.assistant.settings.backend = AssistantBackendKind::Planner;
        session.assistant.voice_continuous = true;
        let run_id = session.assistant.active_run_id();
        let heard = |text: &str, done| AssistantWorkerEvent::SpeechText {
            run_id,
            text: text.into(),
            done,
        };
        session
            .on_assistant_worker_event(heard("Open", false))
            .await;
        assert!(tasks.try_recv().is_err());
        session
            .on_assistant_worker_event(heard("Open Maps.", true))
            .await;
        let first = tasks.try_recv().unwrap();
        session
            .on_assistant_worker_event(heard("Wait.", true))
            .await;
        assert!(session.assistant.is_recording());
        assert!(*session
            .assistant
            .active_run
            .as_ref()
            .unwrap()
            .playback
            .paused
            .borrow());
        let ring = session.assistant.active_ring().unwrap();
        assert!(ring.is_held().is_some());
        session
            .on_assistant_worker_event(heard("Continue.", true))
            .await;
        assert!(!first.1.is_cancelled());
        assert_eq!(session.assistant.status.label, "Thinking");
        assert!(tasks.try_recv().is_err());
        assert!(ring.is_held().is_none());
        session
            .on_assistant_worker_event(heard("Wait.", true))
            .await;
        assert!(ring.is_held().is_some());
        session
            .on_assistant_worker_event(heard("No, open Music.", true))
            .await;
        assert!(first.1.is_cancelled());
        assert!(ring.is_held().is_none());
        let replacement = tasks.try_recv().unwrap();
        assert!(
            replacement.0.contains("open Music."),
            "replacement must carry the redirected instruction: {}",
            replacement.0
        );
        assert!(!replacement.1.is_cancelled());
        assert!(tasks.try_recv().is_err());
    }

    #[tokio::test]
    async fn cpu_is_default_on_cold_start_without_npu_stall() {
        let (session, _outbound, _dir) = live_rig_with_outbound();
        assert!(
            session.assistant.npu_paused,
            "CPU Nemotron must be default until a benchmark proves NPU is faster"
        );
    }

    #[tokio::test]
    async fn live_barge_in_interrupts_active_thinking_task_without_prefix() {
        use crate::assistant::AssistantWorkerEvent;
        use mesa_proto::{AssistantBackendKind, AssistantMode};

        let (mut session, _outbound, _dir) = live_rig_with_outbound();
        session
            .assistant
            .begin(AssistantMode::Act, AssistantBackendKind::Planner);
        let mut tasks = session.assistant.attach_task_channel().unwrap();
        session.assistant.settings.backend = AssistantBackendKind::Planner;
        session.assistant.voice_continuous = true;
        let run_id = session.assistant.active_run_id();
        let heard = |text: &str, done| AssistantWorkerEvent::SpeechText {
            run_id,
            text: text.into(),
            done,
        };
        session
            .on_assistant_worker_event(heard("Open YouTube", true))
            .await;
        let first = tasks.try_recv().unwrap();
        assert_eq!(session.assistant.status.label, "Thinking");
        assert!(!first.1.is_cancelled());
        // Speaking a brand-new task while Thinking immediately cancels the active turn.
        session
            .on_assistant_worker_event(heard("Open Settings", true))
            .await;
        assert!(
            first.1.is_cancelled(),
            "live barge-in must cancel the in-flight task without needing 'actually'"
        );
        let pivoted = tasks.try_recv().unwrap();
        assert!(pivoted.0.contains("Open YouTube"));
        assert!(pivoted.0.contains("Open Settings"));
        assert!(!pivoted.1.is_cancelled());
    }

    #[tokio::test]
    async fn sending_a_task_while_stopped_explains_instead_of_dropping_it() {
        use mesa_proto::DaemonBody;

        let (mut session, mut outbound, _dir) = live_rig_with_outbound();
        session.send_assistant_text("open YouTube".to_owned()).await;
        let bodies = drain_bodies(&mut outbound);
        assert!(bodies.iter().any(|body| matches!(
            body,
            DaemonBody::Notice(notice) if !notice.ok && notice.scope == "assistant"
        )));
        assert_eq!(session.assistant.status.error, "Assistant is not running");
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
    async fn accepting_a_second_provider_merges_and_unlocks_start() {
        use mesa_proto::{AssistantBackendKind, AssistantSettings};

        let (mut session, _outbound, _dir) = live_rig_with_outbound();
        session.assistant.settings = AssistantSettings {
            backend: AssistantBackendKind::Planner,
            provider_id: "opencode".to_owned(),
            disclosure_accepted: false,
            ..AssistantSettings::default()
        };
        session
            .accept_assistant_disclosure(vec!["opencode".to_owned()])
            .await;
        // Switching to the CLI harness must not revoke the earlier consent.
        session.assistant.settings.provider_id = "cli-agy".to_owned();
        session
            .accept_assistant_disclosure(vec!["cli-agy".to_owned()])
            .await;

        assert_eq!(
            session.assistant.settings.disclosed_providers,
            ["opencode", "cli-agy"]
        );
        assert!(session.assistant.settings.disclosure_accepted);
        // Both picks now pass the gate the daemon uses on Start.
        for provider in ["opencode", "cli-agy"] {
            session.assistant.settings.provider_id = provider.to_owned();
            assert_eq!(
                session
                    .assistant
                    .check_disclosure(AssistantBackendKind::Planner, ""),
                Ok(()),
                "{provider} must be startable after its disclosure"
            );
        }
        // Accepting the same vendor twice does not duplicate it.
        session
            .accept_assistant_disclosure(vec!["cli-agy".to_owned(), "cli-agy".to_owned()])
            .await;
        assert_eq!(
            session.assistant.settings.disclosed_providers,
            ["opencode", "cli-agy"]
        );
    }

    #[tokio::test]
    async fn setting_assistant_settings_broadcasts_without_forging_consent() {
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
        assert!(
            !session.assistant.settings.disclosure_accepted,
            "normal SetAssistantSettings must never forge disclosure consent"
        );
        assert!(session.assistant.settings.disclosed_providers.is_empty());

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
        assert!(!patched.disclosure_accepted);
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

    #[tokio::test]
    async fn an_empty_planner_start_listens_and_accepts_follow_up_text() {
        use mesa_proto::{AssistantBackendKind, AssistantMode, DaemonBody};

        let (mut session, mut outbound, _dir) = live_rig_with_outbound();
        session.assistant.settings.disclosure_accepted = true;
        // The rig keys some providers; drop every key so the picked one is
        // the only possible choice and its missing key is what refuses.
        for provider_id in mesa_proto::PROVIDER_IDS {
            session.shared.set_provider_key(provider_id, "");
        }
        session.assistant.settings.provider_id = "deepseek".to_owned();
        session.assistant.settings.model_id = "deepseek-chat".to_owned();
        session.assistant.settings.disclosed_providers = vec!["deepseek".to_owned()];
        session
            .start_assistant(
                AssistantMode::Guide,
                AssistantBackendKind::Planner,
                String::new(),
            )
            .await;
        // The key is missing, so the start is refused out loud, never silently,
        // and the actor does not pretend to be running.
        assert!(!session.assistant.is_running());
        assert!(!session.assistant.status.error.is_empty());
        // ...and never silently.
        let bodies = drain_bodies(&mut outbound);
        assert!(bodies.iter().any(|body| matches!(
            body,
            DaemonBody::AssistantStatus(status) if !status.error.is_empty()
        )));
        assert!(bodies
            .iter()
            .any(|body| matches!(body, DaemonBody::Notice(notice) if !notice.ok)));
    }

    /// After a task the dock receives a structured status payload with
    /// `running: true`, never the legacy `assistant_dock_status` string.
    #[tokio::test]
    async fn a_finished_turn_resets_the_dock_to_listening() {
        let (mut session, transport, _dir) = live_rig();
        session
            .post_assistant_task_status("Listening", "described the screen")
            .await;
        let requests = transport.host_requests();
        assert!(
            !requests
                .iter()
                .any(|(kind, _)| kind == "assistant_dock_status" || kind == "daemon_body"),
            "obsolete host requests must never be sent: {requests:?}"
        );
        let status = requests
            .iter()
            .find(|(kind, _)| kind == "assistant_status")
            .map(|(_, payload)| payload.clone())
            .expect("assistant_status is pushed");
        let json: serde_json::Value =
            serde_json::from_str(&status).expect("assistant_status is structured JSON");
        assert_eq!(
            json.get("label").and_then(|v| v.as_str()),
            Some("Listening")
        );
        assert_eq!(json.get("running").and_then(|v| v.as_bool()), Some(true));
        assert_eq!(
            json.get("last_result").and_then(|v| v.as_str()),
            Some("described the screen")
        );
    }

    #[tokio::test]
    async fn vision_routes_are_explicit_and_keep_text_models_image_free() {
        let mut rig = AssistantRig::new();
        let session = &mut rig.session;
        let cancel = CancellationToken::new();
        let text = session
            .screen_input("local-gguf", "text.gguf", cancel.clone(), false)
            .unwrap();
        assert!(!text.direct && text.reader.is_none());

        for name in ["reader.gguf", "mmproj.gguf"] {
            let file = session.local_llm_ensure(name.into()).unwrap().request.path;
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(file, b"GGUF").unwrap();
        }
        session.assistant.settings.screen_model = "reader.gguf".into();
        session.assistant.settings.screen_projector = "mmproj.gguf".into();
        let vision = session
            .screen_input("local-gguf", "reader.gguf", cancel.clone(), false)
            .unwrap();
        assert!(vision.direct && vision.local && vision.reader.is_none());
        for provider in ["local-llm", "cli-claude", "cli-agy", "cli-deepseek"] {
            let route = session
                .screen_input(provider, "text.gguf", cancel.clone(), false)
                .unwrap();
            assert!(!route.direct && route.reader.is_none(), "{provider}");
        }
        for describe_only in [true, false] {
            session.assistant.settings.describe_only = describe_only;
            let route = session
                .screen_input("openai", "model", cancel.clone(), false)
                .unwrap();
            assert_eq!(route.direct, !describe_only);
            assert!(route.reader.is_none());
        }
        session.assistant.settings.screen_projector = "missing.gguf".into();
        assert!(session.vision_engine().is_err());
        rig.shutdown();
    }

    #[tokio::test]
    async fn local_planner_never_uses_http_screen_grounding() {
        let mut rig = AssistantRig::new();
        for provider in ["local-gguf", "local-llm"] {
            rig.session.assistant.settings.provider_id = provider.to_owned();
            rig.session.assistant.settings.model_id = "selected.gguf".to_owned();
            let (_, routed) = rig.session.routed_chat_request().await.unwrap();
            assert!(crate::session::Session::grounding_client(&routed).is_none());
        }
        rig.shutdown();
    }

    #[tokio::test]
    async fn local_planner_is_ready_for_commands_before_inference_loads() {
        use mesa_proto::{AssistantBackendKind, AssistantMode};

        let (mut session, transport, _dir) = live_rig();
        session.assistant.settings.disclosure_accepted = true;
        session.assistant.settings.provider_id = "local-gguf".to_owned();
        session.assistant.settings.model_id = "qwen2.5-3b.gguf".to_owned();
        session.assistant.settings.capture_source = mesa_proto::AssistantCaptureSource::Shizuku;
        session
            .start_assistant(
                AssistantMode::Guide,
                AssistantBackendKind::Planner,
                String::new(),
            )
            .await;
        assert!(
            !session.assistant.status.error.contains("API key"),
            "a local model must not need a cloud key: {}",
            session.assistant.status.error
        );
        assert!(session.assistant.is_running());
        assert_eq!(session.assistant.status.label, "Ready");
        assert!(!session.shared.local_llm().is_running());
        let requests = transport.host_requests();
        assert!(requests
            .iter()
            .any(|(kind, payload)| kind == "assistant_dock_show" && payload == "1"));
        session.stop_assistant().await;
    }

    #[tokio::test]
    async fn a_media_projection_start_asks_the_host_for_capture() {
        use mesa_proto::{AssistantBackendKind, AssistantCaptureSource, AssistantMode};

        let (mut session, transport, _dir) = live_rig();
        session.assistant.settings.disclosure_accepted = true;
        session.assistant.settings.provider_id = "local-gguf".to_owned();
        session.assistant.settings.model_id = "qwen2.5-3b.gguf".to_owned();
        session.assistant.settings.capture_source = AssistantCaptureSource::MediaProjection;
        session
            .start_assistant(
                AssistantMode::Guide,
                AssistantBackendKind::Planner,
                String::new(),
            )
            .await;
        let requests = transport.host_requests();
        assert!(
            requests
                .iter()
                .any(|(kind, _)| kind == "assistant_capture_start"),
            "Screen Share capture must ask the host: {requests:?}"
        );
        let ring = session.assistant.active_ring().unwrap();
        assert!(ring.projection_only());
        session
            .on_pilot_action("assistant_capture_stopped".into())
            .await;
        assert!(!session.assistant.is_running());
        assert!(ring.is_held().is_some());
    }

    #[tokio::test]
    async fn a_start_announces_status_before_doing_any_work() {
        use mesa_proto::{AssistantBackendKind, AssistantMode, DaemonBody};

        let (mut session, mut outbound, _dir) = live_rig_with_outbound();
        session.assistant.settings.disclosure_accepted = true;
        session.assistant.settings.provider_id = "local-gguf".to_owned();
        session
            .start_assistant(
                AssistantMode::Guide,
                AssistantBackendKind::Planner,
                String::new(),
            )
            .await;
        let bodies = drain_bodies(&mut outbound);
        let first_status = bodies
            .iter()
            .position(|body| matches!(body, DaemonBody::AssistantStatus(_)));
        assert!(
            first_status.is_some(),
            "a start always reports status: {bodies:?}"
        );
        session.stop_assistant().await;
    }

    #[tokio::test]
    async fn stale_worker_event_after_stop_is_ignored() {
        use crate::assistant::AssistantWorkerEvent;
        use mesa_proto::{AssistantBackendKind, AssistantMode};

        let (mut session, mut outbound, _dir) = live_rig_with_outbound();
        let (run_id, _cancel) = session
            .assistant
            .begin_run(AssistantMode::Guide, AssistantBackendKind::Planner);
        session.stop_assistant().await;
        let _ = drain_bodies(&mut outbound);

        session
            .on_assistant_worker_event(AssistantWorkerEvent::Reply {
                run_id,
                task_id: 1,
                text: "late reply from stopped run".to_owned(),
                final_turn: true,
            })
            .await;
        assert!(!session.assistant.is_running());
        assert!(drain_bodies(&mut outbound).is_empty());
    }

    #[tokio::test]
    async fn expired_prompt_disables_input_and_clears_both_controls() {
        use mesa_proto::{AssistantBackendKind, AssistantMode, DaemonBody};

        let (mut session, mut outbound, _dir) = live_rig_with_outbound();
        let (run_id, _cancel) = session
            .assistant
            .begin_run(AssistantMode::Act, AssistantBackendKind::Planner);
        let (tx, rx) = tokio::sync::oneshot::channel();
        session
            .assistant
            .install_confirm(
                run_id,
                "expired".to_owned(),
                "tap #1".to_owned(),
                "risky".to_owned(),
                60,
                tx,
            )
            .expect("install");
        drop(rx);
        session.pump_live_actions().await;
        assert!(session.assistant.pending_confirm.is_none());
        assert!(session.assistant.denial_latch);
        let bodies = drain_bodies(&mut outbound);
        assert!(bodies.iter().any(|b| matches!(
            b,
            DaemonBody::AssistantControls {
                voice_on: false,
                input_enabled: false,
                confirm_id: None,
            }
        )));
        session.stop_assistant().await;
    }

    #[tokio::test]
    async fn renderer_reconnect_replays_recent_and_pending_confirm() {
        use mesa_proto::{AssistantBackendKind, AssistantMode, DaemonBody};

        let (mut session, mut outbound, _dir) = live_rig_with_outbound();
        let (run_id, _cancel) = session
            .assistant
            .begin_run(AssistantMode::Act, AssistantBackendKind::Planner);
        session
            .emit_assistant_transcript("assistant", "Hello user".to_owned(), true)
            .await;
        let (tx, _rx) = tokio::sync::oneshot::channel();
        session
            .assistant
            .install_confirm(
                run_id,
                "c-replay".to_owned(),
                "tap #1".to_owned(),
                "risky button".to_owned(),
                45,
                tx,
            )
            .expect("install confirm");
        let _ = drain_bodies(&mut outbound);

        session.replay_assistant_state().await;
        let bodies = drain_bodies(&mut outbound);
        assert!(bodies.iter().any(|b| matches!(
            b,
            DaemonBody::AssistantTranscript { text, .. } if text == "Hello user"
        )));
        assert!(bodies.iter().any(|b| matches!(
            b,
            DaemonBody::AssistantConfirmRequest(card) if card.confirm_id == "c-replay"
        )));
        assert!(bodies.iter().any(|b| matches!(
            b,
            DaemonBody::AssistantControls {
                input_enabled: false,
                confirm_id: Some(id),
                ..
            } if id == "c-replay"
        )));
        assert!(bodies.iter().any(|b| matches!(
            b,
            DaemonBody::AssistantStatus(status) if status.running
        )));
        session.stop_assistant().await;
    }

    #[tokio::test]
    async fn repeated_stop_is_idempotent_and_clears_run_id() {
        let (mut session, _transport, _dir) = live_rig();
        let (run_id, _cancel) = session.assistant.begin_run(
            mesa_proto::AssistantMode::Guide,
            mesa_proto::AssistantBackendKind::Planner,
        );
        session.shared.set_assistant_run_id(run_id);
        session.stop_assistant().await;
        assert_eq!(session.shared.active_assistant_run_id(), 0);
        assert!(!session.assistant.is_running());
        session.stop_assistant().await;
        assert_eq!(session.shared.active_assistant_run_id(), 0);
        assert!(!session.assistant.is_running());
    }

    #[tokio::test]
    async fn immediate_start_after_stop_isolates_runs() {
        use crate::assistant::AssistantWorkerEvent;
        use mesa_proto::{AssistantBackendKind, AssistantMode};

        let (mut session, mut outbound, _dir) = live_rig_with_outbound();
        let (run1, _) = session
            .assistant
            .begin_run(AssistantMode::Guide, AssistantBackendKind::Planner);
        session.stop_assistant().await;
        let (run2, _) = session
            .assistant
            .begin_run(AssistantMode::Guide, AssistantBackendKind::Planner);
        assert_ne!(run1, run2);
        let _ = drain_bodies(&mut outbound);

        session
            .on_assistant_worker_event(AssistantWorkerEvent::Reply {
                run_id: run1,
                task_id: 1,
                text: "from run 1".to_owned(),
                final_turn: true,
            })
            .await;
        assert!(drain_bodies(&mut outbound).is_empty());
        session.stop_assistant().await;
    }

    #[tokio::test]
    async fn forged_settings_cannot_revoke_existing_consent() {
        use mesa_proto::AssistantSettings;

        let (mut session, _outbound, _dir) = live_rig_with_outbound();
        session
            .accept_assistant_disclosure(vec!["opencode".to_owned()])
            .await;
        let stale = AssistantSettings {
            disclosure_accepted: false,
            disclosed_providers: Vec::new(),
            spoken_replies: true,
            ..AssistantSettings::default()
        };
        session.set_assistant_settings(stale).await;
        assert!(session.assistant.settings.disclosure_accepted);
        assert_eq!(session.assistant.settings.disclosed_providers, ["opencode"]);
        assert!(session.assistant.settings.spoken_replies);
    }

    #[tokio::test]
    async fn audio_state_started_sets_listening_and_denied_preserves_error() {
        use mesa_proto::{AssistantBackendKind, AssistantMode};

        let (mut session, _outbound, _dir) = live_rig_with_outbound();
        let (run_id, _) = session
            .assistant
            .begin_run(AssistantMode::Guide, AssistantBackendKind::Planner);
        session
            .on_assistant_audio_state(run_id, 1, "started".to_owned(), String::new())
            .await;
        assert_eq!(session.assistant.status.label, "Listening");
        assert!(session.assistant.is_recording());

        session
            .on_assistant_audio_state(
                run_id,
                2,
                "permission_denied".to_owned(),
                "RECORD_AUDIO denied".to_owned(),
            )
            .await;
        assert!(!session.assistant.is_recording());
        assert_eq!(session.assistant.status.label, "Ready");
        assert!(session
            .assistant
            .status
            .error
            .contains("RECORD_AUDIO denied"));
        session.stop_assistant().await;
    }

    #[tokio::test]
    async fn continuous_voice_resumes_listening_after_task_and_after_tts_done() {
        use crate::assistant::AssistantWorkerEvent;
        use mesa_proto::{AssistantBackendKind, AssistantMode};

        let (mut session, _outbound, _dir) = live_rig_with_outbound();
        session.assistant.settings.backend = AssistantBackendKind::Planner;
        session.assistant.settings.spoken_replies = false;
        let (run_id, _) = session
            .assistant
            .begin_run(AssistantMode::Act, AssistantBackendKind::Planner);
        session
            .on_assistant_audio_state(run_id, 1, "started".to_owned(), String::new())
            .await;
        assert!(session.assistant.voice_continuous);
        assert!(session.assistant.is_recording());

        // Simulate utterance endpointing -> task running -> task completing.
        let _ = session.assistant.finish_recording();
        session
            .on_assistant_worker_event(AssistantWorkerEvent::TaskStarted { run_id, task_id: 1 })
            .await;
        assert_eq!(session.assistant.status.label, "Thinking");

        session
            .on_assistant_worker_event(AssistantWorkerEvent::TaskCompleted {
                run_id,
                task_id: 1,
                summary: "Opened TikTok.".to_owned(),
                label: "Ready".to_owned(),
                error: String::new(),
                keeps_ready: true,
            })
            .await;
        assert_eq!(
            session.assistant.status.label, "Listening",
            "continuous voice must auto-resume Listening after opening TikTok"
        );
        assert!(session.assistant.is_recording());

        // Now with spoken_replies on: stays Speaking until Android emits `tts_done`.
        session.assistant.settings.spoken_replies = true;
        let _ = session.assistant.finish_recording();
        session
            .on_assistant_worker_event(AssistantWorkerEvent::Reply {
                run_id,
                task_id: 2,
                text: "Scrolled down.".to_owned(),
                final_turn: true,
            })
            .await;
        assert!(session.assistant.tts_speaking);
        session
            .on_assistant_worker_event(AssistantWorkerEvent::TaskCompleted {
                run_id,
                task_id: 2,
                summary: "Scrolled down.".to_owned(),
                label: "Ready".to_owned(),
                error: String::new(),
                keeps_ready: true,
            })
            .await;
        assert_eq!(session.assistant.status.label, "Speaking");
        assert!(!session.assistant.is_recording());

        session
            .on_assistant_audio_state(run_id, 2, "tts_done".to_owned(), String::new())
            .await;
        assert!(!session.assistant.tts_speaking);
        assert_eq!(session.assistant.status.label, "Listening");
        assert!(session.assistant.is_recording());
        session.stop_assistant().await;
    }

    #[tokio::test]
    async fn continuous_voice_recovers_silently_from_empty_speech() {
        use crate::assistant::AssistantWorkerEvent;
        use mesa_proto::{AssistantBackendKind, AssistantMode};

        let (mut session, _outbound, _dir) = live_rig_with_outbound();
        session.assistant.settings.backend = AssistantBackendKind::Planner;
        let (run_id, _) = session
            .assistant
            .begin_run(AssistantMode::Act, AssistantBackendKind::Planner);
        session
            .on_assistant_audio_state(run_id, 1, "started".to_owned(), String::new())
            .await;
        let _ = session.assistant.finish_recording();
        session
            .on_assistant_worker_event(AssistantWorkerEvent::VoiceFailed {
                run_id,
                reason: "No speech recognized".to_owned(),
            })
            .await;
        assert!(session.assistant.voice_continuous);
        assert_eq!(session.assistant.status.label, "Listening");
        assert!(session.assistant.is_recording());
        assert!(session.assistant.status.error.is_empty());
        session.stop_assistant().await;
    }
}

//! Assistant (Skydive) client commands.
//!
//! The session owns the settings and status; a running planner lives in its own
//! task and is reached only through its [`CancellationToken`] and the pending
//! confirmation channel.

use super::assistant_models::PreparedPlanner;
use crate::assistant::control::{Part, Sentence};
use crate::assistant::{AssistantWorkerEvent, PlannerSpawnArgs, RunLabels, Second, REPLACES};
use crate::conv_writer::ConvCmd;
use crate::session::assistant_ops::{AssistantActor, AssistantLifecycleState, SETTINGS_KEY};
use mesa_core::assistant::flow;
use mesa_proto::ShizukuState;
use tokio::sync::oneshot;
use tokio_util::sync::CancellationToken;

use mesa_proto::{
    AssistantBackendKind, AssistantConfirmPrompt, AssistantDrawItem, AssistantMode,
    AssistantSettings, ClientBody, DaemonBody, Notice,
};

/// Longest a start waits to learn the size of the screen.
pub(super) const SCREEN_SIZE_WAIT: std::time::Duration = std::time::Duration::from_millis(700);
/// Longest a picture waits to learn whether a locked app is on it.
const FRONT_WAIT: std::time::Duration = std::time::Duration::from_millis(300);
/// Taken when the size is not known in time.
pub(super) const USUAL_SCREEN: (i32, i32) = (1080, 2400);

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
                if !self.tell_player(&text).await {
                    self.send_assistant_text(text).await;
                }
            }
            ClientBody::TestAssistantNpu { cancel } => {
                self.test_assistant_npu(cancel).await;
            }
            ClientBody::TeachVoice { cancel } => self.teach_voice(cancel).await,
            ClientBody::RemoveOlderSpeech => {
                crate::assistant::packs::remove_older_npu(self.shared.data_dir()).await;
                self.emit_speech_pack().await;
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
            // The phone is not asked again: it tells by itself when an app comes or goes.
            ClientBody::ListPhoneApps => self.emit_phone_apps().await,
            ClientBody::LockApp { package, locked } => self.lock_app(package, locked).await,
            ClientBody::TakeOverAssistant => self.take_over_assistant().await,
            ClientBody::AssistantSheetOpen(open) => {
                let covered = &self.shared.pilot().own_sheet;
                covered.store(open, std::sync::atomic::Ordering::Relaxed);
                if open {
                    self.emit_second().await;
                    self.prepare_phone_control();
                    self.prepare_assistant_model().await;
                    self.prewarm_assistant_speech(false);
                    self.prewarm_vekol_tts();
                }
                let transport = &self.shared.transport;
                let open = if open { "1" } else { "0" };
                let _ = transport.host_request("assistant_dock_sheet", open);
            }
            ClientBody::ChooseDefaultAssistant => {
                let _ = self.shared.transport.host_request("assistant_default", "");
            }
            ClientBody::OpenAccessibilitySettings => {
                let transport = &self.shared.transport;
                let _ = transport.host_request("open_a11y_settings", "");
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
                self.apply_show_touches();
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
    /// The status as the pages show it, with what only the phone knows.
    pub(super) fn assistant_status(&self) -> mesa_proto::AssistantStatus {
        mesa_proto::AssistantStatus {
            control: self.shared.pilot().control_name().to_owned(),
            role: self.assistant.role,
            ..self.assistant.status.clone()
        }
    }

    pub(super) async fn emit_assistant_status(&self) {
        let status = self.assistant_status();
        let payload = self.assistant.status_host_payload();
        let _ = self
            .shared
            .transport
            .host_request("assistant_status", &payload);
        self.emit(DaemonBody::AssistantStatus(status)).await;
        self.emit(self.assistant.controls()).await;
    }

    /// Say `text` with the voice the user has chosen, until somebody talks over it.
    pub(super) fn read_aloud(&mut self, run_id: u64, text: String) {
        let spoken_letters = text.chars().count() as u64;
        if self.assistant.tts_speaking {
            self.hush();
        }
        let request_id = self.assistant.tts_request.wrapping_add(1).max(1);
        self.assistant.tts_request = request_id;
        self.assistant.tts_speaking = true;
        self.assistant.said.clone_from(&text);
        if self.voice.tts_engine == "neural" && self.voice.tts_neural_available {
            let voice = self.voice.tts_voice.clone();
            self.spawn_neural_tts_speak(request_id, voice, text);
        } else {
            let _ = self
                .shared
                .transport
                .host_request("assistant_tts_speak", &format!("{request_id}\t{text}"));
        }
        // If Android never reports the end of it, Mesa listens again after the time it
        // must have taken.
        let limit = std::time::Duration::from_secs(15 + spoken_letters / 10);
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
                () = tokio::time::sleep(limit) => {
                    let _ = worker_tx
                        .send(AssistantWorkerEvent::TtsTimeout { run_id, request_id })
                        .await;
                }
            }
        });
    }

    /// Say no more.
    pub(super) fn hush(&mut self) {
        self.assistant.tts_speaking = false;
        let _ = self.shared.transport.host_request("assistant_tts_stop", "");
    }

    /// Of what was heard while Mesa was reading aloud, the part that somebody said. Then
    /// Mesa is silent at once, so that the rest of it is heard better.
    async fn talked_over(&mut self, text: String) -> String {
        use crate::assistant::{control, own_voice, voice};
        let is_order = || voice::is_spoken_stop(&text) || control::parse(&text).is_some();
        let words = match own_voice::over(&text, &self.assistant.said) {
            Some(words) => words,
            None if is_order() && !own_voice::says(&self.assistant.said, &text) => text,
            None => return String::new(),
        };
        if self.assistant.tts_speaking {
            self.hush();
            if self.assistant.state == AssistantLifecycleState::Speaking {
                self.resume_continuous_voice_listening().await;
            }
        }
        words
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
        self.tell_dock(role, &trimmed, final_turn);
        self.emit(DaemonBody::AssistantTranscript {
            role: role.to_owned(),
            text: trimmed,
            final_turn,
        })
        .await;
    }

    /// The floating assistant shows the same words over other apps.
    pub(super) fn tell_dock(&self, role: &str, text: &str, last: bool) {
        let line = format!("{role}\t{}\t{text}", u8::from(last));
        let _ = self.shared.transport.host_request("assistant_say", &line);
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
        self.emit_assistant_status().await;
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
                crate::assistant::packs::npu_result(self.shared.data_dir(), passed);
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
            if !busy {
                self.assistant.npu_paused =
                    !crate::assistant::packs::npu_wanted(self.shared.data_dir());
                self.assistant.speech_report.clear();
                // Whoever has just downloaded a speech model wants to use it.
                let chosen = std::mem::take(&mut self.voice.choose_phone);
                if chosen && crate::assistant::packs::installed(self.shared.data_dir(), false) {
                    self.set_voice_engine(mesa_proto::VOICE_ENGINE_PHONE.to_owned())
                        .await;
                }
            }
            self.assistant.speech_busy = busy;
            self.assistant.speech_note = note;
            if self.assistant.lessons.is_some() {
                if busy {
                    self.emit_owner_voice().await;
                } else {
                    self.begin_lessons().await;
                }
            }
            self.emit_speech_pack().await;
            return;
        }
        let event = match event {
            AssistantWorkerEvent::Scoped { epoch, event } if !epoch.is_cancelled() => *event,
            AssistantWorkerEvent::Scoped { .. } => return,
            other => other,
        };
        let ev_run = event.run_id();
        let dictated = self.is_dictation(ev_run);
        if !dictated && (ev_run != active_id || active_id == 0) {
            log::debug!("ignoring stale assistant worker event run={ev_run} active={active_id}");
            return;
        }
        match event {
            AssistantWorkerEvent::Scoped { .. }
            | AssistantWorkerEvent::SpeechTest { .. }
            | AssistantWorkerEvent::Pack { .. } => {}
            AssistantWorkerEvent::Live { update, .. } => self.on_live_update(update).await,
            AssistantWorkerEvent::Lens { news, .. } => self.on_lens_news(news).await,
            AssistantWorkerEvent::NpuFailed {
                reason, started, ..
            } => {
                self.assistant.npu_paused = true;
                crate::assistant::packs::npu_failed(self.shared.data_dir());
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
                if text == crate::assistant::speech::ON_NPU {
                    crate::assistant::packs::npu_result(self.shared.data_dir(), true);
                }
                self.assistant.speech_note = text;
                if dictated {
                    self.dictation_hears();
                }
                self.emit_speech_pack().await;
                self.ready_for_lesson().await;
            }
            event if dictated => self.on_dictation_event(event).await,
            AssistantWorkerEvent::SpeechOver { .. } => {}
            AssistantWorkerEvent::Game { news, .. } => self.on_game_news(news).await,
            AssistantWorkerEvent::Lesson { text, sample, .. } => {
                self.hear_lesson(&text, sample).await;
            }
            AssistantWorkerEvent::SpeechText {
                text, done, over, ..
            } => {
                if !self.assistant.voice_continuous {
                    return;
                }
                let text = match over {
                    true => self.talked_over(text).await,
                    false => text,
                };
                // Preview the unfinished words. Only complete commands in a chain
                // can be dispatched before the end of the utterance.
                self.tell_dock("user", if done { "" } else { &text }, false);
                self.emit(DaemonBody::AssistantTranscript {
                    role: "user".into(),
                    text: if done { String::new() } else { text.clone() },
                    final_turn: false,
                })
                .await;
                if !done {
                    // Mesa's own words may still be among the first ones.
                    if !text.trim().is_empty() && !over && self.assistant.pending_confirm.is_none()
                    {
                        self.precapture_for_partial_speech();
                        if let Some(run) = self.assistant.active_run.as_ref() {
                            run.playback.speech.send_replace(text.clone());
                        }
                        self.do_what_was_said(&text).await;
                    }
                    return;
                }
                if let Some(run) = self.assistant.active_run.as_mut() {
                    run.speech_precapture_done = false;
                    run.playback.speech.send_replace(String::new());
                }
                let rest = self.assistant.flow.rest(&text);
                use crate::assistant::control::Control::{Halt, Stop};
                let stopping = matches!(crate::assistant::control::parse(&text), Some(Stop | Halt));
                // A partial may already have silenced the reply and put us back
                // in Listening. The final "stop" still refers to that reply.
                if over && stopping {
                    self.assistant.sentence = None;
                    self.cancel_assistant_task().await;
                    return;
                }
                if let Some(sentence) = self.assistant.sentence.take() {
                    self.finish_sentence(sentence, text, rest).await;
                    return;
                }
                if !crate::assistant::voice::is_filler(&text) {
                    // Nobody approves anything with the voice.
                    if self.assistant.pending_confirm.is_some() && !stopping {
                        return;
                    }
                    self.submit_assistant_text(text, true).await;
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
                    self.read_aloud(run_id, text);
                }
            }
            AssistantWorkerEvent::Step { text, .. } => self.tell_dock("step", &text, false),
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
                timing,
                ..
            } => {
                self.assistant.status.timing = timing;
                if let Some(run) = self.assistant.active_run.as_mut() {
                    if *run.playback.paused.borrow() {
                        run.resume_thinking = false;
                        return;
                    }
                }
                let err_opt = (!error.trim().is_empty()).then_some(error);
                if keeps_ready {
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
                                // Listening clears the error, so it is told before that.
                                self.assistant.status.error = err;
                                self.emit_assistant_status().await;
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
                } else if label == "Paused" {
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
                // "Press Send" reads better than the step itself.
                let summary = mesa_core::assistant::in_words(&summary).unwrap_or(summary);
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
            AssistantWorkerEvent::Preview { jpeg, .. } if jpeg.is_empty() => {
                self.hide_second().await;
            }
            AssistantWorkerEvent::Preview { jpeg, .. } => self.show_second(&jpeg).await,
            AssistantWorkerEvent::DrawRequested { items, .. } => {
                self.emit_assistant_draw(items).await;
            }
            AssistantWorkerEvent::VoiceTranscribed { text, .. } => {
                let planner = self.assistant.settings.backend == AssistantBackendKind::Planner;
                if mesa_core::assistant::safety::is_spoken_stop(&text) && !planner {
                    self.stop_assistant().await;
                } else {
                    self.submit_assistant_text(text, true).await;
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
            AssistantWorkerEvent::TtsTimeout { request_id, .. } => {
                if self.assistant.tts_speaking && request_id == self.assistant.tts_request {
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
        self.wipe_when_moved(&items);
        let lines: Vec<String> = items.iter().map(AssistantDrawItem::to_wire_line).collect();
        let _ = self
            .shared
            .transport
            .host_request("assistant_draw", &lines.join("\n"));
        self.emit(DaemonBody::AssistantDraw(items)).await;
    }

    /// What was drawn belongs to the page as it is now. Once the page moves, it is wrong.
    fn wipe_when_moved(&mut self, items: &[AssistantDrawItem]) {
        /// The page may still be coming to rest.
        const REST: std::time::Duration = std::time::Duration::from_millis(400);
        // The numbers on the controls are drawn anew with each look.
        let is_on_page = |item: &AssistantDrawItem| {
            !matches!(&*item.kind, "clear" | "erase" | "card" | "answer")
                && !item.id.starts_with("som-")
        };
        self.assistant.drawn.cancel();
        let run = self.assistant.active_run.as_ref();
        let Some(run) = run.filter(|_| items.iter().any(is_on_page)) else {
            return;
        };
        let drawn = run.cancel.child_token();
        self.assistant.drawn = drawn.clone();
        let (pilot, transport) = (self.shared.pilot(), self.shared.transport.clone());
        tokio::spawn(async move {
            let moved = async {
                tokio::time::sleep(REST).await;
                match pilot.hands().map(|hands| hands.changes().moves()) {
                    Some(mut moves) => moves.changed().await.is_ok(),
                    None => false,
                }
            };
            tokio::select! {
                biased;
                () = drawn.cancelled() => {}
                is_wrong = moved => {
                    if is_wrong {
                        let _ = transport.host_request("assistant_draw", "\tmoved");
                    }
                }
            }
        });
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

    /// Get Mesa's helper going before the first task needs it. The user may have started
    /// Shizuku only after Mesa.
    fn prepare_phone_control(&self) {
        let pilot = self.shared.pilot();
        if !pilot.warm_driver() && pilot.status().state != mesa_proto::ShizukuState::MissingDex {
            self.check_shizuku();
        }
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
        if let Some(ring) = self
            .assistant
            .active_ring()
            .filter(|_| settings.background_display)
        {
            let events = self.assistant_worker_tx.clone();
            let second = Second::new(self.shared.pilot(), run_id, ring, events);
            self.assistant.second = Some(std::sync::Arc::new(second));
        }
        self.prepare_phone_control();
        self.emit_assistant_status().await;
        if !prompt.is_empty() {
            self.emit_assistant_transcript("user", prompt.clone(), true)
                .await;
        }
        if backend != AssistantBackendKind::Planner {
            if let Err(err) = self.start_live(backend, prompt, cancel.clone()).await {
                self.refuse_assistant_start(backend, err).await;
            }
            return;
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
                    second: self.assistant.second.clone(),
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
                            !self.assistant.npu_paused,
                            &run.cancel,
                            Some((run.run_id, self.assistant_worker_tx.clone())),
                        );
                    }
                }
            }
            Err(err) => self.refuse_assistant_start(backend, err).await,
        }
    }

    /// Report a refused start on every surface instead of failing silently.
    pub(super) async fn refuse_assistant_start(
        &mut self,
        backend: AssistantBackendKind,
        message: String,
    ) {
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
    pub(super) async fn show_assistant_dock(&mut self) {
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

    /// Bring the app from the second screen to the user. From then on both use the same one.
    pub(super) async fn take_over_assistant(&mut self) {
        let Some(second) = self.assistant.second.clone() else {
            return;
        };
        match second.hand_over().await {
            Ok(()) => {
                self.stop_work().await;
                self.hide_second().await;
            }
            Err(err) => {
                let text = format!("Could not take over: {err}");
                self.emit_assistant_transcript("system", text, false).await;
            }
        }
    }

    /// End what the assistant is doing on the phone, and go on listening.
    pub(super) async fn stop_work(&mut self) {
        match &self.assistant.live {
            Some(live) => live.stop_work(),
            None => self.cancel_assistant_task().await,
        }
    }

    /// Show the user what happens on the second screen.
    async fn show_second(&mut self, jpeg: &[u8]) {
        let picture = crate::assistant::live::audio::encode(jpeg);
        let _ = self
            .shared
            .transport
            .host_request("second_screen", &picture);
        self.assistant.second_picture = picture;
        let is_open = &self.shared.pilot().own_sheet;
        if is_open.load(std::sync::atomic::Ordering::Relaxed) {
            self.emit_second().await;
        }
    }

    async fn emit_second(&self) {
        let picture = self.assistant.second_picture.clone();
        self.emit(DaemonBody::AssistantPreview(picture)).await;
    }

    async fn hide_second(&mut self) {
        let _ = self.shared.transport.host_request("second_screen", "");
        self.assistant.second_picture.clear();
        self.emit_second().await;
    }

    pub(super) async fn stop_assistant_inner(
        &mut self,
        final_state: AssistantLifecycleState,
        error: Option<String>,
    ) {
        self.shared.set_assistant_run_id(0);
        self.shared.pilot().stop_driver();
        self.drop_lessons().await;
        let (was_running, handles) = self.assistant.stop_with_handles(final_state, error.clone());
        // Always flush playback, stop TTS, stop mic, stop capture, hide dock.
        let _ = self
            .shared
            .transport
            .host_request("assistant_audio_flush", "");
        self.hush();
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
        self.assistant.words = super::lens_ops::Words::default();
        self.assistant.game.end();
        let _ = self.shared.transport.host_request("lens_hide", "");
        self.emit_assistant_draw(Vec::new()).await;
        self.emit_assistant_confirm(None).await;
        if let Some(second) = self.assistant.second.take() {
            self.hide_second().await;
            tokio::spawn(async move { second.close().await });
        }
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
    /// Handle controls before any provider, saved workflow or pending task.
    pub(super) async fn steer_planner(&mut self, text: &str) -> bool {
        use crate::assistant::control::{parse, Control};
        let Some(command) = parse(text) else {
            return false;
        };
        if crate::assistant::control::means_the_app(text) && self.assistant.is_idle() {
            return false;
        }
        match command {
            Control::Stop if self.assistant.is_idle() => {
                // A word addressed to Assistant doesn't stop a separate Pilot run.
                self.stop_assistant().await;
                return true;
            }
            Control::Halt if self.assistant.is_idle() => {
                self.emit_assistant_transcript("system", "Nothing is running.".to_owned(), true)
                    .await;
                return true;
            }
            // The page stays as it is, and Mesa goes on listening.
            Control::Stop | Control::Halt => {
                self.cancel_assistant_task().await;
                return true;
            }
            _ => {}
        }
        if self.assistant.pending_confirm.is_some() {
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
                self.hush();
                return false;
            }
            _ => return false,
        };
        self.hush();
        self.assistant.transition(state, Some(String::new()), None);
        self.emit_assistant_transcript("system", notice.to_owned(), true)
            .await;
        self.emit_assistant_status().await;
        true
    }

    /// "Scroll up" after a pause means just that: what was paused is over. Other words may be
    /// meant for somebody else in the room, for whom Mesa was paused.
    fn leave_paused_task(&mut self, text: &str) -> bool {
        use mesa_core::assistant::{compact, scroll};
        let wish = scroll::wish(text, Some(scroll::Way::Down)).is_some();
        let Some(run) = self.assistant.active_run.as_mut() else {
            return false;
        };
        if !wish && !compact::is_command(text) && !text.starts_with('/') {
            return false;
        }
        run.ring.set_privacy_hold(None);
        run.playback.replace(&run.cancel);
        run.resume_thinking = false;
        let ready = if self.assistant.voice_continuous {
            AssistantLifecycleState::Listening
        } else {
            AssistantLifecycleState::Ready
        };
        self.assistant.transition(ready, Some(String::new()), None);
        true
    }

    /// Stop what the assistant is doing now, and stay ready for something else.
    pub(super) async fn cancel_assistant_task(&mut self) {
        if self.stop_game().await {
            return;
        }
        if self.assistant.settings.backend != AssistantBackendKind::Planner {
            // A live service has no single task that could be taken away from it.
            self.stop_assistant().await;
            return;
        }
        if let Some(card) = self.assistant.pending_confirm_prompt() {
            self.answer_assistant_confirm(&card.confirm_id, false).await;
        }
        let Some(run) = self.assistant.active_run.as_mut() else {
            return;
        };
        if *run.playback.paused.borrow() {
            run.ring.set_privacy_hold(None);
        }
        run.playback.replace(&run.cancel);
        run.resume_thinking = false;
        self.hush();
        self.assistant.transition(
            AssistantLifecycleState::Ready,
            Some(String::new()),
            Some("Stopped".to_owned()),
        );
        self.emit_assistant_transcript("system", "Stopped".to_owned(), true)
            .await;
        if self.assistant.voice_continuous {
            self.resume_continuous_voice_listening().await;
        }
        self.emit_assistant_status().await;
    }

    pub(super) async fn send_assistant_text(&mut self, text: String) {
        self.submit_assistant_text(text, false).await;
    }

    async fn submit_assistant_text(&mut self, text: String, spoken: bool) {
        let text = text.trim().to_owned();
        if text.is_empty() {
            return;
        }
        if self.assistant.tts_speaking {
            // Whoever has a new wish has heard enough.
            self.hush();
        }
        if self.is_about_game(&text).await {
            self.rearm_legacy_voice();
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
            if self.leave_paused_task(&text) {
                return Box::pin(self.submit_assistant_text(text, spoken)).await;
            }
            self.rearm_legacy_voice();
            self.emit_assistant_transcript(
                "system",
                "Paused. Say “continue”, or what to do instead.".to_owned(),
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
        if self.is_about_words(&text).await {
            return;
        }
        // One step from a button. It is not something the user said.
        if planner && text.starts_with('/') {
            if let Err(err) = self.assistant.enqueue_task(text) {
                log::warn!("assistant: step dropped: {err}");
            }
            return;
        }
        // Keep the transcript verbatim, but never give a superseded app name
        // to workflow matching, the planner, or a later "remember this".
        let revised = if planner && spoken {
            flow::revised(&text, &self.assistant.last_task)
        } else {
            None
        };
        // 2. Match saved procedural workflows before hitting any LLM.
        if let Some(wf) = mesa_core::assistant::match_workflow(
            revised.as_deref().unwrap_or(&text),
            &self.assistant.workflows,
        )
        .cloned()
        {
            self.emit_assistant_transcript("user", text.clone(), true)
                .await;
            self.run_saved_workflow(wf).await;
            return;
        }
        // Live barge-in (#11): if a Planner task is actively executing/thinking
        // (and not paused or awaiting confirmation), any new spoken/typed task
        // interrupts the in-flight turn immediately and pivots to the new goal.
        // "And search for cats", after a pause, goes on with what was asked before it.
        let follows = flow::continues(&text).map(str::to_owned);
        let text = follows.clone().unwrap_or(text);
        let mut barge_in = false;
        let replacement = crate::assistant::control::correction(&text).filter(|_| planner);
        if planner
            && replacement.is_none()
            && follows.is_none()
            && self.assistant.state == AssistantLifecycleState::Thinking
            && self.assistant.pending_confirm.is_none()
        {
            if let Some(run) = self.assistant.active_run.as_mut() {
                run.playback.replace(&run.cancel);
                barge_in = true;
            }
        }
        let redirect_text = replacement.unwrap_or(&text);
        let goal = revised.as_deref().unwrap_or(&text);
        let task = if revised.is_none()
            && (replacement.is_some() || barge_in)
            && !self.assistant.last_task.is_empty()
        {
            let earlier: String = self.assistant.last_task.chars().take(400).collect();
            // The new wish comes first: small models follow what they read first.
            format!("{redirect_text}{REPLACES}{earlier}")
        } else {
            goal.to_owned()
        };
        // Track the user request so an explicit later "remember this workflow"
        // captures a clean semantic step trace (never auto-saved).
        self.assistant.last_task = goal.to_owned();
        self.assistant.last_trace.clear();
        self.assistant
            .last_trace
            .push(mesa_core::assistant::RecordedStep::Goal {
                summary: goal.to_owned(),
            });
        self.emit(DaemonBody::AssistantWorkflowSaveable(
            !self.assistant.last_trace.is_empty(),
        ))
        .await;
        // Live backends consume text directly on their own channel.
        if let Some(live) = self.assistant.live.as_ref() {
            live.type_text(text.clone());
            self.emit_assistant_transcript("user", text, true).await;
            return;
        }
        if self.assistant.is_deserted() {
            // Its worker is gone. A new one does the task, instead of nobody.
            log::warn!("assistant: the worker is gone, starting again");
            self.stop_assistant().await;
            let (mode, backend) = (
                self.assistant.settings.mode,
                self.assistant.settings.backend,
            );
            self.start_assistant(mode, backend, goal.to_owned()).await;
            return;
        }
        let task = self.with_marked_words(task);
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

    /// The user is still speaking. Every command that is complete already can begin.
    async fn do_what_was_said(&mut self, heard: &str) {
        let paused = self
            .assistant
            .active_run
            .as_ref()
            .is_none_or(|run| *run.playback.paused.borrow());
        if paused
            || self.assistant.settings.backend != AssistantBackendKind::Planner
            || self.assistant.settings.mode != AssistantMode::Act
        {
            return;
        }
        for command in self.assistant.flow.complete(heard) {
            let sentence = match self.assistant.sentence.clone() {
                Some(sentence) => sentence,
                None => self.begin_sentence(heard),
            };
            let next = flow::continues(&command).unwrap_or(&command).to_owned();
            self.do_part(next, sentence, false).await;
        }
    }

    /// A new wish replaces the task that is running, unless it goes on with it.
    fn begin_sentence(&mut self, heard: &str) -> Sentence {
        let busy = self.assistant.state == AssistantLifecycleState::Thinking;
        if busy && flow::continues(heard).is_none() {
            if let Some(run) = self.assistant.active_run.as_mut() {
                run.playback.replace(&run.cancel);
            }
        }
        let sentence = Sentence::default();
        self.assistant.sentence = Some(sentence.clone());
        sentence
    }

    /// The sentence is over: do what is left of it.
    async fn finish_sentence(&mut self, sentence: Sentence, text: String, rest: String) {
        if text.trim().is_empty() {
            return;
        }
        self.assistant.last_task = text.clone();
        self.emit_assistant_transcript("user", text, true).await;
        if !rest.is_empty() {
            self.do_part(rest, sentence, true).await;
        }
    }

    async fn do_part(&mut self, command: String, sentence: Sentence, last: bool) {
        if let Err(err) = self
            .assistant
            .enqueue(command, Some(Part { sentence, last }))
        {
            log::warn!("assistant: command dropped: {err}");
            return;
        }
        self.assistant
            .transition(AssistantLifecycleState::Thinking, Some(String::new()), None);
        self.emit_assistant_status().await;
    }

    /// Answer a risky-action confirmation using the single actor registry.
    pub(super) async fn answer_assistant_confirm(&mut self, confirm_id: &str, approved: bool) {
        match self.assistant.answer_confirm(confirm_id, approved) {
            Some(answer) => {
                self.emit_assistant_confirm(None).await;
                self.emit_assistant_transcript(
                    "system",
                    if answer {
                        "Approved".to_owned()
                    } else {
                        "Not approved, so this task stopped.".to_owned()
                    },
                    true,
                )
                .await;
                self.emit_assistant_status().await;
                if !answer {
                    self.resume_continuous_voice_listening().await;
                }
            }
            None => log::debug!("confirmation {confirm_id} is no longer pending"),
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
                let pilot = self.shared.pilot();
                let seen = tokio::time::timeout(FRONT_WAIT, pilot.may_be_seen()).await;
                if seen != Ok(true) {
                    return;
                }
                crate::assistant::push_external_frame(&ring, jpeg, width, height, String::new())
                    .await;
            }
        }
    }

    /// Persist and apply new settings without ever letting normal settings
    /// writes forge, remove or replace disclosure consent.
    pub(super) async fn set_assistant_settings(&mut self, mut settings: AssistantSettings) {
        let was_running = self.assistant.is_running();
        let prev = self.assistant.settings.clone();
        // Protect authoritative consent state.
        settings.disclosure_accepted = prev.disclosure_accepted;
        settings.disclosed_providers = prev.disclosed_providers.clone();
        // These have a message of their own.
        settings.locked_apps.clone_from(&prev.locked_apps);
        settings.unlocked_apps.clone_from(&prev.unlocked_apps);
        if was_running {
            // Only what the user hears and sees may change while a run is active.
            let mut locked = prev.clone();
            locked.spoken_replies = settings.spoken_replies;
            locked.only_my_voice = settings.only_my_voice;
            locked.show_touches = settings.show_touches;
            self.assistant.settings = locked;
            if !self.assistant.settings.spoken_replies {
                self.hush();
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
        self.set_ears();
        self.apply_show_touches();
        self.keep_assistant_settings(prev).await;
    }

    fn apply_show_touches(&self) {
        let shows = &self.shared.pilot().show_touches;
        let wanted = self.assistant.settings.show_touches;
        shows.store(wanted, std::sync::atomic::Ordering::Relaxed);
    }

    /// Save the settings as they are now. When that fails, `prev` counts again.
    pub(super) async fn keep_assistant_settings(&mut self, prev: AssistantSettings) {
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
            self.assistant.status.error = format!("Could not save the Assistant settings: {err}");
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
    pub(super) async fn accept_assistant_disclosure(&mut self, providers: Vec<String>) {
        let prev = self.assistant.settings.clone();
        let merged = mesa_proto::merge_disclosed_providers(
            &self.assistant.settings.disclosed_providers,
            &providers,
        );
        self.assistant.settings.disclosed_providers = merged;
        self.assistant.settings.disclosure_accepted = true;
        self.assistant.status.error = String::new();
        self.keep_assistant_settings(prev).await;
    }
}

#[cfg(test)]
#[path = "assistant_handlers_tests.rs"]
mod tests;

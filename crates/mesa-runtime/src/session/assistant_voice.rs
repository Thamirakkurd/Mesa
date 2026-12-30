//! The microphone and on-phone speech recognition of the assistant.

use crate::assistant::device::PilotPlannerDevice;
use crate::assistant::speech::Guard;
use crate::assistant::voice::MicSound;
use crate::assistant::AssistantWorkerEvent;
use crate::session::assistant_ops::AssistantLifecycleState;
use mesa_proto::{AssistantBackendKind, DaemonBody};

impl super::Session {
    /// Handle real Android microphone / AudioRecord state reported via JNI.
    ///
    /// Guarantees `Listening` is shown only after Android confirms capture
    /// actually started, and surfaces permission/promotion/init failures even
    /// when the Activity is detached.
    pub(super) async fn on_assistant_audio_state(
        &mut self,
        run_id: u64,
        request_id: u64,
        state: String,
        message: String,
    ) {
        if self.voice.dictation.is_some() {
            self.on_dictation_audio(&state, &message).await;
            return;
        }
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
                    self.set_ears();
                    let installed = crate::assistant::packs::installed(&data, false);
                    if self.tinyasr_active() {
                        if let Some(run) = self.assistant.active_run.as_ref() {
                            let mic = crate::assistant::speech::LiveMic::TinyAsr(
                                crate::tinyasr::TinyAsrMic::open(
                                    data,
                                    self.shared.tinyasr(),
                                    self.voice.tinyasr_model.clone(),
                                    self.voice.tinyasr_lang.clone(),
                                    run.run_id,
                                    self.assistant_worker_tx.clone(),
                                    &run.cancel,
                                ),
                            );
                            self.assistant.mic = true;
                            self.assistant.speech = Some(mic);
                            self.assistant.speech_note = "Loading TinyASR…".into();
                            self.emit_speech_pack().await;
                        }
                    } else if installed && !self.whisper_active() {
                        if let Some(run) = self.assistant.active_run.as_ref() {
                            let mic = crate::assistant::speech::LiveMic::Nemotron(
                                crate::assistant::speech::Microphone::open(
                                    data,
                                    self.shared.transport.clone(),
                                    self.assistant.speech_pool.clone(),
                                    run.run_id,
                                    self.assistant_worker_tx.clone(),
                                    &run.cancel,
                                    !self.assistant.npu_paused,
                                ),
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
                if !self.assistant.tts_speaking || request_id != self.assistant.tts_request {
                    return;
                }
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
                self.drop_lessons().await;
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
                self.drop_lessons().await;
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
    pub(super) async fn on_assistant_audio(&mut self, sound: MicSound) {
        if !self.assistant.is_running() {
            return;
        }
        let MicSound { pcm, spoken_ms, .. } = sound;
        if let Some(mic) = self.assistant.speech.as_ref() {
            let guard = match (&self.assistant.pending_confirm, self.assistant.tts_speaking) {
                (Some(_), _) => Guard::Asking,
                (None, true) => Guard::Reading,
                (None, false) => Guard::None,
            };
            match mic.feed(pcm, guard) {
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
            live.hear(pcm, spoken_ms);
        }
    }

    pub(super) async fn test_assistant_npu(&mut self, cancel: bool) {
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
            || self.voice.dictation.is_some()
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

    pub(super) async fn change_speech_pack(&mut self, npu: bool, remove: bool) {
        if self.assistant.speech_busy
            || self.assistant.voice_continuous
            || self.assistant.speech_test.is_some()
            || self.voice.dictation.is_some()
        {
            return;
        }
        if self.assistant.speech.is_some() {
            self.assistant.speech_pool.clear();
        } else {
            self.assistant.speech_pool.clear_and_wait().await;
        }
        let data = self.shared.data_dir().to_path_buf();
        self.voice.choose_phone = !npu && !remove;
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

    pub(super) async fn emit_speech_pack(&self) {
        let data = self.shared.data_dir();
        self.emit(DaemonBody::AssistantSpeech {
            installed: crate::assistant::packs::installed(data, false),
            accelerated: crate::assistant::packs::installed(data, true),
            newest: crate::assistant::packs::newest_npu(data),
            older: crate::assistant::packs::older_npu(data),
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
        self.emit_owner_voice().await;
    }

    /// Start the recognizer before the first word. When Mesa was only `opened`, that must
    /// not cost much: the NPU would keep its clock up, and other apps may need the memory.
    pub(super) fn prewarm_assistant_speech(&self, opened: bool) {
        /// What the recognizer takes on the CPU.
        const SPEECH_MB: u64 = 700;
        if self.assistant.speech_busy
            || self.assistant.speech_test.is_some()
            || self.assistant.speech.is_some()
        {
            return;
        }
        let npu = !self.assistant.npu_paused;
        if opened && (npu || !crate::resources::memory::has_room(SPEECH_MB)) {
            return;
        }
        self.assistant.speech_pool.prewarm(
            self.shared.data_dir().to_path_buf(),
            self.shared.transport.clone(),
            npu,
            &tokio_util::sync::CancellationToken::new(),
            None,
        );
    }

    pub(super) fn rearm_legacy_voice(&mut self) {
        if self.assistant.voice_continuous
            && self.assistant.is_running()
            && self.assistant.speech.is_none()
            && self.assistant.capture.is_none()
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

    /// The user has started to speak: get the model and the screen ready, so that only
    /// the task itself is left to read when they stop.
    pub(super) fn precapture_for_partial_speech(&mut self) {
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
        // The task will be done on another screen than this picture would show.
        let elsewhere = run.ring.display().is_some();
        if run.capture_cancel.is_none() || run.ring.is_held().is_some() || elsewhere {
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
}

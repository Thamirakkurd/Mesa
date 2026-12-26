//! Actor-side `mesa-pilot` commands and Shizuku status publication.
//!
//! The Shizuku probe and every MCP tool call run on Tokio worker threads; the
//! actor only applies their small, non-secret results and keeps the UI badges
//! in sync.

use mesa_core::new_id;
use mesa_proto::{
    AssistantBackendKind, ClientBody, DaemonBody, PilotSelfTestReport, PilotSelfTestStep,
    PilotStatus, ShizukuStatus,
};
use tokio::sync::oneshot;

use super::{AuxEvent, Session};
use crate::assistant::AssistantWorkerEvent;
use crate::config::HOST_EVENT_PILOT_ACTIVE;
use crate::conv_writer::ConvCmd;
use crate::session::voice_ops::transcribe_recording;

impl Session {
    /// Dispatch the two pilot control bodies; other commands are ignored.
    pub(super) async fn on_pilot_command(&mut self, body: ClientBody) {
        match body {
            ClientBody::CheckShizuku => self.check_shizuku(),
            ClientBody::StopPilot => {
                // Its connection to the phone stays blocked.
                self.open_cli = None;
                self.stop_pilot().await;
            }
            ClientBody::ProvisionShizuku => self.provision_shizuku().await,
            ClientBody::ImportShizukuDex => self.request_shizuku_dex_import().await,
            ClientBody::SetPilotOverlay { enabled } => self.set_pilot_overlay(enabled).await,
            ClientBody::TestBackgroundPilot => self.start_background_pilot_test().await,
            _ => {}
        }
    }

    /// Handle a notification/overlay action forwarded by the host shim
    /// (`stop` / `back_to_mesa` via JNI `nativePilotAction`).
    pub(super) async fn on_pilot_action(&mut self, action: String) {
        match action.as_str() {
            "stop" => {
                // Same policy as the foreground button (see `apply_user_stop`).
                self.apply_user_stop().await;
            }
            "back_to_mesa" => {
                // Best-effort and off the actor: the 5s bound lives in the
                // spawned task so the actor never stalls on `rish`.
                let pilot = self.shared.pilot();
                tokio::spawn(async move {
                    if let Err(err) = pilot
                        .return_to_mesa(crate::pilot::AUTO_RETURN_TIMEOUT)
                        .await
                    {
                        log::warn!("return_to_mesa from the host action failed: {err}");
                    }
                });
            }
            "assistant_stop" => {
                // Stop ONLY the Assistant without cancelling active chat/pilot runs.
                self.stop_assistant().await;
            }
            "assistant_cancel_task" => self.cancel_assistant_task().await,
            // From the small window of the second screen.
            "second_stop" => self.stop_work().await,
            "second_take_over" => self.take_over_assistant().await,
            // The same words the user could say.
            "assistant_pause" => self.send_assistant_text("Pause".to_owned()).await,
            "assistant_continue" => self.send_assistant_text("Continue".to_owned()).await,
            "assistant_faster" => self.send_assistant_text("Faster".to_owned()).await,
            // The dock/tile asks for the assistant: start it in the saved mode,
            // or stop it when it is already running (a toggle).
            "assistant_toggle" => {
                if self.assistant.is_running() {
                    self.stop_assistant().await;
                } else {
                    let mode = self.assistant.settings.mode;
                    let backend = self.assistant.settings.backend;
                    self.start_assistant(mode, backend, String::new()).await;
                }
            }
            "assistant_toggle_mic" => {
                self.toggle_assistant_mic().await;
            }
            "assistant_open" => self.open_assistant().await,
            action if action.starts_with("assistant_role\t") => {
                use mesa_proto::AssistantRole::{Free, Held, Unsupported};
                self.assistant.role = match action.split_once('\t').map(|(_, role)| role) {
                    Some("held") => Held,
                    Some("free") => Free,
                    _ => Unsupported,
                };
                self.emit_assistant_status().await;
            }
            action if action.starts_with("share\t") => {
                self.on_shared(&action["share\t".len()..]).await;
            }
            action if action.starts_with("open_chat\t") => {
                self.on_notification_tapped(&action["open_chat\t".len()..])
                    .await;
            }
            "game\tstart" => self.start_game().await,
            "game\tstop" => {
                self.stop_game().await;
            }
            action if action.starts_with("lens\t") => {
                self.on_lens_action(&action["lens\t".len()..]).await;
            }
            // MediaProjection started or stopped on the host side.
            "assistant_capture_start" => {
                let _ = self
                    .shared
                    .transport
                    .host_request("assistant_capture_start", "");
            }
            "assistant_capture_stopped" => {
                if let Some(ring) = self.assistant.active_ring() {
                    if ring.projection_only() {
                        ring.set_privacy_hold(Some("Screen sharing ended".into()));
                        self.stop_assistant().await;
                    }
                }
            }
            action if action.starts_with("apps\t") => {
                self.on_phone_apps(&action["apps\t".len()..]).await;
            }
            "dock_open" => self.shared.pilot().dock_opened(true),
            "dock_closed" => self.shared.pilot().dock_opened(false),
            action if action.starts_with("dock_bounds\t") => {
                let bounds = action.split_once('\t').map_or("", |(_, bounds)| bounds);
                self.shared.pilot().dock_moved(bounds);
            }
            // The host resolved a spoken app name against its real launcher
            // labels (`resolve_app`): hand the package to the waiting lookup.
            action if action.starts_with("resolve_app_reply\t") => {
                let mut fields = action.splitn(3, '\t').skip(1);
                let name = fields.next().unwrap_or_default();
                let package = fields.next().unwrap_or_default();
                if !crate::pilot::apps::complete_label_lookup(name, package) {
                    log::debug!("app label lookup for {name:?} was no longer waiting");
                }
            }
            _ => log::debug!("ignoring unknown pilot action from the host"),
        }
    }

    /// The dock/sheet mic button: push-to-talk for the Planner backend.
    ///
    /// Toggle Assistant microphone.
    ///
    /// In Planner mode this is a continuous hands-free voice switch (like
    /// Gemini Live / Skydive): tapping Mic once keeps `AudioRecord` warm inside
    /// `MesaService` across turns and automatically resumes `Listening` after
    /// every task and spoken reply. Tapping Mic again mutes and stops capture.
    pub(super) async fn toggle_assistant_mic(&mut self) {
        if self.assistant.speech_test.is_some() {
            return;
        }
        if self.assistant.pending_confirm.is_some() {
            return;
        }
        let planner = self.assistant.settings.backend == AssistantBackendKind::Planner;
        if !planner {
            self.assistant.mic = !self.assistant.mic;
            let state = if self.assistant.mic { "start" } else { "stop" };
            let _ = self.shared.transport.host_request("assistant_audio", state);
            return;
        }
        if self.assistant.voice_continuous || self.assistant.is_recording() {
            self.stop_planner_voice().await;
        } else {
            self.start_planner_voice().await;
        }
    }

    /// Open the microphone and start collecting PCM16 frames in continuous mode.
    ///
    /// Nothing is claimed before the host confirms it can record: a missing
    /// `RECORD_AUDIO` permission surfaces as a notice plus `Mic permission
    /// needed` on the dock, never as a false `Listening`.
    pub(super) async fn start_planner_voice(&mut self) {
        self.leave_dictation().await;
        if self.assistant.speech_busy {
            self.report_voice_error("English speech is installing. Retry when ready.")
                .await;
            return;
        }
        if !self.assistant.is_running() {
            let mode = self.assistant.settings.mode;
            let backend = self.assistant.settings.backend;
            self.start_assistant(mode, backend, String::new()).await;
            if !self.assistant.is_running() {
                return;
            }
        }
        // Interrupt any active TTS reply before re-opening the microphone.
        self.hush();
        // Do NOT claim `Listening` yet: wait for Android to confirm actual
        // recording started through `nativeAssistantAudioState("started")`.
        // Use `start_asr` so Planner captures full-gain VOICE_RECOGNITION audio
        // instead of VoIP-attenuated VOICE_COMMUNICATION.
        let _ = self
            .shared
            .transport
            .host_request("assistant_audio", "start_asr");
    }

    /// Mute continuous voice listening and close the microphone.
    pub(super) async fn stop_planner_voice(&mut self) {
        self.drop_lessons().await;
        self.assistant.speech = None;
        self.assistant.voice_continuous = false;
        self.hush();
        let _ = self
            .shared
            .transport
            .host_request("assistant_audio", "stop");
        let _ = self
            .shared
            .transport
            .host_request("assistant_dock_mic_state", "0");
        let _ = self.assistant.finish_recording();
        if matches!(
            self.assistant.state,
            crate::session::assistant_ops::AssistantLifecycleState::Listening
                | crate::session::assistant_ops::AssistantLifecycleState::Speaking
        ) {
            self.post_assistant_status("Ready", "").await;
        } else {
            self.emit_assistant_status().await;
        }
    }

    /// Shared completion path for automatic silence endpointing.
    ///
    /// Runs Whisper transcription off the Session actor loop so dock taps,
    /// Stop and UI frames stay instantaneous, and keeps `AudioRecord` open
    /// while continuous voice mode is active so background apps never lose mic
    /// foreground-service eligibility.
    pub(super) async fn finish_planner_voice_capture(
        &mut self,
        capture: crate::assistant::voice::VoiceCapture,
    ) {
        if !capture.is_usable() {
            if self.assistant.voice_continuous {
                self.resume_continuous_voice_listening().await;
            } else {
                self.report_voice_error(
                    "No usable speech detected. Try speaking closer to the mic.",
                )
                .await;
            }
            return;
        }
        let path = self.dock_wav_path();
        if let Some(parent) = path.parent() {
            if let Err(err) = std::fs::create_dir_all(parent) {
                self.disable_continuous_voice_on_error(&format!(
                    "Could not store the recording: {err}"
                ))
                .await;
                return;
            }
        }
        if let Err(err) = std::fs::write(&path, capture.to_wav()) {
            self.disable_continuous_voice_on_error(&format!(
                "Could not store the recording: {err}"
            ))
            .await;
            return;
        }
        let Some(launcher) = self.shared.launcher() else {
            let _ = std::fs::remove_file(&path);
            self.disable_continuous_voice_on_error(
                "Whisper needs the Ubuntu guest. Install it, or use a realtime voice backend.",
            )
            .await;
            return;
        };
        let run_id = self.assistant.active_run_id();
        let cancel = self
            .assistant
            .active_run
            .as_ref()
            .map(|r| r.cancel.clone())
            .unwrap_or_default();
        let data_dir = self.shared.data_dir().to_path_buf();
        let model_path = crate::devtools::whisper_model_guest_path(&self.voice.whisper_model);
        let whisper_srv = self.shared.whisper_server();
        let worker_tx = self.assistant_worker_tx.clone();
        self.post_assistant_status("Transcribing", "").await;
        tokio::spawn(async move {
            let work = async {
                if let Ok(bytes) = tokio::fs::read(&path).await {
                    if let Ok(text) = whisper_srv
                        .transcribe_wav(&launcher, &model_path, bytes)
                        .await
                    {
                        return Ok(text);
                    }
                }
                transcribe_recording(&launcher, &data_dir, &path, &model_path).await
            };
            let event = tokio::select! {
                biased;
                () = cancel.cancelled() => None,
                res = work => {
                    Some(match res {
                        Ok(text) if !text.trim().is_empty() => {
                            AssistantWorkerEvent::VoiceTranscribed {
                                run_id,
                                text: text.trim().to_owned(),
                            }
                        }
                        Ok(_) => AssistantWorkerEvent::VoiceFailed {
                            run_id,
                            reason: "No speech recognized".to_owned(),
                        },
                        Err(reason) => {
                            let lower = reason.to_ascii_lowercase();
                            let reason = if lower.contains("model file not found")
                                || lower.contains("no such file")
                            {
                                "No speech model installed. Get one in Settings, under \
                                 Voice input."
                                    .to_owned()
                            } else {
                                reason
                            };
                            AssistantWorkerEvent::VoiceFailed { run_id, reason }
                        }
                    })
                }
            };
            let _ = std::fs::remove_file(&path);
            if let Some(ev) = event {
                let _ = worker_tx.send(ev).await;
            }
        });
    }

    /// Turn off continuous voice after a hard setup error and surface it.
    async fn disable_continuous_voice_on_error(&mut self, reason: &str) {
        if self.assistant.voice_continuous {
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
        self.report_voice_error(reason).await;
    }

    /// Update the sheet and dock status in one go (mic states, `Ready`, ...).
    async fn post_assistant_status(&mut self, label: &str, text: &str) {
        self.post_assistant_task_status(label, text).await;
    }

    /// Unique per-recording WAV path so dock voice captures never collide with
    /// ordinary chat voice recordings or concurrent transcriptions.
    fn dock_wav_path(&self) -> std::path::PathBuf {
        let base = self.shared.data_dir().join("assistant-voice");
        base.join(format!("{}.wav", new_id("dock-voice")))
    }

    /// Surface a voice failure in the sheet, Recent and dock without erasing it.
    pub(super) async fn report_voice_error(&mut self, reason: &str) {
        let text = format!("Voice error: {reason}");
        self.emit_assistant_transcript("assistant", text.clone(), true)
            .await;
        self.assistant.transition(
            crate::session::assistant_ops::AssistantLifecycleState::Ready,
            Some(text),
            None,
        );
        self.emit_assistant_status().await;
        log::warn!("voice: {reason}");
    }

    /// Persist and publish the overlay-pill toggle. The host shim owns the
    /// `SYSTEM_ALERT_WINDOW` permission dance (`open_overlay_settings`).
    async fn set_pilot_overlay(&mut self, enabled: bool) {
        self.pilot.overlay = enabled;
        self.conv(ConvCmd::SetMeta {
            key: "pilot_overlay".to_owned(),
            value: Some(if enabled {
                "1".to_owned()
            } else {
                "0".to_owned()
            }),
        });
        let host = &self.shared.transport;
        let _ = host.host_request("pilot_overlay", if enabled { "1" } else { "0" });
        self.emit_setting_patch("pilot_overlay", enabled.to_string())
            .await;
    }

    /// Load the persisted overlay toggle once on cold start, then tell the
    /// host shim so a previously granted pill re-arms without a UI visit.
    pub(super) async fn load_pilot_overlay(&mut self) {
        let (reply, receiver) = oneshot::channel();
        self.conv(ConvCmd::GetMeta {
            key: "pilot_overlay".to_owned(),
            reply,
        });
        if let Ok(Ok(Some(value))) = receiver.await {
            self.pilot.overlay = matches!(value.trim(), "1" | "true");
        }
        if self.pilot.overlay {
            let _ = self.shared.transport.host_request("pilot_overlay", "1");
        }
    }

    /// Re-mirror the latest host lifecycle flags into pilot diagnostics.
    ///
    /// `Shared::set_host_status` already mirrors at report time; the
    /// session health tick calls this too so the pilot cell provably
    /// tracks the snapshot the HUD is publishing.
    pub(super) fn sync_pilot_host_state(&self) {
        let host = self.shared.host_status();
        self.shared
            .pilot()
            .set_host_state(host.fgs_active, host.ui_foreground);
    }

    /// Finish-of-turn pilot bookkeeping, exactly once per finalize.
    ///
    /// Always clears the host notification/pill (a screenshot-only turn
    /// would otherwise leave the Live Update up forever). The return
    /// command runs only when this turn left Mesa: its own `LiveGen`
    /// record, its generation-tagged service record (API tool loop), or
    /// the shared untagged slot (harness/bridge path, which carries no
    /// generation identity at dispatch). Tagged records of other
    /// in-flight turns are left untouched, and the untagged slot is only
    /// taken when this turn is untagged itself or no other harness turn
    /// is live (see [`should_take_untagged`]) — the untagged slot belongs
    /// to the concurrently running harness turn, so a finishing API turn
    /// must never steal its return. A turn the user stopped (`user_stopped`)
    /// never returns automatically. The command itself is best-effort
    /// with a 5s bound and a no-op when Shizuku is down.
    pub(super) async fn auto_return_pilot(
        &self,
        gen_tag: Option<&str>,
        own_left: bool,
        other_untagged_live: bool,
        user_stopped: bool,
    ) {
        let pilot = self.shared.pilot();
        if user_stopped {
            // The user took manual control: no delayed return, and nothing
            // of this turn's records survives to trigger one later.
            // The untagged slot is never touched here: it may belong to a
            // concurrently running harness turn.
            if let Some(tag) = gen_tag {
                let _ = pilot.take_left_mesa_for(Some(tag));
            }
            if !pilot.is_stoppable() {
                pilot.emit_status(crate::pilot::PilotStatusUpdate::cleared());
            }
            return;
        }
        let tagged = match gen_tag {
            Some(tag) => pilot.take_left_mesa_for(Some(tag)),
            None => false,
        };
        let untagged =
            should_take_untagged(gen_tag, other_untagged_live) && pilot.take_left_mesa_for(None);
        if own_left || tagged || untagged {
            if let Err(err) = pilot
                .return_to_mesa(crate::pilot::AUTO_RETURN_TIMEOUT)
                .await
            {
                log::warn!("auto return_to_mesa at finalize failed: {err}");
            }
        }
        if !pilot.is_stoppable() {
            pilot.emit_status(crate::pilot::PilotStatusUpdate::cleared());
        }
    }

    /// Take one host foreground keep-alive slot for a starting run.
    ///
    /// Every fresh live generation takes a slot in `insert_live_gen` (API,
    /// harness, section and table seats share that one insertion point);
    /// the background self-test takes its own slot the same way. The host
    /// is notified only on the `0 -> 1` edge, so overlapping runs share a
    /// single WakeLock hold and notification update.
    pub(super) fn keepalive_begin(&mut self) {
        self.set_keepalive_count(self.pilot.keepalive_count.saturating_add(1));
    }

    /// Release one keep-alive slot at a run's finalize (Complete, Error or
    /// Cancelled — the chat, section and table paths all funnel through
    /// `finalize_gen`). The host is notified only on the `1 -> 0` edge.
    pub(super) fn keepalive_end(&mut self) {
        self.set_keepalive_count(self.pilot.keepalive_count.saturating_sub(1));
    }

    /// Store the next keep-alive count and report any zero-crossing edge.
    fn set_keepalive_count(&mut self, next: u32) {
        let prev = self.pilot.keepalive_count;
        self.pilot.keepalive_count = next;
        if let Some(value) = keepalive_transition(prev, next) {
            let result = self
                .shared
                .transport
                .host_event(HOST_EVENT_PILOT_ACTIVE, value as u32);
            if let Err(err) = result {
                log::error!("pilot active host event failed: {err}");
            }
        }
    }

    /// Provision `files/shizuku/` in Rust and publish every failure inline.
    async fn provision_shizuku(&mut self) {
        let pilot = self.shared.pilot();
        let client = self.http_client();
        let tx = self.aux_tx.clone();
        tokio::spawn(async move {
            let status = pilot.provision(&client).await;
            let _ = tx.send(AuxEvent::ShizukuStatus(status));
        });
        self.emit_notice("shizuku", true, "Installing Shizuku bridge…")
            .await;
    }

    /// Ask the host SAF for a `rish_shizuku.dex` (existing file-picker bridge).
    async fn request_shizuku_dex_import(&mut self) {
        let id = format!("shizuku-{}", new_id("pick"));
        self.pending_pick = Some((id.clone(), "shizuku".to_owned()));
        let _ = self.shared.transport.host_request("pick_file", &id);
        self.emit_notice("shizuku", true, "Waiting for the rish_shizuku.dex picker")
            .await;
    }

    /// Install an imported DEX (`chmod 400`, bound `rish`) and verify `uid`.
    pub(super) async fn on_shizuku_dex_picked(&mut self, path: &str) {
        let pilot = self.shared.pilot();
        let tx = self.aux_tx.clone();
        let source = std::path::PathBuf::from(path);
        tokio::spawn(async move {
            let status = pilot.import_dex(&source).await;
            let _ = tx.send(AuxEvent::ShizukuStatus(status));
        });
    }

    /// Run the zero-token background self-test off the actor thread.
    ///
    /// Single-flight: a second start frame while a test already runs
    /// is rejected (no second keep-alive slot, no second run). The
    /// accepted start takes one keep-alive slot for the whole run —
    /// released when the report lands via [`AuxEvent::PilotSelfTest`]
    /// — reads the live foreground-service flag from the host status,
    /// and lets the spawned task send the report back through a
    /// [`SelfTestReporter`], which guarantees a report lands even if
    /// the task panics or is aborted, so the slot and the running
    /// flag can never leak.
    async fn start_background_pilot_test(&mut self) {
        if self.pilot.selftest_running {
            log::debug!("background pilot self-test already running; duplicate start ignored");
            self.emit_notice("pilot", true, "Background pilot test already running")
                .await;
            return;
        }
        self.pilot.selftest_running = true;
        self.keepalive_begin();
        let pilot = self.shared.pilot();
        let fgs_active = self.shared.host_status().fgs_active;
        let mut reporter = SelfTestReporter::new(self.aux_tx.clone(), fgs_active);
        tokio::spawn(async move {
            let report = crate::pilot::selftest::run(&pilot, fgs_active).await;
            reporter.send(report);
        });
    }

    /// Apply one finished background self-test: clear the running
    /// flag, release the keep-alive slot, then publish the report
    /// timeline to the UI.
    pub(super) async fn on_pilot_selftest(&mut self, report: PilotSelfTestReport) {
        self.pilot.selftest_running = false;
        self.keepalive_end();
        self.emit(DaemonBody::PilotSelfTest(report)).await;
    }

    /// Probe `rish` off the actor thread and report through [`AuxEvent`].
    pub(super) fn check_shizuku(&self) {
        let pilot = self.shared.pilot();
        let tx = self.aux_tx.clone();
        tokio::spawn(async move {
            let status = pilot.refresh_status().await;
            let _ = tx.send(AuxEvent::ShizukuStatus(status));
        });
    }

    /// The one user-Stop policy, shared by the foreground button and the
    /// host notification / overlay action (both land here).
    ///
    /// Stops the requests that own pilot automation for good (not just their
    /// in-flight call), latches the CLI bridge when it was in use, drops the
    /// pending auto-return of what was stopped (other owners' records stay),
    /// and clears the live notification / pill. Safe to repeat; it never
    /// depends on a call being in flight. The separate Android stop-all-sessions
    /// action (`SessionCmd::StopSessions`) is intentionally not this.
    pub(super) async fn apply_user_stop(&mut self) -> bool {
        // An open CLI's bridge lease is now dead; close it so the next run connects fresh.
        if self
            .open_cli
            .as_ref()
            .is_some_and(|cli| cli.setup.pilot.is_some())
        {
            self.open_cli = None;
        }
        let pilot = self.shared.pilot();
        let stopped = pilot.user_stop();
        pilot.emit_status(crate::pilot::PilotStatusUpdate::cleared());
        self.emit_pilot_status().await;
        // The assistant shares this Stop button: cancel the run, fail-close
        // any pending confirmation and clear the annotations.
        let assistant_was_running = self.assistant.is_running();
        if assistant_was_running || self.assistant.pending_confirm.is_some() {
            self.stop_assistant().await;
        }
        stopped || assistant_was_running
    }

    /// Foreground Stop: stop the automation and tell the user what happened.
    async fn stop_pilot(&mut self) {
        let stopped = self.apply_user_stop().await;
        if stopped {
            self.emit_notice("pilot", true, "Pilot automation stopped")
                .await;
        } else {
            self.emit_notice("pilot", true, "No pilot automation running")
                .await;
        }
    }

    /// Apply one background probe result and replay the app snapshot.
    ///
    /// A first `Connected` result auto-enables `mesa-pilot` (unless the user
    /// switched it off explicitly) and rewrites both harness MCP configs.
    pub(super) async fn on_shizuku_status(&mut self, status: ShizukuStatus) {
        let became_connected = !self.pilot.shizuku.state.connected() && status.state.connected();
        self.pilot.shizuku = status;
        self.emit_pilot_status().await;
        if self.pilot.shizuku.state.connected() {
            let _ = self.on_connected(became_connected).await;
            let pilot = self.shared.pilot();
            let watched = pilot.own_sheet.load(std::sync::atomic::Ordering::Relaxed);
            if watched || self.assistant.is_running() {
                pilot.warm_driver();
                self.emit_assistant_status().await;
            }
        }
        self.send_app_snapshot().await;
    }

    /// Publish the cached bridge status plus the live stoppable-run flag.
    pub(super) async fn emit_pilot_status(&mut self) {
        let active = self.shared.pilot().is_stoppable();
        self.pilot.active = active;
        let status = PilotStatus {
            shizuku: self.pilot.shizuku.clone(),
            active,
        };
        self.emit(DaemonBody::PilotStatus(status)).await;
    }

    /// Cheap diff beat: publish only when the bridge or stoppable flag changed.
    pub(super) async fn sync_pilot_status(&mut self) {
        let pilot = self.shared.pilot();
        let active = pilot.is_stoppable();
        let status = pilot.status();
        if active == self.pilot.active && status == self.pilot.shizuku {
            return;
        }
        let became_connected = !self.pilot.shizuku.state.connected() && status.state.connected();
        self.pilot.active = active;
        self.pilot.shizuku = status;
        self.emit_pilot_status().await;
        if became_connected {
            let enabled = self.on_connected(true).await;
            if enabled {
                self.send_app_snapshot().await;
            }
        }
    }

    /// Whether `builtin-mesa-pilot` is enabled for newly spawned CLI harnesses.
    pub(super) async fn is_pilot_capable_harness(&mut self) -> bool {
        if let Some(data) = self.load_app_data().await {
            let enabled = data
                .mcp_servers
                .iter()
                .any(|server| server.is_pilot() && server.enabled);
            self.pilot.mcp_enabled = Some(enabled);
            return enabled;
        }
        self.pilot
            .mcp_enabled
            .unwrap_or_else(|| self.shared.pilot().status().state.connected())
    }

    /// Shared connect hook: auto-enable the built-in server and rewrite configs.
    ///
    /// Returns whether the built-in row was flipped on this pass.
    async fn on_connected(&mut self, became_connected: bool) -> bool {
        let enabled = self.auto_enable_pilot().await;
        if became_connected || enabled {
            self.sync_mcp_configs().await;
        }
        enabled
    }
}

/// Sends the self-test report back to the actor exactly once.
///
/// The spawned task owns one for the whole run; if that task panics
/// or is aborted before [`Self::send`], `Drop` sends a failed report
/// instead — the actor then still clears the running flag and
/// releases the keep-alive slot. `UnboundedSender::send` is
/// synchronous, so `Drop` can use it.
struct SelfTestReporter {
    tx: tokio::sync::mpsc::UnboundedSender<AuxEvent>,
    fgs_active: bool,
    sent: bool,
}

impl SelfTestReporter {
    fn new(tx: tokio::sync::mpsc::UnboundedSender<AuxEvent>, fgs_active: bool) -> Self {
        Self {
            tx,
            fgs_active,
            sent: false,
        }
    }

    fn send(&mut self, report: PilotSelfTestReport) {
        self.sent = true;
        let _ = self.tx.send(AuxEvent::PilotSelfTest(report));
    }
}

impl Drop for SelfTestReporter {
    fn drop(&mut self) {
        if self.sent {
            return;
        }
        let report = PilotSelfTestReport {
            passed: false,
            fgs_active: self.fgs_active,
            steps: vec![PilotSelfTestStep {
                name: "selftest".to_owned(),
                ok: false,
                ms: 0,
                detail: "self-test task ended before reporting".to_owned(),
            }],
        };
        let _ = self.tx.send(AuxEvent::PilotSelfTest(report));
    }
}

/// Whether a finishing turn may consume the shared untagged left-Mesa
/// slot. The slot belongs to CLI-harness MCP bridge calls (untagged at
/// dispatch), so only an untagged turn itself — or a tagged turn when no
/// other harness turn is live — may take it; a tagged API turn finishing
/// while a harness turn runs must leave the slot for that turn.
pub(super) fn should_take_untagged(gen_tag: Option<&str>, other_untagged_live: bool) -> bool {
    gen_tag.is_none() || !other_untagged_live
}

/// Host value for one `keepalive_count` change: `Some(1)` on the
/// `0 -> positive` edge, `Some(0)` on the `positive -> 0` edge, `None`
/// for every other change (overlapping runs and no-op releases).
pub(super) fn keepalive_transition(prev: u32, next: u32) -> Option<i32> {
    if prev == 0 && next > 0 {
        Some(1)
    } else if prev > 0 && next == 0 {
        Some(0)
    } else {
        None
    }
}

#[cfg(test)]
#[path = "pilot_ops_tests.rs"]
mod tests;

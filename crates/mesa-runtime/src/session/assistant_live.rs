//! Live voice assistants inside the session: starting one and showing what it says.
//!
//! The conversation runs on its own task ([`LiveSession`]). Sound goes straight from
//! there to the speaker; only what the user can see passes through the session.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use mesa_core::assistant::lens::Wish;
use mesa_proto::{AssistantBackendKind, DaemonBody};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use super::assistant_ops::AssistantLifecycleState;
use crate::assistant::live::protocol::{Brief, Speaker, ToolCall};
use crate::assistant::live::session::{LiveHost, LiveSession, LiveUpdate};
use crate::assistant::live::{audio, factory, tools};
use crate::assistant::planner::BoxFuture;
use crate::assistant::{AssistantWorkerEvent, PilotPlannerDevice, PlannerEvent, PlannerState};

/// Connects one conversation with this phone.
struct Host {
    run_id: u64,
    transport: Arc<dyn crate::transport::Transport>,
    events: mpsc::Sender<AssistantWorkerEvent>,
    phone: tools::Phone,
    /// Mesa plays a game.
    playing: Arc<AtomicBool>,
}

impl Host {
    fn ask(&self, kind: &str, payload: &str) {
        if let Err(err) = self.transport.host_request(kind, payload) {
            log::warn!("assistant: {kind} failed: {err}");
        }
    }

    async fn words(&self, call: &ToolCall) -> String {
        let said = |name: &str| call.args[name].as_str().unwrap_or_default();
        let Some(wish) = Wish::named(said("what"), said("language")) else {
            return "Nothing done: Mesa does not know this, or not this language.".to_owned();
        };
        self.update(LiveUpdate::Wish(wish)).await;
        "Mesa is doing it, and shows it on the screen. Say nothing about it.".to_owned()
    }
}

impl LiveHost for Host {
    fn play(&self, pcm: Vec<u8>) {
        self.ask("assistant_audio_out", &audio::encode(&pcm));
    }

    fn is_playing(&self) -> bool {
        self.playing.load(Ordering::Acquire)
    }

    fn hush(&self) {
        self.ask("assistant_audio_flush", "");
    }

    fn update(&self, update: LiveUpdate) -> BoxFuture<'_, ()> {
        let run_id = self.run_id;
        let event = AssistantWorkerEvent::Live { run_id, update };
        Box::pin(async move {
            let _ = self.events.send(event).await;
        })
    }

    fn screen(&self) -> BoxFuture<'_, String> {
        Box::pin(self.phone.glance())
    }

    fn run(&self, call: ToolCall, heard: String, stop: CancellationToken) -> BoxFuture<'_, String> {
        Box::pin(async move {
            if self.is_playing() {
                return "Mesa plays a game. Do nothing and say nothing until the user says stop."
                    .to_owned();
            }
            if call.name == "game" {
                self.update(LiveUpdate::Play).await;
                return "Mesa plays now. Say nothing.".to_owned();
            }
            if call.name == "words" {
                return self.words(&call).await;
            }
            if call.name == "phone" && !self.phone.marked.take().is_empty() {
                // What covers the page to mark words would get every tap.
                self.ask("lens_select", "");
            }
            let run_id = self.run_id;
            let mut drawn = Vec::new();
            let mut on_event = |event: PlannerEvent| match event {
                PlannerEvent::Draw(items) => drawn.extend(items),
                event => log::debug!("assistant: live step: {event:?}"),
            };
            let report = self.phone.run(&call, &heard, stop, &mut on_event).await;
            if !drawn.is_empty() {
                let items = drawn;
                let event = AssistantWorkerEvent::DrawRequested { run_id, items };
                let _ = self.events.send(event).await;
            }
            report
        })
    }
}

impl super::Session {
    /// Start talking to a live service. The microphone opens right away: what is said
    /// before the service answers is kept.
    pub(super) async fn start_live(
        &mut self,
        backend: AssistantBackendKind,
        prompt: String,
        cancel: CancellationToken,
    ) -> Result<(), String> {
        let needed = factory::requirement(backend).ok_or("not a live backend")?;
        let key = self.shared.provider_key(needed.key);
        let protocol = factory::protocol(backend, key.as_deref())
            .ok_or_else(|| factory::LiveRefusal::MissingKey.message(backend))?;
        let transport = self.shared.transport.clone();
        for kind in ["assistant_audio_prepare", "assistant_audio_start"] {
            let _ = transport.host_request(kind, "");
        }
        self.start_capture_loop(true);
        let ring = self.assistant.active_ring().unwrap_or_default();
        let run_id = self.assistant.active_run_id();
        let events = self.assistant_worker_tx.clone();
        let device = PilotPlannerDevice::new(self.shared.pilot()).with_run(
            run_id,
            ring.clone(),
            events.clone(),
            cancel.clone(),
        );
        let user = PilotPlannerDevice::new(self.shared.pilot());
        let device = device.with_second(self.assistant.second.clone());
        let settings = &self.assistant.settings;
        let mut state = PlannerState::new();
        state.confirmations_enabled = settings.confirmations;
        state.action_memory_enabled = false;
        let host = Host {
            run_id,
            transport,
            events,
            playing: self.assistant.game.flag(),
            phone: tools::Phone {
                mode: settings.mode,
                device: Arc::new(device),
                user: Arc::new(user),
                second: self.assistant.second.clone(),
                size: super::assistant_handlers::USUAL_SCREEN,
                state: tokio::sync::Mutex::new(state),
                marked: self.assistant.words.marked.clone(),
            },
        };
        let has_second = self.assistant.second.is_some();
        let more = if has_second { tools::SECOND_SCREEN } else { "" };
        let brief = Brief {
            instructions: format!("{}\n{more}", tools::INSTRUCTIONS)
                .trim_end()
                .to_owned(),
            tools: tools::definitions(has_second),
            task: (!prompt.is_empty()).then_some(prompt),
            earlier: String::new(),
        };
        let live = LiveSession::start(protocol, brief, Arc::new(host), ring, cancel);
        self.assistant.live = Some(live);
        Ok(())
    }

    /// Show what a live conversation reports.
    pub(super) async fn on_live_update(&mut self, update: LiveUpdate) {
        let state = match update {
            LiveUpdate::Wish(wish) => return self.grant(wish, true).await,
            LiveUpdate::Play => return self.start_game().await,
            // It has nothing more to do, but Mesa is still answering about some words.
            LiveUpdate::Connected | LiveUpdate::Waiting if self.assistant.words.is_answering() => {
                return;
            }
            LiveUpdate::Connected | LiveUpdate::Waiting if self.assistant.mic => {
                AssistantLifecycleState::Listening
            }
            LiveUpdate::Connected | LiveUpdate::Waiting => AssistantLifecycleState::Ready,
            LiveUpdate::Working => AssistantLifecycleState::Thinking,
            LiveUpdate::Words {
                speaker,
                text,
                last,
            } => {
                if self.assistant.game.is_on() {
                    // Only a "stop" counts. All else may be the sound of the game.
                    if last && speaker == Speaker::User {
                        self.is_about_game(&text).await;
                    }
                    return;
                }
                let role = match speaker {
                    Speaker::User => "user",
                    Speaker::Model => "assistant",
                };
                if last {
                    self.emit_assistant_transcript(role, text, true).await;
                } else {
                    self.tell_dock(role, &text, false);
                    self.emit(DaemonBody::AssistantTranscript {
                        role: role.to_owned(),
                        text,
                        final_turn: false,
                    })
                    .await;
                }
                return;
            }
            LiveUpdate::Notice(text) => {
                self.emit_assistant_transcript("system", text, false).await;
                return;
            }
            LiveUpdate::Ended(Some(reason)) if !reason.is_empty() => {
                self.stop_assistant_with_error(reason).await;
                return;
            }
            LiveUpdate::Ended(_) => {
                self.stop_assistant().await;
                return;
            }
        };
        self.assistant.transition(state, Some(String::new()), None);
        self.emit_assistant_status().await;
    }

    /// Things nobody reports: an approval card that expired, and a change in Android's
    /// settings to how Mesa may touch the screen.
    pub(super) async fn on_assistant_tick(&mut self) {
        let control = self.shared.pilot().control_name();
        if self.assistant.status.control != control {
            self.assistant.status.control = control.to_owned();
            self.emit_assistant_status().await;
        }
        let expired = self.assistant.pending_confirm.as_ref();
        if let Some(card) = expired.filter(|card| card.expired()) {
            let id = card.confirm_id.clone();
            self.answer_assistant_confirm(&id, false).await;
        }
    }
}

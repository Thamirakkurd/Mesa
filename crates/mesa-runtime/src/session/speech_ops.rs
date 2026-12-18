//! Actor wiring for speech setup: the fresh probe, the one-tap install, Cancel
//! and the microphone permission answer.
//!
//! The probe and the download run off the actor, and their answers come back as
//! aux events. Only the newest probe may change the view, and only the running
//! install may report progress, so an out-of-order or stale answer changes
//! nothing. Opening the microphone is not part of this module.

use mesa_proto::{ClientBody, DaemonBody, SpeechSetupView, MIC_ALLOWED, MIC_ASK_ON_START};
use tokio_util::sync::CancellationToken;

use super::{AuxEvent, Session};
use crate::speech::download::FetchError;
use crate::speech::engine::Backend;
use crate::speech::probe::Outcome;
use crate::speech::{self, EngineKind};

/// Host request for the microphone permission. Kotlin answers with the
/// `mic_status` speech event.
pub(crate) const HOST_SPEECH_MIC_STATUS: &str = "speech_mic_status";

/// The running install. One at a time.
struct Job {
    id: u64,
    engine: EngineKind,
    cancel: CancellationToken,
}

/// What Settings shows for speech, and what the last probe concluded.
#[derive(Default)]
pub(super) struct SpeechState {
    view: SpeechSetupView,
    /// The newest probe. Only its answer may set the view.
    probe: u64,
    job: Option<Job>,
    job_seq: u64,
    /// The last probe's conclusion: the engine, the model and the smoke test.
    outcome: Option<Outcome>,
    /// Readiness as last published to the chat voice toggle.
    published_ready: bool,
}

impl SpeechState {
    /// Whether the smoke test passed for the engine on this phone.
    pub(super) fn ready(&self) -> bool {
        self.view.is_ready()
    }

    /// The view Settings shows.
    pub(super) fn view(&self) -> &SpeechSetupView {
        &self.view
    }

    /// Whether the first probe has not answered yet. The assistant waits for it,
    /// with a deadline, instead of failing a command spoken right at cold start.
    pub(super) fn pending(&self) -> bool {
        self.outcome.is_none()
    }

    /// Mark speech ready with a stand-in engine. Test builds only.
    #[cfg(test)]
    pub(super) fn set_ready_for_test(&mut self, backend: Backend) {
        self.view.stage = mesa_proto::STAGE_READY.to_owned();
        self.outcome = Some(Outcome {
            plan: speech::Plan::Usable(EngineKind::Native),
            backend: Some(backend),
            model_path: None,
            smoke: Some(Ok(())),
        });
    }

    /// The engine that transcribes, only once the smoke test has passed.
    pub(super) fn backend(&self) -> Option<Backend> {
        if !self.ready() {
            return None;
        }
        self.outcome
            .as_ref()
            .and_then(|outcome| outcome.backend.clone())
    }
}

impl Session {
    /// Dispatch the speech setup bodies; other commands are ignored.
    pub(super) async fn on_speech_command(&mut self, body: ClientBody) {
        match body {
            ClientBody::SpeechRecheck => self.speech_recheck().await,
            ClientBody::SpeechInstall => self.speech_install().await,
            ClientBody::SpeechCancel => self.speech_cancel(),
            _ => {}
        }
    }

    /// Start a fresh probe and ask for the microphone permission. Each call
    /// makes the previous answer stale. Does not publish; callers emit.
    pub(super) fn start_speech_probe(&mut self) {
        self.voice.speech.probe = self.voice.speech.probe.wrapping_add(1);
        let probe = self.voice.speech.probe;
        let _ = self
            .shared
            .transport
            .host_request(HOST_SPEECH_MIC_STATUS, "");
        let launcher = self.shared.launcher();
        let data_dir = self.shared.data_dir().to_path_buf();
        let tx = self.aux_tx.clone();
        tokio::spawn(async move {
            let outcome = speech::probe::probe(launcher.as_ref(), &data_dir).await;
            let _ = tx.send(AuxEvent::SpeechProbed {
                probe,
                outcome: Box::new(outcome),
            });
        });
    }

    /// Recheck from Settings: a fresh probe, shown as checking until it answers.
    /// A running install keeps its own progress view.
    pub(super) async fn speech_recheck(&mut self) {
        self.start_speech_probe();
        if self.voice.speech.job.is_none() {
            let mic = self.voice.speech.view.mic.clone();
            self.voice.speech.view = SpeechSetupView {
                mic,
                ..SpeechSetupView::default()
            };
            self.emit_speech().await;
        }
    }

    /// Apply a probe answer. Stale answers are dropped. While a download runs,
    /// the answer is kept but the download keeps the view.
    pub(super) async fn on_speech_probed(&mut self, probe: u64, outcome: Outcome) {
        if probe != self.voice.speech.probe {
            log::debug!("ignoring a stale speech probe answer");
            return;
        }
        self.voice.speech.outcome = Some(outcome);
        // A command that waited for speech readiness goes on, or ends, now. The
        // answer may still be a download in progress, so this runs first.
        self.assistant_speech_changed();
        if self.voice.speech.job.is_some() {
            return;
        }
        let mic = self.voice.speech.view.mic.clone();
        if let Some(outcome) = self.voice.speech.outcome.as_ref() {
            self.voice.speech.view = speech::view_for(outcome.plan, outcome.smoke.as_ref(), &mic);
        }
        self.emit_speech().await;
    }

    /// Install the model for the engine that the last probe chose. The button is
    /// one tap, and the download is the only network use. A running install or
    /// an engine-less plan does nothing.
    pub(super) async fn speech_install(&mut self) {
        if self.voice.speech.job.is_some() {
            return;
        }
        let Some(outcome) = self.voice.speech.outcome.clone() else {
            // No answer yet: check first, then the person presses Install again.
            self.speech_recheck().await;
            return;
        };
        let (Some(engine), Some(target)) = (outcome.engine(), outcome.model_path.clone()) else {
            return;
        };
        // A failed smoke test is a repair: the whole file is checked against the
        // pinned hash before it is kept or replaced.
        let repairing = matches!(outcome.smoke, Some(Err(_)));
        self.voice.speech.job_seq = self.voice.speech.job_seq.wrapping_add(1);
        let id = self.voice.speech.job_seq;
        let cancel = CancellationToken::new();
        self.voice.speech.job = Some(Job {
            id,
            engine,
            cancel: cancel.clone(),
        });
        self.voice.speech.view = speech::downloading_view(0, speech::WHISPER_MODEL_BYTES, engine);
        self.emit_speech().await;
        let tx = self.aux_tx.clone();
        tokio::spawn(async move {
            let progress_tx = tx.clone();
            let progress = move |done: u64, total: u64| {
                let _ = progress_tx.send(AuxEvent::SpeechProgress {
                    job: id,
                    done,
                    total,
                });
            };
            let result = if repairing {
                speech::probe::repair(&target, &cancel, progress).await
            } else {
                speech::probe::install(&target, &cancel, progress).await
            };
            let _ = tx.send(AuxEvent::SpeechInstalled { job: id, result });
        });
    }

    /// Cancel the running download. The partial file is kept for the next install.
    pub(super) fn speech_cancel(&self) {
        if let Some(job) = self.voice.speech.job.as_ref() {
            job.cancel.cancel();
        }
    }

    /// Download progress for the running install only.
    pub(super) async fn on_speech_progress(&mut self, job: u64, done: u64, total: u64) {
        let engine = match self.voice.speech.job.as_ref() {
            Some(current) if current.id == job => current.engine,
            _ => return,
        };
        self.voice.speech.view = speech::downloading_view(done, total, engine);
        self.emit_speech().await;
    }

    /// The install ended. Success starts a fresh probe, which runs the smoke test.
    pub(super) async fn on_speech_installed(&mut self, job: u64, result: Result<(), FetchError>) {
        let engine = match self.voice.speech.job.as_ref() {
            Some(current) if current.id == job => current.engine,
            _ => {
                log::debug!("ignoring a stale speech install result");
                return;
            }
        };
        self.voice.speech.job = None;
        let mic = self.voice.speech.view.mic.clone();
        match result {
            Ok(()) => self.speech_recheck().await,
            Err(FetchError::Cancelled) => {
                self.voice.speech.view = speech::stopped_view(engine, &mic);
                self.emit_speech().await;
            }
            Err(FetchError::Failed(message)) => {
                self.voice.speech.view = speech::failed_view(&message, engine, &mic);
                self.emit_speech().await;
            }
        }
    }

    /// The microphone permission answer from the phone. Anything but `allowed`
    /// means Android asks when Hands-free starts.
    pub(super) async fn on_mic_status(&mut self, answer: &str) {
        let mic = if answer == MIC_ALLOWED {
            MIC_ALLOWED
        } else {
            MIC_ASK_ON_START
        };
        if self.voice.speech.view.mic == mic {
            return;
        }
        self.voice.speech.view.mic = mic.to_owned();
        self.emit_speech().await;
    }

    /// Publish the speech view, the Settings readiness rows that depend on it,
    /// and, when readiness changes, the chat voice toggle.
    pub(super) async fn emit_speech(&mut self) {
        let ready = self.voice.speech.ready();
        self.emit(DaemonBody::SpeechSetup(self.voice.speech.view.clone()))
            .await;
        self.emit_pilot_session().await;
        self.emit_assistant().await;
        if ready != self.voice.speech.published_ready {
            self.voice.speech.published_ready = ready;
            self.emit_setting_patch("voice_whisper_available", ready.to_string())
                .await;
        }
    }
}

//! Assistant actor state owned by the session.
//!
//! The planner runs in its own task; this struct is the cheap, synchronous
//! bookkeeping the session keeps: settings, status, and the handle needed to
//! cancel a running task. It never holds a secret.

use mesa_proto::{AssistantBackendKind, AssistantMode, AssistantSettings, AssistantStatus};
use tokio::sync::oneshot;
use tokio_util::sync::CancellationToken;

use crate::assistant::voice::VoiceCapture;

/// SQLite `app_meta` key holding the JSON settings blob.
pub const SETTINGS_KEY: &str = "assistant_settings";

/// Why a start request was refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StartRefusal {
    /// The first-use disclosure has not been accepted.
    DisclosureRequired,
    /// The backend's vendor was never disclosed to the user.
    ProviderNotDisclosed(String),
}

impl StartRefusal {
    pub fn message(&self) -> String {
        match self {
            Self::DisclosureRequired => "Assistant disclosure not accepted".to_owned(),
            Self::ProviderNotDisclosed(vendor) => format!(
                "Accept the disclosure for {vendor} first: switch to the Assistant sheet to review it"
            ),
        }
    }
}

/// A confirmation waiting for the user's answer.
pub struct PendingConfirm {
    pub confirm_id: String,
    pub reply: oneshot::Sender<bool>,
}

/// Session-side assistant state.
#[derive(Default)]
pub struct AssistantActor {
    pub settings: AssistantSettings,
    pub status: AssistantStatus,
    /// Resolves targets: fuzzy first, then the model when one is configured.
    pub grounder: crate::assistant::grounder::Grounder,
    /// Cancels the running planner task, if any.
    pub active_cancel: Option<CancellationToken>,
    /// Cancels the background Shizuku capture loop, if one is running.
    pub capture_cancel: Option<CancellationToken>,
    /// The live backend for this run, when the run is a live one.
    pub live: Option<crate::assistant::live::session::LiveSession>,
    /// The risky action awaiting an answer.
    pub pending_confirm: Option<PendingConfirm>,
    /// Set once the user has denied something; further actions pause.
    pub denial_latch: bool,
    /// Microphone toggle from the dock.
    pub mic: bool,
    /// The in-flight push-to-talk recording, when the mic is actually open.
    pub capture: Option<VoiceCapture>,
}

/// What a finished recording should be transcribed into.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VoiceOutcome {
    /// The recording was sent to a transcriber and produced this text.
    Text(String),
    /// Nothing usable was recorded.
    Silent,
    /// Transcription failed for this reason.
    Failed(String),
}

impl AssistantActor {
    /// Whether a run is in progress.
    pub fn is_running(&self) -> bool {
        self.active_cancel.is_some()
    }

    /// Parse persisted settings JSON, falling back to defaults.
    pub fn settings_from_json(json: Option<&str>) -> AssistantSettings {
        json.and_then(|raw| serde_json::from_str(raw).ok())
            .unwrap_or_default()
    }

    /// The settings as they are persisted.
    pub fn settings_json(&self) -> String {
        serde_json::to_string(&self.settings).unwrap_or_else(|_| "{}".to_owned())
    }

    /// Enforce the disclosure gate before a run may start.
    ///
    /// Uses the shared [`mesa_proto::required_disclosed_providers`] helper so
    /// the gate here and the consent prompt in the UI agree on every provider
    /// id: local GGUF needs no cloud consent, cloud models need their vendor,
    /// and live backends need the vendor of their socket.
    pub fn check_disclosure(
        &self,
        backend: AssistantBackendKind,
        active_provider_id: &str,
    ) -> Result<(), StartRefusal> {
        if !self.settings.disclosure_accepted {
            return Err(StartRefusal::DisclosureRequired);
        }
        let mut settings = self.settings.clone();
        settings.backend = backend;
        for vendor in mesa_proto::required_disclosed_providers(&settings, active_provider_id) {
            if !self.settings.disclosed_providers.contains(&vendor) {
                return Err(StartRefusal::ProviderNotDisclosed(vendor));
            }
        }
        Ok(())
    }

    /// Begin a run, returning the cancellation token for the spawned task.
    pub fn begin(
        &mut self,
        mode: AssistantMode,
        backend: AssistantBackendKind,
    ) -> CancellationToken {
        let cancel = CancellationToken::new();
        self.status = AssistantStatus {
            running: true,
            label: "Starting".to_owned(),
            mode,
            backend,
            error: String::new(),
        };
        self.active_cancel = Some(cancel.clone());
        self.denial_latch = false;
        cancel
    }

    /// Stop the run: cancel the task and fail-close any pending confirmation.
    ///
    /// Returns whether anything was actually running.
    pub fn stop(&mut self, label: &str) -> bool {
        let was_running = self.active_cancel.is_some();
        if let Some(cancel) = self.active_cancel.take() {
            cancel.cancel();
        }
        // Never let a background capture loop outlive the run.
        if let Some(capture) = self.capture_cancel.take() {
            capture.cancel();
        }
        // Closing the live backend stops audio; `Close` cancels its tasks.
        if let Some(mut live) = self.live.take() {
            live.close();
        }
        if let Some(pending) = self.pending_confirm.take() {
            // Fail closed: an unanswered risky action is a "no".
            let _ = pending.reply.send(false);
        }
        self.status.running = false;
        self.status.label = label.to_owned();
        was_running
    }

    /// Answer a pending confirmation by id.
    ///
    /// Returns the approval that was delivered, or `None` for an unknown id
    /// (a late tap on a stale card must not approve anything).
    pub fn answer_confirm(&mut self, confirm_id: &str, approved: bool) -> Option<bool> {
        let pending = self.pending_confirm.take()?;
        if pending.confirm_id != confirm_id {
            // Put it back: this answer was for a different card.
            self.pending_confirm = Some(pending);
            return None;
        }
        let _ = pending.reply.send(approved);
        if !approved {
            self.denial_latch = true;
        }
        Some(approved)
    }

    /// Whether the microphone is actually recording right now.
    pub fn is_recording(&self) -> bool {
        self.mic && self.capture.is_some()
    }

    /// Start a push-to-talk recording. Returns the capture that is now open.
    pub fn start_recording(&mut self) -> &mut VoiceCapture {
        self.mic = true;
        self.capture.get_or_insert_with(VoiceCapture::default)
    }

    /// One frame of microphone audio; returns the finished recording when the
    /// capture ended (endpoint silence after speech, or the time cap).
    pub fn push_audio(&mut self, frame: &[u8], now: std::time::Instant) -> Option<VoiceCapture> {
        let capture = self.capture.as_mut()?;
        if capture.push(frame, now) {
            return self.finish_recording();
        }
        None
    }

    /// Close the recording and hand it back for transcription.
    pub fn finish_recording(&mut self) -> Option<VoiceCapture> {
        self.mic = false;
        self.capture.take()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn disclosure_gate_requires_acceptance_and_vendor() {
        let mut actor = AssistantActor::default();
        assert_eq!(
            actor.check_disclosure(AssistantBackendKind::Planner, "deepseek"),
            Err(StartRefusal::DisclosureRequired)
        );
        actor.settings.disclosure_accepted = true;
        assert_eq!(
            actor.check_disclosure(AssistantBackendKind::OpenAiRealtime, ""),
            Err(StartRefusal::ProviderNotDisclosed("openai".to_owned()))
        );
        actor.settings.disclosed_providers.push("openai".to_owned());
        assert!(actor
            .check_disclosure(AssistantBackendKind::OpenAiRealtime, "")
            .is_ok());
        // A different vendor is still gated.
        assert!(actor
            .check_disclosure(AssistantBackendKind::GeminiLive1, "")
            .is_err());
    }

    #[test]
    fn disclosure_gate_covers_planner_provider_and_skips_local() {
        let mut actor = AssistantActor::default();
        actor.settings.disclosure_accepted = true;
        actor.settings.disclosed_providers = vec!["deepseek".to_owned()];
        // The explicitly picked provider is the one that must be disclosed.
        actor.settings.provider_id = "deepseek".to_owned();
        assert!(actor
            .check_disclosure(AssistantBackendKind::Planner, "openai")
            .is_ok());
        // Switching to another cloud provider re-arms the gate.
        actor.settings.provider_id = "gemini".to_owned();
        assert_eq!(
            actor.check_disclosure(AssistantBackendKind::Planner, "deepseek"),
            Err(StartRefusal::ProviderNotDisclosed("google".to_owned()))
        );
        // Local GGUF stays on-device and never needs cloud consent.
        actor.settings.provider_id = "local-gguf".to_owned();
        assert!(actor
            .check_disclosure(AssistantBackendKind::Planner, "gemini")
            .is_ok());
        // An empty picker falls back to the active session's provider.
        actor.settings.provider_id.clear();
        assert!(actor
            .check_disclosure(AssistantBackendKind::Planner, "deepseek")
            .is_ok());
        assert!(actor
            .check_disclosure(AssistantBackendKind::Planner, "anthropic")
            .is_err());
    }

    #[test]
    fn settings_round_trip_through_json() {
        let mut actor = AssistantActor::default();
        actor.settings.mode = AssistantMode::Act;
        actor.settings.confirmations = false;
        let json = actor.settings_json();
        let parsed = AssistantActor::settings_from_json(Some(&json));
        assert_eq!(parsed, actor.settings);
        // Garbage falls back to defaults, which keep confirmations on.
        assert!(AssistantActor::settings_from_json(Some("not json")).confirmations);
        assert!(AssistantActor::settings_from_json(None).confirmations);
    }

    #[tokio::test]
    async fn stop_fails_closed_on_a_pending_confirm() {
        let mut actor = AssistantActor::default();
        let _cancel = actor.begin(AssistantMode::Act, AssistantBackendKind::Planner);
        let (tx, rx) = oneshot::channel();
        actor.pending_confirm = Some(PendingConfirm {
            confirm_id: "c1".to_owned(),
            reply: tx,
        });
        assert!(actor.stop("Paused"));
        assert!(!rx.await.expect("answer"));
        assert!(!actor.status.running);
        assert_eq!(actor.status.label, "Paused");
        assert!(actor.active_cancel.is_none());
    }

    #[tokio::test]
    async fn confirm_answers_must_match_the_active_card() {
        let mut actor = AssistantActor::default();
        let (tx, rx) = oneshot::channel();
        actor.pending_confirm = Some(PendingConfirm {
            confirm_id: "c1".to_owned(),
            reply: tx,
        });
        assert_eq!(actor.answer_confirm("stale", true), None);
        assert!(actor.pending_confirm.is_some(), "the real card stays");
        assert_eq!(actor.answer_confirm("c1", true), Some(true));
        assert!(rx.await.expect("answer"));
        assert!(!actor.denial_latch);
    }

    #[tokio::test]
    async fn a_denial_latches() {
        let mut actor = AssistantActor::default();
        let (tx, _rx) = oneshot::channel();
        actor.pending_confirm = Some(PendingConfirm {
            confirm_id: "c1".to_owned(),
            reply: tx,
        });
        assert_eq!(actor.answer_confirm("c1", false), Some(false));
        assert!(actor.denial_latch);
    }

    #[tokio::test]
    async fn stopping_the_run_cancels_the_capture_loop() {
        let mut actor = AssistantActor::default();
        let _run = actor.begin(AssistantMode::Act, AssistantBackendKind::Planner);
        let capture = CancellationToken::new();
        actor.capture_cancel = Some(capture.clone());
        assert!(actor.stop("Paused"));
        assert!(capture.is_cancelled(), "the capture loop is cancelled");
        assert!(actor.capture_cancel.is_none(), "and forgotten");
    }

    #[test]
    fn mic_state_only_claims_recording_while_capturing() {
        let mut actor = AssistantActor::default();
        assert!(!actor.is_recording(), "idle is never 'listening'");
        actor.start_recording();
        assert!(actor.is_recording());
        let capture = actor.finish_recording().expect("a capture");
        assert!(!actor.is_recording(), "a finished capture stops listening");
        assert!(!capture.voiced);
        assert!(
            actor.finish_recording().is_none(),
            "nothing is captured twice"
        );
    }

    #[test]
    fn captured_audio_endpoints_into_a_finished_recording() {
        use std::time::{Duration, Instant};
        let mut actor = AssistantActor::default();
        actor.start_recording();
        let now = Instant::now();
        // A loud frame, then 1.5 s of silence, ends the capture.
        let loud: Vec<u8> = (0..320)
            .flat_map(|i| {
                let value: i16 = if i % 2 == 0 { 8000 } else { -8000 };
                value.to_le_bytes()
            })
            .collect();
        assert!(actor.push_audio(&loud, now).is_none());
        assert!(actor
            .push_audio(&vec![0u8; 640], now + Duration::from_millis(1600))
            .is_some());
        assert!(!actor.is_recording());
    }
}

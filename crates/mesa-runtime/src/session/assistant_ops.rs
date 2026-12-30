//! Assistant actor state owned by the session.
//!
//! Each active run lives in its own [`AssistantRun`] holding an isolated
//! cancellation token, task queue, frame ring, capture handle, planner handle,
//! live backend, microphone recording and pending confirmation. Nothing here
//! holds a secret or uses process-global mutable session state.

use std::collections::VecDeque;
use std::sync::Arc;
use std::time::{Duration, Instant};

use mesa_proto::{
    AssistantBackendKind, AssistantConfirmPrompt, AssistantMode, AssistantSettings, AssistantStatus,
};
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

use crate::assistant::control::{Part, Playback, Sentence, Task};
use crate::assistant::frame_ring::FrameRing;
use crate::assistant::voice::VoiceCapture;
use crate::assistant::{Second, ASSISTANT_TASK_CAPACITY, MAX_RECENT_TRANSCRIPT};

/// SQLite `app_meta` key holding the JSON settings blob.
pub const SETTINGS_KEY: &str = "assistant_settings";

/// Authoritative lifecycle states for the Assistant state machine.
///
/// Running state and dock visibility derive exclusively from this enum —
/// never by comparing status label strings.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AssistantLifecycleState {
    #[default]
    Idle,
    Starting,
    Ready,
    Listening,
    Transcribing,
    Thinking,
    Speaking,
    Confirming,
    Paused,
    Error,
}

impl AssistantLifecycleState {
    /// Whether an active session is alive in this state.
    pub fn is_running(self) -> bool {
        matches!(
            self,
            Self::Starting
                | Self::Ready
                | Self::Listening
                | Self::Transcribing
                | Self::Thinking
                | Self::Speaking
                | Self::Confirming
                | Self::Paused
        )
    }

    /// Canonical display label for this lifecycle state.
    pub fn label(self) -> &'static str {
        match self {
            Self::Idle => "Idle",
            Self::Starting => "Starting",
            Self::Ready => "Ready",
            Self::Listening => "Listening",
            Self::Transcribing => "Transcribing",
            Self::Thinking => "Thinking",
            Self::Speaking => "Speaking",
            Self::Confirming => "Confirming",
            Self::Paused => "Paused",
            Self::Error => "Error",
        }
    }
}

/// One retained transcript line for reconnect replay.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecentTranscriptEntry {
    pub role: String,
    pub text: String,
    pub final_turn: bool,
}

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

/// A risky-action confirmation scoped to one run, with a monotonic deadline.
pub struct PendingConfirm {
    pub run_id: u64,
    pub confirm_id: String,
    pub summary: String,
    pub reason: String,
    pub deadline: Instant,
    pub reply: oneshot::Sender<bool>,
}

impl PendingConfirm {
    pub fn expired(&self) -> bool {
        self.deadline <= Instant::now() || self.reply.is_closed()
    }

    /// Wire prompt with the remaining countdown (seconds) for reconnect replay.
    pub fn to_prompt(&self) -> AssistantConfirmPrompt {
        let now = Instant::now();
        let remaining = self.deadline.saturating_duration_since(now).as_secs();
        AssistantConfirmPrompt {
            confirm_id: self.confirm_id.clone(),
            countdown_s: u32::try_from(remaining.max(1)).unwrap_or(u32::MAX),
            summary: self.summary.clone(),
            reason: self.reason.clone(),
        }
    }
}

/// All mutable state belonging to one active Assistant run.
pub struct AssistantRun {
    pub run_id: u64,
    pub task_id: u64,
    pub frozen_provider_id: String,
    pub frozen_model_id: String,
    pub cancel: CancellationToken,
    pub capture_cancel: Option<CancellationToken>,
    pub capture_handle: Option<JoinHandle<()>>,
    pub planner_handle: Option<JoinHandle<()>>,
    pub task_tx: Option<mpsc::Sender<Task>>,
    pub playback: Playback,
    pub resume_thinking: bool,
    pub ring: FrameRing,
    pub pending_confirm: Option<PendingConfirm>,
    pub last_result: String,
    /// Whether an early-start screen pre-capture has already fired for the
    /// currently spoken partial utterance.
    pub speech_precapture_done: bool,
}

impl AssistantRun {
    /// Allocate a fresh isolated run.
    pub fn new(run_id: u64, cancel: CancellationToken) -> Self {
        Self {
            run_id,
            task_id: 0,
            frozen_provider_id: String::new(),
            frozen_model_id: String::new(),
            playback: Playback::new(&cancel),
            resume_thinking: false,
            cancel,
            capture_cancel: None,
            capture_handle: None,
            planner_handle: None,
            task_tx: None,
            ring: FrameRing::default(),
            pending_confirm: None,
            last_result: String::new(),
            speech_precapture_done: false,
        }
    }
}

/// Session-side assistant state.
pub struct AssistantActor {
    pub settings: AssistantSettings,
    pub status: AssistantStatus,
    pub state: AssistantLifecycleState,
    /// Monotonic run id counter; 0 is reserved for "no active run".
    next_run_id: u64,
    /// Currently active run, if any.
    pub active_run: Option<AssistantRun>,
    /// Bounded recent transcript retained for renderer reconnect replay.
    recent: VecDeque<RecentTranscriptEntry>,
    /// Short summary of the most recent completed task.
    pub last_result: String,
    /// Legacy compatibility mirror while callers migrate to `active_run`.
    pub active_cancel: Option<CancellationToken>,
    /// Cancels the background Shizuku capture loop, if one is running.
    pub capture_cancel: Option<CancellationToken>,
    /// The screen this run works on, if the user wants to keep the phone's own.
    pub second: Option<Arc<Second>>,
    /// The newest picture of it, as a JPEG in base64.
    pub second_picture: String,
    /// The live backend for this run, when the run is a live one.
    pub live: Option<crate::assistant::live::session::LiveSession>,
    /// The risky action awaiting an answer.
    pub pending_confirm: Option<PendingConfirm>,
    /// Microphone toggle from the dock.
    pub mic: bool,
    /// Continuous Skydive voice conversation is enabled for this Planner run:
    /// AudioRecord stays warm across turns and resumes Listening automatically
    /// after each task / TTS reply until muted or stopped.
    pub voice_continuous: bool,
    pub speech: Option<crate::assistant::speech::LiveMic>,
    pub speech_pool: crate::assistant::speech::SpeechPool,
    /// The owner is teaching Mesa a voice.
    pub lessons: Option<crate::assistant::speech::speaker::Lessons>,
    pub speech_test: Option<crate::assistant::speech::SpeechTest>,
    pub speech_report: String,
    /// Defaults to `true` (CPU Nemotron) so startup never stalls on QNN HTP;
    /// cleared only when `Test NPU` proves NPU is faster than CPU.
    pub npu_paused: bool,
    pub speech_busy: bool,
    pub speech_note: String,
    /// Which commands of the sentence that is being spoken are already on their way.
    pub flow: mesa_core::assistant::flow::Flow,
    /// That sentence, once its first command is on its way.
    pub sentence: Option<Sentence>,
    /// Mesa is reading a reply aloud, until `tts_done` (or a timeout).
    pub tts_speaking: bool,
    /// Identifies this reply across synthesis, Android playback and timeouts.
    /// Never reset between runs. Zero belongs to voice previews.
    pub tts_request: u64,
    /// What it has read last. The microphone may have heard it, too.
    pub said: String,
    /// Ends as soon as something else is drawn.
    pub drawn: CancellationToken,
    /// The apps on the phone: package and name.
    pub phone_apps: std::collections::BTreeMap<String, String>,
    /// The in-flight push-to-talk recording, when the mic is actually open.
    pub capture: Option<VoiceCapture>,
    /// User-saved procedural workflows loaded from SQLite (Schema V21).
    pub workflows: Vec<mesa_proto::AssistantWorkflowInfo>,
    /// Most recent user task text (used only when the user explicitly says
    /// "remember this workflow").
    pub last_task: String,
    /// Captured semantic steps from the most recent completed task.
    pub last_trace: Vec<mesa_core::assistant::RecordedStep>,
    /// What is being done with the words on the screen.
    pub words: super::lens_ops::Words,
    pub game: super::game_ops::GameMode,
    pub role: mesa_proto::AssistantRole,
    /// The languages the phone is set to, the first one first.
    pub phone_languages: Vec<&'static mesa_core::assistant::lens::Language>,
}

impl Default for AssistantActor {
    fn default() -> Self {
        Self {
            settings: AssistantSettings::default(),
            status: AssistantStatus::default(),
            state: AssistantLifecycleState::default(),
            next_run_id: 0,
            active_run: None,
            recent: VecDeque::new(),
            last_result: String::new(),
            active_cancel: None,
            capture_cancel: None,
            live: None,
            second: None,
            second_picture: String::new(),
            pending_confirm: None,
            mic: false,
            voice_continuous: false,
            speech: None,
            speech_pool: crate::assistant::speech::SpeechPool::default(),
            lessons: None,
            speech_test: None,
            speech_report: String::new(),
            npu_paused: true,
            speech_busy: false,
            speech_note: String::new(),
            flow: mesa_core::assistant::flow::Flow::default(),
            sentence: None,
            tts_speaking: false,
            tts_request: 0,
            said: String::new(),
            drawn: CancellationToken::new(),
            phone_apps: std::collections::BTreeMap::new(),
            capture: None,
            workflows: Vec::new(),
            last_task: String::new(),
            last_trace: Vec::new(),
            words: super::lens_ops::Words::default(),
            game: super::game_ops::GameMode::default(),
            role: mesa_proto::AssistantRole::default(),
            phone_languages: Vec::new(),
        }
    }
}

impl AssistantActor {
    /// Whether an active run is in progress.
    pub fn is_running(&self) -> bool {
        self.state.is_running() && (self.active_run.is_some() || self.active_cancel.is_some())
    }

    /// Active run id, or 0 when idle.
    pub fn active_run_id(&self) -> u64 {
        self.active_run.as_ref().map_or(0, |run| run.run_id)
    }

    /// Active run's isolated frame ring, when running.
    pub fn active_ring(&self) -> Option<FrameRing> {
        self.active_run.as_ref().map(|run| run.ring.clone())
    }

    /// Record one transcript entry in the bounded Recent replay buffer.
    pub fn push_recent(&mut self, role: &str, text: &str, final_turn: bool) {
        let trimmed = text.trim();
        if trimmed.is_empty() {
            return;
        }
        if self.recent.len() >= MAX_RECENT_TRANSCRIPT {
            self.recent.pop_front();
        }
        self.recent.push_back(RecentTranscriptEntry {
            role: role.to_owned(),
            text: trimmed.to_owned(),
            final_turn,
        });
    }

    /// Retained Recent transcript entries for reconnect replay.
    pub fn recent_entries(&self) -> Vec<RecentTranscriptEntry> {
        self.recent.iter().cloned().collect()
    }

    /// Current pending confirmation prompt with remaining countdown, if any.
    pub fn pending_confirm_prompt(&self) -> Option<AssistantConfirmPrompt> {
        self.pending_confirm
            .as_ref()
            .filter(|card| !card.expired())
            .map(PendingConfirm::to_prompt)
    }

    /// Continuous voice stays enabled between utterances. The sheet displays
    /// that switch separately from the momentary listening state.
    pub fn controls(&self) -> mesa_proto::DaemonBody {
        let running = self.is_running();
        mesa_proto::DaemonBody::AssistantControls {
            voice_on: running && (self.voice_continuous || self.mic),
            input_enabled: running
                && self.pending_confirm.is_none()
                && self.state != AssistantLifecycleState::Starting,
            confirm_id: self.pending_confirm.as_ref().map(|p| p.confirm_id.clone()),
        }
    }

    /// Create a fresh task channel for the active run and return its receiver.
    pub fn attach_task_channel(&mut self) -> Option<mpsc::Receiver<Task>> {
        let run = self.active_run.as_mut()?;
        let (tx, rx) = mpsc::channel(ASSISTANT_TASK_CAPACITY);
        run.task_tx = Some(tx);
        Some(rx)
    }

    /// Whether a run waits for its next task, with none in hand and none in line.
    pub fn is_idle(&self) -> bool {
        use AssistantLifecycleState::{Listening, Ready};
        let waits = |run: &AssistantRun| {
            let queued = |tx: &mpsc::Sender<Task>| tx.capacity() < tx.max_capacity();
            !*run.playback.paused.borrow() && !run.task_tx.as_ref().is_some_and(queued)
        };
        matches!(self.state, Ready | Listening)
            && self.pending_confirm.is_none()
            && self.active_run.as_ref().is_some_and(waits)
    }

    /// Whether the run has nobody left to do its tasks.
    pub fn is_deserted(&self) -> bool {
        let run = self.active_run.as_ref();
        run.and_then(|run| run.task_tx.as_ref())
            .is_some_and(mpsc::Sender::is_closed)
    }

    /// Queue one task onto the active run's bounded task channel.
    pub fn enqueue_task(&self, text: String) -> Result<(), &'static str> {
        self.enqueue(text, None)
    }

    /// Queue one task, or one command out of a longer sentence.
    pub fn enqueue(&self, text: String, part: Option<Part>) -> Result<(), &'static str> {
        let trimmed = text.trim();
        if trimmed.is_empty() {
            return Err("Task text is empty");
        }
        let Some(run) = self.active_run.as_ref() else {
            return Err("Assistant is not running");
        };
        let Some(tx) = run.task_tx.as_ref() else {
            return Err("Assistant task queue is unavailable");
        };
        let text = trimmed.to_owned();
        let task = match part {
            Some(part) => run.playback.part(text, part),
            None => run.playback.queued(text),
        };
        tx.try_send(task).map_err(|err| match err {
            mpsc::error::TrySendError::Full(_) => {
                "Task queue is full; wait for the current task to finish"
            }
            mpsc::error::TrySendError::Closed(_) => "Assistant worker is no longer accepting tasks",
        })
    }

    /// Authoritative state transition updating both lifecycle enum and wire status.
    pub fn transition(
        &mut self,
        next: AssistantLifecycleState,
        error: Option<String>,
        last_result: Option<String>,
    ) {
        self.state = next;
        self.status.running = next.is_running();
        self.status.label = next.label().to_owned();
        if let Some(err) = error {
            self.status.error = err;
        }
        if let Some(res) = last_result {
            self.last_result = res.clone();
            if let Some(run) = self.active_run.as_mut() {
                run.last_result = res;
            }
        }
    }

    /// Structured, versioned host payload for `assistant_status`.
    pub fn status_host_payload(&self) -> String {
        serde_json::json!({
            "v": 1,
            "run_id": self.active_run_id(),
            "label": self.status.label,
            "mode": self.status.mode.label(),
            "backend": format!("{:?}", self.status.backend),
            "running": self.status.running,
            "mic": self.mic,
            "error": self.status.error,
            "last_result": self.last_result,
            // Live services hear everybody.
            "only_my_voice": self.settings.only_my_voice
                && self.status.backend == AssistantBackendKind::Planner,
        })
        .to_string()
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

    /// Allocate and begin a new isolated run, returning its `(run_id, cancel)`.
    pub fn begin_run(
        &mut self,
        mode: AssistantMode,
        backend: AssistantBackendKind,
    ) -> (u64, CancellationToken) {
        self.next_run_id = self.next_run_id.saturating_add(1).max(1);
        let run_id = self.next_run_id;
        let cancel = CancellationToken::new();
        self.active_run = Some(AssistantRun::new(run_id, cancel.clone()));
        self.active_cancel = Some(cancel.clone());
        self.mic = false;
        self.speech = None;
        self.speech_pool.clear();
        self.voice_continuous = false;
        self.tts_speaking = false;
        self.capture = None;
        self.second = None;
        self.pending_confirm = None;
        self.status = AssistantStatus {
            running: true,
            label: AssistantLifecycleState::Starting.label().to_owned(),
            mode,
            backend,
            ..AssistantStatus::default()
        };
        self.state = AssistantLifecycleState::Starting;
        self.last_result.clear();
        (run_id, cancel)
    }

    /// Compatibility wrapper returning only the cancellation token.
    #[cfg(test)]
    pub fn begin(
        &mut self,
        mode: AssistantMode,
        backend: AssistantBackendKind,
    ) -> CancellationToken {
        self.begin_run(mode, backend).1
    }

    /// Stop the active run idempotently: invalidate run, cancel workers and
    /// fail-close any pending confirmation. Returns `(was_running, handles)`.
    pub fn stop_with_handles(
        &mut self,
        final_state: AssistantLifecycleState,
        error: Option<String>,
    ) -> (bool, Vec<JoinHandle<()>>) {
        let mut handles = Vec::new();
        let was_running = self.active_run.is_some() || self.active_cancel.is_some();
        if let Some(mut run) = self.active_run.take() {
            run.cancel.cancel();
            if let Some(capture_cancel) = run.capture_cancel.take() {
                capture_cancel.cancel();
            }
            if let Some(handle) = run.capture_handle.take() {
                handles.push(handle);
            }
            if let Some(handle) = run.planner_handle.take() {
                handles.push(handle);
            }
            run.task_tx.take();
            if let Some(pending) = run.pending_confirm.take() {
                let _ = pending.reply.send(false);
            }
        }
        if let Some(cancel) = self.active_cancel.take() {
            cancel.cancel();
        }
        if let Some(capture) = self.capture_cancel.take() {
            capture.cancel();
        }
        self.live = None;
        if let Some(pending) = self.pending_confirm.take() {
            let _ = pending.reply.send(false);
        }
        self.mic = false;
        self.speech = None;
        self.speech_pool.clear();
        self.voice_continuous = false;
        self.tts_speaking = false;
        self.capture = None;
        self.transition(final_state, error, None);
        (was_running, handles)
    }

    /// Stop the run with a terminal label (`"Idle"`, `"Paused"`, `"Error"`).
    #[cfg(test)]
    pub fn stop(&mut self, label: &str) -> bool {
        let target = match label {
            "Error" => AssistantLifecycleState::Error,
            "Paused" => AssistantLifecycleState::Paused,
            _ => AssistantLifecycleState::Idle,
        };
        let (was_running, _handles) = self.stop_with_handles(target, None);
        // `stop` is always terminal: never leave `running = true` after teardown.
        self.status.running = false;
        self.status.label = label.to_owned();
        self.state = if target == AssistantLifecycleState::Error {
            AssistantLifecycleState::Error
        } else {
            AssistantLifecycleState::Idle
        };
        was_running
    }

    /// Park a risky-action confirmation scoped to the active run.
    pub fn install_confirm(
        &mut self,
        run_id: u64,
        confirm_id: String,
        summary: String,
        reason: String,
        countdown_s: u64,
        reply: oneshot::Sender<bool>,
    ) -> Result<AssistantConfirmPrompt, oneshot::Sender<bool>> {
        if self.active_run_id() != run_id && run_id != 0 {
            return Err(reply);
        }
        // Fail-close any previous card before installing the new one.
        if let Some(old) = self.pending_confirm.take() {
            let _ = old.reply.send(false);
        }
        let deadline = Instant::now() + Duration::from_secs(countdown_s.max(1));
        let prompt = AssistantConfirmPrompt {
            confirm_id: confirm_id.clone(),
            countdown_s: u32::try_from(countdown_s.max(1)).unwrap_or(u32::MAX),
            summary: summary.clone(),
            reason: reason.clone(),
        };
        self.pending_confirm = Some(PendingConfirm {
            run_id,
            confirm_id,
            summary,
            reason,
            deadline,
            reply,
        });
        self.transition(AssistantLifecycleState::Confirming, None, None);
        Ok(prompt)
    }

    /// Answer a pending confirmation by id, enforcing active run identity.
    pub fn answer_confirm(&mut self, confirm_id: &str, approved: bool) -> Option<bool> {
        let pending = self.pending_confirm.take()?;
        let active_id = self.active_run_id();
        if pending.confirm_id != confirm_id || (pending.run_id != 0 && pending.run_id != active_id)
        {
            self.pending_confirm = Some(pending);
            return None;
        }
        // A tap may race the worker timeout. Never report an approval that
        // arrived too late or that the waiting worker could not receive.
        let approved = approved && !pending.expired();
        let approved = pending.reply.send(approved).is_ok() && approved;
        if self.live.is_some() {
            // A live voice hears the answer itself and asks what to do instead.
            self.transition(AssistantLifecycleState::Thinking, None, None);
            return Some(approved);
        }
        if !approved {
            // This task ends, and with it everything queued behind it. The assistant
            // itself stays, ready to be told something else.
            if let Some(run) = self.active_run.as_mut() {
                run.playback.replace(&run.cancel);
            }
            self.transition(AssistantLifecycleState::Ready, Some(String::new()), None);
        } else if self.is_running() {
            self.transition(AssistantLifecycleState::Thinking, None, None);
        }
        Some(approved)
    }

    /// Whether the microphone is actually recording right now.
    pub fn is_recording(&self) -> bool {
        self.mic && (self.speech.is_some() || self.capture.is_some())
    }

    /// Start a push-to-talk recording. Returns the capture that is now open.
    pub fn start_recording(&mut self) -> &mut VoiceCapture {
        self.mic = true;
        self.capture.get_or_insert_with(VoiceCapture::default)
    }

    /// One frame of microphone audio; returns the finished recording when the
    /// capture ended (endpoint silence after speech, or the time cap).
    pub fn push_audio(&mut self, frame: &[u8], now: Instant) -> Option<VoiceCapture> {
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

    /// Re-open a fresh utterance buffer when continuous voice mode is active
    /// and the run is ready to listen again.
    pub fn resume_continuous_listening(&mut self) -> bool {
        if !self.voice_continuous
            || !self.is_running()
            || self.tts_speaking
            || self.pending_confirm.is_some()
        {
            return false;
        }
        if self.speech.is_none() {
            self.capture = Some(VoiceCapture::default());
        }
        self.mic = true;
        self.transition(
            AssistantLifecycleState::Listening,
            Some(String::new()),
            None,
        );
        true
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
        assert!(actor
            .check_disclosure(AssistantBackendKind::GeminiLive1, "")
            .is_err());
    }

    #[test]
    fn disclosure_gate_covers_planner_provider_and_skips_local() {
        let mut actor = AssistantActor::default();
        actor.settings.disclosure_accepted = true;
        actor.settings.disclosed_providers = vec!["deepseek".to_owned()];
        actor.settings.provider_id = "deepseek".to_owned();
        assert!(actor
            .check_disclosure(AssistantBackendKind::Planner, "openai")
            .is_ok());
        actor.settings.provider_id = "gemini".to_owned();
        assert_eq!(
            actor.check_disclosure(AssistantBackendKind::Planner, "deepseek"),
            Err(StartRefusal::ProviderNotDisclosed("google".to_owned()))
        );
        actor.settings.provider_id = "local-gguf".to_owned();
        assert!(actor
            .check_disclosure(AssistantBackendKind::Planner, "gemini")
            .is_ok());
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
        assert!(AssistantActor::settings_from_json(Some("not json")).confirmations);
        assert!(AssistantActor::settings_from_json(None).confirmations);
    }

    #[tokio::test]
    async fn stop_fails_closed_on_a_pending_confirm() {
        let mut actor = AssistantActor::default();
        let (run_id, _cancel) = actor.begin_run(AssistantMode::Act, AssistantBackendKind::Planner);
        let (tx, rx) = oneshot::channel();
        actor
            .install_confirm(
                run_id,
                "c1".to_owned(),
                "tap #1".to_owned(),
                "risky".to_owned(),
                60,
                tx,
            )
            .expect("install");
        assert!(actor.stop("Idle"));
        assert!(!rx.await.expect("answer"));
        assert!(!actor.status.running);
        assert_eq!(actor.status.label, "Idle");
        assert!(actor.active_run.is_none());
    }

    #[tokio::test]
    async fn confirm_answers_must_match_the_active_card_and_run() {
        let mut actor = AssistantActor::default();
        let (run_id, _cancel) = actor.begin_run(AssistantMode::Act, AssistantBackendKind::Planner);
        let (tx, rx) = oneshot::channel();
        actor
            .install_confirm(
                run_id,
                "c1".to_owned(),
                "tap #1".to_owned(),
                "risky".to_owned(),
                60,
                tx,
            )
            .expect("install");
        assert_eq!(actor.answer_confirm("stale", true), None);
        assert!(actor.pending_confirm.is_some());
        assert_eq!(actor.answer_confirm("c1", true), Some(true));
        assert!(rx.await.expect("answer"));
    }

    #[tokio::test]
    async fn late_approval_is_a_denial_even_before_the_next_tick() {
        let mut actor = AssistantActor::default();
        let (run_id, _cancel) = actor.begin_run(AssistantMode::Act, AssistantBackendKind::Planner);
        let (tx, rx) = oneshot::channel();
        actor
            .install_confirm(
                run_id,
                "late".to_owned(),
                "tap #1".to_owned(),
                "risky".to_owned(),
                60,
                tx,
            )
            .expect("install");
        actor.pending_confirm.as_mut().expect("card").deadline = Instant::now();
        assert!(actor.pending_confirm_prompt().is_none());
        assert_eq!(actor.answer_confirm("late", true), Some(false));
        assert!(!rx.await.expect("answer"));
    }

    #[tokio::test]
    async fn a_no_ends_the_task_but_not_the_assistant() {
        let mut actor = AssistantActor::default();
        let (run_id, _cancel) = actor.begin_run(AssistantMode::Act, AssistantBackendKind::Planner);
        let (tx, _rx) = oneshot::channel();
        actor
            .install_confirm(
                run_id,
                "c1".to_owned(),
                "tap #1".to_owned(),
                "risky".to_owned(),
                60,
                tx,
            )
            .expect("install");
        let mut tasks = actor.attach_task_channel().expect("channel");
        actor.enqueue_task("queued behind it".to_owned()).unwrap();
        assert_eq!(actor.answer_confirm("c1", false), Some(false));
        assert_eq!(actor.state, AssistantLifecycleState::Ready);
        assert!(tasks.try_recv().unwrap().1.is_cancelled());
        actor.enqueue_task("something else".to_owned()).unwrap();
        assert!(!tasks.try_recv().unwrap().1.is_cancelled());
    }

    #[tokio::test]
    async fn stopping_the_run_cancels_the_capture_loop() {
        let mut actor = AssistantActor::default();
        let _run = actor.begin_run(AssistantMode::Act, AssistantBackendKind::Planner);
        let capture = CancellationToken::new();
        actor.capture_cancel = Some(capture.clone());
        assert!(actor.stop("Idle"));
        assert!(capture.is_cancelled());
        assert!(actor.capture_cancel.is_none());
    }

    #[test]
    fn mic_state_only_claims_recording_while_capturing() {
        let mut actor = AssistantActor::default();
        assert!(!actor.is_recording());
        actor.start_recording();
        assert!(actor.is_recording());
        let capture = actor.finish_recording().expect("a capture");
        assert!(!actor.is_recording());
        assert!(!capture.voiced);
        assert!(actor.finish_recording().is_none());
    }

    #[test]
    fn captured_audio_endpoints_into_a_finished_recording() {
        let mut actor = AssistantActor::default();
        actor.start_recording();
        let now = Instant::now();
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

    #[test]
    fn recent_transcript_is_bounded_to_fifty_entries() {
        let mut actor = AssistantActor::default();
        for i in 0..60 {
            actor.push_recent("assistant", &format!("line {i}"), true);
        }
        let entries = actor.recent_entries();
        assert_eq!(entries.len(), MAX_RECENT_TRANSCRIPT);
        assert_eq!(entries[0].text, "line 10");
        assert_eq!(entries[49].text, "line 59");
    }
}

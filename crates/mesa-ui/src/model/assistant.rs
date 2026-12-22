//! UI-side assistant (Skydive) state reducer.
//!
//! Mirrors what the daemon owns: status, settings, a bounded transcript and the
//! pending confirmation. Nothing here is secret, and nothing here decides
//! policy - the daemon does.

use mesa_proto::{
    AppSnapshot, AssistantBackendKind, AssistantCaptureSource, AssistantConfirmPrompt,
    AssistantDrawItem, AssistantMode, AssistantSettings, AssistantStatus, AssistantWorkflowInfo,
};

/// Transcript entries kept in memory.
pub const MAX_TRANSCRIPT: usize = 50;

/// One transcript line: `(role, text)`.
pub type TranscriptEntry = (String, String);

/// Assistant state shown by the dock and the settings sheet.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AssistantUiState {
    pub status: AssistantStatus,
    pub settings: AssistantSettings,
    pub transcript: Vec<TranscriptEntry>,
    pub draft_speech: String,
    /// The newest answer is still being written.
    reply_open: bool,
    pub speech_installed: bool,
    pub speech_npu: bool,
    pub speech_busy: bool,
    pub speech_testing: bool,
    pub npu_paused: bool,
    pub speech_report: String,
    pub speech_note: String,
    pub confirm: Option<AssistantConfirmPrompt>,
    /// Active overlay annotations synced from the daemon.
    pub draws: Vec<AssistantDrawItem>,
    /// JPEG (base64) of the display the assistant works on in the background.
    pub preview: String,
    /// The voice switch can stay on while the assistant is thinking.
    pub voice_on: bool,
    pub input_enabled: bool,
    /// Settings are replaced wholesale. Serialize edits until the daemon
    /// echoes the setting or reports that it could not be saved.
    pub saving: bool,
    /// In-memory only. Closing the sheet must not lose an unsent task.
    pub task_draft: String,
    /// User-saved procedural workflows (Schema V21).
    pub workflows: Vec<AssistantWorkflowInfo>,
    /// True when the last run trace can be saved via "Remember workflow".
    pub workflow_saveable: bool,
}

impl AssistantUiState {
    /// Replace everything from an authoritative snapshot.
    pub fn apply_snapshot(&mut self, snapshot: &AppSnapshot) {
        self.apply_status(snapshot.assistant.clone());
        self.apply_settings(snapshot.assistant_settings.clone());
    }

    /// Apply one `AssistantStatus` update.
    pub fn apply_status(&mut self, status: AssistantStatus) {
        if !status.error.is_empty() {
            self.saving = false;
        }
        if !status.running {
            // A stopped run leaves no card behind.
            self.confirm = None;
            self.voice_on = false;
            self.draft_speech.clear();
            self.reply_open = false;
            self.input_enabled = false;
        }
        self.status = status;
    }

    /// Apply one settings update (e.g. an accepted disclosure).
    pub fn apply_settings(&mut self, settings: AssistantSettings) {
        self.settings = settings;
        self.saving = false;
    }

    /// Apply one transcript entry, collapsing adjacent duplicate replays.
    pub fn apply_transcript(&mut self, role: String, text: String, final_turn: bool) {
        if role == "user" {
            if !final_turn {
                self.draft_speech = text;
                return;
            }
            self.draft_speech.clear();
        }
        if text.is_empty() {
            return;
        }
        if role == "assistant" {
            // A live answer grows in place until it is final.
            let grows = std::mem::replace(&mut self.reply_open, !final_turn);
            if let Some(last) = self.transcript.last_mut().filter(|last| last.0 == role) {
                if grows {
                    last.1 = text;
                    return;
                }
            }
        }
        if self
            .transcript
            .last()
            .is_some_and(|(last_role, last_text)| last_role == &role && last_text == &text)
        {
            return;
        }
        self.transcript.push((role, text));
        if self.transcript.len() > MAX_TRANSCRIPT {
            let extra = self.transcript.len() - MAX_TRANSCRIPT;
            self.transcript.drain(0..extra);
        }
    }

    /// Update active overlay annotations (empty list clears all).
    pub fn apply_draw(&mut self, items: Vec<AssistantDrawItem>) {
        if items.is_empty() {
            self.draws.clear();
            return;
        }
        for item in items {
            if item.kind == "clear" {
                self.draws.clear();
            } else if item.kind == "erase" {
                self.draws.retain(|existing| existing.id != item.id);
            } else {
                self.draws.push(item);
            }
        }
    }

    /// Apply one confirmation request (`None` clears it).
    pub fn apply_confirm(&mut self, confirm: Option<AssistantConfirmPrompt>) {
        self.confirm = confirm;
    }

    /// A dock answer, expiry or replacement also retires the sheet prompt.
    pub fn apply_controls(
        &mut self,
        voice_on: bool,
        input_enabled: bool,
        confirm_id: Option<&str>,
    ) {
        self.voice_on = self.status.running && voice_on;
        if !self.voice_on {
            self.draft_speech.clear();
        }
        self.input_enabled = self.status.running && input_enabled && confirm_id.is_none();
        if self.confirm.as_ref().map(|c| c.confirm_id.as_str()) != confirm_id {
            self.confirm = None;
        }
    }

    /// Follow Active Chat needs the same provider fallback as the daemon.
    pub fn missing_vendors(&self, active_provider: &str) -> Vec<String> {
        mesa_proto::required_disclosed_providers(&self.settings, active_provider)
            .into_iter()
            .filter(|vendor| !self.settings.disclosed_providers.contains(vendor))
            .collect()
    }

    pub fn can_start(&self, active_provider: &str) -> bool {
        !self.saving
            && !self.speech_testing
            && self.settings.disclosure_accepted
            && self.missing_vendors(active_provider).is_empty()
    }

    /// Explicit selection stays fixed during a run. The active chat can
    /// change while the planner still uses the provider it started with.
    pub fn on_device(&self, active_provider: &str) -> bool {
        let backend = if self.status.running {
            self.status.backend
        } else {
            self.settings.backend
        };
        let explicit = self.settings.provider_id.as_str();
        let provider = if explicit.is_empty() && !self.status.running {
            active_provider
        } else {
            explicit
        };
        backend == AssistantBackendKind::Planner
            && matches!(provider, mesa_proto::LOCAL_GGUF_PROVIDER_ID | "local-llm")
    }

    /// A short label for the Menu shortcut, without exposing task text.
    pub fn menu_summary(&self) -> String {
        if self.confirm.is_some() {
            "Open to approve or decline".to_owned()
        } else if self.status.running {
            format!("{} · {}", self.status.mode.label(), self.status.label)
        } else if !self.settings.disclosure_accepted {
            "Set up screen and voice assistance".to_owned()
        } else if !self.status.error.is_empty() {
            "Check assistant settings".to_owned()
        } else if self.on_device("") {
            format!("{} · On device", self.settings.mode.label())
        } else {
            format!(
                "{} · {}",
                self.settings.mode.label(),
                self.settings.backend.label()
            )
        }
    }

    /// Cycle the mode Guide -> DryRun -> Act -> Guide.
    pub fn cycle_mode(&mut self) -> AssistantMode {
        self.settings.mode = match self.settings.mode {
            AssistantMode::Guide => AssistantMode::DryRun,
            AssistantMode::DryRun => AssistantMode::Act,
            AssistantMode::Act => AssistantMode::Guide,
        };
        self.settings.mode
    }

    /// Cycle the backend.
    pub fn cycle_backend(&mut self) -> AssistantBackendKind {
        self.settings.backend = match self.settings.backend {
            AssistantBackendKind::Planner => AssistantBackendKind::GeminiLive1,
            AssistantBackendKind::GeminiLive1 => AssistantBackendKind::GeminiLiveDuplex1,
            AssistantBackendKind::GeminiLiveDuplex1 => AssistantBackendKind::OpenAiRealtime,
            AssistantBackendKind::OpenAiRealtime => AssistantBackendKind::Planner,
        };
        self.settings.backend
    }

    /// Toggle the capture source.
    pub fn toggle_capture(&mut self) -> AssistantCaptureSource {
        self.settings.capture_source = match self.settings.capture_source {
            AssistantCaptureSource::Shizuku => AssistantCaptureSource::MediaProjection,
            AssistantCaptureSource::MediaProjection => AssistantCaptureSource::Shizuku,
        };
        self.settings.capture_source
    }

    /// Whether a model ID is eligible for Assistant chat/planning.
    ///
    /// Excludes non-chat endpoints (embeddings, reranking, moderation, speech
    /// synthesis/recognition, image generation) conservatively so valid custom
    /// chat models are never hidden.
    pub fn is_assistant_chat_model(model_id: &str) -> bool {
        let lower = model_id.trim().to_ascii_lowercase();
        if lower.is_empty() {
            return false;
        }
        const EXCLUDED: [&str; 12] = [
            "embedding",
            "embed-",
            "rerank",
            "moderation",
            "whisper",
            "dall-e",
            "imagen",
            "text-to-speech",
            "tts-",
            "-tts",
            "speech-to-text",
            "transcribe",
        ];
        !EXCLUDED.iter().any(|token| lower.contains(token))
    }

    /// Drop a stale error after the user changes Model, Backend or accepts a
    /// disclosure, so "No key for Gemini" cannot outlive the pick that raised
    /// it.
    pub fn clear_error(&mut self) {
        self.status.error.clear();
        if self.status.label.eq_ignore_ascii_case("error") {
            self.status.label.clear();
        }
    }

    /// One-line status for the dock.
    pub fn status_line(&self) -> String {
        if !self.status.error.is_empty() {
            return self.status.error.clone();
        }
        if !self.status.label.is_empty() {
            return self.status.label.clone();
        }
        if self.status.running {
            "Listening".to_owned()
        } else {
            "Idle".to_owned()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn confirm(id: &str) -> AssistantConfirmPrompt {
        AssistantConfirmPrompt {
            confirm_id: id.to_owned(),
            summary: "Tap Send".to_owned(),
            reason: "risky action (send)".to_owned(),
            countdown_s: 60,
        }
    }

    #[test]
    fn dictation_partials_are_replaced_and_not_retained() {
        let mut state = AssistantUiState::default();
        state.apply_transcript("user".into(), "Open".into(), false);
        state.apply_transcript("user".into(), "Open Maps".into(), false);
        assert_eq!(state.draft_speech, "Open Maps");
        assert!(state.transcript.is_empty());
        state.apply_transcript("user".into(), "Open Maps.".into(), true);
        assert!(state.draft_speech.is_empty());
        assert_eq!(state.transcript.len(), 1);
    }

    #[test]
    fn a_live_answer_grows_in_place() {
        let mut state = AssistantUiState::default();
        let mut say =
            |text: &str, last| state.apply_transcript("assistant".into(), text.into(), last);
        say("Opening", false);
        say("Opening maps", false);
        say("Opening maps.", true);
        say("Done.", true);
        let texts: Vec<&str> = state
            .transcript
            .iter()
            .map(|line| line.1.as_str())
            .collect();
        assert_eq!(texts, ["Opening maps.", "Done."]);
    }

    #[test]
    fn transcript_is_capped_at_fifty() {
        let mut state = AssistantUiState::default();
        for index in 0..60 {
            state.apply_transcript("user".to_owned(), format!("line {index}"), true);
        }
        assert_eq!(state.transcript.len(), MAX_TRANSCRIPT);
        assert_eq!(state.transcript.first().expect("first").1, "line 10");
        assert_eq!(state.transcript.last().expect("last").1, "line 59");
    }

    #[test]
    fn empty_transcript_entries_are_ignored() {
        let mut state = AssistantUiState::default();
        state.apply_transcript("user".to_owned(), String::new(), true);
        assert!(state.transcript.is_empty());
    }

    #[test]
    fn a_stopped_status_clears_the_confirm_card() {
        let mut state = AssistantUiState::default();
        state.apply_confirm(Some(confirm("c1")));
        assert!(state.confirm.is_some());
        state.apply_status(AssistantStatus {
            running: false,
            label: "Paused".to_owned(),
            ..AssistantStatus::default()
        });
        assert!(state.confirm.is_none(), "no stale card after a stop");
        assert_eq!(state.status_line(), "Paused");
    }

    #[test]
    fn confirm_can_be_cleared_explicitly() {
        let mut state = AssistantUiState::default();
        state.apply_confirm(Some(confirm("c1")));
        state.apply_confirm(None);
        assert!(state.confirm.is_none());
    }

    #[test]
    fn settings_must_settle_before_starting() {
        let mut state = AssistantUiState::default();
        state.settings.disclosure_accepted = true;
        state.saving = true;
        assert!(!state.can_start("local"));
        state.apply_settings(state.settings.clone());
        assert!(state.can_start("local"));
        state.saving = true;
        state.apply_status(AssistantStatus {
            error: "Could not save".to_owned(),
            ..AssistantStatus::default()
        });
        assert!(!state.saving);
    }

    #[test]
    fn active_chat_consent_follows_provider_changes() {
        let mut state = AssistantUiState::default();
        state.settings.disclosure_accepted = true;
        state.settings.disclosed_providers = vec!["google".to_owned()];
        assert!(state.can_start("gemini"));
        assert!(!state.can_start("deepseek"));
        assert_eq!(state.missing_vendors("deepseek"), ["deepseek"]);
        assert!(state.can_start("local-gguf"));
        state.settings.provider_id = "gemini".to_owned();
        assert!(state.can_start("deepseek"));
    }

    #[test]
    fn controls_follow_dock_answers_and_stop_without_losing_the_draft() {
        let mut state = AssistantUiState::default();
        state.status.running = true;
        state.task_draft = "next task".to_owned();
        state.apply_confirm(Some(confirm("c1")));
        state.apply_controls(false, false, Some("c1"));
        assert!(state.confirm.is_some());
        assert!(!state.input_enabled);
        state.apply_controls(true, true, None);
        assert!(state.confirm.is_none());
        assert!(state.voice_on && state.input_enabled);
        state.apply_snapshot(&AppSnapshot::default());
        assert!(!state.voice_on && !state.input_enabled);
        assert_eq!(state.task_draft, "next task");
    }

    #[test]
    fn disclosure_gate_requires_the_active_vendor() {
        let mut state = AssistantUiState::default();
        assert!(!state.can_start(""), "nothing accepted yet");
        state.settings.disclosure_accepted = true;
        state.settings.backend = AssistantBackendKind::OpenAiRealtime;
        assert!(!state.can_start(""), "openai was never disclosed");
        state.settings.disclosed_providers = vec!["openai".to_owned()];
        assert!(state.can_start(""));
        state.settings.backend = AssistantBackendKind::GeminiLiveDuplex1;
        assert!(!state.can_start(""), "google is still undisclosed");
    }

    #[test]
    fn changing_the_pick_clears_a_stale_error() {
        let mut state = AssistantUiState::default();
        state.apply_status(AssistantStatus {
            running: false,
            label: "Listening".to_owned(),
            error: "No key for Gemini".to_owned(),
            ..AssistantStatus::default()
        });
        assert_eq!(state.status_line(), "No key for Gemini");
        state.clear_error();
        assert_eq!(state.status_line(), "Listening");
    }

    #[test]
    fn toggles_cycle_in_a_fixed_order() {
        let mut state = AssistantUiState::default();
        assert_eq!(state.cycle_mode(), AssistantMode::DryRun);
        assert_eq!(state.cycle_mode(), AssistantMode::Act);
        assert_eq!(state.cycle_mode(), AssistantMode::Guide);
        assert_eq!(state.cycle_backend(), AssistantBackendKind::GeminiLive1);
        assert_eq!(
            state.toggle_capture(),
            AssistantCaptureSource::MediaProjection
        );
        assert_eq!(state.toggle_capture(), AssistantCaptureSource::Shizuku);
    }

    #[test]
    fn snapshot_replaces_status_and_settings() {
        let mut state = AssistantUiState::default();
        state.apply_transcript("user".to_owned(), "kept".to_owned(), true);
        let snapshot = AppSnapshot {
            assistant: AssistantStatus {
                running: true,
                label: "Watching".to_owned(),
                mode: AssistantMode::Act,
                ..AssistantStatus::default()
            },
            assistant_settings: AssistantSettings {
                mode: AssistantMode::Act,
                disclosure_accepted: true,
                ..AssistantSettings::default()
            },
            ..AppSnapshot::default()
        };
        state.apply_snapshot(&snapshot);
        assert_eq!(state.status.label, "Watching");
        assert!(state.settings.disclosure_accepted);
        assert_eq!(
            state.transcript.len(),
            1,
            "the live transcript survives a snapshot"
        );
    }

    #[test]
    fn status_line_prefers_error_then_label() {
        let mut state = AssistantUiState::default();
        assert_eq!(state.status_line(), "Idle");
        state.apply_status(AssistantStatus {
            running: true,
            ..AssistantStatus::default()
        });
        assert_eq!(state.status_line(), "Listening");
        state.apply_status(AssistantStatus {
            running: true,
            label: "Thinking".to_owned(),
            ..AssistantStatus::default()
        });
        assert_eq!(state.status_line(), "Thinking");
        state.apply_status(AssistantStatus {
            running: false,
            label: "Thinking".to_owned(),
            error: "Disclosure required".to_owned(),
            ..AssistantStatus::default()
        });
        assert_eq!(state.status_line(), "Disclosure required");
    }
}

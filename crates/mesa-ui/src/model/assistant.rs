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
    pub confirm: Option<AssistantConfirmPrompt>,
    /// Active overlay annotations synced from the daemon.
    pub draws: Vec<AssistantDrawItem>,
    /// Whether the disclosure sheet is open.
    pub disclosure_open: bool,
    /// User-saved procedural workflows (Schema V21).
    pub workflows: Vec<AssistantWorkflowInfo>,
    /// True when the last run trace can be saved via "Remember workflow".
    pub workflow_saveable: bool,
}

impl AssistantUiState {
    /// Replace everything from an authoritative snapshot.
    pub fn apply_snapshot(&mut self, snapshot: &AppSnapshot) {
        self.status = snapshot.assistant.clone();
        self.settings = snapshot.assistant_settings.clone();
    }

    /// Apply one `AssistantStatus` update.
    pub fn apply_status(&mut self, status: AssistantStatus) {
        if !status.running {
            // A stopped run leaves no card behind.
            self.confirm = None;
        }
        self.status = status;
    }

    /// Apply one settings update (e.g. an accepted disclosure).
    pub fn apply_settings(&mut self, settings: AssistantSettings) {
        self.settings = settings;
    }

    /// Apply one transcript entry, collapsing adjacent duplicate replays.
    pub fn apply_transcript(&mut self, role: String, text: String, final_turn: bool) {
        if text.is_empty() {
            return;
        }
        let _ = final_turn;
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

    /// Whether the assistant may start: disclosure accepted for this backend.
    pub fn can_start(&self) -> bool {
        if !self.settings.disclosure_accepted {
            return false;
        }
        // Same helper as the daemon, so the two never disagree about a provider
        // id (local GGUF needs no cloud consent at all).
        mesa_proto::required_disclosed_providers(&self.settings, "")
            .iter()
            .all(|vendor| self.settings.disclosed_providers.contains(vendor))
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
    fn disclosure_gate_requires_the_active_vendor() {
        let mut state = AssistantUiState::default();
        assert!(!state.can_start(), "nothing accepted yet");
        state.settings.disclosure_accepted = true;
        state.settings.backend = AssistantBackendKind::OpenAiRealtime;
        assert!(!state.can_start(), "openai was never disclosed");
        state.settings.disclosed_providers = vec!["openai".to_owned()];
        assert!(state.can_start());
        state.settings.backend = AssistantBackendKind::GeminiLiveDuplex1;
        assert!(!state.can_start(), "google is still undisclosed");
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

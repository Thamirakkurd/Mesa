//! Draft, attachments, queue, run mode and voice state.

use super::*;

impl AppModel {
    /// Drop submitted attachment chips locally the moment a turn is sent.
    pub fn clear_submitted_attachments(&mut self, ids: &[String]) {
        for row in self.attachments.iter().filter(|row| ids.contains(&row.id)) {
            if !row.thumbnail.is_empty() {
                self.sent_thumbs
                    .insert(row.name.clone(), row.thumbnail.clone());
            }
        }
        self.attachments.retain(|row| !ids.contains(&row.id));
    }

    /// Host answer for the long-press pop-up; a refusal falls back to the
    /// system picker so the gesture still gets the user a photo.
    pub fn apply_recent_media(&mut self, items: Vec<mesa_proto::RecentMediaItem>, denied: bool) {
        if denied {
            self.recent_media = None;
            crate::bridge::send_body(mesa_proto::ClientBody::PickMedia);
            return;
        }
        if self.recent_media.is_some() {
            self.recent_media = Some(items);
        }
    }

    /// Clear the composer draft. Called only by the explicit
    /// submit/queue/steer handlers after the daemon body is sent — never
    /// from `apply_finished` or `apply_snapshot`, so text typed mid-stream
    /// survives the turn completing and any snapshot replay.
    pub fn clear_draft(&mut self) {
        self.draft = String::new();
    }

    /// Apply one voice-to-prompt relay frame. Partials only feed the
    /// ghost line; a final appends to the draft (existing text kept)
    /// via the shared pure `append_transcript`.
    pub fn apply_voice_transcript(&mut self, partial: bool, text: String, error: String) {
        if !error.is_empty() {
            self.voice_listening = false;
            self.voice_partial.clear();
            self.notice = Some(Notice {
                scope: "voice".to_owned(),
                ok: false,
                text: error,
            });
            return;
        }
        if partial {
            self.voice_partial = text;
            return;
        }
        self.voice_listening = false;
        self.voice_partial.clear();
        if !text.trim().is_empty() {
            self.draft = mesa_proto::append_transcript(&self.draft, &text);
        }
    }

    /// Whether the selected voice engine is local Whisper.
    pub fn voice_engine_is_whisper(&self) -> bool {
        mesa_proto::normalize_voice_engine(&self.voice_engine) == mesa_proto::VOICE_ENGINE_WHISPER
    }

    /// Adopt and persist a voice engine selection (`speech` | `whisper`).
    pub fn set_voice_engine(&mut self, engine: &str) {
        let normalized = mesa_proto::normalize_voice_engine(engine);
        self.voice_engine = normalized.clone();
        bridge::send_body(ClientBody::SetVoiceEngine { engine: normalized });
    }

    pub fn apply_queue(&mut self, session_id: &str, items: Vec<QueuedItemSummary>) {
        if self.active_session_id.as_deref() == Some(session_id) {
            self.queue = items;
        }
    }

    /// Replace the staged attachment chip strip.
    pub fn apply_attachments(&mut self, items: Vec<AttachmentSummary>) {
        self.attachments = items;
    }

    /// Current composer mode derived from the persisted Orchestrator switch
    /// and the local Table flag (they are kept mutually exclusive).
    pub fn composer_mode(&self) -> ComposerMode {
        if self.table_mode {
            ComposerMode::Table
        } else if self.sectioned_settings.enabled {
            ComposerMode::Orchestrator
        } else {
            ComposerMode::Single
        }
    }

    /// Set the run mode directly (the shared segmented menu); equivalent to
    /// cycling to `mode`, keeping Orchestrator/Table mutually exclusive and
    /// persisting the Orchestrator switch whenever it flips.
    pub fn set_composer_mode(&mut self, mode: ComposerMode) {
        match mode {
            ComposerMode::Single => {
                self.table_mode = false;
                if self.sectioned_settings.enabled {
                    self.sectioned_settings.enabled = false;
                    self.send_sectioned_settings();
                }
            }
            ComposerMode::Orchestrator => {
                self.sectioned_settings.enabled = true;
                self.table_mode = false;
                self.send_sectioned_settings();
            }
            ComposerMode::Table => {
                self.sectioned_settings.enabled = false;
                self.table_mode = true;
                self.send_sectioned_settings();
            }
        }
    }

    /// Cycle Single → Orchestrator → Table → Single, persisting the
    /// Orchestrator switch whenever it flips so the sheet and pill agree.
    pub fn cycle_composer_mode(&mut self) {
        self.set_composer_mode(self.composer_mode().next());
    }
}

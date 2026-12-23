//! "Only my voice": teaching Mesa the voice of its owner, and listening to nobody else.

use crate::assistant::packs;
use crate::assistant::speech::speaker::{Lessons, Listen, Sample, Voice, LESSONS, LISTENING};
use crate::assistant::AssistantWorkerEvent;
use mesa_proto::{AssistantSettings, DaemonBody};

use super::dictation::Purpose;

const GETTING_READY: &str = "Getting ready… Please wait a moment.";
const LEARN_AGAIN: &str = "Mesa now tells voices apart much better, and has to learn yours once more. Until then, it listens to everyone.";

impl super::Session {
    /// Begin to teach Mesa a voice, or stop doing so.
    pub(super) async fn teach_voice(&mut self, cancel: bool) {
        if cancel {
            self.end_lessons().await;
            return;
        }
        let data = self.shared.data_dir().to_path_buf();
        if self.assistant.lessons.is_some()
            || self.assistant.speech_busy
            || self.assistant.speech_test.is_some()
            || self.assistant.pending_confirm.is_some()
            || !packs::installed(&data, false)
        {
            return;
        }
        if packs::speaker_installed(&data) {
            self.assistant.lessons = Some(Lessons::default());
            self.begin_lessons().await;
            return;
        }
        // The engine only looks for this file when it starts.
        if self.assistant.voice_continuous {
            self.stop_planner_voice().await;
        }
        self.assistant.speech_pool.clear();
        self.assistant.lessons = Some(Lessons::default());
        self.assistant.speech_busy = true;
        self.assistant.speech_note = "Connecting…".into();
        self.emit_speech_pack().await;
        self.emit_owner_voice().await;
        let tx = self.assistant_worker_tx.clone();
        tokio::spawn(async move {
            let result = packs::install_speaker(data, tx.clone()).await;
            let note = result.err().unwrap_or_default();
            let done = AssistantWorkerEvent::Pack { busy: false, note };
            let _ = tx.send(done).await;
        });
    }

    /// Everything is there. Open the microphone for the first sentence.
    pub(super) async fn begin_lessons(&mut self) {
        let opened_mic = !self.assistant.voice_continuous;
        if !packs::speaker_installed(self.shared.data_dir()) {
            self.assistant.lessons = None;
            // The download failed. The reason belongs next to the button that began it.
            let reason = self.assistant.speech_note.clone();
            self.emit_voice_note(reason).await;
            return;
        }
        let Some(lessons) = self.assistant.lessons.as_mut() else {
            return;
        };
        lessons.opened_mic = opened_mic;
        // What is said before the engine is there would be lost.
        let note = if opened_mic { GETTING_READY } else { LISTENING };
        note.clone_into(&mut lessons.note);
        self.set_ears();
        if opened_mic {
            self.open_dictation(Purpose::Lesson).await;
        }
        // Without a microphone, the reason already stands there.
        if self.assistant.lessons.is_some() {
            self.emit_owner_voice().await;
        }
    }

    /// The microphone does not work. The reason belongs next to the button.
    pub(super) async fn lesson_failed(&mut self, reason: &str) {
        self.assistant.lessons = None;
        self.set_ears();
        self.emit_voice_note(reason.to_owned()).await;
    }

    /// The speech engine hears from now on.
    pub(super) async fn ready_for_lesson(&mut self) {
        let waiting = |lessons: &&mut Lessons| lessons.note == GETTING_READY;
        if let Some(lessons) = self.assistant.lessons.as_mut().filter(waiting) {
            LISTENING.clone_into(&mut lessons.note);
            self.emit_owner_voice().await;
        }
    }

    /// A sentence was read aloud.
    pub(super) async fn hear_lesson(&mut self, text: &str, sample: Option<Sample>) {
        let data = self.shared.data_dir().to_path_buf();
        let Some(lessons) = self.assistant.lessons.as_mut() else {
            return;
        };
        if !lessons.hear(&data, text, sample) {
            self.emit_owner_voice().await;
            return;
        }
        let settings = AssistantSettings {
            only_my_voice: true,
            ..self.assistant.settings.clone()
        };
        self.set_assistant_settings(settings).await;
        self.end_lessons().await;
    }

    /// Leave the assistant as it was before the lessons.
    async fn end_lessons(&mut self) {
        let Some(lessons) = self.assistant.lessons.take() else {
            return;
        };
        self.set_ears();
        if lessons.opened_mic {
            self.close_dictation();
        }
        self.emit_owner_voice().await;
    }

    /// The microphone was closed, so nothing more can be learned.
    pub(super) async fn drop_lessons(&mut self) {
        if let Some(lessons) = self.assistant.lessons.take() {
            self.set_ears();
            if lessons.opened_mic {
                self.close_dictation();
            }
            self.emit_owner_voice().await;
        }
    }

    /// Tell the microphone whom to listen to.
    pub(super) fn set_ears(&self) {
        let data = self.shared.data_dir();
        let owner = || Voice::load(data).filter(|_| packs::speaker_installed(data));
        let listen = if self.assistant.lessons.is_some() {
            Listen::Lesson
        } else if self.assistant.settings.only_my_voice {
            // Without a voice to compare with, it would listen to nobody at all.
            owner().map_or(Listen::Everyone, Listen::Only)
        } else {
            Listen::Everyone
        };
        self.assistant.speech_pool.ears.set(listen);
    }

    pub(super) async fn emit_owner_voice(&self) {
        let note = match self.assistant.lessons.as_ref() {
            Some(_) if self.assistant.speech_busy => self.assistant.speech_note.clone(),
            Some(lessons) => lessons.note.clone(),
            None if packs::knew_the_owner(self.shared.data_dir()) => LEARN_AGAIN.to_owned(),
            None => String::new(),
        };
        self.emit_voice_note(note).await;
    }

    /// `note` is about the lessons, or about the download they wait for.
    async fn emit_voice_note(&self, note: String) {
        let data = self.shared.data_dir();
        let lessons = self.assistant.lessons.as_ref();
        let lessons = lessons.filter(|_| !self.assistant.speech_busy);
        self.emit(DaemonBody::AssistantVoice {
            known: packs::speaker_installed(data) && Voice::load(data).is_some(),
            lesson: lessons.map_or(0, |lessons| lessons.number() as u8),
            lessons: LESSONS.len() as u8,
            sentence: lessons.map_or("", Lessons::sentence).to_owned(),
            note,
        })
        .await;
    }
}

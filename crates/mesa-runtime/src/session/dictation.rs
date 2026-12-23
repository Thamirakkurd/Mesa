//! The microphone outside of the assistant, with the speech model on this phone: speaking
//! into the chat box, and teaching Mesa a voice.

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use tokio_util::sync::CancellationToken;

use super::{AuxEvent, Session};
use crate::assistant::packs;
use crate::assistant::speech::Microphone;
use crate::assistant::voice::is_filler;
use crate::assistant::AssistantWorkerEvent as Event;

/// Nobody says anything for so long: the microphone closes.
const NOTHING_SAID: Duration = Duration::from_secs(10);
/// A pause for breath between two sentences is shorter.
const FINISHED: Duration = Duration::from_secs(3);
/// After the user has stopped it, the last words come within this time.
const LAST_WORDS: Duration = Duration::from_millis(2500);
/// 20 ms without a sound, and how many of them end every sentence.
const SILENT_FRAME: usize = 640;
const SILENT_FRAMES: usize = 75;
/// Far from the numbers of the assistant's runs.
const FIRST_ID: u64 = 1 << 62;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Purpose {
    /// The words go into the chat box.
    Chat,
    /// The owner is reading a sentence aloud.
    Lesson,
}

/// One time that the microphone is open.
pub(super) struct Dictation {
    id: u64,
    purpose: Purpose,
    cancel: CancellationToken,
    /// Once Android has really opened the microphone.
    mic: Option<Microphone>,
    /// The sentences that are finished.
    said: String,
    /// The user has stopped it, and the last words are on their way.
    closing: bool,
    /// Counts what happens. A timer that was set before is void.
    news: u64,
}

/// Two pieces of what was said, with a space between them.
fn joined(said: &str, more: &str) -> String {
    let more = more.trim();
    match (said.is_empty(), more.is_empty()) {
        (true, _) => more.to_owned(),
        (_, true) => said.to_owned(),
        _ => format!("{said} {more}"),
    }
}

impl Session {
    pub(super) fn is_dictation(&self, id: u64) -> bool {
        self.voice.dictation.as_ref().is_some_and(|d| d.id == id)
    }

    /// Open the microphone. What goes wrong is told to whoever asked for it.
    pub(super) async fn open_dictation(&mut self, purpose: Purpose) {
        static NEXT: AtomicU64 = AtomicU64::new(FIRST_ID);
        self.drop_dictation();
        let problem = if self.assistant.voice_continuous || self.assistant.mic {
            "The assistant is listening. Mute it first."
        } else if self.assistant.speech_busy {
            "The speech model is still being installed."
        } else if self.assistant.speech_test.is_some() {
            "The speech test is still running."
        } else {
            ""
        };
        if !problem.is_empty() {
            self.dictation_failed(purpose, problem).await;
            return;
        }
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        self.voice.dictation = Some(Dictation {
            id,
            purpose,
            cancel: CancellationToken::new(),
            mic: None,
            said: String::new(),
            closing: false,
            news: 0,
        });
        self.shared.set_dictation_id(id);
        self.set_ears();
        // Asks for the permission, if it is missing. The answer is "prepared".
        self.ask_host("assistant_audio_prepare", "");
    }

    fn ask_host(&self, what: &str, with: &str) {
        let _ = self.shared.transport.host_request(what, with);
    }

    /// What Android says about the microphone that was opened here.
    pub(super) async fn on_dictation_audio(&mut self, state: &str, message: &str) {
        let Some(dictation) = self.voice.dictation.as_mut() else {
            return;
        };
        match state {
            "prepared" => self.ask_host("assistant_audio", "start_asr"),
            "started" if dictation.mic.is_none() => {
                dictation.mic = Some(Microphone::open(
                    self.shared.data_dir().to_path_buf(),
                    self.shared.transport.clone(),
                    self.assistant.speech_pool.clone(),
                    dictation.id,
                    self.assistant_worker_tx.clone(),
                    &dictation.cancel,
                    !self.assistant.npu_paused,
                ));
                self.wait_for_dictation(NOTHING_SAID);
            }
            "permission_denied" | "promotion_failed" | "init_failed" | "read_failed" => {
                let purpose = dictation.purpose;
                self.close_dictation();
                let reason = match message.trim() {
                    "" => "The microphone could not be opened.",
                    reason => reason,
                };
                self.dictation_failed(purpose, reason).await;
            }
            _ => {}
        }
    }

    async fn dictation_failed(&mut self, purpose: Purpose, reason: &str) {
        self.voice.listening = false;
        match purpose {
            Purpose::Chat => self.emit_voice(false, "", reason).await,
            Purpose::Lesson => self.lesson_failed(reason).await,
        }
    }

    pub(super) fn hear_dictation(&mut self, pcm: Vec<u8>) {
        let dictation = self.voice.dictation.as_ref();
        if let Some(mic) = dictation
            .filter(|d| !d.closing)
            .and_then(|d| d.mic.as_ref())
        {
            // A full queue loses 20 ms. The next words matter more than a message about it.
            let _ = mic.feed(pcm, false);
        }
    }

    pub(super) async fn on_dictation_event(&mut self, event: Event) {
        match event {
            Event::SpeechText { text, done, .. } => self.on_dictated(&text, done).await,
            Event::Lesson { text, sample, .. } => self.hear_lesson(&text, sample).await,
            Event::VoiceFailed { reason, .. } => {
                let purpose = self.voice.dictation.as_ref().map(|d| d.purpose);
                self.close_dictation();
                if let Some(purpose) = purpose {
                    self.dictation_failed(purpose, &reason).await;
                }
            }
            _ => {}
        }
    }

    async fn on_dictated(&mut self, text: &str, done: bool) {
        let Some(dictation) = self.voice.dictation.as_mut() else {
            return;
        };
        if dictation.purpose != Purpose::Chat {
            return;
        }
        let text = if is_filler(text) { "" } else { text };
        if !done {
            let so_far = joined(&dictation.said, text);
            self.wait_for_dictation(NOTHING_SAID);
            if self.voice.listening {
                self.emit_voice(true, &so_far, "").await;
            }
            return;
        }
        dictation.said = joined(&dictation.said, text);
        if dictation.closing {
            self.finish_dictation().await;
        } else if !dictation.said.is_empty() {
            let so_far = dictation.said.clone();
            self.wait_for_dictation(FINISHED);
            self.emit_voice(true, &so_far, "").await;
        }
    }

    /// The user has tapped the button again. The last words are still in the engine.
    pub(super) async fn stop_dictation(&mut self) {
        let Some(dictation) = self.voice.dictation.as_mut() else {
            return;
        };
        self.voice.listening = false;
        let Some(mic) = dictation.mic.as_ref() else {
            self.close_dictation();
            self.emit_voice(false, "", "").await;
            return;
        };
        for _ in 0..SILENT_FRAMES {
            let _ = mic.feed(vec![0; SILENT_FRAME], false);
        }
        dictation.closing = true;
        self.ask_host("assistant_audio", "stop");
        self.wait_for_dictation(LAST_WORDS);
    }

    /// Unless something happens before, it is over after `time`.
    fn wait_for_dictation(&mut self, time: Duration) {
        let Some(dictation) = self.voice.dictation.as_mut() else {
            return;
        };
        dictation.news += 1;
        let (id, news) = (dictation.id, dictation.news);
        let (tx, cancel) = (self.aux_tx.clone(), dictation.cancel.clone());
        tokio::spawn(async move {
            tokio::select! {
                () = cancel.cancelled() => {}
                () = tokio::time::sleep(time) => {
                    let _ = tx.send(AuxEvent::DictationQuiet { id, news });
                }
            }
        });
    }

    pub(super) async fn on_dictation_quiet(&mut self, id: u64, news: u64) {
        let dictation = self.voice.dictation.as_ref();
        let Some(dictation) = dictation.filter(|d| d.id == id && d.news == news) else {
            return;
        };
        // A lesson waits until it is read or cancelled.
        if dictation.purpose == Purpose::Chat {
            self.finish_dictation().await;
        }
    }

    async fn finish_dictation(&mut self) {
        let Some(dictation) = self.voice.dictation.as_ref() else {
            return;
        };
        let (said, stopped) = (dictation.said.clone(), dictation.closing);
        self.close_dictation();
        self.voice.listening = false;
        let nothing = said.is_empty() && !stopped;
        let error = if nothing { "No speech heard" } else { "" };
        self.emit_voice(false, &said, error).await;
    }

    /// Close the microphone. The engine stays warm for a while.
    pub(super) fn close_dictation(&mut self) {
        if self.drop_dictation() {
            self.ask_host("assistant_audio", "stop");
        }
    }

    fn drop_dictation(&mut self) -> bool {
        self.shared.set_dictation_id(0);
        self.voice.dictation.take().is_some()
    }

    /// The user has left Mesa: nobody is dictating any more.
    pub(super) async fn leave_dictation(&mut self) {
        match self.voice.dictation.as_ref().map(|d| d.purpose) {
            Some(Purpose::Chat) => self.finish_dictation().await,
            Some(Purpose::Lesson) => self.drop_lessons().await,
            None => {}
        }
    }

    /// Whether the chat box hears with the speech model on this phone.
    pub(super) fn hears_on_phone(&self) -> bool {
        self.voice.engine != mesa_proto::VOICE_ENGINE_SPEECH
            && !self.whisper_active()
            && packs::installed(self.shared.data_dir(), false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sentences_are_joined_with_one_space() {
        assert_eq!(joined("", " hello "), "hello");
        assert_eq!(joined("hello", "there"), "hello there");
        assert_eq!(joined("hello", "  "), "hello");
        assert_eq!(joined("", ""), "");
    }
}

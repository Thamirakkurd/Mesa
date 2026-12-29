//! The microphone outside of the assistant, with the speech model on this phone: speaking
//! into the chat box, and teaching Mesa a voice.

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use tokio_util::sync::CancellationToken;

use super::{AuxEvent, Session};
use crate::assistant::packs;
use crate::assistant::speech::{Guard, LiveMic, Microphone};
use crate::assistant::voice::is_filler;
use crate::assistant::AssistantWorkerEvent as Event;

/// Nobody says anything for so long: the microphone closes.
const NOTHING_SAID: Duration = Duration::from_secs(10);
/// A pause for breath between two sentences is shorter.
const FINISHED: Duration = Duration::from_secs(3);
/// After the user has stopped it, the last words come within this time.
pub(super) const LAST_WORDS: Duration = Duration::from_millis(2500);
/// The same while the engine still starts. It has not heard anything yet.
const FIRST_WORDS: Duration = Duration::from_secs(10);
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
    mic: Option<LiveMic>,
    /// The engine is there, and not only the microphone.
    hears: bool,
    /// The sentences that are finished.
    said: String,
    /// The beginning of the next one.
    saying: String,
    /// The user has stopped it, and the last words are on their way.
    closing: bool,
    /// Counts what happens. A timer that was set before is void.
    news: u64,
}

impl Dictation {
    /// All that was said, also a sentence without its end.
    fn words(&self) -> String {
        joined(&self.said, &self.saying)
    }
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
            hears: false,
            said: String::new(),
            saying: String::new(),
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
        let Some((id, purpose, cancel, has_mic)) = self
            .voice
            .dictation
            .as_ref()
            .map(|d| (d.id, d.purpose, d.cancel.clone(), d.mic.is_some()))
        else {
            return;
        };
        match state {
            "prepared" => self.ask_host("assistant_audio", "start_asr"),
            "started" if !has_mic => {
                let use_tinyasr = purpose == Purpose::Chat && self.tinyasr_active();
                let mic = if use_tinyasr {
                    LiveMic::TinyAsr(crate::tinyasr::TinyAsrMic::open(
                        self.shared.data_dir().to_path_buf(),
                        self.shared.tinyasr(),
                        self.voice.tinyasr_model.clone(),
                        self.voice.tinyasr_lang.clone(),
                        id,
                        self.assistant_worker_tx.clone(),
                        &cancel,
                    ))
                } else {
                    LiveMic::Nemotron(Microphone::open(
                        self.shared.data_dir().to_path_buf(),
                        self.shared.transport.clone(),
                        self.assistant.speech_pool.clone(),
                        id,
                        self.assistant_worker_tx.clone(),
                        &cancel,
                        !self.assistant.npu_paused,
                    ))
                };
                if let Some(d) = self.voice.dictation.as_mut() {
                    d.mic = Some(mic);
                }
                self.wait_for_dictation(NOTHING_SAID);
            }
            "permission_denied" | "promotion_failed" | "init_failed" | "read_failed" => {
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
            let _ = mic.feed(pcm, Guard::None);
        }
    }

    pub(super) async fn on_dictation_event(&mut self, event: Event) {
        match event {
            Event::SpeechText { text, done, .. } => self.on_dictated(&text, done).await,
            Event::SpeechOver { .. } => self.finish_dictation().await,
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
        if done {
            dictation.said = joined(&dictation.said, text);
            dictation.saying.clear();
        } else {
            text.clone_into(&mut dictation.saying);
        }
        let so_far = dictation.words();
        let wait = match (dictation.closing, done) {
            (true, _) => LAST_WORDS,
            (false, true) if so_far.is_empty() => return,
            (false, true) => FINISHED,
            (false, false) => NOTHING_SAID,
        };
        self.wait_for_dictation(wait);
        self.emit_voice(true, &so_far, "").await;
    }

    /// The engine has started. What was said until now is still on its way through it.
    pub(super) fn dictation_hears(&mut self) {
        let Some(dictation) = self.voice.dictation.as_mut() else {
            return;
        };
        dictation.hears = true;
        if dictation.closing {
            self.wait_for_dictation(LAST_WORDS);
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
        if dictation.closing {
            return;
        }
        mic.finish();
        dictation.closing = true;
        let wait = if dictation.hears {
            LAST_WORDS
        } else {
            FIRST_WORDS
        };
        self.ask_host("assistant_audio", "stop");
        self.wait_for_dictation(wait);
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
        let (said, stopped) = (dictation.words(), dictation.closing);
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
        self.voice.engine == mesa_proto::VOICE_ENGINE_PHONE
            && packs::installed(self.shared.data_dir(), false)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use mesa_proto::DaemonBody;
    use tokio::sync::mpsc;

    use super::*;
    use crate::transport::RecordingTransport;

    #[test]
    fn sentences_are_joined_with_one_space() {
        assert_eq!(joined("", " hello "), "hello");
        assert_eq!(joined("hello", "there"), "hello there");
        assert_eq!(joined("hello", "  "), "hello");
        assert_eq!(joined("", ""), "");
    }

    struct Rig {
        session: Session,
        transport: Arc<RecordingTransport>,
        frames: mpsc::Receiver<Vec<u8>>,
        _data: tempfile::TempDir,
    }

    impl Rig {
        fn new() -> Self {
            let data = tempfile::tempdir().expect("a folder");
            let transport = Arc::new(RecordingTransport::new());
            let folder = data.path().to_path_buf();
            let shared = Arc::new(crate::shared::Shared::new(transport.clone(), folder));
            let (writer, _) = std::sync::mpsc::channel();
            let (outbound, frames) = mpsc::channel(256);
            Self {
                session: Session::new(shared, writer, outbound),
                transport,
                frames,
                _data: data,
            }
        }

        /// The microphone button, and Android's answer to it.
        async fn tap(&mut self) {
            self.session.voice.listening = true;
            self.session.open_dictation(Purpose::Chat).await;
            self.session.on_dictation_audio("prepared", "").await;
        }

        async fn quiet(&mut self) {
            let dictation = self.session.voice.dictation.as_ref().expect("open");
            let (id, news) = (dictation.id, dictation.news);
            self.session.on_dictation_quiet(id, news).await;
        }

        /// What the chat box was told: whether more follows, the words and the problem.
        fn heard(&mut self) -> Vec<(bool, String, String)> {
            let mut heard = Vec::new();
            while let Ok(frame) = self.frames.try_recv() {
                let body = mesa_proto::decode_daemon_frame(&frame)
                    .expect("a frame")
                    .body;
                if let DaemonBody::VoiceTranscript {
                    partial,
                    text,
                    error,
                } = body
                {
                    heard.push((partial, text, error));
                }
            }
            heard
        }
    }

    fn told(partial: bool, text: &str, error: &str) -> (bool, String, String) {
        (partial, text.to_owned(), error.to_owned())
    }

    #[tokio::test]
    async fn sentences_add_up_until_nobody_speaks() {
        let mut rig = Rig::new();
        rig.tap().await;
        let asked = rig.transport.host_requests();
        assert!(asked.contains(&("assistant_audio".to_owned(), "start_asr".to_owned())));
        rig.session.on_dictated("Open the", false).await;
        rig.session.on_dictated("Open the door.", true).await;
        // A timer from before these words changes nothing.
        let id = rig.session.voice.dictation.as_ref().expect("open").id;
        rig.session.on_dictation_quiet(id, 0).await;
        rig.session.on_dictated("Please", false).await;
        rig.session.on_dictated("Please.", true).await;
        rig.quiet().await;
        let last = "Open the door. Please.";
        let expected = [
            told(true, "Open the", ""),
            told(true, "Open the door.", ""),
            told(true, "Open the door. Please", ""),
            told(true, last, ""),
            told(false, last, ""),
        ];
        assert_eq!(rig.heard(), expected);
        assert!(rig.session.voice.dictation.is_none() && !rig.session.voice.listening);
        let asked = rig.transport.host_requests();
        assert_eq!(asked.last().map(|(_, with)| with.as_str()), Some("stop"));
    }

    #[tokio::test]
    async fn stopping_in_the_middle_of_a_sentence_keeps_all_of_it() {
        let mut rig = Rig::new();
        rig.tap().await;
        rig.session.on_dictated("Open the door.", true).await;
        rig.session.on_dictated("Then save", false).await;
        rig.session.voice.listening = false;
        rig.session.voice.dictation.as_mut().expect("open").closing = true;
        // The end of the last sentence came, and the engine has nothing more.
        rig.session.on_dictated("Then save it.", true).await;
        assert!(rig.session.voice.dictation.is_some());
        rig.session.finish_dictation().await;
        let last = told(false, "Open the door. Then save it.", "");
        assert_eq!(rig.heard().last(), Some(&last));

        // It never came.
        rig.tap().await;
        rig.session.on_dictated("Save the game and", false).await;
        rig.session.voice.dictation.as_mut().expect("open").closing = true;
        rig.quiet().await;
        assert_eq!(
            rig.heard().last(),
            Some(&told(false, "Save the game and", ""))
        );
    }

    #[tokio::test]
    async fn androids_recognizer_loses_no_words_either() {
        let mut rig = Rig::new();
        let say = |kind: &str, text: &str| (kind.to_owned(), text.to_owned());
        for (kind, text) in [say("error", "No speech recognized"), say("cancelled", "")] {
            rig.session.voice.listening = true;
            rig.session
                .on_speech_event("partial".to_owned(), "save it".to_owned())
                .await;
            rig.session.on_speech_event(kind, text).await;
            assert_eq!(rig.heard().last(), Some(&told(false, "save it", "")));
        }
        // It says nothing at all after the button.
        rig.session.voice.listening = true;
        rig.session
            .on_speech_event("partial".to_owned(), "and close".to_owned())
            .await;
        rig.session
            .on_voice_command(mesa_proto::ClientBody::StopVoice)
            .await;
        rig.session.on_voice_late(rig.session.voice.stops).await;
        assert_eq!(rig.heard().last(), Some(&told(false, "and close", "")));
        // Words that come later were not asked for.
        rig.session
            .on_speech_event("final".to_owned(), "and close it".to_owned())
            .await;
        assert!(rig.heard().is_empty());
    }

    #[tokio::test]
    async fn silence_and_a_missing_permission_are_told() {
        let mut rig = Rig::new();
        rig.tap().await;
        rig.quiet().await;
        rig.tap().await;
        let denied = "Microphone permission denied";
        rig.session
            .on_dictation_audio("permission_denied", denied)
            .await;
        let expected = [told(false, "", "No speech heard"), told(false, "", denied)];
        assert_eq!(rig.heard(), expected);
        assert!(rig.session.voice.dictation.is_none());
    }
}

//! Stop, pause and redirection stay on the phone, even with a remote planner.
use std::future::Future;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use tokio::sync::{watch, Notify};
use tokio_util::sync::CancellationToken;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Control {
    /// A plain "stop". It ends the task, or the assistant when there is none.
    Stop,
    /// "Okay, stop here": it ends the task and never the assistant.
    Halt,
    Pause,
    Resume,
    Faster,
    Correct,
}

pub fn correction(text: &str) -> Option<&str> {
    let text = text.trim();
    let lower = text.to_ascii_lowercase();
    for prefix in [
        "no, actually, ",
        "no, actually ",
        "no actually, ",
        "no actually ",
        "actually, ",
        "actually ",
        "instead, ",
        "no, ",
    ] {
        if lower.starts_with(prefix) {
            return Some(text[prefix.len()..].trim());
        }
    }
    None
}

pub fn parse(text: &str) -> Option<Control> {
    if super::voice::is_spoken_stop(text) {
        return Some(Control::Stop);
    }
    let text = text.trim().trim_end_matches(['!', '.', '?']).to_lowercase();
    match text.as_str() {
        "wait" | "hold on" | "pause" | "pause task" => Some(Control::Pause),
        "resume" | "continue" | "carry on" => Some(Control::Resume),
        "faster" | "go faster" | "speed up" => Some(Control::Faster),
        _ => in_other_words(&text)
            .or_else(|| correction(&text).is_some().then_some(Control::Correct)),
    }
}

/// "Okay, stop here", "I told you to pause": only words about Mesa itself. With any other
/// word in it, as in "stop the music", it is a task.
fn in_other_words(text: &str) -> Option<Control> {
    const HALTS: [&str; 9] = [
        "stop", "stopped", "stopping", "halt", "freeze", "cancel", "abort", "enough", "quit",
    ];
    const HOLDS: [&str; 5] = ["pause", "paused", "pausing", "wait", "hold"];
    const NOT: [&str; 4] = ["not", "don't", "dont", "never"];
    const AROUND: [&str; 53] = [
        "i",
        "i'm",
        "you",
        "me",
        "we",
        "mesa",
        "hey",
        "it",
        "that",
        "that's",
        "thats",
        "this",
        "the",
        "a",
        "an",
        "told",
        "tell",
        "said",
        "say",
        "saying",
        "asked",
        "need",
        "want",
        "please",
        "just",
        "now",
        "here",
        "there",
        "right",
        "okay",
        "ok",
        "yes",
        "no",
        "and",
        "but",
        "so",
        "then",
        "to",
        "for",
        "on",
        "can",
        "could",
        "do",
        "should",
        "second",
        "seconds",
        "moment",
        "minute",
        "uh",
        "um",
        "good",
        "thanks",
        "scrolling",
    ];
    let words: Vec<&str> = text
        .split(|c: char| !c.is_alphanumeric() && c != '\'')
        .filter(|word| !word.is_empty())
        .collect();
    let mut control = None;
    for (at, word) in words.iter().enumerate() {
        let denied = at > 0 && NOT.contains(&words[at - 1]);
        match word {
            // Whoever says both means the milder one: "pause, not stop".
            word if HOLDS.contains(word) && !denied => control = Some(Control::Pause),
            word if HALTS.contains(word) && !denied => {
                control.get_or_insert(Control::Halt);
            }
            word if AROUND.contains(word) || NOT.contains(word) || denied => {}
            _ => return None,
        }
    }
    control
}

/// Whether such words are about the app on the screen when Mesa itself is doing nothing:
/// "pause" means the music then, and "stop it" the stopwatch. A plain "stop" is always
/// meant for Mesa.
pub fn means_the_app(text: &str) -> bool {
    const ASKING: [&str; 9] = [
        "please", "can", "could", "you", "okay", "ok", "just", "now", "hey",
    ];
    let text = text.to_lowercase();
    let words = text
        .split(|c: char| !c.is_alphanumeric())
        .filter(|word| !word.is_empty() && !ASKING.contains(word));
    let text = words.collect::<Vec<_>>().join(" ");
    let about = [
        "stop it",
        "stop that",
        "pause",
        "pause it",
        "pause that",
        "pause this",
        "resume",
        "continue",
    ];
    about.contains(&text.as_str())
}

/// Tasks accepted before a correction share a cancellation boundary, including
/// tasks still waiting in the FIFO. The session and its microphone survive it.
#[derive(Clone)]
pub struct Playback {
    pub epoch: CancellationToken,
    pub paused: watch::Sender<bool>,
    pub fast: Arc<AtomicBool>,
    /// The user started speaking: get the current screen ready for the model.
    pub heard: Arc<Notify>,
    /// What the user has said so far, before they finish.
    pub speech: watch::Sender<String>,
}

impl Playback {
    pub fn new(parent: &CancellationToken) -> Self {
        Self {
            epoch: parent.child_token(),
            paused: watch::channel(false).0,
            fast: Arc::default(),
            heard: Arc::default(),
            speech: watch::Sender::default(),
        }
    }

    pub fn replace(&mut self, parent: &CancellationToken) {
        self.epoch.cancel();
        self.epoch = parent.child_token();
        self.paused.send_replace(false);
    }

    pub fn accelerate(&self) {
        self.fast.store(true, Ordering::Release);
    }

    pub fn queued(&self, text: String) -> Task {
        Task(text, self.epoch.clone(), None)
    }

    /// One command out of a longer sentence.
    pub fn part(&self, text: String, part: Part) -> Task {
        Task(text, self.epoch.clone(), Some(part))
    }
}

/// One spoken sentence whose commands are done one by one. Once one of them has failed,
/// the ones after it make no sense.
#[derive(Clone, Default)]
pub struct Sentence(Arc<AtomicBool>);

impl Sentence {
    pub fn fail(&self) {
        self.0.store(true, Ordering::Release);
    }

    pub fn failed(&self) -> bool {
        self.0.load(Ordering::Acquire)
    }
}

/// Where a task stands in its sentence.
#[derive(Clone)]
pub struct Part {
    pub sentence: Sentence,
    /// Nothing comes after it, so Mesa may say how it went.
    pub last: bool,
}

pub struct Task(pub String, pub CancellationToken, pub Option<Part>);

impl std::ops::Deref for Task {
    type Target = str;

    fn deref(&self) -> &str {
        &self.0
    }
}

/// Keep the exact in-flight future pinned across pauses. A resume never replays
/// an already-issued tap. A correction drops the future and stale output.
pub async fn drive<T>(
    future: impl Future<Output = T>,
    epoch: &CancellationToken,
    paused: &watch::Sender<bool>,
) -> Option<T> {
    let mut hold = paused.subscribe();
    tokio::pin!(future);
    loop {
        let suspended = *hold.borrow_and_update();
        tokio::select! {
            biased;
            () = epoch.cancelled() => return None,
            changed = hold.changed() => if changed.is_err() { return None; },
            result = &mut future, if !suspended => return Some(result),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn commands_are_exact_and_ignore_asr_punctuation() {
        assert_eq!(parse("Wait."), Some(Control::Pause));
        assert_eq!(parse("Go faster!"), Some(Control::Faster));
        assert_eq!(parse("Actually, select the second"), Some(Control::Correct));
        assert_eq!(parse("No actually, go home."), Some(Control::Correct));
        assert_eq!(correction("No, actually, open Maps."), Some("open Maps."));
        assert_eq!(parse("type stop"), None);
        assert_eq!(parse("continue reading this"), None);
        assert_eq!(parse("wait for a bus"), None);
    }

    #[test]
    fn stop_and_pause_are_understood_in_other_words() {
        for text in [
            "Okay, stop here.",
            "stop here",
            "Please stop now",
            "Stop scrolling!",
            "That's enough",
            "No, stop there",
            "I said stop",
        ] {
            assert_eq!(parse(text), Some(Control::Halt), "{text}");
        }
        for text in [
            "I told you to pause",
            "Do not I need you to pause not stop",
            "Don't stop, just pause",
            "wait a second",
            "Hold on, please",
        ] {
            assert_eq!(parse(text), Some(Control::Pause), "{text}");
        }
        for text in [
            "stop the music",
            "pause the video",
            "don't stop",
            "cancel my alarm",
            "do not disturb",
            "okay",
            "type stop here",
            "is that enough milk",
        ] {
            assert_eq!(parse(text), None, "{text}");
        }
    }

    #[test]
    fn a_plain_stop_is_always_meant_for_mesa() {
        assert!(means_the_app("Stop it."));
        assert!(means_the_app("pause"));
        assert!(means_the_app("Can you pause it, please?"));
        for text in ["stop", "Cancel", "wait", "abort", "توقف", "stop here"] {
            assert!(!means_the_app(text), "{text}");
        }
    }

    #[tokio::test]
    async fn replacement_cancels_paused_work_and_old_queue_but_not_session() {
        let parent = CancellationToken::new();
        let mut playback = Playback::new(&parent);
        let old = playback.queued("stale".into());
        playback.paused.send_replace(true);
        let paused = playback.paused.clone();
        let work = drive(async { 1 }, &old.1, &paused);
        let (_, result) = tokio::join!(
            async {
                tokio::task::yield_now().await;
                playback.replace(&parent);
            },
            work
        );
        assert_eq!(result, None);
        assert!(old.1.is_cancelled());
        assert_eq!(drive(async { 2 }, &playback.epoch, &paused).await, Some(2));
        assert!(!parent.is_cancelled());
    }
}

//! Stop, pause and redirection stay on the phone, even with a remote planner.
use std::future::Future;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use tokio::sync::{watch, Notify};
use tokio_util::sync::CancellationToken;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Control {
    Stop,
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
        _ if correction(&text).is_some() => Some(Control::Correct),
        _ => None,
    }
}

/// Whether such words are about the app on the screen when Mesa itself is doing nothing:
/// "pause" means the music then, and "stop it" the stopwatch. A plain "stop" is always
/// meant for Mesa.
pub fn means_the_app(text: &str) -> bool {
    let text = text.trim().trim_end_matches(['!', '.', '?']).to_lowercase();
    ["stop it", "stop that", "pause", "resume", "continue"].contains(&text.as_str())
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
    fn a_plain_stop_is_always_meant_for_mesa() {
        assert!(means_the_app("Stop it."));
        assert!(means_the_app("pause"));
        for text in ["stop", "Cancel", "wait", "abort", "توقف"] {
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

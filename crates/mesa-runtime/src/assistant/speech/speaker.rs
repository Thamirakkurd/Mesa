//! Whether it is the owner of the phone who speaks.
//!
//! The speech engine describes each voice as a row of numbers. Two rows of one person
//! point the same way. This keeps a television from giving commands. It is no lock: a
//! recording of the owner sounds like the owner.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use super::packs;

/// What the owner reads aloud to teach Mesa a voice.
pub const LESSONS: [&str; 3] = [
    "Hello Mesa, this is my voice, and I would like you to listen to me.",
    "Open YouTube and search for a song I like.",
    "Turn the volume down and send a message to my friend.",
];
/// How alike the sentences of one lesson are at least.
const LESSON_LIKENESS: f32 = 0.35;
/// How alike a voice is to the owner's at least. Nine of ten short commands of the owner
/// reach it.
const ALIKE: f32 = 0.25;
/// The same while others are talking, too. It is then more likely one of them.
const ALIKE_AMONG_OTHERS: f32 = 0.32;
/// For so long after a stranger has spoken, others count as talking.
const OTHERS_TALK: Duration = Duration::from_secs(30);
/// Somebody whose voice is less like the owner's is a stranger for sure, if there is
/// enough of it.
const UNLIKE: f32 = 0.2;
const UNLIKE_MS: usize = 700;
/// A lesson with less of a voice says too little.
const LESSON_MS: usize = 1200;
/// After so much speech, a stranger is certain, and what follows gets a fresh start.
const CERTAIN_MS: usize = 2500;
/// The engine describes a voice after a second. If it still has not by now, it cannot.
const BLIND_MS: usize = 1800;
/// A word such as "yes" is too short to tell who said it. It counts when the owner has
/// spoken not long ago.
const RECENT: Duration = Duration::from_secs(10);

/// One voice, as a direction.
#[derive(Debug, Clone, PartialEq)]
pub struct Voice(Vec<f32>);

impl Voice {
    fn new(row: Vec<f32>) -> Option<Self> {
        let length = row.iter().map(|x| x * x).sum::<f32>().sqrt();
        let usable = row.len() >= 64 && length.is_finite() && length > 0.0;
        usable.then(|| Self(row.into_iter().map(|x| x / length).collect()))
    }

    /// Numbers with spaces between them.
    fn parse(text: &str) -> Option<Self> {
        let row: Result<Vec<f32>, _> = text.split_whitespace().map(str::parse).collect();
        Self::new(row.ok()?)
    }

    /// From -1 to 1.
    fn likeness(&self, other: &Self) -> f32 {
        if self.0.len() != other.0.len() {
            return 0.0;
        }
        self.0.iter().zip(&other.0).map(|(a, b)| a * b).sum()
    }

    /// What several sentences of one person have in common.
    fn mean(lessons: &[Self]) -> Option<Self> {
        let mut sum = vec![0.0; lessons.first()?.0.len()];
        for lesson in lessons {
            for (sum, x) in sum.iter_mut().zip(&lesson.0) {
                *sum += x;
            }
        }
        Self::new(sum)
    }

    fn file(data: &Path) -> PathBuf {
        packs::speaker_directory(data).join("owner")
    }

    /// The owner's voice, if Mesa has learned it.
    pub fn load(data: &Path) -> Option<Self> {
        Self::parse(&std::fs::read_to_string(Self::file(data)).ok()?)
    }

    /// It stays on this phone, in Mesa's own folder.
    fn save(&self, data: &Path) -> std::io::Result<()> {
        let numbers: Vec<String> = self.0.iter().map(|x| format!("{x:.5}")).collect();
        std::fs::write(Self::file(data), numbers.join(" "))
    }
}

/// What the engine says about who is speaking.
#[derive(Debug, Clone, PartialEq)]
pub struct Sample {
    /// How much speech this is based on.
    pub ms: usize,
    pub voice: Voice,
}

impl Sample {
    pub fn parse(text: &str) -> Option<Self> {
        let (ms, row) = text.split_once(' ')?;
        Some(Self {
            ms: ms.parse().ok()?,
            voice: Voice::parse(row)?,
        })
    }
}

/// Whom Mesa listens to.
#[derive(Debug, Clone, Default)]
pub enum Listen {
    #[default]
    Everyone,
    Only(Voice),
    /// Nobody gives commands: the owner is reading a sentence aloud.
    Lesson,
}

/// The same, shared with a microphone that is already open.
#[derive(Clone, Default)]
pub struct Ears(Arc<Mutex<Listen>>);

impl Ears {
    pub fn set(&self, listen: Listen) {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner) = listen;
    }

    /// Whether only one person gives commands.
    pub fn is_one(&self) -> bool {
        matches!(
            *self.0.lock().unwrap_or_else(PoisonError::into_inner),
            Listen::Only(_)
        )
    }

    pub fn get(&self) -> Listen {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

/// Decides for one utterance after the other whether it may give commands.
#[derive(Default)]
pub struct Gate {
    ears: Ears,
    /// What the newest sample of this utterance says.
    sample: Option<Sample>,
    /// Words that wait until it is clear who says them.
    held: Option<String>,
    owner_spoke: Option<Instant>,
    stranger_spoke: Option<Instant>,
}

/// What to do after a new sample.
#[derive(Debug, PartialEq, Eq)]
pub enum Verdict {
    /// Go on. These words had to wait and may be shown now.
    Go(Option<String>),
    /// It is somebody else, for sure. Forget it, in case the owner speaks next.
    Stranger,
}

impl Gate {
    pub fn new(ears: Ears) -> Self {
        Self {
            ears,
            ..Self::default()
        }
    }

    /// `None` while that is not known.
    fn is_owner(&self) -> Option<bool> {
        let sample = self.sample.as_ref();
        match self.ears.get() {
            Listen::Everyone => Some(true),
            Listen::Lesson => Some(false),
            Listen::Only(owner) => {
                let lately = |spoke: Instant| spoke.elapsed() < OTHERS_TALK;
                let enough = match self.stranger_spoke.is_some_and(lately) {
                    true => ALIKE_AMONG_OTHERS,
                    false => ALIKE,
                };
                sample.map(|sample| owner.likeness(&sample.voice) >= enough)
            }
        }
    }

    /// Remember that others are talking, if this was surely one of them.
    fn meet(&mut self, sample: &Sample) {
        let Listen::Only(owner) = self.ears.get() else {
            return;
        };
        if sample.ms >= UNLIKE_MS && owner.likeness(&sample.voice) < UNLIKE {
            self.stranger_spoke = Some(Instant::now());
        }
    }

    /// The engine has described the voice of the utterance that is being heard.
    pub fn sample(&mut self, sample: Sample) -> Verdict {
        let certain = sample.ms >= CERTAIN_MS;
        self.meet(&sample);
        self.sample = Some(sample);
        let only = matches!(self.ears.get(), Listen::Only(_));
        match self.is_owner() {
            Some(true) => Verdict::Go(self.held.take()),
            Some(false) if certain && only => Verdict::Stranger,
            _ => Verdict::Go(None),
        }
    }

    /// Whether the words so far may already be shown and acted on.
    pub fn may_begin(&mut self, text: &str) -> bool {
        let known = self.is_owner() == Some(true);
        if !known {
            self.held = Some(text.to_owned());
        }
        known
    }

    /// The utterance is over, after so much speech. Whether it counts, and whose voice it
    /// was.
    pub fn finish(&mut self, spoken_ms: usize) -> (bool, Option<Sample>) {
        // An engine that cannot tell voices apart must not lock the owner out.
        let blind = self.sample.is_none() && spoken_ms >= BLIND_MS;
        let owner = self.is_owner().or(blind.then_some(true));
        let sample = self.sample.take();
        self.held = None;
        let recent = self
            .owner_spoke
            .is_some_and(|spoke| spoke.elapsed() < RECENT);
        let counts = owner.unwrap_or(recent);
        if counts && sample.is_some() {
            self.owner_spoke = Some(Instant::now());
        }
        (counts, sample)
    }

    pub fn is_lesson(&self) -> bool {
        matches!(self.ears.get(), Listen::Lesson)
    }
}

/// Shown while a sentence may be read aloud.
pub const LISTENING: &str = "Listening… Read it now.";

/// The owner is reading sentences aloud.
#[derive(Default)]
pub struct Lessons {
    learned: Vec<Voice>,
    /// Mesa opened the microphone only for this.
    pub opened_mic: bool,
    /// What the user should know: "Listening…".
    pub note: String,
}

impl Lessons {
    /// Which sentence is next, beginning with 1.
    pub fn number(&self) -> usize {
        self.learned.len() + 1
    }

    pub fn sentence(&self) -> &'static str {
        LESSONS[self.learned.len().min(LESSONS.len() - 1)]
    }

    /// One sentence was read. `true` after the last one, once the voice is saved.
    pub fn hear(&mut self, data: &Path, text: &str, sample: Option<Sample>) -> bool {
        if text.trim().is_empty() {
            return false;
        }
        let sample = sample.filter(|sample| sample.ms >= LESSON_MS);
        let (Some(sample), true) = (sample, was_read(self.sentence(), text)) else {
            "I did not catch that. Please read the whole sentence.".clone_into(&mut self.note);
            return false;
        };
        let alike = |other: &Voice| other.likeness(&sample.voice) >= LESSON_LIKENESS;
        if !self.learned.iter().all(alike) {
            // Maybe it was the first sentence that somebody else spoke into.
            self.learned.clear();
            "That sounded like two people. Let us start again.".clone_into(&mut self.note);
            return false;
        }
        self.learned.push(sample.voice);
        LISTENING.clone_into(&mut self.note);
        if self.learned.len() < LESSONS.len() {
            return false;
        }
        let saved = Voice::mean(&self.learned).map(|voice| voice.save(data));
        if matches!(saved, Some(Ok(()))) {
            return true;
        }
        self.learned.clear();
        "Your voice could not be saved. Is the phone's storage full?".clone_into(&mut self.note);
        false
    }
}

/// Whether enough of the sentence was heard. The recognizer may get some words wrong.
fn was_read(sentence: &str, heard: &str) -> bool {
    let words = |text: &str| -> Vec<String> {
        text.split(|c: char| !c.is_alphanumeric())
            .filter(|word| !word.is_empty())
            .map(str::to_lowercase)
            .collect()
    };
    let (sentence, heard) = (words(sentence), words(heard));
    let kept = sentence.iter().filter(|word| heard.contains(word)).count();
    kept * 5 >= sentence.len() * 2
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A made-up voice: everybody has a direction, and every sentence is a little off.
    fn sentence(person: usize, off: f32, ms: usize) -> Sample {
        let row = (0..192).map(|i| {
            let own = if i % 5 == person { 1.0 } else { 0.0 };
            own + off * ((i * 7 + 3) % 11) as f32 / 11.0
        });
        let voice = Voice::new(row.collect()).expect("a voice");
        Sample { ms, voice }
    }

    fn folder() -> tempfile::TempDir {
        let dir = tempfile::tempdir().expect("a folder");
        std::fs::create_dir_all(packs::speaker_directory(dir.path())).expect("a folder");
        dir
    }

    fn taught(data: &Path) -> Voice {
        let mut lessons = Lessons::default();
        for (at, text) in LESSONS.iter().enumerate() {
            assert_eq!((lessons.number(), lessons.sentence()), (at + 1, *text));
            let done = lessons.hear(data, text, Some(sentence(1, 0.1 * at as f32, 3000)));
            assert_eq!(done, at == 2, "{}", lessons.note);
        }
        Voice::load(data).expect("saved")
    }

    #[test]
    fn only_the_owner_gives_commands() {
        let dir = folder();
        let ears = Ears::default();
        let mut gate = Gate::new(ears.clone());
        assert!(gate.may_begin("open maps"), "everybody may");
        ears.set(Listen::Only(taught(dir.path())));
        // Words wait until it is clear who says them.
        assert!(!gate.may_begin("open"));
        assert!(!gate.may_begin("open youtube"));
        let words = Some("open youtube".to_owned());
        assert_eq!(gate.sample(sentence(1, 0.2, 1000)), Verdict::Go(words));
        assert!(gate.may_begin("open youtube and"));
        assert!(gate.finish(2000).0);
        // The next word is too short to tell, and follows at once.
        assert!(gate.finish(400).0);

        let mut gate = Gate::new(ears);
        assert!(!gate.finish(400).0, "nobody has spoken before it");
        assert!(gate.finish(2000).0, "this engine cannot tell voices apart");
        assert_eq!(gate.sample(sentence(3, 0.1, 1000)), Verdict::Go(None));
        assert!(!gate.may_begin("open maps"));
        assert_eq!(gate.sample(sentence(3, 0.1, 2500)), Verdict::Stranger);
        assert!(!gate.finish(2500).0);
        assert!(!gate.finish(400).0, "a stranger opens no door");
    }

    #[test]
    fn it_looks_more_closely_while_others_talk() {
        let dir = folder();
        let ears = Ears::default();
        let owner = taught(dir.path());
        // Mostly somebody else, with a little of the owner.
        let unsure = || {
            let (mine, other) = (sentence(1, 0.1, 900).voice, sentence(3, 0.1, 900).voice);
            let row = mine.0.iter().zip(&other.0).map(|(a, b)| 0.2 * a + b);
            let voice = Voice::new(row.collect()).expect("a voice");
            Sample { ms: 900, voice }
        };
        let alike = owner.likeness(&unsure().voice);
        assert!((ALIKE..ALIKE_AMONG_OTHERS).contains(&alike), "{alike}");
        ears.set(Listen::Only(owner));
        let mut gate = Gate::new(ears);
        gate.sample(unsure());
        assert!(gate.finish(900).0, "nobody else has spoken");
        // Too short to be sure that it was a stranger.
        gate.sample(sentence(3, 0.1, 400));
        assert!(!gate.finish(400).0);
        gate.sample(unsure());
        assert!(gate.finish(900).0);
        gate.sample(sentence(3, 0.1, 1000));
        assert!(!gate.finish(1000).0);
        gate.sample(unsure());
        assert!(!gate.finish(900).0, "it may be the stranger");
        gate.sample(sentence(1, 0.2, 900));
        assert!(gate.finish(900).0, "that is the owner for sure");
    }

    #[test]
    fn a_lesson_needs_the_right_words_and_one_person() {
        let dir = folder();
        let mut lessons = Lessons::default();
        let hear = |lessons: &mut Lessons, text: &str, sample| {
            assert!(!lessons.hear(dir.path(), text, Some(sample)));
            lessons.number()
        };
        assert_eq!(hear(&mut lessons, "", sentence(1, 0.1, 3000)), 1);
        assert_eq!(hear(&mut lessons, "the weather", sentence(1, 0.1, 3000)), 1);
        assert_eq!(hear(&mut lessons, LESSONS[0], sentence(1, 0.1, 700)), 1);
        assert!(lessons.note.contains("whole sentence"));
        assert_eq!(hear(&mut lessons, LESSONS[0], sentence(1, 0.1, 3000)), 2);
        // With a mistake of the recognizer.
        let heard = "open youtube and search for the song i like";
        assert_eq!(hear(&mut lessons, heard, sentence(1, 0.2, 3000)), 3);
        assert_eq!(hear(&mut lessons, LESSONS[2], sentence(4, 0.1, 3000)), 1);
        assert_eq!(Voice::load(dir.path()), None);
    }

    #[test]
    fn a_voice_is_kept_as_text() {
        let dir = folder();
        let owner = taught(dir.path());
        assert!(owner.likeness(&sentence(1, 0.1, 0).voice) > 0.95);
        assert!(owner.likeness(&sentence(2, 0.1, 0).voice) < 0.3);
        let row = "0.5 ".repeat(192);
        assert_eq!(
            Sample::parse(&format!("1200 {row}")).map(|s| s.ms),
            Some(1200)
        );
        for text in ["", "1200", "1200 0.1 0.2", "x 0.1", "1200 a b c"] {
            assert_eq!(Sample::parse(text), None, "{text}");
        }
        assert_eq!(Voice::parse(&"0 ".repeat(192)), None);
    }
}

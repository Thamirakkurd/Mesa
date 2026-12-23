//! Others who talk while the owner gives a command.
//!
//! Whoever holds the phone is louder than a television or people in the room. So the others
//! are a level, and a command is what stands out from it: it begins when somebody gets
//! clearly louder than they are, and ends when only they are left. Whose voice it was is
//! then for [`super::speaker`] to say.

use std::collections::VecDeque;

/// One frame of the microphone, in milliseconds.
const FRAME_MS: usize = 20;
/// Loudness is taken over so many frames. Single sounds jump too much.
const SMOOTH: usize = 5;
/// How long back the others count.
const MEMORY: usize = 4000 / FRAME_MS;
/// So much louder than the others is somebody else, or the owner.
const STANDS_OUT: f32 = 1.5;
/// So much louder than what is being heard, for so long, is a new voice.
const JUMP: f32 = 2.0;
const JUMP_FRAMES: usize = 3;
/// Not before this much of the old voice is known.
const KNOWN: usize = 500 / FRAME_MS;
/// A command is over when only sound of the others' level is left, or when it falls so far
/// below its own.
const LEFT: f32 = 1.2;
const FALLEN: f32 = 0.2;

/// What one frame is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Heard {
    /// Nothing that stands out from the others.
    Others,
    Voice,
    /// Somebody louder has begun to speak over the voice that is being heard.
    Louder,
}

#[derive(Default)]
pub(super) struct Crowd {
    /// The energy of the newest frames.
    newest: VecDeque<f32>,
    /// How loud it was lately whenever nobody gave a command.
    around: VecDeque<f32>,
    /// How loud the utterance is that is being heard.
    utterance: Vec<f32>,
    jump: usize,
}

/// The level that nine of ten frames stay below.
fn high(levels: impl Iterator<Item = f32>) -> f32 {
    let mut levels: Vec<f32> = levels.collect();
    if levels.is_empty() {
        return 0.0;
    }
    let at = levels.len() * 9 / 10;
    *levels.select_nth_unstable_by(at, f32::total_cmp).1
}

impl Crowd {
    /// `open`: an utterance is being heard.
    pub fn hear(&mut self, rms: f32, open: bool) -> Heard {
        self.newest.push_back(rms * rms);
        if self.newest.len() > SMOOTH {
            self.newest.pop_front();
        }
        let level = (self.newest.iter().sum::<f32>() / self.newest.len() as f32).sqrt();
        let others = high(self.around.iter().copied());
        if !open {
            self.remember(level);
            return match level >= others * STANDS_OUT {
                true => Heard::Voice,
                false => Heard::Others,
            };
        }
        // What came just before belongs to the jump.
        let before = self.utterance.len().saturating_sub(JUMP_FRAMES + SMOOTH);
        let voice = high(self.utterance[..before].iter().copied());
        let jumps = before >= KNOWN && level >= voice * JUMP;
        self.jump = if jumps { self.jump + 1 } else { 0 };
        if self.jump >= JUMP_FRAMES {
            self.utterance.truncate(before);
            self.was_theirs();
            return Heard::Louder;
        }
        self.utterance.push(level);
        let own = high(self.utterance.iter().copied());
        match level >= (others * LEFT).max(own * FALLEN) {
            true => Heard::Voice,
            false => Heard::Others,
        }
    }

    fn remember(&mut self, level: f32) {
        self.around.push_back(level);
        if self.around.len() > MEMORY {
            self.around.pop_front();
        }
    }

    /// It was not the owner who spoke: that is how loud the others are.
    pub fn was_theirs(&mut self) {
        for level in std::mem::take(&mut self.utterance) {
            self.remember(level);
        }
    }

    pub fn begin_again(&mut self) {
        self.utterance.clear();
        self.jump = 0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TELEVISION: f32 = 0.02;
    const OWNER: f32 = 0.06;

    /// What is heard after so long at one level.
    fn after(crowd: &mut Crowd, level: f32, ms: usize, open: bool) -> Vec<Heard> {
        let frames = 0..ms / FRAME_MS;
        frames.map(|_| crowd.hear(level, open)).collect()
    }

    #[test]
    fn in_a_quiet_room_every_voice_counts() {
        let mut crowd = Crowd::default();
        after(&mut crowd, 0.001, 3000, false);
        let heard = after(&mut crowd, TELEVISION, 200, false);
        assert_eq!(heard.last(), Some(&Heard::Voice));
    }

    #[test]
    fn the_owner_stands_out_from_others_and_ends_when_only_they_are_left() {
        let mut crowd = Crowd::default();
        after(&mut crowd, TELEVISION, 4000, false);
        assert_eq!(crowd.hear(TELEVISION, false), Heard::Others);
        let begins = after(&mut crowd, OWNER, 100, false);
        assert_eq!(begins.last(), Some(&Heard::Voice));
        let speaks = after(&mut crowd, OWNER, 800, true);
        assert!(speaks.iter().all(|heard| *heard == Heard::Voice));
        // The others go on without a pause, and yet the command is over.
        let rest = after(&mut crowd, TELEVISION, 200, true);
        assert_eq!(rest.last(), Some(&Heard::Others));
    }

    #[test]
    fn a_louder_voice_over_another_begins_anew() {
        let mut crowd = Crowd::default();
        let first = after(&mut crowd, TELEVISION, 1000, true);
        assert!(!first.contains(&Heard::Louder));
        let over_it = after(&mut crowd, OWNER, 200, true);
        assert_eq!(over_it.iter().filter(|h| **h == Heard::Louder).count(), 1);
        // From then on, the first voice is one of the others.
        crowd.begin_again();
        assert_eq!(
            after(&mut crowd, TELEVISION, 200, false).last(),
            Some(&Heard::Others)
        );
    }

    #[test]
    fn a_word_that_gets_louder_is_still_the_same_voice() {
        let mut crowd = Crowd::default();
        after(&mut crowd, 0.001, 1000, false);
        let mut heard = after(&mut crowd, 0.03, 200, true);
        heard.extend(after(&mut crowd, 0.08, 400, true));
        assert!(heard.iter().all(|heard| *heard == Heard::Voice));
    }
}

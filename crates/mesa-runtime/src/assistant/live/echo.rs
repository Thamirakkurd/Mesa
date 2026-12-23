//! The assistant's own voice in the microphone.
//!
//! Android takes it out on some phones. On others enough is left for a live service to
//! understand itself: it stops in the middle of a sentence, or answers itself. Mesa knows
//! what the speaker plays, so while it plays, the service hears silence, unless there is
//! more in the microphone than the speaker can have caused. Then somebody talks over it.

use std::collections::VecDeque;

use super::audio::SPEAKER_RATE;
use crate::assistant::voice::pcm16_rms;

/// One piece of sound, in milliseconds. The microphone delivers these.
const PIECE_MS: usize = 20;
const SPEAKER_PIECE: usize = SPEAKER_RATE as usize * PIECE_MS / 1000 * 2;
/// Sound comes back at most this much later.
const LATEST: usize = 500 / PIECE_MS;
/// What is known about the echo comes from so much of it.
const MEMORY: usize = 4000 / PIECE_MS;
/// Before so much of it is known, everything is echo.
const KNOWN: usize = 400 / PIECE_MS;
/// So far the place of the speaker may be wrong, on either side.
const SLACK: usize = 3;
/// Android's place of the speaker jumps by up to so many pieces.
const JUMP: usize = 6;
/// How much of a sound the room still holds one piece later.
const FADES: f32 = 0.8;
/// So much louder than the echo is somebody else.
const OVER: f32 = 1.8;
/// For so long somebody is louder before it counts.
const SURE: usize = 160 / PIECE_MS;
/// For so long nobody is louder before it is over.
const DONE: usize = 700 / PIECE_MS;
/// The first words are kept until it is sure that somebody speaks.
const KEPT: usize = 700 / PIECE_MS;
/// From here on, two loudness curves are the same sound.
const SAME: f32 = 0.6;
/// The speaker is silent below this.
const SILENT: f32 = 0.004;

/// Compares what the microphone hears with what the speaker plays.
#[derive(Default)]
pub struct Echo {
    /// Loudness of each piece that is still to be played.
    ahead: VecDeque<f32>,
    /// The beginning of the next piece.
    rest: Vec<u8>,
    /// How much the speaker has played in all, and what of it is still to be taken from
    /// `ahead`.
    spoken_ms: Option<usize>,
    owed_ms: usize,
    /// Loudness of what was played and heard, one pair for each piece. The newest is last.
    played: VecDeque<f32>,
    heard: VecDeque<f32>,
    /// So many pieces later the microphone hears it.
    late: Option<usize>,
    /// How loud the echo is, compared with what was played.
    share: VecDeque<f32>,
    /// What the microphone heard while the service heard silence.
    kept: VecDeque<Vec<u8>>,
    /// Somebody talks over the assistant.
    talking: bool,
    louder: usize,
    calm: usize,
    /// How loud the room is when nobody speaks.
    room: f32,
}

impl Echo {
    /// This goes to the speaker.
    pub fn plays(&mut self, pcm: &[u8]) {
        self.rest.extend_from_slice(pcm);
        let whole = self.rest.len() / SPEAKER_PIECE * SPEAKER_PIECE;
        for piece in self.rest[..whole].chunks_exact(SPEAKER_PIECE) {
            self.ahead.push_back(pcm16_rms(piece));
        }
        self.rest.drain(..whole);
    }

    /// Everything that was not played yet is gone.
    pub fn hushed(&mut self) {
        self.ahead.clear();
        self.rest.clear();
        self.owed_ms = 0;
    }

    /// The microphone delivers a piece, and the speaker has played `spoken_ms` in all.
    /// Returns what the service may hear.
    pub fn hears(&mut self, pcm: Vec<u8>, spoken_ms: usize) -> Vec<Vec<u8>> {
        let level = pcm16_rms(&pcm);
        let playing = self.advance(spoken_ms);
        remember(&mut self.played, playing);
        remember(&mut self.heard, level);
        let recent = self.played.iter().rev().take(LATEST);
        if recent.fold(0.0, |most: f32, one| most.max(*one)) < SILENT {
            return self.nothing_plays(pcm, level);
        }
        if self.talking {
            self.calm = if self.is_louder(level) {
                0
            } else {
                self.calm + 1
            };
            if self.calm >= DONE {
                self.quiet_again();
            }
            return vec![pcm];
        }
        if self.is_louder(level) {
            self.louder += 1;
        } else {
            self.louder = self.louder.saturating_sub(1);
            self.learn(level);
        }
        let silence = vec![0; pcm.len()];
        self.kept.push_back(pcm);
        if self.kept.len() > KEPT {
            self.kept.pop_front();
        }
        if self.louder < SURE {
            return vec![silence];
        }
        self.louder = 0;
        if self.is_same_sound() {
            // The volume was turned up.
            self.learn_anew();
            return vec![silence];
        }
        self.talking = true;
        self.calm = 0;
        self.kept.drain(..).collect()
    }

    /// Follow the speaker for one piece. How loud it is now.
    fn advance(&mut self, spoken_ms: usize) -> f32 {
        let before = self.spoken_ms.replace(spoken_ms).unwrap_or(spoken_ms);
        self.owed_ms += spoken_ms.saturating_sub(before);
        self.owed_ms = self.owed_ms.min(self.ahead.len() * PIECE_MS);
        // Android tells the place in jumps, so they are spread over the next pieces.
        let owed = self.owed_ms / PIECE_MS;
        let steps = owed.min(1).max(owed.saturating_sub(JUMP));
        self.owed_ms -= steps * PIECE_MS;
        self.ahead.drain(..steps).fold(0.0, f32::max)
    }

    fn nothing_plays(&mut self, pcm: Vec<u8>, level: f32) -> Vec<Vec<u8>> {
        // Who has just begun to answer keeps the first word.
        let began = !self.talking && self.louder > 0;
        let mut out: Vec<_> = self.kept.drain(..).filter(|_| began).collect();
        self.quiet_again();
        let follow = if level < self.room { 0.2 } else { 0.01 };
        self.room += (level - self.room) * follow;
        out.push(pcm);
        out
    }

    fn quiet_again(&mut self) {
        self.talking = false;
        self.louder = 0;
        self.calm = 0;
        self.kept.clear();
    }

    /// How loud the echo would be now if the microphone heard the speaker as it is.
    fn played_for_now(&self) -> f32 {
        let newest = self.played.iter().rev();
        let Some(late) = self.late else {
            return newest.take(LATEST).fold(0.0, |most, one| most.max(*one));
        };
        let mut rest = 1.0;
        let from = late.saturating_sub(SLACK);
        let mut most: f32 = 0.0;
        for (index, one) in newest.enumerate().skip(from) {
            if index > late + SLACK {
                rest *= FADES;
            }
            most = most.max(one * rest);
            if rest < 0.01 {
                break;
            }
        }
        most
    }

    fn is_louder(&self, level: f32) -> bool {
        if self.share.len() < KNOWN {
            return false;
        }
        let floor = (self.room * 3.0).clamp(0.005, 0.03);
        level > floor.max(self.played_for_now() * self.usual_share() * OVER)
    }

    /// Nine of ten pieces of the echo are not louder than this, compared with the speaker.
    fn usual_share(&self) -> f32 {
        let mut all: Vec<f32> = self.share.iter().copied().collect();
        if all.is_empty() {
            return 1.0;
        }
        let at = all.len() * 9 / 10;
        *all.select_nth_unstable_by(at, f32::total_cmp).1
    }

    fn learn(&mut self, level: f32) {
        let played = self.played_for_now();
        if played >= SILENT * 2.0 {
            remember(&mut self.share, level / played);
        }
        self.find_place();
    }

    fn learn_anew(&mut self) {
        self.share.clear();
        let newest: Vec<f32> = self.heard.iter().rev().take(KNOWN).copied().collect();
        let played = self.played_for_now().max(SILENT);
        self.share.extend(newest.iter().map(|level| level / played));
    }

    /// How much later the microphone hears the speaker.
    fn find_place(&mut self) {
        let best = (0..LATEST)
            .map(|late| (self.alike(late, MEMORY), late))
            .max_by(|a, b| a.0.total_cmp(&b.0));
        if let Some((_, late)) = best.filter(|(alike, _)| *alike > SAME) {
            self.late = Some(late);
        }
    }

    fn is_same_sound(&self) -> bool {
        let long = SURE * 4;
        let from = self.late.map_or(0, |late| late.saturating_sub(SLACK));
        let to = self.late.map_or(LATEST, |late| late + SLACK + 1);
        (from..to).any(|late| self.alike(late, long) > SAME)
    }

    /// How alike the newest loudness curves are, if one is so much later: up to 1.
    fn alike(&self, late: usize, long: usize) -> f32 {
        let heard = self.heard.iter().rev().take(long);
        let played = self.played.iter().rev().skip(late);
        // The ear, too, compares ratios more than amounts.
        let pairs: Vec<(f32, f32)> = heard
            .zip(played)
            .map(|(a, b)| (a.sqrt(), b.sqrt()))
            .collect();
        if pairs.len() < KNOWN {
            return 0.0;
        }
        let count = pairs.len() as f32;
        let (sum_a, sum_b) = pairs.iter().fold((0.0, 0.0), |s, p| (s.0 + p.0, s.1 + p.1));
        let (mean_a, mean_b) = (sum_a / count, sum_b / count);
        let (mut both, mut only_a, mut only_b) = (0.0, 0.0, 0.0);
        for (a, b) in pairs {
            let (a, b) = (a - mean_a, b - mean_b);
            both += a * b;
            only_a += a * a;
            only_b += b * b;
        }
        let spread = (only_a * only_b).sqrt();
        if spread > 1e-9 {
            both / spread
        } else {
            0.0
        }
    }
}

fn remember(all: &mut VecDeque<f32>, one: f32) {
    all.push_back(one);
    if all.len() > MEMORY {
        all.pop_front();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MIC_PIECE: usize = 16 * PIECE_MS * 2;
    /// The first pieces are too quiet for an echo.
    const BEGUN: usize = 8;

    /// Loudness that goes up and down like somebody who speaks, another one for each `who`.
    fn speech(who: u32, pieces: usize) -> Vec<f32> {
        let mut seed = who.wrapping_mul(2_654_435_761) | 1;
        let mut level = 0.0;
        let mut goal = 0.0;
        (0..pieces)
            .map(|piece| {
                if piece % 6 == 0 {
                    seed ^= seed << 13;
                    seed ^= seed >> 17;
                    seed ^= seed << 5;
                    goal = (seed % 1000) as f32 / 1000.0 * 0.2;
                }
                level += (goal - level) * 0.4;
                level
            })
            .collect()
    }

    fn pcm(level: f32, bytes: usize) -> Vec<u8> {
        let high = (level * 32767.0) as i16;
        let samples = (0..bytes / 2).map(|n| if n % 2 == 0 { high } else { -high });
        samples.flat_map(i16::to_le_bytes).collect()
    }

    /// The assistant speaks from the start. The microphone hears it `late` pieces later and
    /// `share` as loud, and somebody else from piece `at` on. What the service gets.
    fn conversation(share: impl Fn(usize) -> f32, late: usize, at: usize) -> Vec<Vec<Vec<u8>>> {
        let voice = speech(1, 400);
        let other = speech(2, 100);
        let mut echo = Echo::default();
        for level in &voice {
            echo.plays(&pcm(*level, SPEAKER_PIECE));
        }
        let hears = |piece: usize| {
            let own = piece.checked_sub(late).and_then(|from| voice.get(from));
            let own = own.map_or(0.0, |level| level * share(piece));
            let user = piece.checked_sub(at).and_then(|from| other.get(from));
            let sound = pcm(own + user.unwrap_or(&0.0) + 0.0005, MIC_PIECE);
            // Android's place of the speaker jumps.
            echo.hears(sound, piece / 3 * 3 * PIECE_MS)
        };
        (0..460).map(hears).collect()
    }

    fn is_silence(sent: &[Vec<u8>]) -> bool {
        sent.iter().flatten().all(|byte| *byte == 0)
    }

    #[test]
    fn its_own_voice_never_reaches_the_service() {
        for (share, late) in [(0.05, 3), (0.4, 9), (1.0, 14)] {
            let sent = conversation(|_| share, late, 1000);
            let quiet = sent[BEGUN..400 + late].iter().all(|sent| is_silence(sent));
            assert!(quiet, "{share} {late}");
            assert!(!is_silence(&sent[450]), "afterwards it listens again");
            // The service hears without a break.
            assert!(sent.iter().all(|sent| sent[0].len() == MIC_PIECE));
        }
    }

    #[test]
    fn a_volume_that_is_turned_up_is_still_its_own_voice() {
        let sent = conversation(|piece| if piece < 200 { 0.1 } else { 0.4 }, 7, 1000);
        assert!(sent[BEGUN..400].iter().all(|sent| is_silence(sent)));
    }

    #[test]
    fn who_talks_over_it_is_heard_from_the_first_word() {
        let at = 200;
        let sent = conversation(|_| 0.1, 7, at);
        let noticed = sent.iter().skip(BEGUN).position(|sent| !is_silence(sent));
        let noticed = noticed.expect("nobody was heard") + BEGUN;
        assert!((at..at + 35).contains(&noticed), "noticed at {noticed}");
        // What was said until then comes at once.
        assert!(sent[noticed].len() > noticed - at);
        assert!(sent[noticed + 1..at + 100]
            .iter()
            .all(|sent| sent.len() == 1));
    }

    #[test]
    fn everything_is_heard_while_it_is_silent() {
        let mut echo = Echo::default();
        let word = pcm(0.02, MIC_PIECE);
        assert_eq!(echo.hears(word.clone(), 0), vec![word.clone()]);
        echo.plays(&pcm(0.2, SPEAKER_PIECE * 50));
        echo.hushed();
        assert_eq!(echo.hears(word.clone(), 40), [word]);
    }
}

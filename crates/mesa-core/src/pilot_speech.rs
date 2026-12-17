//! Local utterance detection for hands-free Pilot Live sessions (Mesa 15.3).
//!
//! Synchronous and pure. Samples go in (16 kHz mono PCM16) and utterance events
//! come out. Time is the sample count, so tests run on a fake clock with no
//! platform code. Nothing here sends audio anywhere. A finished utterance is
//! handed to the on-device transcriber by the caller.
//!
//! Rules: a short pre-roll is kept before speech starts, silence ends an
//! utterance, a burst shorter than the minimum is discarded, and a hard cap
//! cuts any utterance that runs too long.

use std::collections::VecDeque;

/// Sample rate of every chunk: 16 kHz mono PCM16.
pub const SAMPLE_RATE_HZ: u32 = 16_000;
/// Largest chunk one `push` accepts (200 ms). Larger chunks are refused.
pub const MAX_CHUNK_SAMPLES: usize = 3_200;
/// Detection frame (20 ms). Energy is measured per frame.
const FRAME_SAMPLES: usize = 320;
/// Audio kept before the first loud frame (300 ms).
const PRE_ROLL_SAMPLES: usize = 4_800;
/// Silence that ends an utterance (700 ms).
const SILENCE_END_SAMPLES: usize = 11_200;
/// Shortest burst that counts as speech (250 ms).
const MIN_UTTERANCE_SAMPLES: usize = 4_000;
/// Hard cap on one utterance (10 s). Longer speech is cut here.
pub const MAX_UTTERANCE_SAMPLES: usize = 160_000;
/// Mean absolute amplitude that makes a frame loud (out of 32768).
const LOUD_MEAN_ABS: i64 = 400;

/// One event from the detector. Every utterance carries its own id.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SpeechEvent {
    /// Speech began. Input must be suspended from here on.
    Onset,
    /// One complete utterance, ready to transcribe. `capped` is true when the
    /// hard cap cut it.
    Utterance {
        id: u64,
        samples: Vec<i16>,
        capped: bool,
    },
    /// A burst too short to be speech. Input may resume.
    Discarded,
}

/// Why a chunk was refused. Nothing from a refused chunk is kept.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChunkError {
    TooLarge,
}

/// Turns a stream of PCM chunks into utterances. One detector per capture.
#[derive(Debug, Default)]
pub struct UtteranceDetector {
    frame: Vec<i16>,
    pre_roll: VecDeque<i16>,
    current: Vec<i16>,
    speaking: bool,
    silence: usize,
    next_id: u64,
}

impl UtteranceDetector {
    pub fn new() -> Self {
        Self::default()
    }

    /// Feed one chunk. Returns the events it completed, in order.
    pub fn push(&mut self, chunk: &[i16]) -> Result<Vec<SpeechEvent>, ChunkError> {
        if chunk.len() > MAX_CHUNK_SAMPLES {
            return Err(ChunkError::TooLarge);
        }
        self.frame.extend_from_slice(chunk);
        let mut events = Vec::new();
        while self.frame.len() >= FRAME_SAMPLES {
            let rest = self.frame.split_off(FRAME_SAMPLES);
            let frame = std::mem::replace(&mut self.frame, rest);
            self.step(&frame, &mut events);
        }
        Ok(events)
    }

    /// Drop everything, as on Stop or teardown. A speech run in progress is
    /// abandoned without an event. The caller ends its own speech state.
    pub fn reset(&mut self) {
        self.frame.clear();
        self.pre_roll.clear();
        self.current.clear();
        self.speaking = false;
        self.silence = 0;
    }

    /// Whether speech is in progress right now.
    pub fn speaking(&self) -> bool {
        self.speaking
    }

    fn step(&mut self, frame: &[i16], events: &mut Vec<SpeechEvent>) {
        let loud = mean_abs(frame) >= LOUD_MEAN_ABS;
        if !self.speaking {
            self.pre_roll.extend(frame.iter().copied());
            while self.pre_roll.len() > PRE_ROLL_SAMPLES {
                self.pre_roll.pop_front();
            }
            if loud {
                self.speaking = true;
                self.silence = 0;
                self.current = self.pre_roll.drain(..).collect();
                events.push(SpeechEvent::Onset);
            }
            return;
        }
        self.current.extend_from_slice(frame);
        self.silence = if loud {
            0
        } else {
            self.silence + FRAME_SAMPLES
        };
        if self.current.len() >= MAX_UTTERANCE_SAMPLES {
            self.current.truncate(MAX_UTTERANCE_SAMPLES);
            self.finish(true, events);
        } else if self.silence >= SILENCE_END_SAMPLES {
            self.finish(false, events);
        }
    }

    fn finish(&mut self, capped: bool, events: &mut Vec<SpeechEvent>) {
        let samples = std::mem::take(&mut self.current);
        let speech = samples.len().saturating_sub(self.silence);
        self.speaking = false;
        self.silence = 0;
        self.pre_roll.clear();
        if !capped && speech < MIN_UTTERANCE_SAMPLES {
            events.push(SpeechEvent::Discarded);
            return;
        }
        self.next_id += 1;
        events.push(SpeechEvent::Utterance {
            id: self.next_id,
            samples,
            capped,
        });
    }
}

/// Mean absolute amplitude of one frame. Empty frames are silent.
fn mean_abs(frame: &[i16]) -> i64 {
    if frame.is_empty() {
        return 0;
    }
    let total: i64 = frame.iter().map(|s| i64::from(s.unsigned_abs())).sum();
    total / i64::try_from(frame.len()).unwrap_or(i64::MAX)
}

/// Encode samples as a canonical 16 kHz mono PCM16 WAV file (44-byte header).
pub fn encode_wav_16k_mono(samples: &[i16]) -> Vec<u8> {
    let data_len = u32::try_from(samples.len().saturating_mul(2)).unwrap_or(u32::MAX);
    let mut out = Vec::with_capacity(44usize.saturating_add(samples.len().saturating_mul(2)));
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(36u32.saturating_add(data_len)).to_le_bytes());
    out.extend_from_slice(b"WAVE");
    out.extend_from_slice(b"fmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes()); // PCM
    out.extend_from_slice(&1u16.to_le_bytes()); // mono
    out.extend_from_slice(&SAMPLE_RATE_HZ.to_le_bytes());
    out.extend_from_slice(&(SAMPLE_RATE_HZ * 2).to_le_bytes()); // byte rate
    out.extend_from_slice(&2u16.to_le_bytes()); // block align
    out.extend_from_slice(&16u16.to_le_bytes()); // bits per sample
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data_len.to_le_bytes());
    for sample in samples {
        out.extend_from_slice(&sample.to_le_bytes());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const LOUD: i16 = 3_000;

    fn tone(samples: usize) -> Vec<i16> {
        (0..samples)
            .map(|i| if i % 2 == 0 { LOUD } else { -LOUD })
            .collect()
    }

    fn quiet(samples: usize) -> Vec<i16> {
        vec![0; samples]
    }

    /// Feed `samples` in chunks of at most the largest allowed size.
    fn feed(detector: &mut UtteranceDetector, samples: &[i16]) -> Vec<SpeechEvent> {
        let mut events = Vec::new();
        for chunk in samples.chunks(MAX_CHUNK_SAMPLES) {
            events.extend(detector.push(chunk).expect("a legal chunk"));
        }
        events
    }

    #[test]
    fn silence_produces_no_events() {
        let mut detector = UtteranceDetector::new();
        assert!(feed(&mut detector, &quiet(160_000)).is_empty());
        assert!(!detector.speaking());
    }

    #[test]
    fn speech_then_silence_is_one_utterance_after_onset() {
        let mut detector = UtteranceDetector::new();
        let mut audio = quiet(8_000);
        audio.extend(tone(32_000));
        audio.extend(quiet(SILENCE_END_SAMPLES + 3_200));
        let events = feed(&mut detector, &audio);
        assert_eq!(events[0], SpeechEvent::Onset);
        match &events[1] {
            SpeechEvent::Utterance {
                id,
                samples,
                capped,
            } => {
                assert_eq!(*id, 1);
                assert!(!capped);
                assert!(samples.len() >= 32_000, "the whole burst is kept");
            }
            other => panic!("expected one utterance, got {other:?}"),
        }
        assert_eq!(events.len(), 2, "no second utterance from the silence");
    }

    #[test]
    fn pre_roll_is_kept_before_the_onset() {
        let mut detector = UtteranceDetector::new();
        let mut audio = vec![7; 1_600];
        audio.extend(tone(16_000));
        audio.extend(quiet(SILENCE_END_SAMPLES + 3_200));
        let events = feed(&mut detector, &audio);
        let SpeechEvent::Utterance { samples, .. } = &events[1] else {
            panic!("expected an utterance, got {events:?}");
        };
        assert_eq!(samples[0], 7, "the pre-roll starts the utterance");
    }

    #[test]
    fn a_short_burst_is_discarded_not_sent() {
        let mut detector = UtteranceDetector::new();
        let mut audio = tone(FRAME_SAMPLES * 4);
        audio.extend(quiet(SILENCE_END_SAMPLES + 3_200));
        let events = feed(&mut detector, &audio);
        assert_eq!(
            events,
            vec![SpeechEvent::Onset, SpeechEvent::Discarded],
            "a click is not an utterance"
        );
    }

    #[test]
    fn the_hard_cap_cuts_long_speech() {
        let mut detector = UtteranceDetector::new();
        let events = feed(&mut detector, &tone(MAX_UTTERANCE_SAMPLES + 32_000));
        let capped = events.iter().find_map(|event| match event {
            SpeechEvent::Utterance {
                samples, capped, ..
            } => Some((samples.len(), *capped)),
            _ => None,
        });
        assert_eq!(capped, Some((MAX_UTTERANCE_SAMPLES, true)));
    }

    #[test]
    fn an_oversized_chunk_is_refused_and_keeps_nothing() {
        let mut detector = UtteranceDetector::new();
        let big = tone(MAX_CHUNK_SAMPLES + 1);
        assert_eq!(detector.push(&big), Err(ChunkError::TooLarge));
        assert!(!detector.speaking());
        assert!(feed(&mut detector, &quiet(FRAME_SAMPLES)).is_empty());
    }

    #[test]
    fn reset_abandons_speech_without_an_event() {
        let mut detector = UtteranceDetector::new();
        let events = feed(&mut detector, &tone(16_000));
        assert_eq!(events, vec![SpeechEvent::Onset]);
        assert!(detector.speaking());
        detector.reset();
        assert!(!detector.speaking());
        assert!(feed(&mut detector, &quiet(SILENCE_END_SAMPLES * 2)).is_empty());
    }

    #[test]
    fn utterance_ids_increase_per_detector() {
        let mut detector = UtteranceDetector::new();
        let mut audio = Vec::new();
        for _ in 0..2 {
            audio.extend(tone(32_000));
            audio.extend(quiet(SILENCE_END_SAMPLES + 3_200));
        }
        let ids: Vec<u64> = feed(&mut detector, &audio)
            .into_iter()
            .filter_map(|event| match event {
                SpeechEvent::Utterance { id, .. } => Some(id),
                _ => None,
            })
            .collect();
        assert_eq!(ids, vec![1, 2]);
    }

    #[test]
    fn the_wav_header_is_canonical_16k_mono_pcm16() {
        let wav = encode_wav_16k_mono(&[1, -2, 3]);
        assert_eq!(wav.len(), 44 + 6);
        assert_eq!(&wav[0..4], b"RIFF");
        assert_eq!(&wav[8..12], b"WAVE");
        assert_eq!(&wav[12..16], b"fmt ");
        assert_eq!(u16::from_le_bytes([wav[22], wav[23]]), 1, "mono");
        assert_eq!(
            u32::from_le_bytes([wav[24], wav[25], wav[26], wav[27]]),
            16_000
        );
        assert_eq!(u16::from_le_bytes([wav[34], wav[35]]), 16, "bits");
        assert_eq!(&wav[36..40], b"data");
        assert_eq!(u32::from_le_bytes([wav[40], wav[41], wav[42], wav[43]]), 6);
        assert_eq!(&wav[44..46], &1i16.to_le_bytes());
    }
}

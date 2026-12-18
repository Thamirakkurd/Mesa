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
    /// Samples at the start of `current` that came from pre-roll. They are kept
    /// in the utterance but never count toward the minimum speech length.
    pre_roll_len: usize,
    speaking: bool,
    silence: usize,
    next_id: u64,
    /// The coarse level and loudness of the newest frame, for the meter.
    last_level: u8,
    last_loud: bool,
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
        self.pre_roll_len = 0;
        self.speaking = false;
        self.silence = 0;
        self.last_level = 0;
        self.last_loud = false;
    }

    /// Whether speech is in progress right now.
    pub fn speaking(&self) -> bool {
        self.speaking
    }

    /// The coarse level (0 to 5) of the newest frame. Only accepted samples
    /// move it: a refused or dropped chunk leaves it where it was.
    pub fn level(&self) -> u8 {
        self.last_level
    }

    /// Whether the newest frame reached speech loudness.
    pub fn last_frame_loud(&self) -> bool {
        self.last_loud
    }

    /// Close the speech in progress now, as if the silence had lasted long
    /// enough. The same minimum-length and cap checks apply. Nothing happens
    /// when no speech is in progress.
    pub fn finish_now(&mut self) -> Vec<SpeechEvent> {
        let mut events = Vec::new();
        if self.speaking {
            self.finish(false, &mut events);
        }
        events
    }

    fn step(&mut self, frame: &[i16], events: &mut Vec<SpeechEvent>) {
        let mean = mean_abs(frame);
        let loud = mean >= LOUD_MEAN_ABS;
        self.last_level = level_of(mean);
        self.last_loud = loud;
        if !self.speaking {
            self.pre_roll.extend(frame.iter().copied());
            while self.pre_roll.len() > PRE_ROLL_SAMPLES {
                self.pre_roll.pop_front();
            }
            if loud {
                self.speaking = true;
                self.silence = 0;
                self.current = self.pre_roll.drain(..).collect();
                // The loud frame itself is already in the drained buffer. It is
                // speech, so only the frames before it count as pre-roll.
                self.pre_roll_len = self.current.len().saturating_sub(frame.len());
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
        // Pre-roll is context, not speech: only audio after the onset, without
        // the trailing silence, counts toward the minimum length.
        let speech = samples
            .len()
            .saturating_sub(self.pre_roll_len)
            .saturating_sub(self.silence);
        self.speaking = false;
        self.silence = 0;
        self.pre_roll_len = 0;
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

/// Coarse meter level, 0 to 5, from a frame's mean absolute amplitude. One step
/// is 200 out of 32768, so a level of 2 or more is exactly the speech threshold.
pub fn level_of(mean: i64) -> u8 {
    u8::try_from((mean / 200).clamp(0, 5)).unwrap_or(5)
}

/// How long a microphone may send no audio before the run says so.
pub const NO_PCM_MS: u64 = 2_000;

/// How long a capture may stay quiet before the run offers a hint.
pub const QUIET_MS: u64 = 5_000;

/// Why a Hands-free capture produced nothing usable. Each has one plain
/// sentence, from [`fault_text`]. None of them ever creates a task.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CaptureFault {
    /// No PCM arrived within [`NO_PCM_MS`] of the recorder starting.
    NoPcm,
    /// PCM arrived, and every sample so far has been zero.
    Zeros,
    /// Sound arrived, but never reached speech loudness.
    LowSignal,
    /// Audio was lost, or an utterance was cut at the cap. Nothing is sent.
    Dropped,
    /// Speech was heard, but the transcript has no words.
    EmptyTranscript,
    /// The speech engine failed.
    EngineFailure,
}

/// What the actor knows about one capture, for [`capture_fault`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CaptureFacts {
    /// Any chunk was accepted in this capture.
    pub pcm_seen: bool,
    /// Any accepted sample was non-zero.
    pub nonzero_seen: bool,
    /// Milliseconds since the last loud frame, or since the capture started.
    pub quiet_ms: u64,
}

/// The standing fault of a capture, if any. Checked on a timer, not per chunk,
/// so silence that sends no chunks is still reported.
pub fn capture_fault(facts: CaptureFacts) -> Option<CaptureFault> {
    if !facts.pcm_seen {
        return (facts.quiet_ms >= NO_PCM_MS).then_some(CaptureFault::NoPcm);
    }
    if facts.quiet_ms < QUIET_MS {
        return None;
    }
    Some(if facts.nonzero_seen {
        CaptureFault::LowSignal
    } else {
        CaptureFault::Zeros
    })
}

/// The fault of one finished utterance, if its transcript cannot be used.
pub fn utterance_fault(capped: bool, transcript: &Result<String, String>) -> Option<CaptureFault> {
    if capped {
        return Some(CaptureFault::Dropped);
    }
    match transcript {
        Err(_) => Some(CaptureFault::EngineFailure),
        Ok(text) if text.trim().is_empty() => Some(CaptureFault::EmptyTranscript),
        Ok(_) => None,
    }
}

/// The one plain sentence for a fault. It names no screen text and no engine detail.
pub fn fault_text(fault: CaptureFault) -> &'static str {
    match fault {
        CaptureFault::NoPcm => {
            "No sound reached Mesa in 2 seconds. Check the microphone, then try again."
        }
        CaptureFault::Zeros => {
            "The microphone sends only silence. Check it is not muted, then say it again."
        }
        CaptureFault::LowSignal => {
            "Only quiet sound reached Mesa. Speak closer to the phone, then say it again."
        }
        CaptureFault::Dropped => {
            "Audio was lost or cut short, so nothing was sent. Say it again."
        }
        CaptureFault::EmptyTranscript => {
            "Speech was heard, but no words were recognised. Say it again."
        }
        CaptureFault::EngineFailure => "The speech engine failed, so nothing was sent.",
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
/// Whether a transcript is the voice test's phrase, "Scroll down once". Case,
/// punctuation and spacing do not count. The words "scroll" then "down" must
/// come next to each other, in that order. "Once" is optional, because an
/// engine may drop a short final word. The result is only shown; nothing runs.
pub fn is_test_phrase(text: &str) -> bool {
    let words: Vec<String> = text
        .split(|character: char| !character.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .map(str::to_lowercase)
        .collect();
    words
        .windows(2)
        .any(|pair| pair[0] == "scroll" && pair[1] == "down")
}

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
    fn pre_roll_never_makes_a_short_burst_count_as_speech() {
        // A full pre-roll of quiet audio before a burst too short to be speech.
        let mut detector = UtteranceDetector::new();
        let mut audio = quiet(PRE_ROLL_SAMPLES);
        audio.extend(tone(FRAME_SAMPLES * 4));
        audio.extend(quiet(SILENCE_END_SAMPLES + 3_200));
        let events = feed(&mut detector, &audio);
        assert_eq!(
            events,
            vec![SpeechEvent::Onset, SpeechEvent::Discarded],
            "pre-roll is context, not speech"
        );
    }

    #[test]
    fn the_test_phrase_ignores_case_punctuation_and_spacing() {
        assert!(is_test_phrase("Scroll down once"));
        assert!(is_test_phrase("  scroll   DOWN once. "));
        assert!(is_test_phrase("Scroll down"));
        assert!(is_test_phrase("Okay, scroll down!"));
    }

    #[test]
    fn other_speech_is_not_the_test_phrase() {
        assert!(!is_test_phrase(""));
        assert!(!is_test_phrase("down scroll once"));
        assert!(!is_test_phrase("scroll up once"));
        assert!(!is_test_phrase("scrolling down"));
        assert!(!is_test_phrase("open settings"));
    }

    #[test]
    fn the_loudness_threshold_is_exactly_400_mean_absolute() {
        // Quiet speech and noise below 400 never open an utterance.
        let mut below = UtteranceDetector::new();
        let noise = vec![399_i16; FRAME_SAMPLES * 50];
        assert!(feed(&mut below, &noise).is_empty());
        assert!(!below.speaking());

        let mut at = UtteranceDetector::new();
        let speech = vec![400_i16; FRAME_SAMPLES];
        assert_eq!(feed(&mut at, &speech), vec![SpeechEvent::Onset]);
        assert!(at.speaking());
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

    #[test]
    fn the_meter_is_coarse_and_follows_accepted_samples_only() {
        assert_eq!(level_of(0), 0);
        assert_eq!(level_of(399), 1);
        assert_eq!(level_of(400), 2);
        assert_eq!(level_of(10_000), 5);
        let mut detector = UtteranceDetector::new();
        feed(&mut detector, &tone(FRAME_SAMPLES));
        assert_eq!(detector.level(), 5);
        assert!(detector.last_frame_loud());
        detector.reset();
        assert_eq!(detector.level(), 0);
    }

    #[test]
    fn a_manual_finish_closes_speech_with_the_same_checks() {
        // Long enough speech, finished by hand before the silence would end it.
        let mut long = UtteranceDetector::new();
        feed(&mut long, &tone(32_000));
        let events = long.finish_now();
        assert!(matches!(
            events.as_slice(),
            [SpeechEvent::Utterance { capped: false, .. }]
        ));
        assert!(!long.speaking());

        // A short burst finished by hand is still too short to be speech.
        let mut short = UtteranceDetector::new();
        feed(&mut short, &tone(FRAME_SAMPLES * 4));
        assert_eq!(short.finish_now(), vec![SpeechEvent::Discarded]);

        // Nothing is in progress, so nothing happens.
        assert!(UtteranceDetector::new().finish_now().is_empty());
    }

    #[test]
    fn no_pcm_is_reported_at_two_seconds_and_never_before() {
        let early = CaptureFacts {
            pcm_seen: false,
            nonzero_seen: false,
            quiet_ms: NO_PCM_MS - 1,
        };
        assert_eq!(capture_fault(early), None);
        let late = CaptureFacts {
            quiet_ms: NO_PCM_MS,
            ..early
        };
        assert_eq!(capture_fault(late), Some(CaptureFault::NoPcm));
    }

    #[test]
    fn quiet_audio_is_zeros_or_low_signal_after_five_seconds() {
        let zeros = CaptureFacts {
            pcm_seen: true,
            nonzero_seen: false,
            quiet_ms: QUIET_MS,
        };
        assert_eq!(capture_fault(zeros), Some(CaptureFault::Zeros));
        let low = CaptureFacts {
            nonzero_seen: true,
            ..zeros
        };
        assert_eq!(capture_fault(low), Some(CaptureFault::LowSignal));
        let shorter = CaptureFacts {
            quiet_ms: QUIET_MS - 1,
            ..zeros
        };
        assert_eq!(capture_fault(shorter), None, "a hint waits five seconds");
    }

    #[test]
    fn an_utterance_is_dropped_capped_empty_or_an_engine_failure() {
        assert_eq!(
            utterance_fault(true, &Ok("open it".into())),
            Some(CaptureFault::Dropped),
            "a capped utterance is never acted on"
        );
        assert_eq!(
            utterance_fault(false, &Ok("   ".into())),
            Some(CaptureFault::EmptyTranscript)
        );
        assert_eq!(
            utterance_fault(false, &Err("engine".into())),
            Some(CaptureFault::EngineFailure)
        );
        assert_eq!(utterance_fault(false, &Ok("scroll down".into())), None);
    }

    #[test]
    fn every_fault_has_one_plain_sentence() {
        for fault in [
            CaptureFault::NoPcm,
            CaptureFault::Zeros,
            CaptureFault::LowSignal,
            CaptureFault::Dropped,
            CaptureFault::EmptyTranscript,
            CaptureFault::EngineFailure,
        ] {
            let text = fault_text(fault);
            assert!(text.ends_with('.'), "{text}");
            assert!(!text.contains('\n'), "{text}");
        }
    }
}

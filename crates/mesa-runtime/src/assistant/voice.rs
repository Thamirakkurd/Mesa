//! Push-to-talk voice for the Planner backend.
//!
//! The floating dock's mic button is a toggle: the first tap starts recording
//! 16 kHz mono PCM16 through the host `AssistantAudioShim` (which lives inside
//! `MesaService`, so it keeps working over any other app and on ROMs whose
//! `SpeechRecognizer` dies in the background), the second tap stops and
//! transcribes. Once speech was detected, 1.5 s of silence also ends the
//! recording, so the user does not have to tap again.
//!
//! Every failure is surfaced: a missing permission, an empty recording or a
//! failed transcription becomes an explicit `Voice error: <reason>` transcript
//! and the dock returns to `Ready` instead of pretending something happened.

use std::time::{Duration, Instant};

/// Silence that ends a recording once speech was heard.
pub const ENDPOINT_SILENCE: Duration = Duration::from_millis(1500);

/// Longest recording kept, so a forgotten open mic cannot grow without bound.
pub const MAX_RECORDING: Duration = Duration::from_secs(60);

/// Shortest recording worth transcribing.
pub const MIN_RECORDING: Duration = Duration::from_millis(300);

/// A 20 ms frame of 16 kHz mono PCM16 is 320 samples (640 bytes).
pub const FRAME_BYTES: usize = 640;

/// Mean absolute amplitude (of 32768) above which a frame counts as speech.
const VOICED_LEVEL: f32 = 0.02;

/// One PCM16 frame carries speech: loud enough, and not a dead line.
pub fn is_voiced_pcm16(pcm: &[u8]) -> bool {
    if pcm.len() < 2 {
        return false;
    }
    let samples = pcm.chunks_exact(2).map(|pair| {
        let sample = i16::from_le_bytes([pair[0], pair[1]]) as f32;
        sample.abs()
    });
    let mut count = 0u32;
    let mut total = 0f32;
    for amplitude in samples {
        total += amplitude;
        count += 1;
    }
    if count == 0 {
        return false;
    }
    (total / count as f32) / 32768.0 >= VOICED_LEVEL
}

/// The first spoken word is a stop command ("stop", "cancel that", ...).
pub fn is_spoken_stop(text: &str) -> bool {
    const STOPS: &[&str] = &[
        "stop",
        "cancel",
        "abort",
        "halt",
        "stop that",
        "stop it",
        "cancel that",
        "never mind",
        "nevermind",
        "forget it",
    ];
    let normalized = normalize_words(text);
    STOPS.contains(&normalized.as_str())
}

/// Lowercase, strip punctuation, collapse whitespace.
fn normalize_words(text: &str) -> String {
    let cleaned: String = text
        .chars()
        .map(|c| if c.is_alphanumeric() { c } else { ' ' })
        .collect();
    cleaned
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_ascii_lowercase()
}

/// One in-flight push-to-talk recording.
#[derive(Debug, Default)]
pub struct VoiceCapture {
    /// Raw little-endian PCM16 at 16 kHz mono.
    pub pcm: Vec<u8>,
    /// When recording started.
    pub started: Option<Instant>,
    /// Last frame that carried speech.
    pub last_voiced: Option<Instant>,
    /// Whether any speech was heard yet.
    pub voiced: bool,
}

impl VoiceCapture {
    /// Append one frame and report whether the recording should end now.
    ///
    /// Ends after [`ENDPOINT_SILENCE`] of silence once speech was detected, or
    /// at [`MAX_RECORDING`] regardless, so a forgotten mic cannot run forever.
    pub fn push(&mut self, frame: &[u8], now: Instant) -> bool {
        if frame.is_empty() {
            return false;
        }
        if self.started.is_none() {
            self.started = Some(now);
        }
        self.pcm.extend_from_slice(frame);
        if is_voiced_pcm16(frame) {
            self.voiced = true;
            self.last_voiced = Some(now);
        }
        self.should_end(now)
    }

    /// Whether the recording has run long enough to end on its own.
    pub fn should_end(&self, now: Instant) -> bool {
        let Some(started) = self.started else {
            return false;
        };
        if now.saturating_duration_since(started) >= MAX_RECORDING {
            return true;
        }
        match self.last_voiced {
            Some(voiced_at) => now.saturating_duration_since(voiced_at) >= ENDPOINT_SILENCE,
            None => false,
        }
    }

    /// How long the recording ran.
    pub fn duration(&self) -> Duration {
        self.started
            .map(|started| started.elapsed())
            .unwrap_or_default()
    }

    /// Whether the recording holds anything worth transcribing.
    pub fn is_usable(&self) -> bool {
        self.voiced && !self.pcm.is_empty() && self.duration() >= MIN_RECORDING
    }

    /// Wrap the PCM as a 16 kHz mono PCM16 WAV file for the transcriber.
    pub fn to_wav(&self) -> Vec<u8> {
        wav_from_pcm16(&self.pcm)
    }
}

/// Wrap raw PCM16 mono at 16 kHz into a RIFF/WAVE container.
pub fn wav_from_pcm16(pcm: &[u8]) -> Vec<u8> {
    const SAMPLE_RATE: u32 = 16_000;
    const CHANNELS: u16 = 1;
    const BITS: u16 = 16;
    let block_align = CHANNELS * BITS / 8;
    let byte_rate = SAMPLE_RATE * u32::from(block_align);
    let data_len = pcm.len() as u32;
    let mut wav = Vec::with_capacity(44 + pcm.len());
    wav.extend_from_slice(b"RIFF");
    wav.extend_from_slice(&(36 + data_len).to_le_bytes());
    wav.extend_from_slice(b"WAVEfmt ");
    wav.extend_from_slice(&16u32.to_le_bytes());
    wav.extend_from_slice(&1u16.to_le_bytes()); // PCM
    wav.extend_from_slice(&CHANNELS.to_le_bytes());
    wav.extend_from_slice(&SAMPLE_RATE.to_le_bytes());
    wav.extend_from_slice(&byte_rate.to_le_bytes());
    wav.extend_from_slice(&block_align.to_le_bytes());
    wav.extend_from_slice(&BITS.to_le_bytes());
    wav.extend_from_slice(b"data");
    wav.extend_from_slice(&data_len.to_le_bytes());
    wav.extend_from_slice(pcm);
    wav
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `count` samples alternating between silence and `amplitude`.
    fn pcm(samples: usize, amplitude: i16) -> Vec<u8> {
        (0..samples)
            .flat_map(|i| {
                let value = if i % 2 == 0 { amplitude } else { -amplitude };
                value.to_le_bytes()
            })
            .collect()
    }

    #[test]
    fn silence_is_not_voiced() {
        assert!(!is_voiced_pcm16(&[]));
        assert!(!is_voiced_pcm16(&[0, 0]));
        assert!(!is_voiced_pcm16(&pcm(320, 0)));
        assert!(!is_voiced_pcm16(&pcm(320, 100)));
    }

    #[test]
    fn speech_level_is_voiced() {
        assert!(is_voiced_pcm16(&pcm(320, 4000)));
        assert!(is_voiced_pcm16(&pcm(320, 20000)));
    }

    #[test]
    fn capture_endpoints_after_silence_once_voiced() {
        let start = Instant::now();
        let mut capture = VoiceCapture::default();
        // Speech, then silence: ends 1.5 s after the last voiced frame.
        assert!(!capture.push(&pcm(320, 8000), start));
        assert!(!capture.push(&pcm(320, 0), start + Duration::from_millis(1000)));
        assert!(capture.push(&pcm(320, 0), start + Duration::from_millis(1500)));
        assert!(capture.voiced);
    }

    #[test]
    fn capture_does_not_end_on_silence_before_speech() {
        let start = Instant::now();
        let mut capture = VoiceCapture::default();
        for ms in [0u64, 500, 1500, 3000] {
            assert!(!capture.push(&pcm(320, 0), start + Duration::from_millis(ms)));
        }
        assert!(!capture.voiced);
    }

    #[test]
    fn capture_is_capped() {
        let start = Instant::now();
        let mut capture = VoiceCapture::default();
        capture.push(&pcm(320, 8000), start);
        assert!(capture.push(&pcm(320, 8000), start + MAX_RECORDING));
    }

    #[test]
    fn empty_recording_is_not_usable() {
        let capture = VoiceCapture::default();
        assert!(!capture.is_usable());
    }

    #[test]
    fn wav_header_describes_pcm16_mono_16k() {
        let pcm = pcm(320, 8000);
        let wav = wav_from_pcm16(&pcm);
        assert_eq!(&wav[0..4], b"RIFF");
        assert_eq!(&wav[8..12], b"WAVE");
        assert_eq!(u32::from_le_bytes(wav[24..28].try_into().unwrap()), 16_000);
        assert_eq!(u16::from_le_bytes(wav[22..24].try_into().unwrap()), 1);
        assert_eq!(u16::from_le_bytes(wav[34..36].try_into().unwrap()), 16);
        assert_eq!(
            u32::from_le_bytes(wav[40..44].try_into().unwrap()) as usize,
            pcm.len()
        );
        assert_eq!(wav.len(), 44 + pcm.len());
    }

    #[test]
    fn stop_words_are_recognized() {
        for text in ["stop", "Stop!", "cancel that", "  Never mind. ", "abort"] {
            assert!(is_spoken_stop(text), "{text:?} should be a stop");
        }
        for text in ["open youtube", "stop the music", "", "what is the time"] {
            assert!(!is_spoken_stop(text), "{text:?} should not be a stop");
        }
    }
}

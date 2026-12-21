//! Live voice/vision backend contract.
//!
//! Every backend speaks the same event language, so the agent pumps below do
//! not care whether they are talking to Gemini Live, Gemini Duplex or OpenAI
//! Realtime. Resampling helpers live here too because every backend needs them
//! and they must stay pure (and unit-testable) on the host.

use std::collections::VecDeque;

use super::super::planner::BoxFuture;

/// Sample rate of the microphone stream handed to backends.
pub const MIC_RATE: u32 = 16_000;
/// Sample rate of the speaker stream handed back to Android.
pub const OUT_RATE: u32 = 24_000;

/// Everything a backend can tell the agent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LiveEvent {
    /// User speech recognised from the microphone.
    TranscriptIn {
        text: String,
        final_turn: bool,
    },
    /// Model speech text (what it said, not the audio).
    TranscriptOut {
        text: String,
    },
    /// Model speech audio, 24 kHz PCM16 mono.
    AudioOut {
        pcm_24k: Vec<u8>,
    },
    /// The model wants a tool run.
    ToolCall {
        call_id: String,
        name: String,
        args: String,
    },
    /// The model withdrew tool calls.
    ToolCancel {
        ids: Vec<String>,
    },
    /// Voice activity changed; `active` means the user is speaking.
    Activity {
        active: bool,
    },
    /// Barge-in: the model was cut off.
    Interrupted,
    /// The model finished its turn.
    TurnComplete,
    Error(String),
    Closed,
}

/// Name, capabilities and transport of one live backend.
pub trait LiveBackend: Send {
    fn name(&self) -> &'static str;
    /// Maximum frames per second accepted.
    fn max_fps(&self) -> f32;
    /// Whether audio can flow both ways at once.
    fn full_duplex(&self) -> bool;
    /// Whether this backend prefers cropped regions over full frames.
    fn prefers_crops(&self) -> bool;
    fn connect(&mut self) -> BoxFuture<'_, Result<(), String>>;
    fn send_audio(&mut self, pcm_16k: Vec<u8>) -> BoxFuture<'_, Result<(), String>>;
    fn send_frame(
        &mut self,
        jpeg: Vec<u8>,
        width: u32,
        height: u32,
    ) -> BoxFuture<'_, Result<(), String>>;
    fn send_text(&mut self, text: String) -> BoxFuture<'_, Result<(), String>>;
    fn send_tool_result(
        &mut self,
        call_id: String,
        output: String,
    ) -> BoxFuture<'_, Result<(), String>>;
    /// Drain the events received since the last call.
    fn take_events(&mut self) -> Vec<LiveEvent>;
    fn close(&mut self) -> BoxFuture<'_, ()>;
}

/// Resample mono PCM16 with linear interpolation.
pub fn resample_pcm16_mono(pcm: &[u8], src_rate: u32, dst_rate: u32) -> Vec<u8> {
    if src_rate == 0 || dst_rate == 0 || pcm.len() < 4 {
        return Vec::new();
    }
    let samples: Vec<i16> = pcm
        .chunks_exact(2)
        .map(|pair| i16::from_le_bytes([pair[0], pair[1]]))
        .collect();
    if samples.is_empty() {
        return Vec::new();
    }
    if src_rate == dst_rate {
        return pcm[..samples.len() * 2].to_vec();
    }
    let ratio = src_rate as f64 / dst_rate as f64;
    let out_len = ((samples.len() as f64) / ratio).floor().max(1.0) as usize;
    let mut out = Vec::with_capacity(out_len * 2);
    for index in 0..out_len {
        let position = index as f64 * ratio;
        let left = position.floor() as usize;
        let frac = position - left as f64;
        let a = samples[left.min(samples.len() - 1)] as f64;
        let b = samples[(left + 1).min(samples.len() - 1)] as f64;
        let value = (a + (b - a) * frac).round().clamp(-32768.0, 32767.0) as i16;
        out.extend_from_slice(&value.to_le_bytes());
    }
    out
}

/// Whether a PCM16 buffer contains speech rather than silence.
///
/// Uses RMS over the whole buffer against `threshold` (in sample units).
pub fn is_voiced_pcm16(pcm: &[u8], threshold: u32) -> bool {
    let samples: Vec<i32> = pcm
        .chunks_exact(2)
        .map(|pair| i32::from(i16::from_le_bytes([pair[0], pair[1]])))
        .collect();
    if samples.is_empty() {
        return false;
    }
    let energy: f64 = samples
        .iter()
        .map(|sample| (*sample as f64) * (*sample as f64))
        .sum::<f64>()
        / samples.len() as f64;
    energy.sqrt() >= threshold as f64
}

/// Silence buffer used by keepalives: `millis` of 16 kHz PCM16 mono.
pub fn silence_16k(millis: u32) -> Vec<u8> {
    vec![0u8; (MIC_RATE as usize / 1000 * millis as usize) * 2]
}

/// Base64 encode without pulling a dependency (standard alphabet, padded).
pub fn base64_encode(data: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let b0 = u32::from(chunk[0]);
        let b1 = u32::from(*chunk.get(1).unwrap_or(&0));
        let b2 = u32::from(*chunk.get(2).unwrap_or(&0));
        let triple = (b0 << 16) | (b1 << 8) | b2;
        out.push(ALPHABET[(triple >> 18) as usize & 63] as char);
        out.push(ALPHABET[(triple >> 12) as usize & 63] as char);
        out.push(if chunk.len() > 1 {
            ALPHABET[(triple >> 6) as usize & 63] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            ALPHABET[triple as usize & 63] as char
        } else {
            '='
        });
    }
    out
}

/// Base64 decode (standard alphabet, padding optional). `None` on bad input.
pub fn base64_decode(text: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(text.len() / 4 * 3);
    let mut acc: u32 = 0;
    let mut bits = 0u32;
    for c in text.bytes() {
        let value = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            b'=' | b'\n' | b'\r' => continue,
            _ => return None,
        };
        acc = (acc << 6) | u32::from(value);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
        }
    }
    Some(out)
}

/// Bounded queue of pending socket messages.
///
/// Backends push frames while the socket may be closed or reconnecting; the
/// writer pump drains them. Overflow drops the OLDEST frame (audio is worthless
/// once it is stale) and never grows without bound.
#[derive(Debug)]
pub struct Outbox<T> {
    items: VecDeque<T>,
    cap: usize,
    dropped: u64,
}

impl<T> Outbox<T> {
    pub fn new(cap: usize) -> Self {
        Self {
            items: VecDeque::new(),
            cap: cap.max(1),
            dropped: 0,
        }
    }

    pub fn push(&mut self, item: T) {
        if self.items.len() >= self.cap {
            self.items.pop_front();
            self.dropped += 1;
        }
        self.items.push_back(item);
    }

    pub fn pop(&mut self) -> Option<T> {
        self.items.pop_front()
    }

    pub fn len(&self) -> usize {
        self.items.len()
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    pub fn dropped(&self) -> u64 {
        self.dropped
    }

    /// Discard everything (barge-in, stop).
    pub fn clear(&mut self) {
        self.items.clear();
    }
}

// A boxed backend is a backend: the factory returns `Box<dyn LiveBackend>`
// and the session's generic `LiveSession::spawn` takes it as-is.
impl LiveBackend for Box<dyn LiveBackend> {
    fn name(&self) -> &'static str {
        self.as_ref().name()
    }

    fn max_fps(&self) -> f32 {
        self.as_ref().max_fps()
    }

    fn full_duplex(&self) -> bool {
        self.as_ref().full_duplex()
    }

    fn prefers_crops(&self) -> bool {
        self.as_ref().prefers_crops()
    }

    fn connect(&mut self) -> BoxFuture<'_, Result<(), String>> {
        self.as_mut().connect()
    }

    fn send_audio(&mut self, pcm_16k: Vec<u8>) -> BoxFuture<'_, Result<(), String>> {
        self.as_mut().send_audio(pcm_16k)
    }

    fn send_frame(
        &mut self,
        jpeg: Vec<u8>,
        width: u32,
        height: u32,
    ) -> BoxFuture<'_, Result<(), String>> {
        self.as_mut().send_frame(jpeg, width, height)
    }

    fn send_text(&mut self, text: String) -> BoxFuture<'_, Result<(), String>> {
        self.as_mut().send_text(text)
    }

    fn send_tool_result(
        &mut self,
        call_id: String,
        output: String,
    ) -> BoxFuture<'_, Result<(), String>> {
        self.as_mut().send_tool_result(call_id, output)
    }

    fn take_events(&mut self) -> Vec<LiveEvent> {
        self.as_mut().take_events()
    }

    fn close(&mut self) -> BoxFuture<'_, ()> {
        self.as_mut().close()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pcm(samples: &[i16]) -> Vec<u8> {
        samples.iter().flat_map(|s| s.to_le_bytes()).collect()
    }

    #[test]
    fn resampling_changes_length_proportionally() {
        let input = pcm(&[1000; 160]);
        let up = resample_pcm16_mono(&input, MIC_RATE, OUT_RATE);
        assert_eq!(up.len() / 2, 240, "16k -> 24k is 1.5x");
        let down = resample_pcm16_mono(&up, OUT_RATE, MIC_RATE);
        assert_eq!(down.len() / 2, 160);
        assert_eq!(resample_pcm16_mono(&input, MIC_RATE, MIC_RATE), input);
    }

    #[test]
    fn resampling_degenerate_inputs() {
        assert!(resample_pcm16_mono(&[], MIC_RATE, OUT_RATE).is_empty());
        assert!(resample_pcm16_mono(&[1, 2], MIC_RATE, OUT_RATE).is_empty());
        assert!(resample_pcm16_mono(&pcm(&[1, 2]), 0, OUT_RATE).is_empty());
    }

    #[test]
    fn resampling_preserves_a_tone() {
        // A constant signal must stay constant (linear interpolation of equals).
        let input = pcm(&[5000; 64]);
        let out = resample_pcm16_mono(&input, MIC_RATE, OUT_RATE);
        let samples: Vec<i16> = out
            .chunks_exact(2)
            .map(|p| i16::from_le_bytes([p[0], p[1]]))
            .collect();
        assert!(samples.iter().all(|s| *s == 5000));
    }

    #[test]
    fn voicing_detects_silence_and_speech() {
        assert!(!is_voiced_pcm16(&pcm(&[0; 320]), 300));
        assert!(!is_voiced_pcm16(&[], 300));
        assert!(is_voiced_pcm16(&pcm(&[4000; 320]), 300));
        // Alternating sign still has energy.
        let alternating: Vec<i16> = (0..320)
            .map(|i| if i % 2 == 0 { 3000 } else { -3000 })
            .collect();
        assert!(is_voiced_pcm16(&pcm(&alternating), 300));
    }

    #[test]
    fn silence_has_the_requested_duration() {
        assert_eq!(silence_16k(100).len(), 3200, "100ms at 16kHz PCM16");
        assert!(silence_16k(100).iter().all(|b| *b == 0));
    }

    #[test]
    fn base64_matches_known_vectors() {
        assert_eq!(base64_encode(b""), "");
        assert_eq!(base64_encode(b"f"), "Zg==");
        assert_eq!(base64_encode(b"fo"), "Zm8=");
        assert_eq!(base64_encode(b"foo"), "Zm9v");
        assert_eq!(base64_encode(b"foobar"), "Zm9vYmFy");
        assert_eq!(base64_encode(&[0u8, 0, 0]), "AAAA");
        assert_eq!(base64_encode(&[255u8, 255, 255]), "////");
    }

    #[test]
    fn base64_decodes_what_it_encodes() {
        for data in [
            &b""[..],
            b"f",
            b"fo",
            b"foo",
            b"foobar",
            &[0u8, 255, 128, 7],
        ] {
            let encoded = base64_encode(data);
            assert_eq!(base64_decode(&encoded).expect("decodes"), data, "{encoded}");
        }
        assert_eq!(base64_decode("Zm9vYmFy").expect("decodes"), b"foobar");
        assert!(base64_decode("not base64!").is_none());
    }

    #[test]
    fn outbox_drops_the_oldest_and_stays_bounded() {
        let mut outbox = Outbox::new(2);
        outbox.push(1);
        outbox.push(2);
        outbox.push(3);
        assert_eq!(outbox.len(), 2);
        assert_eq!(outbox.dropped(), 1);
        assert_eq!(outbox.pop(), Some(2), "the newest frames survive");
        assert_eq!(outbox.pop(), Some(3));
        assert_eq!(outbox.pop(), None);
        assert!(outbox.is_empty());
    }

    #[test]
    fn outbox_clear_discards_everything() {
        let mut outbox = Outbox::new(4);
        outbox.push("a");
        outbox.push("b");
        outbox.clear();
        assert!(outbox.is_empty());
        assert_eq!(outbox.pop(), None);
    }
}

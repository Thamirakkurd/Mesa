//! Sound as the live services want it: base64 of 16-bit mono samples.

use base64::engine::general_purpose::STANDARD;
use base64::Engine as _;

/// Samples per second from the microphone.
pub const MIC_RATE: u32 = 16_000;
/// Samples per second for the speaker.
pub const SPEAKER_RATE: u32 = 24_000;

pub fn encode(bytes: &[u8]) -> String {
    STANDARD.encode(bytes)
}

/// `None` for anything that is not base64.
pub fn decode(text: &str) -> Option<Vec<u8>> {
    STANDARD.decode(text).ok()
}

/// How long this much sound plays, in milliseconds.
pub fn millis(bytes: usize, rate: u32) -> u64 {
    bytes as u64 / 2 * 1000 / u64::from(rate.max(1))
}

/// Silence for a service that must never stop hearing something.
pub fn silence(millis: u64) -> Vec<u8> {
    vec![0; (u64::from(MIC_RATE) * millis / 1000 * 2) as usize]
}

/// Change the sample rate with straight lines between samples.
pub fn resample(pcm: &[u8], from: u32, to: u32) -> Vec<u8> {
    let samples: Vec<f64> = pcm
        .chunks_exact(2)
        .map(|pair| f64::from(i16::from_le_bytes([pair[0], pair[1]])))
        .collect();
    let Some(&last) = samples.last() else {
        return Vec::new();
    };
    if from == 0 || to == 0 {
        return Vec::new();
    }
    if from == to {
        return pcm[..samples.len() * 2].to_vec();
    }
    let step = f64::from(from) / f64::from(to);
    let count = (samples.len() as f64 / step) as usize;
    let mut out = Vec::with_capacity(count * 2);
    for index in 0..count {
        let position = index as f64 * step;
        let left = position as usize;
        let a = samples.get(left).copied().unwrap_or(last);
        let b = samples.get(left + 1).copied().unwrap_or(last);
        let value = a + (b - a) * position.fract();
        out.extend_from_slice(&(value.round() as i16).to_le_bytes());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pcm(samples: &[i16]) -> Vec<u8> {
        samples.iter().flat_map(|s| s.to_le_bytes()).collect()
    }

    #[test]
    fn resampling_keeps_length_and_level() {
        let input = pcm(&[1000; 160]);
        let up = resample(&input, MIC_RATE, SPEAKER_RATE);
        assert_eq!(up, pcm(&[1000; 240]));
        assert_eq!(resample(&up, SPEAKER_RATE, MIC_RATE), input);
        assert_eq!(resample(&input, MIC_RATE, MIC_RATE), input);
        assert!(resample(&[], MIC_RATE, SPEAKER_RATE).is_empty());
        assert!(resample(&input, 0, SPEAKER_RATE).is_empty());
    }

    #[test]
    fn durations_are_right() {
        assert_eq!(silence(100).len(), 3200);
        assert_eq!(millis(3200, MIC_RATE), 100);
        assert_eq!(millis(48_000, SPEAKER_RATE), 1000);
        assert_eq!(decode(&encode(&[0, 255, 7])), Some(vec![0, 255, 7]));
        assert_eq!(decode("not base64!"), None);
    }
}

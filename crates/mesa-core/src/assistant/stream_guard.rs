//! Streaming guard for model deltas.
//!
//! Some providers resend or reorder deltas (retries, offset rewinds). The guard
//! reconstructs a single monotonic text stream from them and refuses to emit
//! anything once two chunks disagree about the same bytes.

use std::collections::BTreeMap;

/// One delta as received from a provider.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeltaChunk {
    pub text: String,
    pub offset: usize,
    pub attempt: u32,
}

/// How many out-of-order chunks we are willing to buffer.
const MAX_PENDING: usize = 256;

/// Reassembles provider deltas into one ordered stream.
#[derive(Debug, Default)]
pub struct StreamGuard {
    emitted: String,
    attempt: u32,
    got: String,
    pending: BTreeMap<usize, String>,
    /// Set once the stream can no longer be trusted.
    pub diverged: Option<String>,
}

impl StreamGuard {
    pub fn new() -> Self {
        Self::default()
    }

    /// Everything emitted so far.
    pub fn emitted(&self) -> &str {
        &self.emitted
    }

    /// Feed plain (already ordered) text.
    pub fn feed_plain(&mut self, chunk: &str) -> String {
        if self.diverged.is_some() {
            return String::new();
        }
        self.emitted.push_str(chunk);
        chunk.to_owned()
    }

    /// Feed an offset-addressed delta.
    pub fn feed_delta(&mut self, chunk: DeltaChunk) -> String {
        if self.diverged.is_some() {
            return String::new();
        }
        let offset = chunk.offset;
        let end = offset + chunk.text.len();
        // Already covered by what we emitted: drop exact duplicates, but a
        // retry that disagrees about the same bytes is a divergence.
        if offset < self.emitted.len() {
            let existing = self.covered(offset, end);
            if existing == chunk.text {
                return String::new();
            }
            self.diverged = Some(format!(
                "retry {} rewrote bytes at {offset}: {:?} != {:?}",
                chunk.attempt, existing, chunk.text
            ));
            return String::new();
        }
        if chunk.attempt < self.attempt {
            self.diverged = Some(format!(
                "stale attempt {} after {}",
                chunk.attempt, self.attempt
            ));
            return String::new();
        }
        self.attempt = self.attempt.max(chunk.attempt);
        if offset > self.emitted.len() {
            // Out of order: buffer until the gap is filled.
            if self.pending.len() >= MAX_PENDING && !self.pending.contains_key(&offset) {
                self.diverged = Some(format!("more than {MAX_PENDING} chunks waiting for a gap"));
                return String::new();
            }
            if let Some(existing) = self.pending.get(&offset) {
                if *existing != chunk.text {
                    self.diverged = Some(format!("conflicting chunk at {offset}"));
                }
                return String::new();
            }
            self.pending.insert(offset, chunk.text);
            return String::new();
        }
        self.got.push_str(&chunk.text);
        let mut out = self.drain_contiguous();
        out.push_str(&self.drain_pending());
        out
    }

    /// What was emitted there. Empty if the range cuts a character in half, which
    /// only happens when a retry sends other text.
    fn covered(&self, start: usize, end: usize) -> &str {
        let end = self.emitted.len().min(end);
        self.emitted.get(start..end).unwrap_or_default()
    }

    fn drain_contiguous(&mut self) -> String {
        self.emitted.push_str(&self.got);
        std::mem::take(&mut self.got)
    }

    fn drain_pending(&mut self) -> String {
        let mut out = String::new();
        while let Some(entry) = self.pending.first_entry() {
            let offset = *entry.key();
            if offset > self.emitted.len() {
                break;
            }
            let text = entry.remove();
            if offset < self.emitted.len() {
                let existing = self.covered(offset, offset + text.len());
                if existing != text {
                    self.diverged = Some(format!("conflicting buffered chunk at {offset}"));
                    break;
                }
                continue;
            }
            self.emitted.push_str(&text);
            out.push_str(&text);
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn delta(text: &str, offset: usize, attempt: u32) -> DeltaChunk {
        DeltaChunk {
            text: text.to_owned(),
            offset,
            attempt,
        }
    }

    #[test]
    fn ordered_deltas_stream_through() {
        let mut guard = StreamGuard::new();
        assert_eq!(guard.feed_delta(delta("tap ", 0, 0)), "tap ");
        assert_eq!(guard.feed_delta(delta("10 20", 4, 0)), "10 20");
        assert_eq!(guard.emitted(), "tap 10 20");
        assert_eq!(guard.diverged, None);
    }

    #[test]
    fn out_of_order_deltas_are_buffered_until_the_gap_fills() {
        let mut guard = StreamGuard::new();
        assert_eq!(guard.feed_delta(delta("world", 6, 0)), "");
        assert_eq!(guard.feed_delta(delta("hello ", 0, 0)), "hello world");
        assert_eq!(guard.emitted(), "hello world");
    }

    #[test]
    fn exact_duplicates_are_dropped() {
        let mut guard = StreamGuard::new();
        guard.feed_delta(delta("abc", 0, 0));
        assert_eq!(guard.feed_delta(delta("abc", 0, 0)), "");
        assert_eq!(guard.emitted(), "abc");
        assert_eq!(guard.diverged, None);
    }

    #[test]
    fn conflicting_retry_diverges() {
        let mut guard = StreamGuard::new();
        guard.feed_delta(delta("send", 0, 0));
        assert_eq!(guard.feed_delta(delta("SEND", 0, 1)), "");
        let reason = guard.diverged.expect("diverged");
        assert!(reason.contains("rewrote bytes"), "{reason}");
    }

    #[test]
    fn stale_attempt_diverges() {
        let mut guard = StreamGuard::new();
        guard.feed_delta(delta("a", 0, 3));
        assert_eq!(guard.feed_delta(delta("b", 1, 1)), "");
        assert!(guard.diverged.is_some());
        // Once diverged, nothing more is emitted.
        assert_eq!(guard.feed_delta(delta("c", 2, 3)), "");
        assert_eq!(guard.emitted(), "a");
    }

    #[test]
    fn plain_feed_appends() {
        let mut guard = StreamGuard::new();
        assert_eq!(guard.feed_plain("one "), "one ");
        assert_eq!(guard.feed_plain("two"), "two");
        assert_eq!(guard.emitted(), "one two");
    }

    #[test]
    fn a_retry_that_cuts_a_letter_in_half_is_no_crash() {
        let mut guard = StreamGuard::new();
        assert_eq!(guard.feed_delta(delta("سڵاو", 0, 0)), "سڵاو");
        assert_eq!(guard.feed_delta(delta("abc", 0, 1)), "");
        assert!(guard.diverged.is_some());
    }
}

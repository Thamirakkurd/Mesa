//! Bounded byte ring that distinguishes sent from not-yet-ACKed bytes.

use std::collections::VecDeque;

/// `cap` bytes total; `unsent` bytes at the tail are awaiting client credits.
#[derive(Debug)]
pub struct PtyRing {
    buf: VecDeque<u8>,
    cap: usize,
    unsent: usize,
}

impl PtyRing {
    pub fn new(cap: usize) -> Self {
        Self {
            buf: VecDeque::new(),
            cap,
            unsent: 0,
        }
    }

    /// Capacity available before unread bytes would be evicted.
    pub fn can_write(&self, n: usize) -> bool {
        self.unsent.saturating_add(n) <= self.cap
    }

    /// Append bytes, evicting only already-sent bytes from the front.
    pub fn write(&mut self, bytes: &[u8]) {
        let overflow = self
            .buf
            .len()
            .saturating_add(bytes.len())
            .saturating_sub(self.cap);
        if overflow > 0 {
            let sent = self.buf.len() - self.unsent;
            for _ in 0..overflow.min(sent) {
                self.buf.pop_front();
            }
        }
        self.buf.extend(bytes);
        self.unsent += bytes.len();
    }

    /// Remove and return up to `max` unsent bytes, oldest first.
    pub fn take_unsent(&mut self, max: usize) -> Vec<u8> {
        let n = max.min(self.unsent);
        if n == 0 {
            return Vec::new();
        }
        let start = self.buf.len() - self.unsent;
        let taken: Vec<u8> = self.buf.range(start..start + n).copied().collect();
        self.unsent -= n;
        taken
    }

    /// Last `max` bytes of sent history only; never exposes pending bytes.
    pub fn replay_tail(&self, max: usize) -> Vec<u8> {
        let sent = self.buf.len() - self.unsent;
        self.buf
            .range(sent.saturating_sub(max)..sent)
            .copied()
            .collect()
    }

    pub fn unsent(&self) -> usize {
        self.unsent
    }

    /// Discard all buffered history and pending bytes.
    pub fn clear(&mut self) {
        self.buf.clear();
        self.unsent = 0;
    }
}

#[cfg(test)]
mod tests {
    use super::PtyRing;

    #[test]
    fn can_write_tracks_pending_bytes() {
        let mut ring = PtyRing::new(10);
        assert!(ring.can_write(10));
        ring.write(&[0; 6]);
        assert!(ring.can_write(4));
        assert!(!ring.can_write(5));
    }

    #[test]
    fn take_unsent_keeps_sent_history_for_replay() {
        let mut ring = PtyRing::new(16);
        ring.write(b"abcdefgh");
        assert_eq!(ring.take_unsent(3), b"abc".to_vec());
        assert_eq!(ring.unsent(), 5);
        assert_eq!(ring.replay_tail(16), b"abc".to_vec());
        assert_eq!(ring.replay_tail(2), b"bc".to_vec());
    }

    #[test]
    fn write_evicts_only_sent_bytes() {
        let mut ring = PtyRing::new(8);
        ring.write(b"abcdef");
        ring.take_unsent(2);
        ring.write(b"ghij");
        assert_eq!(ring.unsent(), 8);
        assert_eq!(ring.take_unsent(8), b"cdefghij".to_vec());
    }
}

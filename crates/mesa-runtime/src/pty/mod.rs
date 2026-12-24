//! Bounded PTY stream state: credit drain and replay.

pub mod credits;
pub mod ring;

use credits::CreditWindow;
use ring::PtyRing;

use crate::config::{PTY_CREDIT_WINDOW, PTY_MAX_CHUNK, PTY_REPLAY_TAIL, PTY_RING_CAPACITY};

/// All PTY state is owned by the single session actor; no locks needed.
#[derive(Debug)]
pub struct PtyState {
    pub ring: PtyRing,
    pub credits: CreditWindow,
    pub stream_id: u32,
}

impl PtyState {
    pub fn new(stream_id: u32) -> Self {
        Self {
            ring: PtyRing::new(PTY_RING_CAPACITY),
            credits: CreditWindow::new(PTY_CREDIT_WINDOW),
            stream_id,
        }
    }

    /// Whether bytes wait that the client has room for.
    pub fn can_drain(&self) -> bool {
        self.ring.unsent() > 0 && self.credits.available() > 0
    }

    /// Drain up to `max_chunks` credit-sized payloads from the ring.
    pub fn drain(&mut self, max_chunks: usize) -> Vec<Vec<u8>> {
        let mut chunks = Vec::new();
        for _ in 0..max_chunks {
            let limit = PTY_MAX_CHUNK.min(self.credits.available() as usize);
            if limit == 0 {
                break;
            }
            let chunk = self.ring.take_unsent(limit);
            if chunk.is_empty() {
                break;
            }
            self.credits.on_send(chunk.len());
            chunks.push(chunk);
        }
        chunks
    }

    /// Reset credits and hand the client the last bounded slice of history.
    pub fn reattach(&mut self) -> Vec<u8> {
        self.credits.reset();
        let tail = self.ring.replay_tail(PTY_REPLAY_TAIL);
        self.credits.on_send(tail.len());
        tail
    }

    /// Clear prior stream history and re-arm credits for a freshly spawned shell.
    pub fn reset_for_shell(&mut self, stream_id: u32) {
        self.ring.clear();
        self.credits.reset();
        self.stream_id = stream_id;
    }
}

#[cfg(test)]
mod tests {
    use super::PtyState;
    use crate::config::PTY_CREDIT_WINDOW;

    #[test]
    fn credits_bound_the_unsent_bytes() {
        let mut pty = PtyState::new(7);
        pty.ring
            .write(&vec![b'x'; PTY_CREDIT_WINDOW as usize + 100]);
        let first = pty.drain(8);
        let total: usize = first.iter().map(Vec::len).sum();
        assert_eq!(total, PTY_CREDIT_WINDOW as usize);
        assert!(!pty.can_drain());
        assert!(pty.drain(4).is_empty());
    }

    #[test]
    fn ack_resumes_the_stream() {
        let mut pty = PtyState::new(7);
        pty.ring
            .write(&vec![b'x'; PTY_CREDIT_WINDOW as usize + 100]);
        pty.drain(8);
        pty.credits.on_ack(60);
        assert!(pty.can_drain());
        assert_eq!(pty.drain(4).concat().len(), 60);
        pty.credits.on_ack(PTY_CREDIT_WINDOW);
        assert_eq!(pty.drain(4).concat().len(), 40);
        assert!(!pty.can_drain());
    }

    #[test]
    fn reattach_replays_only_sent_history() {
        let mut pty = PtyState::new(7);
        pty.ring.write(b"seen");
        let sent = pty.drain(4).concat();
        pty.ring.write(b"not yet");
        let tail = pty.reattach();
        assert_eq!((&*sent, &*tail), (&b"seen"[..], &b"seen"[..]));
        assert_eq!(pty.credits.in_flight(), tail.len() as u32);
    }
}

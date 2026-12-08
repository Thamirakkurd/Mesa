//! Bounded PTY stream state: production, credit drain and replay.

pub mod ansi;
pub mod credits;
pub mod ring;

use ansi::AnsiGen;
use credits::CreditWindow;
use ring::PtyRing;

use crate::config::{PTY_CREDIT_WINDOW, PTY_MAX_CHUNK, PTY_REPLAY_TAIL, PTY_RING_CAPACITY};

/// Result of one credit-governed drain of the ring.
#[derive(Debug, Default)]
pub struct DrainOutcome {
    pub chunks: Vec<Vec<u8>>,
    pub newly_paused: bool,
}

/// All PTY state is owned by the single session actor; no locks needed.
#[derive(Debug)]
pub struct PtyState {
    pub ring: PtyRing,
    pub credits: CreditWindow,
    pub gen: AnsiGen,
    pub running: bool,
    pub paused: bool,
    pub stream_id: u32,
}

impl PtyState {
    pub fn new(stream_id: u32) -> Self {
        Self {
            ring: PtyRing::new(PTY_RING_CAPACITY),
            credits: CreditWindow::new(PTY_CREDIT_WINDOW),
            gen: AnsiGen::new(),
            running: false,
            paused: false,
            stream_id,
        }
    }

    /// Generate ANSI bytes into the ring, returning how many were written.
    pub fn produce(&mut self, budget: usize) -> usize {
        let mut written = 0;
        while written < budget {
            let room = PTY_RING_CAPACITY.saturating_sub(self.ring.unsent());
            let want = (budget - written).min(PTY_MAX_CHUNK).min(room);
            if want == 0 || !self.ring.can_write(want) {
                break;
            }
            let mut line = Vec::with_capacity(want.min(128));
            self.gen.next_line(&mut line);
            if line.len() > want {
                line.truncate(want);
            }
            self.ring.write(&line);
            written += line.len();
        }
        written
    }

    /// Drain up to `max_chunks` credit-sized payloads from the ring.
    pub fn drain(&mut self, max_chunks: usize) -> DrainOutcome {
        let was_paused = self.paused;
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
        if self.ring.unsent() > 0 && self.credits.available() == 0 {
            self.paused = true;
        } else if self.credits.available() > 0 {
            self.paused = false;
        }
        DrainOutcome {
            chunks,
            newly_paused: self.paused && !was_paused,
        }
    }

    /// Apply a client ACK and lift the pause when credits are available again.
    pub fn on_ack(&mut self, n: u32) {
        self.credits.on_ack(n);
        if self.credits.available() > 0 {
            self.paused = false;
        }
    }

    /// Reset credits and hand the client the last bounded slice of history.
    pub fn reattach(&mut self) -> Vec<u8> {
        self.credits.reset();
        let tail = self.ring.replay_tail(PTY_REPLAY_TAIL);
        self.credits.on_send(tail.len());
        self.paused = false;
        tail
    }

    /// Clear prior stream history and re-arm credits for a freshly spawned shell.
    pub fn reset_for_shell(&mut self, stream_id: u32) {
        self.ring.clear();
        self.credits.reset();
        self.running = false;
        self.paused = false;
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
        pty.running = true;
        for _ in 0..20 {
            pty.produce(32 * 1024);
        }
        let first = pty.drain(8);
        let total: usize = first.chunks.iter().map(Vec::len).sum();
        assert_eq!(total, PTY_CREDIT_WINDOW as usize);
        assert!(first.newly_paused);
        assert!(pty.paused);
        assert!(pty.drain(4).chunks.is_empty());
    }

    #[test]
    fn ack_resumes_the_stream() {
        let mut pty = PtyState::new(7);
        pty.produce(16 * 1024);
        let first = pty.drain(4);
        assert!(!first.chunks.is_empty());
        let total: usize = first.chunks.iter().map(Vec::len).sum();
        pty.on_ack(total as u32);
        assert!(!pty.paused);
        assert!(pty.drain(4).chunks.is_empty());
    }

    #[test]
    fn reattach_replays_only_sent_history() {
        let mut pty = PtyState::new(7);
        pty.produce(4 * 1024);
        let sent = pty.drain(4).chunks.concat();
        pty.produce(4 * 1024);
        let tail = pty.reattach();
        assert!(!tail.is_empty());
        assert!(sent.ends_with(&tail));
        assert_eq!(pty.credits.in_flight(), tail.len() as u32);
    }
}

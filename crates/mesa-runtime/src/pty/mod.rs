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

    /// Whether the 4 ms PTY timer has work to do.
    ///
    /// Synthetic output can progress while the ring has room, and unsent bytes
    /// can progress while the client has granted credits. Otherwise the timer
    /// sleeps: a quiet shell, a zero-credit backlog and a full flood ring all
    /// wait for an event (shell output, ACK, flood start or reattach), and every
    /// such event re-evaluates this predicate in the actor loop.
    pub fn needs_tick(&self) -> bool {
        let unsent = self.ring.unsent();
        (self.running && unsent < PTY_RING_CAPACITY) || (unsent > 0 && self.credits.available() > 0)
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
    use crate::config::{PTY_CREDIT_WINDOW, PTY_MAX_CHUNK, PTY_PRODUCE_BUDGET, PTY_RING_CAPACITY};

    /// One timer pass as `Session::on_pty_tick` runs it: produce while the
    /// flood is live, then drain up to four chunks. Returns the bytes sent.
    fn timer_pass(pty: &mut PtyState) -> Vec<u8> {
        if pty.running {
            pty.produce(PTY_PRODUCE_BUDGET);
        }
        pty.drain(4).chunks.concat()
    }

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

    /// The predicate alone: a quiet shell is not armed. Polling this value
    /// proves nothing about time, so the simulated-minute claim lives in the
    /// loop tests (`session::loop_tests`), which count real handler calls.
    #[test]
    fn quiet_shell_is_not_armed() {
        let mut pty = PtyState::new(7);
        pty.ring.write(b"prompt$ ");
        let sent = pty.drain(4).chunks.concat();
        pty.on_ack(sent.len() as u32);
        assert!(!pty.needs_tick());
        assert_eq!(sent, b"prompt$ ".to_vec());
    }

    #[test]
    fn backlog_beyond_one_drain_finishes_on_timer_passes_alone() {
        let mut pty = PtyState::new(7);
        let burst: Vec<u8> = (0..6 * PTY_MAX_CHUNK).map(|i| (i % 251) as u8).collect();
        pty.ring.write(&burst);
        let mut sent = pty.drain(4).chunks.concat();
        assert!(pty.needs_tick());
        let mut passes = 0;
        while pty.needs_tick() {
            passes += 1;
            assert!(passes <= 4, "a backlog must drain in bounded passes");
            sent.extend(timer_pass(&mut pty));
        }
        assert_eq!(sent, burst);
        assert_eq!(passes, 1);
    }

    #[test]
    fn zero_credit_backlog_sleeps_until_an_ack_resumes_it() {
        let mut pty = PtyState::new(7);
        let payload = vec![b'z'; PTY_CREDIT_WINDOW as usize + PTY_MAX_CHUNK];
        pty.ring.write(&payload);
        let mut sent = Vec::new();
        while pty.credits.available() > 0 {
            sent.extend(pty.drain(4).chunks.concat());
        }
        assert_eq!(sent.len(), PTY_CREDIT_WINDOW as usize);
        assert!(pty.paused);
        assert!(!pty.needs_tick(), "a stalled backlog must not poll");
        assert!(timer_pass(&mut pty).is_empty());
        pty.on_ack(PTY_MAX_CHUNK as u32);
        assert!(pty.needs_tick());
        sent.extend(timer_pass(&mut pty));
        assert!(!pty.needs_tick());
        assert_eq!(sent, payload);
    }

    #[test]
    fn flood_parks_on_a_full_ring_and_wakes_on_acks() {
        let mut pty = PtyState::new(7);
        pty.running = true;
        let mut passes = 0;
        while pty.needs_tick() {
            passes += 1;
            assert!(passes < 1_000, "a flood with no ACKs must park");
            timer_pass(&mut pty);
        }
        assert_eq!(pty.ring.unsent(), PTY_RING_CAPACITY);
        assert_eq!(pty.credits.available(), 0);
        assert!(pty.paused);
        pty.on_ack(PTY_MAX_CHUNK as u32);
        assert!(pty.needs_tick());
        pty.running = false;
        while pty.needs_tick() {
            let chunk = timer_pass(&mut pty);
            pty.on_ack(chunk.len() as u32);
        }
        assert_eq!(pty.ring.unsent(), 0);
        assert!(!pty.needs_tick());
    }

    #[test]
    fn reattach_with_unsent_bytes_replays_history_then_resumes_the_backlog() {
        let mut pty = PtyState::new(7);
        let history = vec![b'h'; 4 * PTY_MAX_CHUNK];
        pty.ring.write(&history);
        assert_eq!(pty.drain(4).chunks.concat(), history);
        let pending = vec![b'p'; 2 * PTY_MAX_CHUNK];
        pty.ring.write(&pending);
        let tail = pty.reattach();
        assert_eq!(tail, history);
        assert!(pty.needs_tick());
        assert_eq!(timer_pass(&mut pty), pending);
        assert!(!pty.needs_tick());
    }

    #[test]
    fn replacing_the_shell_clears_the_timer_work() {
        let mut pty = PtyState::new(7);
        pty.running = true;
        pty.produce(8 * 1024);
        assert!(pty.needs_tick());
        pty.reset_for_shell(8);
        assert!(!pty.needs_tick());
    }
}

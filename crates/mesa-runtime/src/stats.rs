//! Lock-free telemetry counters shared with the session actor and the pump.

use std::sync::atomic::{AtomicU64, Ordering};

use mesa_proto::StatsTick;

/// Atomic counters; every accessor is safe to call from any thread.
#[derive(Debug, Default)]
pub struct Stats {
    chat_tokens: AtomicU64,
    pty_bytes_sent: AtomicU64,
    pty_pause_count: AtomicU64,
    dropped_stale: AtomicU64,
    dropped_inbound: AtomicU64,
    dropped_outbound: AtomicU64,
    outbound_frames: AtomicU64,
    crash_requests: AtomicU64,
}

impl Stats {
    pub fn chat_tokens(&self) -> u64 {
        self.chat_tokens.load(Ordering::Relaxed)
    }

    pub fn add_chat_tokens(&self, n: u64) {
        self.chat_tokens.fetch_add(n, Ordering::Relaxed);
    }

    pub fn pty_bytes_sent(&self) -> u64 {
        self.pty_bytes_sent.load(Ordering::Relaxed)
    }

    pub fn add_pty_bytes(&self, n: u64) {
        self.pty_bytes_sent.fetch_add(n, Ordering::Relaxed);
    }

    pub fn pty_pause_count(&self) -> u64 {
        self.pty_pause_count.load(Ordering::Relaxed)
    }

    pub fn note_pty_pause(&self) {
        self.pty_pause_count.fetch_add(1, Ordering::Relaxed);
    }

    pub fn dropped_stale(&self) -> u64 {
        self.dropped_stale.load(Ordering::Relaxed)
    }

    pub fn note_dropped_stale(&self) {
        self.dropped_stale.fetch_add(1, Ordering::Relaxed);
    }

    pub fn dropped_inbound(&self) -> u64 {
        self.dropped_inbound.load(Ordering::Relaxed)
    }

    pub fn note_dropped_inbound(&self) {
        self.dropped_inbound.fetch_add(1, Ordering::Relaxed);
    }

    pub fn dropped_outbound(&self) -> u64 {
        self.dropped_outbound.load(Ordering::Relaxed)
    }

    pub fn note_dropped_outbound(&self) {
        self.dropped_outbound.fetch_add(1, Ordering::Relaxed);
    }

    pub fn outbound_frames(&self) -> u64 {
        self.outbound_frames.load(Ordering::Relaxed)
    }

    pub fn note_outbound_frame(&self) {
        self.outbound_frames.fetch_add(1, Ordering::Relaxed);
    }

    pub fn crash_requests(&self) -> u64 {
        self.crash_requests.load(Ordering::Relaxed)
    }

    pub fn note_crash_request(&self) {
        self.crash_requests.fetch_add(1, Ordering::Relaxed);
    }
}

/// Non-rate telemetry supplied by the session actor on every tick.
#[derive(Debug, Default, Clone, Copy)]
pub struct StatsTail {
    pub pty_queue_depth: u32,
    pub pty_in_flight: u32,
    pub pty_window: u32,
    pub outbound_queue_depth: u32,
}

#[derive(Debug, Default, Clone, Copy)]
struct Totals {
    chat_tokens: u64,
    pty_bytes: u64,
}

/// Turns cumulative counters into per-second rates using the previous tick.
#[derive(Debug, Default)]
pub struct RateMeter {
    prev: Totals,
}

impl RateMeter {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn tick(&mut self, stats: &Stats, elapsed_secs: f64, tail: StatsTail) -> StatsTick {
        let now = Totals {
            chat_tokens: stats.chat_tokens(),
            pty_bytes: stats.pty_bytes_sent(),
        };
        let secs = elapsed_secs.max(1e-3);
        let chat = (now.chat_tokens.saturating_sub(self.prev.chat_tokens)) as f64 / secs;
        let pty = (now.pty_bytes.saturating_sub(self.prev.pty_bytes)) as f64 / secs;
        self.prev = now;
        StatsTick {
            chat_tokens_per_sec: chat as u32,
            pty_bytes_per_sec: pty as u64,
            pty_queue_depth: tail.pty_queue_depth,
            pty_in_flight: tail.pty_in_flight,
            pty_window: tail.pty_window,
            pty_pause_count: stats.pty_pause_count(),
            outbound_queue_depth: tail.outbound_queue_depth,
            dropped_stale: stats.dropped_stale(),
            dropped_inbound: stats.dropped_inbound(),
            crash_requests: stats.crash_requests() as u32,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{RateMeter, Stats, StatsTail};

    #[test]
    fn rate_meter_reports_deltas_per_second() {
        let stats = Stats::default();
        stats.add_chat_tokens(50);
        stats.add_pty_bytes(4096);
        let mut meter = RateMeter::new();
        let first = meter.tick(&stats, 0.5, StatsTail::default());
        assert_eq!(first.chat_tokens_per_sec, 100);
        assert_eq!(first.pty_bytes_per_sec, 8192);
        let second = meter.tick(&stats, 0.5, StatsTail::default());
        assert_eq!(second.chat_tokens_per_sec, 0);
        assert_eq!(second.pty_bytes_per_sec, 0);
    }

    #[test]
    fn stats_counters_accumulate_independently() {
        let stats = Stats::default();
        stats.note_dropped_stale();
        stats.note_dropped_stale();
        stats.note_dropped_inbound();
        stats.note_outbound_frame();
        assert_eq!(stats.dropped_stale(), 2);
        assert_eq!(stats.dropped_inbound(), 1);
        assert_eq!(stats.outbound_frames(), 1);
    }
}

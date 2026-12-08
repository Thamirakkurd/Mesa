//! Plain, cloneable telemetry values shared between the refresh loop and the pill.

use mesa_proto::StatsTick;

use crate::bridge::WebMetrics;

#[derive(Debug, Clone, Default)]
pub struct Telemetry {
    pub fps: f64,
    pub msg_per_sec: f64,
    pub mib_per_sec: f64,
    pub credits_kib: u32,
    pub epoch: u64,
    pub latency_ms: f64,
    pub chat_tokens_per_sec: u32,
    pub pty_queue_depth: u32,
    pub pty_pause_count: u64,
    daemon_dropped: u64,
    js_dropped: u64,
}

impl Telemetry {
    /// Fold one daemon telemetry frame into the current reading.
    pub fn apply_stats(&mut self, tick: StatsTick) {
        self.chat_tokens_per_sec = tick.chat_tokens_per_sec;
        self.mib_per_sec = tick.pty_bytes_per_sec as f64 / (1024.0 * 1024.0);
        self.credits_kib = tick.pty_window.saturating_sub(tick.pty_in_flight) / 1024;
        self.pty_queue_depth = tick.pty_queue_depth;
        self.pty_pause_count = tick.pty_pause_count;
        self.daemon_dropped = tick.dropped_stale.saturating_add(tick.dropped_inbound);
    }

    /// Fold the JS-side counters and the chat latency into the reading.
    pub fn refresh_js(&mut self, js: WebMetrics, latency_ms: f64) {
        self.fps = js.fps;
        self.msg_per_sec = js.msg_per_sec;
        self.epoch = js.epoch;
        self.latency_ms = latency_ms;
        self.js_dropped = js.dropped_stale;
        if self.mib_per_sec == 0.0 {
            self.mib_per_sec = js.pty_bytes_per_sec / (1024.0 * 1024.0);
        }
    }

    /// Daemon-stale + daemon-inbound + JS-stale drops.
    pub fn dropped(&self) -> u64 {
        self.daemon_dropped.saturating_add(self.js_dropped)
    }
}

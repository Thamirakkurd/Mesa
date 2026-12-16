//! Quiet-time tracking for live turns.
//!
//! Every reading is a caller-supplied monotonic millisecond value, so tests
//! drive a fake clock and the production clock is a single function
//! ([`monotonic_ms`]). Nothing here ever cancels, retries or reruns work:
//! silence only changes what the UI says.

use std::collections::HashSet;

use mesa_proto::StreamDelta;
use wasm_bindgen::JsCast;

/// Quiet time after which the UI warns that nothing new arrived.
pub const QUIET_WARN_MS: u64 = 90_000;

/// What the last meaningful update was.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum LivePhase {
    /// Turn started or the phase was reset; no output yet.
    #[default]
    Started,
    Text,
    Thinking,
    ToolStarted,
    ToolDone,
}

/// Quiet-time state of one live turn. `last_ms == None` is the unknown
/// state (for example a reattach without runtime timing). Quiet time is the
/// runtime-supplied `carried_ms` (silence measured before this WebView
/// existed) plus local monotonic time since `last_ms`; progress and touches
/// clear the carried part.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LiveClock {
    last_ms: Option<u64>,
    carried_ms: u64,
    /// Whether this turn itself is blocked on a permission prompt.
    waiting: bool,
    phase: LivePhase,
    started: HashSet<String>,
    done: HashSet<String>,
}

impl LiveClock {
    /// A turn that just started: quiet time begins at zero.
    pub fn begin(now_ms: u64) -> Self {
        Self {
            last_ms: Some(now_ms),
            ..Self::default()
        }
    }

    /// Resume from a runtime-measured quiet time (reattach).
    pub fn anchored(now_ms: u64, quiet_ms: u64) -> Self {
        Self {
            last_ms: Some(now_ms),
            carried_ms: quiet_ms,
            ..Self::default()
        }
    }

    /// Record whether this turn's own permission prompt is pending. A real
    /// change (a prompt appeared, or the last one resolved) is a phase
    /// change that restarts quiet time; repeats do nothing.
    pub fn sync_waiting(&mut self, waiting: bool, now_ms: u64) {
        if self.waiting != waiting {
            self.waiting = waiting;
            self.touch(now_ms);
        }
    }

    /// Adopt the pending state without a touch (the runtime's quiet time
    /// already reflects it after a reattach).
    pub fn adopt_waiting(&mut self, waiting: bool) {
        self.waiting = waiting;
    }

    pub fn phase(&self) -> LivePhase {
        self.phase
    }

    /// Milliseconds since the last meaningful update; `None` when unknown.
    pub fn quiet_ms(&self, now_ms: u64) -> Option<u64> {
        self.last_ms
            .map(|last| self.carried_ms.saturating_add(now_ms.saturating_sub(last)))
    }

    /// A genuine phase change (permission answered, retry boundary).
    pub fn touch(&mut self, now_ms: u64) {
        self.last_ms = Some(now_ms);
        self.carried_ms = 0;
        self.phase = LivePhase::Started;
    }

    /// Fold one stream delta. Returns true when it counted as progress;
    /// empty keepalives and duplicate tool events do not.
    pub fn note_delta(&mut self, delta: &StreamDelta, now_ms: u64) -> bool {
        let mut progress = false;
        if !delta.text_delta.is_empty() {
            self.mark(now_ms, LivePhase::Text);
            progress = true;
        } else if !delta.thinking_delta.is_empty() {
            self.mark(now_ms, LivePhase::Thinking);
            progress = true;
        }
        if let Some(call) = &delta.tool_call {
            let fresh = if call.result.is_some() {
                self.done.insert(call.id.clone())
            } else {
                self.started.insert(call.id.clone())
            };
            if fresh {
                let phase = if call.result.is_some() {
                    LivePhase::ToolDone
                } else {
                    LivePhase::ToolStarted
                };
                self.mark(now_ms, phase);
                progress = true;
            }
        }
        progress
    }

    fn mark(&mut self, now_ms: u64, phase: LivePhase) {
        // Never move backwards even if the clock source misbehaves.
        self.last_ms = Some(self.last_ms.map_or(now_ms, |last| last.max(now_ms)));
        self.carried_ms = 0;
        self.phase = phase;
    }
}

/// Monotonic milliseconds from `performance.now()`, falling back to the
/// wall clock (clamped by [`LiveClock`]) when unavailable.
pub fn monotonic_ms() -> u64 {
    let perf = js_sys::Reflect::get(&js_sys::global(), &"performance".into()).ok();
    let now = perf.and_then(|perf| {
        let f = js_sys::Reflect::get(&perf, &"now".into()).ok()?;
        let f: js_sys::Function = f.dyn_into().ok()?;
        f.call0(&perf).ok()?.as_f64()
    });
    now.unwrap_or_else(js_sys::Date::now) as u64
}

/// Whether the page is hidden (backgrounded WebView); unknown counts as
/// visible so the status never freezes by mistake.
pub fn page_hidden() -> bool {
    js_sys::Reflect::get(&js_sys::global(), &"document".into())
        .ok()
        .and_then(|doc| js_sys::Reflect::get(&doc, &"hidden".into()).ok())
        .and_then(|hidden| hidden.as_bool())
        .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use mesa_proto::{StreamDelta, ToolCallDelta};

    use super::{LiveClock, LivePhase, QUIET_WARN_MS};

    fn delta(text: &str, thinking: &str, call: Option<ToolCallDelta>) -> StreamDelta {
        StreamDelta {
            session_id: "s".to_owned(),
            message_id: "m".to_owned(),
            text_delta: text.to_owned(),
            thinking_delta: thinking.to_owned(),
            tool_call: call,
        }
    }

    fn tool(id: &str, done: bool) -> ToolCallDelta {
        ToolCallDelta {
            id: id.to_owned(),
            name: "Read".to_owned(),
            arguments: "{}".to_owned(),
            result: done.then(|| "ok".to_owned()),
            failed: false,
        }
    }

    #[test]
    fn a_turn_starts_at_zero_and_counts_up() {
        let clock = LiveClock::begin(5_000);
        assert_eq!(clock.quiet_ms(5_000), Some(0));
        assert_eq!(clock.quiet_ms(5_000 + QUIET_WARN_MS - 1), Some(89_999));
        assert_eq!(clock.quiet_ms(5_000 + QUIET_WARN_MS), Some(QUIET_WARN_MS));
    }

    #[test]
    fn output_and_real_tool_events_reset_but_noise_does_not() {
        let mut clock = LiveClock::begin(0);
        assert!(!clock.note_delta(&delta("", "", None), 10_000), "keepalive");
        assert_eq!(clock.quiet_ms(10_000), Some(10_000));
        assert!(clock.note_delta(&delta("hi", "", None), 20_000));
        assert_eq!(clock.phase(), LivePhase::Text);
        assert!(clock.note_delta(&delta("", "", Some(tool("a", false))), 30_000));
        assert!(!clock.note_delta(&delta("", "", Some(tool("a", false))), 40_000));
        assert_eq!(clock.quiet_ms(40_000), Some(10_000), "duplicate start");
        assert!(clock.note_delta(&delta("", "", Some(tool("a", true))), 50_000));
        assert!(!clock.note_delta(&delta("", "", Some(tool("a", true))), 60_000));
        assert_eq!(clock.phase(), LivePhase::ToolDone);
        assert_eq!(clock.quiet_ms(60_000), Some(10_000), "replayed result");
    }

    #[test]
    fn overlapping_tools_each_count_once() {
        let mut clock = LiveClock::begin(0);
        assert!(clock.note_delta(&delta("", "", Some(tool("a", false))), 1_000));
        assert!(clock.note_delta(&delta("", "", Some(tool("b", false))), 2_000));
        assert!(clock.note_delta(&delta("", "", Some(tool("b", true))), 3_000));
        assert_eq!(clock.quiet_ms(3_000), Some(0));
    }

    #[test]
    fn thinking_counts_and_progress_recovers_after_silence() {
        let mut clock = LiveClock::begin(0);
        assert_eq!(clock.quiet_ms(95_000), Some(95_000));
        assert!(clock.note_delta(&delta("", "hmm", None), 95_000));
        assert_eq!(clock.phase(), LivePhase::Thinking);
        assert_eq!(clock.quiet_ms(95_500), Some(500));
    }

    #[test]
    fn reattach_anchor_and_unknown_state() {
        let anchored = LiveClock::anchored(100_000, 30_000);
        assert_eq!(anchored.quiet_ms(100_000), Some(30_000));
        assert_eq!(anchored.quiet_ms(110_000), Some(40_000));
        // A new WebView whose performance.now() restarted near zero.
        let fresh = LiveClock::anchored(2_000, 120_000);
        assert_eq!(fresh.quiet_ms(2_000), Some(120_000));
        assert_eq!(fresh.quiet_ms(7_000), Some(125_000));
        let unknown = LiveClock::default();
        assert_eq!(unknown.quiet_ms(1), None);
        let mut unknown = LiveClock::default();
        assert!(unknown.note_delta(&delta("x", "", None), 7_000));
        assert_eq!(unknown.quiet_ms(7_000), Some(0));
    }

    #[test]
    fn touch_is_a_phase_change_and_clock_never_goes_backwards() {
        let mut clock = LiveClock::begin(50_000);
        clock.touch(60_000);
        assert_eq!(clock.phase(), LivePhase::Started);
        assert_eq!(clock.quiet_ms(60_000), Some(0));
        assert_eq!(clock.quiet_ms(10), Some(0), "backwards clock saturates");
        assert!(clock.note_delta(&delta("x", "", None), 1_000));
        assert_eq!(clock.quiet_ms(61_000), Some(1_000), "no rewind");
    }

    #[test]
    fn reattach_threshold_boundary_and_progress_clears_carry() {
        let before = LiveClock::anchored(500, QUIET_WARN_MS - 1);
        assert_eq!(before.quiet_ms(500), Some(89_999));
        let at = LiveClock::anchored(500, QUIET_WARN_MS);
        assert_eq!(at.quiet_ms(500), Some(90_000));
        let mut live = LiveClock::anchored(2_000, 120_000);
        assert!(live.note_delta(&delta("x", "", None), 3_000));
        assert_eq!(live.quiet_ms(3_000), Some(0));
        assert_eq!(live.quiet_ms(4_000), Some(1_000));
        let mut touched = LiveClock::anchored(2_000, 120_000);
        touched.touch(5_000);
        assert_eq!(touched.quiet_ms(5_000), Some(0));
    }

    #[test]
    fn repeated_snapshots_replace_rather_than_add_and_saturate() {
        // Each LiveStatus replaces the anchor: no double counting.
        let first = LiveClock::anchored(1_000, 60_000);
        let second = LiveClock::anchored(3_000, 62_000);
        assert_eq!(first.quiet_ms(3_000), Some(62_000));
        assert_eq!(second.quiet_ms(3_000), Some(62_000));
        let huge = LiveClock::anchored(0, u64::MAX);
        assert_eq!(huge.quiet_ms(10), Some(u64::MAX));
    }

    #[test]
    fn waiting_transitions_touch_once_and_adoption_does_not() {
        let mut clock = LiveClock::begin(0);
        clock.sync_waiting(false, 50_000);
        assert_eq!(clock.quiet_ms(95_000), Some(95_000), "no change, no touch");
        clock.sync_waiting(true, 95_000);
        assert_eq!(clock.quiet_ms(95_000), Some(0));
        clock.sync_waiting(true, 99_000);
        assert_eq!(
            clock.quiet_ms(99_000),
            Some(4_000),
            "duplicate does not touch"
        );
        clock.sync_waiting(false, 100_000);
        assert_eq!(clock.quiet_ms(100_000), Some(0));
        let mut adopted = LiveClock::anchored(1_000, 40_000);
        adopted.adopt_waiting(true);
        assert_eq!(adopted.quiet_ms(1_000), Some(40_000));
        adopted.sync_waiting(true, 2_000);
        assert_eq!(adopted.quiet_ms(2_000), Some(41_000));
    }
}

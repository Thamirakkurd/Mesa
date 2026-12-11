//! Pure frame-pacing statistics for the Full Device Self-Test.
//!
//! All percentile and jank math lives here (unit-tested) so the Kotlin
//! `FrameMonitor` shim stays raw telemetry: it reports frame intervals,
//! `FrameMetrics` durations and the display rate, and this module decides
//! pass/fail. A stall is an interval longer than
//! `max(1.5 x frame budget, 16.7ms) + 1ms` of vsync jitter: at 120 Hz a
//! single missed vsync (16.7ms, including LTPO idle stepping) is visible
//! in `frame_p95_ms` but is not jank.
//!
//! Pass/fail is gated on real render/main-thread work, not on idle VSync
//! spacing: MagicOS LTPO can step the panel between ~60 Hz and ~30 Hz (and
//! hold a 60 Hz cap) while the app is idle-ish, which stretches
//! Choreographer intervals without any frame actually being dropped.
//! [`evaluate`] therefore judges `send_errors`, the JS/WASM commit spread,
//! and the `FrameMetrics` jank ratio (genuine UI/RenderThread work,
//! `TOTAL_DURATION` vs `DEADLINE`), while still reporting every raw
//! Choreographer number (`display_hz`, `frame_p50/p95/max`, stall count)
//! for visibility.

/// Stall threshold multiplier over the active frame budget.
const STALL_BUDGET_FACTOR: f64 = 1.5;
/// Stall threshold floor in milliseconds (one 60 Hz frame).
const STALL_FLOOR_MS: f64 = 16.7;
/// Vsync timestamp jitter allowance in milliseconds.
const VSYNC_JITTER_MS: f64 = 1.0;
/// Upper bound for the JS/WASM commit p95 in milliseconds.
const JS_P95_LIMIT_MS: f64 = 4.0;
/// Upper bound for any single JS/WASM commit in milliseconds (~2x the
/// 120 Hz frame budget; a single spike past this is a dropped render).
const JS_MAX_LIMIT_MS: f64 = 16.0;
/// `FrameMetrics` jank budget: at most this percentage of rendered frames
/// may exceed their deadline (with a floor of one frame) before failing.
const FM_JANKY_MAX_PCT: usize = 2;
/// Fallback display rate when the host reports none (or nonsense).
const DEFAULT_HZ: f64 = 60.0;

/// Nearest-rank percentile over pre-sorted non-negative samples.
pub(super) fn percentile_f64(sorted: &[f64], pct: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    let rank = (pct / 100.0 * (sorted.len() - 1) as f64).round() as usize;
    sorted[rank.min(sorted.len() - 1)]
}

/// Value of the whitespace-delimited `key=` token in `detail`, if present.
fn token_value<'a>(detail: &'a str, key: &str) -> Option<&'a str> {
    let prefix = format!("{key}=");
    detail
        .split_whitespace()
        .find_map(|field| field.strip_prefix(&prefix))
}

/// Parse a comma-separated `key=` list of `u32`s, skipping bad entries;
/// an empty value yields an empty vec.
fn parse_list(detail: &str, key: &str) -> Vec<u32> {
    let Some(value) = token_value(detail, key) else {
        return Vec::new();
    };
    value
        .split(',')
        .filter_map(|entry| entry.parse::<u32>().ok())
        .collect()
}

/// Parse a `key=<u64>` token.
fn parse_u64(detail: &str, key: &str) -> Option<u64> {
    token_value(detail, key).and_then(|value| value.parse().ok())
}

/// Parse a `key=<f64>` token.
fn parse_f64(detail: &str, key: &str) -> Option<f64> {
    token_value(detail, key).and_then(|value| value.parse().ok())
}

/// Percentile spread over microsecond samples, converted to milliseconds.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub(super) struct Spread {
    pub(super) n: usize,
    pub(super) p50_ms: f64,
    pub(super) p95_ms: f64,
    pub(super) max_ms: f64,
}

impl Spread {
    /// Build from raw microsecond samples (empty input is all zeros).
    fn from_us(samples: &[u32]) -> Self {
        if samples.is_empty() {
            return Self::default();
        }
        let mut ms: Vec<f64> = samples.iter().map(|us| f64::from(*us) / 1000.0).collect();
        ms.sort_by(f64::total_cmp);
        Self {
            n: ms.len(),
            p50_ms: percentile_f64(&ms, 50.0),
            p95_ms: percentile_f64(&ms, 95.0),
            max_ms: ms.last().copied().unwrap_or(0.0),
        }
    }
}

/// Stall threshold in milliseconds for a display rate: a missing or
/// implausible rate falls back to 60 Hz (26.0ms).
fn stall_threshold_ms(hz: f64) -> f64 {
    let budget = if hz.is_finite() && hz > 1.0 {
        1000.0 / hz
    } else {
        1000.0 / DEFAULT_HZ
    };
    (budget * STALL_BUDGET_FACTOR).max(STALL_FLOOR_MS) + VSYNC_JITTER_MS
}

/// Count microsecond samples (as ms) exceeding `threshold_ms`.
fn count_over(samples_us: &[u32], threshold_ms: f64) -> usize {
    samples_us
        .iter()
        .filter(|us| f64::from(**us) / 1000.0 > threshold_ms)
        .count()
}

/// Janky frames from `FrameMetrics`: paired totals/deadlines use the
/// per-frame deadline rule, otherwise the interval stall threshold.
fn fm_janky(totals_us: &[u32], deadlines_us: &[u32], hz: f64) -> usize {
    if !totals_us.is_empty() && deadlines_us.len() == totals_us.len() {
        return totals_us
            .iter()
            .zip(deadlines_us)
            .filter(|(total, deadline)| {
                let total_ms = f64::from(**total) / 1000.0;
                let limit = (f64::from(**deadline) / 1000.0 * STALL_BUDGET_FACTOR)
                    .max(STALL_FLOOR_MS)
                    + VSYNC_JITTER_MS;
                total_ms > limit
            })
            .count();
    }
    count_over(totals_us, stall_threshold_ms(hz))
}

/// Raw host frame telemetry parsed from the `FrameMonitor` reply
/// (`frames=<n> hz=<f> iv_us=... fm_seen=<n> fm_total_us=... fm_deadline_us=...`).
/// `fm_seen` counts every rendered frame the metrics listener observed in
/// the window (uncapped); `fm_total_us` is the sample-capped subset. They
/// differ when commits coalesce (few renders, many vsyncs) or the sample
/// cap binds — visibility only, never gated on.
#[derive(Debug, Clone, Default, PartialEq)]
pub(super) struct HostFrames {
    pub(super) frames: u64,
    pub(super) hz: f64,
    pub(super) intervals_us: Vec<u32>,
    pub(super) fm_seen: u64,
    pub(super) fm_total_us: Vec<u32>,
    pub(super) fm_deadline_us: Vec<u32>,
}

impl HostFrames {
    /// Parse the Kotlin snapshot detail; `None` without `frames=`.
    pub(super) fn parse(detail: &str) -> Option<Self> {
        let frames = parse_u64(detail, "frames")?;
        let intervals_us = parse_list(detail, "iv_us");
        let hz = parse_f64(detail, "hz").filter(|value| *value > 1.0);
        let hz = match hz {
            Some(value) => value,
            None => {
                let p50 = Spread::from_us(&intervals_us).p50_ms;
                if p50 > 0.0 {
                    1000.0 / p50
                } else {
                    DEFAULT_HZ
                }
            }
        };
        Some(Self {
            frames,
            hz,
            intervals_us,
            fm_seen: parse_u64(detail, "fm_seen").unwrap_or(0),
            fm_total_us: parse_list(detail, "fm_total_us"),
            fm_deadline_us: parse_list(detail, "fm_deadline_us"),
        })
    }
}

/// Daemon-side flood measurement (tokens, batches, send timings).
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub(super) struct FloodMetric {
    pub(super) tokens: u64,
    pub(super) batches: u64,
    pub(super) send_p50_ms: f64,
    pub(super) send_p99_ms: f64,
    pub(super) send_errors: u64,
}

impl FloodMetric {
    /// The historical one-line flood summary, unchanged in shape.
    pub(super) fn summary(&self) -> String {
        format!(
            "{} tokens in {} batches over 5s; send p50 {:.2}ms p99 {:.2}ms; \
             send errors {}",
            self.tokens, self.batches, self.send_p50_ms, self.send_p99_ms, self.send_errors
        )
    }
}

/// Render JS samples as one detail line (`handler_us=.. commit_us=.. raf_us=..`).
pub(super) fn js_samples_detail(samples: &mesa_proto::FramePacingJsSamples) -> String {
    format!(
        "handler_us={} commit_us={} raf_us={}",
        join_us(&samples.handler_us),
        join_us(&samples.commit_us),
        join_us(&samples.raf_us)
    )
}

/// Inverse of [`js_samples_detail`].
pub(super) fn parse_js_samples(detail: &str) -> mesa_proto::FramePacingJsSamples {
    mesa_proto::FramePacingJsSamples {
        handler_us: parse_list(detail, "handler_us"),
        commit_us: parse_list(detail, "commit_us"),
        raf_us: parse_list(detail, "raf_us"),
    }
}

/// Comma-join microsecond samples without spaces (wire detail format).
fn join_us(samples: &[u32]) -> String {
    let mut out = String::new();
    for (index, value) in samples.iter().enumerate() {
        if index > 0 {
            out.push(',');
        }
        out.push_str(&value.to_string());
    }
    out
}

/// The `; js_...` tail (or its absence) plus whether the JS budget passed.
/// Both spread bounds are gated (`js_p95` and `js_max_ms`): a p95 comfortably
/// inside the 120 Hz budget with one spike past ~2 frames is a real
/// main-thread stall, unlike an LTPO-stretched Choreographer gap.
fn js_tail(js: Option<&mesa_proto::FramePacingJsSamples>) -> (String, bool) {
    let Some(samples) = js else {
        return ("; js n/a (UI did not report)".to_owned(), false);
    };
    let commit = Spread::from_us(&samples.commit_us);
    let handler = Spread::from_us(&samples.handler_us);
    let ok = commit.n > 0 && commit.p95_ms < JS_P95_LIMIT_MS && commit.max_ms < JS_MAX_LIMIT_MS;
    let tail = format!(
        "; js_p50_ms={:.2} js_p95_ms={:.2} js_max_ms={:.2} (n={} commits) \
         msg_p95_ms={:.2}",
        commit.p50_ms, commit.p95_ms, commit.max_ms, commit.n, handler.p95_ms
    );
    (tail, ok)
}

/// Whether the host-side numbers pass their thresholds.
///
/// The gate is real work only: in-process send errors, sampled frames
/// present, and `FrameMetrics` jank within `FM_JANKY_MAX_PCT` of rendered
/// frames (floor 1). Choreographer stalls are deliberately *not* gated
/// here: LTPO idle stepping (60 <-> 30 Hz) inflates them without dropping
/// any render — the caller keeps reporting the raw counts.
fn host_passes(flood: &FloodMetric, host: &HostFrames, intervals: &Spread, fm_j: usize) -> bool {
    if flood.send_errors != 0 || host.frames == 0 || intervals.n == 0 {
        return false;
    }
    let fm_n = host.fm_total_us.len();
    fm_n == 0 || fm_j <= ((fm_n * FM_JANKY_MAX_PCT) / 100).max(1)
}

/// Judge one flood: host frame intervals + FrameMetrics + JS timings.
/// Returns `(pass, one_line_detail)`.
pub(super) fn evaluate(
    flood: &FloodMetric,
    host: &HostFrames,
    js: Option<&mesa_proto::FramePacingJsSamples>,
) -> (bool, String) {
    let intervals = Spread::from_us(&host.intervals_us);
    let threshold = stall_threshold_ms(host.hz);
    let stalls = count_over(&host.intervals_us, threshold);
    let fm_j = fm_janky(&host.fm_total_us, &host.fm_deadline_us, host.hz);
    let (tail, js_ok) = js_tail(js);
    let detail = format!(
        "{}; display_hz={:.1} frame_p50_ms={:.2} frame_p95_ms={:.2} \
         frame_max_ms={:.2} janky_frames={}/{} (stall>{:.1}ms) fm_janky={}/{} fm_seen={}{}",
        flood.summary(),
        host.hz,
        intervals.p50_ms,
        intervals.p95_ms,
        intervals.max_ms,
        stalls,
        intervals.n,
        threshold,
        fm_j,
        host.fm_total_us.len(),
        host.fm_seen,
        tail
    );
    let pass = host_passes(flood, host, &intervals, fm_j) && js_ok;
    (pass, detail)
}

#[cfg(test)]
mod tests {
    use super::{
        count_over, evaluate, fm_janky, js_samples_detail, parse_js_samples, parse_list,
        percentile_f64, stall_threshold_ms, FloodMetric, HostFrames, Spread,
    };

    fn flood() -> FloodMetric {
        FloodMetric {
            tokens: 5000,
            batches: 146,
            send_p50_ms: 0.06,
            send_p99_ms: 0.33,
            send_errors: 0,
        }
    }

    fn clean_host() -> HostFrames {
        HostFrames {
            frames: 400,
            hz: 120.0,
            intervals_us: vec![8333; 400],
            fm_seen: 400,
            fm_total_us: vec![2000; 400],
            fm_deadline_us: vec![8333; 400],
        }
    }

    fn clean_js() -> mesa_proto::FramePacingJsSamples {
        mesa_proto::FramePacingJsSamples {
            handler_us: vec![200; 100],
            commit_us: vec![1000; 100],
            raf_us: vec![8333; 100],
        }
    }

    #[test]
    fn stall_thresholds_follow_the_display_rate() {
        assert!((stall_threshold_ms(120.0) - 17.7).abs() < 1e-9);
        assert!((stall_threshold_ms(90.0) - 17.7).abs() < 1e-9);
        assert!((stall_threshold_ms(60.0) - 26.0).abs() < 1e-9);
        assert!((stall_threshold_ms(0.0) - 26.0).abs() < 1e-9);
        assert!((stall_threshold_ms(f64::NAN) - 26.0).abs() < 1e-9);
        // One missed vsync at 120 Hz (16.667ms) is not a stall; 25ms is.
        assert_eq!(count_over(&[16_667], stall_threshold_ms(120.0)), 0);
        assert_eq!(count_over(&[25_000], stall_threshold_ms(120.0)), 1);
    }

    #[test]
    fn spread_percentiles_match_the_nearest_rank_rule() {
        let spread = Spread::from_us(&[1000, 2000, 3000, 4000]);
        assert_eq!(spread.n, 4);
        assert_eq!(spread.p50_ms, 3.0);
        assert_eq!(spread.p95_ms, 4.0);
        assert_eq!(spread.max_ms, 4.0);
        assert_eq!(Spread::from_us(&[]), Spread::default());
        assert_eq!(percentile_f64(&[1.0, 2.0, 3.0, 4.0], 50.0), 3.0);
        assert_eq!(percentile_f64(&[], 50.0), 0.0);
    }

    #[test]
    fn list_parsing_tolerates_empty_and_garbage_values() {
        let detail = "frames=1 iv_us= fm_total_us=a,b,3";
        assert!(parse_list(detail, "iv_us").is_empty());
        assert_eq!(parse_list(detail, "fm_total_us"), vec![3]);
        assert!(parse_list(detail, "missing").is_empty());
    }

    #[test]
    fn host_frames_parse_and_derive_hz() {
        let host = HostFrames::parse(
            "frames=100 hz=120.0 iv_us=8333,8333 fm_total_us=2000 fm_deadline_us=8333",
        )
        .expect("full detail");
        assert_eq!(host.frames, 100);
        assert_eq!(host.hz, 120.0);
        assert_eq!(host.intervals_us, vec![8333, 8333]);
        assert_eq!(host.fm_deadline_us, vec![8333]);
        let derived = HostFrames::parse("frames=100 iv_us=8333,8333").expect("derived hz");
        assert!((derived.hz - 120.0).abs() < 0.1, "{}", derived.hz);
        let fallback = HostFrames::parse("frames=0").expect("fallback hz");
        assert_eq!(fallback.hz, 60.0);
        assert!(HostFrames::parse("hz=120 iv_us=8333").is_none());
    }

    #[test]
    fn fm_janky_uses_deadlines_when_paired() {
        assert_eq!(fm_janky(&[20_000], &[8333], 120.0), 1);
        assert_eq!(fm_janky(&[10_000], &[8333], 120.0), 0);
        // Unpaired lengths fall back to the interval stall threshold.
        assert_eq!(fm_janky(&[25_000], &[], 120.0), 1);
        assert_eq!(fm_janky(&[16_667], &[], 120.0), 0);
    }

    #[test]
    fn js_sample_detail_round_trips() {
        let samples = mesa_proto::FramePacingJsSamples {
            handler_us: vec![120, 340],
            commit_us: vec![900, 1500],
            raf_us: Vec::new(),
        };
        let detail = js_samples_detail(&samples);
        assert_eq!(detail, "handler_us=120,340 commit_us=900,1500 raf_us=");
        assert_eq!(parse_js_samples(&detail), samples);
    }

    #[test]
    fn evaluate_passes_on_clean_data() {
        let js = clean_js();
        let (pass, detail) = evaluate(&flood(), &clean_host(), Some(&js));
        assert!(pass, "{detail}");
        assert!(detail.contains("display_hz=120.0"), "{detail}");
        assert!(detail.contains("janky_frames=0/400"), "{detail}");
        assert!(detail.contains("js_p95_ms="), "{detail}");
        assert!(detail.contains("5000 tokens in 146 batches"), "{detail}");
    }

    #[test]
    fn evaluate_passes_ltpo_idle_gaps_with_clean_work() {
        // Observed MagicOS trace: 60 Hz cap, LTPO stepping stretches a few
        // Choreographer intervals yet JS commits and FrameMetrics are clean.
        // Raw stalls stay reported, but must not fail the gate.
        let mut intervals = vec![16_667; 285];
        intervals.extend([30_220; 8]);
        let host = HostFrames {
            frames: 20,
            hz: 60.0,
            intervals_us: intervals,
            fm_seen: 20,
            fm_total_us: vec![2_000; 20],
            fm_deadline_us: vec![16_667; 20],
        };
        let js = mesa_proto::FramePacingJsSamples {
            handler_us: vec![200; 150],
            commit_us: {
                let mut commits = vec![100; 74];
                commits.extend([300; 75]);
                commits.push(1_600);
                commits
            },
            raf_us: vec![16_667; 150],
        };
        let (pass, detail) = evaluate(&flood(), &host, Some(&js));
        assert!(pass, "LTPO idle gaps with clean work must pass: {detail}");
        assert!(detail.contains("display_hz=60.0"), "{detail}");
        assert!(detail.contains("janky_frames=8/293"), "{detail}");
        assert!(detail.contains("fm_janky=0/20"), "{detail}");
        assert!(detail.contains("js_p95_ms=0.30"), "{detail}");
        assert!(detail.contains("js_max_ms=1.60"), "{detail}");
    }

    #[test]
    fn evaluate_fails_each_violated_budget() {
        let js = clean_js();
        let slow_js = mesa_proto::FramePacingJsSamples {
            commit_us: vec![5000; 10],
            ..clean_js()
        };
        let (pass, _) = evaluate(&flood(), &clean_host(), Some(&slow_js));
        assert!(!pass, "js p95 of 5ms must fail");

        // A single commit spike past ~2 frames fails even with a clean p95.
        let spiky_js = mesa_proto::FramePacingJsSamples {
            handler_us: vec![200; 100],
            commit_us: {
                let mut commits = vec![1_000; 99];
                commits.push(17_000);
                commits
            },
            raf_us: vec![8_333; 100],
        };
        let (pass, detail) = evaluate(&flood(), &clean_host(), Some(&spiky_js));
        assert!(!pass, "js max of 17ms must fail: {detail}");

        // Genuine dropped renders: every FrameMetrics frame over deadline.
        let mut janky = clean_host();
        janky.fm_total_us = vec![20_000; 50];
        janky.fm_deadline_us = vec![8_333; 50];
        let (pass, detail) = evaluate(&flood(), &janky, Some(&js));
        assert!(!pass, "fm_total over deadline must fail: {detail}");

        let (pass, detail) = evaluate(&flood(), &clean_host(), None);
        assert!(!pass, "missing JS samples must fail");
        assert!(detail.contains("js n/a (UI did not report)"), "{detail}");

        let mut bad_flood = flood();
        bad_flood.send_errors = 1;
        let (pass, _) = evaluate(&bad_flood, &clean_host(), Some(&js));
        assert!(!pass, "send errors must fail");
    }
}

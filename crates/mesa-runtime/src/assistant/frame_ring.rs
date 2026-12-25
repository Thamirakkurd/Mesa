//! Bounded ring of recent screen frames.
//!
//! The capture loop pushes frames, the planner and live agents read them. A
//! frame is only kept when it is genuinely new information: the first frame, a
//! visible change, a heartbeat, or an activity change.

use std::collections::VecDeque;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use image::{imageops::FilterType, ImageFormat};
use tokio::sync::Notify;

/// Default number of frames retained.
pub const DEFAULT_CAP: usize = 8;
/// Thumbnail size used for cheap frame-to-frame comparison.
pub const THUMB_WIDTH: u32 = 96;
pub const THUMB_HEIGHT: u32 = 60;
/// Minimum mean absolute difference (0..=255 scale) worth keeping.
pub const CHANGE_THRESHOLD: f32 = 1.5;
/// Keep at least one frame this often even when nothing changes.
pub const HEARTBEAT: Duration = Duration::from_secs(2);

/// One captured screen image.
#[derive(Debug, Clone)]
pub struct ScreenFrame {
    pub seq: u64,
    pub width: u32,
    pub height: u32,
    pub jpeg: Vec<u8>,
    pub captured_at: Instant,
    pub changed: bool,
    /// Mean absolute difference against the previous kept frame (0 = first).
    pub diff_score: f32,
    pub activity: String,
    /// Privacy-hold generation this frame was captured under.
    pub hold_generation: u64,
}

struct RingState {
    frames: VecDeque<ScreenFrame>,
    cap: usize,
    next_seq: u64,
    thumb: Option<Vec<u8>>,
    projection: bool,
    /// The assistant works on this display, and not on the phone's own screen.
    display: Option<u32>,
    hold: Option<String>,
    hold_generation: u64,
}

/// Shared, cheaply-clonable frame ring.
#[derive(Clone)]
pub struct FrameRing {
    state: std::sync::Arc<Mutex<RingState>>,
    notify: std::sync::Arc<Notify>,
}

impl Default for FrameRing {
    fn default() -> Self {
        Self::new(DEFAULT_CAP)
    }
}

impl FrameRing {
    pub fn new(cap: usize) -> Self {
        Self {
            state: std::sync::Arc::new(Mutex::new(RingState {
                frames: VecDeque::new(),
                cap: cap.max(1),
                next_seq: 1,
                thumb: None,
                projection: false,
                display: None,
                hold: None,
                hold_generation: 0,
            })),
            notify: std::sync::Arc::new(Notify::new()),
        }
    }

    pub(crate) fn use_projection(&self) {
        self.state
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .projection = true;
    }

    /// From now on the pictures come from this display. Older ones show another screen.
    pub(crate) fn use_display(&self, display: Option<u32>) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        state.display = display;
        // Android's own recording only knows the phone's screen.
        state.projection &= display.is_none();
        state.frames.clear();
        state.thumb = None;
    }

    pub(crate) fn display(&self) -> Option<u32> {
        let state = self.state.lock();
        state.unwrap_or_else(|poison| poison.into_inner()).display
    }

    pub(crate) fn projection_only(&self) -> bool {
        self.state
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .projection
    }

    /// Decode a JPEG and return the 96x60 greyscale thumbnail used for diffs.
    ///
    /// This is pure CPU work: callers MUST run it inside
    /// `tokio::task::spawn_blocking` before locking the ring.
    pub fn compute_thumb_96x60(jpeg: &[u8]) -> Result<Vec<u8>, String> {
        let image = image::load_from_memory_with_format(jpeg, ImageFormat::Jpeg)
            .map_err(|err| format!("cannot decode frame JPEG: {err}"))?;
        let thumb = image
            .resize_exact(THUMB_WIDTH, THUMB_HEIGHT, FilterType::Triangle)
            .to_luma8();
        Ok(thumb.into_raw())
    }

    /// Push a captured frame, keeping it only if it carries new information.
    ///
    /// Returns the stored frame, or `None` when it was dropped as a duplicate.
    pub fn push_with_thumb(
        &self,
        jpeg: Vec<u8>,
        width: u32,
        height: u32,
        thumb: Vec<u8>,
        activity: String,
    ) -> Option<ScreenFrame> {
        self.push(jpeg, width, height, thumb, activity, false)
    }

    /// Push a frame that was asked for. It is kept even when it looks like the last
    /// one: that the screen still looks the same is exactly what was asked.
    pub fn push_current(
        &self,
        jpeg: Vec<u8>,
        width: u32,
        height: u32,
        thumb: Vec<u8>,
        activity: String,
    ) -> Option<ScreenFrame> {
        self.push(jpeg, width, height, thumb, activity, true)
    }

    fn push(
        &self,
        jpeg: Vec<u8>,
        width: u32,
        height: u32,
        thumb: Vec<u8>,
        activity: String,
        always: bool,
    ) -> Option<ScreenFrame> {
        let now = Instant::now();
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        if state.hold.is_some() {
            return None;
        }
        let previous = state.frames.back();
        let diff_score = match (previous, &state.thumb) {
            (Some(_), Some(old)) => crate::pilot::burst::mean_abs_diff(old, &thumb),
            (Some(_), None) => CHANGE_THRESHOLD,
            (None, _) => 0.0,
        };
        let changed = previous
            .as_ref()
            .map(|prev| prev.activity != activity)
            .unwrap_or(true)
            || diff_score >= CHANGE_THRESHOLD;
        let heartbeat = previous
            .as_ref()
            .map(|prev| now.duration_since(prev.captured_at) >= HEARTBEAT)
            .unwrap_or(true);
        let keep = always || previous.is_none() || changed || heartbeat;
        if !keep {
            return None;
        }
        let frame = ScreenFrame {
            seq: state.next_seq,
            width,
            height,
            jpeg,
            captured_at: now,
            changed,
            diff_score,
            activity,
            hold_generation: state.hold_generation,
        };
        state.next_seq += 1;
        state.thumb = Some(thumb);
        state.frames.push_back(frame.clone());
        while state.frames.len() > state.cap {
            state.frames.pop_front();
        }
        drop(state);
        self.notify.notify_waiters();
        Some(frame)
    }

    /// Enter (`Some(reason)`) or leave (`None`) a privacy hold.
    ///
    /// Entering bumps `hold_generation` so readers can tell that frames from
    /// before the hold must not be reused.
    pub fn set_privacy_hold(&self, reason: Option<String>) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        if reason.is_some() && state.hold.is_none() {
            state.hold_generation += 1;
        }
        if state.hold.is_some() || reason.is_some() {
            state.frames.clear();
            state.thumb = None;
        }
        state.hold = reason;
    }

    /// The active privacy-hold reason, if any.
    pub fn is_held(&self) -> Option<String> {
        self.state
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .hold
            .clone()
    }

    /// Most recent frame. Entering a privacy hold also purges the raw history.
    pub fn newest(&self) -> Option<ScreenFrame> {
        self.state
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .frames
            .back()
            .cloned()
    }

    /// Most recent frame, unless a privacy hold is active.
    /// Return the newest frame only when not privacy-held and within 15 seconds.
    pub fn newest_if_fresh(&self) -> Option<ScreenFrame> {
        const MAX_FRESH_AGE: Duration = Duration::from_secs(15);
        let state = self
            .state
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        if state.hold.is_some() {
            return None;
        }
        let frame = state.frames.back()?;
        (frame.captured_at.elapsed() <= MAX_FRESH_AGE).then(|| frame.clone())
    }

    /// Sequence number of the newest frame (0 when empty).
    pub fn newest_seq(&self) -> u64 {
        self.state
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .frames
            .back()
            .map(|frame| frame.seq)
            .unwrap_or(0)
    }

    /// Wait until the first frame arrives.
    pub async fn wait_first(&self, timeout: Duration) -> Option<ScreenFrame> {
        let notified = self.notify.notified();
        if let Some(frame) = self.newest_if_fresh() {
            return Some(frame);
        }
        tokio::time::timeout(timeout, notified).await.ok()?;
        self.newest_if_fresh()
    }

    /// Wait for a frame newer than `after_seq`.
    ///
    /// With `require_changed`, only a frame whose content actually changed
    /// counts (`diff_score` above the threshold or a different activity).
    pub async fn wait_after(
        &self,
        after_seq: u64,
        require_changed: bool,
        timeout: Duration,
    ) -> Option<ScreenFrame> {
        let deadline = Instant::now() + timeout;
        loop {
            let notified = self.notify.notified();
            if let Some(frame) = self.matching(after_seq, require_changed) {
                return Some(frame);
            }
            let remaining = deadline.checked_duration_since(Instant::now())?;
            tokio::time::timeout(remaining, notified).await.ok()?;
        }
    }

    fn matching(&self, after_seq: u64, require_changed: bool) -> Option<ScreenFrame> {
        let state = self
            .state
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        if state.hold.is_some() {
            return None;
        }
        state
            .frames
            .iter()
            .rev()
            .find(|frame| {
                frame.seq > after_seq
                    && (!require_changed || frame.changed || frame.diff_score >= CHANGE_THRESHOLD)
            })
            .cloned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{codecs::jpeg::JpegEncoder, Rgb, RgbImage};

    /// Encode a solid-colour JPEG of the given size.
    fn jpeg(rgb: [u8; 3], width: u32, height: u32) -> Vec<u8> {
        let image = RgbImage::from_pixel(width, height, Rgb(rgb));
        let mut out = Vec::new();
        let mut encoder = JpegEncoder::new_with_quality(&mut out, 80);
        encoder.encode_image(&image).expect("encode test jpeg");
        out
    }

    fn push(ring: &FrameRing, rgb: [u8; 3], activity: &str) -> Option<ScreenFrame> {
        let jpeg = jpeg(rgb, 120, 80);
        let thumb = FrameRing::compute_thumb_96x60(&jpeg).expect("thumb");
        ring.push_with_thumb(jpeg, 120, 80, thumb, activity.to_owned())
    }

    #[test]
    fn thumb_is_96x60_greyscale() {
        let thumb = FrameRing::compute_thumb_96x60(&jpeg([10, 200, 30], 300, 200)).expect("thumb");
        assert_eq!(thumb.len(), (THUMB_WIDTH * THUMB_HEIGHT) as usize);
    }

    #[test]
    fn garbage_jpeg_is_an_error() {
        assert!(FrameRing::compute_thumb_96x60(b"not a jpeg").is_err());
    }

    #[test]
    fn identical_frames_are_dropped_but_changes_kept() {
        let ring = FrameRing::new(4);
        assert!(
            push(&ring, [10, 10, 10], "A").is_some(),
            "first frame always kept"
        );
        assert!(
            push(&ring, [10, 10, 10], "A").is_none(),
            "duplicate dropped"
        );
        let changed = push(&ring, [250, 250, 250], "A").expect("change kept");
        assert!(changed.changed);
        assert!(changed.diff_score >= CHANGE_THRESHOLD);
    }

    #[test]
    fn activity_change_is_kept_even_without_pixels_changing() {
        let ring = FrameRing::new(4);
        push(&ring, [10, 10, 10], "A");
        let frame = push(&ring, [10, 10, 10], "B").expect("activity change kept");
        assert!(frame.changed);
        assert_eq!(frame.activity, "B");
    }

    #[test]
    fn ring_is_bounded() {
        let ring = FrameRing::new(2);
        for value in [10u8, 100, 200] {
            push(&ring, [value, value, value], "A");
        }
        let state = ring.state.lock().unwrap();
        assert_eq!(state.frames.len(), 2);
        assert_eq!(state.frames.back().expect("newest").seq, 3);
    }

    #[test]
    fn privacy_hold_hides_frames_and_bumps_generation() {
        let ring = FrameRing::new(4);
        push(&ring, [10, 10, 10], "A");
        assert!(ring.newest_if_fresh().is_some());
        ring.set_privacy_hold(Some("confirming".to_owned()));
        assert_eq!(ring.is_held().as_deref(), Some("confirming"));
        assert!(ring.newest_if_fresh().is_none());
        assert!(ring.newest().is_none(), "raw frames must be purged");
        // Re-entering does not bump twice; leaving and re-entering does.
        ring.set_privacy_hold(Some("confirming".to_owned()));
        let generation = ring.state.lock().unwrap().hold_generation;
        assert_eq!(generation, 1);
        assert!(push(&ring, [100, 200, 40], "B").is_none());
        ring.set_privacy_hold(None);
        assert!(ring.newest_if_fresh().is_none());
        assert!(push(&ring, [10, 10, 10], "A").is_some());
        ring.set_privacy_hold(Some("second".to_owned()));
        assert_eq!(ring.state.lock().unwrap().hold_generation, 2);
        assert!(ring.newest_if_fresh().is_none());
    }

    #[tokio::test]
    async fn wait_after_returns_a_newer_changed_frame() {
        let ring = FrameRing::new(4);
        let first = push(&ring, [10, 10, 10], "A").expect("first");
        let writer = ring.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(50)).await;
            push(&writer, [200, 200, 200], "A");
        });
        let frame = ring
            .wait_after(first.seq, true, Duration::from_secs(2))
            .await
            .expect("frame");
        assert!(frame.seq > first.seq);
        assert!(frame.changed);
    }

    #[tokio::test]
    async fn wait_after_times_out_without_new_frames() {
        let ring = FrameRing::new(4);
        let first = push(&ring, [10, 10, 10], "A").expect("first");
        assert!(ring
            .wait_after(first.seq, true, Duration::from_millis(50))
            .await
            .is_none());
    }

    #[tokio::test]
    async fn wait_first_returns_existing_or_future_frame() {
        let ring = FrameRing::new(4);
        assert!(ring.wait_first(Duration::from_millis(20)).await.is_none());
        let writer = ring.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(30)).await;
            push(&writer, [1, 2, 3], "A");
        });
        assert!(ring.wait_first(Duration::from_secs(2)).await.is_some());
    }
}

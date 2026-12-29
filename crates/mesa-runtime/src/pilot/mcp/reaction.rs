//! Local, one-shot visual decisions for run_actions. No images leave the device.
//! The matcher sees only the latest driver frame and never replays missed steps.
use super::{apps, input, rish, Duration, PilotCall, PilotService, Value};
use crate::pilot::hands::Hands;
use image::{ImageFormat, RgbImage};
use serde::Deserialize;
use tokio::time::{timeout_at, Instant};

type Point = (i32, i32);

/// A cue in an older picture may be gone by now, so it is never touched.
const FRESH: Duration = Duration::from_millis(150);

pub(super) enum Gesture {
    Tap(Point),
    Swipe(Point, Point, Option<u32>),
}

impl Gesture {
    pub(super) fn command(&self, display: Option<u32>) -> String {
        match *self {
            Self::Tap((x, y)) => input::tap_command(x, y, display),
            Self::Swipe((x, y), (a, b), ms) => input::swipe_command(x, y, a, b, ms, display),
        }
    }

    // The Java driver has a 20 ms floor. Keep long holds cancellable via the shell.
    pub(super) fn direct(&self) -> bool {
        !matches!(self, Self::Swipe(_, _, Some(ms)) if !(20..=500).contains(ms))
    }

    pub(super) async fn send(
        &self,
        hands: &Hands<'_>,
        display: Option<u32>,
        call: &PilotCall,
    ) -> Result<(), String> {
        call.ensure_live()?;
        let action = async {
            match *self {
                Self::Tap((x, y)) => hands.tap(x, y, display).await,
                Self::Swipe(from, to, ms) => {
                    hands.swipe(from, to, ms.unwrap_or(300), display).await
                }
            }
        };
        tokio::select! {
            biased;
            _ = call.token.cancelled() => Err(rish::CANCELLED.to_owned()),
            result = action => result.map_err(|e| e.to_string()),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Reaction {
    package: String,
    timeout_ms: u32,
    rules: Vec<Rule>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
struct Rule {
    area: [u16; 4],
    rgb: [u8; 3],
    tolerance: u8,
    min_percent: u8,
    tap: Option<[u16; 2]>,
    swipe: Option<[u16; 5]>,
}

impl Rule {
    fn valid(&self) -> bool {
        let [l, t, r, b] = self.area;
        let inside = |x, y| x < 1000 && y < 1000;
        let gesture = match (self.tap, self.swipe) {
            (Some([x, y]), None) => inside(x, y),
            (None, Some([x, y, a, b, ms])) => {
                inside(x, y) && inside(a, b) && (20..=500).contains(&ms)
            }
            _ => false,
        };
        gesture
            && l < r
            && r <= 1000
            && t < b
            && b <= 1000
            && (1..=100).contains(&self.min_percent)
            && self.tolerance <= 100
    }

    fn matches(&self, frame: &RgbImage) -> bool {
        let (w, h) = frame.dimensions();
        let [l, t, r, b] = self.area;
        let x0 = u32::from(l) * w / 1000;
        let x1 = (u32::from(r) * w).div_ceil(1000);
        let y0 = u32::from(t) * h / 1000;
        let y1 = (u32::from(b) * h).div_ceil(1000);
        let required = ((x1 - x0) * (y1 - y0) * u32::from(self.min_percent)).div_ceil(100);
        let mut hits = 0;
        for y in y0..y1 {
            for x in x0..x1 {
                let color = frame.get_pixel(x, y).0;
                if (0..3).all(|i| color[i].abs_diff(self.rgb[i]) <= self.tolerance) {
                    hits += 1;
                    if hits >= required {
                        return true;
                    }
                }
            }
        }
        false
    }

    fn gesture(&self, w: i32, h: i32) -> Gesture {
        let pixel = |x: u16, y: u16| (i32::from(x) * w / 1000, i32::from(y) * h / 1000);
        if let Some([x, y]) = self.tap {
            return Gesture::Tap(pixel(x, y));
        }
        let [x, y, a, b, ms] = self.swipe.expect("checked before starting batch");
        Gesture::Swipe(pixel(x, y), pixel(a, b), Some(u32::from(ms)))
    }
}

impl Reaction {
    pub(super) fn parse(value: &Value) -> Result<Self, String> {
        let step: Self =
            serde_json::from_value(value.clone()).map_err(|e| format!("invalid react: {e}"))?;
        if !apps::valid_package(&step.package)
            || step.package.trim() != step.package
            || !(1..=10_000).contains(&step.timeout_ms)
            || !(1..=8).contains(&step.rules.len())
            || !step.rules.iter().all(Rule::valid)
        {
            return Err("react needs a package, 1..10000 ms timeout and 1..8 valid color rules with one tap or swipe each".into());
        }
        Ok(step)
    }

    async fn check_app(
        &self,
        hands: &Hands<'_>,
        display: Option<u32>,
    ) -> Result<(i32, i32), String> {
        let screen = hands.screen(display).await.map_err(|e| e.to_string())?;
        if screen.activity.split('/').next() != Some(self.package.as_str())
            || screen.tip
            || !(1..=32768).contains(&screen.width)
            || !(1..=32768).contains(&screen.height)
        {
            return Err("react stopped: target app is not clearly in front".into());
        }
        Ok((screen.width, screen.height))
    }

    pub(super) async fn run(
        &self,
        service: &PilotService,
        call: &PilotCall,
        display: Option<u32>,
    ) -> Result<String, String> {
        let hands = service
            .hands_on(display)
            .filter(|h| h.has_shizuku())
            .ok_or("react requires a connected Shizuku driver")?;
        let start = Instant::now();
        let deadline = start + Duration::from_millis(self.timeout_ms.into());
        let mut frames = 0;
        // Matches that came too late to touch, and the age of the oldest one.
        let mut late = (0, Duration::ZERO);
        // The deadline covers observation and queuing. Never time out a gesture
        // after sending it and tell the caller that nothing happened.
        let watch = async {
            loop {
                call.ensure_live()?;
                service.ensure_foreground_current(call)?;
                let dims = self.check_app(&hands, display).await?;
                let capture = Instant::now();
                let shot = hands
                    .frame(640, 85, display)
                    .await
                    .map_err(|e| e.to_string())?;
                let frame = image::load_from_memory_with_format(&shot.jpeg, ImageFormat::Jpeg)
                    .map_err(|_| "react could not read the frame")?
                    .into_rgb8();
                let (w, h) = frame.dimensions();
                if w.max(h) > 640
                    || (i64::from(w) * i64::from(dims.1) - i64::from(h) * i64::from(dims.0)).abs()
                        > i64::from(dims.0.max(dims.1))
                {
                    return Err("react stopped: screen size changed or is unknown".to_owned());
                }
                frames += 1;
                if let Some(index) = self.rules.iter().position(|r| r.matches(&frame)) {
                    let slot = service.lock_shell(call).await?;
                    if self.check_app(&hands, display).await? != dims {
                        return Err("react stopped: screen changed".to_owned());
                    }
                    service.ensure_foreground_current(call)?;
                    let age = capture.elapsed();
                    if age <= FRESH {
                        return Ok((slot, index, dims, capture));
                    }
                    // One slow moment is no reason to give up. Look again.
                    late = (late.0 + 1, late.1.max(age));
                }
                tokio::time::sleep_until(capture + Duration::from_millis(33)).await;
            }
        };
        let (_slot, index, (w, h), capture) = tokio::select! {
            biased;
            _ = call.token.cancelled() => return Err(rish::CANCELLED.to_owned()),
            res = timeout_at(deadline, watch) => res,
        }
        .map_err(|_| format!("react timed out before a gesture{}", too_late(late)))??;
        let dispatch = Instant::now();
        if dispatch >= deadline {
            return Err(format!(
                "react timed out before a gesture{}",
                too_late(late)
            ));
        }
        let gesture = self.rules[index].gesture(w, h);
        gesture.send(&hands, display, call).await?;
        Ok(format!(
            "react rule {} matched in {frames} frame(s), {} ms from capture request to dispatch, \
             {} ms awaiting driver: {}{}",
            index + 1,
            (dispatch - capture).as_millis(),
            dispatch.elapsed().as_millis(),
            gesture.command(display),
            too_late(late)
        ))
    }
}

/// Tells about matches that were not touched. Empty when there were none.
fn too_late((count, oldest): (u32, Duration)) -> String {
    if count == 0 {
        return String::new();
    }
    format!(
        "; {count} matching picture(s) were too old to touch (up to {} ms, the limit is {} ms)",
        oldest.as_millis(),
        FRESH.as_millis()
    )
}

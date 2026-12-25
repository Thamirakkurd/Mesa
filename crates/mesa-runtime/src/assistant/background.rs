//! The assistant's second screen: it works there while the user goes on using the phone.
//!
//! The user sees it in a small window and can take over: its app then moves to the real
//! screen, exactly as the assistant left it.

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use tokio::sync::{mpsc, Mutex};
use tokio_util::sync::CancellationToken;

use super::frame_ring::FrameRing;
use super::AssistantWorkerEvent;
use crate::pilot::PilotService;

/// Pause between two pictures for the user while something moves, and otherwise.
const MOVING: Duration = Duration::from_millis(200);
const RESTING: Duration = Duration::from_millis(900);
/// After so long without a change nothing moves.
const REST: Duration = Duration::from_secs(3);
/// Longest edge of such a picture, and its quality.
const PICTURE_EDGE: u32 = 960;
const PICTURE_QUALITY: u8 = 70;
const DENSITY: u32 = 320;

/// The second screen of one run. It is there from the first time that it is needed.
pub struct Second {
    pilot: Arc<PilotService>,
    run_id: u64,
    ring: FrameRing,
    events: mpsc::Sender<AssistantWorkerEvent>,
    /// 0 while there is none. Android gives this number to the phone's own screen.
    display: AtomicU32,
    /// The user has taken over what was on it. From then on both use the same screen.
    is_over: AtomicBool,
    /// Ends the pictures for the user.
    shown: Mutex<CancellationToken>,
}

impl Second {
    pub fn new(
        pilot: Arc<PilotService>,
        run_id: u64,
        ring: FrameRing,
        events: mpsc::Sender<AssistantWorkerEvent>,
    ) -> Self {
        Self {
            pilot,
            run_id,
            ring,
            events,
            display: AtomicU32::new(0),
            is_over: AtomicBool::new(false),
            shown: Mutex::new(CancellationToken::new()),
        }
    }

    pub fn display(&self) -> Option<u32> {
        Some(self.display.load(Ordering::Acquire)).filter(|display| *display != 0)
    }

    /// Make the screen, if it is not there yet.
    pub async fn open(&self, (width, height): (i32, i32)) -> Result<(), String> {
        let mut shown = self.shown.lock().await;
        if self.display().is_some() || self.is_over.load(Ordering::Acquire) {
            return Ok(());
        }
        let driver = self.pilot.driver();
        // Only the driver can make one, so wait for it if it has just started.
        if !driver.ready().await {
            return Err("it needs Shizuku".to_owned());
        }
        let width = width.clamp(480, 1080) as u32;
        let height = height.clamp(800, 2400) as u32;
        let made = driver.create_virtual_display(width, height, DENSITY).await;
        let display = made.map_err(|err| err.to_string())?;
        self.display.store(display, Ordering::Release);
        // The model sees this one from now on.
        self.ring.use_display(Some(display));
        *shown = CancellationToken::new();
        tokio::spawn(show(
            self.pilot.clone(),
            display,
            self.run_id,
            self.events.clone(),
            shown.clone(),
        ));
        Ok(())
    }

    /// Take it away, with the apps that are still on it. The assistant goes on with the
    /// phone's own screen.
    pub async fn close(&self) {
        let shown = self.shown.lock().await;
        shown.cancel();
        self.ring.use_display(None);
        let display = self.display.swap(0, Ordering::AcqRel);
        if display != 0 {
            self.pilot.driver().destroy_virtual_display(display).await;
        }
    }

    /// Move what is on it to the phone's own screen, for the user.
    pub async fn hand_over(&self) -> Result<(), String> {
        let display = self.display().ok_or("there is no second screen")?;
        take_over(&self.pilot, display).await?;
        self.is_over.store(true, Ordering::Release);
        self.close().await;
        Ok(())
    }
}

/// Keep showing the user what happens there.
async fn show(
    pilot: Arc<PilotService>,
    display: u32,
    run_id: u64,
    events: mpsc::Sender<AssistantWorkerEvent>,
    stop: CancellationToken,
) {
    let mut last = Vec::new();
    let mut changed = Instant::now();
    let mut is_empty = true;
    loop {
        let moves = changed.elapsed() < REST;
        tokio::select! {
            () = stop.cancelled() => break,
            () = tokio::time::sleep(if moves { MOVING } else { RESTING }) => {}
        }
        let Some(hands) = pilot.hands_on(Some(display)) else {
            continue;
        };
        if is_empty {
            // Black, until there is an app on it.
            let screen = hands.screen(Some(display)).await;
            is_empty = screen.map_or(true, |screen| screen.elements.is_empty());
            changed = Instant::now();
            continue;
        }
        let picture = hands.frame(PICTURE_EDGE, PICTURE_QUALITY, Some(display));
        let Ok(frame) = picture.await else { continue };
        if frame.jpeg == last {
            continue;
        }
        changed = Instant::now();
        last.clone_from(&frame.jpeg);
        let jpeg = frame.jpeg;
        // A picture nobody has time for is not worth waiting for.
        let _ = events.try_send(AssistantWorkerEvent::Preview { run_id, jpeg });
    }
}

/// Move everything from the display to the real screen.
async fn take_over(pilot: &Arc<PilotService>, display: u32) -> Result<(), String> {
    let call = pilot.begin_call();
    let run = |command: String| {
        let call = &call;
        async move {
            let output = pilot.run(call, &command).await?;
            Ok::<_, String>(output.stdout_text())
        }
    };
    let tasks = tasks_on(&run("am stack list".to_owned()).await?, display);
    if tasks.is_empty() {
        return Err("nothing is open on it".to_owned());
    }
    // The list starts with the app in front. Each move puts an app on top, so that one
    // goes last.
    for task in tasks.into_iter().rev() {
        run(format!("am display move-stack {task} 0")).await?;
    }
    Ok(())
}

/// Root tasks on one display, from `am stack list`.
fn tasks_on(list: &str, display: u32) -> Vec<u32> {
    let value = |line: &str, key: &str| -> Option<u32> {
        let rest = line.split_once(key)?.1;
        let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
        digits.parse().ok()
    };
    list.lines()
        .filter(|line| value(line, "displayId=") == Some(display))
        .filter_map(|line| value(line, "RootTask id=").or_else(|| value(line, "Stack id=")))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_tasks_of_that_display_move() {
        let list = "\
RootTask id=1 bounds=[0,0][1280,2800] displayId=0 userId=0
  taskId=1: com.hihonor.android.launcher/.Launcher bounds=[0,0][1280,2800] visible=true
RootTask id=214 bounds=[0,0][1080,2400] displayId=7 userId=0
  taskId=214: com.google.android.youtube/.Home bounds=[0,0][1080,2400] visible=true
Stack id=9 bounds=[0,0][1080,2400] displayId=7 userId=0
";
        assert_eq!(tasks_on(list, 7), [214, 9]);
        assert_eq!(tasks_on(list, 0), [1]);
        assert!(tasks_on("", 7).is_empty());
    }
}

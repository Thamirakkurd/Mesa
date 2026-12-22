//! Working on a display of its own, while the user keeps using the phone.
//!
//! The user sees a small live picture of that display and can take over: its app then
//! moves to the real screen, exactly as the assistant left it.

use std::sync::Arc;
use std::time::Duration;

use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use super::AssistantWorkerEvent;
use crate::pilot::PilotService;

/// Pause between two pictures for the user.
const PREVIEW_EVERY: Duration = Duration::from_millis(700);
/// Longest edge of such a picture, and its quality.
const PREVIEW_EDGE: u32 = 480;
const PREVIEW_QUALITY: u8 = 60;
const DENSITY: u32 = 320;

pub struct Background {
    pilot: Arc<PilotService>,
    pub display: u32,
    stop: CancellationToken,
}

impl Background {
    /// Only the driver can make a display, so wait for it if it has just started.
    pub async fn open(
        pilot: Arc<PilotService>,
        (width, height): (i32, i32),
    ) -> Result<Self, String> {
        let driver = pilot.driver();
        if !driver.ready().await {
            return Err("it needs Shizuku".to_owned());
        }
        let width = width.clamp(480, 1080) as u32;
        let height = height.clamp(800, 2400) as u32;
        let display = driver
            .create_virtual_display(width, height, DENSITY)
            .await
            .map_err(|err| err.to_string())?;
        Ok(Self {
            pilot,
            display,
            stop: CancellationToken::new(),
        })
    }

    /// Keep showing the user what happens there.
    pub fn show(&self, run_id: u64, events: mpsc::Sender<AssistantWorkerEvent>) {
        let (pilot, display, stop) = (self.pilot.clone(), self.display, self.stop.clone());
        tokio::spawn(async move {
            let mut last = Vec::new();
            loop {
                tokio::select! {
                    () = stop.cancelled() => break,
                    () = tokio::time::sleep(PREVIEW_EVERY) => {}
                }
                let Some(hands) = pilot.hands_on(Some(display)) else {
                    continue;
                };
                let picture = hands.frame(PREVIEW_EDGE, PREVIEW_QUALITY, Some(display));
                let Ok(frame) = picture.await else { continue };
                if frame.jpeg == last {
                    continue;
                }
                last.clone_from(&frame.jpeg);
                let jpeg = frame.jpeg;
                // A picture nobody has time for is not worth waiting for.
                let _ = events.try_send(AssistantWorkerEvent::Preview {
                    run_id,
                    display,
                    jpeg,
                });
            }
        });
    }

    pub async fn close(self) {
        self.stop.cancel();
        self.pilot
            .driver()
            .destroy_virtual_display(self.display)
            .await;
    }
}

/// Move everything from the display to the real screen.
pub async fn take_over(pilot: &Arc<PilotService>, display: u32) -> Result<(), String> {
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
        return Err("there is nothing open on the background display".to_owned());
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

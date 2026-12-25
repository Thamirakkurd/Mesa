//! The planner's view of the real phone.
//!
//! - [`look`] reads the screen and takes screenshots;
//! - [`act`] taps, types and presses keys;
//! - [`open`] starts apps and links.
//!
//! All three use the direct helpers from [`crate::pilot::hands`] when one is running,
//! and the Shizuku shell otherwise. Shell commands go through the pilot's normal
//! admission, so Stop cancels them like any other tool call.

mod act;
mod look;
mod open;
#[cfg(test)]
mod tests;

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use mesa_core::assistant::commands::AssistantCmd;
use mesa_core::assistant::ElementNode;
use mesa_proto::ShizukuState;
use tokio::sync::{mpsc, oneshot};
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

use self::look::nodes;
use super::background::Second;
use super::frame_ring::{FrameRing, ScreenFrame};
use super::planner::{BoxFuture, ExecOutcome, PlannerDevice, CONFIRM_TIMEOUT};
use super::AssistantWorkerEvent;
use crate::pilot::PilotService;

/// [`PlannerDevice`] backed by the live pilot service.
pub struct PilotPlannerDevice {
    pilot: Arc<PilotService>,
    run_id: u64,
    ring: Option<FrameRing>,
    worker_tx: Option<mpsc::Sender<AssistantWorkerEvent>>,
    cancel: CancellationToken,
    /// The user asked to go faster.
    pub(super) fast: Arc<AtomicBool>,
    /// A screen of its own to work on instead of the phone's.
    second: Option<Arc<Second>>,
    /// Where the screen was just before the newest action.
    mark: AtomicU64,
    /// Size of the screen that was read last. It changes when the phone is turned.
    size: Mutex<Option<(i32, i32)>>,
    /// The screen that was read last showed only a hint in a bubble.
    tip: AtomicBool,
    packages: tokio::sync::Mutex<Option<(Instant, Vec<String>)>>,
}

impl PilotPlannerDevice {
    pub fn new(pilot: Arc<PilotService>) -> Self {
        Self {
            pilot,
            run_id: 0,
            ring: None,
            worker_tx: None,
            cancel: CancellationToken::new(),
            fast: Arc::default(),
            second: None,
            mark: AtomicU64::new(0),
            size: Mutex::new(None),
            tip: AtomicBool::new(false),
            packages: tokio::sync::Mutex::new(None),
        }
    }

    /// Bind this device to one assistant run.
    pub fn with_run(
        mut self,
        run_id: u64,
        ring: FrameRing,
        worker_tx: mpsc::Sender<AssistantWorkerEvent>,
        cancel: CancellationToken,
    ) -> Self {
        self.run_id = run_id;
        self.ring = Some(ring);
        self.worker_tx = Some(worker_tx);
        self.cancel = cancel;
        self
    }

    /// Work on this screen as soon as it is there.
    pub fn with_second(mut self, second: Option<Arc<Second>>) -> Self {
        self.second = second;
        self
    }

    /// Have the second screen again if it was lost.
    async fn keep_second(&self) {
        if let Some(second) = &self.second {
            second.keep().await;
        }
    }

    fn display(&self) -> Option<u32> {
        self.second.as_ref()?.display()
    }

    pub(super) fn bind_task(&mut self, epoch: &CancellationToken) {
        self.cancel = epoch.clone();
    }

    /// Whether looking at the screen is nearly free right now.
    pub(super) fn reads_quickly(&self) -> bool {
        self.pilot.hands_on(self.display()).is_some()
    }

    /// Wait until the screen has moved on since it was last read, at most `limit`.
    pub(super) async fn next_change(&self, limit: Duration) {
        match self.pilot.hands_on(self.display()) {
            Some(hands) => {
                let changes = hands.changes();
                changes.next(changes.mark(), limit).await;
            }
            None => tokio::time::sleep(limit).await,
        }
    }

    /// Whether shell commands may work. Without Shizuku they only cost time.
    fn has_shell(&self) -> bool {
        self.pilot.status().state == ShizukuState::Connected || self.pilot.hands().is_none()
    }

    /// Run one shell command and return what it printed.
    async fn shell(&self, command: &str) -> Result<String, String> {
        if !self.has_shell() {
            return Err("this needs Shizuku, which is not running".to_owned());
        }
        let call = self.pilot.begin_call();
        self.pilot
            .run(&call, command)
            .await
            .map(|output| output.stdout_text())
    }

    /// Wait, unless the task ends first. Returns whether it may go on.
    async fn pause(&self, time: Duration) -> bool {
        tokio::select! {
            biased;
            () = self.cancel.cancelled() => false,
            () = tokio::time::sleep(time) => true,
        }
    }

    fn remember_size(&self, width: i32, height: i32) {
        if width > 0 && height > 0 {
            *self.size.lock().unwrap_or_else(PoisonError::into_inner) = Some((width, height));
        }
    }

    /// Size of the screen in pixels.
    pub async fn read_screen_size(&self) -> (i32, i32) {
        if self.reads_quickly() {
            let screen = self.look().await;
            if screen.width > 0 && screen.height > 0 {
                return (screen.width, screen.height);
            }
        }
        if let Ok(text) = self.shell("wm size").await {
            if let Some((width, height)) = crate::pilot::burst::parse_display_size(&text) {
                if width > 0 && height > 0 {
                    return (width as i32, height as i32);
                }
            }
        }
        look::size_of(&nodes(&self.look().await.elements))
    }
}

impl PlannerDevice for PilotPlannerDevice {
    fn has_own_screen(&self) -> bool {
        self.display().is_some()
    }

    fn activity(&self) -> BoxFuture<'_, String> {
        Box::pin(self.read_activity())
    }

    fn elements(&self) -> BoxFuture<'_, Vec<ElementNode>> {
        Box::pin(async move { nodes(&self.look().await.elements) })
    }

    fn read_activity_and_elements(&self) -> BoxFuture<'_, (String, Vec<ElementNode>)> {
        Box::pin(async move {
            let screen = self.look().await;
            let elements = nodes(&screen.elements);
            (screen.activity, elements)
        })
    }

    fn screen_size(&self) -> Option<(i32, i32)> {
        *self.size.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn own_button(&self) -> Option<[i32; 4]> {
        match self.display() {
            Some(_) => None,
            None => self.pilot.dock_place(),
        }
    }

    fn uncover(&self) -> BoxFuture<'_, ()> {
        Box::pin(async move {
            if let Some([left, top, right, bottom]) = self.own_button() {
                let middle = (left + (right - left) / 2, top + (bottom - top) / 2);
                self.pilot.uncover(middle.0, middle.1).await;
            }
        })
    }

    fn shows_tip(&self) -> bool {
        self.tip.load(Ordering::Relaxed)
    }

    fn execute(&self, cmd: AssistantCmd) -> BoxFuture<'_, ExecOutcome> {
        Box::pin(async move {
            // Taken before the action, so that even an instant reaction counts.
            if let Some(hands) = self.pilot.hands_on(self.display()) {
                self.mark.store(hands.changes().mark(), Ordering::Release);
            }
            self.act(cmd).await
        })
    }

    fn confirm(&self, confirm_id: String, summary: String, reason: String) -> BoxFuture<'_, bool> {
        Box::pin(self.ask_user(confirm_id, summary, reason))
    }

    fn frame_seq(&self) -> u64 {
        self.ring.as_ref().map_or(0, FrameRing::newest_seq)
    }

    fn capture_fresh_frame(&self) -> BoxFuture<'_, Option<ScreenFrame>> {
        Box::pin(self.photograph())
    }

    fn wait_screen_change(&self, after_seq: u64) -> BoxFuture<'_, bool> {
        Box::pin(self.settle(after_seq))
    }
}

impl PilotPlannerDevice {
    /// Ask the user to approve one risky step. No answer means no.
    async fn ask_user(&self, confirm_id: String, summary: String, reason: String) -> bool {
        let Some(worker_tx) = self.worker_tx.as_ref() else {
            log::warn!("assistant confirmation {confirm_id} refused: nobody can be asked");
            return false;
        };
        let (reply, answer) = oneshot::channel();
        let event = AssistantWorkerEvent::ConfirmRequested {
            run_id: self.run_id,
            confirm_id,
            summary,
            reason,
            countdown_s: CONFIRM_TIMEOUT.as_secs(),
            reply,
        };
        let asked = async {
            worker_tx.send(event.scoped(&self.cancel)).await.ok()?;
            tokio::time::timeout(CONFIRM_TIMEOUT, answer)
                .await
                .ok()?
                .ok()
        };
        tokio::select! {
            biased;
            () = self.cancel.cancelled() => false,
            approved = asked => approved.unwrap_or(false),
        }
    }
}

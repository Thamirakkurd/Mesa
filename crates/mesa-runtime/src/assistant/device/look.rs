//! Reading the screen, taking screenshots and noticing when it has settled.

use std::sync::atomic::Ordering;
use std::time::Duration;

use mesa_core::assistant::locked::LOCKED;
use mesa_core::assistant::ElementNode;

use super::PilotPlannerDevice;
use crate::assistant::capture::{self, JPEG_QUALITY, MAX_EDGE};
use crate::assistant::frame_ring::{FrameRing, ScreenFrame};
use crate::assistant::grounder::ui_element_to_node;
use crate::assistant::planner::{OWN_SHEET, SETTLE_TIMEOUT};
use crate::pilot::apps;
use crate::pilot::changes::Settle;
use crate::pilot::hands::{HandsError, Screen};
use crate::pilot::ui_tree::{self, UiElement};

/// Longest wait for a shell screen read (the phone's own limit is 6 s).
const UI_DUMP_TIMEOUT: Duration = Duration::from_secs(10);
/// What the driver calls a background display without an app.
const NOTHING_OPEN: &str = "none/none";
/// Printed between the two halves of a combined shell read.
const SPLIT: &str = "__MESA_ACT_UI_SPLIT__";

/// Most taps show something within 150 ms. A page that loads slowly changes again
/// later, and the next step waits for its own target anyway.
const SETTLE: Settle = Settle {
    first: Duration::from_millis(450),
    quiet: Duration::from_millis(110),
    longest: Duration::from_millis(1_200),
};
const SETTLE_FAST: Settle = Settle {
    first: Duration::from_millis(300),
    quiet: Duration::from_millis(60),
    longest: Duration::from_millis(600),
};

impl PilotPlannerDevice {
    /// Read the screen as it is now. Empty when it could not be read: an older reading
    /// is never used instead, because a tap would land on what used to be there.
    pub(super) async fn look(&self) -> Screen {
        let mut screen = self.look_at_all().await;
        let ours = screen.activity.starts_with("com.thamir.mesa");
        let covered =
            ours && self.display().is_none() && self.pilot.own_sheet.load(Ordering::Relaxed);
        if covered || screen.activity == NOTHING_OPEN {
            // The list would hold the conversation itself, and a model that reads its own
            // task there presses it.
            screen.activity = OWN_SHEET.to_owned();
            screen.elements.clear();
        }
        self.tip.store(screen.tip, Ordering::Relaxed);
        screen
    }

    async fn look_at_all(&self) -> Screen {
        self.keep_second().await;
        if let Some(hands) = self.pilot.hands_on(self.display()) {
            match hands.screen(self.display()).await {
                Ok(screen) => {
                    self.remember_size(screen.width, screen.height);
                    return screen;
                }
                Err(HandsError::Locked(app)) => return locked(&app),
                Err(err) => log::debug!("assistant: cannot read the screen: {err}"),
            }
        }
        if self.display().is_some() {
            // The shell would read what the user sees.
            return Screen::default();
        }
        self.look_through_shell().await
    }

    async fn look_through_shell(&self) -> Screen {
        // Android allows one reader at a time, so a dump fails while the driver runs.
        if !self.has_shell() || self.pilot.driver().is_connected() {
            return Screen::default();
        }
        let command = format!(
            "({}); echo {SPLIT}; ({})",
            apps::CURRENT_ACTIVITY_COMMAND,
            ui_tree::UI_DUMP_COMMAND,
        );
        let call = self.pilot.begin_call();
        match self.pilot.locked_in_front(&call, self.display()).await {
            Ok(None) => {}
            Ok(Some(app)) => return locked(&app),
            Err(err) => {
                log::debug!("assistant: cannot tell which app is in front: {err}");
                return Screen::default();
            }
        }
        let output = match self
            .pilot
            .run_with_timeout(&call, &command, UI_DUMP_TIMEOUT)
            .await
        {
            Ok(output) => output.stdout_text(),
            Err(err) => {
                log::debug!("assistant: cannot read the screen: {err}");
                return Screen::default();
            }
        };
        let (activity, xml) = output.split_once(SPLIT).unwrap_or((&output, ""));
        let (width, height) = ui_tree::screen_size(xml).unwrap_or_default();
        self.remember_size(width, height);
        Screen {
            activity: apps::parse_resumed_activity(activity).unwrap_or_default(),
            width,
            height,
            tip: false,
            elements: ui_tree::parse_ui_xml(xml),
        }
    }

    /// The app in front, as `package/activity`. Empty when it cannot be read.
    pub(super) async fn read_activity(&self) -> String {
        if self.reads_quickly() {
            let activity = self.look().await.activity;
            if !activity.is_empty() {
                return activity;
            }
        }
        if self.display().is_some() {
            return String::new();
        }
        match self.shell(apps::CURRENT_ACTIVITY_COMMAND).await {
            Ok(text) => apps::parse_resumed_activity(&text).unwrap_or_default(),
            Err(err) => {
                log::debug!("assistant: cannot read the activity: {err}");
                String::new()
            }
        }
    }

    /// Take a new screenshot, or return the newest shared frame when Mesa may not.
    pub(crate) async fn photograph(&self) -> Option<ScreenFrame> {
        let ring = self.ring.as_ref()?;
        if ring.is_held().is_some() {
            return None;
        }
        if ring.projection_only() {
            return ring.newest_if_fresh();
        }
        if let Some(hands) = self.pilot.hands_on(self.display()) {
            match hands.frame(MAX_EDGE, JPEG_QUALITY, self.display()).await {
                Ok(frame) => {
                    return capture::push_current_frame(
                        ring,
                        frame.jpeg,
                        frame.width,
                        frame.height,
                    )
                    .await;
                }
                Err(HandsError::Locked(_)) => return None,
                Err(err) => log::debug!("assistant: no direct screenshot: {err}"),
            }
        }
        if !self.has_shell() || self.display().is_some() {
            return None;
        }
        match capture::capture_frame_fast(&self.pilot).await {
            Ok((jpeg, width, height, thumb)) => {
                ring.push_current(jpeg, width, height, thumb, String::new())
            }
            Err(err) => {
                log::debug!("assistant: no screenshot: {err}");
                None
            }
        }
    }

    /// Wait for the screen to react to the newest action and come to rest.
    /// Returns `false` when nothing changed.
    pub(super) async fn settle(&self, after_seq: u64) -> bool {
        let settled = async {
            if let Some(hands) = self.pilot.hands_on(self.display()) {
                let wait = if self.fast.load(Ordering::Acquire) {
                    SETTLE_FAST
                } else {
                    SETTLE
                };
                let mark = self.mark.load(Ordering::Acquire);
                return hands.changes().settle(mark, wait).await;
            }
            match self.ring.as_ref() {
                Some(ring) => self.settle_by_pictures(ring, after_seq).await,
                None => false,
            }
        };
        tokio::select! {
            biased;
            () = self.cancel.cancelled() => false,
            changed = settled => changed,
        }
    }

    /// Without change reports, comparing pictures is the only way to tell.
    async fn settle_by_pictures(&self, ring: &FrameRing, after_seq: u64) -> bool {
        if ring.projection_only() {
            return ring
                .wait_after(after_seq, true, SETTLE_TIMEOUT)
                .await
                .is_some();
        }
        let delay = if self.fast.load(Ordering::Acquire) {
            Duration::from_millis(65)
        } else {
            Duration::from_millis(220)
        };
        if ring.wait_after(after_seq, true, delay).await.is_some() {
            return true;
        }
        let taken = self.photograph().await;
        if taken.is_some_and(|frame| frame.seq > after_seq && frame.changed) {
            return true;
        }
        ring.wait_after(after_seq, true, Duration::from_millis(250))
            .await
            .is_some()
    }
}

/// All that may be known of the page of a locked app.
fn locked(app: &str) -> Screen {
    Screen {
        activity: format!("{LOCKED}{app}"),
        ..Screen::default()
    }
}

/// Number the controls the way the planner refers to them.
pub(super) fn nodes(elements: &[UiElement]) -> Vec<ElementNode> {
    let dialog = dialog_text_of(elements);
    (1..)
        .zip(elements)
        .map(|(index, element)| ui_element_to_node(element, index, &dialog))
        .collect()
}

/// The smallest screen that holds every control.
pub(super) fn size_of(elements: &[ElementNode]) -> (i32, i32) {
    elements.iter().fold((0, 0), |(width, height), element| {
        (
            width.max(element.cx.saturating_add(element.width.max(0) / 2)),
            height.max(element.cy.saturating_add(element.height.max(0) / 2)),
        )
    })
}

/// What a dialog on the screen says, or nothing when there is none.
pub(super) fn dialog_text_of(elements: &[UiElement]) -> String {
    const DIALOGS: [&str; 3] = ["Dialog", "BottomSheet", "PopupWindow"];
    let mut texts: Vec<&str> = Vec::new();
    for element in elements {
        let role = element.class_name.rsplit('.').next().unwrap_or("");
        if DIALOGS.iter().any(|dialog| role.contains(dialog)) {
            texts.extend(
                [&element.text, &element.content_desc]
                    .into_iter()
                    .filter(|label| !label.is_empty())
                    .map(String::as_str),
            );
        }
    }
    texts.join(" ")
}

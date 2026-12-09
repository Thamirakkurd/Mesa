//! Per-login driver for one managed harness PTY.
//!
//! Decodes raw PTY chunks, extracts the one OAuth URL and maintains a virtual
//! screen. On each tick it diffs the rendered frame, debounces a first-run
//! wizard step and confirms completion from on-disk credentials. The only I/O
//! is the event channel and the `ShellSession` keystroke sink.

use std::path::Path;

use mesa_proto::{HarnessId, HarnessLog};
use tokio::sync::mpsc::UnboundedSender;

use super::auth::is_signed_in;
use super::oauth_url::LoginUrlScanner;
use super::screen::VirtualScreen;
use super::spec::login_url_prefixes;
use super::wizard::{WizardAction, WizardAdvancer};
use crate::session::AuxEvent;
use crate::shell::ShellSession;

/// Frame size sent to the UI: 40 rows, 300 characters per row.
const FRAME_LINES: usize = 40;
const FRAME_LINE_LIMIT: usize = 300;
/// Unchanged ticks before a wizard step is safe to drive (250 ms per tick).
const STABLE_TICKS: u32 = 2;
/// Minimum gap between wizard actions on a still-unchanged frame.
const ACTION_GAP_TICKS: u32 = 6;
/// Interval between on-disk credential checks (4 ticks = 1 s).
const DISK_CHECK_TICKS: u32 = 4;
/// Consecutive confirming checks before a login is declared complete.
const DISK_HITS_REQUIRED: u8 = 2;

/// Owns the scanners, screen and wizard for a single login session.
pub(super) struct LoginDriver {
    id: HarnessId,
    tx: UnboundedSender<AuxEvent>,
    scanner: LoginUrlScanner,
    screen: VirtualScreen,
    wizard: WizardAdvancer,
    carry: Vec<u8>,
    last_frame: String,
    stable_ticks: u32,
    acted_ticks: Option<u32>,
    /// Monotonic tick count used for the action gap and disk check interval.
    tick: u32,
    oauth_passed: bool,
    disk_hits: u8,
}

impl LoginDriver {
    pub(super) fn new(id: HarnessId, tx: UnboundedSender<AuxEvent>) -> Self {
        Self {
            id,
            tx,
            scanner: LoginUrlScanner::new(login_url_prefixes(id)),
            screen: VirtualScreen::new(),
            wizard: WizardAdvancer::new(id),
            carry: Vec::new(),
            last_frame: String::new(),
            stable_ticks: 0,
            acted_ticks: None,
            tick: 0,
            oauth_passed: false,
            disk_hits: 0,
        }
    }

    /// The user typed a one-time code, so the OAuth hand-off has happened.
    pub(super) fn note_code_submitted(&mut self) {
        self.oauth_passed = true;
    }

    /// Decode one chunk, relay an OSC-8 URL (raw text first), then repaint.
    pub(super) fn on_output(&mut self, bytes: &[u8]) {
        let text = self.decode(bytes);
        if let Some(url) = self.scanner.push(&text) {
            let _ = self.tx.send(AuxEvent::HarnessLoginUrl { id: self.id, url });
            self.oauth_passed = true;
        }
        self.screen.feed(&text);
    }

    /// Drive one 250 ms tick; true means the login is complete.
    pub(super) fn on_tick(
        &mut self,
        session: &ShellSession,
        rootfs: &Path,
        data_dir: &Path,
    ) -> bool {
        self.tick = self.tick.saturating_add(1);
        let _ = self.render_tick();
        let frame = self.last_frame.clone();
        if self.advance_wizard(session, &frame) {
            return true;
        }
        self.check_disk(&frame, rootfs, data_dir)
    }

    /// Emit a changed frame once and reset the debounce counters; otherwise
    /// just count this tick as stable. Returns the new frame, if any.
    fn render_tick(&mut self) -> Option<String> {
        let frame = self.screen.frame(FRAME_LINES, FRAME_LINE_LIMIT);
        if frame == self.last_frame {
            self.stable_ticks = self.stable_ticks.saturating_add(1);
            return None;
        }
        self.log(true, &frame);
        self.last_frame = frame.clone();
        self.stable_ticks = 0;
        self.acted_ticks = None;
        Some(frame)
    }

    /// Send the next harmless wizard key once the frame has settled.
    fn advance_wizard(&mut self, session: &ShellSession, frame: &str) -> bool {
        if self.stable_ticks < STABLE_TICKS || self.action_pending() {
            return false;
        }
        match self.wizard.step(frame) {
            Some(WizardAction::Send { bytes, note }) => {
                let _ = session.write_input(bytes.to_vec());
                self.log(false, &format!("↳ {note}"));
                self.acted_ticks = Some(self.tick);
            }
            Some(WizardAction::Hint(hint)) => self.log(false, hint),
            Some(WizardAction::Complete) => return true,
            None => {}
        }
        false
    }

    /// True while the last wizard action is still too recent on this frame.
    fn action_pending(&self) -> bool {
        self.acted_ticks
            .is_some_and(|at| self.tick.saturating_sub(at) < ACTION_GAP_TICKS)
    }

    /// Confirm completion from real credentials once the wizard is gone.
    fn check_disk(&mut self, frame: &str, rootfs: &Path, data_dir: &Path) -> bool {
        if !self.tick.is_multiple_of(DISK_CHECK_TICKS) {
            return false;
        }
        let signed = self.oauth_passed
            && !self.wizard.prompt_visible(frame)
            && is_signed_in(self.id, rootfs, data_dir);
        self.disk_hits = if signed {
            self.disk_hits.saturating_add(1)
        } else {
            0
        };
        self.disk_hits >= DISK_HITS_REQUIRED
    }

    /// Decode one PTY chunk, carrying an incomplete trailing UTF-8 scalar.
    fn decode(&mut self, bytes: &[u8]) -> String {
        let mut combined = std::mem::take(&mut self.carry);
        combined.extend_from_slice(bytes);
        match std::str::from_utf8(&combined) {
            Ok(text) => {
                self.carry.clear();
                text.to_owned()
            }
            Err(err) => {
                let valid = err.valid_up_to();
                if err.error_len().is_none() {
                    self.carry.extend_from_slice(&combined[valid..]);
                    String::from_utf8_lossy(&combined[..valid]).into_owned()
                } else {
                    self.carry.clear();
                    String::from_utf8_lossy(&combined).into_owned()
                }
            }
        }
    }

    fn log(&self, screen: bool, line: &str) {
        let _ = self.tx.send(AuxEvent::HarnessLog(HarnessLog {
            id: self.id,
            line: line.to_owned(),
            screen,
        }));
    }

    pub(super) fn finish(&self, signed_in: bool) {
        let _ = self.tx.send(AuxEvent::HarnessLoginFinished {
            id: self.id,
            signed_in,
        });
    }
}

#[cfg(test)]
mod tests {
    use mesa_proto::HarnessId;
    use tokio::sync::mpsc;

    use super::LoginDriver;
    use crate::session::AuxEvent;

    fn driver() -> (LoginDriver, mpsc::UnboundedReceiver<AuxEvent>) {
        let (tx, rx) = mpsc::unbounded_channel();
        (LoginDriver::new(HarnessId::Agy, tx), rx)
    }

    fn frames(rx: &mut mpsc::UnboundedReceiver<AuxEvent>) -> Vec<String> {
        let mut found = Vec::new();
        while let Ok(event) = rx.try_recv() {
            match event {
                AuxEvent::HarnessLog(log) if log.screen => found.push(log.line),
                _ => {}
            }
        }
        found
    }

    #[test]
    fn full_screen_redraw_yields_one_replacement_frame() {
        let (mut driver, mut rx) = driver();
        driver.screen.feed("old line one\nold line two");
        assert_eq!(
            driver.render_tick().as_deref(),
            Some("old line one\nold line two")
        );
        assert_eq!(frames(&mut rx), vec!["old line one\nold line two"]);

        // Ink redraws the whole screen with `ESC[2J ESC[H`; the new prompt
        // replaces the old rows instead of stacking on top of them.
        driver.screen.feed("\x1b[2J\x1b[Hnew prompt\n> Confirm");
        assert_eq!(
            driver.render_tick().as_deref(),
            Some("new prompt\n> Confirm")
        );
        assert_eq!(frames(&mut rx), vec!["new prompt\n> Confirm"]);
    }

    #[test]
    fn duplicate_redraw_and_unchanged_frame_are_not_re_emitted() {
        let (mut driver, mut rx) = driver();
        let prompt = "Select login method:\n> 1. Google OAuth";
        driver.screen.feed(prompt);
        assert_eq!(driver.render_tick().as_deref(), Some(prompt));
        assert_eq!(frames(&mut rx), vec![prompt]);

        // The CLI paints the identical screen again after a keystroke.
        let redraw = format!("\x1b[2J\x1b[H{prompt}");
        driver.screen.feed(&redraw);
        assert_eq!(driver.render_tick(), None);
        assert!(frames(&mut rx).is_empty());
        assert_eq!(driver.screen.frame(40, 300), prompt);
        assert_eq!(driver.stable_ticks, 1);
    }
}

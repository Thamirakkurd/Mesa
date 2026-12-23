//! Per-login driver for one managed harness PTY.
//!
//! Decodes raw PTY chunks, extracts the one OAuth URL and maintains a virtual
//! screen. On each tick it diffs the rendered frame, debounces a first-run
//! wizard step and confirms completion from on-disk credentials. The only I/O
//! is the event channel and the `ShellSession` keystroke sink.

use std::path::Path;
use std::time::SystemTime;

use mesa_proto::{HarnessId, HarnessLog};
use tokio::sync::mpsc::UnboundedSender;

use super::auth::{credentials_written, is_signed_in};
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
/// After so many unchanged ticks (20 s) a question of the CLI that Mesa cannot answer no
/// longer holds up a sign-in that is already on the disk.
const STUCK_TICKS: u32 = 80;
/// A line of dashes as wide as the PTY would fill half a phone.
const RULE_WIDTH: usize = 32;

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
    /// When the credentials from before this login were written.
    old_credentials: Option<SystemTime>,
}

impl LoginDriver {
    pub(super) fn new(
        id: HarnessId,
        tx: UnboundedSender<AuxEvent>,
        old_credentials: Option<SystemTime>,
    ) -> Self {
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
            old_credentials,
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
        self.log(true, &shorten_rules(&frame));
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
        let waits = self.wizard.prompt_visible(frame) && self.stable_ticks < STUCK_TICKS;
        let signed = self.oauth_passed && !waits && self.is_signed_in_now(rootfs, data_dir);
        self.disk_hits = if signed {
            self.disk_hits.saturating_add(1)
        } else {
            0
        };
        self.disk_hits >= DISK_HITS_REQUIRED
    }

    /// Signed in by this login: credentials that were there before prove nothing.
    fn is_signed_in_now(&self, rootfs: &Path, data_dir: &Path) -> bool {
        match credentials_written(self.id, rootfs) {
            Some(written) => self.old_credentials.is_none_or(|old| written > old),
            None => is_signed_in(self.id, rootfs, data_dir),
        }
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

/// Cut long lines of dashes.
fn shorten_rules(frame: &str) -> String {
    let is_rule = |line: &str| {
        line.chars().count() > RULE_WIDTH
            && line.chars().all(|c| matches!(c, '-' | '─' | '━' | '═'))
    };
    let lines = frame.lines().map(|line| match is_rule(line.trim()) {
        true => line.trim().chars().take(RULE_WIDTH).collect(),
        false => line.to_owned(),
    });
    lines.collect::<Vec<String>>().join("\n")
}

#[cfg(test)]
mod tests {
    use mesa_proto::HarnessId;
    use tokio::sync::mpsc;

    use super::LoginDriver;
    use crate::session::AuxEvent;

    fn driver() -> (LoginDriver, mpsc::UnboundedReceiver<AuxEvent>) {
        let (tx, rx) = mpsc::unbounded_channel();
        (LoginDriver::new(HarnessId::Agy, tx, None), rx)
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
    fn long_rules_are_cut() {
        let frame = format!("Terms\n{}\n  - a point\n{}", "-".repeat(300), "─".repeat(8));
        let cut = super::shorten_rules(&frame);
        assert_eq!(
            cut,
            format!("Terms\n{}\n  - a point\n{}", "-".repeat(32), "─".repeat(8))
        );
    }

    #[test]
    fn a_question_does_not_hold_up_a_sign_in_that_is_done() {
        let rootfs = tempfile::tempdir().expect("rootfs");
        let data = tempfile::tempdir().expect("data");
        let dir = rootfs.path().join("root/.gemini");
        std::fs::create_dir_all(&dir).expect("folder");
        std::fs::write(dir.join("oauth_creds.json"), "{\"a\":1}").expect("old credentials");
        let old = super::credentials_written(HarnessId::Agy, rootfs.path());
        assert!(old.is_some());

        let (tx, _rx) = mpsc::unbounded_channel();
        let mut driver = LoginDriver::new(HarnessId::Agy, tx, old);
        driver.note_code_submitted();
        let question = "Terms of Service & Data Use\n  Something new";
        let check = |driver: &mut LoginDriver| {
            driver.tick = 4;
            driver.check_disk(question, rootfs.path(), data.path())
                || driver.check_disk(question, rootfs.path(), data.path())
        };
        // Credentials from before this login prove nothing.
        driver.stable_ticks = super::STUCK_TICKS;
        assert!(!check(&mut driver));
        let new = old.expect("time") + std::time::Duration::from_secs(5);
        let file = std::fs::File::options()
            .write(true)
            .open(dir.join("oauth_creds.json"));
        file.expect("file").set_modified(new).expect("time");
        driver.stable_ticks = 3;
        assert!(!check(&mut driver));
        driver.stable_ticks = super::STUCK_TICKS;
        assert!(check(&mut driver));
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

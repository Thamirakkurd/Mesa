//! The production phone driver: Shizuku-backed reads and input (Mesa 17).
//!
//! It reuses the §25 primitives: one admitted [`PilotCall`], a fingerprint
//! (foreground package, display size, rotation) taken before and after every
//! dump, the shared `uiautomator` parser and the shared input commands. Nothing
//! here takes a coordinate from the model: a tap names a control of a stored
//! observation, and the control's bounds never leave this file.
//!
//! At every dispatch it re-checks the target app, the display, the lock state,
//! cancellation and the bounds of Mesa's own overlay. When Shizuku is not
//! connected every call fails with the one sentence that says what to connect,
//! and the rest of the assistant (answers, opening apps) keeps working.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use mesa_core::pilot_live_session::ScreenRead;
use tokio_util::sync::CancellationToken;

use super::{Control, DriverError, Editor, Fut, PhoneDriver, ScreenView};
use crate::pilot::input::{
    clear_field_command, input_failed, safe_type_plan, swipe_command, tap_command, TypePlan,
};
use crate::pilot::live::{
    admit_live_run, dump_command, dump_path, excluded_package, outline_payload, owner_tag,
    parse_fingerprint, parse_live_tree, LiveFingerprint, LivePlan, LiveTree, Rect,
    FINGERPRINT_COMMAND,
};
use crate::pilot::session_view::{build_session_read, centre_of};
use crate::pilot::{PilotCall, PilotService};

const READ_LIMIT: Duration = Duration::from_secs(8);
const DUMP_LIMIT: Duration = Duration::from_secs(9);
const INPUT_LIMIT: Duration = Duration::from_secs(10);
const CLEANUP_LIMIT: Duration = Duration::from_secs(5);
const SWIPE_MS: u32 = 300;
/// How long the person's own surface may still be in front after a hand-off.
const SURFACE_WAIT: Duration = Duration::from_millis(300);
const SURFACE_TRIES: u32 = 8;
/// The settle time after an input before the next read.
const SETTLE: Duration = Duration::from_millis(350);
/// How long a target outline flashes before it clears.
const OUTLINE_FLASH: Duration = Duration::from_millis(900);
/// Draw one assistant-owned outline. Payload: run id, newline, `left top right bottom`.
const HOST_LIVE_OUTLINE: &str = "assistant_outline";
/// Remove the assistant outline. Payload: the run id.
const HOST_LIVE_OUTLINE_CLEAR: &str = "assistant_outline_clear";

const NO_SHIZUKU: &str = "Reading and tapping other apps needs Shizuku, and it is not connected. \
                          Connect it in Settings, Assistant, under Advanced. I can still answer \
                          questions and open apps.";
const NO_SHELL: &str =
    "The Shizuku shell did not start, so I cannot read or tap. Check Shizuku in \
                        Settings, Assistant, under Advanced.";
const LOCK_COMMAND: &str = "dumpsys window | grep -E \
                            \"mShowingLockscreen|mDreamingLockscreen|isKeyguardShowing\"";

/// The bounds and display of the last observation, kept for the tap that names it.
struct Cached {
    id: u64,
    rects: Vec<Rect>,
    fingerprint: LiveFingerprint,
    /// The control identity (label and full bounds) behind each rect index, so
    /// a tap can be re-matched against a fresh tree instead of trusting the
    /// cached rectangle alone.
    controls: Vec<SeenControl>,
}

/// One control as it was read: its label and where it was.
#[derive(Debug, Clone, PartialEq, Eq)]
struct SeenControl {
    label: String,
    rect: Rect,
}

impl SeenControl {
    /// Same control: same label and the same place, give or take a few pixels.
    fn same_as(&self, other: &SeenControl) -> bool {
        self.label == other.label && near(self.rect, other.rect)
    }
}

fn near(a: Rect, b: Rect) -> bool {
    const SLACK: i32 = 6;
    (a.0 - b.0).abs() <= SLACK
        && (a.1 - b.1).abs() <= SLACK
        && (a.2 - b.2).abs() <= SLACK
        && (a.3 - b.3).abs() <= SLACK
}

/// Shizuku-backed [`PhoneDriver`]. One per assistant session.
pub struct PilotDriver {
    pilot: Arc<PilotService>,
    run_id: String,
    generation_id: u64,
    token: CancellationToken,
    call: tokio::sync::Mutex<Option<Arc<PilotCall>>>,
    last: Mutex<Option<Cached>>,
    seq: AtomicU64,
    overlay: Mutex<Option<Rect>>,
    /// Latest outline flash. A newer observation or Stop bumps it so an old
    /// clear can never wipe the new outline.
    outline_seq: Arc<AtomicU64>,
}

impl PilotDriver {
    /// A driver bound to one session token: Stop cancels it and every call fails.
    pub fn new(
        pilot: Arc<PilotService>,
        run_id: String,
        generation_id: u64,
        token: CancellationToken,
    ) -> Self {
        Self {
            pilot,
            run_id,
            generation_id,
            token,
            call: tokio::sync::Mutex::new(None),
            last: Mutex::new(None),
            seq: AtomicU64::new(0),
            overlay: Mutex::new(None),
            outline_seq: Arc::new(AtomicU64::new(0)),
        }
    }

    /// Mesa's own overlay bounds, so a tap under it is refused.
    pub fn set_overlay(&self, rect: Option<Rect>) {
        let mut overlay = self.overlay.lock().unwrap_or_else(PoisonError::into_inner);
        *overlay = rect;
    }

    /// Release the Pilot call and the dump file. Safe to call twice.
    pub async fn release(&self) {
        let call = self.call.lock().await.take();
        if call.is_some() {
            self.pilot
                .run_cleanup(&format!("rm -f {}", dump_path(&self.run_id)), CLEANUP_LIMIT)
                .await;
        }
        drop(call);
        self.pilot
            .release_owner(&owner_tag(&self.run_id), self.generation_id);
    }

    /// The admitted call, admitted and warmed on first use.
    async fn ready(&self) -> Result<Arc<PilotCall>, DriverError> {
        if self.token.is_cancelled() {
            return Err(DriverError::Cancelled);
        }
        let mut slot = self.call.lock().await;
        if let Some(call) = slot.as_ref() {
            return Ok(Arc::clone(call));
        }
        if !self.pilot.status().state.connected() {
            return Err(DriverError::Unavailable(NO_SHIZUKU.to_owned()));
        }
        let plan = LivePlan {
            run_id: self.run_id.clone(),
            generation_id: self.generation_id,
            label: String::new(),
        };
        let call =
            admit_live_run(&self.pilot, &plan, &self.token).map_err(DriverError::Unavailable)?;
        if self.pilot.warm_up_for(&call).await.is_err() {
            return Err(DriverError::Unavailable(NO_SHELL.to_owned()));
        }
        let call = Arc::new(call);
        *slot = Some(Arc::clone(&call));
        Ok(call)
    }

    async fn fingerprint(&self, call: &PilotCall) -> Result<LiveFingerprint, DriverError> {
        if call.ensure_live().is_err() {
            return Err(DriverError::Cancelled);
        }
        let output = self
            .pilot
            .run_with_timeout(call, FINGERPRINT_COMMAND, READ_LIMIT)
            .await
            .map_err(|_| DriverError::Unreadable)?;
        parse_fingerprint(&output.stdout_text()).ok_or(DriverError::Unreadable)
    }

    /// Before any read or input: the phone is unlocked and Stop has not fired.
    async fn unlocked(&self, call: &PilotCall) -> Result<(), DriverError> {
        if call.ensure_live().is_err() {
            return Err(DriverError::Cancelled);
        }
        // A phone whose lock state cannot be read is treated as locked.
        let output = self
            .pilot
            .run_with_timeout(call, LOCK_COMMAND, READ_LIMIT)
            .await
            .map_err(|_| DriverError::Locked)?;
        if is_locked(&output.stdout_text()) {
            Err(DriverError::Locked)
        } else {
            Ok(())
        }
    }

    /// The dispatch-time check shared by every input: Stop, lock, the same app on
    /// the same display as the observation it came from.
    async fn recheck(
        &self,
        call: &PilotCall,
        expect: &str,
        observation: Option<u64>,
    ) -> Result<Option<Rect>, DriverError> {
        self.unlocked(call).await?;
        let now = self.fingerprint(call).await?;
        if now.package != expect {
            return Err(DriverError::WrongApp {
                expected: expect.to_owned(),
                found: now.package,
            });
        }
        let Some(observation) = observation else {
            return Ok(None);
        };
        let screen = {
            let last = self.last.lock().unwrap_or_else(PoisonError::into_inner);
            let Some(cached) = last.as_ref().filter(|cached| cached.id == observation) else {
                return Err(DriverError::Failed(
                    "That screen is out of date. Read it again.".to_owned(),
                ));
            };
            let moved = cached.fingerprint.screen != now.screen
                || cached.fingerprint.rotation != now.rotation;
            if moved {
                return Err(DriverError::Failed(
                    "The display changed since I read it. Read it again.".to_owned(),
                ));
            }
            cached.fingerprint.screen
        };
        Ok(Some(screen))
    }

    async fn input(&self, call: &PilotCall, command: &str) -> Result<(), DriverError> {
        match self
            .pilot
            .run_with_timeout(call, command, INPUT_LIMIT)
            .await
        {
            Ok(output) if !input_failed(&output) => Ok(()),
            Ok(_) => Err(DriverError::Failed(
                "The phone rejected the input.".to_owned(),
            )),
            Err(why) if crate::pilot::rish::is_not_sent(&why) => Err(DriverError::Cancelled),
            Err(_) => Err(DriverError::Failed("The input did not finish.".to_owned())),
        }
    }

    fn covered(&self, rect: Rect) -> bool {
        let overlay = self.overlay.lock().unwrap_or_else(PoisonError::into_inner);
        overlay.is_some_and(|mine| overlaps(mine, rect))
    }

    /// Read the bound app now and report its focused editor (if any) and
    /// whether a password field is on screen. Called right before typing.
    async fn focused_editor(
        &self,
        call: &PilotCall,
        expect: &str,
    ) -> Result<(Option<Editor>, bool), DriverError> {
        let dump = self
            .pilot
            .run_with_timeout(call, &dump_command(&self.run_id), DUMP_LIMIT)
            .await
            .map_err(|_| DriverError::Unreadable)?;
        let now = self.fingerprint(call).await?;
        if now.package != expect {
            return Err(DriverError::WrongApp {
                expected: expect.to_owned(),
                found: now.package,
            });
        }
        let tree = parse_live_tree(&dump.stdout_text()).map_err(|_| DriverError::Unreadable)?;
        let (editors, has_password) = editors_of(&tree, &now);
        Ok((
            editors.into_iter().find(|editor| editor.focused),
            has_password,
        ))
    }

    /// Read the bound app afresh and locate the control the observation named,
    /// by identity and bounds, on the same window and rotation. A control that
    /// moved, changed label or vanished is refused rather than tapped where it
    /// used to be.
    async fn relive_target(
        &self,
        call: &PilotCall,
        expect: &str,
        observation: u64,
        control: u32,
    ) -> Result<(Rect, LiveFingerprint), DriverError> {
        let (was, fingerprint) = {
            let last = self.last.lock().unwrap_or_else(PoisonError::into_inner);
            let Some(cached) = last.as_ref().filter(|cached| cached.id == observation) else {
                return Err(DriverError::Failed(
                    "That screen is out of date. Read it again.".to_owned(),
                ));
            };
            let index = usize::try_from(control).ok();
            let Some(seen) = index.and_then(|at| cached.controls.get(at)) else {
                return Err(DriverError::Failed("That control is gone.".to_owned()));
            };
            (seen.clone(), cached.fingerprint.clone())
        };
        let dump = self
            .pilot
            .run_with_timeout(call, &dump_command(&self.run_id), DUMP_LIMIT)
            .await
            .map_err(|_| DriverError::Unreadable)?;
        let now = self.fingerprint(call).await?;
        if now.package != expect {
            return Err(DriverError::WrongApp {
                expected: expect.to_owned(),
                found: now.package,
            });
        }
        if now.rotation != fingerprint.rotation || now.screen != fingerprint.screen {
            return Err(DriverError::Failed(
                "The display changed since I read it. Read it again.".to_owned(),
            ));
        }
        let tree = parse_live_tree(&dump.stdout_text()).map_err(|_| DriverError::Unreadable)?;
        let read = build_session_read(&tree, &now, observation);
        let ScreenRead::Complete(observation_read) = &read.screen else {
            return Err(DriverError::Unreadable);
        };
        let fresh = observation_read
            .controls
            .iter()
            .filter_map(|control| {
                let rect = read.rects.get(control.id as usize)?;
                Some(SeenControl {
                    label: control.label.clone(),
                    rect: *rect,
                })
            })
            .find(|seen| seen.same_as(&was));
        match fresh {
            Some(seen) => Ok((seen.rect, now)),
            None => Err(DriverError::Failed(
                "That control changed or is no longer on screen, so I did not tap. \
                 Read the screen again."
                    .to_owned(),
            )),
        }
    }
}

impl PhoneDriver for PilotDriver {
    fn foreground(&self) -> Fut<'_, Result<String, DriverError>> {
        Box::pin(async move {
            let call = self.ready().await?;
            // The person's own surface may still be closing after a hand-off.
            for _ in 0..SURFACE_TRIES {
                let now = self.fingerprint(&call).await?;
                if !is_mesa(&now.package) {
                    return Ok(now.package);
                }
                tokio::time::sleep(SURFACE_WAIT).await;
            }
            Err(DriverError::Failed(
                "Mesa is still in front, so I cannot see another app.".to_owned(),
            ))
        })
    }

    fn read<'a>(&'a self, expect: &'a str) -> Fut<'a, Result<ScreenView, DriverError>> {
        Box::pin(async move {
            let call = self.ready().await?;
            self.unlocked(&call).await?;
            let before = self.fingerprint(&call).await?;
            if before.package != expect {
                return Err(DriverError::WrongApp {
                    expected: expect.to_owned(),
                    found: before.package,
                });
            }
            let dump = self
                .pilot
                .run_with_timeout(&call, &dump_command(&self.run_id), DUMP_LIMIT)
                .await
                .map_err(|_| DriverError::Unreadable)?;
            let after = self.fingerprint(&call).await?;
            if after != before {
                return Err(DriverError::Unreadable);
            }
            let tree = parse_live_tree(&dump.stdout_text()).map_err(|_| DriverError::Unreadable)?;
            let id = self.seq.fetch_add(1, Ordering::SeqCst) + 1;
            let read = build_session_read(&tree, &before, id);
            let ScreenRead::Complete(observation) = &read.screen else {
                return Err(DriverError::Unreadable);
            };
            let controls = observation
                .controls
                .iter()
                .filter_map(|control| {
                    let rect = *read.rects.get(control.id as usize)?;
                    Some(SeenControl {
                        label: control.label.clone(),
                        rect,
                    })
                })
                .collect();
            let listed = observation
                .controls
                .iter()
                .map(|control| Control {
                    id: control.id,
                    label: control.label.clone(),
                })
                .collect();
            let (editors, has_password) = editors_of(&tree, &before);
            {
                let mut last = self.last.lock().unwrap_or_else(PoisonError::into_inner);
                *last = Some(Cached {
                    id,
                    rects: read.rects.clone(),
                    fingerprint: before.clone(),
                    controls,
                });
            }
            Ok(ScreenView {
                observation: id,
                package: before.package,
                controls: listed,
                text: read.readable.clone(),
                editors,
                has_password,
                truncated: read.truncated,
            })
        })
    }

    fn tap<'a>(
        &'a self,
        expect: &'a str,
        observation: u64,
        control: u32,
    ) -> Fut<'a, Result<(), DriverError>> {
        Box::pin(async move {
            let call = self.ready().await?;
            self.recheck(&call, expect, Some(observation)).await?;
            // Re-match the control against a fresh tree before touching it.
            let (rect, _) = self
                .relive_target(&call, expect, observation, control)
                .await?;
            if self.covered(rect) {
                return Err(DriverError::Failed(
                    "A Mesa overlay is over that control, so I did not tap.".to_owned(),
                ));
            }
            let (x, y) = centre_of(rect);
            self.input(&call, &tap_command(x, y, None)).await?;
            tokio::time::sleep(SETTLE).await;
            Ok(())
        })
    }

    fn scroll<'a>(
        &'a self,
        expect: &'a str,
        observation: u64,
        down: bool,
    ) -> Fut<'a, Result<(), DriverError>> {
        Box::pin(async move {
            let call = self.ready().await?;
            let Some(screen) = self.recheck(&call, expect, Some(observation)).await? else {
                return Err(DriverError::Unreadable);
            };
            let x = (screen.0 + screen.2) / 2;
            let height = screen.3 - screen.1;
            let (from, to) = if down {
                (screen.1 + height * 3 / 4, screen.1 + height / 4)
            } else {
                (screen.1 + height / 4, screen.1 + height * 3 / 4)
            };
            self.input(&call, &swipe_command(x, from, x, to, Some(SWIPE_MS), None))
                .await?;
            tokio::time::sleep(SETTLE).await;
            Ok(())
        })
    }

    fn insert<'a>(
        &'a self,
        expect: &'a str,
        text: &'a str,
        replace: bool,
    ) -> Fut<'a, Result<(), DriverError>> {
        Box::pin(async move {
            let call = self.ready().await?;
            self.recheck(&call, expect, None).await?;
            // The editor must still be focused before anything is cleared or
            // typed, and a password field is never typed into.
            let (editor, has_password) = self.focused_editor(&call, expect).await?;
            if has_password {
                return Err(DriverError::Failed(
                    "That looks like a password field, so I did not type.".to_owned(),
                ));
            }
            let Some(editor) = editor else {
                return Err(DriverError::Failed(
                    "No text field has focus, so I did not type.".to_owned(),
                ));
            };
            if replace && !editor.text.is_empty() {
                let count = u32::try_from(editor.text.chars().count() + 16).unwrap_or(u32::MAX);
                self.input(&call, &clear_field_command(Some(count), None))
                    .await?;
            }
            let plan = safe_type_plan(text, None);
            let commands: Vec<String> = match &plan {
                TypePlan::Input(command) => vec![command.clone()],
                TypePlan::Clipboard { set, paste } => vec![set.clone(), paste.clone()],
            };
            for command in commands {
                self.input(&call, &command).await?;
            }
            tokio::time::sleep(SETTLE).await;
            Ok(())
        })
    }

    fn back<'a>(&'a self, expect: &'a str) -> Fut<'a, Result<(), DriverError>> {
        Box::pin(async move {
            let call = self.ready().await?;
            self.recheck(&call, expect, None).await?;
            self.input(&call, "input keyevent 4").await?;
            tokio::time::sleep(SETTLE).await;
            Ok(())
        })
    }

    fn highlight(&self, observation: u64, control: u32) -> Fut<'_, ()> {
        Box::pin(async move {
            // Reuse Pilot's own outline path: the same live target, drawn by
            // the assistant's overlay without a second pill.
            if self.ready().await.is_err() {
                return;
            }
            let rect = {
                let last = self.last.lock().unwrap_or_else(PoisonError::into_inner);
                last.as_ref()
                    .filter(|cached| cached.id == observation)
                    .and_then(|cached| cached.rects.get(control as usize).copied())
            };
            let Some(rect) = rect else {
                return;
            };
            let payload = outline_payload(&self.run_id, rect);
            self.pilot.emit_host_request(HOST_LIVE_OUTLINE, &payload);
            // A flash: the outline clears itself after about a second, and any
            // new observation or Stop replaces it. The clear runs detached so
            // the 900 ms never sits on the model's awaited path.
            let flash = self.outline_seq.fetch_add(1, Ordering::SeqCst) + 1;
            let outline_seq = Arc::clone(&self.outline_seq);
            let pilot = Arc::clone(&self.pilot);
            let run_id = self.run_id.clone();
            tokio::spawn(async move {
                tokio::time::sleep(OUTLINE_FLASH).await;
                if outline_seq.load(Ordering::SeqCst) == flash {
                    pilot.emit_host_request(HOST_LIVE_OUTLINE_CLEAR, &run_id);
                }
            });
        })
    }

    fn underlying(&self) -> Fut<'_, Option<(String, String)>> {
        Box::pin(async move {
            let call = self.ready().await.ok()?;
            for _ in 0..SURFACE_TRIES {
                let now = self.fingerprint(&call).await.ok()?;
                if !is_mesa(&now.package) {
                    if excluded_package(&now.package) {
                        return None;
                    }
                    let label = pretty_label(&now.package);
                    return Some((now.package, label));
                }
                tokio::time::sleep(SURFACE_WAIT).await;
            }
            None
        })
    }
}

/// Mesa's own windows, and nothing else, are never the app to drive.
fn is_mesa(package: &str) -> bool {
    package.starts_with("com.thamir.mesa")
}

/// A readable name for a package when no launcher label is at hand.
pub fn pretty_label(package: &str) -> String {
    let tail = package.rsplit('.').next().unwrap_or(package);
    let mut chars = tail.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => package.to_owned(),
    }
}

/// Whether the keyguard output says the phone is locked or dreaming.
pub fn is_locked(output: &str) -> bool {
    output.lines().any(|line| {
        let line = line.trim();
        [
            "mShowingLockscreen",
            "mDreamingLockscreen",
            "isKeyguardShowing",
        ]
        .iter()
        .any(|key| line.contains(key) && line.contains("=true"))
    })
}

fn overlaps(a: Rect, b: Rect) -> bool {
    a.0 < b.2 && b.0 < a.2 && a.1 < b.3 && b.1 < a.3
}

/// The text fields of the bound app and whether any password field is on screen.
fn editors_of(tree: &LiveTree, fingerprint: &LiveFingerprint) -> (Vec<Editor>, bool) {
    let mut editors = Vec::new();
    let mut has_password = false;
    for node in &tree.nodes {
        if node.package != fingerprint.package || node.hidden {
            continue;
        }
        if node.password || node.under_password {
            has_password = true;
            continue;
        }
        let field = node.class.ends_with("EditText") || node.class.contains("AutoCompleteText");
        if field && node.enabled && editors.len() < 8 {
            editors.push(Editor {
                text: node.text.clone(),
                focused: node.focused,
            });
        }
    }
    (editors, has_password)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pilot::live::parse_live_tree;

    #[test]
    fn a_locked_phone_is_read_from_the_keyguard_flags() {
        assert!(is_locked(
            "  mShowingLockscreen=true\n  mDreamingLockscreen=false"
        ));
        assert!(is_locked("isKeyguardShowing=true"));
        assert!(!is_locked(
            "mShowingLockscreen=false\nmDreamingLockscreen=false"
        ));
        assert!(!is_locked(""));
    }

    #[test]
    fn mesa_is_never_the_app_to_drive() {
        assert!(is_mesa("com.thamir.mesa"));
        assert!(is_mesa("com.thamir.mesa.assistant"));
        assert!(!is_mesa("com.android.chrome"));
    }

    #[test]
    fn a_package_gets_a_plain_label() {
        assert_eq!(pretty_label("com.android.chrome"), "Chrome");
        assert_eq!(pretty_label("notes"), "Notes");
    }

    #[test]
    fn overlay_overlap_is_strict() {
        assert!(overlaps((0, 0, 100, 100), (50, 50, 150, 150)));
        assert!(!overlaps((0, 0, 100, 100), (100, 0, 200, 100)));
    }

    #[test]
    fn text_fields_and_password_fields_are_told_apart() {
        let xml = concat!(
            "<?xml version='1.0'?><hierarchy rotation=\"0\">",
            "<node class=\"android.widget.EditText\" package=\"com.fake.msg\" text=\"Hi\" ",
            "enabled=\"true\" focused=\"true\" bounds=\"[0,0][100,50]\" />",
            "<node class=\"android.widget.EditText\" package=\"com.fake.msg\" text=\"\" ",
            "password=\"true\" enabled=\"true\" bounds=\"[0,60][100,110]\" />",
            "</hierarchy>"
        );
        let tree = parse_live_tree(xml).expect("a tree");
        let fingerprint = LiveFingerprint {
            package: "com.fake.msg".to_owned(),
            screen: (0, 0, 100, 200),
            rotation: "0".to_owned(),
        };
        let (editors, has_password) = editors_of(&tree, &fingerprint);
        assert!(has_password);
        assert_eq!(editors.len(), 1);
        assert_eq!(editors[0].text, "Hi");
        assert!(editors[0].focused);
    }
}

//! Touch, typing and keys.

use std::time::Duration;

use mesa_core::assistant::commands::AssistantCmd;
use mesa_core::assistant::stroke::Stroke;

use super::PilotPlannerDevice;
use crate::assistant::planner::ExecOutcome;
use crate::pilot::apps::launch_output_failed;
use crate::pilot::hands::{Hands, HandsError};
use crate::pilot::input;

/// How long the finger is down for one scroll.
const SCROLL_MS: u32 = 280;
/// The same for a short one. A quick finger would give the page a swing.
const SHORT_SCROLL_MS: u32 = 550;

impl PilotPlannerDevice {
    pub(super) async fn act(&self, cmd: AssistantCmd) -> ExecOutcome {
        match &cmd {
            AssistantCmd::Open { target } => return self.open(target).await,
            AssistantCmd::Intent { action, data } => {
                return self.intent(action, data.as_deref()).await;
            }
            AssistantCmd::Clock(clock) => {
                return match self.start(clock.action(), Some(&clock.address())).await {
                    Ok(()) => ExecOutcome::Executed,
                    Err(err) => ExecOutcome::Failed(err),
                };
            }
            AssistantCmd::Wait { ms } => {
                let time = Duration::from_millis(u64::from((*ms).min(10_000)));
                return if self.pause(time).await {
                    ExecOutcome::Executed
                } else {
                    ExecOutcome::Denied
                };
            }
            AssistantCmd::Inspect { .. }
            | AssistantCmd::Say { .. }
            | AssistantCmd::Done { .. }
            | AssistantCmd::Draw(_) => return ExecOutcome::Executed,
            AssistantCmd::TypeText { text } if text.is_empty() => return ExecOutcome::Executed,
            AssistantCmd::TapElement { .. }
            | AssistantCmd::TapTarget { .. }
            | AssistantCmd::LongPressElement { .. }
            | AssistantCmd::LongPressTarget { .. }
            | AssistantCmd::Search { .. }
            | AssistantCmd::TypeElement { .. } => {
                return ExecOutcome::Failed(
                    "a control must be turned into a checked position first".to_owned(),
                );
            }
            _ => {}
        }
        if let Some((x, y)) = self.first_touch(&cmd) {
            if self.display().is_none() {
                self.pilot.uncover(x, y).await;
            }
            self.pilot.show_touch(self.display(), (x, y), self.size());
        }
        if let Some(hands) = self.pilot.hands_on(self.display()) {
            match self.touch(&hands, &cmd).await {
                Some(Ok(())) => return ExecOutcome::Executed,
                // Repeating it could send, buy or delete something twice.
                Some(Err(err)) if !err.may_retry() => return ExecOutcome::Failed(err.to_string()),
                // The shell types where the cursor is, which may be another box.
                Some(Err(err @ HandsError::Refused(_)))
                    if matches!(cmd, AssistantCmd::TypeText { .. }) =>
                {
                    return ExecOutcome::Failed(err.to_string());
                }
                Some(Err(err)) if !self.has_shell() => return ExecOutcome::Failed(err.to_string()),
                Some(Err(err)) => log::debug!("assistant: using the shell instead: {err}"),
                None => {}
            }
        }
        self.touch_through_shell(&cmd).await
    }

    /// Where a finger comes down first, if this command has one.
    fn first_touch(&self, cmd: &AssistantCmd) -> Option<(i32, i32)> {
        match cmd {
            AssistantCmd::Tap { x, y } | AssistantCmd::DoubleTap { x, y } => Some((*x, *y)),
            AssistantCmd::Stroke(stroke) => self.path(stroke).first().copied(),
            _ => self.drag(cmd).map(|drag| drag.from),
        }
    }

    /// Do it directly. `None` when these hands do not know the command.
    async fn touch(&self, hands: &Hands<'_>, cmd: &AssistantCmd) -> Option<Result<(), HandsError>> {
        let display = self.display();
        Some(match cmd {
            AssistantCmd::Tap { x, y } => hands.tap(*x, *y, display).await,
            AssistantCmd::DoubleTap { x, y } => hands.double_tap(*x, *y, display).await,
            AssistantCmd::Stroke(stroke) => hands.trace(&self.path(stroke), display).await,
            AssistantCmd::TypeText { text } => hands.set_text(text, display).await,
            AssistantCmd::PressKey { key } => {
                hands.key(input::key_code_for_name(key)?, display).await
            }
            _ => {
                let drag = self.drag(cmd)?;
                hands.swipe(drag.from, drag.to, drag.ms, display).await
            }
        })
    }

    async fn touch_through_shell(&self, cmd: &AssistantCmd) -> ExecOutcome {
        let display = self.display();
        let commands = match cmd {
            AssistantCmd::Tap { x, y } => Ok(vec![input::tap_command(*x, *y, display)]),
            // One shell line: a round trip between the taps would make them two taps.
            AssistantCmd::DoubleTap { x, y } => {
                let tap = input::tap_command(*x, *y, display);
                Ok(vec![format!("{tap}; {tap}")])
            }
            AssistantCmd::Stroke(stroke) => {
                let command = input::draw_stroke_command(&self.path(stroke), display);
                command
                    .map(|command| vec![command])
                    .ok_or_else(|| "a stroke needs points".to_owned())
            }
            AssistantCmd::TypeText { text } => {
                input::type_text_commands(text, None, None, display, &[])
            }
            AssistantCmd::PressKey { key } => {
                input::press_key_repeat_command(key, 1, display).map(|command| vec![command])
            }
            _ => match self.drag(cmd) {
                Some(Drag { from, to, ms }) => Ok(vec![input::swipe_command(
                    from.0,
                    from.1,
                    to.0,
                    to.1,
                    Some(ms),
                    display,
                )]),
                None => Err("this command cannot be done on a phone".to_owned()),
            },
        };
        let commands = match commands {
            Ok(commands) => commands,
            Err(err) => return ExecOutcome::Failed(err),
        };
        for command in &commands {
            if let Err(err) = self.run_checked(command).await {
                return ExecOutcome::Failed(err);
            }
        }
        ExecOutcome::Executed
    }

    /// Run a command whose output says whether it worked: `am` reports most failures
    /// in words, and still exits with success.
    pub(super) async fn run_checked(&self, command: &str) -> Result<(), String> {
        let output = self.shell(command).await?;
        if launch_output_failed(&output) {
            return Err(output.trim().to_owned());
        }
        Ok(())
    }

    /// Where the finger goes for a stroke, inside the screen.
    fn path(&self, stroke: &Stroke) -> Vec<(i32, i32)> {
        let size = self.size();
        let path = stroke.path().into_iter();
        path.map(|point| inside(point, size, 0.0)).collect()
    }

    fn size(&self) -> Option<(i32, i32)> {
        *self
            .size
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Every command that moves a finger, as one drag inside the screen.
    fn drag(&self, cmd: &AssistantCmd) -> Option<Drag> {
        // A scroll that starts at the edge would be taken as "back", "home" or "open
        // the notifications". A swipe may well be meant that way.
        let margin = if matches!(cmd, AssistantCmd::Scroll { .. }) {
            0.04
        } else {
            0.0
        };
        let size = self.size();
        let mut above = None;
        let (from, to, ms) = match *cmd {
            AssistantCmd::LongPress { x, y, duration_ms } => ((x, y), (x, y), duration_ms),
            AssistantCmd::Swipe {
                x1,
                y1,
                x2,
                y2,
                duration_ms,
            } => ((x1, y1), (x2, y2), duration_ms),
            AssistantCmd::Scroll { x, y, dx, dy } => {
                let short = size.is_some_and(|(_, height)| dx == 0 && dy.abs() < height / 4);
                let ms = if short { SHORT_SCROLL_MS } else { SCROLL_MS };
                if self.display().is_none() && dx == 0 {
                    above = self.pilot.dock_over(x, y);
                }
                ((x, y), (x - dx, y - dy), ms)
            }
            _ => return None,
        };
        let drag = Drag {
            from: inside(from, size, margin),
            to: inside(to, size, margin),
            ms,
        };
        Some(above.and_then(|top| drag.above(top)).unwrap_or(drag))
    }
}

#[derive(Debug, PartialEq, Eq)]
struct Drag {
    from: (i32, i32),
    to: (i32, i32),
    ms: u32,
}

impl Drag {
    /// The same way up the screen, but above Mesa's own panel, whose upper edge is `top`:
    /// the user can go on reading it, and press "Pause". `None` if there is no room.
    fn above(&self, top: i32) -> Option<Self> {
        /// Between the finger and the panel.
        const GAP: i32 = 24;
        /// The notifications come down from the uppermost part of the screen.
        const CLEAR: i32 = 180;
        let way = self.from.1 - self.to.1;
        let start = top - GAP;
        let end = (start - way).max(CLEAR);
        (way > 0 && (start - end) * 2 >= way).then_some(Self {
            from: (self.from.0, start),
            to: (self.to.0, end),
            ms: self.ms,
        })
    }
}

/// Move a point onto the screen, at least `margin` (a share of its size) from the edge.
fn inside((x, y): (i32, i32), size: Option<(i32, i32)>, margin: f32) -> (i32, i32) {
    let Some((width, height)) = size else {
        return (x.max(0), y.max(0));
    };
    let clamp = |value: i32, length: i32| {
        let margin = (length as f32 * margin) as i32;
        value.clamp(margin, (length - 1 - margin).max(margin))
    };
    (clamp(x, width), clamp(y, height))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scrolls_go_above_an_open_panel() {
        let drag = |from: i32, to: i32| Drag {
            from: (540, from),
            to: (540, to),
            ms: 280,
        };
        // The panel covers the lower quarter, and then the lower half.
        assert_eq!(drag(1690, 640).above(1600), Some(drag(1576, 526)));
        assert_eq!(drag(1690, 640).above(1100), Some(drag(1076, 180)));
        // No room is left, or the finger only ends on the panel.
        assert_eq!(drag(1690, 640).above(600), None);
        assert_eq!(drag(640, 1690).above(600), None);
    }

    #[test]
    fn scrolls_stay_clear_of_the_edges() {
        let size = Some((1000, 2000));
        assert_eq!(inside((500, 1000), size, 0.04), (500, 1000));
        assert_eq!(inside((0, 1999), size, 0.04), (40, 1919));
        assert_eq!(inside((2000, -300), size, 0.04), (959, 80));
        assert_eq!(inside((-5, 30), None, 0.04), (0, 30));
    }

    #[test]
    fn swipes_may_start_at_the_edge() {
        assert_eq!(inside((0, 1999), Some((1000, 2000)), 0.0), (0, 1999));
        assert_eq!(inside((1000, 2400), Some((1000, 2000)), 0.0), (999, 1999));
    }
}

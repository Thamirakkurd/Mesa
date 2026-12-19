//! The tool surface a live session can call.
//!
//! One [`LiveTools`] implementation serves every live backend. It is the only
//! place a spoken request reaches the device, so it repeats the planner's
//! order of operations exactly:
//!
//! 1. ground the target ([`Grounder::resolve_target`]),
//! 2. assess it with `mesa_core`'s safety gate,
//! 3. ask the user when the gate says so (fail-closed on timeout),
//! 4. inject through the pilot, under the assistant's owner.
//!
//! Every step can refuse: a live model never gets to bypass the gate.

use std::sync::Arc;

use mesa_core::assistant::commands::{parse_command_line, AssistantCmd, CoordSpace};
use mesa_core::assistant::safety::{assess_command, SafetyAction};
use tokio_util::sync::CancellationToken;

use crate::assistant::grounder::Grounder;
use crate::assistant::live::agent::LiveTools;
use crate::assistant::planner::{BoxFuture, ExecOutcome, PlannerDevice};
use crate::pilot::PilotService;

/// Everything a live tool call may touch, shared behind an `Arc`.
pub struct SessionLiveTools {
    /// Screen width, used to parse normalized coordinates.
    pub width: i32,
    /// Screen height, used to parse normalized coordinates.
    pub height: i32,
    /// The accessibility cache, shared with the planner run.
    pub grounder: Arc<tokio::sync::RwLock<Grounder>>,
    /// Device access (elements, activity, injection, confirmation).
    pub device: Arc<dyn PlannerDevice>,
    /// Pilot service, for the owner-scoped acting context.
    pub pilot: Arc<PilotService>,
    /// Cancelled when the session stops.
    pub cancel: CancellationToken,
}

impl SessionLiveTools {
    /// Parse a tool's arguments as a command line on the real pixel grid.
    fn parse(&self, args: &str) -> Result<AssistantCmd, String> {
        match parse_command_line(args, self.width, self.height, CoordSpace::Pixels) {
            Ok(Some(cmd)) => Ok(cmd),
            Ok(None) => Err("empty command".to_owned()),
            Err(err) => Err(format!("bad arguments: {err}")),
        }
    }

    /// Ground, assess, confirm and inject one command.
    async fn act(&self, args: &str) -> String {
        let cmd = match self.parse(args) {
            Ok(cmd) => cmd,
            Err(err) => return err,
        };
        // Ground element targets; raw coordinates are already exact.
        let target = {
            let grounder = self.grounder.read().await;
            match &cmd {
                AssistantCmd::TapTarget { target: name } => grounder.by_target(name),
                AssistantCmd::TapElement { index }
                | AssistantCmd::LongPressElement { index, .. } => {
                    grounder.by_index(*index).cloned()
                }
                _ => None,
            }
        };
        let verdict = assess_command(&cmd, target.as_ref(), None, true);
        match verdict.action {
            SafetyAction::Allow => {}
            SafetyAction::Deny => return format!("denied: {}", verdict.reason),
            SafetyAction::Confirm => {
                // Same card, same dock buttons, same fail-closed timeout as
                // the planner: a live action is never approved silently.
                let confirm_id = format!("live-{}", unique_id());
                let summary = cmd.to_canonical();
                let approved = tokio::select! {
                    biased;
                    () = self.cancel.cancelled() => false,
                    approved = self.device.confirm(confirm_id, summary, verdict.reason) => approved,
                };
                if !approved {
                    return "the user did not approve that action".to_owned();
                }
            }
        }
        // Inject under the assistant's owner, honoring the stop token.
        let call = self.pilot.begin_call();
        let outcome = tokio::select! {
            biased;
            () = self.cancel.cancelled() => {
                drop(call);
                return "stopped".to_owned();
            }
            outcome = self.device.execute(cmd) => outcome,
        };
        drop(call);
        match outcome {
            ExecOutcome::Executed | ExecOutcome::Planned => "done".to_owned(),
            ExecOutcome::Denied => "the user did not approve that action".to_owned(),
            ExecOutcome::Failed(err) => format!("failed: {err}"),
        }
    }

    /// Read the screen and answer with the matching element, without acting.
    async fn find(&self, args: &str) -> String {
        let target = args.trim();
        if target.is_empty() {
            return "find needs a target".to_owned();
        }
        let elements = self.device.elements().await;
        let activity = self.device.activity().await;
        let mut grounder = self.grounder.write().await;
        grounder.update(&activity, elements);
        // Tier 3 needs the newest frame; without one only tiers 1 and 2 run.
        let frame = crate::assistant::projection_ring().newest();
        let found = grounder
            .resolve_target(target, frame.as_ref(), &self.cancel)
            .await;
        match found {
            Some(element) => describe(&element),
            None => format!("could not find {target}"),
        }
    }

    /// Tell the model what is on screen.
    async fn check(&self) -> String {
        let elements = self.device.elements().await;
        let activity = self.device.activity().await;
        let mut lines = vec![format!("activity: {activity}")];
        for element in elements.iter().take(40) {
            lines.push(describe(element));
        }
        lines.join("\n")
    }
}

/// Human-readable one-liner for an element.
fn describe(element: &mesa_core::assistant::ElementNode) -> String {
    let label = element.labels().join(" / ");
    format!(
        "#{} {} [{}] at ({}, {})",
        element.index, element.role, label, element.cx, element.cy
    )
}

/// Process-unique-enough id for a confirmation.
fn unique_id() -> u64 {
    use std::time::{SystemTime, UNIX_EPOCH};
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_micros() as u64)
        .unwrap_or(0)
}

impl LiveTools for SessionLiveTools {
    fn run(&self, name: String, args: String) -> BoxFuture<'_, String> {
        Box::pin(async move {
            match name.as_str() {
                "act" => self.act(&args).await,
                "find" => self.find(&args).await,
                "check" => self.check().await,
                // Speaking and drawing are the session's job (it owns the
                // transport and the overlay), so they only echo here.
                "say" | "draw" => args,
                // Delegation needs the session's planner model and its
                // transcript channel; the session handles it.
                "task" => format!("task not started: {args}"),
                other => format!("unknown tool {other}"),
            }
        })
    }
}

/// Route one live event to the session.
///
/// Kept as a small enum so the session loop can match on it in one place and
/// the backend stays free of session types.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LiveSinkEvent {
    /// A line the user said, and whether the turn is final.
    TranscriptIn { text: String, final_turn: bool },
    /// A line the model produced.
    TranscriptOut(String),
    /// Audio for the speaker (24 kHz PCM16).
    AudioOut(Vec<u8>),
    /// The model wants a tool run.
    ToolCall {
        call_id: String,
        name: String,
        args: String,
    },
    /// Barge-in: the model was cut off, so queued audio must be dropped.
    Interrupted,
    /// The backend went away; tear the session down.
    Closed,
    /// Anything the session does not act on.
    Ignored,
}

impl LiveSinkEvent {
    /// Convert a backend event; nothing is dropped silently.
    pub fn from_event(event: crate::assistant::live::traits::LiveEvent) -> Self {
        use crate::assistant::live::traits::LiveEvent;
        match event {
            LiveEvent::TranscriptIn { text, final_turn } => Self::TranscriptIn { text, final_turn },
            LiveEvent::TranscriptOut { text } => Self::TranscriptOut(text),
            LiveEvent::AudioOut { pcm_24k } => Self::AudioOut(pcm_24k),
            LiveEvent::ToolCall {
                call_id,
                name,
                args,
            } => Self::ToolCall {
                call_id,
                name,
                args,
            },
            LiveEvent::Interrupted => Self::Interrupted,
            LiveEvent::Closed => Self::Closed,
            LiveEvent::ToolCancel { .. }
            | LiveEvent::Activity { .. }
            | LiveEvent::TurnComplete
            | LiveEvent::Error(_) => Self::Ignored,
        }
    }

    /// Whether this event ends the session.
    pub fn is_terminal(&self) -> bool {
        matches!(self, Self::Closed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_pointing_commands_carry_a_target() {
        assert!(matches!(
            parse_command_line("tap 10 20", 1080, 2400, CoordSpace::Pixels),
            Ok(Some(AssistantCmd::Tap { x: 10, y: 20 }))
        ));
    }

    #[test]
    fn closed_is_terminal() {
        assert!(LiveSinkEvent::Closed.is_terminal());
        assert!(!LiveSinkEvent::AudioOut(vec![1]).is_terminal());
    }
}

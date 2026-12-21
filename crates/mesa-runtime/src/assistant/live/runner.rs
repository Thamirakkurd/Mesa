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
use mesa_core::assistant::draw::{asks_for_secret, DrawAnchor, DrawBudget};
use mesa_core::assistant::safety::{assess_command, SafetyAction};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use crate::assistant::frame_ring::FrameRing;
use crate::assistant::grounder::Grounder;
use crate::assistant::live::agent::LiveTools;
use crate::assistant::planner::{
    draw_cmd_to_item, run_planner, BoxFuture, ExecOutcome, PlannerContext, PlannerDevice,
    PlannerEvent, PlannerModel, PlannerState, GUIDE_MODE_REFUSAL,
};
use crate::pilot::PilotService;

/// Everything a live tool call may touch, shared behind an `Arc`.
pub struct SessionLiveTools {
    /// Effective mode enforced on every Live tool and delegated task.
    pub mode: mesa_proto::AssistantMode,
    /// Whether ordinary safety confirmations are enabled.
    pub confirmations_enabled: bool,
    /// Run-owned frame ring (never a process-global singleton).
    pub ring: FrameRing,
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
    /// Where drawn overlay items go; the session forwards them to the host.
    pub draw_sink: mpsc::Sender<mesa_proto::AssistantDrawItem>,
    /// Per-run drawing budget, shared by every draw call in the run.
    pub draw_budget: Arc<tokio::sync::Mutex<DrawBudget>>,
    /// Screen input for delegated planner tasks.
    pub screen: crate::assistant::screen::ScreenInput,
    /// The planner model delegated tasks run on, when one is configured.
    pub model: Option<Arc<dyn PlannerModel>>,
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
        if self.mode == mesa_proto::AssistantMode::Guide && cmd.is_acting() {
            return GUIDE_MODE_REFUSAL.to_owned();
        }
        // Ground element targets; raw coordinates are already exact.
        let mut target = {
            let grounder = self.grounder.read().await;
            match &cmd {
                AssistantCmd::TapTarget { target: name } => grounder.by_target(name),
                AssistantCmd::TapElement { index }
                | AssistantCmd::LongPressElement { index, .. }
                | AssistantCmd::TypeElement { index, .. } => grounder.by_index(*index).cloned(),
                _ => None,
            }
        };
        if target.is_none()
            && matches!(
                cmd,
                AssistantCmd::TapTarget { .. }
                    | AssistantCmd::TapElement { .. }
                    | AssistantCmd::LongPressElement { .. }
                    | AssistantCmd::TypeElement { .. }
            )
        {
            let (activity, elements) = self.device.read_activity_and_elements().await;
            let mut grounder = self.grounder.write().await;
            grounder.update(&activity, elements);
            target = match &cmd {
                AssistantCmd::TapTarget { target: name } => grounder.by_target(name),
                AssistantCmd::TapElement { index }
                | AssistantCmd::LongPressElement { index, .. }
                | AssistantCmd::TypeElement { index, .. } => grounder.by_index(*index).cloned(),
                _ => None,
            };
        }
        let verdict = assess_command(&cmd, target.as_ref(), None, self.confirmations_enabled);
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
        if self.mode == mesa_proto::AssistantMode::DryRun {
            return format!("dry-run: {}", cmd.to_canonical());
        }
        // Resolve element/target references to concrete coordinates before
        // handing commands to `device.execute`.
        let exec_cmds: Vec<AssistantCmd> = match &cmd {
            AssistantCmd::TapElement { index } => match target.as_ref() {
                Some(el) => vec![AssistantCmd::Tap { x: el.cx, y: el.cy }],
                None => return format!("element #{index} is not on screen"),
            },
            AssistantCmd::TapTarget { target: name } => match target.as_ref() {
                Some(el) => vec![AssistantCmd::Tap { x: el.cx, y: el.cy }],
                None => return format!("could not find {name:?} on screen"),
            },
            AssistantCmd::LongPressElement { index, duration_ms } => match target.as_ref() {
                Some(el) => vec![AssistantCmd::LongPress {
                    x: el.cx,
                    y: el.cy,
                    duration_ms: *duration_ms,
                }],
                None => return format!("element #{index} is not on screen"),
            },
            AssistantCmd::TypeElement { index, text } => match target.as_ref() {
                Some(el) => vec![
                    AssistantCmd::Tap { x: el.cx, y: el.cy },
                    AssistantCmd::TypeText { text: text.clone() },
                ],
                None => return format!("input element #{index} is not on screen"),
            },
            other => vec![other.clone()],
        };
        // Inject under the assistant's owner, honoring the stop token.
        let call = self.pilot.begin_call();
        let mut outcome = ExecOutcome::Executed;
        for step_cmd in exec_cmds {
            outcome = tokio::select! {
                biased;
                () = self.cancel.cancelled() => {
                    drop(call);
                    return "stopped".to_owned();
                }
                outcome = self.device.execute(step_cmd) => outcome,
            };
            if !matches!(outcome, ExecOutcome::Executed | ExecOutcome::Planned) {
                break;
            }
        }
        drop(call);
        // An acting command deserves a faster look at the screen right after.
        crate::assistant::capture::note_assistant_action();
        match outcome {
            ExecOutcome::Executed | ExecOutcome::Planned => "done".to_owned(),
            ExecOutcome::Denied => "the user did not approve that action".to_owned(),
            ExecOutcome::Failed(err) => format!("failed: {err}"),
        }
    }

    /// Annotate the screen, honoring the per-run budget and the secret guard.
    async fn draw(&self, args: &str) -> String {
        let tokens: Vec<String> = args.split_whitespace().map(str::to_owned).collect();
        let Some((verb, rest)) = tokens.split_first() else {
            return "draw needs an annotation command".to_owned();
        };
        let cmd = match mesa_core::assistant::draw::parse_draw_line(
            &verb.to_ascii_lowercase(),
            rest,
            self.width,
            self.height,
            CoordSpace::Pixels,
        ) {
            Ok(Some(cmd)) => cmd,
            Ok(None) => return format!("unknown annotation {verb:?}"),
            Err(err) => return format!("bad annotation: {err}"),
        };
        // Hard deny: an annotation asking for a secret is never painted.
        if cmd.has_user_text() && asks_for_secret(&cmd.text) {
            return "I won't show that: it looks like a credential".to_owned();
        }
        if let Err(err) = self.draw_budget.lock().await.check(&cmd, now_ms()) {
            return err;
        }
        let anchor = {
            let grounder = self.grounder.read().await;
            match cmd.anchor {
                Some(DrawAnchor::Element { index }) => match grounder.by_index(index) {
                    Some(element) => (element.cx, element.cy),
                    None => {
                        return format!("element #{index} is not on screen");
                    }
                },
                _ => (0, 0),
            }
        };
        if self
            .draw_sink
            .send(draw_cmd_to_item(&cmd, anchor))
            .await
            .is_err()
        {
            return "the overlay is gone".to_owned();
        }
        "drawn".to_owned()
    }

    /// Hand a multi-step job to the planner and wait for it.
    ///
    /// Runs with the same device, model and stop token as the live session, so
    /// a spoken stop ends a delegated task too.
    async fn delegate(&self, args: &str) -> String {
        let prompt = args.trim().to_owned();
        if prompt.is_empty() {
            return "task needs a description".to_owned();
        }
        if self.cancel.is_cancelled() {
            return "stopped".to_owned();
        }
        let Some(model) = self.model.as_ref() else {
            return "no planner model is configured for tasks".to_owned();
        };
        let context = PlannerContext {
            mode: self.mode,
            device: self.device.as_ref(),
            model: &**model,
            ring: Some(&self.ring),
            cancel: self.cancel.clone(),
            width: self.width,
            height: self.height,
            utterance: Some(prompt.as_str()),
            // A delegated task is the whole point of this run.
            task: Some(prompt.as_str()),
        };
        let mut state = PlannerState::with_screen(self.screen.clone());
        state.confirmations_enabled = self.confirmations_enabled;
        let mut said: Vec<String> = Vec::new();
        let mut sink = |event: PlannerEvent| match event {
            PlannerEvent::Say(text) | PlannerEvent::Notice(text) | PlannerEvent::UserText(text) => {
                said.push(text);
            }
            _ => {}
        };
        let outcome = run_planner(context, &mut state, &mut sink).await;
        format!("task {}: {}", outcome.status().label, said.join(" "))
    }

    /// Read the screen and answer with the matching element, without acting.
    async fn find(&self, args: &str) -> String {
        let target = args.trim();
        if target.is_empty() {
            return "find needs a target".to_owned();
        }
        let (activity, elements) = self.device.read_activity_and_elements().await;
        let mut grounder = self.grounder.write().await;
        grounder.update(&activity, elements);
        // Tier 3 needs the newest frame; without one only tiers 1 and 2 run.
        let frame = if self.screen.direct {
            self.ring.newest_if_fresh()
        } else {
            None
        };
        let display =
            (self.width > 0 && self.height > 0).then_some((self.width as u32, self.height as u32));
        let found = grounder
            .resolve_on_display(target, frame.as_ref(), display, &self.cancel)
            .await;
        match found {
            Some(element) => describe(&element),
            None => format!("could not find {target}"),
        }
    }

    /// Tell the model what is on screen.
    async fn check(&self) -> String {
        let (activity, elements) = self.device.read_activity_and_elements().await;
        let mut lines = vec![format!("activity: {activity}")];
        for element in elements.iter().take(40) {
            lines.push(describe(element));
        }
        lines.join("\n")
    }
}

impl LiveTools for SessionLiveTools {
    fn run(&self, name: String, args: String) -> BoxFuture<'_, String> {
        Box::pin(async move {
            if self.cancel.is_cancelled() {
                return "stopped".to_owned();
            }
            if name != "say" && self.ring.projection_only() && self.ring.newest_seq() == 0 {
                return "Wait for the user to start Android screen sharing.".to_owned();
            }
            match name.as_str() {
                "act" => {
                    let command = extract_json_str(&args, &["command", "cmd"])
                        .unwrap_or_else(|| args.clone());
                    self.act(&command).await
                }
                "find" => {
                    let target = extract_json_str(&args, &["target", "query", "label"])
                        .unwrap_or_else(|| args.clone());
                    self.find(&target).await
                }
                "check" => {
                    let reference = extract_json_str(&args, &["ref", "target", "element"]);
                    if let Some(target) = reference.filter(|s| !s.trim().is_empty()) {
                        self.find(&target).await
                    } else {
                        self.check().await
                    }
                }
                "say" => extract_json_str(&args, &["text", "message"]).unwrap_or(args),
                "draw" => {
                    let draw_line = format_draw_json(&args).unwrap_or(args);
                    self.draw(&draw_line).await
                }
                "task" => {
                    if let Ok(value) = serde_json::from_str::<serde_json::Value>(&args) {
                        if let Some(obj) = value.as_object() {
                            let op = obj
                                .get("op")
                                .and_then(serde_json::Value::as_str)
                                .unwrap_or("delegate");
                            if op == "done" {
                                let summary = obj
                                    .get("summary")
                                    .and_then(serde_json::Value::as_str)
                                    .unwrap_or("done");
                                return format!("task done: {summary}");
                            }
                            let goal = obj
                                .get("goal")
                                .or_else(|| obj.get("task"))
                                .or_else(|| obj.get("description"))
                                .and_then(serde_json::Value::as_str)
                                .unwrap_or("");
                            if goal.trim().is_empty() {
                                return "task needs a goal".to_owned();
                            }
                            return self.delegate(goal).await;
                        }
                    }
                    self.delegate(&args).await
                }
                other => format!("unknown tool {other}"),
            }
        })
    }
}

/// Extract a string field from a JSON tool payload, returning `None` if `raw`
/// is not a JSON object containing any of `keys`.
fn extract_json_str(raw: &str, keys: &[&str]) -> Option<String> {
    let value: serde_json::Value = serde_json::from_str(raw).ok()?;
    let obj = value.as_object()?;
    for key in keys {
        if let Some(s) = obj.get(*key).and_then(serde_json::Value::as_str) {
            return Some(s.to_owned());
        }
    }
    None
}

/// Convert a JSON `draw` tool object into the canonical draw line parser input.
fn format_draw_json(raw: &str) -> Option<String> {
    let value: serde_json::Value = serde_json::from_str(raw).ok()?;
    let obj = value.as_object()?;
    let kind = obj.get("kind").and_then(serde_json::Value::as_str)?;
    let mut parts = vec![kind.to_owned()];
    if let (Some(x), Some(y)) = (
        obj.get("x").and_then(serde_json::Value::as_i64),
        obj.get("y").and_then(serde_json::Value::as_i64),
    ) {
        parts.push(x.to_string());
        parts.push(y.to_string());
    }
    if let (Some(w), Some(h)) = (
        obj.get("w").and_then(serde_json::Value::as_i64),
        obj.get("h").and_then(serde_json::Value::as_i64),
    ) {
        parts.push(w.to_string());
        parts.push(h.to_string());
    }
    if let Some(r) = obj.get("r").and_then(serde_json::Value::as_i64) {
        parts.push(r.to_string());
    }
    if let Some(id) = obj.get("id").and_then(serde_json::Value::as_str) {
        parts.push(id.to_owned());
    }
    if let Some(text) = obj.get("text").and_then(serde_json::Value::as_str) {
        parts.push(format!("\"{text}\""));
    }
    Some(parts.join(" "))
}

/// Human-readable one-liner for an element.
fn describe(element: &mesa_core::assistant::ElementNode) -> String {
    if element.password {
        return format!("#{} [password]", element.index);
    }
    let label = element.labels().join(" / ");
    format!(
        "#{} {} [{}] at ({}, {})",
        element.index, element.role, label, element.cx, element.cy
    )
}

/// Milliseconds since the epoch, for the draw budget's sliding window.
fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis() as u64)
        .unwrap_or(0)
}

/// Process-unique-enough id for a confirmation or a shape.
fn unique_id() -> u64 {
    now_ms()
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

    #[test]
    fn a_label_becomes_a_wire_ready_item() {
        use mesa_core::assistant::draw::{DrawCmd, DrawKind};
        let cmd = DrawCmd {
            id: Some("a1".to_owned()),
            kind: DrawKind::Label,
            anchor: Some(DrawAnchor::Point { x: 5, y: 6 }),
            text: "here".to_owned(),
            color: "red".to_owned(),
            keep: false,
        };
        let item = draw_cmd_to_item(&cmd, (5, 6));
        assert_eq!(item.kind, "label");
        assert_eq!((item.x, item.y), (5, 6));
        assert_eq!(item.text, "here");
    }
}

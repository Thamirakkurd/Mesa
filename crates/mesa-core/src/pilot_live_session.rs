//! Pure, synchronous gate for one opt-in Pilot Live session.
//!
//! A planner proposes; this module decides. Every check runs in Rust, outside
//! the model, for every provider: the reviewed plan, an observation-scoped
//! control id, a fresh app and display, route consent, a forbidden-label floor,
//! and the action, stall, cycle and time limits. Nothing here touches Android,
//! the network or a clock. Callers pass `now_ms`, so tests use a fake clock.
//!
//! Two levels of ending exist. A **task** (one Run press) ends with a
//! [`Refusal`] or with a completed answer, which returns the session to review
//! and clears the plan. A **session** ends on Stop or on the idle or total time
//! limit. Route or app changes clear the context and revoke consent.

use mesa_proto::{normalize_live_label, PilotDecision, ScrollDirection};

/// Most input actions one task may send.
pub const MAX_ACTIONS: u32 = 8;
/// Longest one task may run, in milliseconds.
pub const RUN_LIMIT_MS: u64 = 2 * 60 * 1000;
/// Idle time after which the whole session ends, in milliseconds.
pub const IDLE_LIMIT_MS: u64 = 2 * 60 * 1000;
/// Total session length, in milliseconds.
pub const SESSION_LIMIT_MS: u64 = 10 * 60 * 1000;
/// Consecutive actions that leave the screen unchanged before a task stalls.
pub const STALL_LIMIT: u32 = 2;

/// Words that mark a control the user keeps for themselves: sending,
/// deleting, paying, permissions, installs and security changes. Matching is
/// whole-word on the normalized label. This list is a floor, not a complete
/// policy, and nothing a planner says can remove a word from it.
const FORBIDDEN_WORDS: &[&str] = &[
    "accept",
    "allow",
    "approve",
    "buy",
    "checkout",
    "confirm",
    "delete",
    "deny",
    "install",
    "password",
    "passcode",
    "pay",
    "payment",
    "permission",
    "permissions",
    "post",
    "publish",
    "purchase",
    "remove",
    "reply",
    "reset",
    "send",
    "submit",
    "subscribe",
    "transfer",
    "uninstall",
    "withdraw",
    "wipe",
];

/// Whether a control label names something Mesa must leave to the user.
pub fn is_forbidden_label(label: &str) -> bool {
    let normalized = normalize_live_label(label);
    normalized
        .split(|ch: char| !ch.is_alphanumeric())
        .any(|word| FORBIDDEN_WORDS.contains(&word))
}

/// What the first reviewed tap finds on the screen the planner saw. Only one
/// exact, enabled, permitted control is a target. Anything else withholds Run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FirstTap {
    /// Exactly one enabled control has this normalized label.
    Target { control: u32 },
    /// The read was complete and no enabled control has this label. Readable
    /// text that is not a control does not count.
    Missing,
    /// More than one enabled control has this label, so the target is not unique.
    Duplicate,
    /// The label names something Mesa leaves to the user.
    Forbidden,
    /// The screen could not be read completely, so absence is not proven.
    Unreadable,
}

/// Check the first reviewed tap against one read. Matching is exact on the
/// normalized label. Guessed coordinates and approximate matches never count.
pub fn first_tap_target(screen: &ScreenRead, label: &str) -> FirstTap {
    let ScreenRead::Complete(observation) = screen else {
        return FirstTap::Unreadable;
    };
    let wanted = normalize_live_label(label);
    if wanted.is_empty() {
        return FirstTap::Missing;
    }
    if is_forbidden_label(&wanted) {
        return FirstTap::Forbidden;
    }
    let mut count = 0_usize;
    let mut found = None;
    for control in &observation.controls {
        if control.enabled && normalize_live_label(&control.label) == wanted {
            count += 1;
            found = Some(control.id);
        }
    }
    match (count, found) {
        (0, _) => FirstTap::Missing,
        (1, Some(control)) => FirstTap::Target { control },
        _ => FirstTap::Duplicate,
    }
}

/// Where a planner runs. Only [`PlannerRoute::Local`] keeps data on the device.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlannerRoute {
    /// On-device GGUF through the managed loopback server.
    Local { model: String },
    /// An API provider or a custom endpoint.
    Remote {
        provider: String,
        model: String,
        endpoint: String,
    },
    /// A headless CLI harness with its own login. Never assumed offline.
    Cli { harness: String, model: String },
}

impl PlannerRoute {
    /// Whether task text or screen text can leave the device on this route.
    pub fn leaves_device(&self) -> bool {
        !matches!(self, Self::Local { .. })
    }
}

/// The one share consent a session holds, bound to an app and a route.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Grant {
    app: String,
    route: PlannerRoute,
}

/// Consent to share task and screen text with a route that leaves the device.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct ConsentLedger {
    grant: Option<Grant>,
}

impl ConsentLedger {
    /// Record consent for this app and route.
    pub fn grant(&mut self, app: &str, route: &PlannerRoute) {
        self.grant = Some(Grant {
            app: app.to_owned(),
            route: route.clone(),
        });
    }

    /// Whether data may flow to `route` while `app` is bound. A local route
    /// never needs consent. Any other route needs a grant for this exact app
    /// and route.
    pub fn permits(&self, app: &str, route: &PlannerRoute) -> bool {
        if !route.leaves_device() {
            return true;
        }
        self.grant
            .as_ref()
            .is_some_and(|grant| grant.app == app && grant.route == *route)
    }

    /// Forget any consent.
    pub fn revoke(&mut self) {
        self.grant = None;
    }
}

/// Display and foreground facts read together with one observation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fingerprint {
    pub package: String,
    pub size: (u32, u32),
    pub orientation: String,
}

/// One actionable control. Its id means something only inside its observation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Control {
    pub id: u32,
    pub label: String,
    pub enabled: bool,
}

/// One complete read of the foreground screen. `id` is unique per read.
/// `content` is a digest of the readable text, so a page whose buttons stay
/// the same but whose text changes (a scroll) still counts as progress.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Observation {
    pub id: u64,
    pub fingerprint: Fingerprint,
    pub controls: Vec<Control>,
    pub content: u64,
}

/// The outcome of one screen read. An incomplete tree is never guessed at.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ScreenRead {
    Complete(Observation),
    Unreadable,
}

/// One reviewed navigation step. Labels are stored normalized.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlannedStep {
    Tap { label: String },
    Scroll { direction: ScrollDirection },
}

/// One input the caller must send, bound to its run, request and observation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Input {
    pub run: u64,
    pub request: u64,
    pub observation: u64,
    pub action: Action,
}

/// The input to send. A tap carries the resolved control and its label.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    Tap { control: u32, label: String },
    Scroll { direction: ScrollDirection },
}

/// What the caller reports after trying to send an [`Input`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InputOutcome {
    /// The input was sent and the device accepted it.
    Performed,
    /// The input was verifiably not sent.
    NotPerformed,
    /// The input may or may not have reached the device. It is never retried.
    Uncertain,
}

/// Why a decision, input or task was refused or ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refusal {
    /// No task is running.
    NotRunning,
    /// The planner sent Ask, Answer or Done, which carry no input.
    NotInput,
    /// The next action is outside the reviewed plan. The user must approve it.
    NoApproval,
    /// Consent for this app and route is missing or was revoked.
    ConsentMissing,
    /// Speech is in progress, so input is suspended.
    SpeechActive,
    /// An earlier input has not reported its result yet.
    InputInFlight,
    /// The screen read was incomplete or uncertain.
    ScreenUnreadable,
    /// The foreground app is not the one the user chose.
    AppChanged,
    /// The rotation or size changed since the task started.
    DisplayChanged,
    /// The decision was made from an older observation. The planner must answer again.
    StaleObservation,
    /// The control id is not in the observation.
    UnknownControl,
    /// The control has no label, so it cannot be checked against the plan.
    UnlabelledControl,
    /// Several controls share the label, so the target is not unique.
    AmbiguousControl,
    /// The control is disabled.
    DisabledControl,
    /// The control is one the user keeps for themselves.
    ForbiddenControl,
    /// The task reached its action limit.
    ActionLimit,
    /// The screen stayed the same across consecutive actions.
    Stalled,
    /// The same action was proposed on the same screen again.
    Cycled,
    /// The input could not be sent. The task stops.
    InputFailed,
    /// The input may have been sent. The task stops and nothing is retried.
    UncertainInput,
    /// The task ran past its time limit.
    RunTimedOut,
    /// The session was idle past its limit.
    IdleTimedOut,
    /// The session passed its total length.
    SessionTimedOut,
}

/// What the gate decided for one planner decision.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    /// Send exactly this input.
    Input(Input),
    /// The action is outside the approved plan. The session pauses until the
    /// user approves it with a fresh tap on the pill.
    NeedsApproval,
    /// Refused. Whether the task or the session ends depends on the reason.
    Refused(Refusal),
}

/// How the session stopped.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Ending {
    /// The user pressed Stop.
    Stopped,
    /// A session-level limit ended it.
    Refused(Refusal),
}

/// The state of one session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Stage {
    /// Waiting for Run. No input is allowed.
    Reviewing,
    /// A reviewed plan is running. Input is allowed within it.
    Running,
    /// Paused by the user, by speech or for approval. No input is allowed.
    Paused,
    /// Ended. Nothing else is accepted.
    Ended(Ending),
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Pending {
    request: u64,
    signature_before: u64,
}

/// One bounded, opt-in Pilot Live session bound to one app and one route.
#[derive(Debug)]
pub struct LiveSession {
    run: u64,
    app: String,
    route: PlannerRoute,
    consent: ConsentLedger,
    stage: Stage,
    plan: Vec<PlannedStep>,
    next_step: usize,
    awaiting: Option<PlannedStep>,
    display: Option<Fingerprint>,
    started_ms: u64,
    last_activity_ms: u64,
    run_started_ms: u64,
    actions: u32,
    unchanged: u32,
    next_request: u64,
    pending: Option<Pending>,
    seen: Vec<(u64, String)>,
    notice: Option<Refusal>,
    speech: bool,
}

impl LiveSession {
    /// A new session in review. Nothing is sent until consent, a plan and Run.
    pub fn new(run: u64, app: &str, route: PlannerRoute, now_ms: u64) -> Self {
        Self {
            run,
            app: app.to_owned(),
            route,
            consent: ConsentLedger::default(),
            stage: Stage::Reviewing,
            plan: Vec::new(),
            next_step: 0,
            awaiting: None,
            display: None,
            started_ms: now_ms,
            last_activity_ms: now_ms,
            run_started_ms: now_ms,
            actions: 0,
            unchanged: 0,
            next_request: 0,
            pending: None,
            seen: Vec::new(),
            notice: None,
            speech: false,
        }
    }

    /// The current stage.
    pub fn stage(&self) -> &Stage {
        &self.stage
    }

    /// Whether the session has ended.
    pub fn is_ended(&self) -> bool {
        matches!(self.stage, Stage::Ended(_))
    }

    /// The step the user must approve, when the gate paused for approval.
    pub fn awaiting_approval(&self) -> Option<&PlannedStep> {
        self.awaiting.as_ref()
    }

    /// The reason the last task stopped, if it stopped without finishing.
    pub fn notice(&self) -> Option<Refusal> {
        self.notice
    }

    /// Record the user's consent for the current app and route.
    pub fn grant_consent(&mut self, now_ms: u64) {
        self.consent.grant(&self.app, &self.route);
        self.touch(now_ms);
    }

    /// Replace the reviewed plan. Corrections always need a fresh Run press,
    /// so this clears any running task, pending input and approval.
    pub fn replace_plan(&mut self, steps: Vec<PlannedStep>, now_ms: u64) {
        if self.is_ended() {
            return;
        }
        self.plan = steps.into_iter().map(normalize_step).collect();
        self.clear_task();
        self.stage = Stage::Reviewing;
        self.touch(now_ms);
    }

    /// The bound route changed. Context is cleared and consent is revoked.
    pub fn change_route(&mut self, route: PlannerRoute) {
        if self.is_ended() || route == self.route {
            return;
        }
        self.route = route;
        self.consent.revoke();
        self.plan.clear();
        self.clear_task();
        self.stage = Stage::Reviewing;
    }

    /// Start the reviewed plan, once. The screen must be readable and belong to
    /// the bound app, and the decision must have been made from it.
    pub fn start_run(
        &mut self,
        based_on: u64,
        screen: &ScreenRead,
        now_ms: u64,
    ) -> Result<(), Refusal> {
        if let Some(refusal) = self.tick(now_ms) {
            return Err(refusal);
        }
        if self.stage != Stage::Reviewing {
            return Err(Refusal::NotRunning);
        }
        if !self.consent.permits(&self.app, &self.route) {
            return Err(Refusal::ConsentMissing);
        }
        let observation = self.check_screen(screen)?;
        if observation.id != based_on {
            return Err(Refusal::StaleObservation);
        }
        self.display = Some(observation.fingerprint.clone());
        self.run_started_ms = now_ms;
        self.touch(now_ms);
        self.stage = Stage::Running;
        Ok(())
    }

    /// Pause. Stops new input until an explicit resume. An input already in
    /// flight still has its result recorded.
    pub fn pause(&mut self) {
        if self.stage == Stage::Running {
            self.stage = Stage::Paused;
        }
    }

    /// Resume a paused task after a fresh read of the same app and display.
    pub fn resume(
        &mut self,
        based_on: u64,
        screen: &ScreenRead,
        now_ms: u64,
    ) -> Result<(), Refusal> {
        if let Some(refusal) = self.tick(now_ms) {
            return Err(refusal);
        }
        if self.stage != Stage::Paused {
            return Err(Refusal::NotRunning);
        }
        if self.awaiting.is_some() {
            return Err(Refusal::NoApproval);
        }
        if !self.consent.permits(&self.app, &self.route) {
            return Err(Refusal::ConsentMissing);
        }
        let observation = self.check_screen(screen)?;
        if observation.id != based_on {
            return Err(Refusal::StaleObservation);
        }
        self.touch(now_ms);
        self.stage = Stage::Running;
        Ok(())
    }

    /// Approve the single out-of-plan step the gate paused on. The approval
    /// covers that exact step only, and the planner must answer again.
    pub fn approve(&mut self, step: PlannedStep, now_ms: u64) -> Result<(), Refusal> {
        if self.stage != Stage::Paused {
            return Err(Refusal::NotRunning);
        }
        let step = normalize_step(step);
        if self.awaiting.as_ref() != Some(&step) {
            return Err(Refusal::NoApproval);
        }
        self.awaiting = None;
        self.plan.insert(self.next_step, step);
        self.touch(now_ms);
        self.stage = Stage::Running;
        Ok(())
    }

    /// Speech began. Input is suspended until [`LiveSession::speech_end`].
    pub fn speech_onset(&mut self) {
        self.speech = true;
    }

    /// Speech ended. Input is allowed again if the task is running.
    pub fn speech_end(&mut self) {
        self.speech = false;
    }

    /// The user pressed Stop. Ends the session and clears all pending work.
    pub fn stop(&mut self) {
        self.end_session(Ending::Stopped);
    }

    /// Check the timers. Returns the limit that fired, if any.
    pub fn tick(&mut self, now_ms: u64) -> Option<Refusal> {
        if self.is_ended() {
            return None;
        }
        if now_ms.saturating_sub(self.started_ms) >= SESSION_LIMIT_MS {
            self.end_session(Ending::Refused(Refusal::SessionTimedOut));
            return Some(Refusal::SessionTimedOut);
        }
        if now_ms.saturating_sub(self.last_activity_ms) >= IDLE_LIMIT_MS {
            self.end_session(Ending::Refused(Refusal::IdleTimedOut));
            return Some(Refusal::IdleTimedOut);
        }
        let running_too_long = now_ms.saturating_sub(self.run_started_ms) >= RUN_LIMIT_MS;
        if self.stage == Stage::Running && running_too_long {
            self.end_task(Some(Refusal::RunTimedOut));
            return Some(Refusal::RunTimedOut);
        }
        None
    }

    /// Finish the running task with an answer. The session stays open for a
    /// follow-up plan. Sends nothing.
    pub fn complete_task(&mut self, now_ms: u64) {
        if self.is_ended() {
            return;
        }
        self.end_task(None);
        self.touch(now_ms);
    }

    /// The planner said done or answered. The running task completes only when
    /// nothing is in flight, consent still holds, and `based_on` is the fresh
    /// observation of this app and display. Sends nothing; a stale answer
    /// changes nothing.
    pub fn finish_task(
        &mut self,
        based_on: u64,
        screen: &ScreenRead,
        now_ms: u64,
    ) -> Result<(), Refusal> {
        if let Some(refusal) = self.tick(now_ms) {
            return Err(refusal);
        }
        if self.stage != Stage::Running {
            return Err(Refusal::NotRunning);
        }
        if self.pending.is_some() {
            return Err(Refusal::InputInFlight);
        }
        if !self.consent.permits(&self.app, &self.route) {
            return Err(self.refuse_task(Refusal::ConsentMissing));
        }
        let observation = match self.check_screen(screen) {
            Ok(observation) => observation,
            Err(refusal) => return Err(self.refuse_task(refusal)),
        };
        if observation.id != based_on {
            return Err(Refusal::StaleObservation);
        }
        self.touch(now_ms);
        self.end_task(None);
        Ok(())
    }

    /// Decide one planner decision. `based_on` is the observation id the planner
    /// saw. Tap ids are resolved only in that observation, never in a newer one.
    pub fn decide(
        &mut self,
        based_on: u64,
        decision: &PilotDecision,
        screen: &ScreenRead,
        now_ms: u64,
    ) -> Verdict {
        if let Some(refusal) = self.tick(now_ms) {
            return Verdict::Refused(refusal);
        }
        // A stale ask, answer or done is judged by the stage first, exactly
        // like a stale tap or scroll. Only a running task can take them at all.
        if self.stage != Stage::Running {
            return Verdict::Refused(Refusal::NotRunning);
        }
        if matches!(
            decision,
            PilotDecision::Ask { .. } | PilotDecision::Answer { .. } | PilotDecision::Done { .. }
        ) {
            return Verdict::Refused(Refusal::NotInput);
        }
        if self.speech {
            return Verdict::Refused(Refusal::SpeechActive);
        }
        if self.pending.is_some() {
            return Verdict::Refused(Refusal::InputInFlight);
        }
        if !self.consent.permits(&self.app, &self.route) {
            return Verdict::Refused(self.refuse_task(Refusal::ConsentMissing));
        }
        let observation = match self.check_screen(screen) {
            Ok(observation) => observation,
            Err(refusal) => return Verdict::Refused(self.refuse_task(refusal)),
        };
        if observation.id != based_on {
            return Verdict::Refused(Refusal::StaleObservation);
        }
        if self.actions >= MAX_ACTIONS {
            return Verdict::Refused(self.refuse_task(Refusal::ActionLimit));
        }
        let action = match decision {
            PilotDecision::Tap { id } => {
                let Some(control) = observation.controls.iter().find(|c| c.id == *id) else {
                    return Verdict::Refused(self.refuse_task(Refusal::UnknownControl));
                };
                if !control.enabled {
                    return Verdict::Refused(self.refuse_task(Refusal::DisabledControl));
                }
                let label = normalize_live_label(&control.label);
                if label.is_empty() {
                    return Verdict::Refused(self.refuse_task(Refusal::UnlabelledControl));
                }
                let same_label = observation
                    .controls
                    .iter()
                    .filter(|c| normalize_live_label(&c.label) == label)
                    .count();
                if same_label != 1 {
                    return Verdict::Refused(self.refuse_task(Refusal::AmbiguousControl));
                }
                if is_forbidden_label(&label) {
                    return Verdict::Refused(self.refuse_task(Refusal::ForbiddenControl));
                }
                Action::Tap {
                    control: control.id,
                    label,
                }
            }
            PilotDecision::Scroll { direction } => Action::Scroll {
                direction: *direction,
            },
            _ => return Verdict::Refused(Refusal::NotInput),
        };
        let on_plan = match (self.plan.get(self.next_step), &action) {
            (Some(PlannedStep::Tap { label: want }), Action::Tap { label: got, .. }) => want == got,
            (Some(PlannedStep::Scroll { direction: want }), Action::Scroll { direction: got }) => {
                want == got
            }
            _ => false,
        };
        if !on_plan {
            self.awaiting = Some(step_of(&action));
            self.stage = Stage::Paused;
            return Verdict::NeedsApproval;
        }
        let signature = screen_signature(observation);
        let key = action_key(&action);
        if self
            .seen
            .iter()
            .any(|(seen_signature, seen_key)| *seen_signature == signature && *seen_key == key)
        {
            return Verdict::Refused(self.refuse_task(Refusal::Cycled));
        }
        self.seen.push((signature, key));
        self.next_request += 1;
        self.pending = Some(Pending {
            request: self.next_request,
            signature_before: signature,
        });
        self.touch(now_ms);
        Verdict::Input(Input {
            run: self.run,
            request: self.next_request,
            observation: observation.id,
            action,
        })
    }

    /// Record the result of an input. Results that match no pending input, or
    /// that belong to another run, are stale and change nothing.
    /// Drop the decided input that was never sent, because a pause or speech came
    /// first. Nothing happened on the screen, so the task continues and Resume
    /// decides the step again. Unlike `record` with `NotPerformed`, this does not
    /// end the task.
    pub fn withdraw(&mut self, run: u64, request: u64) -> Result<(), Refusal> {
        if run != self.run {
            return Err(Refusal::StaleObservation);
        }
        let pending = self
            .pending
            .take_if(|pending| pending.request == request)
            .ok_or(Refusal::StaleObservation)?;
        // The decision was never sent, so it is not an attempt. Only one decision
        // is pending at a time, and it is the last one recorded as seen, so the
        // same step on this screen can be decided again after Resume.
        if self
            .seen
            .last()
            .is_some_and(|(signature, _)| *signature == pending.signature_before)
        {
            self.seen.pop();
        }
        Ok(())
    }

    pub fn record(
        &mut self,
        run: u64,
        request: u64,
        outcome: InputOutcome,
        after: &ScreenRead,
        now_ms: u64,
    ) -> Result<(), Refusal> {
        if run != self.run {
            return Err(Refusal::StaleObservation);
        }
        let Some(pending) = self.pending.take_if(|p| p.request == request) else {
            return Err(Refusal::StaleObservation);
        };
        match outcome {
            InputOutcome::Performed => {}
            InputOutcome::NotPerformed => {
                self.end_task(Some(Refusal::InputFailed));
                return Ok(());
            }
            InputOutcome::Uncertain => {
                self.end_task(Some(Refusal::UncertainInput));
                return Ok(());
            }
        }
        self.actions += 1;
        self.next_step += 1;
        self.touch(now_ms);
        let observation = match self.check_screen(after) {
            Ok(observation) => observation,
            Err(refusal) => {
                self.end_task(Some(refusal));
                return Ok(());
            }
        };
        if screen_signature(observation) == pending.signature_before {
            self.unchanged += 1;
        } else {
            self.unchanged = 0;
        }
        if self.unchanged >= STALL_LIMIT {
            self.end_task(Some(Refusal::Stalled));
        } else if self.actions >= MAX_ACTIONS {
            self.end_task(Some(Refusal::ActionLimit));
        }
        Ok(())
    }

    fn check_screen<'a>(&self, screen: &'a ScreenRead) -> Result<&'a Observation, Refusal> {
        let ScreenRead::Complete(observation) = screen else {
            return Err(Refusal::ScreenUnreadable);
        };
        if observation.fingerprint.package != self.app {
            return Err(Refusal::AppChanged);
        }
        if let Some(display) = &self.display {
            if !same_display(display, &observation.fingerprint) {
                return Err(Refusal::DisplayChanged);
            }
        }
        Ok(observation)
    }

    fn touch(&mut self, now_ms: u64) {
        self.last_activity_ms = now_ms;
    }

    /// Clear everything tied to the current plan and input.
    fn clear_task(&mut self) {
        self.pending = None;
        self.awaiting = None;
        self.next_step = 0;
        self.actions = 0;
        self.unchanged = 0;
        self.seen.clear();
    }

    /// End the task, revoke its approvals and return to review.
    fn end_task(&mut self, notice: Option<Refusal>) {
        self.clear_task();
        self.plan.clear();
        self.display = None;
        self.notice = notice;
        self.stage = Stage::Reviewing;
    }

    /// End the whole session. Nothing after this is accepted.
    fn end_session(&mut self, ending: Ending) {
        self.clear_task();
        self.plan.clear();
        self.display = None;
        self.stage = Stage::Ended(ending);
    }

    /// End the task with `refusal` and return it.
    fn refuse_task(&mut self, refusal: Refusal) -> Refusal {
        self.end_task(Some(refusal));
        refusal
    }
}

fn normalize_step(step: PlannedStep) -> PlannedStep {
    match step {
        PlannedStep::Tap { label } => PlannedStep::Tap {
            label: normalize_live_label(&label),
        },
        scroll @ PlannedStep::Scroll { .. } => scroll,
    }
}

fn step_of(action: &Action) -> PlannedStep {
    match action {
        Action::Tap { label, .. } => PlannedStep::Tap {
            label: label.clone(),
        },
        Action::Scroll { direction } => PlannedStep::Scroll {
            direction: *direction,
        },
    }
}

fn action_key(action: &Action) -> String {
    match action {
        Action::Tap { label, .. } => format!("tap:{label}"),
        Action::Scroll { direction } => match direction {
            ScrollDirection::Up => "scroll:up".to_owned(),
            ScrollDirection::Down => "scroll:down".to_owned(),
        },
    }
}

fn same_display(a: &Fingerprint, b: &Fingerprint) -> bool {
    a.size == b.size && a.orientation == b.orientation
}

fn fnv1a(mut hash: u64, bytes: &[u8]) -> u64 {
    for byte in bytes {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

/// Identifies one screen by its app, display and normalized control labels.
/// Ids are left out, so the same screen read twice gives the same value.
fn screen_signature(observation: &Observation) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325_u64;
    hash = fnv1a(hash, observation.fingerprint.package.as_bytes());
    hash = fnv1a(hash, &observation.fingerprint.size.0.to_le_bytes());
    hash = fnv1a(hash, &observation.fingerprint.size.1.to_le_bytes());
    hash = fnv1a(hash, observation.fingerprint.orientation.as_bytes());
    for control in &observation.controls {
        hash = fnv1a(hash, normalize_live_label(&control.label).as_bytes());
        hash = fnv1a(hash, &[0x1f]);
    }
    hash = fnv1a(hash, &observation.content.to_le_bytes());
    hash
}

#[cfg(test)]
mod tests {
    use super::*;

    const APP: &str = "com.example.files";
    const LOCAL: &str = "local-gguf";

    fn route() -> PlannerRoute {
        PlannerRoute::Local {
            model: LOCAL.into(),
        }
    }

    fn remote() -> PlannerRoute {
        PlannerRoute::Remote {
            provider: "openai-compatible".into(),
            model: "m".into(),
            endpoint: "https://api.example.com/v1".into(),
        }
    }

    fn fingerprint(package: &str) -> Fingerprint {
        Fingerprint {
            package: package.into(),
            size: (1080, 2400),
            orientation: "0".into(),
        }
    }

    fn control(id: u32, label: &str) -> Control {
        Control {
            id,
            label: label.into(),
            enabled: true,
        }
    }

    fn screen(id: u64, package: &str, controls: Vec<Control>) -> ScreenRead {
        ScreenRead::Complete(Observation {
            id,
            fingerprint: fingerprint(package),
            controls,
            content: 0,
        })
    }

    fn tap_step(label: &str) -> PlannedStep {
        PlannedStep::Tap {
            label: label.into(),
        }
    }

    fn tap(id: u32) -> PilotDecision {
        PilotDecision::Tap { id }
    }

    /// A session with consent granted (when needed), a plan and a running task.
    fn running(route: PlannerRoute, plan: Vec<PlannedStep>, first: &ScreenRead) -> LiveSession {
        let mut session = LiveSession::new(7, APP, route, 0);
        session.grant_consent(0);
        session.replace_plan(plan, 0);
        session
            .start_run(1, first, 0)
            .expect("the run starts on a readable screen");
        session
    }

    fn input(verdict: Verdict) -> Input {
        match verdict {
            Verdict::Input(input) => input,
            other => panic!("expected an input, got {other:?}"),
        }
    }

    fn library_screen(id: u64) -> ScreenRead {
        screen(
            id,
            APP,
            vec![
                control(1, "Home"),
                control(2, "Library"),
                control(3, "Search"),
            ],
        )
    }

    fn downloads_screen(id: u64) -> ScreenRead {
        screen(
            id,
            APP,
            vec![
                control(4, "Downloads"),
                control(5, "Music"),
                control(6, "Back"),
            ],
        )
    }

    fn file_list(id: u64) -> ScreenRead {
        screen(
            id,
            APP,
            vec![control(9, "Trip notes"), control(10, "Photos")],
        )
    }

    #[test]
    fn two_taps_on_different_screens_then_done() {
        let plan = vec![tap_step("Library"), tap_step("Downloads")];
        let first = library_screen(1);
        let mut session = running(route(), plan, &first);

        let library = input(session.decide(1, &tap(2), &first, 10));
        assert_eq!(library.run, 7);
        assert_eq!(
            library.action,
            Action::Tap {
                control: 2,
                label: "library".into()
            }
        );
        session
            .record(
                7,
                library.request,
                InputOutcome::Performed,
                &downloads_screen(2),
                20,
            )
            .expect("the pending input is recorded");

        let downloads = input(session.decide(2, &tap(4), &downloads_screen(2), 30));
        session
            .record(
                7,
                downloads.request,
                InputOutcome::Performed,
                &file_list(3),
                40,
            )
            .expect("the second input is recorded");

        session.complete_task(50);
        assert_eq!(session.stage(), &Stage::Reviewing);
        assert_eq!(session.notice(), None);
    }

    #[test]
    fn a_follow_up_in_the_same_session_needs_a_fresh_plan_and_run() {
        let plan = vec![tap_step("Library")];
        let first = library_screen(1);
        let mut session = running(route(), plan, &first);
        let library = input(session.decide(1, &tap(2), &first, 10));
        session
            .record(
                7,
                library.request,
                InputOutcome::Performed,
                &file_list(2),
                20,
            )
            .expect("recorded");
        session.complete_task(30);

        session.replace_plan(
            vec![PlannedStep::Scroll {
                direction: ScrollDirection::Down,
            }],
            40,
        );
        session
            .start_run(2, &file_list(2), 50)
            .expect("the follow-up runs without new consent");
        let scroll = input(session.decide(
            2,
            &PilotDecision::Scroll {
                direction: ScrollDirection::Down,
            },
            &file_list(2),
            60,
        ));
        assert_eq!(
            scroll.action,
            Action::Scroll {
                direction: ScrollDirection::Down
            }
        );
    }

    #[test]
    fn a_tap_resolves_only_in_the_observation_the_planner_saw() {
        let plan = vec![tap_step("Library")];
        let first = library_screen(1);
        let mut session = running(route(), plan, &first);
        // The planner saw observation 1, but the screen is now observation 2.
        let verdict = session.decide(1, &tap(2), &downloads_screen(2), 10);
        assert_eq!(verdict, Verdict::Refused(Refusal::StaleObservation));
        assert!(
            !session.is_ended(),
            "a stale decision does not end the task"
        );
    }

    #[test]
    fn nothing_is_sent_before_run_or_without_consent() {
        let first = library_screen(1);
        let mut session = LiveSession::new(7, APP, remote(), 0);
        session.replace_plan(vec![tap_step("Library")], 0);
        assert_eq!(
            session.start_run(1, &first, 0),
            Err(Refusal::ConsentMissing)
        );
        assert_eq!(
            session.decide(1, &tap(2), &first, 1),
            Verdict::Refused(Refusal::NotRunning)
        );
        session.grant_consent(2);
        session
            .start_run(1, &first, 3)
            .expect("consent allows the run");
    }

    #[test]
    fn a_local_route_needs_no_consent() {
        let mut session = LiveSession::new(7, APP, route(), 0);
        assert!(ConsentLedger::default().permits(APP, &route()));
        session.replace_plan(vec![tap_step("Library")], 0);
        session
            .start_run(1, &library_screen(1), 0)
            .expect("local runs start without consent");
    }

    #[test]
    fn consent_is_bound_to_app_and_route_and_a_route_change_clears_it() {
        let mut ledger = ConsentLedger::default();
        ledger.grant(APP, &remote());
        assert!(ledger.permits(APP, &remote()));
        assert!(!ledger.permits("com.other.app", &remote()));
        let other = PlannerRoute::Remote {
            provider: "anthropic".into(),
            model: "m".into(),
            endpoint: "https://api.example.com/v1".into(),
        };
        assert!(!ledger.permits(APP, &other));
        ledger.revoke();
        assert!(!ledger.permits(APP, &remote()));

        let mut session = LiveSession::new(7, APP, remote(), 0);
        session.grant_consent(0);
        session.replace_plan(vec![tap_step("Library")], 0);
        session.change_route(other);
        session.replace_plan(vec![tap_step("Library")], 1);
        assert_eq!(
            session.start_run(1, &library_screen(1), 2),
            Err(Refusal::ConsentMissing)
        );
    }

    #[test]
    fn cli_routes_leave_the_device_and_need_consent() {
        let cli = PlannerRoute::Cli {
            harness: "claude".into(),
            model: "m".into(),
        };
        assert!(cli.leaves_device());
        assert!(!route().leaves_device());
    }

    #[test]
    fn an_action_outside_the_plan_pauses_for_a_fresh_approval() {
        let first = library_screen(1);
        let mut session = running(route(), vec![tap_step("Library")], &first);
        let verdict = session.decide(1, &tap(3), &first, 10);
        assert_eq!(verdict, Verdict::NeedsApproval);
        assert_eq!(session.stage(), &Stage::Paused);
        assert_eq!(session.awaiting_approval(), Some(&tap_step("search")));
        assert_eq!(
            session.approve(tap_step("Home"), 11),
            Err(Refusal::NoApproval),
            "an approval covers only the step it was asked for"
        );
        session
            .approve(tap_step("Search"), 12)
            .expect("the exact step is approved");
        assert_eq!(session.stage(), &Stage::Running);
        let search = input(session.decide(1, &tap(3), &first, 13));
        assert_eq!(
            search.action,
            Action::Tap {
                control: 3,
                label: "search".into()
            }
        );
    }

    #[test]
    fn forbidden_controls_are_refused_whatever_the_plan_says() {
        for label in [
            "Send",
            "Delete",
            "Pay now",
            "Allow access",
            "Install",
            "Password",
        ] {
            let screen = screen(1, APP, vec![control(1, label)]);
            let mut session = running(route(), vec![tap_step(label)], &screen);
            assert_eq!(
                session.decide(1, &tap(1), &screen, 10),
                Verdict::Refused(Refusal::ForbiddenControl),
                "{label}"
            );
            assert_eq!(session.notice(), Some(Refusal::ForbiddenControl));
        }
        assert!(!is_forbidden_label("Downloads"));
        assert!(!is_forbidden_label("Trip notes"));
    }

    #[test]
    fn disabled_missing_unlabelled_and_ambiguous_targets_are_refused() {
        let disabled = screen(
            1,
            APP,
            vec![Control {
                id: 1,
                label: "Library".into(),
                enabled: false,
            }],
        );
        let mut session = running(route(), vec![tap_step("Library")], &disabled);
        assert_eq!(
            session.decide(1, &tap(1), &disabled, 10),
            Verdict::Refused(Refusal::DisabledControl)
        );

        let unlabelled = screen(1, APP, vec![control(1, "   ")]);
        let mut session = running(route(), vec![tap_step("Library")], &unlabelled);
        assert_eq!(
            session.decide(1, &tap(1), &unlabelled, 10),
            Verdict::Refused(Refusal::UnlabelledControl)
        );

        let twins = screen(1, APP, vec![control(1, "Library"), control(2, "library")]);
        let mut session = running(route(), vec![tap_step("Library")], &twins);
        assert_eq!(
            session.decide(1, &tap(1), &twins, 10),
            Verdict::Refused(Refusal::AmbiguousControl)
        );

        let first = library_screen(1);
        let mut session = running(route(), vec![tap_step("Library")], &first);
        assert_eq!(
            session.decide(1, &tap(99), &first, 10),
            Verdict::Refused(Refusal::UnknownControl)
        );
    }

    #[test]
    fn app_display_and_unreadable_screens_end_the_task() {
        let first = library_screen(1);
        let mut session = running(route(), vec![tap_step("Library")], &first);
        let other_app = screen(2, "com.other.app", vec![control(2, "Library")]);
        assert_eq!(
            session.decide(2, &tap(2), &other_app, 10),
            Verdict::Refused(Refusal::AppChanged)
        );
        assert_eq!(session.notice(), Some(Refusal::AppChanged));
        assert_eq!(
            session.stage(),
            &Stage::Reviewing,
            "the task ended, the session did not"
        );

        let mut session = running(route(), vec![tap_step("Library")], &first);
        let rotated = ScreenRead::Complete(Observation {
            id: 2,
            fingerprint: Fingerprint {
                package: APP.into(),
                size: (2400, 1080),
                orientation: "1".into(),
            },
            controls: vec![control(2, "Library")],
            content: 0,
        });
        assert_eq!(
            session.decide(2, &tap(2), &rotated, 10),
            Verdict::Refused(Refusal::DisplayChanged)
        );

        let mut session = running(route(), vec![tap_step("Library")], &first);
        assert_eq!(
            session.decide(1, &tap(2), &ScreenRead::Unreadable, 10),
            Verdict::Refused(Refusal::ScreenUnreadable)
        );
    }

    #[test]
    fn an_uncertain_input_stops_the_task_and_is_never_retried() {
        let first = library_screen(1);
        let mut session = running(route(), vec![tap_step("Library")], &first);
        let library = input(session.decide(1, &tap(2), &first, 10));
        session
            .record(7, library.request, InputOutcome::Uncertain, &first, 20)
            .expect("the result is recorded");
        assert_eq!(session.notice(), Some(Refusal::UncertainInput));
        assert_eq!(session.stage(), &Stage::Reviewing);
        assert_eq!(
            session.decide(1, &tap(2), &first, 30),
            Verdict::Refused(Refusal::NotRunning),
            "a fresh Run press is needed before anything else is sent"
        );
    }

    #[test]
    fn a_late_or_foreign_result_changes_nothing() {
        let first = library_screen(1);
        let mut session = running(route(), vec![tap_step("Library")], &first);
        let library = input(session.decide(1, &tap(2), &first, 10));
        assert_eq!(
            session.record(7, library.request + 1, InputOutcome::Performed, &first, 20),
            Err(Refusal::StaleObservation)
        );
        assert_eq!(
            session.record(8, library.request, InputOutcome::Performed, &first, 20),
            Err(Refusal::StaleObservation),
            "another run's result is ignored"
        );
        assert_eq!(
            session.decide(1, &tap(2), &first, 21),
            Verdict::Refused(Refusal::InputInFlight)
        );
    }

    #[test]
    fn a_stopped_session_ignores_its_late_result() {
        let first = library_screen(1);
        let mut session = running(route(), vec![tap_step("Library")], &first);
        let library = input(session.decide(1, &tap(2), &first, 10));
        session.stop();
        assert_eq!(session.stage(), &Stage::Ended(Ending::Stopped));
        assert_eq!(
            session.record(7, library.request, InputOutcome::Performed, &first, 20),
            Err(Refusal::StaleObservation)
        );
        assert_eq!(
            session.decide(1, &tap(2), &first, 21),
            Verdict::Refused(Refusal::NotRunning)
        );
    }

    #[test]
    fn two_unchanged_screens_in_a_row_stall_the_task() {
        let same = |id: u64| screen(id, APP, vec![control(1, "Open"), control(2, "Close")]);
        let plan = vec![tap_step("Open"), tap_step("Close")];
        let first = same(1);
        let mut session = running(route(), plan, &first);
        let open = input(session.decide(1, &tap(1), &first, 10));
        session
            .record(7, open.request, InputOutcome::Performed, &same(2), 20)
            .expect("recorded");
        let close = input(session.decide(2, &tap(2), &same(2), 30));
        session
            .record(7, close.request, InputOutcome::Performed, &same(3), 40)
            .expect("recorded");
        assert_eq!(session.notice(), Some(Refusal::Stalled));
        assert_eq!(session.stage(), &Stage::Reviewing);
    }

    #[test]
    fn the_same_action_on_the_same_screen_is_a_cycle() {
        let scroll_down = PilotDecision::Scroll {
            direction: ScrollDirection::Down,
        };
        let plan = vec![
            PlannedStep::Scroll {
                direction: ScrollDirection::Down,
            },
            PlannedStep::Scroll {
                direction: ScrollDirection::Down,
            },
        ];
        let first = file_list(1);
        let mut session = running(route(), plan, &first);
        let one = input(session.decide(1, &scroll_down, &first, 10));
        session
            .record(7, one.request, InputOutcome::Performed, &file_list(2), 20)
            .expect("recorded");
        assert_eq!(
            session.decide(2, &scroll_down, &file_list(2), 30),
            Verdict::Refused(Refusal::Cycled)
        );
    }

    #[test]
    fn the_action_limit_is_eight_per_task() {
        let mut steps = Vec::new();
        let mut screens = Vec::new();
        for n in 0..MAX_ACTIONS {
            steps.push(PlannedStep::Scroll {
                direction: ScrollDirection::Down,
            });
            screens.push(screen(
                u64::from(n) + 1,
                APP,
                vec![control(n + 1, &format!("Row {n}"))],
            ));
        }
        let first = screens[0].clone();
        let mut session = running(route(), steps, &first);
        for (n, current) in screens.iter().enumerate().take(MAX_ACTIONS as usize) {
            let id = match current {
                ScreenRead::Complete(observation) => observation.id,
                ScreenRead::Unreadable => unreachable!(),
            };
            let request = input(session.decide(
                id,
                &PilotDecision::Scroll {
                    direction: ScrollDirection::Down,
                },
                current,
                10,
            ));
            let next = screen(
                100 + n as u64,
                APP,
                vec![control(50 + n as u32, &format!("Next {n}"))],
            );
            session
                .record(7, request.request, InputOutcome::Performed, &next, 20)
                .expect("recorded");
        }
        assert_eq!(session.notice(), Some(Refusal::ActionLimit));
    }

    #[test]
    fn a_task_past_two_minutes_stops_and_an_idle_session_ends() {
        let first = library_screen(1);
        let mut session = running(route(), vec![tap_step("Library")], &first);
        // Keep the session active so only the task limit can fire.
        session.touch(RUN_LIMIT_MS - 1_000);
        assert_eq!(session.tick(RUN_LIMIT_MS), Some(Refusal::RunTimedOut));
        assert_eq!(session.notice(), Some(Refusal::RunTimedOut));
        assert_eq!(session.stage(), &Stage::Reviewing);

        let mut session = LiveSession::new(7, APP, route(), 0);
        assert_eq!(session.tick(IDLE_LIMIT_MS), Some(Refusal::IdleTimedOut));
        assert_eq!(
            session.stage(),
            &Stage::Ended(Ending::Refused(Refusal::IdleTimedOut))
        );
    }

    #[test]
    fn the_session_ends_at_ten_minutes_total_even_when_active() {
        let mut session = LiveSession::new(7, APP, route(), 0);
        let mut now = 0;
        while now + 60_000 < SESSION_LIMIT_MS {
            now += 60_000;
            session.touch(now);
        }
        assert_eq!(
            session.tick(SESSION_LIMIT_MS),
            Some(Refusal::SessionTimedOut)
        );
        assert!(session.is_ended());
    }

    #[test]
    fn speech_onset_suspends_input_and_pause_waits_for_resume() {
        let first = library_screen(1);
        let mut session = running(route(), vec![tap_step("Library")], &first);
        session.speech_onset();
        assert_eq!(
            session.decide(1, &tap(2), &first, 10),
            Verdict::Refused(Refusal::SpeechActive)
        );
        session.speech_end();

        session.pause();
        assert_eq!(session.stage(), &Stage::Paused);
        assert_eq!(
            session.decide(1, &tap(2), &first, 11),
            Verdict::Refused(Refusal::NotRunning)
        );
        session
            .resume(1, &first, 12)
            .expect("an explicit resume on a fresh read");
        let library = input(session.decide(1, &tap(2), &first, 13));
        assert_eq!(library.request, 1);
    }

    #[test]
    fn a_correction_replaces_the_plan_and_needs_a_new_run() {
        let first = library_screen(1);
        let mut session = running(route(), vec![tap_step("Library")], &first);
        session.replace_plan(vec![tap_step("Search")], 10);
        assert_eq!(session.stage(), &Stage::Reviewing);
        assert_eq!(
            session.decide(1, &tap(2), &first, 11),
            Verdict::Refused(Refusal::NotRunning)
        );
        session.start_run(1, &first, 12).expect("a fresh Run press");
        let search = input(session.decide(1, &tap(3), &first, 13));
        assert_eq!(search.request, 1);
    }

    #[test]
    fn planner_only_decisions_send_no_input() {
        let first = library_screen(1);
        let mut session = running(route(), vec![tap_step("Library")], &first);
        assert_eq!(
            session.decide(
                1,
                &PilotDecision::Done {
                    text: "done".into()
                },
                &first,
                10
            ),
            Verdict::Refused(Refusal::NotInput)
        );
    }

    #[test]
    fn a_stale_done_or_answer_is_judged_by_the_stage_first() {
        let first = library_screen(1);
        let mut session = running(route(), vec![tap_step("Library")], &first);
        session.complete_task(5);
        for decision in [
            PilotDecision::Done { text: "ok".into() },
            PilotDecision::Answer { text: "ok".into() },
            PilotDecision::Ask {
                question: "which?".into(),
            },
        ] {
            assert_eq!(
                session.decide(1, &decision, &first, 10),
                Verdict::Refused(Refusal::NotRunning),
                "{decision:?}"
            );
        }
    }

    #[test]
    fn finish_task_completes_only_on_the_fresh_observation() {
        let first = library_screen(1);
        let mut session = running(route(), vec![tap_step("Library")], &first);
        assert_eq!(
            session.finish_task(9, &first, 10),
            Err(Refusal::StaleObservation),
            "an answer about another observation changes nothing"
        );
        assert_eq!(session.stage(), &Stage::Running);
        session
            .finish_task(1, &first, 11)
            .expect("the fresh observation completes the task");
        assert_eq!(session.stage(), &Stage::Reviewing);
        assert_eq!(session.notice(), None);
        assert_eq!(session.finish_task(1, &first, 12), Err(Refusal::NotRunning));
    }

    #[test]
    fn finish_task_waits_for_an_input_in_flight() {
        let first = library_screen(1);
        let mut session = running(route(), vec![tap_step("Library")], &first);
        let _library = input(session.decide(1, &tap(2), &first, 10));
        assert_eq!(
            session.finish_task(1, &first, 11),
            Err(Refusal::InputInFlight)
        );
    }

    #[test]
    fn a_check_only_plan_runs_without_input_and_finishes() {
        let first = library_screen(1);
        let mut session = LiveSession::new(7, APP, route(), 0);
        session.replace_plan(Vec::new(), 0);
        session
            .start_run(1, &first, 1)
            .expect("an empty plan with a check still starts");
        session
            .finish_task(1, &first, 2)
            .expect("the check reads the fresh screen and completes");
        assert_eq!(session.stage(), &Stage::Reviewing);
    }

    #[test]
    fn stop_before_any_run_sends_nothing() {
        let mut session = LiveSession::new(7, APP, remote(), 0);
        session.stop();
        assert_eq!(session.stage(), &Stage::Ended(Ending::Stopped));
        assert_eq!(
            session.start_run(1, &library_screen(1), 1),
            Err(Refusal::NotRunning)
        );
    }

    #[test]
    fn a_lone_plan_step_for_a_scroll_must_match_its_direction() {
        let first = file_list(1);
        let mut session = running(
            route(),
            vec![PlannedStep::Scroll {
                direction: ScrollDirection::Down,
            }],
            &first,
        );
        assert_eq!(
            session.decide(
                1,
                &PilotDecision::Scroll {
                    direction: ScrollDirection::Up
                },
                &first,
                10
            ),
            Verdict::NeedsApproval
        );
    }

    fn two_controls(id: u64, first: &str, second: &str) -> ScreenRead {
        screen(id, APP, vec![control(0, first), control(1, second)])
    }

    #[test]
    fn a_first_tap_needs_exactly_one_exact_enabled_control() {
        let one = screen(1, APP, vec![control(7, "Library")]);
        assert_eq!(
            first_tap_target(&one, "library"),
            FirstTap::Target { control: 7 }
        );
        assert_eq!(first_tap_target(&one, "Libr"), FirstTap::Missing);
        assert_eq!(first_tap_target(&one, "Gufu"), FirstTap::Missing);
    }

    #[test]
    fn an_absent_label_is_missing_even_when_it_is_readable_text() {
        // Readable text is not a control, so it never counts as a target.
        let text_only = ScreenRead::Complete(Observation {
            id: 1,
            fingerprint: fingerprint(APP),
            controls: vec![control(0, "Home")],
            content: 0,
        });
        assert_eq!(first_tap_target(&text_only, "Gufu"), FirstTap::Missing);
    }

    #[test]
    fn duplicate_labels_are_not_a_unique_target() {
        let twice = two_controls(1, "Open", "Open");
        assert_eq!(first_tap_target(&twice, "Open"), FirstTap::Duplicate);
    }

    #[test]
    fn a_permitted_label_is_not_forbidden_and_a_forbidden_one_is_refused() {
        let screen_with_send = screen(1, APP, vec![control(0, "Send"), control(1, "Inbox")]);
        assert_eq!(
            first_tap_target(&screen_with_send, "Send"),
            FirstTap::Forbidden
        );
        assert_eq!(
            first_tap_target(&screen_with_send, "Inbox"),
            FirstTap::Target { control: 1 }
        );
    }

    #[test]
    fn an_unreadable_screen_never_proves_absence() {
        assert_eq!(
            first_tap_target(&ScreenRead::Unreadable, "Gufu"),
            FirstTap::Unreadable
        );
    }
}

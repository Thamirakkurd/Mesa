//! Pilot Live session worker: one bounded run, off the actor.
//!
//! The actor admits the session through `PilotService` and hands the worker one
//! owned [`PilotCall`]. The worker never touches chat state. It binds the app on
//! the person's press, asks for consent before a remote planner sees anything,
//! plans once from one screen read, and then runs each reviewed step: a fresh
//! read, one planner decision, the gate's verdict, an outline, a second read
//! that must name the same target, one tap or swipe, and a read after it.
//!
//! Every exit goes through [`SessionWorker::run`]: the pill is hidden, the run's
//! dump file is removed, the gate is stopped, the session memory is cleared and
//! exactly one [`SessionEvent::Ended`] is sent.

use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use mesa_core::pilot_live_session::{
    first_tap_target, Action, FirstTap, Input, InputOutcome, LiveSession, PlannedStep,
    PlannerRoute, Refusal, ScreenRead, Stage, Verdict, IDLE_LIMIT_MS, RUN_LIMIT_MS,
    SESSION_LIMIT_MS,
};
use mesa_proto::{
    normalize_live_label, parse_pilot_review, PilotDecision, PilotReview, PilotSessionPhase,
    PilotSessionView, ReviewStep, ScrollDirection,
};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender};
use tokio::time::{sleep, sleep_until, Instant};
use tokio_util::sync::CancellationToken;

use super::input::{input_failed, swipe_command, tap_command};
use super::live::{
    dump_command, dump_path, excluded_package, parse_fingerprint, parse_live_tree, LiveFingerprint,
    LiveHostSink, Rect, FINGERPRINT_COMMAND,
};
use super::rish::is_not_sent;
use super::session_prompt::{plan_turn, PlannerTurn, MAX_TASK_CHARS};
use super::session_view::{
    build_session_read, centre_of, check_visible, SessionRead, VisibleCheck,
};
use super::{PilotCall, PilotService};

/// Pill payload (run id, phase, message, actions and steps).
pub const HOST_SESSION_SHOW: &str = "pilot_session_show";
/// Text-only notes for the pill (capture and Heard lines). Never rebuilds its buttons.
pub const HOST_SESSION_NOTE: &str = "pilot_session_note";
/// Hide the pill. Payload: the run id.
pub const HOST_SESSION_HIDE: &str = "pilot_session_hide";
/// Draw the outline of one target. Payload: run id, newline, `left top right bottom`.
pub const HOST_SESSION_OUTLINE: &str = "pilot_session_outline";
/// Remove the outline. Payload: the run id.
pub const HOST_SESSION_OUTLINE_CLEAR: &str = "pilot_session_outline_clear";
/// Prepare the Hands-free microphone while Mesa is visible: the permission and
/// the foreground service. Nothing is recorded. Payload: the run id.
pub const HOST_SESSION_MIC_PREPARE: &str = "pilot_session_mic_prepare";
/// Start recording for a run, after the bind and consent. Kotlin answers with
/// `session_mic_started` once the recorder runs. Payload: the run id.
pub const HOST_SESSION_MIC_START: &str = "pilot_session_mic_start";
/// Release the recorder (Pause). The permission and service stay prepared.
/// Payload: the run id.
pub const HOST_SESSION_MIC_RELEASE: &str = "pilot_session_mic_release";
/// Stop the Hands-free microphone for a run. Payload: the run id.
pub const HOST_SESSION_MIC_STOP: &str = "pilot_session_mic_stop";

/// How long an outline stays on screen before its tap, so the target is visible.
const OUTLINE_HOLD: Duration = Duration::from_millis(700);
/// How long the worker waits for the pill to confirm the outline's first draw.
/// No confirmation in time means nothing is tapped.
const DRAW_WAIT: Duration = Duration::from_secs(1);
/// Length of one scroll gesture.
const SWIPE_MS: u32 = 300;
const READ_LIMIT: Duration = Duration::from_secs(8);
/// How often a wait with a bound app re-checks the app in front (metadata only).
const WATCH_EVERY: Duration = Duration::from_secs(2);
const DUMP_LIMIT: Duration = Duration::from_secs(9);
const INPUT_LIMIT: Duration = Duration::from_secs(10);
const CLEANUP_LIMIT: Duration = Duration::from_secs(5);
/// The gate's run number for this worker. Every gate call uses it.
const GATE_RUN: u64 = 1;
/// The session ended because the app or display changed. The pill and Settings
/// show this text, and it never names the other app.
const APP_CHANGED: &str = "The app or screen changed, so the session ended. Start a new session.";

/// Why a read did not give a screen of the bound app and display.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Unread {
    /// Another app or display is in front. The session ends.
    Foreign,
    /// The screen could not be read consistently. Nothing is sent for it.
    Unreadable,
}

fn unread_text(unread: Unread) -> &'static str {
    match unread {
        Unread::Foreign => "The app or screen changed. Nothing else was sent.",
        Unread::Unreadable => "Could not read this screen. Nothing was sent.",
    }
}
/// The consent question names the app and what leaves the phone.
fn consent_question(app: &str, disclosure: &str) -> String {
    format!(
        "Share with {disclosure}? Mesa sends only your task and the labels and text of \
         {app} screens read in this session. Nothing is sent if you decline."
    )
}

const REVIEW_MESSAGE: &str = "Review the steps. Nothing is tapped until you press Run.";
const PILL_COVERS_TAP: &str =
    "The pill covers the next button, so nothing was tapped. Move the pill, then press Run again.";
const PLANNER_WAIT_LINE: &str = "Waiting for the model to plan the steps.";
const VERIFYING_MESSAGE: &str = "Checking the screen before this step. Nothing is sent yet.";
const LISTEN_MESSAGE: &str = "Say the task. Say stop to end.";
const LISTENING_CORRECTION: &str = "Listening to correction. Nothing is sent.";
const TRANSCRIBING: &str = "Transcribing. Nothing is sent.";
const PAUSED_BEFORE_TASK: &str = "Paused before the next step. Nothing was sent.";
const PLANNING_INTERRUPTED: &str = "Planning was interrupted. Nothing was sent.";
const SUSPENDED_MESSAGE: &str =
    "Nothing usable was heard. Press Resume or Try again. Nothing is sent.";

/// Longest status line put on the pill, in characters.
const MAX_MESSAGE_CHARS: usize = 240;
/// Scroll down and check again needs a verified check. Without one, ask what to find.
const NO_CHECK_MESSAGE: &str = "There is no check to look for yet. Say the task and what to find, \
    then press Run.";
const PILL_FAILED: &str = "The pill could not be shown. Check Pill On and the overlay permission.";
/// How long the phone has to confirm that the recorder started.
const MIC_START_WAIT: Duration = Duration::from_secs(5);
const MIC_NOT_STARTED: &str =
    "The microphone did not start, so the session stopped. Nothing else will be tapped.";

/// The future a planner returns. It resolves to the reply text, or to a short
/// failure text that never contains the reply.
pub type PlannerFuture<'a> = Pin<Box<dyn Future<Output = Result<String, String>> + Send + 'a>>;

/// One text-only planner. `cancel` ends the request and its provider work at once.
pub trait SessionPlanner: Send + Sync {
    fn complete<'a>(
        &'a self,
        turn: &'a PlannerTurn,
        cancel: &'a CancellationToken,
    ) -> PlannerFuture<'a>;
}

/// One press or instruction from the actor. Each names this session by
/// construction: the actor drops presses that carry another run id.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionCommand {
    /// Use this app: bind the foreground app now.
    Use,
    /// Consent to share with the planner route.
    Share,
    /// Do not share. Nothing is sent.
    Decline,
    /// Run the reviewed plan, once.
    Run,
    /// Ask the planner for a new plan from a fresh read.
    Replan,
    /// Approve the one step the gate is waiting on.
    Approve,
    Pause,
    Resume,
    /// Scroll down and check again, with the same check text.
    Again,
    /// Read the screen once more and check the held first tap against it.
    Check,
    Stop,
    /// The pill could not be shown or drawn.
    PillFailed,
    /// The phone locked. Ends the run, the actor says why.
    Locked,
    /// The microphone stopped, was denied or could not start. Ends the run.
    MicFailed,
    /// Speech began. Input is blocked at once, stale planning is cancelled, and
    /// the current bounded utterance is heard. It never pauses the recorder.
    SpeechOnset,
    /// Speech ended and its utterance is being transcribed.
    SpeechEnd,
    /// The actor stored a transcript in the spoken slot. Take it with `take_spoken`.
    Heard,
    /// The phone has the microphone permission and service ready for this run.
    /// Recording has not started; nothing is heard yet.
    MicReady,
    /// The phone started the recorder for this run. Audio counts from here.
    MicStarted,
    /// The last speech gave no usable words: silence, noise, a burst too short
    /// to be speech, or a failed transcript. Input stays suspended.
    Unheard,
    /// Try again: listen for a correction once more, input still suspended.
    Retry,
}

/// How the session ended. Sent once, as the last event.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionEnd {
    /// The person pressed Stop, or the actor or pill went away.
    Stopped,
    /// The person did not agree to share. Nothing was sent.
    Declined,
    /// The idle or total time limit ended the session.
    TimedOut,
    /// A fixed, user-facing reason, such as an unreadable screen.
    Failed(String),
}

/// What the worker reports to the actor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionEvent {
    /// Boxed: a view is much larger than the end report.
    View(Box<PilotSessionView>),
    Ended(SessionEnd),
}

/// Everything the worker needs from the actor, moved in once.
pub struct SessionSetup {
    pub run_id: String,
    /// The task text the person typed. Held only while the session runs.
    pub task: String,
    pub route: PlannerRoute,
    /// Short label for the route, shown on the pill and in Settings.
    pub route_label: String,
    /// Non-secret route detail for the consent question (model, endpoint host,
    /// charges). Empty for a route that stays on this phone.
    pub disclosure: String,
    pub planner: Arc<dyn SessionPlanner>,
    pub pilot: Arc<PilotService>,
    pub call: PilotCall,
    pub host: LiveHostSink,
    pub commands: UnboundedReceiver<SessionCommand>,
    pub events: UnboundedSender<SessionEvent>,
    /// First-draw acknowledgements from the pill, each one the outline's
    /// rectangle as `left top right bottom`. Only the matching one counts.
    pub draws: UnboundedReceiver<String>,
    /// The latest final transcript, written by the actor and taken by the
    /// worker on `Heard`. An empty task means the task is spoken.
    pub spoken: Arc<std::sync::Mutex<Option<String>>>,
    /// The pill's last reported rectangle, written by the actor. Unknown until the
    /// pill reports it, and an unknown pill covers nothing.
    pub pill: Arc<std::sync::Mutex<Option<Rect>>>,
    /// Hands-free: the microphone opens only after the bind and any consent.
    pub hands_free: bool,
    /// Shared with the actor, which drops every audio chunk while it is false.
    pub capture: Arc<AtomicBool>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Limit {
    Session,
    Idle,
    Run,
}

/// The outcome of one wait on device or planner work.
enum Guard<T> {
    Done(T),
    Paused,
    /// Speech began during the wait. Input is blocked and the work is cancelled.
    Interrupted,
    Stopped,
    TimedOut(Limit),
}

/// How one task ended. The session continues unless the caller says otherwise.
enum TaskEnd {
    Finished(String),
    Stopped(String),
    /// Stop or a session limit: the caller ends the session.
    Ended,
    /// A spoken correction replaced the task. The driver plans it again.
    Corrected(String),
}

/// What one step of a task does next.
enum Flow {
    Continue,
    Task(TaskEnd),
}

enum FollowUp {
    Again,
    Replan,
}

/// One planning attempt: a reviewed plan with the read it was made from, or a
/// request that speech cancelled.
enum Planned {
    Ready(PilotReview, SessionRead),
    Again,
}

/// What the check at Run decides.
enum Recheck {
    /// The first tap is one exact control: the task may start.
    Run,
    /// The tap was found again after a hold: show Review, and wait for Run.
    Review,
    /// The tap is still held: ask for a new plan.
    Plan,
}

/// What a held first tap resolves to.
enum Blocked {
    /// Read the screen once more and check the same tap.
    Check,
    /// Ask the planner for a new plan from a fresh read.
    Replan,
}

/// What one listen after speech produced.
enum Listen {
    /// A usable correction, or the spoken task while listening.
    Correction(String),
    /// Nothing usable. Input stays suspended.
    Unheard,
    /// Pause was pressed during the speech.
    Paused,
    /// Stop, a lock, or the end of the session.
    Stopped,
}

/// What speech resolved to for the wait it interrupted.
enum Interruption {
    Correction(String),
    Resume,
    Paused,
    Stopped,
}

/// What a suspended wait resolves to.
enum Hold {
    Resume,
    Retry,
    Stopped,
}

/// One bound session. Created once per Use this app press.
pub struct SessionWorker {
    run_id: String,
    task: String,
    route: PlannerRoute,
    disclosure: String,
    planner: Arc<dyn SessionPlanner>,
    pilot: Arc<PilotService>,
    call: PilotCall,
    host: LiveHostSink,
    commands: UnboundedReceiver<SessionCommand>,
    events: UnboundedSender<SessionEvent>,
    draws: UnboundedReceiver<String>,
    spoken: Arc<std::sync::Mutex<Option<String>>>,
    hands_free: bool,
    /// Shared with the actor's audio gate. Only the worker opens it.
    capture: Arc<AtomicBool>,
    /// The phone reported the permission and service ready for this run.
    mic_ready: bool,
    /// A start was requested and its confirmation is awaited.
    mic_expect: bool,
    /// The phone confirmed the recorder started for the current request.
    mic_started: bool,
    /// An end found while the microphone was being started. Reported on return.
    pending_end: Option<SessionEnd>,
    /// Set once the foreground app is bound. Only then does the worker watch it.
    watch_on: bool,
    /// Counts the reviewed plans, so each press id names its plan.
    plan_no: u64,
    /// Counts the views shown, so each set of buttons gets a fresh `press_id`.
    press_seq: u64,
    base: Instant,
    last_activity: Instant,
    run_started: Option<Instant>,
    /// Cancelled by Pause (and by Stop). Replaced on Resume.
    interrupt: CancellationToken,
    view: PilotSessionView,
    /// The last task ended with its verified check (never a stop or a refusal).
    verified_end: bool,
    /// The pill's last reported rectangle (see `SessionSetup::pill`).
    pill: Arc<std::sync::Mutex<Option<Rect>>>,
    gate: LiveSession,
    /// The foreground app, display size and rotation captured on Use this app.
    /// Every read, provider request and input is checked against this one value.
    binding: LiveFingerprint,
    /// Set when the app or display changed. The session ends with [`APP_CHANGED`].
    foreign: bool,
    read: Option<SessionRead>,
    read_seq: u64,
    steps: Vec<ReviewStep>,
    check: Option<String>,
    performed: usize,
    /// Set while the suspended view is shown, so its buttons include Try again.
    suspended_view: bool,
    /// Numbers each outline, so a confirmation names exactly one draw request.
    draw_seq: u64,
}

impl SessionWorker {
    pub fn new(setup: SessionSetup) -> Self {
        let now = Instant::now();
        let interrupt = setup.call.token.child_token();
        let view = PilotSessionView {
            run_id: setup.run_id.clone(),
            route: setup.route_label,
            ..PilotSessionView::default()
        };
        let gate = LiveSession::new(GATE_RUN, "", setup.route.clone(), 0);
        Self {
            run_id: setup.run_id,
            task: setup.task,
            route: setup.route,
            disclosure: setup.disclosure,
            planner: setup.planner,
            pilot: setup.pilot,
            call: setup.call,
            host: setup.host,
            commands: setup.commands,
            events: setup.events,
            draws: setup.draws,
            spoken: setup.spoken,
            hands_free: setup.hands_free,
            capture: setup.capture,
            mic_ready: false,
            mic_expect: false,
            mic_started: false,
            pending_end: None,
            watch_on: false,
            plan_no: 0,
            press_seq: 0,
            base: now,
            last_activity: now,
            run_started: None,
            interrupt,
            view,
            verified_end: false,
            pill: setup.pill,
            gate,
            binding: LiveFingerprint {
                package: String::new(),
                screen: (0, 0, 0, 0),
                rotation: String::new(),
            },
            foreign: false,
            read: None,
            read_seq: 0,
            steps: Vec::new(),
            check: None,
            performed: 0,
            suspended_view: false,
            draw_seq: 0,
        }
    }

    /// Run the session to its end, then tear down. Every exit passes here.
    pub async fn run(mut self) -> SessionEnd {
        let drove = self.drive().await;
        // A change of app or display ends the session, whatever the drive saw.
        let end = if self.foreign {
            SessionEnd::Failed(APP_CHANGED.to_owned())
        } else {
            drove
        };
        // The ended view keeps no plan, check or consent text.
        self.view.phase = PilotSessionPhase::Ended;
        self.view.steps.clear();
        self.view.check.clear();
        self.view.consent.clear();
        self.view.press_id.clear();
        self.publish();
        post(&self.host, HOST_SESSION_HIDE, &self.run_id);
        self.clear_outline();
        self.pilot
            .run_cleanup(&format!("rm -f {}", dump_path(&self.run_id)), CLEANUP_LIMIT)
            .await;
        self.gate.stop();
        self.read = None;
        self.steps.clear();
        self.check = None;
        self.task.clear();
        // Whatever the cause, no audio is accepted once the run has ended.
        self.capture.store(false, Ordering::Release);
        let _ = self.events.send(SessionEvent::Ended(end.clone()));
        end
    }

    async fn drive(&mut self) -> SessionEnd {
        if let Err(end) = self.bind().await {
            return end;
        }
        if let Err(end) = self.consent_step().await {
            return end;
        }
        if let Err(end) = self.start_capture().await {
            return end;
        }
        if let Err(end) = self.listen_step().await {
            return end;
        }
        let mut plan_now = true;
        loop {
            if plan_now {
                if let Err(end) = self.plan_steps().await {
                    return end;
                }
            }
            plan_now = true;
            match self.review().await {
                Ok(true) => {}
                Ok(false) => continue,
                Err(end) => return end,
            }
            // Run was pressed. The first tap is checked again on a fresh read
            // before anything is sent. A tap found again after Check needs a
            // fresh Run press, so it returns to Review rather than starting.
            match self.recheck_at_run().await {
                Ok(Recheck::Run) => {}
                Ok(Recheck::Review) => {
                    plan_now = false;
                    continue;
                }
                Ok(Recheck::Plan) => continue,
                Err(end) => return end,
            }
            let outcome = self.run_task().await;
            self.run_started = None;
            if self.foreign {
                // run() reports the app change. Nothing else is shown.
                return SessionEnd::Stopped;
            }
            // A task that ended by refusal or timeout leaves the gate in review.
            let now = self.now_ms();
            self.gate.complete_task(now);
            let message = match outcome {
                TaskEnd::Ended => {
                    return self
                        .pending_end
                        .take()
                        .unwrap_or_else(|| self.session_over());
                }
                TaskEnd::Corrected(text) => {
                    // The spoken correction replaces the task. It is planned again,
                    // and only a fresh Run press starts it.
                    self.task = text;
                    self.interrupt = self.call.token.child_token();
                    continue;
                }
                TaskEnd::Finished(message) => {
                    self.verified_end = true;
                    message
                }
                TaskEnd::Stopped(message) => message,
            };
            self.show(PilotSessionPhase::Finished, &message);
            match self.follow_up(&message).await {
                Ok(FollowUp::Again) => {
                    self.steps = vec![ReviewStep::Scroll {
                        direction: ScrollDirection::Down,
                    }];
                    self.performed = 0;
                    let now = self.now_ms();
                    self.gate.replace_plan(planned_steps(&self.steps), now);
                    plan_now = false;
                }
                Ok(FollowUp::Replan) => {}
                Err(end) => return end,
            }
        }
    }

    /// Wait for Use this app, then bind the foreground app. Nothing is read
    /// before the press.
    async fn bind(&mut self) -> Result<(), SessionEnd> {
        self.show(
            PilotSessionPhase::WaitingForApp,
            "Open another app, then tap Use this app here.",
        );
        loop {
            match self.next_command().await {
                Some(SessionCommand::Use) => {}
                Some(SessionCommand::PillFailed) => return Err(self.failed(PILL_FAILED)),
                Some(SessionCommand::Stop) | None => return Err(self.stopped()),
                Some(_) => continue,
            }
            match read_fingerprint(&self.pilot, &self.call).await {
                Some(fingerprint) if !excluded_package(&fingerprint.package) => {
                    let now = self.now_ms();
                    self.gate =
                        LiveSession::new(GATE_RUN, &fingerprint.package, self.route.clone(), now);
                    self.view.app = fingerprint.package.clone();
                    self.binding = fingerprint;
                    self.watch_on = true;
                    return Ok(());
                }
                // A refusal keeps Use this app on the pill, so the person can try again.
                Some(_) => self.show(
                    PilotSessionPhase::WaitingForApp,
                    "Mesa, Shizuku or a system screen is in front. Open another app, then tap \
                     Use this app here.",
                ),
                None => self.show(
                    PilotSessionPhase::WaitingForApp,
                    "Could not read the app in front. Open it, then tap Use this app here.",
                ),
            }
        }
    }

    /// For a route that leaves the phone, ask once and send nothing until Share.
    async fn consent_step(&mut self) -> Result<(), SessionEnd> {
        if !self.route.leaves_device() {
            return Ok(());
        }
        self.view.consent = consent_question(&self.view.app, &self.disclosure);
        self.show(
            PilotSessionPhase::WaitingForConsent,
            "Confirm before anything is shared.",
        );
        loop {
            match self.next_command().await {
                Some(SessionCommand::Share) => break,
                Some(SessionCommand::Decline) => return Err(SessionEnd::Declined),
                Some(SessionCommand::PillFailed) => return Err(self.failed(PILL_FAILED)),
                Some(SessionCommand::Stop) | None => return Err(self.stopped()),
                Some(_) => {}
            }
        }
        self.view.consent.clear();
        let now = self.now_ms();
        self.gate.grant_consent(now);
        Ok(())
    }

    /// Read the screen once and ask the planner for a reviewed plan, until one
    /// exists. Speech can cancel a request: a correction becomes the task and is
    /// planned again, and Resume plans again. Nothing is sent before Run.
    async fn plan_steps(&mut self) -> Result<(), SessionEnd> {
        loop {
            let Planned::Ready(review, read) = self.plan_once().await? else {
                continue;
            };
            if self.first_tap_settled(&review, read).await? {
                self.steps = review.steps;
                self.check = review.check;
                let now = self.now_ms();
                self.gate.replace_plan(planned_steps(&self.steps), now);
                return Ok(());
            }
        }
    }

    /// Hold a plan whose first reviewed tap is not one exact, enabled, permitted
    /// control on the screen the planner saw. Run is never offered for it.
    /// Check again reads once more and checks the same tap. Plan again returns
    /// `false` so the caller asks for a new plan. Nothing is sent either way.
    /// Whether the pill's last reported rectangle overlaps `rect`. An unmeasured
    /// pill covers nothing, so it never blocks a tap it has not been seen over.
    fn pill_covers(&self, rect: Rect) -> bool {
        let Some(pill) = self.pill.lock().ok().and_then(|slot| *slot) else {
            return false;
        };
        rects_overlap(pill, rect)
    }

    /// Whether the pill covers control `control` of `read`.
    fn covered_by_pill(&self, read: &SessionRead, control: u32) -> bool {
        read.rects
            .get(control as usize)
            .is_some_and(|rect| self.pill_covers(*rect))
    }

    async fn first_tap_settled(
        &mut self,
        review: &PilotReview,
        mut read: SessionRead,
    ) -> Result<bool, SessionEnd> {
        let Some(ReviewStep::Tap { label }) = review.steps.first() else {
            return Ok(true);
        };
        loop {
            let message = match first_tap_target(&read.screen, label) {
                FirstTap::Target { control } if !self.covered_by_pill(&read, control) => {
                    return Ok(true);
                }
                FirstTap::Target { .. } => covered_text(label),
                problem => blocked_message(label, problem),
            };
            match self.blocked(&message).await? {
                Blocked::Check => {
                    let Some(fresh) = self.read_screen_plain().await else {
                        return Err(
                            self.failed_or_stopped("Could not read this screen. Nothing was sent.")
                        );
                    };
                    read = fresh;
                }
                Blocked::Replan => return Ok(false),
            }
        }
    }

    /// Show why the first tap is held and wait for Check again, Plan again or
    /// Stop. Run presses and taps are ignored here. A spoken correction replaces
    /// the task and asks for a new plan.
    async fn blocked(&mut self, message: &str) -> Result<Blocked, SessionEnd> {
        self.show(PilotSessionPhase::Blocked, message);
        loop {
            match self.next_command().await {
                Some(SessionCommand::Check) => return Ok(Blocked::Check),
                Some(SessionCommand::Replan) => return Ok(Blocked::Replan),
                Some(SessionCommand::Heard) => {
                    if let Some(text) = self.take_spoken().filter(|text| accept_task(text)) {
                        self.task = text.trim().to_owned();
                        return Ok(Blocked::Replan);
                    }
                }
                // Speech closes the held controls. A usable correction goes through
                // the usual review as a new plan. Noise or no words keep input
                // suspended until Resume, and Resume shows the held controls again.
                Some(SessionCommand::SpeechOnset) => match self.interruption().await {
                    Interruption::Correction(text) => {
                        self.task = text;
                        return Ok(Blocked::Replan);
                    }
                    Interruption::Resume => self.show(PilotSessionPhase::Blocked, message),
                    Interruption::Paused => {
                        self.release_capture();
                        return Err(self.failed(PAUSED_BEFORE_TASK));
                    }
                    Interruption::Stopped => return Err(self.stopped()),
                },
                Some(SessionCommand::PillFailed) => return Err(self.failed(PILL_FAILED)),
                Some(SessionCommand::Stop) | None => return Err(self.stopped()),
                Some(_) => {}
            }
        }
    }

    /// One planning request. The screen is read once, and the planner is asked
    /// for a reviewed plan that is checked before it is shown.
    async fn plan_once(&mut self) -> Result<Planned, SessionEnd> {
        self.plan_no = self.plan_no.wrapping_add(1);
        self.interrupt = self.call.token.child_token();
        self.show(
            PilotSessionPhase::Planning,
            "Reading the screen once to plan the steps.",
        );
        let Some(read) = self.read_screen_plain().await else {
            return Err(self.failed_or_stopped("Could not read this screen. Nothing was sent."));
        };
        let turn = match plan_turn(&self.task, &read) {
            Ok(turn) => turn,
            Err(_) => {
                return Err(self.failed("The screen is too large to plan from. Nothing was sent."));
            }
        };
        self.show(
            PilotSessionPhase::Planning,
            "Waiting for the model to plan the steps.",
        );
        // Guarded like every other wait: Stop, Pause and the session limits
        // reach the worker while the planner works, with or without the actor.
        let until = self.deadline();
        let work = self.planner_work(turn, self.interrupt.clone());
        // The wait line counts its seconds. The clock is dropped on every path
        // out of this wait, so a late tick never overwrites the next view.
        let clock = WaitClock::start(&self.view, PLANNER_WAIT_LINE, Arc::clone(&self.host));
        let outcome = guarded(
            work,
            &mut self.commands,
            &self.call.token,
            &self.interrupt,
            until,
        )
        .await;
        drop(clock);
        let reply = match outcome {
            Guard::Done(Ok(reply)) => reply,
            Guard::Done(Err(message)) => return Err(self.failed_or_stopped(&message)),
            Guard::Paused => return Err(self.failed(PLANNING_INTERRUPTED)),
            Guard::Interrupted => return self.planning_interrupted().await,
            Guard::Stopped | Guard::TimedOut(_) => return Err(self.stopped()),
        };
        let review: PilotReview = match parse_pilot_review(&reply) {
            Ok(review) => review,
            Err(_) => {
                return Err(self.failed(
                    "The planner's plan was not in the reviewed format. Nothing was tapped.",
                ));
            }
        };
        Ok(Planned::Ready(review, read))
    }

    /// The check made when Run is pressed, on a fresh read of the first tap.
    async fn recheck_at_run(&mut self) -> Result<Recheck, SessionEnd> {
        let Some(ReviewStep::Tap { label }) = self.steps.first().cloned() else {
            return Ok(Recheck::Run);
        };
        let Some(fresh) = self.read_screen_plain().await else {
            return Err(self.failed_or_stopped("Could not read this screen. Nothing was sent."));
        };
        if let FirstTap::Target { control } = first_tap_target(&fresh.screen, &label) {
            if !self.covered_by_pill(&fresh, control) {
                return Ok(Recheck::Run);
            }
        }
        let review = PilotReview {
            steps: self.steps.clone(),
            check: self.check.clone(),
        };
        if self.first_tap_settled(&review, fresh).await? {
            Ok(Recheck::Review)
        } else {
            Ok(Recheck::Plan)
        }
    }

    /// Speech cancelled a planning request. A correction replaces the task and
    /// plans again. Resume plans again. Pause and Stop end planning.
    async fn planning_interrupted(&mut self) -> Result<Planned, SessionEnd> {
        match self.interruption().await {
            Interruption::Correction(text) => {
                self.task = text;
                Ok(Planned::Again)
            }
            Interruption::Resume => Ok(Planned::Again),
            Interruption::Paused => Err(self.failed(PLANNING_INTERRUPTED)),
            Interruption::Stopped => Err(self.stopped()),
        }
    }

    /// Show the reviewed plan. Only Run starts it; Plan again asks for a new one.
    /// Speech never runs it: a correction plans the new task, and a Resume shows
    /// the plan again for a fresh Run press.
    async fn review(&mut self) -> Result<bool, SessionEnd> {
        self.show(PilotSessionPhase::Review, REVIEW_MESSAGE);
        loop {
            match self.next_command().await {
                Some(SessionCommand::Run) => return Ok(true),
                Some(SessionCommand::Replan) => return Ok(false),
                // A spoken correction replaces the task. It still needs a new plan and Run.
                Some(SessionCommand::Heard) => {
                    if let Some(text) = self.take_spoken().filter(|text| accept_task(text)) {
                        self.task = text.trim().to_owned();
                        return Ok(false);
                    }
                }
                Some(SessionCommand::SpeechOnset) => match self.interruption().await {
                    Interruption::Correction(text) => {
                        self.task = text;
                        return Ok(false);
                    }
                    Interruption::Resume => {
                        self.show(PilotSessionPhase::Review, REVIEW_MESSAGE);
                    }
                    Interruption::Paused => {
                        self.release_capture();
                        return Err(self.failed(PAUSED_BEFORE_TASK));
                    }
                    Interruption::Stopped => return Err(self.stopped()),
                },
                Some(SessionCommand::PillFailed) => return Err(self.failed(PILL_FAILED)),
                Some(SessionCommand::Stop) | None => return Err(self.stopped()),
                Some(_) => {}
            }
        }
    }

    /// Hands-free: open the microphone once the app is bound and any consent is
    /// given. The permission and service were prepared while Mesa was visible.
    /// This waits for that answer, rechecks the bound app, asks the phone to
    /// start the recorder and waits for its confirmation. Only then is audio
    /// accepted, and only then does Listening show. A typed task never gets here.
    async fn start_capture(&mut self) -> Result<(), SessionEnd> {
        if !self.hands_free {
            return Ok(());
        }
        self.show(
            PilotSessionPhase::Preparing,
            "Starting the microphone. Allow it if Android asks.",
        );
        while !self.mic_ready {
            match self.next_command().await {
                Some(SessionCommand::PillFailed) => return Err(self.failed(PILL_FAILED)),
                Some(SessionCommand::Stop) | None => return Err(self.stopped()),
                Some(_) => {}
            }
        }
        if let Err(unread) = self.confirm_binding().await {
            if unread == Unread::Foreign {
                self.leave();
            }
            return Err(self.failed(unread_text(unread)));
        }
        self.mic_started = false;
        self.mic_expect = true;
        post(&self.host, HOST_SESSION_MIC_START, &self.run_id);
        let deadline = Instant::now() + MIC_START_WAIT;
        while !self.mic_started {
            let left = deadline.saturating_duration_since(Instant::now());
            match tokio::time::timeout(left, self.next_command()).await {
                Err(_) => {
                    self.mic_expect = false;
                    return Err(self.failed(MIC_NOT_STARTED));
                }
                Ok(Some(SessionCommand::PillFailed)) => return Err(self.failed(PILL_FAILED)),
                Ok(Some(SessionCommand::Stop)) | Ok(None) => return Err(self.stopped()),
                Ok(Some(_)) => {}
            }
        }
        self.mic_expect = false;
        Ok(())
    }

    /// Release the microphone. The recorder stops and nothing is heard until the
    /// next start. The permission and service stay prepared.
    fn release_capture(&mut self) {
        if !self.hands_free {
            return;
        }
        self.mic_expect = false;
        self.mic_started = false;
        self.capture.store(false, Ordering::Release);
        post(&self.host, HOST_SESSION_MIC_RELEASE, &self.run_id);
    }

    /// Hands-free start: with no typed task, listen for the spoken one after
    /// the app is bound and consent (if any) is given. Typed tasks skip this.
    async fn listen_step(&mut self) -> Result<(), SessionEnd> {
        if !self.task.is_empty() {
            return Ok(());
        }
        self.show(PilotSessionPhase::Listening, LISTEN_MESSAGE);
        loop {
            match self.next_command().await {
                Some(SessionCommand::Heard) => {
                    if let Some(text) = self.take_spoken().filter(|text| accept_task(text)) {
                        self.task = text.trim().to_owned();
                        return Ok(());
                    }
                    self.show(
                        PilotSessionPhase::Listening,
                        "That did not give a task. Say the task again, or say stop.",
                    );
                }
                Some(SessionCommand::SpeechOnset) => match self.interruption().await {
                    Interruption::Correction(text) => {
                        self.task = text;
                        return Ok(());
                    }
                    Interruption::Resume => {
                        self.show(PilotSessionPhase::Listening, LISTEN_MESSAGE);
                    }
                    Interruption::Paused => {
                        self.release_capture();
                        return Err(self.failed(PAUSED_BEFORE_TASK));
                    }
                    Interruption::Stopped => return Err(self.stopped()),
                },
                // Try again: the actor has restarted the quiet clock; show the
                // listen again so the pill says what to do next.
                Some(SessionCommand::Retry) => {
                    self.show(PilotSessionPhase::Listening, LISTEN_MESSAGE);
                }
                Some(SessionCommand::PillFailed) => return Err(self.failed(PILL_FAILED)),
                Some(SessionCommand::Stop) | None => return Err(self.stopped()),
                Some(_) => {}
            }
        }
    }

    /// Take the latest transcript the actor stored, if any. Each `Heard` takes
    /// the newest text, so a transcript never outlives its marker.
    fn take_spoken(&self) -> Option<String> {
        self.spoken.lock().ok().and_then(|mut slot| slot.take())
    }

    /// After a task: offer Scroll down and check again (when there is a check)
    /// or a new plan. Both need a fresh review and a Run press.
    async fn follow_up(&mut self, message: &str) -> Result<FollowUp, SessionEnd> {
        loop {
            match self.next_command().await {
                Some(SessionCommand::Again) if self.check.is_some() => {
                    return Ok(FollowUp::Again);
                }
                Some(SessionCommand::Replan) => return Ok(FollowUp::Replan),
                Some(SessionCommand::Heard) => {
                    let Some(text) = self.take_spoken() else {
                        continue;
                    };
                    if is_scroll_again(&text) {
                        if self.check.is_some() {
                            return Ok(FollowUp::Again);
                        }
                        self.show(PilotSessionPhase::Finished, NO_CHECK_MESSAGE);
                        continue;
                    }
                    if accept_task(&text) {
                        // A spoken task is a new plan with its own Run press.
                        self.task = text.trim().to_owned();
                        return Ok(FollowUp::Replan);
                    }
                }
                Some(SessionCommand::SpeechOnset) => match self.interruption().await {
                    Interruption::Correction(text) => {
                        if is_scroll_again(&text) {
                            if self.check.is_some() {
                                return Ok(FollowUp::Again);
                            }
                            self.show(PilotSessionPhase::Finished, NO_CHECK_MESSAGE);
                            continue;
                        }
                        self.task = text;
                        return Ok(FollowUp::Replan);
                    }
                    Interruption::Resume => {
                        self.show(PilotSessionPhase::Finished, message);
                    }
                    Interruption::Paused => {
                        self.release_capture();
                        return Err(self.failed(PAUSED_BEFORE_TASK));
                    }
                    Interruption::Stopped => return Err(self.stopped()),
                },
                Some(SessionCommand::PillFailed) => return Err(self.failed(PILL_FAILED)),
                Some(SessionCommand::Stop) | None => return Err(self.stopped()),
                Some(_) => {}
            }
        }
    }

    /// Run the reviewed steps once. The task ends on its last check, a refusal,
    /// a limit or a stop.
    async fn run_task(&mut self) -> TaskEnd {
        self.performed = 0;
        self.verified_end = false;
        self.run_started = Some(Instant::now());
        let Some(read) = self.read_screen_plain().await else {
            return TaskEnd::Stopped("Could not read this screen. Nothing was sent.".to_owned());
        };
        let now = self.now_ms();
        if let Err(refusal) = self.gate.start_run(id_of(&read), &read.screen, now) {
            return TaskEnd::Stopped(refusal_text(refusal));
        }
        self.read = Some(read);
        self.interrupt = self.call.token.child_token();
        self.show(
            PilotSessionPhase::Running,
            "Working through the reviewed steps.",
        );
        loop {
            match self.step().await {
                Flow::Continue => {}
                Flow::Task(end) => return end,
            }
        }
    }

    /// One reviewed step. The step is resolved in Rust from a fresh read of the
    /// bound app: no planner is asked for it, so a reviewed plan costs one planning
    /// request in total. The gate judges the decision, then one input is sent.
    async fn step(&mut self) -> Flow {
        if self.performed >= self.steps.len() {
            return Flow::Task(self.finish().await);
        }
        let step = self.steps[self.performed].clone();
        // The fresh read decides this step. Control ids never outlive their read.
        self.show(PilotSessionPhase::Verifying, VERIFYING_MESSAGE);
        let until = self.deadline();
        let id = self.next_read_id();
        let fresh = match guarded(
            read_screen(&self.pilot, &self.call, &self.run_id, &self.binding, id),
            &mut self.commands,
            &self.call.token,
            &self.interrupt,
            until,
        )
        .await
        {
            Guard::Done(result) => match self.settle(result) {
                Some(read) => read,
                None => {
                    return Flow::Task(TaskEnd::Stopped(
                        "Could not read this screen. Nothing was sent.".to_owned(),
                    ));
                }
            },
            Guard::Paused => return self.paused_flow().await,
            Guard::Interrupted => return self.run_interruption().await,
            Guard::Stopped => return Flow::Task(TaskEnd::Ended),
            Guard::TimedOut(limit) => return Flow::Task(self.timed_out(limit)),
        };
        // A tap is the one exact, enabled, permitted control with the reviewed label
        // on this read. Anything else holds the step before any input is sent.
        let decision = match &step {
            ReviewStep::Tap { label } => match first_tap_target(&fresh.screen, label) {
                FirstTap::Target { control } if !self.covered_by_pill(&fresh, control) => {
                    PilotDecision::Tap { id: control }
                }
                FirstTap::Target { .. } => {
                    let message = covered_text(label);
                    self.read = Some(fresh);
                    return self.held_step(&message).await;
                }
                problem => {
                    let message = blocked_message(label, problem);
                    self.read = Some(fresh);
                    return self.held_step(&message).await;
                }
            },
            ReviewStep::Scroll { direction } => PilotDecision::Scroll {
                direction: *direction,
            },
        };
        let now = self.now_ms();
        let verdict = self
            .gate
            .decide(id_of(&fresh), &decision, &fresh.screen, now);
        self.read = Some(fresh);
        match verdict {
            Verdict::Input(input) => self.act(input).await,
            Verdict::NeedsApproval => self.approval().await,
            Verdict::Refused(refusal) => Flow::Task(TaskEnd::Stopped(refusal_text(refusal))),
        }
    }

    /// A reviewed step is held: its target is missing, ambiguous, covered or
    /// unreadable on the fresh read. Nothing is sent. Check again returns to the
    /// step, which reads the screen once more and decides it from that read. Stop
    /// ends the task. Other presses and speech wait, as they do in Blocked.
    async fn held_step(&mut self, message: &str) -> Flow {
        self.show(PilotSessionPhase::Blocked, message);
        loop {
            match self.next_command().await {
                Some(SessionCommand::Check) => return Flow::Continue,
                // Speech is handled as it is during any wait: a correction ends this
                // task for a new plan, and Resume reads the screen again.
                Some(SessionCommand::SpeechOnset) => return self.run_interruption().await,
                Some(SessionCommand::PillFailed) => {
                    return Flow::Task(TaskEnd::Stopped(PILL_FAILED.to_owned()));
                }
                Some(SessionCommand::Stop) | None => return Flow::Task(TaskEnd::Ended),
                Some(_) => {}
            }
        }
    }

    /// Outline a tap, read again, then send exactly one input and read after it.
    async fn act(&mut self, input: Input) -> Flow {
        let Some(read) = self.read.clone() else {
            return Flow::Task(TaskEnd::Stopped(
                "Lost the screen. Nothing was sent.".to_owned(),
            ));
        };
        let command = match &input.action {
            Action::Tap { control, .. } => {
                let Some(rect) = rect_of(&read, *control) else {
                    return self
                        .abort_before_send(&input, "The control is gone. Nothing was sent.");
                };
                if self.pill_covers(rect) {
                    return self.abort_before_send(&input, PILL_COVERS_TAP);
                }
                // Each outline has its own request number. The pill must echo
                // the number and the rectangle, so an older confirmation never counts.
                self.draw_seq = self.draw_seq.wrapping_add(1);
                let request = self.draw_seq;
                let signature = draw_signature(rect, request);
                // A confirmation left from an earlier outline never counts.
                while self.draws.try_recv().is_ok() {}
                post(
                    &self.host,
                    HOST_SESSION_OUTLINE,
                    &outline_payload(&self.run_id, rect, request),
                );
                let until = self.deadline();
                // The outline must be drawn before it is held, and the hold is
                // the time it stays visible before the tap.
                let drawn = guarded(
                    await_draw(&mut self.draws, &signature),
                    &mut self.commands,
                    &self.call.token,
                    &self.interrupt,
                    until,
                )
                .await;
                match drawn {
                    Guard::Done(true) => {
                        let held = guarded(
                            sleep(OUTLINE_HOLD),
                            &mut self.commands,
                            &self.call.token,
                            &self.interrupt,
                            until,
                        )
                        .await;
                        match held {
                            Guard::Done(()) => {}
                            Guard::Paused => {
                                // Paused during the hold: nothing is sent, and
                                // Resume takes a fresh read before the step goes on.
                                self.clear_outline();
                                self.withdraw(&input);
                                return self.paused_flow().await;
                            }
                            Guard::Interrupted => {
                                // Speech during the hold: the tap was never sent.
                                self.clear_outline();
                                self.withdraw(&input);
                                return self.run_interruption().await;
                            }
                            Guard::Stopped | Guard::TimedOut(_) => {
                                self.clear_outline();
                                return self.abort_before_send(&input, "Stopped before the tap.");
                            }
                        }
                    }
                    Guard::Done(false) => {
                        self.clear_outline();
                        return self.abort_before_send(
                            &input,
                            "The outline was not drawn. Nothing was sent.",
                        );
                    }
                    Guard::Paused => {
                        self.clear_outline();
                        self.withdraw(&input);
                        return self.paused_flow().await;
                    }
                    Guard::Interrupted => {
                        self.clear_outline();
                        self.withdraw(&input);
                        return self.run_interruption().await;
                    }
                    Guard::Stopped | Guard::TimedOut(_) => {
                        self.clear_outline();
                        return self.abort_before_send(&input, "Stopped before the tap.");
                    }
                }
                // The same target must still be there, unique and in place.
                let id = self.next_read_id();
                let recheck =
                    read_screen(&self.pilot, &self.call, &self.run_id, &self.binding, id).await;
                self.clear_outline();
                let Some(recheck) = self.settle(recheck) else {
                    return self.abort_before_send(
                        &input,
                        "Could not read the screen before the tap. Nothing was sent.",
                    );
                };
                if !same_display(&read, &recheck) {
                    return self.abort_before_send(
                        &input,
                        "The app or screen size changed before the tap. Nothing was sent.",
                    );
                }
                if remap_tap(&read, *control, &recheck).is_err() {
                    return self.abort_before_send(
                        &input,
                        "The target moved or changed before the tap. Nothing was sent.",
                    );
                }
                let (x, y) = centre_of(rect);
                tap_command(x, y, None)
            }
            Action::Scroll { direction } => match scroll_command(&read, *direction) {
                Some(command) => command,
                None => {
                    return self
                        .abort_before_send(&input, "Could not size the screen. Nothing was sent.");
                }
            },
        };

        // The last check before dispatch, for taps and scrolls alike. A foreign app
        // ends the session; nothing has been sent, so nothing is recorded as sent.
        if let Err(unread) = self.confirm_binding().await {
            if unread == Unread::Foreign {
                self.leave();
            }
            return self.abort_before_send(&input, unread_text(unread));
        }

        // A sent input always gets its result: Pause does not cancel it. Only Stop,
        // through the call's token, can end the command early.
        let outcome = match self
            .pilot
            .run_with_timeout(&self.call, &command, INPUT_LIMIT)
            .await
        {
            Ok(output) if input_failed(&output) => InputOutcome::NotPerformed,
            Ok(_) => InputOutcome::Performed,
            Err(err) if is_not_sent(&err) => InputOutcome::NotPerformed,
            Err(_) => InputOutcome::Uncertain,
        };
        let id = self.next_read_id();
        let after = read_screen(&self.pilot, &self.call, &self.run_id, &self.binding, id).await;
        let after = self.settle(after).unwrap_or_else(SessionRead::unreadable);
        self.last_activity = Instant::now();
        let now = self.now_ms();
        let recorded = self
            .gate
            .record(GATE_RUN, input.request, outcome, &after.screen, now);
        debug_assert!(recorded.is_ok(), "the pending input is recorded once");
        self.read = Some(after);
        match outcome {
            InputOutcome::Performed => {
                self.performed += 1;
                if self.gate.stage() == &Stage::Running {
                    Flow::Continue
                } else {
                    let message = self
                        .gate
                        .notice()
                        .map_or_else(|| "The task stopped.".to_owned(), refusal_text);
                    Flow::Task(TaskEnd::Stopped(message))
                }
            }
            InputOutcome::NotPerformed => Flow::Task(TaskEnd::Stopped(
                "The input did not reach the screen. Nothing is retried.".to_owned(),
            )),
            InputOutcome::Uncertain => Flow::Task(TaskEnd::Stopped(
                "The last input may or may not have happened. Nothing is retried.".to_owned(),
            )),
        }
    }

    /// The planner proposed a step outside the reviewed plan. The person
    /// approves that one step, and then the planner answers again from a fresh read.
    async fn approval(&mut self) -> Flow {
        let Some(step) = self.gate.awaiting_approval().cloned() else {
            return Flow::Task(TaskEnd::Stopped("Nothing to approve.".to_owned()));
        };
        let message = format!(
            "Approve {}? It is not in the reviewed plan.",
            describe_planned(&step)
        );
        self.show(PilotSessionPhase::NeedsApproval, &message);
        loop {
            match self.next_command().await {
                Some(SessionCommand::Approve) => {
                    let now = self.now_ms();
                    if let Err(refusal) = self.gate.approve(step.clone(), now) {
                        return Flow::Task(TaskEnd::Stopped(refusal_text(refusal)));
                    }
                    self.steps.insert(self.performed, planned_to_review(&step));
                    let Some(fresh) = self.read_screen_plain().await else {
                        return Flow::Task(TaskEnd::Stopped(
                            "Could not read this screen. Nothing was sent.".to_owned(),
                        ));
                    };
                    self.read = Some(fresh);
                    self.show(
                        PilotSessionPhase::Running,
                        "Approved. Asking for the next step.",
                    );
                    return Flow::Continue;
                }
                Some(SessionCommand::SpeechOnset) => match self.interruption().await {
                    Interruption::Correction(text) => {
                        return Flow::Task(TaskEnd::Corrected(text));
                    }
                    Interruption::Resume => {
                        self.show(PilotSessionPhase::NeedsApproval, &message);
                    }
                    Interruption::Paused => {
                        self.release_capture();
                        return Flow::Task(TaskEnd::Stopped(PAUSED_BEFORE_TASK.to_owned()));
                    }
                    Interruption::Stopped => return Flow::Task(TaskEnd::Ended),
                },
                Some(SessionCommand::Stop | SessionCommand::PillFailed) | None => {
                    return Flow::Task(TaskEnd::Ended);
                }
                Some(_) => {}
            }
        }
    }

    /// Speech during a running task. A correction ends this task, so the new
    /// task is planned and needs its own Run. Resume takes a fresh read and
    /// continues the reviewed steps. Speech itself sends nothing.
    async fn run_interruption(&mut self) -> Flow {
        match self.interruption().await {
            Interruption::Correction(text) => Flow::Task(TaskEnd::Corrected(text)),
            Interruption::Resume => match self.resume_run().await {
                Flow::Continue => {
                    self.show(PilotSessionPhase::Running, "Resumed.");
                    Flow::Continue
                }
                other => other,
            },
            Interruption::Paused => self.paused_flow().await,
            Interruption::Stopped => Flow::Task(TaskEnd::Ended),
        }
    }

    /// Resume after a pause or a suspension: a fresh read of the same app and
    /// display, checked by the gate. Sends nothing.
    async fn resume_run(&mut self) -> Flow {
        let Some(fresh) = self.read_screen_plain().await else {
            return Flow::Task(TaskEnd::Stopped(
                "Could not read this screen. Nothing was sent.".to_owned(),
            ));
        };
        let now = self.now_ms();
        if let Err(refusal) = self.gate.resume(id_of(&fresh), &fresh.screen, now) {
            return Flow::Task(TaskEnd::Stopped(refusal_text(refusal)));
        }
        self.read = Some(fresh);
        self.interrupt = self.call.token.child_token();
        Flow::Continue
    }

    /// Speech began during a wait. Input is blocked, stale planning was cancelled
    /// by the caller, and the current bounded utterance is heard. Only a
    /// correction, Pause, Stop or an unusable result comes back from here.
    async fn listen_once(&mut self) -> Listen {
        self.interrupt.cancel();
        self.gate.pause();
        self.show(PilotSessionPhase::Listening, LISTENING_CORRECTION);
        loop {
            match self.next_command().await {
                Some(SessionCommand::SpeechEnd) => {
                    self.show(PilotSessionPhase::Transcribing, TRANSCRIBING);
                }
                Some(SessionCommand::Heard) => {
                    return match self.take_spoken().filter(|text| accept_task(text)) {
                        Some(text) => Listen::Correction(text.trim().to_owned()),
                        None => Listen::Unheard,
                    };
                }
                Some(SessionCommand::Unheard) => return Listen::Unheard,
                Some(SessionCommand::Pause) => return Listen::Paused,
                Some(SessionCommand::Stop | SessionCommand::PillFailed) | None => {
                    return Listen::Stopped;
                }
                Some(_) => {}
            }
        }
    }

    /// Input stays suspended after speech that gave no usable words. Resume
    /// takes a fresh read; Try again, or speech again, listens for a correction.
    /// Nothing moves by itself.
    async fn suspended(&mut self) -> Hold {
        self.suspended_view = true;
        self.show(PilotSessionPhase::Paused, SUSPENDED_MESSAGE);
        let hold = loop {
            match self.next_command().await {
                Some(SessionCommand::Resume) => break Hold::Resume,
                Some(SessionCommand::Retry | SessionCommand::SpeechOnset) => break Hold::Retry,
                Some(SessionCommand::Stop | SessionCommand::PillFailed) | None => {
                    break Hold::Stopped;
                }
                Some(_) => {}
            }
        };
        self.suspended_view = false;
        hold
    }

    /// Speech during a wait: hear a correction, or keep input suspended until
    /// the person presses Resume or a correction is heard.
    async fn interruption(&mut self) -> Interruption {
        loop {
            match self.listen_once().await {
                Listen::Correction(text) => return Interruption::Correction(text),
                Listen::Paused => return Interruption::Paused,
                Listen::Stopped => return Interruption::Stopped,
                Listen::Unheard => match self.suspended().await {
                    Hold::Resume => return Interruption::Resume,
                    Hold::Retry => {}
                    Hold::Stopped => return Interruption::Stopped,
                },
            }
        }
    }

    /// Paused by the person: nothing is sent until Resume, which needs a fresh
    /// read of the same app and display.
    async fn paused_flow(&mut self) -> Flow {
        self.gate.pause();
        self.release_capture();
        self.show(
            PilotSessionPhase::Paused,
            "Paused. Nothing is sent until you press Resume.",
        );
        loop {
            match self.next_command().await {
                Some(SessionCommand::Resume) => {
                    match self.resume_run().await {
                        Flow::Continue => {}
                        other => return other,
                    }
                    if let Err(end) = self.start_capture().await {
                        self.pending_end = Some(end);
                        return Flow::Task(TaskEnd::Ended);
                    }
                    self.show(PilotSessionPhase::Running, "Resumed.");
                    return Flow::Continue;
                }
                Some(SessionCommand::Stop | SessionCommand::PillFailed) | None => {
                    return Flow::Task(TaskEnd::Ended);
                }
                Some(_) => {}
            }
        }
    }

    /// Check the check text on a fresh read and complete the task. A check-only
    /// plan finishes the same way.
    async fn finish(&mut self) -> TaskEnd {
        let Some(read) = self.read_screen_plain().await else {
            return TaskEnd::Stopped("Could not read this screen.".to_owned());
        };
        let message = match self.check.clone() {
            None => "Done. The reviewed steps finished.".to_owned(),
            Some(text) => match check_visible(&read, &text) {
                VisibleCheck::Visible => format!("“{text}” is visible on this screen."),
                VisibleCheck::NotVisible => format!("“{text}” is not visible here."),
                VisibleCheck::Unreadable => "Could not read this screen.".to_owned(),
            },
        };
        let now = self.now_ms();
        if let Err(refusal) = self.gate.finish_task(id_of(&read), &read.screen, now) {
            return TaskEnd::Stopped(refusal_text(refusal));
        }
        self.read = Some(read);
        TaskEnd::Finished(message)
    }

    /// Record a refusal for the input the gate just cleared, so nothing stays
    /// pending, and stop the task. Nothing is sent.
    fn abort_before_send(&mut self, input: &Input, message: &str) -> Flow {
        self.record_not_sent(input);
        Flow::Task(TaskEnd::Stopped(message.to_owned()))
    }

    /// Drop a decided input that a pause or speech stopped before it was sent. The
    /// task continues, so Resume can decide the step again.
    fn withdraw(&mut self, input: &Input) {
        let _ = self.gate.withdraw(GATE_RUN, input.request);
    }

    /// Record that `input` was not sent, so the gate's count stays exact.
    fn record_not_sent(&mut self, input: &Input) {
        let now = self.now_ms();
        let after = self.read.clone().unwrap_or_else(SessionRead::unreadable);
        let _ = self.gate.record(
            GATE_RUN,
            input.request,
            InputOutcome::NotPerformed,
            &after.screen,
            now,
        );
    }

    fn timed_out(&self, limit: Limit) -> TaskEnd {
        match limit {
            Limit::Run => TaskEnd::Stopped(
                "This task passed 2 minutes and stopped. Nothing else was sent.".to_owned(),
            ),
            Limit::Session | Limit::Idle => TaskEnd::Ended,
        }
    }

    fn clear_outline(&self) {
        post(&self.host, HOST_SESSION_OUTLINE_CLEAR, &self.run_id);
    }

    /// The planner call, as an owned future: it borrows nothing from `self`.
    fn planner_work(
        &self,
        turn: PlannerTurn,
        cancel: CancellationToken,
    ) -> impl Future<Output = Result<String, String>> + Send + 'static {
        let planner = Arc::clone(&self.planner);
        async move { planner.complete(&turn, &cancel).await }
    }

    /// Read the screen now, unguarded. Used where Pause cannot apply.
    async fn read_screen_plain(&mut self) -> Option<SessionRead> {
        let id = self.next_read_id();
        let result = read_screen(&self.pilot, &self.call, &self.run_id, &self.binding, id).await;
        self.settle(result)
    }

    /// Keep a read of the bound app, or drop it. A foreign read ends the session.
    fn settle(&mut self, result: Result<SessionRead, Unread>) -> Option<SessionRead> {
        match result {
            Ok(read) => Some(read),
            Err(Unread::Foreign) => {
                self.leave();
                None
            }
            Err(Unread::Unreadable) => None,
        }
    }

    /// The app or display changed. Cancel every pending wait and call, so the
    /// session ends at once. Approval and consent are cleared by the gate's stop.
    fn leave(&mut self) {
        self.foreign = true;
        self.call.token.cancel();
        self.interrupt.cancel();
    }

    /// The lightweight foreground check (no dump) before a provider request or
    /// an input. It reads metadata only, never screen content.
    async fn confirm_binding(&mut self) -> Result<(), Unread> {
        let now = read_fingerprint(&self.pilot, &self.call)
            .await
            .ok_or(Unread::Unreadable)?;
        if same_binding(&now, &self.binding) {
            Ok(())
        } else {
            Err(Unread::Foreign)
        }
    }

    fn next_read_id(&mut self) -> u64 {
        self.read_seq = self.read_seq.wrapping_add(1);
        self.read_seq
    }

    /// Wait for the next command. `None` means the wait ended: Stop, the
    /// actor's channel, or a limit.
    ///
    /// Speech onset arrives as `SpeechOnset`, speech end as `SpeechEnd`, and a
    /// lock or a microphone failure as `Stop`. While a bound app is watched,
    /// each tick re-checks its metadata; another app or display ends the wait.
    async fn next_command(&mut self) -> Option<SessionCommand> {
        loop {
            let session = self.base + Duration::from_millis(SESSION_LIMIT_MS);
            let idle = self.last_activity + Duration::from_millis(IDLE_LIMIT_MS);
            let until = session.min(idle);
            let watching = self.watch_on;
            let received = tokio::select! {
                biased;
                () = self.call.token.cancelled() => return None,
                () = sleep_until(until) => return None,
                command = self.commands.recv() => command,
                () = sleep(WATCH_EVERY), if watching => {
                    if self.confirm_binding().await.is_err() {
                        self.leave();
                        return None;
                    }
                    continue;
                }
            };
            let command = received?;
            match command {
                SessionCommand::MicReady => {
                    self.mic_ready = true;
                    return Some(command);
                }
                SessionCommand::MicStarted => {
                    if self.mic_expect {
                        self.mic_started = true;
                        self.capture.store(true, Ordering::Release);
                    }
                    return Some(command);
                }
                SessionCommand::SpeechEnd => return Some(SessionCommand::SpeechEnd),
                SessionCommand::SpeechOnset => {
                    self.last_activity = Instant::now();
                    return Some(SessionCommand::SpeechOnset);
                }
                SessionCommand::Locked | SessionCommand::MicFailed => {
                    self.last_activity = Instant::now();
                    return Some(SessionCommand::Stop);
                }
                other => {
                    self.last_activity = Instant::now();
                    return Some(other);
                }
            }
        }
    }

    /// The earliest limit that applies to the current wait, and when it falls.
    fn deadline(&self) -> (Limit, Instant) {
        let session = self.base + Duration::from_millis(SESSION_LIMIT_MS);
        let idle = self.last_activity + Duration::from_millis(IDLE_LIMIT_MS);
        let mut best = if idle < session {
            (Limit::Idle, idle)
        } else {
            (Limit::Session, session)
        };
        if let Some(started) = self.run_started {
            let run = started + Duration::from_millis(RUN_LIMIT_MS);
            if run < best.1 {
                best = (Limit::Run, run);
            }
        }
        best
    }

    /// Which session limit has passed, or `Stopped` for a plain stop.
    fn session_over(&self) -> SessionEnd {
        let now = Instant::now();
        let session = self.base + Duration::from_millis(SESSION_LIMIT_MS);
        let idle = self.last_activity + Duration::from_millis(IDLE_LIMIT_MS);
        if now >= session || now >= idle {
            SessionEnd::TimedOut
        } else {
            SessionEnd::Stopped
        }
    }

    /// Stop: cancel every pending call and planner request, then say how it ended.
    fn stopped(&self) -> SessionEnd {
        self.call.token.cancel();
        self.interrupt.cancel();
        self.session_over()
    }

    fn failed(&self, message: &str) -> SessionEnd {
        self.call.token.cancel();
        self.interrupt.cancel();
        SessionEnd::Failed(message.to_owned())
    }

    /// A failure that a Stop caused reads as Stop; any other failure keeps its text.
    fn failed_or_stopped(&self, message: &str) -> SessionEnd {
        if self.call.token.is_cancelled() {
            self.stopped()
        } else {
            self.failed(message)
        }
    }

    fn now_ms(&self) -> u64 {
        u64::try_from(self.base.elapsed().as_millis()).unwrap_or(u64::MAX)
    }

    /// Set the pill and the Settings view to one phase, and show the pill.
    fn show(&mut self, phase: PilotSessionPhase, message: &str) {
        self.view.phase = phase;
        self.view.message = clean_line(message);
        self.view.steps = self.steps.iter().map(describe_step).collect();
        self.view.check = self.check.clone().unwrap_or_default();
        self.view.mode = mode_name(self.hands_free).to_owned();
        // Only the verified end of a task may be spoken, once, by the actor.
        self.view.speak_outcome = if phase == PilotSessionPhase::Finished && self.verified_end {
            clean_line(message)
        } else {
            String::new()
        };
        // Each shown view mints a new id: the buttons it carries are the only
        // presses the actor will accept, and only once.
        // The id names the plan, the step count, the phase and the view, so a
        // press from an older view can never match a newer one.
        self.press_seq = self.press_seq.wrapping_add(1);
        self.view.press_id = format!(
            "{}.{}.{}.{}",
            self.plan_no,
            self.performed,
            phase_name(phase),
            self.press_seq
        );
        let actions = actions_for(phase, self.check.is_some(), self.suspended_view);
        let payload = pill_payload(&self.view, &actions);
        post(&self.host, HOST_SESSION_SHOW, &payload);
        self.publish();
    }

    fn publish(&self) {
        let _ = self
            .events
            .send(SessionEvent::View(Box::new(self.view.clone())));
    }
}

/// Run one device or planner future, unless a Pause, Stop or limit arrives first.
/// Pause and Stop cancel the interrupt (and Stop the call), so the future's work
/// stops at once. Any other press is dropped: it was bound to a view that is
/// no longer shown, so it is never replayed in a later wait.
async fn guarded<T>(
    work: impl Future<Output = T>,
    commands: &mut UnboundedReceiver<SessionCommand>,
    stop: &CancellationToken,
    interrupt: &CancellationToken,
    (limit, until): (Limit, Instant),
) -> Guard<T> {
    tokio::pin!(work);
    loop {
        let received = tokio::select! {
            biased;
            () = stop.cancelled() => {
                interrupt.cancel();
                return Guard::Stopped;
            }
            value = &mut work => return Guard::Done(value),
            () = sleep_until(until) => {
                interrupt.cancel();
                return Guard::TimedOut(limit);
            }
            received = commands.recv() => received,
        };
        match received {
            None
            | Some(SessionCommand::Stop | SessionCommand::Locked | SessionCommand::MicFailed) => {
                stop.cancel();
                interrupt.cancel();
                return Guard::Stopped;
            }
            Some(SessionCommand::Pause) => {
                interrupt.cancel();
                return Guard::Paused;
            }
            Some(SessionCommand::SpeechOnset) => {
                interrupt.cancel();
                return Guard::Interrupted;
            }
            Some(_) => log::debug!("dropping a pilot session press sent during a call"),
        }
    }
}

/// Read the foreground app, the screen and the display in one bounded pass.
///
/// The bound app and display are checked before the dump, so another app's
/// hierarchy is never taken, and again after it. A read that changed in the
/// middle is discarded.
async fn read_screen(
    pilot: &PilotService,
    call: &PilotCall,
    run_id: &str,
    binding: &LiveFingerprint,
    id: u64,
) -> Result<SessionRead, Unread> {
    let before = read_fingerprint(pilot, call)
        .await
        .ok_or(Unread::Unreadable)?;
    if !same_binding(&before, binding) {
        return Err(Unread::Foreign);
    }
    let dump = pilot
        .run_with_timeout(call, &dump_command(run_id), DUMP_LIMIT)
        .await
        .map_err(|_| Unread::Unreadable)?;
    let after = read_fingerprint(pilot, call)
        .await
        .ok_or(Unread::Unreadable)?;
    if !same_binding(&after, binding) {
        return Err(Unread::Foreign);
    }
    if after != before {
        return Err(Unread::Unreadable);
    }
    let tree = parse_live_tree(&dump.stdout_text()).map_err(|_| Unread::Unreadable)?;
    Ok(build_session_read(&tree, &before, id))
}

/// The same app, display size and rotation as the binding taken on Use this app.
fn same_binding(now: &LiveFingerprint, binding: &LiveFingerprint) -> bool {
    now.package == binding.package
        && now.screen == binding.screen
        && now.rotation == binding.rotation
}

async fn read_fingerprint(pilot: &PilotService, call: &PilotCall) -> Option<LiveFingerprint> {
    let output = pilot
        .run_with_timeout(call, FINGERPRINT_COMMAND, READ_LIMIT)
        .await
        .ok()?;
    parse_fingerprint(&output.stdout_text())
}

fn post(host: &LiveHostSink, kind: &str, payload: &str) {
    (host.as_ref())(kind, payload);
}

fn id_of(read: &SessionRead) -> u64 {
    match &read.screen {
        ScreenRead::Complete(observation) => observation.id,
        ScreenRead::Unreadable => 0,
    }
}

fn rect_of(read: &SessionRead, control: u32) -> Option<Rect> {
    let index = usize::try_from(control).ok()?;
    read.rects.get(index).copied()
}

fn same_display(before: &SessionRead, after: &SessionRead) -> bool {
    match (&before.screen, &after.screen) {
        (ScreenRead::Complete(a), ScreenRead::Complete(b)) => a.fingerprint == b.fingerprint,
        _ => false,
    }
}

/// The planner named `id` in `seen`. Find the same control in `fresh`: the same
/// normalized label, the same bounds, and only one such control.
fn remap_tap(seen: &SessionRead, id: u32, fresh: &SessionRead) -> Result<u32, String> {
    let gone = "The control moved or changed before the tap. Nothing was sent.";
    let (ScreenRead::Complete(before), ScreenRead::Complete(now)) = (&seen.screen, &fresh.screen)
    else {
        return Err("Could not read this screen. Nothing was sent.".to_owned());
    };
    let index = usize::try_from(id).map_err(|_| gone.to_owned())?;
    let control = before.controls.get(index).ok_or_else(|| gone.to_owned())?;
    let rect = seen.rects.get(index).ok_or_else(|| gone.to_owned())?;
    let wanted = normalize_live_label(&control.label);
    let same: Vec<usize> = now
        .controls
        .iter()
        .enumerate()
        .filter(|(at, candidate)| {
            candidate.enabled
                && normalize_live_label(&candidate.label) == wanted
                && fresh.rects.get(*at) == Some(rect)
        })
        .map(|(at, _)| at)
        .collect();
    match same.as_slice() {
        [only] => u32::try_from(*only).map_err(|_| gone.to_owned()),
        _ => Err(gone.to_owned()),
    }
}

fn scroll_command(read: &SessionRead, direction: ScrollDirection) -> Option<String> {
    let ScreenRead::Complete(observation) = &read.screen else {
        return None;
    };
    let width = i32::try_from(observation.fingerprint.size.0).ok()?;
    let height = i32::try_from(observation.fingerprint.size.1).ok()?;
    let x = width / 2;
    let (from, to) = match direction {
        ScrollDirection::Down => (height * 3 / 4, height / 4),
        ScrollDirection::Up => (height / 4, height * 3 / 4),
    };
    Some(swipe_command(x, from, x, to, Some(SWIPE_MS), None))
}

/// The outline for one draw request: run id, rectangle, then the request number.
fn outline_payload(run_id: &str, rect: Rect, request: u64) -> String {
    format!("{run_id}\n{}\n{request}", rect_signature(rect))
}

/// What the pill must echo for one outline: its request number, then the rectangle.
fn draw_signature(rect: Rect, request: u64) -> String {
    format!("{request} {}", rect_signature(rect))
}

/// The rectangle as the pill confirms it: `left top right bottom`. The pill
/// sends the same text back, so a confirmation is matched to one outline.
/// A spoken or typed task that can be planned: not blank and within the limit.
fn accept_task(text: &str) -> bool {
    let trimmed = text.trim();
    !trimmed.is_empty() && trimmed.chars().count() <= MAX_TASK_CHARS
}

/// The spoken follow-ups that ask for one more read of the same check. Each one
/// reuses the most recent verified check, so the person never repeats the title.
const SCROLL_AGAIN_PHRASES: [&str; 6] = [
    "scroll down and check again",
    "scroll down and look again",
    "scroll down and check it again",
    "scroll down and look it again",
    "scroll down once and check again",
    "scroll down once and look again",
];

/// Whether a spoken follow-up asks for one more read, with or without the end mark.
fn is_scroll_again(text: &str) -> bool {
    let spoken = text.trim().trim_end_matches(['.', '!', '?']).trim();
    SCROLL_AGAIN_PHRASES
        .iter()
        .any(|phrase| spoken.eq_ignore_ascii_case(phrase))
}

fn rect_signature(rect: Rect) -> String {
    format!("{} {} {} {}", rect.0, rect.1, rect.2, rect.3)
}

/// Wait until the pill confirms the outline `expected` was drawn. `false` when
/// the wait ends without that confirmation, which never allows the tap.
async fn await_draw(draws: &mut UnboundedReceiver<String>, expected: &str) -> bool {
    let confirmed = async {
        while let Some(signature) = draws.recv().await {
            if signature == expected {
                return true;
            }
        }
        false
    };
    tokio::time::timeout(DRAW_WAIT, confirmed)
        .await
        .unwrap_or(false)
}

fn planned_to_review(step: &PlannedStep) -> ReviewStep {
    match step {
        PlannedStep::Tap { label } => ReviewStep::Tap {
            label: label.clone(),
        },
        PlannedStep::Scroll { direction } => ReviewStep::Scroll {
            direction: *direction,
        },
    }
}

fn describe_planned(step: &PlannedStep) -> String {
    describe_step(&planned_to_review(step))
}

fn describe_step(step: &ReviewStep) -> String {
    match step {
        ReviewStep::Tap { label } => format!("Tap “{label}”"),
        ReviewStep::Scroll {
            direction: ScrollDirection::Up,
        } => "Scroll up".to_owned(),
        ReviewStep::Scroll {
            direction: ScrollDirection::Down,
        } => "Scroll down".to_owned(),
    }
}

/// A status line in plain text: no line breaks or tabs, bounded in length.
/// Rewrites one waiting view's line once a second, with the seconds waited. It
/// keeps the view's buttons and press id, so nothing the user can press changes.
/// Dropping it stops the clock, and the gate waits for any tick in progress.
struct WaitClock {
    open: Arc<std::sync::Mutex<bool>>,
    task: tokio::task::AbortHandle,
}

impl WaitClock {
    fn start(view: &PilotSessionView, line: &'static str, host: LiveHostSink) -> Self {
        let open = Arc::new(std::sync::Mutex::new(true));
        let gate = Arc::clone(&open);
        let view = view.clone();
        let actions = actions_for(view.phase, false, false);
        let started = Instant::now();
        let task = tokio::spawn(async move {
            let mut ticks = tokio::time::interval(Duration::from_secs(1));
            ticks.tick().await;
            loop {
                ticks.tick().await;
                let Ok(still_open) = gate.lock() else {
                    return;
                };
                if !*still_open {
                    return;
                }
                let seconds = started.elapsed().as_secs();
                let mut shown = view.clone();
                shown.message = clean_line(&format!("{line} {seconds} s."));
                let payload = pill_payload(&shown, &actions);
                host(HOST_SESSION_SHOW, &payload);
            }
        });
        Self {
            open,
            task: task.abort_handle(),
        }
    }
}

impl Drop for WaitClock {
    fn drop(&mut self) {
        // Closing the gate under its lock waits for a tick already posting.
        if let Ok(mut open) = self.open.lock() {
            *open = false;
        }
        self.task.abort();
    }
}

/// The first tap is on screen but the pill is over it. Nothing is sent until the
/// pill is moved and Check again reads the screen with the button clear.
fn covered_text(label: &str) -> String {
    format!(
        "The pill covers ‘{label}’. Move the pill off that button, then press Check again. \
         Nothing was tapped."
    )
}

/// Whether two `(left, top, right, bottom)` rectangles share any area. Touching
/// edges do not overlap, so a pill next to a button does not cover it.
fn rects_overlap(a: Rect, b: Rect) -> bool {
    let (al, at, ar, ab) = a;
    let (bl, bt, br, bb) = b;
    al < br && bl < ar && at < bb && bt < ab
}

fn clean_line(text: &str) -> String {
    text.chars()
        .map(|ch| if ch.is_control() { ' ' } else { ch })
        .take(MAX_MESSAGE_CHARS)
        .collect::<String>()
        .trim()
        .to_owned()
}

/// The pill buttons for one phase. Verbs are the ones the host sends back.
fn actions_for(
    phase: PilotSessionPhase,
    has_check: bool,
    suspended: bool,
) -> Vec<(&'static str, &'static str)> {
    match phase {
        PilotSessionPhase::WaitingForApp => vec![("use", "Use this app"), ("stop", "Stop")],
        PilotSessionPhase::WaitingForConsent => vec![
            ("share", "Share and continue"),
            ("decline", "Cancel"),
            ("stop", "Stop"),
        ],
        PilotSessionPhase::Planning => vec![("stop", "Stop")],
        PilotSessionPhase::Blocked => vec![
            ("check", "Check again"),
            ("replan", "Plan again"),
            ("stop", "Stop"),
        ],
        PilotSessionPhase::Verifying => vec![("pause", "Pause"), ("stop", "Stop")],
        PilotSessionPhase::Review => {
            vec![("run", "Run"), ("replan", "Plan again"), ("stop", "Stop")]
        }
        PilotSessionPhase::Running => vec![("pause", "Pause"), ("stop", "Stop")],
        PilotSessionPhase::Paused if suspended => vec![
            ("resume", "Resume"),
            ("retry", "Try again"),
            ("stop", "Stop"),
        ],
        PilotSessionPhase::Paused => vec![("resume", "Resume"), ("stop", "Stop")],
        PilotSessionPhase::NeedsApproval => {
            vec![("approve", "Approve step"), ("stop", "Stop")]
        }
        PilotSessionPhase::Finished => {
            let mut actions = Vec::new();
            if has_check {
                actions.push(("again", "Scroll down and check again"));
            }
            actions.push(("replan", "Plan again"));
            actions.push(("stop", "Stop"));
            actions
        }
        PilotSessionPhase::Listening => vec![
            ("finish", "Finish speech"),
            ("retry", "Try again"),
            ("stop", "Stop"),
        ],
        PilotSessionPhase::Preparing | PilotSessionPhase::Transcribing => {
            vec![("stop", "Stop")]
        }
        PilotSessionPhase::Idle | PilotSessionPhase::Ended => Vec::new(),
    }
}

/// The run's mode as the pill and Settings name it.
fn mode_name(hands_free: bool) -> &'static str {
    if hands_free {
        "Hands-free"
    } else {
        "Typed task"
    }
}

fn phase_name(phase: PilotSessionPhase) -> &'static str {
    match phase {
        PilotSessionPhase::Idle => "idle",
        PilotSessionPhase::WaitingForApp => "waiting_app",
        PilotSessionPhase::WaitingForConsent => "waiting_consent",
        PilotSessionPhase::Planning => "planning",
        PilotSessionPhase::Review => "review",
        PilotSessionPhase::Running => "running",
        PilotSessionPhase::Paused => "paused",
        PilotSessionPhase::NeedsApproval => "needs_approval",
        PilotSessionPhase::Finished => "finished",
        PilotSessionPhase::Ended => "ended",
        PilotSessionPhase::Listening => "listening",
        PilotSessionPhase::Preparing => "preparing",
        PilotSessionPhase::Transcribing => "transcribing",
        PilotSessionPhase::Blocked => "blocked",
        PilotSessionPhase::Verifying => "verifying",
    }
}

/// The one line shown when the first reviewed tap is held. The label is the
/// planner's text, so it is cleaned and only ever quoted. Absence is said only
/// for a complete read in which no enabled control has the label.
fn blocked_message(label: &str, problem: FirstTap) -> String {
    let label = clean_field(label);
    match problem {
        FirstTap::Missing => {
            format!("I can’t find a button called ‘{label}’ on this screen. Nothing was tapped.")
        }
        FirstTap::Duplicate => {
            format!("More than one button is called ‘{label}’ on this screen. Nothing was tapped.")
        }
        FirstTap::Forbidden => format!("‘{label}’ is one Mesa leaves to you. Nothing was tapped."),
        FirstTap::Target { .. } | FirstTap::Unreadable => {
            format!("I can’t read enough of this screen to find ‘{label}’. Nothing was tapped.")
        }
    }
}

/// The pill payload, line by line: run id, phase, message, then one
/// `action<TAB>verb<TAB>label` line per button and one `step<TAB>text` line per
/// reviewed step. The host splits on newlines and tabs only.
/// The gate's plan for one reviewed plan. Same steps, the gate's own type.
fn planned_steps(steps: &[ReviewStep]) -> Vec<PlannedStep> {
    steps
        .iter()
        .map(|step| match step {
            ReviewStep::Tap { label } => PlannedStep::Tap {
                label: label.clone(),
            },
            ReviewStep::Scroll { direction } => PlannedStep::Scroll {
                direction: *direction,
            },
        })
        .collect()
}

fn pill_payload(view: &PilotSessionView, actions: &[(&str, &str)]) -> String {
    let mut out = String::new();
    out.push_str(&view.run_id);
    out.push('\n');
    out.push_str(phase_name(view.phase));
    out.push('\n');
    out.push_str(&view.message);
    // The review facts: the bound app, the route, the consent question and the
    // check. Each is one plain line, so no value can start a button or a step.
    let details = [
        ("mode", &view.mode),
        ("app", &view.app),
        ("route", &view.route),
        ("consent", &view.consent),
        ("check", &view.check),
    ];
    for (key, value) in details {
        if !value.is_empty() {
            out.push('\n');
            out.push_str(key);
            out.push('\t');
            out.push_str(&clean_field(value));
        }
    }
    // The id every button in this payload sends back. `stop` ignores it.
    if !view.press_id.is_empty() {
        out.push_str("\npress\t");
        out.push_str(&clean_field(&view.press_id));
    }
    for (verb, label) in actions {
        out.push_str("\naction\t");
        out.push_str(verb);
        out.push('\t');
        out.push_str(label);
    }
    for step in &view.steps {
        out.push_str("\nstep\t");
        out.push_str(&clean_field(step));
    }
    out
}

/// Longest detail line on the pill, in characters.
const MAX_DETAIL_CHARS: usize = 600;

/// One line of plain text for the pill payload. Control characters, line breaks
/// and tabs become spaces, so a value can never add a line or a button.
fn clean_field(text: &str) -> String {
    text.chars()
        .take(MAX_DETAIL_CHARS)
        .map(|ch| if ch.is_control() { ' ' } else { ch })
        .collect::<String>()
        .trim()
        .to_owned()
}

/// The one user-facing sentence for a gate refusal. It never names a screen
/// label, a coordinate or model text.
fn refusal_text(refusal: Refusal) -> String {
    let text = match refusal {
        Refusal::NotRunning | Refusal::InputInFlight => "The task stopped.",
        Refusal::NotInput => "The planner did not give an input, so nothing was sent.",
        Refusal::NoApproval => "That step needs your approval first. Nothing was sent.",
        Refusal::ConsentMissing => "Sharing was not confirmed, so nothing was sent.",
        Refusal::SpeechActive => "Input waits while speech is active. Run again when it stops.",
        Refusal::ScreenUnreadable => "Could not read this screen. Nothing was sent.",
        Refusal::AppChanged => "The app in front changed, so the task stopped.",
        Refusal::DisplayChanged => "The screen size or rotation changed, so the task stopped.",
        Refusal::StaleObservation => "The screen changed while planning. Nothing was sent.",
        Refusal::UnknownControl
        | Refusal::UnlabelledControl
        | Refusal::AmbiguousControl
        | Refusal::DisabledControl => {
            "Mesa could not find one clear control for that step. Nothing was sent."
        }
        Refusal::ForbiddenControl => "That control is one Mesa leaves to you. Mesa stopped.",
        Refusal::ActionLimit => "This task reached 8 actions and stopped.",
        Refusal::Stalled => "The screen stopped changing, so the task stopped.",
        Refusal::Cycled => "The same step repeated on the same screen, so the task stopped.",
        Refusal::InputFailed => "The input did not reach the screen. Nothing is retried.",
        Refusal::UncertainInput => {
            "The last input may or may not have happened. Nothing is retried."
        }
        Refusal::RunTimedOut => "This task passed 2 minutes and stopped.",
        Refusal::IdleTimedOut | Refusal::SessionTimedOut => "The session timed out.",
    };
    text.to_owned()
}

#[cfg(test)]
#[path = "session_run_tests.rs"]
mod tests;

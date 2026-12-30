//! The turn-based planner: read the screen, ask the model, run its steps.
//!
//! * [`prompt`] builds what a cloud, CLI or on-phone model reads.
//! * [`reply`] cuts the streamed answer into lines.
//! * [`batch`] checks and runs each line the moment it is complete.
//! * [`run`] repeats that until the task is done.
//! * [`read_ahead`] lets an on-phone model read the screen before the user has
//!   finished speaking.
//!
//! Every device action goes through the same safety and confirmation path.

mod ahead;
mod annotate;
mod batch;
mod play;
mod prompt;
mod reply;
mod run;
#[cfg(test)]
mod tests;
mod view;

use std::collections::{HashSet, VecDeque};
use std::future::Future;
use std::pin::Pin;
use std::time::Duration;

use mesa_core::assistant::commands::AssistantCmd;
use mesa_core::assistant::draw::DrawBudget;
use mesa_core::assistant::{compact, memory, scroll, ActionEdge, ElementNode};
use mesa_proto::{AssistantDrawItem, AssistantMode, AssistantStatus};
use tokio_util::sync::CancellationToken;

use crate::assistant::frame_ring::{FrameRing, ScreenFrame};
use crate::assistant::grounder::Grounder;
use crate::assistant::screen::ScreenInput;

pub use ahead::Idle;
pub use batch::{draw_shapes, run_commands};
pub use mesa_core::assistant::compact::OWN_SHEET;
pub use play::{play, Forbidden, GameNews, Wishes};
use prompt::truncate_history;
pub use run::{run_planner, REPLACES};

/// Model turns per run, by mode.
pub fn max_turns(mode: AssistantMode) -> u32 {
    match mode {
        AssistantMode::Guide => 3,
        AssistantMode::DryRun => 6,
        AssistantMode::Act => 20,
    }
}

/// Wall-clock cap for one run.
pub const WALL_CAP: Duration = Duration::from_secs(180);
/// How long a risky action waits for the user before failing closed.
pub const CONFIRM_TIMEOUT: Duration = Duration::from_secs(60);
/// How long to wait for the screen to react to an action.
pub const SETTLE_TIMEOUT: Duration = Duration::from_millis(800);
/// How long an app that was just opened may take to show something.
const OPEN_TIMEOUT: Duration = Duration::from_secs(8);
/// How often a page may get the same reply before the model is warned, then stopped.
const STREAK_WARN: u32 = 2;
const STREAK_STOP: u32 = 3;
/// Maximum remembered user/assistant turns kept across tasks in one run.
const MAX_HISTORY_TURNS: usize = 12;
/// Maximum characters stored per remembered history turn.
const MAX_HISTORY_CHARS: usize = 400;
/// Maximum age of a ring frame reused without requesting a fresh capture.
const FAST_FRAME_FRESH: Duration = Duration::from_secs(2);

/// One remembered turn from the active Assistant session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlannerHistoryTurn {
    /// `true` for a user request, `false` for an assistant reply/action summary.
    pub is_user: bool,
    pub text: String,
}

/// Structured planner prompt split into a cacheable system prefix, rolling
/// conversation history, and the current turn's live screen + task.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PlannerPrompt {
    pub system: String,
    pub history: Vec<PlannerHistoryTurn>,
    pub user: String,
    /// GBNF the reply must follow. Only on-phone models can enforce it.
    pub grammar: Option<String>,
    /// Think before answering. Most steps are too simple for that, and the user waits.
    pub careful: bool,
}

impl PlannerPrompt {
    /// Flatten into a single prompt string for text-only fakes or harnesses
    /// that do not accept separate message roles.
    pub fn render_flat(&self) -> String {
        let mut out = self.system.clone();
        if !self.history.is_empty() {
            out.push_str("\n\nRecent session conversation:\n");
            for turn in &self.history {
                let role = if turn.is_user { "User" } else { "Assistant" };
                out.push_str(role);
                out.push_str(": ");
                out.push_str(&turn.text);
                out.push('\n');
            }
        }
        out.push_str("\n\n");
        out.push_str(&self.user);
        out
    }
}

/// Where planner output goes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlannerEvent {
    /// Model text to show in the transcript.
    Say(String),
    /// One command line, already canonicalized.
    Command(String),
    /// The model declared the task finished.
    Done(String),
    /// A risky action needs the user's decision.
    Confirm {
        confirm_id: String,
        summary: String,
        reason: String,
    },
    /// Feedback for the next prompt (rejected line, no visible change, ...).
    Notice(String),
    /// Text the user typed or dictated while the run was active.
    UserText(String),
    /// The model's answer as plain prose, already cleaned: it is shown in the
    /// transcript so a reply without `say`/`done` still lands in `Recent`.
    Reply(String),
    /// Overlay annotations accepted by safety and draw budget.
    Draw(Vec<AssistantDrawItem>),
    /// The run ended for this reason.
    Finished(String),
}

/// Outcome of executing one command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExecOutcome {
    Executed,
    /// The command was planned but not injected (Guide/DryRun).
    Planned,
    /// The user declined the risky action.
    Denied,
    Failed(String),
}

/// A boxed, sendable future: keeps the traits object-safe without a new dep.
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// The device-facing side of the planner, abstracted so tests can fake it.
pub trait PlannerDevice: Send + Sync {
    /// Current foreground activity, e.g. `com.android.settings/.Home`.
    fn activity(&self) -> BoxFuture<'_, String>;
    /// Current on-screen elements.
    fn elements(&self) -> BoxFuture<'_, Vec<ElementNode>>;
    /// Inject one command (only called for acting modes).
    fn execute(&self, cmd: AssistantCmd) -> BoxFuture<'_, ExecOutcome>;
    /// Ask the user to approve a risky action; `false` on timeout or decline.
    fn confirm(&self, confirm_id: String, summary: String, reason: String) -> BoxFuture<'_, bool>;
    /// Sequence number of the newest frame, used for settle detection.
    fn frame_seq(&self) -> u64;
    /// Wait for the screen to change after `after_seq`; false on timeout.
    fn wait_screen_change(&self, after_seq: u64) -> BoxFuture<'_, bool>;
    /// Size of the screen that was read last, when the device knows it.
    fn screen_size(&self) -> Option<(i32, i32)> {
        None
    }
    /// Where Mesa's own floating button is on the screen, if it can be seen.
    fn own_button(&self) -> Option<[i32; 4]> {
        None
    }
    /// Move that button away, so that the next picture shows what is under it.
    fn uncover(&self) -> BoxFuture<'_, ()> {
        Box::pin(async {})
    }
    /// Whether the screen that was read last is a hint in a bubble that covers the page.
    fn shows_tip(&self) -> bool {
        false
    }
    /// Whether it works on a screen of its own, and not on the user's.
    fn has_own_screen(&self) -> bool {
        false
    }
    /// Whether the model can accept a screenshot this turn.
    ///
    /// Text-only backends override this with `false`: the planner then skips
    /// the image instead of sending one the provider would reject.
    fn accepts_vision(&self) -> bool {
        true
    }
    /// Read foreground activity and on-screen elements together.
    ///
    /// Implementations backed by a shell can combine both queries into one
    /// round-trip to avoid double lock acquisition latency.
    fn read_activity_and_elements(&self) -> BoxFuture<'_, (String, Vec<ElementNode>)> {
        Box::pin(async move {
            let activity = self.activity().await;
            let elements = self.elements().await;
            (activity, elements)
        })
    }
    /// Capture one fresh frame on demand for the current turn, if supported.
    ///
    /// Returns `None` when the device relies on a pre-populated frame ring or
    /// tests inject frames directly.
    fn capture_fresh_frame(&self) -> BoxFuture<'_, Option<ScreenFrame>> {
        Box::pin(async move { None })
    }
}

/// The model-facing side, abstracted so tests can stream canned lines.
pub trait PlannerModel: Send + Sync {
    /// Stream one reply for `prompt`, calling `on_delta` for every text chunk.
    ///
    /// `on_delta` has its own lifetime: the returned future borrows `self`,
    /// not the callback.
    fn stream<'a>(
        &'a self,
        prompt: String,
        on_delta: &'a mut (dyn FnMut(&str) + Send),
    ) -> BoxFuture<'a, Result<(), String>>;

    /// Stream one reply with an optional fresh screen frame attached.
    ///
    /// Text-only models and test fakes inherit the default, which ignores the
    /// frame and delegates to [`Self::stream`].
    fn stream_with_frame<'a>(
        &'a self,
        prompt: String,
        _frame: Option<ScreenFrame>,
        on_delta: &'a mut (dyn FnMut(&str) + Send),
    ) -> BoxFuture<'a, Result<(), String>> {
        self.stream(prompt, on_delta)
    }

    /// Stream one reply using a structured system + history + user prompt.
    ///
    /// HTTP providers use this to send a cacheable `System` message plus real
    /// multi-turn conversation history; CLI harnesses use it to resume an
    /// active session without re-sending the system prompt. Test fakes inherit
    /// the default flat rendering.
    fn stream_structured<'a>(
        &'a self,
        prompt: PlannerPrompt,
        frame: Option<ScreenFrame>,
        on_delta: &'a mut (dyn FnMut(&str) + Send),
    ) -> BoxFuture<'a, Result<(), String>> {
        self.stream_with_frame(prompt.render_flat(), frame, on_delta)
    }

    /// Read a prompt that will soon be completed, without answering it.
    ///
    /// Only an on-phone engine keeps what it read, so others ignore this.
    fn read_ahead(&self, _prompt: PlannerPrompt) -> BoxFuture<'_, ()> {
        Box::pin(async {})
    }
}

// A boxed model is still a model: the planner is generic over the trait and
// the session hands it a `Box<dyn PlannerModel>`.
impl PlannerModel for Box<dyn PlannerModel> {
    fn stream<'a>(
        &'a self,
        prompt: String,
        on_delta: &'a mut (dyn FnMut(&str) + Send),
    ) -> BoxFuture<'a, Result<(), String>> {
        (**self).stream(prompt, on_delta)
    }

    fn stream_with_frame<'a>(
        &'a self,
        prompt: String,
        frame: Option<ScreenFrame>,
        on_delta: &'a mut (dyn FnMut(&str) + Send),
    ) -> BoxFuture<'a, Result<(), String>> {
        (**self).stream_with_frame(prompt, frame, on_delta)
    }

    fn stream_structured<'a>(
        &'a self,
        prompt: PlannerPrompt,
        frame: Option<ScreenFrame>,
        on_delta: &'a mut (dyn FnMut(&str) + Send),
    ) -> BoxFuture<'a, Result<(), String>> {
        (**self).stream_structured(prompt, frame, on_delta)
    }

    fn read_ahead(&self, prompt: PlannerPrompt) -> BoxFuture<'_, ()> {
        (**self).read_ahead(prompt)
    }
}

/// Everything one planner run needs.
pub struct PlannerContext<'a> {
    pub mode: AssistantMode,
    pub device: &'a dyn PlannerDevice,
    pub model: &'a dyn PlannerModel,
    pub ring: Option<&'a FrameRing>,
    pub cancel: CancellationToken,
    pub width: i32,
    pub height: i32,
    /// The task this turn exists for: the `StartAssistant` prompt, or the text
    /// that arrived later through `AssistantSendText` / push-to-talk.
    ///
    /// `None` means "no task yet": the run only listens, and never calls the
    /// model until a task arrives.
    pub task: Option<&'a str>,
}

impl PlannerContext<'_> {
    /// The screen as it is now: it changes when the phone is turned.
    pub fn size(&self) -> (i32, i32) {
        self.device
            .screen_size()
            .unwrap_or((self.width, self.height))
    }

    /// Newest captured screen frame, if the ring has one.
    ///
    /// Never waits: a missing frame only means the turn is planned from the
    /// numbered UI tree.
    pub fn screen_frame(&self) -> Option<ScreenFrame> {
        self.ring.and_then(FrameRing::newest_if_fresh)
    }

    /// A new decision must never reuse pixels from before the preceding action.
    async fn fresh_screen_frame(&self, after: u64) -> Option<ScreenFrame> {
        if let Some(frame) = self.screen_frame() {
            if frame.seq > after && frame.captured_at.elapsed() <= FAST_FRAME_FRESH {
                return Some(frame);
            }
        }
        if let Some(ring) = self.ring {
            if ring.is_held().is_some() {
                return None;
            }
            if ring.projection_only() {
                let seq = after.max(ring.newest_seq());
                return ring.wait_after(seq, false, SETTLE_TIMEOUT).await;
            }
        }
        self.device
            .capture_fresh_frame()
            .await
            .filter(|frame| frame.seq > after && frame.captured_at.elapsed() <= FAST_FRAME_FRESH)
    }
}

/// Persistent store interface for learned DeltaReplay action edges.
pub trait ActionMemoryStore: Send + Sync {
    fn find_edges(
        &self,
        package: String,
        screen_sig: String,
    ) -> BoxFuture<'_, Vec<mesa_core::assistant::ActionEdge>>;
    fn record_edge(&self, edge: mesa_core::assistant::ActionEdge) -> BoxFuture<'_, ()>;
    fn bump_edge(&self, id: String, now_ms: i64) -> BoxFuture<'_, ()>;
    fn delete_edge(&self, id: String) -> BoxFuture<'_, ()>;
}

/// Mutable planner state across turns.
#[derive(Default)]
pub struct PlannerState {
    pub grounder: Grounder,
    pub budget: DrawBudget,
    last_turn: String,
    streak: u32,
    screen: ScreenInput,
    last_action_seq: u64,
    /// Whether ordinary confirmation prompts are enabled for this run.
    pub confirmations_enabled: bool,
    /// Optional visible Set-of-Mark `#N` overlay badges on the phone screen.
    pub show_numbers: bool,
    /// Whether learned DeltaReplay action memory is active for this run.
    pub action_memory_enabled: bool,
    /// Optional persistence handle for DeltaReplay action edges.
    pub memory: Option<std::sync::Arc<dyn ActionMemoryStore>>,
    /// Pending high-res zoom crop `(x, y, w, h)` requested via `inspect`.
    pending_zoom: Option<(i32, i32, i32, i32)>,
    /// Current normalized `(goal_template, params)` for recording verified steps.
    current_goal: (String, Vec<String>),
    /// Current `(package, screen_sig)` for recording verified steps.
    current_screen: (String, String),
    /// Steps that worked in this task, stored only if the task finishes.
    learned: Vec<ActionEdge>,
    /// Makes every confirmation id of this run unique.
    confirm_count: u64,
    /// Rolling session memory (user requests and assistant replies/actions)
    /// preserved across tasks so follow-up commands keep context.
    history: VecDeque<PlannerHistoryTurn>,
    /// What was prepared before the task was known.
    ahead: ahead::Ahead,
    /// Where the time of the last task went, in words.
    pub timing: String,
    /// Every number that was on the screen during this task.
    numbers: HashSet<String>,
    /// The model saw a picture in this task, so it may know more than the list says.
    pictured: bool,
    /// An answer of this task was already questioned.
    doubted: bool,
    /// How often the page changed while the model was thinking about it.
    reread: u8,
    /// How often this task was answered by looking further down a page.
    looked_down: u8,
    /// This task already went straight to a settings page.
    jumped: bool,
    /// It went back once to a page that has a search field.
    stepped: bool,
    /// An app that never lists anything, such as a game. Waiting for it is pointless.
    blank_app: Option<String>,
    /// This task was in another app already. Mesa's own sheet means the user came back.
    left: bool,
    /// What the last step typed. The cursor is still in that box.
    typed: Option<String>,
    /// What was looked for last in an app.
    searched: Option<String>,
    /// Which way the last task went, if all it did was to scroll.
    scrolled: Option<scroll::Way>,
    /// The app that was open last. "Play it" from Mesa's own sheet is about that one.
    last_app: String,
    /// Apps visited during this task, used to ensure required apps were really opened.
    visited_apps: HashSet<String>,
    /// Key values/facts read earlier in this task, carried across app switches.
    noted: Vec<String>,
    /// Whether an overflow menu (`More` / `More options`) was already opened this task.
    checked_overflow: bool,
    /// Mesa plays a game by itself, and nobody is asked for a yes.
    playing: bool,
}

impl PlannerState {
    pub fn new() -> Self {
        Self::with_vision(true)
    }

    pub fn with_vision(direct: bool) -> Self {
        Self::with_screen(ScreenInput {
            direct,
            ..ScreenInput::default()
        })
    }

    pub fn with_screen(screen: ScreenInput) -> Self {
        Self {
            screen,
            confirmations_enabled: true,
            action_memory_enabled: true,
            ..Self::default()
        }
    }

    /// Reset what belongs to one task. What was said before, and whether the model
    /// takes pictures, stays.
    pub fn reset_for_task(&mut self) {
        self.last_turn.clear();
        self.streak = 0;
        self.pending_zoom = None;
        self.current_goal = (String::new(), Vec::new());
        self.current_screen = (String::new(), String::new());
        self.learned.clear();
        self.numbers.clear();
        self.pictured = false;
        self.doubted = false;
        self.reread = 0;
        self.looked_down = 0;
        self.jumped = false;
        self.stepped = false;
        self.blank_app = None;
        self.left = false;
        self.typed = None;
        self.visited_apps.clear();
        self.noted.clear();
        self.checked_overflow = false;
        self.budget.new_turn();
    }

    /// Remember one completed user/assistant exchange for follow-up tasks.
    pub fn record_exchange(&mut self, user: &str, assistant: &str) {
        let user_text = truncate_history(user);
        let assistant_text = truncate_history(assistant);
        if user_text.is_empty() && assistant_text.is_empty() {
            return;
        }
        if !user_text.is_empty() {
            self.push_history_turn(PlannerHistoryTurn {
                is_user: true,
                text: user_text,
            });
        }
        if !assistant_text.is_empty() {
            self.push_history_turn(PlannerHistoryTurn {
                is_user: false,
                text: assistant_text,
            });
        }
    }

    fn push_history_turn(&mut self, turn: PlannerHistoryTurn) {
        while self.history.len() >= MAX_HISTORY_TURNS {
            self.history.pop_front();
        }
        self.history.push_back(turn);
    }

    /// Snapshot of remembered session turns, oldest first.
    pub fn history(&self) -> Vec<PlannerHistoryTurn> {
        self.history.iter().cloned().collect()
    }

    /// Whether this run may still send screenshots to the model.
    pub fn supports_vision(&self) -> bool {
        self.screen.direct
    }

    /// Whether an on-phone model plans this run, so prompts must stay short.
    fn on_phone(&self) -> bool {
        self.screen.local
    }

    /// Whether a local screenshot-coordinate GUI agent (e.g. GUI-Owl-1.5) plans
    /// this run using its native `<tool_call>` mobile_use format.
    pub(super) fn native_gui(&self) -> bool {
        self.screen.local && self.screen.native_gui && self.screen.direct
    }

    /// Whether this run uses Mesa's compact text-only UI-tree label DSL.
    pub(super) fn uses_compact(&self) -> bool {
        self.on_phone() && !self.native_gui()
    }

    /// The screen as an on-phone model sees it.
    fn compact(&self, ctx: &PlannerContext<'_>) -> compact::CompactScreen {
        let (width, height) = ctx.size();
        let elements = self.grounder.elements();
        compact::compact_screen(self.grounder.last_activity(), elements, width, height)
            .after(&self.last_app)
    }

    /// Take in a fresh reading of the screen.
    fn see(&mut self, activity: &str, elements: Vec<ElementNode>) {
        if self.uses_compact() {
            let labels = elements.iter().flat_map(|el| [&el.text, &el.content_desc]);
            let numbers = labels.flat_map(|label| compact::numbers(label));
            self.numbers.extend(numbers.map(str::to_owned));
        }
        self.grounder.update(activity, elements);
        let app = compact::app_name(activity);
        if activity != OWN_SHEET && !["home screen", "unknown", "mesa"].contains(&app.as_str()) {
            self.last_app = app.clone();
            let pkg = activity
                .split('/')
                .next()
                .unwrap_or_default()
                .to_ascii_lowercase();
            if !pkg.is_empty() {
                self.visited_apps.insert(pkg);
            }
            self.visited_apps.insert(app.to_ascii_lowercase());
        }
        let package = memory::extract_package(activity);
        let signature = memory::screen_signature(&package, self.grounder.elements());
        self.current_screen = (package, signature);
    }

    /// Record one compact fact to carry across app switches in the current task.
    fn note_fact(&mut self, fact: String) {
        let trimmed = fact.trim();
        if trimmed.is_empty() || self.noted.iter().any(|existing| existing == trimmed) {
            return;
        }
        if self.noted.len() >= 4 {
            self.noted.remove(0);
        }
        self.noted.push(trimmed.to_owned());
    }

    /// A number in this answer that the model cannot have read anywhere. Small models
    /// make up versions and prices when they do not find them.
    fn invented(&self, answer: &str, task: &str) -> Option<String> {
        if !self.uses_compact() || self.pictured {
            return None;
        }
        let earlier = self.earlier();
        compact::numbers(answer)
            .find(|number| {
                let known = |text: &str| compact::numbers(text).any(|other| other == *number);
                !self.numbers.contains(*number) && !known(task) && !known(&earlier)
            })
            .map(str::to_owned)
    }

    /// "Turn it off again" with the name of what the last task turned on.
    /// "More" with the way of the last scrolling.
    fn spelled_out(&self, task: &str) -> Option<String> {
        if let Some(wish) = scroll::wish(task, self.scrolled).filter(|_| self.uses_compact()) {
            return Some(wish.to_string());
        }
        let last = self.history.iter().rev().find(|turn| turn.is_user)?;
        compact::spelled_out(task, &last.text).filter(|_| self.uses_compact())
    }

    /// The last exchange in one line, for follow-ups such as "the next one".
    fn earlier(&self) -> String {
        let short = |text: &str| text.chars().take(120).collect::<String>();
        let mut recent = self.history.iter().rev();
        match (recent.next(), recent.next()) {
            (Some(answer), Some(request)) if !answer.is_user && request.is_user => {
                format!("{} -> {}", short(&request.text), short(&answer.text))
            }
            _ => String::new(),
        }
    }

    /// The same, if this task needs it.
    fn earlier_for(&self, task: &str) -> String {
        if compact::refers_back(task) {
            self.earlier()
        } else {
            String::new()
        }
    }

    /// Remember that the model cannot take images for the rest of the run.
    pub fn disable_vision(&mut self) {
        self.screen.direct = false;
    }
}

/// What one run did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RunOutcome {
    /// The run finished on its own; the label is `Done`, `Stopped`, `Paused`,
    /// `Listening` or `Error`.
    Finished(AssistantStatus),
    /// The task is over and the session stays alive for the next one.
    ///
    /// The planner never decides this by itself: the caller loops back and
    /// waits for the next typed or spoken task with the same state.
    Listening(AssistantStatus),
}

impl RunOutcome {
    /// The status to report for this outcome.
    pub fn status(&self) -> AssistantStatus {
        match self {
            Self::Finished(status) | Self::Listening(status) => status.clone(),
        }
    }

    /// Whether the session should wait for another task instead of ending.
    pub fn keeps_listening(&self) -> bool {
        matches!(self, Self::Listening(_))
    }

    /// The single state transition after a run ends, for the sheet and the dock.
    ///
    /// The label says exactly what the run did: `Ready` when it went back to
    /// waiting for the next task, `Paused` when a denied action stopped it and
    /// `Stopped` when it hit a guard or the turn limit. `running` is false
    /// whenever the run is over, so the sheet can never stay on `Thinking`
    /// while the dock says `Done`. The summary is the run's own words (reply,
    /// error or fallback), never an empty string.
    pub fn end_status(&self) -> (AssistantStatus, String) {
        let done = self.status();
        let label = if self.keeps_listening() {
            "Ready"
        } else if done.label == "Paused" {
            "Paused"
        } else {
            "Stopped"
        };
        let mut status = done;
        status.running = false;
        status.label = label.to_owned();
        let summary = if !status.error.trim().is_empty() {
            status.error.trim().to_owned()
        } else {
            summary_fallback(self)
        };
        (status, summary)
    }
}

/// The words a finished run reports when it produced no reply of its own.
fn summary_fallback(outcome: &RunOutcome) -> String {
    match outcome {
        RunOutcome::Listening(status) if status.label == "Done" => "Done.".to_owned(),
        RunOutcome::Listening(_) => LISTENING_FALLBACK.to_owned(),
        RunOutcome::Finished(status) if status.label == "Paused" => "Paused.".to_owned(),
        RunOutcome::Finished(_) => "Stopped.".to_owned(),
    }
}

/// What the dock says when a run ends back at Listening without a summary.
pub const LISTENING_FALLBACK: &str = "Listening - no reply was produced. Send the task again.";

/// Shown when Guide mode is asked to act: it points and explains, nothing more.
pub const GUIDE_MODE_REFUSAL: &str =
    "Guide mode only points and explains - switch Mode to Act to perform actions.";

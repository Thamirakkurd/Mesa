//! One task from start to finish: read the screen, ask the model, run its steps.

use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use mesa_core::assistant::commands::AssistantCmd;
use mesa_core::assistant::locked::LOCKED;
use mesa_core::assistant::{
    clock, compact, gui_owl, in_words, memory, scroll, ActionEdge, ElementNode,
};
use mesa_proto::{AssistantMode, AssistantStatus};
use tokio::sync::mpsc;

use super::ahead::on_phone_prompt;
use super::annotate::som_overlay_items;
use super::batch::{Batch, TurnResult, DREW};
use super::prompt::{
    asks_for_visual, asks_to_draw, build_structured_prompt, describe_screen,
    looks_like_image_rejection,
};
use super::reply::Reader;
use super::{
    max_turns, PlannerContext, PlannerEvent, PlannerPrompt, PlannerState, RunOutcome,
    FAST_FRAME_FRESH, OPEN_TIMEOUT, OWN_SHEET, STREAK_STOP, STREAK_WARN, WALL_CAP,
};
use crate::assistant::frame_ring::ScreenFrame;
use crate::assistant::screen::{Observation, NATIVE_GUI_EDGE};
use crate::pilot::hands::HandsError;

/// After this many replies that did not work out, the model may think longer.
const TROUBLES: u32 = 2;
/// How many times a native GUI-VLM reply with missing/malformed `<tool_call>`
/// is re-prompted with a format hint before giving up.
const MAX_GUI_PARSE_RETRIES: u32 = 2;
/// Most earlier steps told to the model.
const MAX_STEPS_TOLD: usize = 30;
/// The same as [`WALL_CAP`] for a drawing, which nobody expects at once.
const DRAWING_CAP: Duration = Duration::from_secs(420);
/// How long an app that lists nothing yet may take.
const CONTENT_TIMEOUT: Duration = Duration::from_millis(2500);
/// Pause between two looks while waiting for it.
const CONTENT_PAUSE: Duration = Duration::from_millis(100);

/// What the session puts between a new wish and the one it interrupts.
pub const REPLACES: &str = "\nThis replaces the earlier wish: ";
/// What is remembered about a task that did not get to its end.
const NOT_FINISHED: &str = "Not finished.";

/// Run one task: one or more model turns, until it is done or needs the user.
///
/// With no task in the context this makes **zero** model calls and returns
/// [`RunOutcome::Listening`] immediately: starting the assistant must never
/// spend a turn before the user asked for anything.
pub async fn run_planner(
    ctx: PlannerContext<'_>,
    state: &mut PlannerState,
    on_event: &mut (dyn FnMut(PlannerEvent) + Send),
) -> RunOutcome {
    let status = AssistantStatus {
        running: true,
        label: "Thinking".to_owned(),
        mode: ctx.mode,
        ..AssistantStatus::default()
    };
    let Some(task) = ctx.task.map(str::trim).filter(|task| !task.is_empty()) else {
        return RunOutcome::Listening(finish(status, "Listening"));
    };
    // What it interrupts is over. Mixed into the new wish, "delete that alarm" kept a timer
    // from being set at once.
    let (task, replaced) = match task.split_once(REPLACES) {
        Some((task, earlier)) if state.on_phone() => (task.trim(), Some(earlier.trim())),
        _ => (task, None),
    };
    if let Some(earlier) = replaced {
        state.record_exchange(earlier, NOT_FINISHED);
        if let Some(app) = compact::named_app_in_task(earlier)
            .filter(|_| compact::named_app_in_task(task).is_none())
        {
            state.note_fact(format!("App from interrupted request: {app}"));
        }
    }
    let meant = state.spelled_out(task);
    let task = meant.as_deref().unwrap_or(task);
    state.scrolled = scroll::wish(task, None).map(|wish| wish.way);
    let mut run = Run {
        task: task.to_owned(),
        goal: memory::normalize_goal_template(task),
        started: Instant::now(),
        actions: Vec::new(),
        gui_steps: Vec::new(),
        gui_parse_retries: 0,
        feedback: String::new(),
        replayed: HashSet::new(),
        problem: String::new(),
        restarted: false,
        questions: 0,
        troubles: 0,
        looking: Duration::ZERO,
        page: String::new(),
        replies: HashMap::new(),
    };
    state.current_goal.clone_from(&run.goal);
    let mut first_step = None;
    let end = {
        let started = run.started;
        let mut watch = |event: PlannerEvent| {
            if matches!(event, PlannerEvent::Command(_) | PlannerEvent::Done(_)) {
                first_step.get_or_insert_with(|| started.elapsed());
            }
            on_event(event);
        };
        run.turns(&ctx, state, &mut watch).await
    };
    state.timing = run.timing(first_step);
    log::info!("assistant: task took {}", state.timing);
    if matches!(end, End::Done) {
        run.remember(state).await;
    }
    if matches!(end, End::Stopped(_) | End::Error(_)) {
        // "Now turn it off" is about this task, however it ended.
        state.record_exchange(&run.task, NOT_FINISHED);
    }
    match end {
        End::Done => RunOutcome::Listening(finish(status, "Done")),
        End::Answered => RunOutcome::Listening(finish(status, "Listening")),
        End::Paused => RunOutcome::Finished(finish(status, "Paused")),
        // The task failed, not the session: stay ready for the next one.
        End::Stopped(reason) => failed(status, "Stopped", reason, on_event),
        End::Error(reason) => failed(status, "Error", reason, on_event),
    }
}

fn failed(
    mut status: AssistantStatus,
    label: &str,
    reason: String,
    on_event: &mut (dyn FnMut(PlannerEvent) + Send),
) -> RunOutcome {
    on_event(PlannerEvent::Finished(reason.clone()));
    status.error = reason;
    RunOutcome::Listening(finish(status, label))
}

fn finish(mut status: AssistantStatus, label: &str) -> AssistantStatus {
    status.running = false;
    status.label = label.to_owned();
    status
}

/// An app that is still starting lists nothing yet, and a model asked too early only
/// guesses.
async fn wait_for_content(
    ctx: &PlannerContext<'_>,
    state: &mut PlannerState,
    mut activity: String,
    opened: bool,
) -> (String, Vec<ElementNode>) {
    let began = Instant::now();
    let timeout = if opened {
        OPEN_TIMEOUT
    } else {
        CONTENT_TIMEOUT
    };
    // Without anything open there is nothing to wait for.
    // Mesa's sheet stays on top while an app opens, unless the user brought it back.
    let opening = opened && !state.left;
    while (opening || activity != OWN_SHEET)
        && !activity.starts_with(LOCKED)
        && state.blank_app.as_ref() != Some(&activity)
        && began.elapsed() < timeout
        && !ctx.cancel.is_cancelled()
    {
        tokio::time::sleep(CONTENT_PAUSE).await;
        let (now, elements) = ctx.device.read_activity_and_elements().await;
        activity = now;
        if !elements.is_empty() {
            return (activity, elements);
        }
    }
    if opened || activity != OWN_SHEET {
        state.blank_app = Some(activity.clone());
    }
    (activity, Vec::new())
}

/// Apps show hints such as "New: swipe down to change the font size" in a bubble, and
/// until it is gone nothing else can be read or pressed. Nobody asked for it: close it.
async fn close_tip(
    ctx: &PlannerContext<'_>,
    activity: String,
    elements: Vec<ElementNode>,
) -> (String, Vec<ElementNode>) {
    if ctx.mode != AssistantMode::Act || !ctx.device.shows_tip() {
        return (activity, elements);
    }
    log::info!("assistant: closing a hint that covers the page");
    let seq = ctx.device.frame_seq();
    let key = "BACK".to_owned();
    ctx.device.execute(AssistantCmd::PressKey { key }).await;
    ctx.device.wait_screen_change(seq).await;
    let (now, page) = ctx.device.read_activity_and_elements().await;
    if page.is_empty() {
        (activity, elements)
    } else {
        (now, page)
    }
}

fn integer(word: &str) -> Option<u32> {
    const NAMES: [&str; 13] = [
        "zero", "one", "two", "three", "four", "five", "six", "seven", "eight", "nine", "ten",
        "eleven", "twelve",
    ];
    let named = NAMES.iter().position(|name| *name == word);
    word.parse().ok().or(named.map(|index| index as u32))
}

/// The number in "tap 7", "number seven" or just "7".
fn spoken_number(task: &str) -> Option<u32> {
    let task = task.to_lowercase();
    let mut words = task
        .split(|c: char| !c.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .skip_while(|word| {
            ["tap", "press", "click", "open", "on", "number", "item"].contains(word)
        });
    let word = words.next()?;
    if words.next().is_some() {
        return None;
    }
    integer(word)
}

/// A calculation is not a number to find on screen. Only answer a complete,
/// unambiguous two-operand question here, never text embedded in another task.
fn calculation(task: &str) -> Option<String> {
    let task = task.trim_end_matches(['?', '.', '!']).to_ascii_lowercase();
    let question = ["what is ", "what's ", "what’s ", "how much is "]
        .into_iter()
        .find_map(|prefix| task.strip_prefix(prefix))?;
    let expr = question
        .replace(" plus ", "+")
        .replace(" minus ", "-")
        .replace(" times ", "*")
        .replace(" divided by ", "/");
    let at = expr.find(['+', '-', '*', '×', '/', '÷'])?;
    let (left, rest) = expr.split_at(at);
    let mut rest = rest.chars();
    let op = rest.next()?;
    let a = i64::from(integer(left.trim())?);
    let b = i64::from(integer(rest.as_str().trim())?);
    let result = match op {
        '+' => a + b,
        '-' => a - b,
        '*' | '×' => a.checked_mul(b)?,
        '/' | '÷' if b != 0 && a % b == 0 => a / b,
        _ => return None,
    };
    Some(result.to_string())
}

/// Why a task ended.
enum End {
    Done,
    /// The model answered in plain words.
    Answered,
    Paused,
    Stopped(String),
    Error(String),
}

/// What one model turn led to.
enum Turn {
    Next,
    End(End),
}

/// One task in progress.
struct Run {
    task: String,
    /// The task with its changing parts replaced, for action memory.
    goal: (String, Vec<String>),
    started: Instant,
    /// Everything done so far, in words.
    actions: Vec<String>,
    /// Native GUI-VLM `Action:` notes, fed back in `Previous actions:`.
    gui_steps: Vec<String>,
    /// Consecutive unparseable `<tool_call>` replies in native GUI mode.
    gui_parse_retries: u32,
    /// What the model should know about its last turn.
    feedback: String,
    /// Learned steps already used, so none runs twice in a task.
    replayed: HashSet<String>,
    /// What went wrong last.
    problem: String,
    /// The model had to start again.
    restarted: bool,
    /// How often the model was asked.
    questions: u32,
    /// How many of its replies did not work out.
    troubles: u32,
    /// Time spent reading the screen.
    looking: Duration,
    /// The page of the newest question.
    page: String,
    /// How often each reply was given to the same page.
    replies: HashMap<(String, String), u32>,
}

impl Run {
    /// Where the time went, in words the user can read or send.
    fn timing(&self, first_step: Option<Duration>) -> String {
        let seconds = |time: Duration| format!("{:.1} s", time.as_secs_f32());
        let mut parts = Vec::new();
        if let Some(time) = first_step {
            parts.push(format!("first step after {}", seconds(time)));
        }
        parts.push(format!("finished in {}", seconds(self.started.elapsed())));
        parts.push(match self.questions {
            0 => "no model needed".to_owned(),
            1 => "1 question to the model".to_owned(),
            questions => format!("{questions} questions to the model"),
        });
        parts.push(format!(
            "reading the screen {} ms",
            self.looking.as_millis()
        ));
        parts.join(" · ")
    }

    async fn turns(
        &mut self,
        ctx: &PlannerContext<'_>,
        state: &mut PlannerState,
        on_event: &mut (dyn FnMut(PlannerEvent) + Send),
    ) -> End {
        if state.on_phone() && !ctx.cancel.is_cancelled() {
            if let Some(answer) = calculation(&self.task) {
                state.record_exchange(&self.task, &answer);
                on_event(PlannerEvent::Reply(answer));
                return End::Answered;
            }
        }
        for turn in 1..=max_turns(ctx.mode) {
            if ctx.cancel.is_cancelled() {
                return End::Paused;
            }
            let drawing = self.actions.iter().any(|step| step == DREW);
            if self.started.elapsed() > if drawing { DRAWING_CAP } else { WALL_CAP } {
                return End::Stopped("wall-clock limit reached".to_owned());
            }
            if let Turn::End(end) = self.turn(turn, ctx, state, on_event).await {
                return end;
            }
        }
        End::Stopped("turn limit reached".to_owned())
    }

    async fn turn(
        &mut self,
        turn: u32,
        ctx: &PlannerContext<'_>,
        state: &mut PlannerState,
        on_event: &mut (dyn FnMut(PlannerEvent) + Send),
    ) -> Turn {
        let began = Instant::now();
        let mut route = state.screen.clone();
        route.direct &= ctx.device.accepts_vision();
        let native_gui = route.local && route.native_gui && route.direct;
        // Pixels already in hand, taken after the last action.
        let ready = ctx.screen_frame().filter(|frame| {
            frame.seq > state.last_action_seq && frame.captured_at.elapsed() <= FAST_FRAME_FRESH
        });
        // Questions about the screen can start from a ready picture alone.
        let image_only = route.direct
            && !route.local
            && !route.sparing
            && ctx.mode == AssistantMode::Guide
            && !state.show_numbers
            && ready.is_some();
        // Cloud vision models and native screenshot-coordinate GUI models always
        // need a screenshot on every turn, so fetch it alongside the UI tree.
        let eager = route.direct && (!route.local || native_gui) && !route.sparing;
        let controls = async {
            if image_only {
                (String::new(), Vec::new())
            } else {
                ctx.device.read_activity_and_elements().await
            }
        };
        let picture = async {
            match ready {
                Some(frame) => Some(frame),
                None if eager => ctx.fresh_screen_frame(state.last_action_seq).await,
                None => None,
            }
        };
        let ((activity, elements), mut frame) = tokio::join!(controls, picture);
        let (activity, elements) = if elements.is_empty() && !image_only && state.on_phone() {
            let opened = self
                .actions
                .last()
                .is_some_and(|step| step.starts_with("Ran open"));
            let content = wait_for_content(ctx, state, activity, opened).await;
            // The parallel screenshot can predate the app's first controls.
            if native_gui && opened {
                state.last_action_seq = state.last_action_seq.max(ctx.device.frame_seq());
                frame = None;
            }
            content
        } else {
            close_tip(ctx, activity, elements).await
        };
        self.looking += began.elapsed();
        if ctx.cancel.is_cancelled() {
            return Turn::End(End::Paused);
        }
        if let Some(app) = activity.strip_prefix(LOCKED) {
            if !self.actions.is_empty() {
                // Up to here it was done. The user goes on alone.
                let reason = HandsError::Locked(app.to_owned()).to_string();
                return Turn::End(End::Stopped(reason));
            }
        }
        let own_sheet = activity == OWN_SHEET;
        let is_empty = own_sheet && ctx.device.has_own_screen();
        if is_empty {
            self.feedback
                .push_str("No app is open on your screen. Open one first.\n");
        }
        // "Back" and "home" may lead here too.
        let by_key = self
            .actions
            .last()
            .is_some_and(|step| step.starts_with("Ran key"));
        if own_sheet && !is_empty && state.left && !by_key {
            let reason = "You came back to Mesa, so I stopped.".to_owned();
            return Turn::End(End::Stopped(reason));
        }
        state.left |= !own_sheet && !activity.is_empty();
        state.see(&activity, elements);
        let (width, height) = ctx.size();
        if let Some(end) = self.direct(turn, ctx, state, on_event).await {
            return end;
        }
        if !native_gui {
            if let Some(end) = self.reached(ctx, state, on_event) {
                return Turn::End(end);
            }
            if let Some(turn) = self.replay(ctx, state, on_event).await {
                return turn;
            }
        }
        if state.show_numbers {
            let badges = som_overlay_items(state.grounder.elements(), width, height);
            if !badges.is_empty() {
                on_event(PlannerEvent::Draw(badges));
            }
        }

        // Native GUI-VLMs need a clean screenshot on every turn; other on-phone
        // models work from the control list and only take a picture when needed.
        let zoom = state.pending_zoom.take();
        let wants_picture = if native_gui {
            true
        } else {
            !own_sheet
                && (eager
                    || zoom.is_some()
                    || state.grounder.elements().is_empty()
                    || asks_for_visual(&self.task))
        };
        if !wants_picture {
            frame = None;
        } else if frame.is_none() {
            frame = ctx.fresh_screen_frame(state.last_action_seq).await;
        }
        let seen = if frame.is_some() {
            if native_gui {
                route.observe_raw(frame, NATIVE_GUI_EDGE).await
            } else {
                route
                    .observe_som(
                        frame,
                        state.grounder.elements(),
                        width,
                        height,
                        zoom,
                        &self.task,
                        &ctx.cancel,
                    )
                    .await
            }
        } else {
            Observation::default()
        };
        if ctx.cancel.is_cancelled() {
            return Turn::End(End::Paused);
        }
        if seen.reader_failed {
            state.screen.reader = None;
            on_event(PlannerEvent::Notice(
                "Local vision unavailable. Using screen colors and controls for this session."
                    .into(),
            ));
        }
        let picture = seen.frame;
        let had_picture = picture.is_some();
        if native_gui {
            if !had_picture {
                return Turn::End(End::Stopped(
                    "No fresh screenshot available for the next GUI action.".into(),
                ));
            }
            let prompt = self.native_gui_prompt(ctx, state, own_sheet);
            log::info!(
                "assistant: turn {turn} native_gui=true items={} picture={had_picture} prompt_chars={} screen_ms={}",
                state.grounder.elements().len(),
                prompt.system.len() + prompt.user.len(),
                began.elapsed().as_millis()
            );
            self.feedback.clear();
            self.questions += 1;
            state.pictured |= had_picture;
            self.page = state.compact(ctx).text;
            return self
                .turn_native_gui(turn, ctx, state, prompt, picture, on_event)
                .await;
        }
        let prompt = self.prompt(
            turn,
            ctx,
            state,
            route.direct,
            picture.as_ref(),
            &seen.description,
        );
        log::info!(
            "assistant: turn {turn} items={} picture={had_picture} prompt_chars={} screen_ms={}",
            state.grounder.elements().len(),
            prompt.system.len() + prompt.user.len(),
            began.elapsed().as_millis()
        );
        self.feedback.clear();

        let asked = Instant::now();
        self.questions += 1;
        state.pictured |= had_picture;
        self.page = state.compact(ctx).text;
        let retry = picture.clone();
        let early = match &picture {
            None => state.ahead.take_reply(&prompt.user),
            Some(_) => None,
        };
        let was_early = early.is_some();
        let mut answer = self.ask(ctx, state, prompt, picture, early, on_event).await;
        // Retry in words only when the provider plainly rejected the picture and
        // nothing has been done yet (never on 401/403/429/5xx).
        if let Err(err) = &answer.reply {
            if had_picture
                && answer.batch.commands == 0
                && state.supports_vision()
                && looks_like_image_rejection(err)
            {
                state.disable_vision();
                on_event(PlannerEvent::Notice(
                    "Image rejected. Using the UI tree and descriptions.".to_owned(),
                ));
                if image_only {
                    let (app, nodes) = ctx.device.read_activity_and_elements().await;
                    state.see(&app, nodes);
                }
                let words = state.screen.observe(retry, &self.task, &ctx.cancel).await;
                if words.reader_failed {
                    state.screen.reader = None;
                }
                let prompt = self.prompt(turn, ctx, state, false, None, &words.description);
                answer = self.ask(ctx, state, prompt, None, None, on_event).await;
            }
        }
        log::info!(
            "assistant: turn {turn} steps={} reply_ms={} prepared={was_early}",
            answer.batch.commands,
            asked.elapsed().as_millis()
        );
        self.conclude(turn, ctx, state, answer, on_event)
    }

    /// Buttons send a step such as `/key back`, and with numbers on the screen
    /// "tap 7" is one too. Neither needs a model.
    async fn direct(
        &mut self,
        turn: u32,
        ctx: &PlannerContext<'_>,
        state: &mut PlannerState,
        on_event: &mut (dyn FnMut(PlannerEvent) + Send),
    ) -> Option<Turn> {
        if turn > 1 || ctx.mode != AssistantMode::Act {
            return None;
        }
        // Resolve an explicit first app through Pilot, with the same safety
        // checks as a model-issued open. Plan the rest on the next screen.
        let activity = state.grounder.last_activity();
        let launch =
            (state.native_gui() && ctx.device.accepts_vision() && !activity.starts_with(LOCKED))
                .then(|| compact::initial_launch(&self.task, activity))
                .flatten();
        let line = match self.task.strip_prefix('/') {
            None if launch.is_some() => format!("open {}", launch?),
            Some(step) => step.to_owned(),
            None => {
                let number = spoken_number(&self.task).filter(|_| state.show_numbers)?;
                state.grounder.by_index(number)?;
                format!("tap #{number}")
            }
        };
        match Batch::single(ctx, state, &self.task, &line, on_event).await {
            TurnResult::Denied => Some(Turn::End(denied())),
            TurnResult::Continue { completed, issues } if completed.is_empty() => {
                let reason = match issues.trim() {
                    "" => format!("Mesa cannot run {line:?}"),
                    issues => issues.to_owned(),
                };
                Some(Turn::End(End::Stopped(reason)))
            }
            TurnResult::Continue { completed, .. } if launch.is_some() => {
                self.actions.extend(completed);
                self.feedback.clear();
                self.gui_steps.push(format!("Open {}.", launch?));
                Some(Turn::Next)
            }
            // Going back may well change nothing. The button was still pressed.
            _ => Some(Turn::End(End::Done)),
        }
    }

    fn native_gui_prompt(
        &self,
        ctx: &PlannerContext<'_>,
        state: &PlannerState,
        own_sheet: bool,
    ) -> PlannerPrompt {
        let can_act = ctx.mode != AssistantMode::Guide;
        let earlier = state.earlier_for(&self.task);
        let user = gui_owl::user_prompt(
            &self.task,
            &self.gui_steps,
            &earlier,
            &self.feedback,
            can_act,
            own_sheet,
        );
        PlannerPrompt {
            system: gui_owl::SYSTEM_PROMPT.to_owned(),
            history: Vec::new(),
            user,
            grammar: None,
            careful: true,
        }
    }

    async fn turn_native_gui(
        &mut self,
        turn: u32,
        ctx: &PlannerContext<'_>,
        state: &mut PlannerState,
        prompt: PlannerPrompt,
        picture: Option<ScreenFrame>,
        on_event: &mut (dyn FnMut(PlannerEvent) + Send),
    ) -> Turn {
        let asked = Instant::now();
        let had_picture = picture.is_some();
        let mut raw = String::new();
        let reply_res = {
            let mut on_delta = |chunk: &str| raw.push_str(chunk);
            ctx.model
                .stream_structured(prompt, picture, &mut on_delta)
                .await
        };
        if ctx.cancel.is_cancelled() {
            return Turn::End(End::Paused);
        }
        if let Err(err) = reply_res {
            if had_picture && state.supports_vision() && looks_like_image_rejection(&err) {
                state.disable_vision();
                on_event(PlannerEvent::Notice(
                    "Image rejected. Switching to the UI tree.".to_owned(),
                ));
                return Turn::Next;
            }
            if err.contains(crate::local_llm::STOPPED) && !self.restarted {
                log::warn!("assistant: the model was stopped, asking it again");
                self.restarted = true;
                return Turn::Next;
            }
            return Turn::End(End::Error(format!("model error: {err}")));
        }

        let (width, height) = ctx.size();
        let parsed = match gui_owl::parse_reply(&raw, width, height) {
            Ok(parsed) => {
                self.gui_parse_retries = 0;
                parsed
            }
            Err(err) => {
                log::info!(
                    "assistant: turn {turn} native_gui parse_err={err} reply_ms={}",
                    asked.elapsed().as_millis()
                );
                if ctx.mode == AssistantMode::Guide
                    && !raw.contains("<tool_call>")
                    && !raw.trim().is_empty()
                {
                    let reply = raw.trim().to_owned();
                    on_event(PlannerEvent::Reply(reply.clone()));
                    state.record_exchange(&self.task, &reply);
                    return Turn::End(End::Answered);
                }
                if self.gui_parse_retries < MAX_GUI_PARSE_RETRIES {
                    self.gui_parse_retries += 1;
                    self.feedback.push_str(gui_owl::FORMAT_RETRY_HINT);
                    self.feedback.push('\n');
                    return Turn::Next;
                }
                return Turn::End(End::Stopped(format!("Could not parse GUI action: {err}")));
            }
        };

        if let Some(reason) = parsed.stop_reason {
            return Turn::End(End::Stopped(reason));
        }
        // Minor coordinate jitter is not a new strategy on the same launcher page.
        let launcher_swipe = ctx.mode == AssistantMode::Act
            && compact::app_name(state.grounder.last_activity()) == "home screen"
            && matches!(
                parsed.commands.as_slice(),
                [AssistantCmd::Swipe { .. } | AssistantCmd::Scroll { .. }]
            );
        if launcher_swipe {
            if let Some(app) = compact::missing_launch(&self.task, &state.visited_apps) {
                let reason = format!("Use action=\"open\" with text=\"{app}\" instead of swiping through the launcher.");
                if let Some(end) = self.repeated(state, &["launcher swipe".into()]) {
                    return Turn::End(end);
                }
                self.problem.clone_from(&reason);
                self.feedback.push_str(&reason);
                return Turn::Next;
            }
        }
        let mut batch = Batch::for_task(&self.task);
        batch.before.clone_from(&self.actions);
        let result = batch.run_cmds(ctx, state, parsed.commands, on_event).await;
        log::info!(
            "assistant: turn {turn} native_gui steps={} reply_ms={} action={:?}",
            batch.commands,
            asked.elapsed().as_millis(),
            parsed.action_note
        );
        if !parsed.action_note.is_empty()
            && matches!(&result, TurnResult::Continue { completed, .. } if !completed.is_empty())
        {
            let mut step = parsed.action_note;
            if batch.no_change {
                step.push_str(" (no visible screen change)");
            }
            self.gui_steps.push(step);
        }
        let answer = Answer {
            batch,
            result,
            reply: Ok(raw),
        };
        self.conclude(turn, ctx, state, answer, on_event)
    }

    /// Finish as soon as the page shows that the task is done.
    fn reached(
        &self,
        ctx: &PlannerContext<'_>,
        state: &mut PlannerState,
        on_event: &mut (dyn FnMut(PlannerEvent) + Send),
    ) -> Option<End> {
        if !state.uses_compact() || ctx.mode != AssistantMode::Act {
            return None;
        }
        let pressed = self.actions.last().and_then(|step| {
            let label = step
                .strip_prefix("Ran tap \"")
                .or_else(|| step.strip_prefix("Ran play video \""))?
                .strip_suffix("\".")?;
            (!self.feedback.contains("did not change")).then_some(label)
        });
        let page = state.compact(ctx);
        let summary = compact::reached(&self.task, &page, pressed, &self.actions)?;
        on_event(PlannerEvent::Done(summary.clone()));
        state.record_exchange(&self.task, &summary);
        Some(End::Done)
    }

    /// Before spending a model turn, use a step learned from an earlier success
    /// if its exact control is on the screen.
    async fn replay(
        &mut self,
        ctx: &PlannerContext<'_>,
        state: &mut PlannerState,
        on_event: &mut (dyn FnMut(PlannerEvent) + Send),
    ) -> Option<Turn> {
        let (goal, params) = &self.goal;
        let (package, signature) = state.current_screen.clone();
        if ctx.mode != AssistantMode::Act
            || !state.action_memory_enabled
            || goal.is_empty()
            || package.is_empty()
        {
            return None;
        }
        let store = state.memory.clone()?;
        let known: Vec<ActionEdge> = store
            .find_edges(package, signature)
            .await
            .into_iter()
            .filter(|edge| !self.replayed.contains(&edge.id))
            .collect();
        let (width, height) = ctx.size();
        let (edge, cmd) = memory::match_action_edge(
            &known,
            goal,
            state.grounder.elements(),
            params,
            width,
            height,
        )?;
        let id = edge.id.clone();
        self.replayed.insert(id.clone());
        // A replayed step is already known; do not learn it again.
        let saved = state.memory.take();
        let step = cmd.to_canonical();
        let result = Batch::single(ctx, state, &self.task, &step, on_event).await;
        state.memory = saved;
        match result {
            TurnResult::Denied => Some(Turn::End(denied())),
            TurnResult::Done(summary) => {
                store.bump_edge(id, mesa_core::now_ms() as i64).await;
                state.record_exchange(&self.task, &summary);
                Some(Turn::End(End::Done))
            }
            TurnResult::Continue { completed, issues }
                if !completed.is_empty() && issues.is_empty() =>
            {
                store.bump_edge(id, mesa_core::now_ms() as i64).await;
                if self.actions.is_empty() && compact::was_everything(&self.task, &step) {
                    state.record_exchange(&self.task, &completed[0]);
                    return Some(Turn::End(End::Done));
                }
                if !state.on_phone() {
                    self.feedback
                        .push_str(&format!("Replayed learned step: {}\n", completed.join(" ")));
                }
                self.actions.extend(completed);
                Some(Turn::Next)
            }
            TurnResult::Continue { .. } => {
                // It no longer works. Forget it and ask the model right away.
                store.delete_edge(id).await;
                let (activity, elements) = ctx.device.read_activity_and_elements().await;
                if !elements.is_empty() {
                    state.see(&activity, elements);
                }
                None
            }
        }
    }

    fn prompt(
        &self,
        turn: u32,
        ctx: &PlannerContext<'_>,
        state: &PlannerState,
        vision: bool,
        picture: Option<&ScreenFrame>,
        description: &str,
    ) -> PlannerPrompt {
        if state.on_phone() {
            let can_act = ctx.mode != AssistantMode::Guide;
            let screen = state.compact(ctx);
            let remembered = if state.noted.is_empty() {
                String::new()
            } else {
                format!("Remembered: {}", state.noted.join(" | "))
            };
            let mut progress = String::new();
            for part in [
                description,
                &self.done_so_far(),
                &remembered,
                self.feedback.trim(),
            ] {
                if !part.trim().is_empty() {
                    progress.push_str(part.trim());
                    progress.push('\n');
                }
            }
            let earlier = state.earlier_for(&self.task);
            return on_phone_prompt(can_act, &screen, &earlier, &self.task, &progress);
        }
        let activity = state.grounder.last_activity();
        let mut screen = describe_screen(&state.grounder, activity, picture);
        if vision && picture.is_none() {
            screen.push_str("No image available. Use only the current Android controls.\n");
        }
        if !description.is_empty() {
            screen.push_str(description);
            screen.push('\n');
        }
        // Without its own earlier steps, a model starts over again and again.
        let feedback = match self.done_so_far().as_str() {
            "" => self.feedback.clone(),
            done => format!(
                "Steps you already did for this task: {}\n{}",
                done.trim_start_matches("Done: "),
                self.feedback
            ),
        };
        PlannerPrompt {
            careful: self.troubles >= TROUBLES || asks_to_draw(&self.task),
            ..build_structured_prompt(
                ctx,
                turn,
                &screen,
                vision,
                &feedback,
                std::slice::from_ref(&self.task),
                state.history(),
            )
        }
    }

    fn done_so_far(&self) -> String {
        if self.actions.is_empty() {
            return String::new();
        }
        let steps: Vec<&str> = self
            .actions
            .iter()
            .map(|step| step.trim_start_matches("Ran ").trim_end_matches('.'))
            .collect();
        // The newest steps say most about a long task.
        let steps = &steps[steps.len().saturating_sub(MAX_STEPS_TOLD)..];
        format!("Done: {}.", steps.join(", "))
    }

    /// The newest steps in words for the user.
    fn last_steps(&self) -> String {
        const TOLD: usize = 3;
        let from = self.actions.len().saturating_sub(TOLD);
        let steps = self.actions[from..].iter().filter_map(|step| {
            let step = step.trim_start_matches("Ran ").trim_end_matches('.');
            let words = match step.split_once("\" into \"") {
                Some((typed, _)) => in_words(&format!("{typed}\"")),
                None => in_words(step),
            }?;
            let mut letters = words.chars();
            let first = letters.next()?.to_lowercase();
            Some(first.chain(letters).collect::<String>())
        });
        steps.collect::<Vec<_>>().join(", ")
    }

    /// Stream one reply and run its steps as they arrive. An `early` reply was
    /// written while the user was still speaking.
    async fn ask(
        &self,
        ctx: &PlannerContext<'_>,
        state: &mut PlannerState,
        prompt: PlannerPrompt,
        picture: Option<ScreenFrame>,
        early: Option<String>,
        on_event: &mut (dyn FnMut(PlannerEvent) + Send),
    ) -> Answer {
        let (tx, mut lines) = mpsc::unbounded_channel();
        let mut batch = Batch::for_task(&self.task);
        batch.before.clone_from(&self.actions);
        let read = async move {
            let mut reader = Reader::new(tx);
            let result = {
                let mut on_delta = |chunk: &str| reader.push(chunk);
                match early {
                    Some(text) => {
                        on_delta(&text);
                        Ok(())
                    }
                    None => {
                        ctx.model
                            .stream_structured(prompt, picture, &mut on_delta)
                            .await
                    }
                }
            };
            reader.finish(result)
        };
        let mut reply = None;
        let result = {
            let act = batch.run(ctx, state, &mut lines, on_event);
            tokio::pin!(read);
            tokio::pin!(act);
            loop {
                tokio::select! {
                    biased;
                    done = &mut read, if reply.is_none() => reply = Some(done),
                    // A finished or failed plan ends the reply early.
                    result = &mut act => break result,
                }
            }
        };
        Answer {
            batch,
            result,
            reply: reply.unwrap_or_else(|| Ok(String::new())),
        }
    }

    fn conclude(
        &mut self,
        turn: u32,
        ctx: &PlannerContext<'_>,
        state: &mut PlannerState,
        answer: Answer,
        on_event: &mut (dyn FnMut(PlannerEvent) + Send),
    ) -> Turn {
        let Answer {
            batch,
            result,
            reply,
        } = answer;
        if ctx.cancel.is_cancelled() {
            return Turn::End(End::Paused);
        }
        let finished = matches!(result, TurnResult::Done(_) | TurnResult::Denied);
        let words = match reply {
            Ok(words) => words,
            // The steps already ended the task; a late error changes nothing.
            Err(_) if finished => String::new(),
            Err(err) if batch.commands > 0 => {
                return Turn::End(End::Error(format!(
                    "Reply interrupted after an action. Check the screen before retrying. ({err})"
                )));
            }
            // Android stops the engine when other apps need its memory. Nothing was done
            // yet, so it can start again and be asked once more.
            Err(err) if err.contains(crate::local_llm::STOPPED) && !self.restarted => {
                log::warn!("assistant: the model was stopped, asking it again");
                self.restarted = true;
                return Turn::Next;
            }
            Err(err) => return Turn::End(End::Error(format!("model error: {err}"))),
        };
        // No command at all means a plain answer: show it and stop here instead
        // of looping. The one exception is a false "plan mode" refusal.
        if batch.commands == 0 {
            if ctx.mode == AssistantMode::Act
                && turn == 1
                && self.actions.is_empty()
                && looks_like_plan_mode_refusal(&words)
            {
                self.feedback.push_str(
                    "Act mode is ON and Plan mode is OFF. Mesa executes the phone action lines \
                     you print. Output the exact command lines (such as `open <app>`, `key back`, \
                     `tap #N`, or `done \"...\"`) right now.\n",
                );
                return Turn::Next;
            }
            if !words.is_empty() {
                on_event(PlannerEvent::Reply(words.clone()));
            }
            state.record_exchange(&self.task, &words);
            return Turn::End(End::Answered);
        }
        match result {
            TurnResult::Done(summary) => {
                let recorded = match (self.actions.is_empty(), summary.trim().is_empty()) {
                    (true, _) => summary,
                    // The steps would only tempt a small model to repeat them.
                    (false, false) if state.on_phone() => summary,
                    (false, true) => self.actions.join(" "),
                    (false, false) => format!("{summary} ({})", self.actions.join(" ")),
                };
                state.record_exchange(&self.task, &recorded);
                Turn::End(End::Done)
            }
            TurnResult::Denied => Turn::End(denied()),
            TurnResult::Continue { completed, issues } => {
                if !state.native_gui() {
                    if let ([step], [_]) = (&batch.lines[..], &completed[..]) {
                        if self.questions == 1 && compact::was_everything(&self.task, step) {
                            // Nothing on the screen shows that it is set.
                            if let Some(clock) = clock::of_step(step) {
                                on_event(PlannerEvent::Done(clock.done()));
                            }
                            state.record_exchange(&self.task, &completed[0]);
                            return Turn::End(End::Done);
                        }
                    }
                    if let ([step], Some(problem)) = (&batch.lines[..], not_installed(&issues)) {
                        // Nothing else can open it, and looking for its name would only lead
                        // somewhere else.
                        if self.actions.is_empty() && compact::was_everything(&self.task, step) {
                            on_event(PlannerEvent::Done(problem.to_owned()));
                            state.record_exchange(&self.task, problem);
                            return Turn::End(End::Done);
                        }
                    }
                }
                if !issues.trim().is_empty() {
                    issues.trim().clone_into(&mut self.problem);
                }
                if let Some(stuck) = self.repeated(state, &batch.lines) {
                    return Turn::End(stuck);
                }
                self.actions.extend(completed);
                self.troubles += u32::from(!issues.trim().is_empty());
                self.feedback.push_str(&issues);
                Turn::Next
            }
        }
    }

    /// Stop a model that keeps writing the same steps.
    fn repeated(&mut self, state: &mut PlannerState, lines: &[String]) -> Option<End> {
        let key = lines.join("\n");
        if key.is_empty() {
            return None;
        }
        // The same step on a page that moved on, such as scrolling, is progress. Going
        // back and forth between two steps is not.
        let given = self.replies.entry((self.page.clone(), key.clone()));
        state.streak = *given.and_modify(|times| *times += 1).or_insert(0);
        state.last_turn = key;
        // `streak` counts repeats of an earlier turn, so add the first one.
        let identical = state.streak + 1;
        if identical >= STREAK_STOP {
            let steps = self.last_steps();
            let reason = if !steps.is_empty() {
                format!("I got stuck before it was done. My last steps: {steps}.")
            } else if self.problem.is_empty() {
                "I got stuck, and nothing is done yet.".to_owned()
            } else {
                format!("It did not work. {}", self.problem)
            };
            return Some(End::Stopped(reason));
        }
        if identical >= STREAK_WARN {
            self.troubles += 1;
            self.feedback
                .push_str("You repeated the same action; try a different approach.\n");
        }
        None
    }

    /// Store the steps of a finished task.
    async fn remember(&self, state: &mut PlannerState) {
        let learned = std::mem::take(&mut state.learned);
        if let Some(store) = state.memory.clone() {
            for edge in learned {
                store.record_edge(edge).await;
            }
        }
    }
}

/// One reply, and what running it led to.
struct Answer {
    batch: Batch,
    result: TurnResult,
    /// The reply as plain words, or why it broke off.
    reply: Result<String, String>,
}

/// "App 'Facebook' is not installed.", if that is what went wrong.
fn not_installed(issues: &str) -> Option<&str> {
    let (_, reason) = issues.trim().split_once(" failed: ")?;
    (reason.starts_with("App '") && reason.ends_with("is not installed.")).then_some(reason)
}

fn denied() -> End {
    End::Stopped("You did not approve this step, so I stopped.".to_owned())
}

/// Detect false "plan mode is still on" refusals so Act mode can retry once
/// instead of accepting a refusal as a finished answer.
fn looks_like_plan_mode_refusal(words: &str) -> bool {
    let lower = words.to_ascii_lowercase();
    lower.contains("plan mode")
        && [
            "still on",
            "active",
            "haven't touched",
            "cannot ",
            "can't ",
            "read-only",
        ]
        .iter()
        .any(|sign| lower.contains(sign))
}

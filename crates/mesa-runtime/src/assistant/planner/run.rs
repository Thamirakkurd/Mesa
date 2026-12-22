//! One task from start to finish: read the screen, ask the model, run its steps.

use std::collections::HashSet;
use std::time::{Duration, Instant};

use mesa_core::assistant::{compact, memory, plain, ActionEdge, ElementNode};
use mesa_proto::{AssistantMode, AssistantStatus};
use tokio::sync::mpsc;

use super::ahead::on_phone_prompt;
use super::annotate::som_overlay_items;
use super::batch::{Batch, TurnResult};
use super::prompt::{
    asks_for_visual, build_structured_prompt, describe_screen, looks_like_image_rejection,
};
use super::reply::Reader;
use super::{
    max_turns, PlannerContext, PlannerEvent, PlannerPrompt, PlannerState, RunOutcome,
    FAST_FRAME_FRESH, OWN_SHEET, STREAK_STOP, STREAK_WARN, WALL_CAP,
};
use crate::assistant::frame_ring::ScreenFrame;
use crate::assistant::screen::Observation;

/// How long an app that lists nothing yet may take.
const CONTENT_TIMEOUT: Duration = Duration::from_millis(2500);
/// How long a pressed switch may take to move.
const SWITCH_TIMEOUT: Duration = Duration::from_millis(1500);
/// Pause between two looks while waiting.
const CONTENT_PAUSE: Duration = Duration::from_millis(100);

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
    let mut run = Run {
        asked: task.to_owned(),
        task: task.to_owned(),
        goal: memory::normalize_goal_template(task),
        started: Instant::now(),
        actions: Vec::new(),
        feedback: String::new(),
        replayed: HashSet::new(),
        questions: 0,
        page_opened: false,
        switch: Switch::Untouched,
        cut_at: 0,
        looking: Duration::ZERO,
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

/// The number in "tap 7", "number seven" or just "7".
fn spoken_number(task: &str) -> Option<u32> {
    const NAMES: [&str; 13] = [
        "zero", "one", "two", "three", "four", "five", "six", "seven", "eight", "nine", "ten",
        "eleven", "twelve",
    ];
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
    let named = NAMES.iter().position(|name| *name == word);
    word.parse().ok().or(named.map(|index| index as u32))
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

/// The switch of a task such as "turn on Bluetooth".
#[derive(PartialEq, Eq)]
enum Switch {
    Untouched,
    Pressed,
    /// Pressing it was not enough.
    LeftToModel,
}

/// One task in progress.
struct Run {
    /// The task as the user gave it.
    asked: String,
    /// What is left of it, after steps that needed no model.
    task: String,
    /// The task with its changing parts replaced, for action memory.
    goal: (String, Vec<String>),
    started: Instant,
    /// Everything done so far, in words.
    actions: Vec<String>,
    /// What the model should know about its last turn.
    feedback: String,
    /// Learned steps already used, so none runs twice in a task.
    replayed: HashSet<String>,
    /// How often the model was asked.
    questions: u32,
    /// The settings page for the wanted switch was already opened.
    page_opened: bool,
    /// What happened to the wanted switch.
    switch: Switch,
    /// How many of `actions` belong to parts of the task that are finished.
    cut_at: usize,
    /// Time spent reading the screen.
    looking: Duration,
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
        for turn in 1..=max_turns(ctx.mode) {
            if ctx.cancel.is_cancelled() {
                return End::Paused;
            }
            if self.started.elapsed() > WALL_CAP {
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
        // Pixels already in hand, taken after the last action.
        let ready = ctx.screen_frame().filter(|frame| {
            frame.seq > state.last_action_seq && frame.captured_at.elapsed() <= FAST_FRAME_FRESH
        });
        // Questions about the screen can start from a ready picture alone.
        let image_only = route.direct
            && !route.local
            && ctx.mode == AssistantMode::Guide
            && !state.show_numbers
            && ready.is_some();
        // A cloud vision model always gets a picture, so fetch it alongside, unless this
        // looks like something that needs no model.
        let pictured = route.direct && !route.local;
        let eager = pictured && !(ctx.mode == AssistantMode::Act && self.is_plain());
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
            self.wait_for_content(ctx, state, activity).await
        } else {
            (activity, elements)
        };
        self.looking += began.elapsed();
        if ctx.cancel.is_cancelled() {
            return Turn::End(End::Paused);
        }
        let own_sheet = activity == OWN_SHEET;
        state.see(&activity, elements);
        let (width, height) = ctx.size();
        if ctx.mode == AssistantMode::Act {
            if let Some(turn) = self.direct(ctx, state, on_event).await {
                return turn;
            }
        }
        if let Some(turn) = self.replay(ctx, state, on_event).await {
            return turn;
        }
        if state.show_numbers {
            let badges = som_overlay_items(state.grounder.elements(), width, height);
            if !badges.is_empty() {
                on_event(PlannerEvent::Draw(badges));
            }
        }

        // Everyone else works from the control list. A picture costs an
        // on-phone model seconds, so it is only taken when the list cannot answer.
        let zoom = state.pending_zoom.take();
        let wants_picture = !own_sheet
            && (pictured
                || zoom.is_some()
                || state.grounder.elements().is_empty()
                || asks_for_visual(&self.task));
        if !wants_picture {
            frame = None;
        } else if frame.is_none() {
            frame = ctx.fresh_screen_frame(state.last_action_seq).await;
        }
        let seen = if frame.is_some() {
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

    /// Whether the next step probably needs no model.
    fn is_plain(&self) -> bool {
        self.questions == 0
            && (self.task.starts_with('/')
                || plain::wish(&self.task).is_some()
                || plain::first_step(&self.task, &Default::default(), true).is_some())
    }

    /// An app that is still starting lists nothing yet, and a model asked too early only
    /// guesses.
    async fn wait_for_content(
        &mut self,
        ctx: &PlannerContext<'_>,
        state: &mut PlannerState,
        mut activity: String,
    ) -> (String, Vec<ElementNode>) {
        let began = Instant::now();
        while activity != OWN_SHEET
            && state.blank_app.as_ref() != Some(&activity)
            && began.elapsed() < CONTENT_TIMEOUT
            && !ctx.cancel.is_cancelled()
        {
            tokio::time::sleep(CONTENT_PAUSE).await;
            let (now, elements) = ctx.device.read_activity_and_elements().await;
            activity = now;
            if !elements.is_empty() {
                return (activity, elements);
            }
        }
        if activity != OWN_SHEET {
            state.blank_app = Some(activity.clone());
        }
        (activity, Vec::new())
    }

    /// Everything that needs no model: a button such as `/key back`, "tap 7" with numbers
    /// on the screen, and what [`plain`] is certain of.
    async fn direct(
        &mut self,
        ctx: &PlannerContext<'_>,
        state: &mut PlannerState,
        on_event: &mut (dyn FnMut(PlannerEvent) + Send),
    ) -> Option<Turn> {
        if self.questions == 0 {
            if let Some(turn) = self.button(ctx, state, on_event).await {
                return Some(turn);
            }
            let screen = state.compact(ctx);
            let at_home = screen.text.starts_with("Screen: home screen")
                || state.grounder.last_activity() == OWN_SHEET;
            if let Some(step) = plain::first_step(&self.task, &screen, at_home) {
                return match self.step(ctx, state, &step.command, on_event).await {
                    Ok(()) => match step.rest {
                        Some(rest) => {
                            self.task = rest;
                            self.cut_at = self.actions.len();
                            Some(Turn::Next)
                        }
                        None => Some(self.end(state, step.said, on_event)),
                    },
                    Err(turn) => turn,
                };
            }
        }
        self.grant(ctx, state, on_event).await
    }

    /// Run one step that is certain. `Err(None)` means that the model has to help.
    async fn step(
        &mut self,
        ctx: &PlannerContext<'_>,
        state: &mut PlannerState,
        command: &str,
        on_event: &mut (dyn FnMut(PlannerEvent) + Send),
    ) -> Result<(), Option<Turn>> {
        // A step that fails here is not the user's problem yet.
        let mut quiet = |event: PlannerEvent| {
            if !matches!(event, PlannerEvent::Notice(_)) {
                on_event(event);
            }
        };
        match Batch::single(ctx, state, &self.task, command, &mut quiet).await {
            TurnResult::Denied => Err(Some(Turn::End(denied(state, on_event)))),
            TurnResult::Continue { completed, issues } if completed.is_empty() => {
                self.feedback.push_str(&issues);
                Err(None)
            }
            TurnResult::Continue { completed, .. } => {
                self.actions.extend(completed);
                Ok(())
            }
            TurnResult::Done(_) => Ok(()),
        }
    }

    /// The task is finished. Tell the user, unless they can see it anyway.
    fn end(
        &self,
        state: &mut PlannerState,
        said: String,
        on_event: &mut (dyn FnMut(PlannerEvent) + Send),
    ) -> Turn {
        if said.is_empty() {
            state.record_exchange(&self.asked, &self.actions.join(" "));
        } else {
            state.record_exchange(&self.asked, &said);
            on_event(PlannerEvent::Done(said));
        }
        Turn::End(End::Done)
    }

    async fn button(
        &mut self,
        ctx: &PlannerContext<'_>,
        state: &mut PlannerState,
        on_event: &mut (dyn FnMut(PlannerEvent) + Send),
    ) -> Option<Turn> {
        let line = match self.task.strip_prefix('/') {
            Some(step) => step.to_owned(),
            None => {
                let number = spoken_number(&self.task).filter(|_| state.show_numbers)?;
                state.grounder.by_index(number)?;
                format!("tap #{number}")
            }
        };
        match Batch::single(ctx, state, &self.task, &line, on_event).await {
            TurnResult::Denied => Some(Turn::End(denied(state, on_event))),
            TurnResult::Continue { completed, issues } if completed.is_empty() => {
                let reason = match issues.trim() {
                    "" => format!("Mesa cannot run {line:?}"),
                    issues => issues.to_owned(),
                };
                Some(Turn::End(End::Stopped(reason)))
            }
            // Going back may well change nothing. The button was still pressed.
            _ => Some(Turn::End(End::Done)),
        }
    }

    /// "Turn on Bluetooth": press its switch, or open the page that has it. The turn
    /// after that looks whether it worked.
    async fn grant(
        &mut self,
        ctx: &PlannerContext<'_>,
        state: &mut PlannerState,
        on_event: &mut (dyn FnMut(PlannerEvent) + Send),
    ) -> Option<Turn> {
        let wish = plain::wish(&self.task)?;
        let mut screen = state.compact(ctx);
        // Some switches take a moment to move.
        let began = Instant::now();
        while self.switch == Switch::Pressed
            && wish.unmet(&screen).is_some()
            && began.elapsed() < SWITCH_TIMEOUT
        {
            tokio::time::sleep(CONTENT_PAUSE).await;
            let (activity, elements) = ctx.device.read_activity_and_elements().await;
            if ctx.cancel.is_cancelled() {
                return Some(Turn::End(End::Paused));
            }
            if !elements.is_empty() {
                state.see(&activity, elements);
                screen = state.compact(ctx);
            }
        }
        let command = match wish.switch(&screen) {
            Some(switch) if wish.unmet(&screen).is_none() => {
                return Some(self.end(state, wish.report(switch), on_event));
            }
            Some(_) if self.switch != Switch::Untouched => {
                self.switch = Switch::LeftToModel;
                return None;
            }
            Some(switch) => {
                self.switch = Switch::Pressed;
                format!("tap #{}", switch.index)
            }
            None => {
                let page = wish.page.filter(|_| !self.page_opened)?;
                self.page_opened = true;
                format!("open {page}")
            }
        };
        match self.step(ctx, state, &command, on_event).await {
            Ok(()) => Some(Turn::Next),
            Err(turn) => turn,
        }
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
            TurnResult::Denied => Some(Turn::End(denied(state, on_event))),
            TurnResult::Done(summary) => {
                store.bump_edge(id, mesa_core::now_ms() as i64).await;
                state.record_exchange(&self.asked, &summary);
                Some(Turn::End(End::Done))
            }
            TurnResult::Continue { completed, issues }
                if !completed.is_empty() && issues.is_empty() =>
            {
                store.bump_edge(id, mesa_core::now_ms() as i64).await;
                self.feedback
                    .push_str(&format!("Replayed learned step: {}\n", completed.join(" ")));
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
            let mut progress = String::new();
            for part in [description, &self.done_so_far(), self.feedback.trim()] {
                if !part.trim().is_empty() {
                    progress.push_str(part.trim());
                    progress.push('\n');
                }
            }
            return on_phone_prompt(can_act, &screen, &state.earlier(), &self.task, &progress);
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
        build_structured_prompt(
            ctx,
            turn,
            &screen,
            vision,
            &self.feedback,
            std::slice::from_ref(&self.task),
            state.history(),
        )
    }

    fn done_so_far(&self) -> String {
        let actions = &self.actions[self.cut_at..];
        if actions.is_empty() {
            return String::new();
        }
        let steps: Vec<&str> = actions
            .iter()
            .map(|step| step.trim_start_matches("Ran ").trim_end_matches('.'))
            .collect();
        format!("Done: {}.", steps.join(", "))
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
            state.record_exchange(&self.asked, &words);
            return Turn::End(End::Answered);
        }
        match result {
            TurnResult::Done(summary) => {
                let recorded = match (self.actions.is_empty(), summary.trim().is_empty()) {
                    (true, _) => summary,
                    (false, true) => self.actions.join(" "),
                    (false, false) => format!("{summary} ({})", self.actions.join(" ")),
                };
                state.record_exchange(&self.asked, &recorded);
                Turn::End(End::Done)
            }
            TurnResult::Denied => Turn::End(denied(state, on_event)),
            TurnResult::Continue { completed, issues } => {
                if let Some(stuck) = self.repeated(state, &batch.lines) {
                    return Turn::End(stuck);
                }
                if !completed.is_empty() {
                    if !state.on_phone() {
                        self.feedback.push_str(&format!(
                            "Completed in previous turn: {}\n",
                            completed.join(" ")
                        ));
                    }
                    self.actions.extend(completed);
                }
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
        state.streak = if key == state.last_turn {
            state.streak + 1
        } else {
            0
        };
        state.last_turn = key;
        // `streak` counts repeats of an earlier turn, so add the first one.
        let identical = state.streak + 1;
        if identical >= STREAK_STOP {
            return Some(End::Stopped("stuck repeating the same action".to_owned()));
        }
        if identical >= STREAK_WARN {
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

fn denied(state: &mut PlannerState, on_event: &mut (dyn FnMut(PlannerEvent) + Send)) -> End {
    let count = state.safety.record_denial();
    on_event(PlannerEvent::Notice(format!(
        "action denied (denial {count})"
    )));
    End::Paused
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

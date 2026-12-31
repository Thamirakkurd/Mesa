//! Runs the steps of one reply, in order, while the model is still writing.
//!
//! The model only saw the screen that existed when it was asked. Once a step
//! changes that screen, item numbers may mean something else, so every later
//! step is matched against a fresh reading first. When a match is not certain
//! the rest of the reply is dropped and the model is asked again.

use std::time::{Duration, Instant};

use mesa_core::assistant::commands::{
    is_device_key, key_name, parse_command_line, AssistantCmd, CoordSpace,
};
use mesa_core::assistant::compact::SwitchCheck;
use mesa_core::assistant::draw::{asks_for_secret, DrawCmd, Place};
use mesa_core::assistant::intents::settings_page;
use mesa_core::assistant::safety::{assess_command, SafetyAction};
use mesa_core::assistant::scroll::{self, Far, Scroll, Way};
use mesa_core::assistant::{aim, compact, game, memory, som, ActionEdge, ElementNode};
use mesa_proto::AssistantMode;
use tokio::sync::mpsc;

use super::annotate::draw_item;
use super::{
    ExecOutcome, PlannerContext, PlannerEvent, PlannerState, GUIDE_MODE_REFUSAL, OPEN_TIMEOUT,
    OWN_SHEET, STREAK_WARN,
};
use crate::assistant::grounder::{control_at, match_confident};

/// How long a planned label may take to appear on the next screen.
const FIND_TIMEOUT: Duration = Duration::from_millis(2500);
/// A page on which nothing has moved for so long is complete.
const STILL: Duration = Duration::from_millis(900);
/// Pause between readings while waiting for it.
const FIND_PAUSE: Duration = Duration::from_millis(40);
/// How long a text box that was just tapped may take to be ready for typing.
const FOCUS_TIMEOUT: Duration = Duration::from_millis(1200);
/// How far down a list to look for a row that is not visible yet.
const MAX_FIND_SCROLLS: usize = 8;
/// How often a page is scrolled for an answer that is not on it yet.
const MAX_LOOKS_DOWN: u8 = 4;
/// Slow enough that the list does not fly past rows nobody has read.
const FIND_SCROLL_MS: u32 = 500;
/// How much of the screen one scroll moves, and what "a little" is.
const PAGE_SCROLL: f32 = 0.45;
const LITTLE_SCROLL: f32 = 0.17;
/// Most scrolls for "to the bottom". A feed has none.
const MAX_SCROLLS: u32 = 60;
/// Readings to wait for a list to come to rest.
const MAX_GLIDE_READS: usize = 25;
/// How long an app may take to open after its icon on the home screen was pressed.
const APP_TIMEOUT: Duration = Duration::from_secs(6);
/// Told to a model that wants to write where nothing can be written.
const NO_TEXT_BOX: &str = "There is no text box on this screen. Go to it first.";
/// An `open` target longer than this is a sentence, not an app name.
const MAX_OPEN_WORDS: usize = 6;

/// What is noted for any number of strokes in a row.
pub(super) const DREW: &str = "Ran strokes.";

/// Told to the model when a step had no effect.
pub(super) const NO_CHANGE: &str = "The screen did not change after the last action.";

/// What one reply's steps produced.
pub(super) enum TurnResult {
    Done(String),
    Continue {
        completed: Vec<String>,
        issues: String,
    },
    Denied,
}

/// Where planner events go.
pub(super) type Sink<'a> = &'a mut (dyn FnMut(PlannerEvent) + Send);

/// Progress through one reply.
#[derive(Default)]
pub(super) struct Batch {
    /// What the user wants, to recognise a step that would undo it.
    task: String,
    /// Valid commands seen so far. Zero means the reply is plain prose.
    pub commands: usize,
    /// Those commands, for the repeated-reply guard.
    pub lines: Vec<String>,
    /// Lines that did not parse, held back until the reply proves not to be prose.
    rejected: Vec<(String, String)>,
    note: String,
    /// What earlier replies did for this task.
    pub before: Vec<String>,
    done: Vec<String>,
    last_say: String,
    acted: bool,
    pub(super) no_change: bool,
    /// The screen may differ from the one the model saw.
    moved: bool,
    /// The items the model saw. Its numbers only ever refer to these.
    seen: Vec<ElementNode>,
    /// The page the model saw.
    page: compact::CompactScreen,
    /// The page was compared with the one the model saw.
    compared: bool,
    /// It is typing into a field that is certainly for searching, so Enter sends nothing.
    searching: bool,
    /// Enter was just pressed for it.
    submitted: bool,
    /// It left a page that a needless step had opened.
    turned_back: bool,
}

/// Run commands that a live model wrote, and report what happened in words.
pub async fn run_commands(
    ctx: &PlannerContext<'_>,
    state: &mut PlannerState,
    commands: &str,
    on_event: Sink<'_>,
) -> String {
    let (tx, mut lines) = mpsc::unbounded_channel();
    for line in commands.lines() {
        let _ = tx.send(line.to_owned());
    }
    drop(tx);
    state.reset_for_task();
    // Time has passed since the last call, so the first step looks again.
    let mut batch = Batch {
        moved: true,
        ..Batch::for_task(ctx.task.unwrap_or_default())
    };
    batch.refresh(ctx, state).await;
    let end = batch.run(ctx, state, &mut lines, on_event).await;
    if batch.commands == 0 {
        return format!("Nothing done: these are not commands: {commands:?}");
    }
    match end {
        TurnResult::Denied => "The user did not approve this step.".to_owned(),
        TurnResult::Done(summary) => summary,
        TurnResult::Continue { completed, issues } => {
            let mut report = completed.join(" ");
            if !issues.trim().is_empty() {
                report.push_str("\nProblem: ");
                report.push_str(issues.trim());
            }
            report
        }
    }
}

/// Steps whose effect never shows in the control list. The next stroke of a drawing need
/// not wait for the last one either.
fn is_silent(cmd: &AssistantCmd) -> bool {
    matches!(
        cmd,
        AssistantCmd::Wait { .. } | AssistantCmd::Stroke(_) | AssistantCmd::Clock(_)
    ) || matches!(cmd, AssistantCmd::PressKey { key } if is_device_key(key))
}

/// Steps that make no sense while only Mesa's own sheet is in front.
fn needs_a_page(cmd: &AssistantCmd) -> bool {
    match cmd {
        AssistantCmd::TypeText { .. }
        | AssistantCmd::TypeElement { .. }
        | AssistantCmd::Search { .. }
        | AssistantCmd::TapTarget { .. } => true,
        AssistantCmd::PressKey { key } => key == "ENTER" || key == "DEL",
        _ => false,
    }
}

/// A sentence that merely begins with the word "open".
fn is_sentence(cmd: &AssistantCmd) -> bool {
    matches!(cmd, AssistantCmd::Open { target }
        if target.split_whitespace().count() > MAX_OPEN_WORDS)
}

fn same_item(fresh: &ElementNode, planned: &ElementNode) -> bool {
    fresh.role == planned.role
        && fresh.text == planned.text
        && fresh.content_desc == planned.content_desc
        && fresh.resource_id == planned.resource_id
}

impl Batch {
    pub fn for_task(task: &str) -> Self {
        Self {
            task: task.to_owned(),
            ..Self::default()
        }
    }

    /// The same for a model that took its time: the page may be another one by now, so each
    /// control is looked for again.
    pub fn after_a_while(task: &str) -> Self {
        Self {
            moved: true,
            ..Self::for_task(task)
        }
    }

    /// Run every line until the reply ends or a step calls for a new plan.
    pub async fn run(
        &mut self,
        ctx: &PlannerContext<'_>,
        state: &mut PlannerState,
        lines: &mut mpsc::UnboundedReceiver<String>,
        on_event: Sink<'_>,
    ) -> TurnResult {
        self.seen = state.grounder.elements().to_vec();
        self.page = state.compact(ctx);
        while let Some(line) = lines.recv().await {
            if ctx.cancel.is_cancelled() {
                break;
            }
            if let Some(result) = self.line(ctx, state, &line, on_event).await {
                return result;
            }
        }
        self.finish()
    }

    /// Run pre-parsed commands (for native GUI-VLM `<tool_call>` replies) through
    /// the same safety, confirmation, settle and DryRun/Guide pipeline.
    pub async fn run_cmds(
        &mut self,
        ctx: &PlannerContext<'_>,
        state: &mut PlannerState,
        cmds: Vec<AssistantCmd>,
        on_event: Sink<'_>,
    ) -> TurnResult {
        self.seen = state.grounder.elements().to_vec();
        self.page = state.compact(ctx);
        for cmd in cmds {
            if ctx.cancel.is_cancelled() {
                break;
            }
            let raw = cmd.to_canonical();
            if let Some(result) = self.exec_cmd(ctx, state, cmd, &raw, on_event).await {
                return result;
            }
        }
        self.finish()
    }

    /// Run one ready-made command for this task, such as a learned step.
    pub async fn single(
        ctx: &PlannerContext<'_>,
        state: &mut PlannerState,
        task: &str,
        line: &str,
        on_event: Sink<'_>,
    ) -> TurnResult {
        let mut batch = Self {
            seen: state.grounder.elements().to_vec(),
            ..Self::for_task(task)
        };
        match batch.line(ctx, state, line, on_event).await {
            Some(result) => result,
            None => batch.finish(),
        }
    }

    fn finish(&mut self) -> TurnResult {
        TurnResult::Continue {
            completed: std::mem::take(&mut self.done),
            issues: std::mem::take(&mut self.note),
        }
    }

    /// Stop here and let the model plan again from the current screen.
    fn replan(&mut self, reason: String, on_event: Sink<'_>) -> TurnResult {
        self.note.push_str(&reason);
        self.note.push('\n');
        on_event(PlannerEvent::Notice(reason));
        self.finish()
    }

    /// Run one line. `Some` ends the reply early.
    async fn line(
        &mut self,
        ctx: &PlannerContext<'_>,
        state: &mut PlannerState,
        line: &str,
        on_event: Sink<'_>,
    ) -> Option<TurnResult> {
        let (width, height) = ctx.size();
        let parsed = parse_command_line(line, width, height, CoordSpace::Pixels);
        let cmd = match parsed {
            Ok(Some(cmd)) if !is_sentence(&cmd) => cmd,
            Ok(None) => return None,
            Ok(Some(_)) => {
                self.reject(line, "not a command".to_owned(), on_event);
                return None;
            }
            Err(err) => {
                self.reject(line, err, on_event);
                return None;
            }
        };
        self.exec_cmd(ctx, state, cmd, line, on_event).await
    }

    /// Run one parsed command. `Some` ends the reply early.
    async fn exec_cmd(
        &mut self,
        ctx: &PlannerContext<'_>,
        state: &mut PlannerState,
        cmd: AssistantCmd,
        line: &str,
        on_event: Sink<'_>,
    ) -> Option<TurnResult> {
        self.commands += 1;
        for (line, err) in std::mem::take(&mut self.rejected) {
            self.reject(&line, err, on_event);
        }
        if self.is_outdated(ctx, state, &cmd).await {
            return Some(self.finish());
        }
        let canonical = cmd.to_canonical();
        if !matches!(cmd, AssistantCmd::Done { .. }) {
            // A drawing takes dozens of strokes. The user sees them on the page.
            let drawing = |line: &String| line.starts_with("stroke");
            let shown = !drawing(&canonical) || !self.lines.last().is_some_and(drawing);
            self.lines.push(canonical.clone());
            if shown {
                on_event(PlannerEvent::Command(canonical));
            }
        }
        self.submitted &= matches!(cmd, AssistantCmd::PressKey { .. });
        let touches_own_sheet = state.native_gui()
            && matches!(
                cmd,
                AssistantCmd::Tap { .. }
                    | AssistantCmd::DoubleTap { .. }
                    | AssistantCmd::LongPress { .. }
                    | AssistantCmd::Swipe { .. }
            );
        if needs_a_page(&cmd) || touches_own_sheet {
            self.refresh_if_moved(ctx, state).await;
            // An app that was just opened shows nothing yet, for a moment.
            let deadline = Instant::now() + OPEN_TIMEOUT;
            while self.moved
                && state.grounder.last_activity() == OWN_SHEET
                && Instant::now() < deadline
                && !ctx.cancel.is_cancelled()
            {
                tokio::time::sleep(FIND_PAUSE).await;
                self.refresh(ctx, state).await;
            }
            if state.grounder.last_activity() == OWN_SHEET {
                // Never tap or type into Mesa's own Assistant sheet.
                let reason = if state.native_gui() {
                    "Mesa Assistant overlay is in front. Do not tap it; use action=\"open\" with the app name first."
                        .to_owned()
                } else {
                    "No app is open here. Open one first.".to_owned()
                };
                return Some(self.replan(reason, on_event));
            }
        }
        match cmd {
            _ if ctx.mode == AssistantMode::Guide && cmd.is_acting() => {
                self.note
                    .push_str(&format!("Guide mode cannot run {line:?}.\n"));
                on_event(PlannerEvent::Notice(GUIDE_MODE_REFUSAL.to_owned()));
                None
            }
            AssistantCmd::Say { text } => {
                self.last_say.clone_from(&text);
                on_event(PlannerEvent::Say(text));
                None
            }
            AssistantCmd::Done { summary } => self.claim(ctx, state, summary, on_event).await,
            AssistantCmd::Inspect { x, y, w, h } => {
                state.pending_zoom = Some((x, y, w, h));
                self.done
                    .push(format!("Zoomed region ({x}, {y}, {w}x{h})."));
                None
            }
            AssistantCmd::Draw(draw) => {
                if let Err(problem) = annotate(state, &draw, on_event) {
                    self.note.push_str(&format!("{problem}\n"));
                }
                None
            }
            AssistantCmd::Search { text } => self.search(ctx, state, text, on_event).await,
            AssistantCmd::TypeText { text } => {
                // Native GUI-VLMs click the target input visually first; never
                // redirect or refuse typing with compact UI-tree heuristics.
                if state.native_gui() {
                    let cmd = AssistantCmd::TypeText { text };
                    return self.act(ctx, state, cmd, None, on_event).await;
                }
                // Without a cursor, choose the box the user most likely means.
                self.refresh_if_moved(ctx, state).await;
                // A box that was just tapped takes a moment to get the cursor.
                let tapped = self
                    .done
                    .last()
                    .is_some_and(|step| step.starts_with("Ran tap"));
                let began = Instant::now();
                let mut still = false;
                // While a form slides in, its first boxes may not be listed yet.
                while tapped
                    && !has_cursor(state)
                    && !(still && began.elapsed() >= FOCUS_TIMEOUT)
                    && began.elapsed() < FIND_TIMEOUT
                {
                    let before = places(state.grounder.elements());
                    tokio::time::sleep(FIND_PAUSE).await;
                    self.refresh(ctx, state).await;
                    still = places(state.grounder.elements()) == before;
                }
                if let Some(field) = better_box(state, &text) {
                    return self.type_into(ctx, state, field, text, on_event).await;
                }
                if let Some(reason) = already_filled(state, &text) {
                    return match self.find_box(ctx, state, &text).await {
                        Some(field) => self.type_into(ctx, state, field, text, on_event).await,
                        None => Some(self.replan(reason, on_event)),
                    };
                }
                let unfocused = !has_cursor(state);
                // On a page the model has not seen, a search field is hardly what it meant.
                let unseen = self.acted && state.uses_compact();
                let into = named(ctx, state, |screen| {
                    let place = screen.text_box();
                    place.filter(|place| !(unseen && place.search)).cloned()
                });
                let into = into.filter(|_| unfocused);
                if let Some(field) = self.search_field(ctx, state, into.as_ref()) {
                    return self.submit(ctx, state, field, text, false, on_event).await;
                }
                if into.is_none() && unfocused && state.uses_compact() {
                    let keys = compact::keys_for(&text, state.grounder.elements());
                    let keys = keys.map(|keys| keys.into_iter().cloned().collect::<Vec<_>>());
                    if let Some(keys) = keys {
                        return self.press_keys(ctx, state, keys, &text, on_event).await;
                    }
                }
                let searches = || named(ctx, state, |screen| screen.search().cloned()).is_some();
                match into {
                    None if unseen && unfocused => {
                        if lists_controls(state) {
                            state.note_fact(format!("To write: {text}"));
                            if let Some(app) = compact::next_app(
                                &self.task,
                                state.grounder.last_activity(),
                                &state.visited_apps,
                            ) {
                                self.note.push_str(&format!(
                                    "There is no text box on this screen. Open {app} first: open {app}\n"
                                ));
                            } else {
                                self.note.push_str(NO_TEXT_BOX);
                                self.note.push('\n');
                            }
                        }
                        Some(self.finish())
                    }
                    // Many apps have only a button that leads to their search box.
                    None if unfocused && state.uses_compact() && searches() => {
                        self.search(ctx, state, text, on_event).await
                    }
                    None if unfocused && state.uses_compact() && lists_controls(state) => {
                        state.note_fact(format!("To write: {text}"));
                        let reason = match compact::next_app(
                            &self.task,
                            state.grounder.last_activity(),
                            &state.visited_apps,
                        ) {
                            Some(app) => format!(
                                "There is no text box on this screen. Open {app} first: open {app}"
                            ),
                            None => NO_TEXT_BOX.to_owned(),
                        };
                        Some(self.replan(reason, on_event))
                    }
                    Some(element) => self.type_into(ctx, state, element, text, on_event).await,
                    None => {
                        let cmd = AssistantCmd::TypeText { text };
                        self.act(ctx, state, cmd, None, on_event).await
                    }
                }
            }
            AssistantCmd::PressKey { key } if key == "ENTER" && self.submitted => {
                self.submitted = false;
                None
            }
            AssistantCmd::PressKey { key } if key == "ENTER" && state.uses_compact() => {
                // The results may have come while the model was thinking.
                self.refresh(ctx, state).await;
                if let Some(reason) = enters_nothing(state) {
                    return Some(self.replan(reason, on_event));
                }
                let cmd = AssistantCmd::PressKey { key };
                self.act(ctx, state, cmd, None, on_event).await
            }
            AssistantCmd::Scroll { .. } if state.uses_compact() => {
                match scroll::wish(&self.task, None) {
                    Some(wish) => self.scroll(ctx, state, wish, on_event).await,
                    None => self.act(ctx, state, cmd, None, on_event).await,
                }
            }
            cmd => self.act(ctx, state, cmd, None, on_event).await,
        }
    }

    /// As far and as often as the user said, and no further.
    async fn scroll(
        &mut self,
        ctx: &PlannerContext<'_>,
        state: &mut PlannerState,
        wish: Scroll,
        on_event: Sink<'_>,
    ) -> Option<TurnResult> {
        let (width, height) = ctx.size();
        let down = wish.way == Way::Down;
        let (share, times) = match wish.far {
            Far::Little => (LITTLE_SCROLL, 1),
            Far::Pages(pages) => (PAGE_SCROLL, pages),
            Far::On => (PAGE_SCROLL, MAX_SCROLLS),
        };
        let dy = (height as f32 * share) as i32 * if down { 1 } else { -1 };
        let steps = self.done.len();
        for _ in 0..times {
            let step = AssistantCmd::Scroll {
                x: width / 2,
                y: (height + dy) / 2,
                dx: 0,
                dy,
            };
            let before = places(state.grounder.elements());
            let end = self.act(ctx, state, step, None, on_event).await;
            if end.is_some() || times == 1 {
                self.done.truncate(steps + 1);
                return end;
            }
            // At the end of the page, everything stays where it is.
            self.refresh(ctx, state).await;
            if self.no_change || places(state.grounder.elements()) == before {
                break;
            }
        }
        self.done.truncate(steps + 1);
        None
    }

    /// Write a number on a page that has keys for it instead of a text box.
    async fn press_keys(
        &mut self,
        ctx: &PlannerContext<'_>,
        state: &mut PlannerState,
        keys: Vec<ElementNode>,
        text: &str,
        on_event: Sink<'_>,
    ) -> Option<TurnResult> {
        let steps = self.done.len();
        for key in keys {
            let index = key.index;
            let tap = AssistantCmd::TapElement { index };
            let end = Box::pin(self.act(ctx, state, tap, Some(key), on_event)).await;
            if end.is_some() {
                return end;
            }
        }
        if self.done.len() > steps {
            self.done.truncate(steps);
            self.done.push(format!("Ran type {text:?} on the keys."));
        }
        None
    }

    /// The box that typed text goes into, if it only looks things up. An on-phone model
    /// often leaves out Enter there, and waits for results that never come.
    fn search_field(
        &self,
        ctx: &PlannerContext<'_>,
        state: &PlannerState,
        into: Option<&ElementNode>,
    ) -> Option<ElementNode> {
        let place = into.or(state.grounder.focused())?.index;
        let only_types = matches!(
            self.task
                .split_whitespace()
                .next()
                .map(str::to_lowercase)
                .as_deref(),
            Some("type" | "write")
        );
        if !state.uses_compact() || only_types {
            return None;
        }
        named(ctx, state, |screen| {
            let search = |item: &&compact::Named| item.input && item.search && item.index == place;
            screen.items.iter().find(search).cloned()
        })
    }

    /// Write into a search field and start the search. A box that appeared after "Search"
    /// was pressed is one, whatever it is called.
    async fn submit(
        &mut self,
        ctx: &PlannerContext<'_>,
        state: &mut PlannerState,
        field: ElementNode,
        text: String,
        behind_search: bool,
        on_event: Sink<'_>,
    ) -> Option<TurnResult> {
        let index = field.index;
        let search = named(ctx, state, |screen| screen.search().cloned());
        self.searching = behind_search || search.is_some_and(|search| search.index == index);
        state.searched = Some(text.clone());
        let end = self.type_into(ctx, state, field, text, on_event).await;
        if end.is_some() {
            return end;
        }
        let enter = || AssistantCmd::PressKey {
            key: "ENTER".to_owned(),
        };
        let mut end = self.act(ctx, state, enter(), None, on_event).await;
        if end.is_none() {
            self.await_results(ctx, state).await;
            // A busy phone can miss the key while its keyboard is still coming up.
            if only_typed(state) {
                let steps = self.done.len();
                end = self.act(ctx, state, enter(), None, on_event).await;
                self.done.truncate(steps);
                self.await_results(ctx, state).await;
            }
        }
        self.searching = false;
        self.submitted = true;
        if end.is_some() {
            return end;
        }
        // Browsers sometimes only offer the words as the first suggestion.
        match suggestion(state) {
            Some(same) => {
                let index = same.index;
                let tap = AssistantCmd::TapElement { index };
                let end = self.act(ctx, state, tap, Some(same), on_event).await;
                // How it was started does not matter afterwards.
                self.done.pop();
                end
            }
            None => None,
        }
    }

    /// Suggestions change while results are loading, and a model that sees those presses
    /// Enter once more. Wait until the box has let go of the cursor, or until nothing
    /// moves: some apps show their results right below the box.
    async fn await_results(&mut self, ctx: &PlannerContext<'_>, state: &mut PlannerState) {
        let deadline = Instant::now() + FIND_TIMEOUT;
        let mut still_since = Instant::now();
        let mut shown = places(state.grounder.elements());
        while Instant::now() < deadline && !ctx.cancel.is_cancelled() {
            self.refresh(ctx, state).await;
            if !has_cursor(state) || still_since.elapsed() >= STILL {
                return;
            }
            let now = places(state.grounder.elements());
            if now != shown {
                shown = now;
                still_since = Instant::now();
            }
            tokio::time::sleep(FIND_PAUSE).await;
        }
    }

    /// Look for something in the open app, wherever it keeps its search.
    async fn search(
        &mut self,
        ctx: &PlannerContext<'_>,
        state: &mut PlannerState,
        text: String,
        on_event: Sink<'_>,
    ) -> Option<TurnResult> {
        let deadline = Instant::now() + OPEN_TIMEOUT;
        // The first page of an app that was just opened may take a while to fill in. Once
        // it stands still, nothing more is coming.
        let mut still_since = Instant::now();
        let mut shown = places(state.grounder.elements());
        let mut opened = false;
        loop {
            self.refresh_if_moved(ctx, state).await;
            let now = places(state.grounder.elements());
            if now != shown || !lists_controls(state) {
                shown = now;
                still_since = Instant::now();
            }
            let given_up = still_since.elapsed() >= FIND_TIMEOUT || Instant::now() >= deadline;
            let place = named(ctx, state, |screen| {
                let field = screen.search().filter(|item| item.input || !opened);
                // Any box will do only once the search page is open. Elsewhere it may
                // be a message to somebody.
                field
                    .or_else(|| screen.text_box().filter(|_| opened))
                    // Above its results, an app shows what was looked for last.
                    .or_else(|| screen.find(state.searched.as_deref()?).filter(|_| !opened))
                    .cloned()
            });
            match place {
                Some(element) if element.is_text_input() => {
                    let end = self.submit(ctx, state, element, text, opened, on_event);
                    return end.await;
                }
                Some(button) if !opened => {
                    opened = true;
                    let index = button.index;
                    let tap = AssistantCmd::TapElement { index };
                    let end = self.act(ctx, state, tap, Some(button), on_event).await;
                    if end.is_some() {
                        return end;
                    }
                }
                _ if (!self.moved || given_up) && !opened && steps_back(ctx, state) => {
                    if let Some(end) = self.step_back(ctx, state, on_event).await {
                        return Some(end);
                    }
                    still_since = Instant::now();
                }
                _ if !self.moved || given_up || ctx.cancel.is_cancelled() => {
                    let reason = "There is no search field on this screen".to_owned();
                    return Some(self.replan(reason, on_event));
                }
                _ => tokio::time::sleep(FIND_PAUSE).await,
            }
        }
    }

    /// A video or an article has no search field, but the page before it does.
    async fn step_back(
        &mut self,
        ctx: &PlannerContext<'_>,
        state: &mut PlannerState,
        on_event: Sink<'_>,
    ) -> Option<TurnResult> {
        state.stepped = true;
        let app = compact::app_name(state.grounder.last_activity());
        let key = "BACK".to_owned();
        let back = AssistantCmd::PressKey { key };
        let end = self.act(ctx, state, back, None, on_event).await;
        if end.is_some() {
            return end;
        }
        self.refresh(ctx, state).await;
        (compact::app_name(state.grounder.last_activity()) != app).then(|| {
            let reason = format!("{app} has no search field here, and it is closed now.");
            self.replan(reason, on_event)
        })
    }

    async fn type_into(
        &mut self,
        ctx: &PlannerContext<'_>,
        state: &mut PlannerState,
        element: ElementNode,
        text: String,
        on_event: Sink<'_>,
    ) -> Option<TurnResult> {
        let index = element.index;
        let cmd = AssistantCmd::TypeElement { index, text };
        self.act(ctx, state, cmd, Some(element), on_event).await
    }

    fn reject(&mut self, line: &str, err: String, on_event: Sink<'_>) {
        if self.commands == 0 {
            self.rejected.push((line.to_owned(), err));
            return;
        }
        self.note
            .push_str(&format!("Rejected line {line:?}: {err}\n"));
        on_event(PlannerEvent::Notice(format!("{line:?}: {err}")));
    }

    /// Pages fill in while a slow model thinks. If what the user asked for has only
    /// just appeared, the reply was a guess and the model gets another look.
    async fn is_outdated(
        &mut self,
        ctx: &PlannerContext<'_>,
        state: &mut PlannerState,
        cmd: &AssistantCmd,
    ) -> bool {
        const MAX_REREADS: u8 = 2;
        let leaves = matches!(
            cmd,
            AssistantCmd::Open { .. }
                | AssistantCmd::Intent { .. }
                | AssistantCmd::Clock(_)
                | AssistantCmd::PressKey { .. }
        );
        if self.compared || leaves || !state.uses_compact() || state.reread >= MAX_REREADS {
            return false;
        }
        self.compared = true;
        if self.page.text.is_empty() || !self.refresh(ctx, state).await {
            return false;
        }
        let news = compact::is_news(&self.task, &self.page, &state.compact(ctx));
        state.reread += u8::from(news);
        news
    }

    /// The model says that the task is finished. Small models say so too easily, so
    /// whatever can be checked is checked.
    async fn claim(
        &mut self,
        ctx: &PlannerContext<'_>,
        state: &mut PlannerState,
        summary: String,
        on_event: Sink<'_>,
    ) -> Option<TurnResult> {
        if state.native_gui() {
            if ctx.mode == AssistantMode::Act {
                if let Some(app) = compact::missing_launch(&self.task, &state.visited_apps) {
                    let reason = format!("Completion rejected. {app} has not appeared yet. Use action=\"open\" to open it.");
                    self.lines.push(format!("unverified completion: {app}"));
                    return Some(self.replan(reason, on_event));
                }
            }
            return self.done(summary, on_event);
        }
        if self.acted {
            let fresh = !self.moved || self.refresh(ctx, state).await;
            let page = state.compact(ctx);
            if state.uses_compact() && !(fresh && compact::same_page(&self.page, &page)) {
                // Written before the model saw this page, so it was a guess.
                return Some(self.finish());
            }
        }
        if ctx.mode == AssistantMode::Act {
            let page = state.compact(ctx);
            match compact::check_switch(&self.task, &page) {
                SwitchCheck::Wrong(switch) => {
                    let now = if switch.on == Some(true) { "on" } else { "off" };
                    let reason = format!("Not done yet: {} is still {now}.", switch.name);
                    return Some(self.replan(reason, on_event));
                }
                SwitchCheck::Offered { page, button } => {
                    let reason = format!("{} was not changed yet. Tap {}.", page.name, button.name);
                    return Some(self.replan(reason, on_event));
                }
                SwitchCheck::Missing if state.uses_compact() && !state.pictured => {
                    let known = compact::turned(&self.task)
                        .filter(|name| settings_page(name).is_some() && !self.opened(name));
                    let way = match known {
                        Some(name) => format!("Write: open {name} settings"),
                        None => "Go to the page that has it.".to_owned(),
                    };
                    let reason = format!("This page has no such switch. {way}");
                    return self.doubt(state, reason, summary, on_event);
                }
                _ => {}
            }
            if state.uses_compact() {
                let steps = self.before.iter().chain(&self.done);
                if let Some(reason) = compact::unfinished_reason(
                    &self.task,
                    state.grounder.last_activity(),
                    &page,
                    &state.visited_apps,
                    steps,
                ) {
                    if summary.chars().any(|c| c.is_ascii_digit()) {
                        state.note_fact(format!("Found: {}", summary.trim()));
                    } else if let Some(facts) = compact::extract_screen_notes(&self.task, &page) {
                        let app = compact::app_name(state.grounder.last_activity());
                        state.note_fact(format!("From {app}: {facts}"));
                    }
                    return Some(self.replan(reason, on_event));
                }
            }
        }
        let steps = self.before.iter().chain(&self.done);
        if state.uses_compact() && compact::changed_nothing(&self.task, steps) {
            let reason = "Nothing was changed yet. Do it first.".to_owned();
            return self.doubt(state, reason, summary, on_event);
        }
        if state.uses_compact() && still_typed(state).is_some() {
            let reason = "The search has not started yet. Tap one of the suggestions.".to_owned();
            return self.doubt(state, reason, summary, on_event);
        }
        let invented = state.invented(&summary, &self.task);
        if invented.is_some() || compact::says_missing(&summary) {
            if let Some(result) = self.look_further(ctx, state, on_event).await {
                return Some(result);
            }
        }
        if compact::says_missing(&summary) && state.grounder.last_activity() == OWN_SHEET {
            let reason = "No app is open. Open the app or page that shows it.".to_owned();
            return self.doubt(state, reason, summary, on_event);
        }
        match invented {
            Some(number) => {
                let reason = format!("{number} was not on the screen. Look for the answer.");
                self.doubt(state, reason, summary, on_event)
            }
            None => self.done(summary, on_event),
        }
    }

    /// Whether the settings page with this name was opened for the task before.
    fn opened(&self, name: &str) -> bool {
        let step = format!("Ran open {name} settings.");
        self.before
            .iter()
            .chain(&self.done)
            .any(|done| *done == step)
    }

    /// The answer may be on the part of the page below the screen: show the model that.
    /// `None` when there is nothing more to show.
    async fn look_further(
        &mut self,
        ctx: &PlannerContext<'_>,
        state: &mut PlannerState,
        on_event: Sink<'_>,
    ) -> Option<TurnResult> {
        if !state.uses_compact() || state.looked_down >= MAX_LOOKS_DOWN {
            return None;
        }
        if !self.scroll_list(ctx, state, Way::Down).await {
            state.looked_down = MAX_LOOKS_DOWN;
            return None;
        }
        state.looked_down += 1;
        self.done.push("Ran scroll down.".to_owned());
        let reason = "Here is more of this page. Look again.".to_owned();
        Some(self.replan(reason, on_event))
    }

    /// Ask again about an answer that nothing on the screen supports. If the model
    /// insists, the user gets it with a warning.
    fn doubt(
        &mut self,
        state: &mut PlannerState,
        reason: String,
        summary: String,
        on_event: Sink<'_>,
    ) -> Option<TurnResult> {
        if state.doubted {
            let warned = if compact::says_missing(&summary) {
                summary
            } else if compact::repeats_example(&summary) {
                "I could not find it on the screen.".to_owned()
            } else {
                format!("{summary} (I did not see this on the screen.)")
            };
            return self.done(warned, on_event);
        }
        state.doubted = true;
        Some(self.replan(reason, on_event))
    }

    fn done(&mut self, summary: String, on_event: Sink<'_>) -> Option<TurnResult> {
        if self.acted && self.no_change {
            // A `done` right after an action that changed nothing is a lie.
            return Some(self.replan("done rejected: no visible change".to_owned(), on_event));
        }
        on_event(PlannerEvent::Done(summary.clone()));
        let remembered = if !self.last_say.is_empty() {
            std::mem::take(&mut self.last_say)
        } else if !summary.trim().is_empty() {
            summary
        } else {
            self.done.join(" ")
        };
        Some(TurnResult::Done(remembered))
    }

    /// Match, check, confirm and run one step on the phone. `known` is its control,
    /// when that was just looked up.
    async fn act(
        &mut self,
        ctx: &PlannerContext<'_>,
        state: &mut PlannerState,
        cmd: AssistantCmd,
        known: Option<ElementNode>,
        on_event: Sink<'_>,
    ) -> Option<TurnResult> {
        // Never carry out the same reply a third time.
        if state.streak + 1 >= STREAK_WARN && self.lines.join("\n") == state.last_turn {
            return Some(self.finish());
        }
        let mut target = match known {
            Some(element) => Some(element),
            None => match self.target(ctx, state, &cmd).await {
                Ok(target) => target,
                Err(reason) => {
                    if let Some(found) = self.turn_back(ctx, state, &cmd, on_event).await {
                        return Box::pin(self.act(ctx, state, cmd, Some(found), on_event)).await;
                    }
                    let Some(page) = self.page_of(state, &cmd) else {
                        return Some(self.replan(reason, on_event));
                    };
                    let end = Box::pin(self.act(ctx, state, page, None, on_event)).await;
                    // The model has not seen the page this leads to.
                    return Some(end.unwrap_or_else(|| self.finish()));
                }
            },
        };
        if let Some(control) = target.as_ref().filter(|_| taps(&cmd)) {
            if state.uses_compact() && compact::strays_to_account(&self.task, control) {
                let reason = "The task does not ask for an account. Do not sign in.".to_owned();
                return Some(self.replan(reason, on_event));
            }
            if state.uses_compact() && compact::strays_to_voice(&self.task, control) {
                let reason = "That button makes the app listen. Write search \"text\" instead.";
                return Some(self.replan(reason.to_owned(), on_event));
            }
            if !state.native_gui() && compact::would_undo(&self.task, control) {
                self.done.push(match compact::is_switch(&control.role) {
                    true => format!("{} is already set.", label(control)),
                    false => format!("{:?} would undo it.", label(control)),
                });
                return None;
            }
            let tapped_label = label(control).trim().to_ascii_lowercase();
            if matches!(
                tapped_label.as_str(),
                "more" | "more options" | "options" | "menu" | "overflow"
            ) {
                state.checked_overflow = true;
            }
        }
        // Protect contextual delete tasks ("delete this note") from backing out of the open
        // item onto a list of other items before checking the item's overflow menu (`More`).
        if state.uses_compact()
            && compact::is_contextual_delete(&self.task)
            && !state.checked_overflow
        {
            let leaving_item = matches!(&cmd, AssistantCmd::PressKey { key } if key == "BACK")
                || target
                    .as_ref()
                    .filter(|_| taps(&cmd))
                    .is_some_and(|control| {
                        matches!(
                            label(control).trim().to_ascii_lowercase().as_str(),
                            "go back" | "navigate up" | "back"
                        )
                    });
            if leaving_item {
                let page = state.compact(ctx);
                if let Some(more) = compact::overflow_button(&page) {
                    let reason = format!(
                        "Stay on this item first. Try tapping {:?} to see hidden options.",
                        more.name
                    );
                    return Some(self.replan(reason, on_event));
                }
            }
        }
        // Preserve compact key values from the screen we are leaving when switching apps.
        if let Some(facts) =
            (state.uses_compact() && matches!(&cmd, AssistantCmd::Open { .. }) && !self.page.idle)
                .then(|| compact::extract_screen_notes(&self.task, &self.page))
                .flatten()
        {
            let app = compact::app_name(state.grounder.last_activity());
            state.note_fact(format!("From {app}: {facts}"));
        }
        if ctx.cancel.is_cancelled() {
            return Some(self.finish());
        }
        let mut focused = state.grounder.focused().cloned();
        if let (true, Some(field)) = (self.searching, &mut focused) {
            // Its label is gone once it holds text.
            field.hint = "search".to_owned();
        }
        let verdict = if state.playing {
            game::assess(&cmd, target.as_ref(), focused.as_ref())
        } else {
            assess_command(
                &cmd,
                target.as_ref(),
                focused.as_ref(),
                state.confirmations_enabled,
            )
        };
        match verdict.action {
            SafetyAction::Allow => {}
            SafetyAction::Deny => {
                // Whatever was planned after it relied on this step.
                let reason = format!("Not allowed: {}", verdict.reason);
                return Some(self.replan(reason, on_event));
            }
            SafetyAction::Confirm => {
                state.confirm_count += 1;
                let confirm_id = format!("c-{}", state.confirm_count);
                let summary = describe(&cmd, target.as_ref());
                on_event(PlannerEvent::Confirm {
                    confirm_id: confirm_id.clone(),
                    summary: summary.clone(),
                    reason: verdict.reason.clone(),
                });
                if !ctx
                    .device
                    .confirm(confirm_id, summary, verdict.reason)
                    .await
                {
                    return Some(TurnResult::Denied);
                }
                if let Some(planned) = target.take() {
                    // The user may take a while. Never press what replaced it.
                    self.refresh(ctx, state).await;
                    let elements = state.grounder.elements();
                    target = elements.iter().find(|el| same_item(el, &planned)).cloned();
                    if target.is_none() {
                        let reason = "The screen changed while waiting for approval".to_owned();
                        return Some(self.replan(reason, on_event));
                    }
                }
            }
        }
        if ctx.mode == AssistantMode::DryRun {
            return None;
        }
        let canonical = cmd.to_canonical();
        let steps = concrete(&cmd, target.as_ref(), state.grounder.elements());
        self.acted = true;
        let before = state.grounder.elements().to_vec();
        // Taken before the step, so a very fast reaction still counts.
        let seq = ctx.device.frame_seq();
        let mut outcome = ExecOutcome::Executed;
        for step in steps {
            outcome = ctx.device.execute(step).await;
            if !matches!(outcome, ExecOutcome::Executed) {
                break;
            }
        }
        match outcome {
            ExecOutcome::Executed => {
                state.last_action_seq = seq;
                self.moved = true;
                state.typed = match &cmd {
                    AssistantCmd::TypeText { text } | AssistantCmd::TypeElement { text, .. } => {
                        Some(text.clone())
                    }
                    _ => None,
                };
                self.settle(ctx, state, &cmd, target.as_ref(), &before, seq)
                    .await;
                // Discard frames captured during a transition, including the
                // launcher and any splash screen shown while opening an app.
                if state.native_gui() {
                    state.last_action_seq = seq.max(ctx.device.frame_seq());
                }
                // Name what really happened, so a summary is never a bare "Done".
                let step = format!("Ran {}.", describe(&cmd, target.as_ref()));
                if step != DREW || self.done.last().is_none_or(|last| last != DREW) {
                    self.done.push(step);
                }
                None
            }
            ExecOutcome::Planned => None,
            ExecOutcome::Denied => Some(TurnResult::Denied),
            ExecOutcome::Failed(err) => {
                // "Open shorts" may mean a tab of the app that is open.
                if let AssistantCmd::Open { target } = &cmd {
                    let tab = named(ctx, state, |screen| screen.find(target).cloned());
                    if let Some(tab) = tab.filter(|_| state.uses_compact()) {
                        let tap = AssistantCmd::TapElement { index: tab.index };
                        let end = Box::pin(self.act(ctx, state, tap, Some(tab), on_event)).await;
                        return Some(end.unwrap_or_else(|| self.finish()));
                    }
                }
                Some(self.replan(format!("{canonical:?} failed: {err}"), on_event))
            }
        }
    }

    /// "Tap 7:30, tap Delete" on a page that had "Delete" all along: the first tap opened
    /// something that nobody needed. Leave that again and press what was wanted.
    async fn turn_back(
        &mut self,
        ctx: &PlannerContext<'_>,
        state: &mut PlannerState,
        cmd: &AssistantCmd,
        on_event: Sink<'_>,
    ) -> Option<ElementNode> {
        let AssistantCmd::TapTarget { target } = cmd else {
            return None;
        };
        let tapped = self
            .done
            .last()
            .is_some_and(|step| step.starts_with("Ran tap"));
        let had = self.page.find(target).is_some_and(|item| !item.input);
        if !state.uses_compact() || self.turned_back || self.done.len() != 1 || !tapped || !had {
            return None;
        }
        self.turned_back = true;
        let key = "BACK".to_owned();
        let leave = AssistantCmd::PressKey { key };
        let stopped = Box::pin(self.act(ctx, state, leave, None, on_event)).await;
        if stopped.is_some() {
            return None;
        }
        self.refresh(ctx, state).await;
        visible(ctx, state, target)
    }

    /// Settings keep most switches a few pages deep. When the model names one that the
    /// user asked for and Android can open its page, that is the way there.
    fn page_of(&self, state: &mut PlannerState, cmd: &AssistantCmd) -> Option<AssistantCmd> {
        let AssistantCmd::TapTarget { target } = cmd else {
            return None;
        };
        let in_settings = compact::app_name(state.grounder.last_activity()) == "settings";
        if !in_settings || !compact::mentions(&self.task, target) || state.jumped {
            return None;
        }
        settings_page(target)?;
        state.jumped = true;
        let target = target.clone();
        Some(AssistantCmd::Open { target })
    }

    /// The control a step is about, checked against the screen as it is now.
    async fn target(
        &mut self,
        ctx: &PlannerContext<'_>,
        state: &mut PlannerState,
        cmd: &AssistantCmd,
    ) -> Result<Option<ElementNode>, String> {
        match cmd {
            AssistantCmd::TapTarget { target } | AssistantCmd::LongPressTarget { target, .. } => {
                self.find(ctx, state, target).await.map(Some)
            }
            AssistantCmd::TapElement { index }
            | AssistantCmd::LongPressElement { index, .. }
            | AssistantCmd::TypeElement { index, .. } => {
                let planned = self
                    .seen
                    .iter()
                    .find(|el| el.index == *index)
                    .cloned()
                    .ok_or_else(|| format!("Element #{index} is not on screen"))?;
                if !self.moved {
                    return Ok(Some(planned));
                }
                self.refresh(ctx, state).await;
                let elements = state.grounder.elements();
                let same: Vec<_> = elements
                    .iter()
                    .filter(|el| same_item(el, &planned))
                    .collect();
                let in_place = |el: &&&ElementNode| (el.cx, el.cy) == (planned.cx, planned.cy);
                // Two identical rows cannot be told apart after a change, unless one of them
                // is still where it was.
                let found = match same[..] {
                    [one] => Some(one),
                    _ => same.iter().find(in_place).copied(),
                };
                found
                    .cloned()
                    .map(Some)
                    .ok_or_else(|| format!("The screen changed, so #{index} must be chosen again"))
            }
            // Raw coordinates get the same checks as the control under them.
            AssistantCmd::Tap { x, y }
            | AssistantCmd::DoubleTap { x, y }
            | AssistantCmd::LongPress { x, y, .. } => {
                let time_has_passed = self.moved;
                if time_has_passed {
                    self.refresh(ctx, state).await;
                }
                let now = state.grounder.at_point(*x, *y).cloned();
                // The next question has its answers in the same places.
                let planned = control_at(&self.seen, *x, *y);
                let planned = planned.filter(|_| state.playing && time_has_passed);
                match planned.filter(|planned| game::is_replaced(planned, now.as_ref())) {
                    Some(gone) => Err(format!("{:?} is not there any more", label(gone))),
                    None => Ok(now),
                }
            }
            AssistantCmd::TypeText { .. } | AssistantCmd::PressKey { .. } if self.moved => {
                self.refresh(ctx, state).await;
                Ok(None)
            }
            _ => Ok(None),
        }
    }

    /// Find a label. Right after a step, give the next screen time to appear.
    async fn find(
        &mut self,
        ctx: &PlannerContext<'_>,
        state: &mut PlannerState,
        label: &str,
    ) -> Result<ElementNode, String> {
        let deadline = Instant::now() + FIND_TIMEOUT;
        loop {
            // What was typed into a search is on the screen before its results are.
            let typed = state
                .grounder
                .elements()
                .iter()
                .any(|el| is_typed(el, label));
            let loading = self.moved || typed;
            if loading {
                self.refresh(ctx, state).await;
            }
            if let Some(found) = self.meant_switch(ctx, state, label) {
                return Ok(found);
            }
            if let Some(found) = visible(ctx, state, label) {
                return Ok(found);
            }
            if !loading || Instant::now() >= deadline || ctx.cancel.is_cancelled() {
                break;
            }
            tokio::time::sleep(FIND_PAUSE).await;
        }
        let searched = state.searched.as_deref();
        if searched.is_some_and(|words| words.eq_ignore_ascii_case(label.trim())) {
            return Err(format!(
                "{label:?} is what you searched for. Choose a result."
            ));
        }
        if let Some(found) = self.find_below(ctx, state, label).await {
            return Ok(found);
        }
        if state.uses_compact() && !state.checked_overflow {
            let page = state.compact(ctx);
            if let Some(more) = compact::overflow_button(&page) {
                return Err(format!(
                    "Could not find {label:?} on screen. Try tapping {:?} to see hidden options.",
                    more.name
                ));
            }
        }
        // A similar name is not good enough: it may belong to something else entirely.
        Err(format!("Could not find {label:?} on screen"))
    }

    /// The page "Location" has a title and a switch "Use location". To turn it off,
    /// "Location" can only mean the switch.
    fn meant_switch(
        &self,
        ctx: &PlannerContext<'_>,
        state: &PlannerState,
        label: &str,
    ) -> Option<ElementNode> {
        let page = state.compact(ctx);
        match compact::check_switch(&self.task, &page) {
            SwitchCheck::Wrong(switch) if compact::is_called(switch, label) => {
                state.grounder.by_index(switch.index).cloned()
            }
            // The page "Do Not Disturb" has a button "Turn on now".
            SwitchCheck::Offered { page, button } if compact::is_called(page, label) => {
                state.grounder.by_index(button.index).cloned()
            }
            _ => None,
        }
    }

    /// Look for a label further down the list on this page. Models often know what a
    /// page holds before it has been scrolled into view.
    async fn find_below(
        &mut self,
        ctx: &PlannerContext<'_>,
        state: &mut PlannerState,
        label: &str,
    ) -> Option<ElementNode> {
        let mut scrolled = 0;
        while scrolled < MAX_FIND_SCROLLS && self.scroll_list(ctx, state, Way::Down).await {
            scrolled += 1;
            let look = |state: &PlannerState| visible(ctx, state, label);
            if look(state).is_some() {
                return self.at_rest(ctx, state, look).await;
            }
        }
        // Leave the page as the model knows it.
        while scrolled > 0 && self.scroll_list(ctx, state, Way::Up).await {
            scrolled -= 1;
        }
        None
    }

    /// The box in a form that a phone number or an e-mail address belongs into. It may be
    /// further down.
    async fn find_box(
        &mut self,
        ctx: &PlannerContext<'_>,
        state: &mut PlannerState,
        text: &str,
    ) -> Option<ElementNode> {
        let names = compact::box_names(text)?;
        let look =
            |state: &PlannerState| compact::box_called(names, state.grounder.elements()).cloned();
        for _ in 0..MAX_LOOKS_DOWN {
            if look(state).is_some() {
                break;
            }
            if !self.scroll_list(ctx, state, Way::Down).await {
                break;
            }
        }
        match look(state) {
            Some(_) if self.moved => self.at_rest(ctx, state, look).await,
            found => found,
        }
    }

    /// The list may still be gliding: find something where it comes to rest.
    async fn at_rest(
        &mut self,
        ctx: &PlannerContext<'_>,
        state: &mut PlannerState,
        look: impl Fn(&PlannerState) -> Option<ElementNode>,
    ) -> Option<ElementNode> {
        let mut found = look(state)?;
        for _ in 0..MAX_GLIDE_READS {
            tokio::time::sleep(FIND_PAUSE).await;
            self.refresh(ctx, state).await;
            let now = look(state)?;
            if now.cy == found.cy {
                break;
            }
            found = now;
        }
        Some(found)
    }

    /// Move along the list that fills the page by about half its height. `false` if
    /// there is none, or if this is its end.
    async fn scroll_list(
        &mut self,
        ctx: &PlannerContext<'_>,
        state: &mut PlannerState,
        way: Way,
    ) -> bool {
        if ctx.mode != AssistantMode::Act || ctx.cancel.is_cancelled() {
            return false;
        }
        let Some(list) = longest_list(state.grounder.elements()) else {
            return false;
        };
        let x = list.cx;
        // The finger goes the other way.
        let reach = match way {
            Way::Down => list.height / 4,
            Way::Up => -list.height / 4,
        };
        let swipe = AssistantCmd::Swipe {
            x1: x,
            y1: list.cy + reach,
            x2: x,
            y2: list.cy - reach,
            duration_ms: FIND_SCROLL_MS,
        };
        let before = places(state.grounder.elements());
        let seq = ctx.device.frame_seq();
        if !matches!(ctx.device.execute(swipe).await, ExecOutcome::Executed) {
            return false;
        }
        self.moved = true;
        ctx.device.wait_screen_change(seq).await;
        self.refresh(ctx, state).await;
        places(state.grounder.elements()) != before
    }

    async fn refresh_if_moved(&mut self, ctx: &PlannerContext<'_>, state: &mut PlannerState) {
        if self.moved {
            self.refresh(ctx, state).await;
        }
    }

    /// Read the screen again. `false` if it shows nothing yet.
    async fn refresh(&mut self, ctx: &PlannerContext<'_>, state: &mut PlannerState) -> bool {
        let (activity, elements) = ctx.device.read_activity_and_elements().await;
        let readable = !elements.is_empty();
        // An empty reading means a screen in transition, not an empty screen.
        if readable {
            state.see(&activity, elements);
        }
        readable
    }

    /// Wait for the step to show, and remember it if it did.
    async fn settle(
        &mut self,
        ctx: &PlannerContext<'_>,
        state: &mut PlannerState,
        cmd: &AssistantCmd,
        target: Option<&ElementNode>,
        before: &[ElementNode],
        seq: u64,
    ) {
        crate::assistant::capture::note_assistant_action();
        if is_silent(cmd) {
            self.no_change = false;
            return;
        }
        let mut changed = ctx.device.wait_screen_change(seq).await;
        if !changed {
            // Focus, switches and dialogs can change while the pixels look still.
            let after = ctx.device.elements().await;
            let diff = som::ui_tree_diff_summary(before, &after);
            if diff.changed {
                changed = true;
                let summary = diff.summary_line();
                // An on-phone model reads the new list anyway, and slowly.
                if !summary.is_empty() && !state.on_phone() {
                    self.note.push_str(&summary);
                    self.note.push('\n');
                }
            }
        }
        if taps(cmd) && at_home(state) {
            changed |= self.app_opens(ctx, state, before).await;
        }
        // Pressing the tab that is already open changes nothing, and that is fine.
        let name = target.filter(|_| taps(cmd)).map(label).unwrap_or_default();
        let open = |el: &&ElementNode| el.selected && !name.is_empty() && label(el) == name;
        if !changed && state.grounder.elements().iter().any(|el| open(&el)) {
            self.no_change = false;
            self.note.push_str(&format!("{name} is already open.\n"));
            return;
        }
        self.no_change = !changed;
        if changed {
            learn(state, cmd, target);
        } else {
            self.note.push_str(NO_CHANGE);
            self.note.push('\n');
        }
    }

    /// Wait until the app whose icon was pressed covers the home screen. A model that is
    /// asked before that sees the home screen, and presses the icon once more.
    async fn app_opens(
        &mut self,
        ctx: &PlannerContext<'_>,
        state: &mut PlannerState,
        before: &[ElementNode],
    ) -> bool {
        let deadline = Instant::now() + APP_TIMEOUT;
        let was = places(before);
        while Instant::now() < deadline && !ctx.cancel.is_cancelled() {
            // A folder opens on the home screen itself.
            if self.refresh(ctx, state).await
                && (!at_home(state) || places(state.grounder.elements()) != was)
            {
                return true;
            }
            tokio::time::sleep(FIND_PAUSE).await;
        }
        false
    }
}

fn at_home(state: &PlannerState) -> bool {
    compact::app_name(state.grounder.last_activity()) == "home screen"
}

/// Whether going back once may lead to a search field. Not from a page on which something
/// can be written: that would be lost.
fn steps_back(ctx: &PlannerContext<'_>, state: &PlannerState) -> bool {
    let writes = named(ctx, state, |screen| screen.text_box().cloned()).is_some();
    state.uses_compact() && !state.stepped && !writes && !ctx.cancel.is_cancelled()
}

/// The words that were searched for, while they still stand in the address bar of a browser
/// with the cursor. Below it are suggestions then, and no results.
fn still_typed(state: &PlannerState) -> Option<&str> {
    let words = state.searched.as_deref()?.trim();
    let field = state.grounder.focused()?;
    let same = field.text.trim().eq_ignore_ascii_case(words);
    (same && compact::is_address_bar(field)).then_some(words)
}

/// Whether an app still shows the words in its search box and offers them as a suggestion.
fn only_typed(state: &PlannerState) -> bool {
    let Some(words) = state.searched.as_deref().map(str::trim) else {
        return false;
    };
    let field = state.grounder.focused().filter(|el| el.is_text_input());
    let written = field.is_some_and(|field| {
        field.text.trim().eq_ignore_ascii_case(words) && !compact::is_address_bar(field)
    });
    let same = |el: &ElementNode| !el.is_text_input() && label(el).eq_ignore_ascii_case(words);
    written && state.grounder.elements().iter().any(same)
}

/// The suggestion that says exactly what was searched for.
fn suggestion(state: &PlannerState) -> Option<ElementNode> {
    let words = still_typed(state)?;
    let same = |el: &&ElementNode| {
        !el.is_text_input() && el.enabled && label(el).eq_ignore_ascii_case(words)
    };
    state.grounder.elements().iter().find(same).cloned()
}

/// Whether typed text has a place to go.
fn has_cursor(state: &PlannerState) -> bool {
    let cursor = state.grounder.focused();
    cursor.is_some_and(|el| el.is_text_input() || el.password)
}

/// Whether the screen says what is on it. A game or a drawing says nothing, and may
/// still take typing.
fn lists_controls(state: &PlannerState) -> bool {
    state.grounder.elements().len() > 2
}

/// Why Enter would do nothing good now. It would press whatever button is marked, or
/// send an empty box. Small models press it again when results are slow to appear.
fn enters_nothing(state: &PlannerState) -> Option<String> {
    match state.grounder.focused() {
        Some(field) if field.password => None,
        Some(field) if field.is_text_input() => {
            let written = field.text.trim();
            let empty = written.is_empty() || written == field.hint.trim();
            empty.then(|| "That box is empty. Write search \"text\" to fill it in.".to_owned())
        }
        _ if !lists_controls(state) => None,
        _ => Some("No text box is open, so Enter does nothing. Use what the list shows.".into()),
    }
}

/// Where a phone number or an e-mail address belongs, when the cursor is in another box. A
/// model that was asked to change Sara's number wrote it over her name.
fn better_box(state: &PlannerState, text: &str) -> Option<ElementNode> {
    let names = compact::box_names(text).filter(|_| state.uses_compact())?;
    let here = state.grounder.focused().filter(|el| el.is_text_input())?;
    let there = compact::box_called(names, state.grounder.elements())?;
    (there.index != here.index && !compact::is_box_called(names, here)).then(|| there.clone())
}

/// Why `text` must not go where the cursor is: the last step already filled that box, and
/// the form has others. Typing there again would replace the name with the phone number.
fn already_filled(state: &PlannerState, text: &str) -> Option<String> {
    let typed = state.typed.as_ref().filter(|typed| *typed != text)?;
    let filled = state.grounder.focused().filter(|el| el.text == *typed)?;
    let others: Vec<String> = state
        .grounder
        .elements()
        .iter()
        .filter(|el| el.is_text_input() && el.index != filled.index)
        .map(label)
        .filter(|label| !label.is_empty())
        .take(6)
        .collect();
    (!others.is_empty()).then(|| {
        let others = others.join(", ");
        let more = match longest_list(state.grounder.elements()) {
            Some(_) => ", or one further down",
            None => "",
        };
        format!("This box holds {typed:?} now. Tap the box for {text:?} first: {others}{more}.")
    })
}

/// The control with this label, if it is certain which one is meant.
fn visible(ctx: &PlannerContext<'_>, state: &PlannerState, label: &str) -> Option<ElementNode> {
    // Models are shown names, so an exact one always wins.
    named(ctx, state, |screen| screen.find(label).cloned())
        .or_else(|| match_confident(label, state.grounder.elements()))
        .filter(|found| !is_typed(found, label) && !compact::echoes_search(found, label))
}

/// Whether this is the box in which the label was just typed. A result is meant.
fn is_typed(element: &ElementNode, label: &str) -> bool {
    element.is_text_input() && element.focused && element.text.eq_ignore_ascii_case(label.trim())
}

/// The list that fills most of the page.
fn longest_list(elements: &[ElementNode]) -> Option<&ElementNode> {
    let bottom = elements.iter().map(|el| el.cy + el.height / 2).max()?;
    elements
        .iter()
        .filter(|el| el.is_long_list() && el.height > bottom / 3)
        .max_by_key(|el| i64::from(el.width) * i64::from(el.height))
}

/// Which rows are where, to tell whether a list has moved.
fn places(elements: &[ElementNode]) -> Vec<(String, i32)> {
    elements.iter().map(|el| (label(el), el.cy)).collect()
}

/// The control behind an item of the list that on-phone models see.
fn named(
    ctx: &PlannerContext<'_>,
    state: &PlannerState,
    choose: impl Fn(&compact::CompactScreen) -> Option<compact::Named>,
) -> Option<ElementNode> {
    let index = choose(&state.compact(ctx))?.index;
    state.grounder.by_index(index).cloned()
}

fn taps(cmd: &AssistantCmd) -> bool {
    matches!(
        cmd,
        AssistantCmd::TapElement { .. } | AssistantCmd::TapTarget { .. } | AssistantCmd::Tap { .. }
    )
}

/// Turn item references into coordinates that were just checked.
fn concrete(
    cmd: &AssistantCmd,
    target: Option<&ElementNode>,
    page: &[ElementNode],
) -> Vec<AssistantCmd> {
    let Some(el) = target else {
        return vec![cmd.clone()];
    };
    let (x, y) = aim(el, page);
    match cmd {
        AssistantCmd::TapElement { .. } | AssistantCmd::TapTarget { .. } => {
            vec![AssistantCmd::Tap { x, y }]
        }
        AssistantCmd::LongPressElement { duration_ms, .. }
        | AssistantCmd::LongPressTarget { duration_ms, .. } => {
            let duration_ms = *duration_ms;
            vec![AssistantCmd::LongPress { x, y, duration_ms }]
        }
        AssistantCmd::TypeElement { text, .. } => {
            let typed = AssistantCmd::TypeText { text: text.clone() };
            if el.focused {
                return vec![typed];
            }
            vec![AssistantCmd::Tap { x, y }, typed]
        }
        other => vec![other.clone()],
    }
}

/// The words on a control. Empty for password fields.
fn label(element: &ElementNode) -> String {
    if element.password {
        return String::new();
    }
    [&element.text, &element.content_desc, &element.hint]
        .into_iter()
        .find(|label| !label.trim().is_empty())
        .map(|label| label.trim().chars().take(80).collect())
        .unwrap_or_default()
}

/// A step in words: the label, not an internal number.
fn describe(cmd: &AssistantCmd, target: Option<&ElementNode>) -> String {
    let label = target.map(label).unwrap_or_default();
    match cmd {
        AssistantCmd::PressKey { key } => format!("key {}", key_name(key)),
        AssistantCmd::Stroke(_) => "strokes".to_owned(),
        AssistantCmd::Scroll { dx: 0, dy, .. } => {
            format!("scroll {}", if *dy > 0 { "down" } else { "up" })
        }
        _ if label.is_empty() => cmd.to_canonical(),
        AssistantCmd::TypeElement { text, .. } => format!("type \"{text}\" into \"{label}\""),
        _ if taps(cmd) && target.is_some_and(compact::is_video) => {
            format!("play video \"{label}\"")
        }
        _ if taps(cmd) => format!("tap \"{label}\""),
        _ => cmd.to_canonical(),
    }
}

/// Draw over the screen what a live model describes, one shape for each line. It sees the
/// screen in a picture, so its numbers are shares of the screen, from 0 to 1000.
pub async fn draw_shapes(
    ctx: &PlannerContext<'_>,
    state: &mut PlannerState,
    shapes: &str,
    on_event: Sink<'_>,
) -> String {
    let (activity, elements) = ctx.device.read_activity_and_elements().await;
    state.see(&activity, elements);
    state.budget.new_turn();
    let (width, height) = ctx.size();
    let mut problems = Vec::new();
    for shape in shapes
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
    {
        let line = format!("draw {}", shape.trim_start_matches("draw "));
        let drawn = match parse_command_line(&line, width, height, CoordSpace::Norm1000) {
            Ok(Some(AssistantCmd::Draw(draw))) => annotate(state, &draw, on_event),
            Ok(_) => Err("no shape".to_owned()),
            Err(err) => Err(err),
        };
        if let Err(problem) = drawn {
            problems.push(format!("{shape}: {problem}"));
        }
    }
    match problems.is_empty() {
        true => "Drawn. The user sees it now, until the page moves.".to_owned(),
        false => format!("Not drawn: {}", problems.join("; ")),
    }
}

/// Paint one shape for the user, or say why not.
fn annotate(state: &mut PlannerState, draw: &DrawCmd, on_event: Sink<'_>) -> Result<(), String> {
    if draw.has_user_text() && asks_for_secret(&draw.text) {
        on_event(PlannerEvent::Notice(
            "I won't show that: it looks like a credential".to_owned(),
        ));
        return Err("nobody may ask the user for a password or a code".to_owned());
    }
    state.budget.check(draw, mesa_core::now_ms())?;
    let (control, wanted) = match &draw.place {
        Place::Element(index) => {
            let control = state.grounder.by_index(*index).cloned();
            (control, format!("#{index}"))
        }
        Place::Named(name) => {
            let control = match_confident(name, state.grounder.elements());
            (control, format!("{name:?}"))
        }
        Place::None | Place::Points(_) => (None, String::new()),
    };
    if control.is_none() && !wanted.is_empty() {
        return Err(format!("{wanted} is not on the screen"));
    }
    on_event(PlannerEvent::Draw(vec![draw_item(draw, control.as_ref())]));
    Ok(())
}

/// Note a step that changed the screen. It is only stored once the whole task
/// is done, so a wrong tap is never replayed.
fn learn(state: &mut PlannerState, cmd: &AssistantCmd, target: Option<&ElementNode>) {
    if !state.action_memory_enabled || state.memory.is_none() {
        return;
    }
    let (goal, params) = &state.current_goal;
    let (package, screen_sig) = &state.current_screen;
    if goal.is_empty() || package.is_empty() {
        return;
    }
    let Some((action_template, target_sig)) = memory::templatize_action(cmd, target, params) else {
        return;
    };
    let slots: Vec<String> = (0..params.len()).map(|i| format!("arg{i}")).collect();
    let edge = ActionEdge {
        id: memory::action_edge_id(package, screen_sig, goal, &action_template, &target_sig),
        package: package.clone(),
        screen_sig: screen_sig.clone(),
        goal_template: goal.clone(),
        action_template,
        target_sig,
        param_slots_json: serde_json::to_string(&slots).unwrap_or_else(|_| "[]".to_owned()),
        success_count: 1,
        last_used_ms: mesa_core::now_ms() as i64,
    };
    state.learned.push(edge);
}

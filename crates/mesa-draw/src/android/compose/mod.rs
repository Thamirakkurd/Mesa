//! Compose: what the functions of the app put on the screen, and what they remember.

pub mod bridge;
mod effect;
mod entries;
mod layout;
mod material;
mod modify;
mod navigate;
pub mod paint;
mod text;
mod theme;
pub mod ui;
mod write;

pub use self::material::default_of;

pub fn paddings_of([start, top, end, bottom]: [f64; 4]) -> Val {
    layout::paddings(start, top, end, bottom)
}

pub fn no_paddings() -> Val {
    layout::paddings(0.0, 0.0, 0.0, 0.0)
}

use std::collections::hash_map::DefaultHasher;
use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::rc::Rc;

use self::layout::Above;
use self::ui::{Kind, Room, Ui};
use super::library::flow::Watcher;
use super::modifier::{Mod, Tell};
use super::run::{Leave, Ran, Run};
use super::scope::Scope;
use super::value::{changes, Args, Val};
use crate::kotlin::ast::{Function, Name};

/// The icons and shapes that the page needs, and what moves in it.
pub const STYLES: &str = include_str!("compose.css");
pub const SCRIPT: &str = include_str!("compose.js");

/// So long a page can stand while the app works beside it.
const LONGEST_MS: u64 = 1000;

/// A page as it was drawn last, how often something had changed by then, and when that was.
struct Drawn {
    page: String,
    changes: u64,
    clock: u64,
}

/// Something remembered from one drawing to the next.
struct Slot {
    value: Val,
    keys: Vec<Val>,
    /// The drawing in which it was asked for last.
    seen: u64,
}

/// All that is on the screen.
pub struct Compose {
    /// The function with which the app starts, as it was given to `setContent`.
    pub root: Option<Val>,
    pub drawing: bool,
    /// The things of each part that is being drawn now, the outermost first.
    out: Vec<Vec<Ui>>,
    /// The way to the part that is being drawn, as a number.
    way: u64,
    counts: HashMap<(u64, u64), u64>,
    slots: HashMap<u64, Slot>,
    /// Which drawing this is.
    nth: u64,
    /// The values of `CompositionLocalProvider`, the innermost last.
    locals: HashMap<Name, Vec<Val>>,
    room: Vec<Room>,
    /// The width and the height of the screen.
    pub screen: (f64, f64),
    actions: Vec<(Val, Tell)>,
    /// Dialogs and menus, on top of everything.
    above: Vec<Above>,
    /// Lines that the app paints now.
    pub canvas: Vec<String>,
    /// Who began the work that is done now.
    pub working: Option<u64>,
    pub watchers: Vec<Watcher>,
    /// A short message, and when it goes away.
    pub toast: Option<(String, u64)>,
    /// What going back does.
    back: Vec<Val>,
    /// The page, until a finger touches it.
    drawn: Option<Drawn>,
    /// How the dialog that lies on top goes away.
    away: Option<Val>,
    /// The families of letters that the app brings: their names and files.
    pub fonts: Vec<(String, std::path::PathBuf)>,
    /// Which fonts with signs are on the page.
    pub signs: Vec<&'static str>,
    /// What is written now goes from right to left.
    is_turned: bool,
    /// The pictures of the app that are on the page, as addresses.
    pub pictures: Vec<String>,
    /// Things that were drawn and wait for a place: a field in what the app draws around it.
    held: Vec<Ui>,
    /// Something in the part that is being drawn changes little by little.
    moves: Vec<bool>,
}

impl Default for Compose {
    fn default() -> Self {
        Self {
            root: None,
            drawing: false,
            out: Vec::new(),
            way: 0,
            counts: HashMap::new(),
            slots: HashMap::new(),
            nth: 0,
            locals: HashMap::new(),
            room: Vec::new(),
            screen: (392.0, 780.0),
            actions: Vec::new(),
            above: Vec::new(),
            canvas: Vec::new(),
            is_turned: false,
            working: None,
            watchers: Vec::new(),
            toast: None,
            back: Vec::new(),
            drawn: None,
            away: None,
            fonts: Vec::new(),
            signs: Vec::new(),
            pictures: Vec::new(),
            held: Vec::new(),
            moves: Vec::new(),
        }
    }
}

pub fn number_of(what: impl Hash) -> u64 {
    let mut hasher = DefaultHasher::new();
    what.hash(&mut hasher);
    hasher.finish()
}

impl Run {
    // ---- pages ----

    /// The page as it is now.
    pub fn page(&mut self) -> String {
        // Most of what an app does by itself, such as looking at a clock, changes nothing.
        let known = self.ui.drawn.take();
        let mut drawn = known.unwrap_or_else(|| self.draw_now());
        // What was put off can change what there is to see.
        for _ in 0..6 {
            self.tell_watchers();
            let any = self.do_later();
            if self.is_out_of_date(&drawn) {
                drawn = self.draw_now();
            }
            if !any {
                break;
            }
        }
        let page = drawn.page.clone();
        self.ui.drawn = Some(drawn);
        page
    }

    fn draw_now(&mut self) -> Drawn {
        let page = self.draw();
        Drawn {
            page,
            changes: changes(),
            clock: self.clock,
        }
    }

    fn is_out_of_date(&self, drawn: &Drawn) -> bool {
        let is_over = |(_, until): &(String, u64)| *until <= self.clock;
        drawn.changes != changes()
            || self.ui.toast.as_ref().is_some_and(is_over)
            // Not everything that an app can change is known here.
            || self.clock >= drawn.clock + LONGEST_MS
    }

    fn draw(&mut self) -> String {
        let Some(root) = self.ui.root.clone() else {
            return String::new();
        };
        self.fresh(false);
        self.ui.nth += 1;
        self.ui.drawing = true;
        self.ui.counts.clear();
        self.ui.locals.clear();
        self.ui.actions.clear();
        self.ui.above.clear();
        self.ui.held.clear();
        self.ui.back.clear();
        self.ui.way = 0;
        self.ui.moves = vec![false];
        let (w, h) = self.ui.screen;
        let whole = Room {
            w: Some(w),
            h: Some(h),
        };
        self.ui.room = vec![whole];
        self.ui.out = vec![Vec::new()];
        if self.views.is_on {
            let (shown, above) = self.draw_views(&root);
            self.ui.drawing = false;
            self.forget();
            return self.write_page(shown, above);
        }
        let ran = self.call(&root, Args::default());
        if let Err(leave) = ran {
            self.note(&leave, "the app");
        }
        // Of a page that was not finished, there is at least the beginning.
        while self.ui.out.len() > 1 {
            let last = self.ui.out.pop().unwrap_or_default();
            if let Some(around) = self.ui.out.last_mut() {
                around.extend(last);
            }
        }
        let shown = self.ui.out.pop().unwrap_or_default();
        self.ui.drawing = false;
        self.forget();
        let above = std::mem::take(&mut self.ui.above);
        self.write_page(shown, above)
    }

    pub(crate) fn note(&mut self, leave: &Leave, part: &str) {
        let why = match leave {
            Leave::Throw(thrown) => format!("{} in {part}", super::run::name_of(thrown)),
            Leave::Stop => {
                let last = self.stopped.take().unwrap_or_else(|| part.to_owned());
                format!("too long: {last}")
            }
            _ => return,
        };
        self.miss(&why);
    }

    /// Let go of what nobody asked for in this drawing.
    fn forget(&mut self) {
        let nth = self.ui.nth;
        let gone: Vec<u64> = self
            .ui
            .slots
            .iter()
            .filter(|(_, slot)| slot.seen != nth)
            .map(|(id, _)| *id)
            .collect();
        for id in gone {
            self.ui.slots.remove(&id);
            self.end_work_of(id);
        }
    }

    fn end_work_of(&mut self, id: u64) {
        self.later.retain(|work| work.owner != Some(id));
        self.ui.watchers.retain(|one| one.owner != Some(id));
    }

    /// The user has touched something: do what belongs to the innermost of these.
    pub fn act(&mut self, numbers: &[usize], value: &str) {
        self.ui.drawn = None;
        let action = numbers.first().and_then(|n| self.ui.actions.get(*n));
        let Some((work, tell)) = action.cloned() else {
            return;
        };
        let told = match tell {
            Tell::Nothing => Args::default(),
            Tell::Words => Args::of(vec![Val::text(value)]),
            Tell::Field => {
                let end = Val::Int(value.chars().count() as i64);
                let at = Val::thing("TextRange", vec![("start", end.clone()), ("end", end)]);
                let fields = vec![("text", Val::text(value)), ("selection", at)];
                Args::of(vec![Val::thing("TextFieldValue", fields)])
            }
            Tell::Bool(b) => Args::of(vec![Val::Bool(b)]),
            Tell::Number(from, to) => {
                let part: f64 = value.parse().unwrap_or(0.0);
                Args::of(vec![Val::Float(from + (to - from) * part / 1000.0)])
            }
            Tell::Page(state) => {
                if let (Val::Thing(thing), Ok(page)) = (&state, value.parse()) {
                    super::run::set_part(thing, "currentPage", Val::Int(page));
                }
                return;
            }
            Tell::Pull => {
                self.pulled(numbers, value.parse().unwrap_or(0.0));
                return;
            }
            Tell::Value(ref value) => Args::of(vec![value.clone()]),
        };
        // The button of the keyboard is one key of many.
        if matches!(tell, Tell::Nothing) && value.len() > 1 && value != "Enter" && is_key(value) {
            return;
        }
        self.fresh(true);
        if let Err(leave) = self.call(&work, told) {
            self.note(&leave, "a touch");
        }
    }

    /// Tell all who follow the finger how far it went, before and after the list has moved.
    /// They stand around each other: before it the outermost one hears of it first.
    fn pulled(&mut self, numbers: &[usize], down: f64) {
        let follows = |n: &usize| match self.ui.actions.get(*n) {
            Some((who, Tell::Pull)) => Some(who.clone()),
            _ => None,
        };
        let inner: Vec<Val> = numbers.iter().filter_map(follows).collect();
        let y = down * super::library::number::DENSITY;
        let source = || Val::Lib("NestedScrollSource.UserInput".into());
        let none = || effect::offset(0.0, 0.0);
        let before = vec![effect::offset(0.0, y), source()];
        let after = vec![none(), effect::offset(0.0, y), source()];
        let all = inner.iter().rev().map(|who| (who, "onPreScroll", &before));
        let all = all.chain(inner.iter().map(|who| (who, "onPostScroll", &after)));
        let scope = Scope::new(0, None);
        self.fresh(true);
        for (who, name, args) in all {
            if let Err(leave) = self.method(who, name, Args::of(args.clone()), &scope) {
                self.note(&leave, name);
            }
        }
    }

    // ---- parts ----

    /// Draw a part of the interface with a name of its own among those around it.
    pub(super) fn group<T>(&mut self, name: u64, draw: impl FnOnce(&mut Self) -> T) -> T {
        let around = self.ui.way;
        let count = self.ui.counts.entry((around, name)).or_default();
        *count += 1;
        self.ui.way = number_of((around, name, *count));
        self.ui.moves.push(false);
        let drawn = draw(self);
        self.ui.moves.pop();
        self.ui.way = around;
        drawn
    }

    /// A function of the app with `@Composable`.
    pub(crate) fn in_part(
        &mut self,
        function: &Rc<Function>,
        args: Args,
        scope: &Rc<Scope>,
    ) -> Ran {
        let deep = (self.ui.out.len(), self.ui.room.len());
        let ran = self.group(number_of(&function.name), |run| {
            run.run_function(function, args, scope)
        });
        match ran {
            Err(leave @ Leave::Throw(_)) => {
                // Only this part is missing then.
                self.note(&leave, &function.name);
                self.ui.out.truncate(deep.0);
                self.ui.room.truncate(deep.1);
                Ok(Val::Unit)
            }
            other => other,
        }
    }

    /// Put something on the screen.
    pub(super) fn show(&mut self, mut ui: Ui, args: &Args) {
        ui.place = (args.file, args.line);
        if self.ui.moves.last() == Some(&true) {
            ui.mods.insert(0, Mod::Moves);
        }
        if let Some(last) = self.ui.out.last_mut() {
            last.push(ui);
        }
    }

    pub(super) fn moves_now(&mut self) {
        if let Some(last) = self.ui.moves.last_mut() {
            *last = true;
        }
    }

    /// What `content` puts on the screen inside of something with these modifiers.
    pub(super) fn inside(
        &mut self,
        mods: &[Mod],
        content: &Val,
        this: Option<Val>,
        given: Vec<Val>,
    ) -> Result<Vec<Ui>, Leave> {
        if !content.is_function() {
            return Ok(Vec::new());
        }
        let room = self.room().within(mods);
        self.ui.room.push(room);
        self.ui.out.push(Vec::new());
        let ran = self.group(1, |run| run.call_on(content, this, Args::of(given)));
        self.ui.room.pop();
        let children = self.ui.out.pop().unwrap_or_default();
        ran?;
        Ok(children)
    }

    pub(super) fn room(&self) -> Room {
        self.ui
            .room
            .last()
            .copied()
            .unwrap_or(Room { w: None, h: None })
    }

    /// Something of a library that nobody knows: only what is in it.
    pub(crate) fn unknown_part(&mut self, args: &Args) -> Ran {
        let given = args
            .all
            .iter()
            .find(|(name, _)| name.as_deref() == Some("content"));
        let content = given.map_or_else(|| args.last(), |(_, value)| value.clone());
        let mods = args.all.iter().find_map(|(name, value)| match value {
            Val::Modifier(mods) if name.as_deref().is_none_or(|name| name == "modifier") => {
                Some(mods.to_vec())
            }
            _ => None,
        });
        let mods = mods.unwrap_or_default();
        let children = self.inside(&mods, &content, None, Vec::new())?;
        self.show(Ui::stack(mods, children), args);
        Ok(Val::Unit)
    }

    // ---- what is remembered ----

    /// The number of the next slot of the part that is being drawn.
    fn next_slot(&mut self, name: &str) -> u64 {
        let way = self.ui.way;
        let name = number_of((name, "slot"));
        let count = self.ui.counts.entry((way, name)).or_default();
        *count += 1;
        number_of((way, name, *count))
    }

    /// The value from before, or a new one if there is none or if a key has changed.
    pub(super) fn remember(
        &mut self,
        kind: &str,
        keys: &[Val],
        make: impl FnOnce(&mut Self) -> Ran,
    ) -> Ran {
        let hint = self.take_hint();
        let id = self.next_slot(hint.as_deref().unwrap_or(kind));
        let nth = self.ui.nth;
        if let Some(slot) = self.ui.slots.get_mut(&id) {
            slot.seen = nth;
            if same_keys(&slot.keys, keys) {
                return Ok(slot.value.clone());
            }
        }
        let value = make(self)?;
        if let Some(hint) = &hint {
            self.fill(&value, None, hint, 0);
        }
        let slot = Slot {
            value: value.clone(),
            keys: keys.iter().map(kept).collect(),
            seen: nth,
        };
        self.ui.slots.insert(id, slot);
        Ok(value)
    }

    /// `LaunchedEffect(key) { … }`: do it once, and again if a key has changed.
    pub(super) fn effect(&mut self, keys: &[Val], work: Val, this: Option<Val>) {
        let id = self.next_slot("effect");
        let nth = self.ui.nth;
        if let Some(slot) = self.ui.slots.get_mut(&id) {
            slot.seen = nth;
            if same_keys(&slot.keys, keys) {
                return;
            }
        }
        self.end_work_of(id);
        self.put_off_with(work, this, Args::default(), Some(id), 0);
        let slot = Slot {
            value: Val::Unit,
            keys: keys.iter().map(kept).collect(),
            seen: nth,
        };
        self.ui.slots.insert(id, slot);
    }

    // ---- values for everything below ----

    /// `LocalName.current`
    pub(crate) fn local(&mut self, name: &str) -> Val {
        if let Some(value) = self.ui.locals.get(name).and_then(|all| all.last()) {
            return value.clone();
        }
        self.known_local(name)
    }

    /// Draw with other values for some locals.
    pub(super) fn with_locals<T>(
        &mut self,
        values: Vec<(Name, Val)>,
        draw: impl FnOnce(&mut Self) -> T,
    ) -> T {
        let names: Vec<Name> = values.iter().map(|(name, _)| name.clone()).collect();
        for (name, value) in values {
            self.ui.locals.entry(name).or_default().push(value);
        }
        let drawn = draw(self);
        for name in names {
            if let Some(all) = self.ui.locals.get_mut(&name) {
                all.pop();
            }
        }
        drawn
    }

    /// The number with which the page asks for `work`.
    pub(super) fn action(&mut self, work: &Val, tell: Tell) -> usize {
        self.ui.actions.push((work.clone(), tell));
        self.ui.actions.len() - 1
    }

    /// Going back: `true` if the app did something.
    pub fn go_back(&mut self) -> bool {
        self.ui.drawn = None;
        if self.views.is_on {
            return self.screen_back();
        }
        let work = self.ui.away.clone().or(self.ui.back.last().cloned());
        let Some(work) = work else {
            return self.end_screen();
        };
        self.fresh(true);
        let _ = self.call(&work, Args::default());
        true
    }

    /// Something of the page itself, such as a message.
    pub(super) fn notice(&mut self) -> Option<Ui> {
        let (text, until) = self.ui.toast.clone()?;
        if self.clock >= until {
            self.ui.toast = None;
            return None;
        }
        Some(Ui::new(
            Kind::Markup(format!(
                "<div class=\"toast\">{}</div>",
                crate::run::node::escape(&text)
            )),
            Vec::new(),
            Vec::new(),
        ))
    }
}

fn is_key(value: &str) -> bool {
    let named = [
        "Arrow",
        "Page",
        "Back",
        "Shift",
        "Control",
        "Alt",
        "Unidentified",
        "Process",
    ];
    named.iter().any(|name| value.starts_with(name)) || matches!(value, "Tab" | "Home" | "End")
}

/// A key as it is now. A list can be changed later.
fn kept(key: &Val) -> Val {
    match key {
        Val::List(all) => Val::list(all.borrow().clone()),
        Val::Set(all) => Val::Set(Rc::new(all.borrow().clone().into())),
        Val::Map(all) => Val::Map(Rc::new(all.borrow().clone().into())),
        other => other.clone(),
    }
}

fn same_keys(before: &[Val], now: &[Val]) -> bool {
    before.len() == now.len() && before.iter().zip(now).all(|(a, b)| a.same(b))
}

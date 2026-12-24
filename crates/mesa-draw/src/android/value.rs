//! What a piece of Kotlin gives.

use std::cell::{Cell, RefCell};
use std::cmp::Ordering;
use std::rc::Rc;

use super::color::Color;
use super::modifier::Mod;
use super::scope::Scope;
use crate::kotlin::ast::{Class, Function, Name, Type};

pub type Items = Rc<RefCell<Vec<Val>>>;
pub type Pairs = Rc<RefCell<Vec<(Val, Val)>>>;

#[derive(Clone)]
pub enum Val {
    Null,
    Unit,
    Bool(bool),
    Int(i64),
    Float(f64),
    Char(char),
    Text(Name),
    List(Items),
    Set(Items),
    Map(Pairs),
    Dp(f64),
    Sp(f64),
    Color(Color),
    Modifier(Rc<Vec<Mod>>),
    /// Something of a class of the app.
    Object(Rc<Object>),
    /// A class of the app itself.
    Class(Rc<Class>),
    Closure(Rc<Closure>),
    /// `::name` and `value::name`
    Reference(Rc<(Option<Val>, Name)>),
    /// Something of a library, with its parts.
    Thing(Rc<Thing>),
    /// A value that the interface follows.
    State(Rc<State>),
    /// A name of a library, such as `Alignment.Center`. It is there, but only its name is known.
    Lib(Name),
    /// It comes from outside, so nobody knows it. It counts as nothing.
    Unknown(Name),
}

pub struct Object {
    pub class: Rc<Class>,
    pub fields: RefCell<Vec<(Name, Field)>>,
    /// What could be seen where it was made.
    pub scope: Option<Rc<Scope>>,
    /// The name and the place of a value of an enum.
    pub entry: Option<(Name, usize)>,
}

#[derive(Clone)]
pub struct Field {
    pub value: Val,
    /// `by`: the value is asked for its value.
    pub by: bool,
}

pub struct Closure {
    pub function: Rc<Function>,
    pub scope: Rc<Scope>,
    /// Its object, for a function of a class.
    pub this: Option<Val>,
}

pub struct Thing {
    pub kind: Name,
    pub fields: RefCell<Vec<(Name, Val)>>,
}

pub struct State {
    value: RefCell<Val>,
    /// It is worked out anew each time.
    pub from: Option<From>,
}

/// How the value of a state comes from others.
pub enum From {
    /// `derivedStateOf { … }`
    Work(Val),
    /// The function that is given the values of the others.
    Others(Vec<Val>, Val),
    /// The value of another, or this one as long as nobody knows it.
    Or(Val, Val),
    /// A flow in a flow.
    Inside(Val, Val),
}

/// What is given to a function.
#[derive(Clone, Default)]
pub struct Args {
    pub all: Vec<(Option<Name>, Val)>,
    pub types: Vec<Type>,
    /// The last one stood behind the brackets.
    pub trailing: bool,
    pub line: u32,
    pub file: u32,
}

/// Arguments by the names of the parameters.
pub struct Given {
    names: &'static str,
    values: Vec<Option<Val>>,
}

impl Args {
    pub fn of(all: Vec<Val>) -> Self {
        Self {
            all: all.into_iter().map(|value| (None, value)).collect(),
            ..Self::default()
        }
    }

    /// The parameters are called `names`. A function behind the brackets is the last of them.
    pub fn named(&self, names: &'static str) -> Given {
        let words: Vec<&str> = names.split(' ').collect();
        let mut values: Vec<Option<Val>> = vec![None; words.len()];
        let mut next = 0;
        let last = self.all.len();
        for (at, (name, value)) in self.all.iter().enumerate() {
            let place = match name {
                Some(name) => words.iter().position(|word| *word == &**name),
                None if self.trailing && at + 1 == last => Some(words.len() - 1),
                None => {
                    next += 1;
                    Some(next - 1)
                }
            };
            if let Some(place) = place.filter(|place| *place < values.len()) {
                values[place] = Some(value.clone());
            }
        }
        Given { names, values }
    }

    /// The one at a place, whatever its name is.
    pub fn at(&self, place: usize) -> Val {
        self.all.get(place).map_or(Val::Null, |(_, v)| v.clone())
    }

    pub fn first(&self) -> Val {
        self.at(0)
    }

    pub fn last(&self) -> Val {
        self.all.last().map_or(Val::Null, |(_, v)| v.clone())
    }

    pub fn len(&self) -> usize {
        self.all.len()
    }

    pub fn values(&self) -> Vec<Val> {
        self.all.iter().map(|(_, value)| value.clone()).collect()
    }

    pub fn has(&self, name: &str) -> bool {
        self.all
            .iter()
            .any(|(known, _)| known.as_deref() == Some(name))
    }
}

impl Given {
    /// `None`: it was not given, or nothing was.
    pub fn get(&self, name: &str) -> Option<&Val> {
        let place = self.names.split(' ').position(|word| word == name)?;
        let value = self.values[place].as_ref()?;
        (!value.is_nothing()).then_some(value)
    }

    pub fn val(&self, name: &str) -> Val {
        self.get(name).cloned().unwrap_or(Val::Null)
    }

    pub fn text(&self, name: &str) -> Option<String> {
        self.get(name).map(Val::shown)
    }

    pub fn float(&self, name: &str) -> Option<f64> {
        self.get(name).and_then(Val::float)
    }

    /// Whether it is so, or `or` if nobody said it.
    pub fn is(&self, name: &str, or: bool) -> bool {
        match self.get(name) {
            Some(Val::Bool(b)) => *b,
            _ => or,
        }
    }
}

impl Val {
    pub fn text(text: impl AsRef<str>) -> Self {
        Self::Text(text.as_ref().into())
    }

    pub fn list(all: Vec<Val>) -> Self {
        Self::List(Rc::new(RefCell::new(all)))
    }

    /// A set keeps the order in which things came.
    pub fn set(all: Vec<Val>) -> Self {
        let mut one_each: Vec<Val> = Vec::with_capacity(all.len());
        for value in all {
            if !one_each.iter().any(|known| known.same(&value)) {
                one_each.push(value);
            }
        }
        Self::Set(Rc::new(RefCell::new(one_each)))
    }

    pub fn map(all: Vec<(Val, Val)>) -> Self {
        let mut one_each: Vec<(Val, Val)> = Vec::with_capacity(all.len());
        for (key, value) in all {
            match one_each.iter_mut().find(|(known, _)| known.same(&key)) {
                Some((_, held)) => *held = value,
                None => one_each.push((key, value)),
            }
        }
        Self::Map(Rc::new(RefCell::new(one_each)))
    }

    pub fn thing(kind: &str, fields: Vec<(&str, Val)>) -> Self {
        let fields = fields.into_iter().map(|(name, value)| (name.into(), value));
        Self::Thing(Rc::new(Thing {
            kind: kind.into(),
            fields: RefCell::new(fields.collect()),
        }))
    }

    pub fn pair(first: Val, second: Val) -> Self {
        Self::thing("Pair", vec![("first", first), ("second", second)])
    }

    pub fn state(value: Val) -> Self {
        Self::State(Rc::new(State {
            value: RefCell::new(value),
            from: None,
        }))
    }

    pub fn state_from(from: From) -> Self {
        Self::State(Rc::new(State {
            value: RefCell::new(Val::Null),
            from: Some(from),
        }))
    }

    pub fn unknown(what: &str) -> Self {
        Self::Unknown(what.into())
    }

    /// A color from its numbers, as in `Color(0xFF00FF00)`.
    pub fn modifier(all: Vec<Mod>) -> Self {
        Self::Modifier(Rc::new(all))
    }

    /// `null`, or something that nobody knows.
    pub fn is_nothing(&self) -> bool {
        matches!(self, Self::Null | Self::Unknown(_))
    }

    pub fn is_true(&self) -> bool {
        matches!(self, Self::Bool(true))
    }

    pub fn is_function(&self) -> bool {
        // Something that was drawn already is put on the screen by calling it.
        matches!(self, Self::Closure(_) | Self::Reference(_)) || self.is_thing("Shown")
    }

    pub fn int(&self) -> Option<i64> {
        match self {
            Self::Int(n) => Some(*n),
            Self::Float(n) => Some(*n as i64),
            Self::Char(c) => Some(i64::from(u32::from(*c))),
            _ => None,
        }
    }

    /// Any number, also one with a unit.
    pub fn float(&self) -> Option<f64> {
        match self {
            Self::Int(n) => Some(*n as f64),
            Self::Float(n) | Self::Dp(n) | Self::Sp(n) => Some(*n),
            _ => None,
        }
    }

    /// The field of a thing.
    pub fn part(&self, name: &str) -> Option<Val> {
        let Self::Thing(thing) = self else {
            return None;
        };
        let fields = thing.fields.borrow();
        let found = fields.iter().find(|(known, _)| **known == *name);
        found.map(|(_, value)| value.clone())
    }

    pub fn is_thing(&self, kind: &str) -> bool {
        matches!(self, Self::Thing(thing) if *thing.kind == *kind)
    }

    /// The last word of a name from a library: `Center` for `Alignment.Center`.
    pub fn word(&self) -> &str {
        match self {
            Self::Lib(name) => name.rsplit('.').next().unwrap_or(""),
            _ => "",
        }
    }

    /// Everything in it, for what can be gone through.
    pub fn items(&self) -> Option<Vec<Val>> {
        Some(match self {
            Self::List(all) | Self::Set(all) => all.borrow().clone(),
            Self::Map(all) => {
                let entry = |(key, value): &(Val, Val)| entry(key.clone(), value.clone());
                all.borrow().iter().map(entry).collect()
            }
            Self::Text(text) => text.chars().map(Val::Char).collect(),
            Self::Thing(thing) if &*thing.kind == "Range" => {
                let number = |name: &str| self.part(name).and_then(|v| v.int()).unwrap_or(0);
                let (from, to, step) = (number("start"), number("endInclusive"), number("step"));
                let is_char = matches!(self.part("start"), Some(Val::Char(_)));
                let mut all = Vec::new();
                let mut at = from;
                while step != 0 && all.len() < 10_000 && (at - to) * step.signum() <= 0 {
                    all.push(if is_char {
                        Val::Char(char::from_u32(at as u32).unwrap_or(' '))
                    } else {
                        Val::Int(at)
                    });
                    at += step;
                }
                all
            }
            _ => return None,
        })
    }

    /// Things that hold each other in a circle are compared to a certain depth only.
    pub fn same(&self, other: &Self) -> bool {
        deeper(|| self.is_same(other)).unwrap_or(false)
    }

    fn is_same(&self, other: &Self) -> bool {
        let items = |a: &Items, b: &Items| {
            if Rc::ptr_eq(a, b) {
                return true;
            }
            let (a, b) = (a.borrow(), b.borrow());
            a.len() == b.len() && a.iter().zip(b.iter()).all(|(a, b)| a.same(b))
        };
        match (self, other) {
            // What nobody knows counts as nothing.
            (Self::Null | Self::Unknown(_), Self::Null | Self::Unknown(_)) => true,
            (Self::Unit, Self::Unit) => true,
            (Self::Bool(a), Self::Bool(b)) => a == b,
            (Self::Int(a), Self::Int(b)) => a == b,
            (Self::Char(a), Self::Char(b)) => a == b,
            (Self::Text(a), Self::Text(b)) | (Self::Lib(a), Self::Lib(b)) => a == b,
            (Self::Color(a), Self::Color(b)) => a == b,
            (Self::List(a), Self::List(b)) => items(a, b),
            (Self::Set(a), Self::Set(b)) => {
                let (a, b) = (a.borrow(), b.borrow());
                a.len() == b.len() && a.iter().all(|a| b.iter().any(|b| a.same(b)))
            }
            (Self::Map(a), Self::Map(b)) => {
                let (a, b) = (a.borrow(), b.borrow());
                a.len() == b.len()
                    && a.iter()
                        .all(|(k, v)| b.iter().any(|(l, w)| k.same(l) && v.same(w)))
            }
            (Self::Object(a), Self::Object(b)) => Rc::ptr_eq(a, b) || a.same(b),
            (Self::Class(a), Self::Class(b)) => Rc::ptr_eq(a, b),
            (Self::Closure(a), Self::Closure(b)) => {
                Rc::ptr_eq(&a.function, &b.function) && Rc::ptr_eq(&a.scope, &b.scope)
            }
            (Self::Thing(a), Self::Thing(b)) => {
                if Rc::ptr_eq(a, b) {
                    return true;
                }
                let (x, y) = (a.fields.borrow(), b.fields.borrow());
                a.kind == b.kind
                    && x.len() == y.len()
                    && x.iter().zip(y.iter()).all(|(x, y)| x.1.same(&y.1))
            }
            (Self::State(a), Self::State(b)) => Rc::ptr_eq(a, b),
            _ => match (self.float(), other.float()) {
                (Some(a), Some(b)) => (a - b).abs() < f64::EPSILON,
                _ => false,
            },
        }
    }

    pub fn order(&self, other: &Self) -> Ordering {
        match (self, other) {
            (Self::Text(a), Self::Text(b)) => a.cmp(b),
            (Self::Int(a), Self::Int(b)) => a.cmp(b),
            (Self::Char(a), Self::Char(b)) => a.cmp(b),
            (Self::Bool(a), Self::Bool(b)) => a.cmp(b),
            (Self::Null, Self::Null) => Ordering::Equal,
            (Self::Null, _) => Ordering::Less,
            (_, Self::Null) => Ordering::Greater,
            (Self::Object(a), Self::Object(b)) => match (&a.entry, &b.entry) {
                (Some((_, a)), Some((_, b))) => a.cmp(b),
                _ => Ordering::Equal,
            },
            _ => match (self.float(), other.float()) {
                (Some(a), Some(b)) => a.partial_cmp(&b).unwrap_or(Ordering::Equal),
                _ => Ordering::Equal,
            },
        }
    }

    /// Like `toString()` for everything that does not need the app itself for it.
    pub fn shown(&self) -> String {
        deeper(|| self.as_shown()).unwrap_or_default()
    }

    fn as_shown(&self) -> String {
        match self {
            Self::Null => "null".to_owned(),
            Self::Bool(b) => b.to_string(),
            Self::Int(n) => n.to_string(),
            Self::Float(n) => decimal(*n),
            Self::Char(c) => c.to_string(),
            Self::Text(text) => text.to_string(),
            Self::Dp(n) => format!("{}.dp", decimal(*n)),
            Self::Sp(n) => format!("{}.sp", decimal(*n)),
            Self::List(all) | Self::Set(all) => {
                let all: Vec<String> = all.borrow().iter().map(Self::shown).collect();
                format!("[{}]", all.join(", "))
            }
            Self::Map(all) => {
                let pair = |(key, value): &(Val, Val)| format!("{}={}", key.shown(), value.shown());
                let all: Vec<String> = all.borrow().iter().map(pair).collect();
                format!("{{{}}}", all.join(", "))
            }
            Self::Object(object) => object.shown(),
            Self::Class(class) => class.name.to_string(),
            Self::Thing(thing) => {
                let fields = thing.fields.borrow();
                let field = |name: &str| {
                    let found = fields.iter().find(|(known, _)| **known == *name);
                    found.map(|(_, value)| value.shown()).unwrap_or_default()
                };
                match &*thing.kind {
                    "Pair" => format!("({}, {})", field("first"), field("second")),
                    "Entry" => format!("{}={}", field("key"), field("value")),
                    "Range" => format!("{}..{}", field("start"), field("endInclusive")),
                    "Builder" | "Annotated" => field("text"),
                    _ => String::new(),
                }
            }
            Self::Lib(_) => self.word().to_owned(),
            // The name of what is missing is better than nothing: `user.name` shows "name".
            Self::Unknown(what) => words_of(what.rsplit('.').next().unwrap_or("")),
            _ => String::new(),
        }
    }
}

impl Object {
    pub fn field(&self, name: &str) -> Option<Field> {
        let fields = self.fields.borrow();
        let found = fields.iter().find(|(known, _)| **known == *name);
        found.map(|(_, field)| field.clone())
    }

    /// `false`: there is no such field.
    pub fn set(&self, name: &str, value: Val) -> bool {
        let mut fields = self.fields.borrow_mut();
        match fields.iter_mut().find(|(known, _)| **known == *name) {
            Some((_, field)) => {
                field.value = value;
                true
            }
            None => false,
        }
    }

    pub fn add(&self, name: &Name, value: Val, by: bool) {
        let field = Field { value, by };
        self.fields.borrow_mut().push((name.clone(), field));
    }

    /// The parts of a data class are what stands in its brackets.
    pub fn parts(&self) -> Vec<(Name, Val)> {
        let named = self.class.params.iter().filter_map(|param| {
            let name: Name = param.name().into();
            let field = self.field(&name)?;
            Some((name, field.value))
        });
        named.collect()
    }

    fn same(&self, other: &Self) -> bool {
        use crate::kotlin::ast::Sort;
        if !Rc::ptr_eq(&self.class, &other.class) || self.class.sort != Sort::Data {
            return false;
        }
        if self.entry.is_some() {
            return false;
        }
        let (a, b) = (self.parts(), other.parts());
        a.iter().zip(&b).all(|(a, b)| a.1.same(&b.1))
    }

    fn shown(&self) -> String {
        if let Some((name, _)) = &self.entry {
            return name.to_string();
        }
        let parts = self.parts().into_iter();
        let parts: Vec<String> = parts
            .map(|(name, value)| format!("{name}={}", value.shown()))
            .collect();
        if parts.is_empty() {
            return self.class.name.to_string();
        }
        format!("{}({})", self.class.name, parts.join(", "))
    }
}

impl State {
    pub fn held(&self) -> Val {
        self.value.borrow().clone()
    }

    pub fn set(&self, value: Val) {
        if !self.value.borrow().same(&value) {
            changed();
        }
        *self.value.borrow_mut() = value;
    }
}

thread_local!(static CHANGES: Cell<u64> = const { Cell::new(0) });

/// Something that can be seen may have become different.
pub fn changed() {
    CHANGES.set(CHANGES.get() + 1);
}

/// How often that was so. While it stays, a page needs no new drawing.
pub fn changes() -> u64 {
    CHANGES.get()
}

/// Do something with values in values, unless they go on without end.
fn deeper<T>(work: impl FnOnce() -> T) -> Option<T> {
    thread_local!(static DEEP: Cell<usize> = const { Cell::new(0) });
    let deep = DEEP.get();
    if deep > 60 {
        return None;
    }
    DEEP.set(deep + 1);
    let done = work();
    DEEP.set(deep);
    Some(done)
}

pub fn entry(key: Val, value: Val) -> Val {
    Val::thing("Entry", vec![("key", key), ("value", value)])
}

pub fn range(from: Val, to: Val, step: i64) -> Val {
    let fields = vec![
        ("start", from),
        ("endInclusive", to),
        ("step", Val::Int(step)),
    ];
    Val::thing("Range", fields)
}

/// Kotlin always shows that a number is not whole: `1.0`.
pub fn decimal(n: f64) -> String {
    let short = (n as f32).to_string();
    let long = n.to_string();
    let text = if short.len() < long.len() {
        short
    } else {
        long
    };
    if text.contains(['.', 'N', 'i']) {
        text
    } else {
        format!("{text}.0")
    }
}

/// `userName` as "user name".
pub fn words_of(name: &str) -> String {
    let mut words = String::new();
    for c in name.trim_start_matches("get").chars() {
        if c.is_uppercase() && !words.is_empty() {
            words.push(' ');
        }
        words.extend(c.to_lowercase());
    }
    words.replace('_', " ")
}

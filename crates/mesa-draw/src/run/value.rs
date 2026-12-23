//! What a piece of code gives.

use std::cell::RefCell;
use std::fmt::Write;
use std::rc::Rc;

use super::node::Node;
use super::Scope;
use crate::ast::{Function, Name};

pub type Slot = Rc<RefCell<Value>>;
pub type Fields = Rc<RefCell<Vec<(Name, Value)>>>;
pub type Items = Rc<RefCell<Vec<Value>>>;

/// The name of a type and the file it is from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Kind {
    pub name: Name,
    pub home: u32,
}

#[derive(Clone)]
pub enum Value {
    Unit,
    Bool(bool),
    Int(i64),
    Float(f64),
    Char(char),
    Text(Name),
    Tuple(Items),
    List(Items),
    Map(Rc<RefCell<Vec<(Value, Value)>>>),
    Struct(Rc<Kind>, Fields),
    /// One of the variants of a type, with what it holds.
    Variant(Rc<Kind>, Name, Fields),
    Closure(Rc<Closure>),
    /// A state that the interface follows.
    Signal(Slot),
    Views(Rc<Vec<Node>>),
    /// It comes from outside, so nobody knows it.
    Unknown(Name),
}

pub struct Closure {
    pub function: Rc<Function>,
    pub scope: Rc<Scope>,
    /// What `Self` means in it.
    pub of: Option<Rc<Kind>>,
}

impl Value {
    pub fn text(text: impl AsRef<str>) -> Self {
        Self::Text(text.as_ref().into())
    }

    pub fn unknown(what: &str) -> Self {
        Self::Unknown(what.into())
    }

    pub fn list(all: Vec<Value>) -> Self {
        Self::List(Rc::new(RefCell::new(all)))
    }

    pub fn tuple(all: Vec<Value>) -> Self {
        Self::Tuple(Rc::new(RefCell::new(all)))
    }

    pub fn signal(value: Value) -> Self {
        Self::Signal(Rc::new(RefCell::new(value)))
    }

    fn known(ty: &str, name: &str, held: Vec<Value>) -> Self {
        let kind = Kind {
            name: ty.into(),
            home: u32::MAX,
        };
        let names = (0..).map(|at: usize| Name::from(at.to_string().as_str()));
        Self::Variant(
            Rc::new(kind),
            name.into(),
            Rc::new(RefCell::new(names.zip(held).collect())),
        )
    }

    pub fn some(value: Value) -> Self {
        Self::known("Option", "Some", vec![value])
    }

    pub fn none() -> Self {
        Self::known("Option", "None", Vec::new())
    }

    pub fn ok(value: Value) -> Self {
        Self::known("Result", "Ok", vec![value])
    }

    pub fn err(value: Value) -> Self {
        Self::known("Result", "Err", vec![value])
    }

    pub fn option(value: Option<Value>) -> Self {
        value.map_or_else(Self::none, Self::some)
    }

    pub fn is_option(&self) -> bool {
        matches!(self, Self::Variant(kind, _, _) if &*kind.name == "Option")
    }

    /// The name of the variant and the first thing it holds.
    pub fn variant(&self) -> Option<(&str, Option<Value>)> {
        match self {
            Self::Variant(_, name, held) => {
                Some((name, held.borrow().first().map(|(_, value)| value.clone())))
            }
            _ => None,
        }
    }

    pub fn is_true(&self) -> bool {
        matches!(self, Self::Bool(true))
    }

    pub fn is_unknown(&self) -> bool {
        matches!(self, Self::Unknown(_))
    }

    /// `Some`, `Ok` or anything that is simply there.
    pub fn held(&self) -> Option<Value> {
        match self.variant() {
            Some(("Some" | "Ok", held)) => held,
            _ => None,
        }
    }

    pub fn int(&self) -> Option<i64> {
        match self {
            Self::Int(n) => Some(*n),
            Self::Float(n) => Some(*n as i64),
            Self::Char(c) => Some(i64::from(u32::from(*c))),
            Self::Bool(b) => Some(i64::from(*b)),
            _ => None,
        }
    }

    pub fn float(&self) -> Option<f64> {
        match self {
            Self::Int(n) => Some(*n as f64),
            Self::Float(n) => Some(*n),
            _ => None,
        }
    }

    /// The things in it, for everything that can be gone through.
    pub fn items(&self) -> Option<Vec<Value>> {
        Some(match self {
            Self::List(all) => all.borrow().clone(),
            Self::Map(all) => {
                let pair =
                    |(key, value): &(Value, Value)| Self::tuple(vec![key.clone(), value.clone()]);
                all.borrow().iter().map(pair).collect()
            }
            Self::Variant(kind, _, _) if &*kind.name == "Option" => {
                self.held().into_iter().collect()
            }
            _ => return None,
        })
    }

    /// A copy that shares nothing with this one. States stay the same.
    pub fn copy(&self) -> Self {
        let fields = |held: &Fields| {
            let all = held.borrow();
            let copied = all.iter().map(|(name, value)| (name.clone(), value.copy()));
            Rc::new(RefCell::new(copied.collect()))
        };
        let items = |held: &Items| {
            let copied = held.borrow().iter().map(Self::copy).collect();
            Rc::new(RefCell::new(copied))
        };
        match self {
            Self::Struct(kind, held) => Self::Struct(kind.clone(), fields(held)),
            Self::Variant(kind, name, held) if !held.borrow().is_empty() => {
                Self::Variant(kind.clone(), name.clone(), fields(held))
            }
            Self::Tuple(held) => Self::Tuple(items(held)),
            Self::List(held) => Self::List(items(held)),
            Self::Map(held) => {
                let pairs = held.borrow();
                let copied = pairs.iter().map(|(key, value)| (key.copy(), value.copy()));
                Self::Map(Rc::new(RefCell::new(copied.collect())))
            }
            other => other.clone(),
        }
    }

    pub fn same(&self, other: &Self) -> bool {
        let fields = |a: &Fields, b: &Fields| {
            let (a, b) = (a.borrow(), b.borrow());
            a.len() == b.len() && a.iter().zip(b.iter()).all(|(a, b)| a.1.same(&b.1))
        };
        let items = |a: &Items, b: &Items| {
            let (a, b) = (a.borrow(), b.borrow());
            a.len() == b.len() && a.iter().zip(b.iter()).all(|(a, b)| a.same(b))
        };
        match (self, other) {
            (Self::Unit, Self::Unit) => true,
            (Self::Bool(a), Self::Bool(b)) => a == b,
            (Self::Text(a), Self::Text(b)) => a == b,
            (Self::Char(a), Self::Char(b)) => a == b,
            (Self::Int(a), Self::Int(b)) => a == b,
            (Self::Tuple(a), Self::Tuple(b)) | (Self::List(a), Self::List(b)) => items(a, b),
            (Self::Struct(k, a), Self::Struct(l, b)) => k == l && fields(a, b),
            (Self::Variant(k, n, a), Self::Variant(l, m, b)) => {
                k.name == l.name && n == m && fields(a, b)
            }
            (Self::Signal(a), Self::Signal(b)) => a.borrow().same(&b.borrow()),
            _ => match (self.float(), other.float()) {
                (Some(a), Some(b)) => a == b,
                _ => false,
            },
        }
    }

    pub fn order(&self, other: &Self) -> std::cmp::Ordering {
        use std::cmp::Ordering;
        match (self, other) {
            (Self::Text(a), Self::Text(b)) => a.cmp(b),
            (Self::Int(a), Self::Int(b)) => a.cmp(b),
            (Self::Char(a), Self::Char(b)) => a.cmp(b),
            (Self::Bool(a), Self::Bool(b)) => a.cmp(b),
            (Self::Tuple(a), Self::Tuple(b)) | (Self::List(a), Self::List(b)) => {
                let (a, b) = (a.borrow(), b.borrow());
                let mut pairs = a.iter().zip(b.iter()).map(|(a, b)| a.order(b));
                let first = pairs.find(|order| order.is_ne());
                first.unwrap_or_else(|| a.len().cmp(&b.len()))
            }
            (Self::Variant(_, a, x), Self::Variant(_, b, y)) if a == b => {
                let (x, y) = (x.borrow(), y.borrow());
                match (x.first(), y.first()) {
                    (Some(x), Some(y)) => x.1.order(&y.1),
                    _ => Ordering::Equal,
                }
            }
            (Self::Variant(_, a, _), Self::Variant(_, b, _)) => {
                (&**a == "Some").cmp(&(&**b == "Some"))
            }
            _ => match (self.float(), other.float()) {
                (Some(a), Some(b)) => a.partial_cmp(&b).unwrap_or(Ordering::Equal),
                _ => Ordering::Equal,
            },
        }
    }

    /// Like `{:?}`.
    pub fn debug(&self) -> String {
        match self {
            Self::Text(text) => format!("{text:?}"),
            Self::Char(c) => format!("{c:?}"),
            Self::Tuple(all) | Self::List(all) => {
                let inside: Vec<String> = all.borrow().iter().map(Self::debug).collect();
                format!("[{}]", inside.join(", "))
            }
            Self::Struct(kind, _) => kind.name.to_string(),
            Self::Variant(_, name, held) => {
                let inside: Vec<String> = held.borrow().iter().map(|(_, v)| v.debug()).collect();
                if inside.is_empty() {
                    name.to_string()
                } else {
                    format!("{name}({})", inside.join(", "))
                }
            }
            other => other.shown(),
        }
    }

    /// As it is given to a script.
    pub fn as_json(&self) -> String {
        match self {
            Value::Int(_) | Value::Float(_) | Value::Bool(_) => self.shown(),
            Value::Text(text) => {
                let mut json = String::from("\"");
                for c in text.chars() {
                    match c {
                        '"' | '\\' => json.extend(['\\', c]),
                        c if c.is_control() => {
                            let _ = write!(json, "\\u{:04x}", c as u32);
                        }
                        c => json.push(c),
                    }
                }
                json.push('"');
                json
            }
            Value::List(all) => {
                let all: Vec<String> = all.borrow().iter().map(Self::as_json).collect();
                format!("[{}]", all.join(","))
            }
            _ => "null".to_owned(),
        }
    }

    /// Like `{}` for everything that is simple.
    pub fn shown(&self) -> String {
        match self {
            Self::Text(text) => text.to_string(),
            Self::Int(n) => n.to_string(),
            Self::Float(n) => n.to_string(),
            Self::Bool(b) => b.to_string(),
            Self::Char(c) => c.to_string(),
            Self::Variant(_, name, _) => name.to_string(),
            Self::Signal(value) => value.borrow().shown(),
            // Example words are better than nothing: `user.name` is shown as "name".
            Self::Unknown(what) => {
                let word = what.rsplit(['.', ':']).next().unwrap_or("");
                word.replace('_', " ")
            }
            _ => String::new(),
        }
    }

    /// A number written like `{:.1}`, `{:02}` or `{:>5}` ask for.
    pub fn formatted(&self, look: &str) -> String {
        if look.contains('?') {
            return self.debug();
        }
        let (width, digits) = look.split_once('.').unwrap_or((look, ""));
        let mut text = match (self, digits.trim_end_matches('$').parse::<usize>()) {
            (Self::Float(n), Ok(digits)) => format!("{n:.digits$}"),
            (Self::Int(n), Ok(digits)) => format!("{:.digits$}", *n as f64),
            (Self::Int(n), _) if look.ends_with('x') => format!("{n:x}"),
            (Self::Int(n), _) if look.ends_with('X') => format!("{n:X}"),
            _ => self.shown(),
        };
        let plain = width.trim_end_matches(['x', 'X']);
        let count: usize = plain
            .trim_start_matches(|c: char| !c.is_ascii_digit())
            .parse()
            .unwrap_or(0);
        let missing = count.saturating_sub(text.chars().count());
        if missing > 0 {
            if plain.starts_with('0') {
                text.insert_str(0, &"0".repeat(missing));
            } else if plain.contains('>') || (self.float().is_some() && !plain.contains('<')) {
                text.insert_str(0, &" ".repeat(missing));
            } else {
                let _ = write!(text, "{}", " ".repeat(missing));
            }
        }
        text
    }
}

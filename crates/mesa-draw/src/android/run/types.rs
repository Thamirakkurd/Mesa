//! Types: what fits them, and what there is when nobody knows a value.

use std::rc::Rc;

use super::class::{is_error, kind_of};
use super::Run;
use crate::android::color::Color;
use crate::android::library::time;
use crate::android::scope::Scope;
use crate::android::value::{Args, Val};
use crate::android::views;
use crate::examples::{self, COUNT_ON_PHONES as COUNT};
use crate::kotlin::ast::{Class, Expr, Kind, Member, Name, Sort, Type, Variable};

/// Words in the names of classes that hold example data themselves.
const PRETENDING: [&str; 7] = [
    "Fake", "Sample", "Demo", "Mock", "Stub", "Memory", "Preview",
];

/// Whether values of a type without a class here are known by themselves.
fn is_known(name: &str) -> bool {
    matches!(
        name,
        "String"
            | "CharSequence"
            | "Int"
            | "Long"
            | "Short"
            | "Byte"
            | "Float"
            | "Double"
            | "Number"
            | "Boolean"
            | "Char"
            | "List"
            | "MutableList"
            | "Set"
            | "MutableSet"
            | "Map"
            | "MutableMap"
            | "Collection"
            | "Iterable"
            | "Dp"
            | "TextUnit"
            | "Color"
            | "Modifier"
            | "State"
            | "MutableState"
            | "Flow"
            | "StateFlow"
            | "Array"
    )
}

/// `lateinit var podcast: Podcast`: what a class gets after it was made.
fn given_later(class: &Class) -> impl Iterator<Item = &Variable> {
    class.members.iter().filter_map(|member| match member {
        Member::Variable(one) if one.value.is_none() && one.by.is_none() => {
            (one.getter.is_none() && one.setter.is_none()).then_some(&**one)
        }
        _ => None,
    })
}

impl Run {
    pub fn is_a(&self, value: &Val, ty: &Type, file: u32) -> bool {
        if value.is_nothing() {
            return ty.nullable;
        }
        let name = &*ty.name;
        if name == "Any" || name.is_empty() {
            return true;
        }
        match value {
            Val::Text(_) => matches!(name, "String" | "CharSequence" | "Comparable"),
            Val::Int(_) => matches!(
                name,
                "Int" | "Long" | "Short" | "Byte" | "Number" | "UInt" | "ULong" | "Comparable"
            ),
            Val::Float(_) => matches!(name, "Float" | "Double" | "Number" | "Comparable"),
            Val::Bool(_) => name == "Boolean",
            Val::Char(_) => name == "Char",
            Val::List(_) => {
                name.ends_with("List")
                    || name.ends_with("Array")
                    || matches!(
                        name,
                        "Collection" | "Iterable" | "MutableCollection" | "NavBackStack"
                    )
            }
            Val::Set(_) => name.ends_with("Set") || matches!(name, "Collection" | "Iterable"),
            Val::Map(_) => name.ends_with("Map"),
            Val::State(_) => {
                name.ends_with("State") || name.ends_with("Flow") || name.ends_with("LiveData")
            }
            Val::Closure(_) | Val::Reference(_) => {
                name.starts_with("fn")
                    || name.starts_with("Function")
                    || self
                        .program
                        .class(name, file)
                        .is_some_and(|class| class.sort == Sort::Interface)
            }
            Val::Object(object) => {
                let line = self.line_of(&object.class);
                let is_mine = |class: &Rc<Class>| {
                    *class.name == *name || class.above.iter().any(|above| *above.ty.name == *name)
                };
                line.iter().any(is_mine)
            }
            Val::Thing(thing) => {
                let kind = &*thing.kind;
                if views::view_of(value).is_some() {
                    return views::is_kind(kind, name);
                }
                kind == name
                    || kind.rsplit('.').next() == Some(name)
                    || (is_error(kind) && matches!(name, "Exception" | "Throwable"))
                    // One kind stands for those of all layouts.
                    || kind == "LayoutParams" && name.ends_with("LayoutParams")
                    || (name == "IntRange" || name == "ClosedRange") && kind == "Range"
                    || name == "Shape" && matches!(kind, "Round" | "Cut")
            }
            Val::Lib(path) => path.split('.').any(|word| word == name),
            other => kind_of(other) == name,
        }
    }

    /// Whether something that is added to a type can be meant for this value.
    pub(super) fn could_be(&self, value: &Val, ty: &Type, file: u32) -> bool {
        if self.is_a(value, ty, file) {
            return true;
        }
        let name = &*ty.name;
        if is_known(name) {
            return false;
        }
        let class = self.program.class(name, file);
        match value {
            // Nobody knows what they are, but this function is made for one of them.
            Val::Unknown(_) | Val::Lib(_) => class.is_none(),
            Val::Null => ty.nullable,
            // A class that builds on one of a library.
            Val::Object(object) => {
                class.is_none() && {
                    let line = self.line_of(&object.class);
                    let from_outside = |class: &Rc<Class>| {
                        class
                            .above
                            .iter()
                            .any(|above| self.program.class(&above.ty.name, class.file).is_none())
                    };
                    name.len() < 3 || line.iter().any(from_outside)
                }
            }
            // `fun <T> T.also2()`, and the names that libraries give to their own.
            Val::Thing(_) => class.is_none(),
            Val::Class(_) => class.is_some_and(|class| class.sort == Sort::Object),
            _ => class.is_none() && name.len() < 3,
        }
    }

    /// Give a value that nobody knows the simplest one of its type.
    pub fn fit(&mut self, value: Val, ty: &Type, file: u32) -> Val {
        match &value {
            Val::Unknown(_) if !ty.nullable => match self.default_of(ty, file) {
                Val::Unknown(_) => value,
                known => known,
            },
            Val::Int(n) if matches!(&*ty.name, "Float" | "Double") => Val::Float(*n as f64),
            _ => value,
        }
    }

    /// The simplest value of a type: nothing, zero, an empty list.
    pub fn default_of(&mut self, ty: &Type, file: u32) -> Val {
        if ty.nullable {
            return Val::Null;
        }
        let first = ty.args.first();
        match &*ty.name {
            "" => Val::Unit,
            "String" | "CharSequence" => Val::text(""),
            "Int" | "Long" | "Short" | "Byte" | "UInt" | "ULong" => Val::Int(0),
            "Float" | "Double" => Val::Float(0.0),
            "Boolean" => Val::Bool(false),
            "Char" => Val::Char(' '),
            "Unit" => Val::Unit,
            "Dp" => Val::Dp(0.0),
            "Color" => Val::Color(Color::NONE),
            "Modifier" => Val::modifier(Vec::new()),
            name if name.starts_with("fn") => Val::Lib(ty.name.clone()),
            name if name.ends_with("Map") => Val::map(Vec::new()),
            name if name.ends_with("Set") => Val::set(Vec::new()),
            name if name.ends_with("List")
                || name.ends_with("Array")
                || matches!(name, "Collection" | "Iterable" | "Sequence") =>
            {
                Val::list(Vec::new())
            }
            name if name.ends_with("Flow") || name.ends_with("State") && first.is_some() => {
                let inside = first.map_or(Val::Null, |ty| self.default_of(ty, file));
                Val::state(inside)
            }
            "LiveData" | "MutableLiveData" => {
                let inside = first.map_or(Val::Null, |ty| self.default_of(ty, file));
                Val::state(inside)
            }
            "Result" => first.map_or(Val::Unit, |ty| self.default_of(ty, file)),
            name => {
                let Some(class) = self.program.class(name, file).cloned() else {
                    if let Some(alias) = self.program.alias(name).cloned() {
                        if *alias.name != *name {
                            return self.default_of(&alias, file);
                        }
                    }
                    return Val::unknown(name);
                };
                match class.sort {
                    Sort::Enum => {
                        let all = self.entries(&class).ok();
                        all.and_then(|all| all.first().cloned())
                            .unwrap_or(Val::Null)
                    }
                    Sort::Object => self.single(&class).unwrap_or(Val::Null),
                    _ => Val::unknown(name),
                }
            }
        }
    }

    // ---- examples ----

    /// What a function from outside may give.
    pub(super) fn example(&mut self, ty: &Type, name: &Name, file: u32) -> Val {
        let value = self.default_of(ty, file);
        self.fill(&value, Some(ty), name, file);
        if let (Val::State(state), Some(of)) = (&value, ty.args.first()) {
            if state.held().is_nothing() && !of.nullable && self.is_record(of, file) {
                state.set(self.example_of(of, file, name, 0, 0));
            }
        }
        value
    }

    /// Put examples into empty lists, so that there is something to see.
    pub fn fill(&mut self, value: &Val, ty: Option<&Type>, name: &str, file: u32) {
        if examples::is_passing(&examples::snake(name)) {
            return;
        }
        match value {
            Val::List(all) => {
                let is_empty = all.borrow().is_empty();
                let of = ty.and_then(|ty| ty.args.first());
                if let (true, Some(of)) = (is_empty, of.filter(|of| self.is_record(of, file))) {
                    let made = (0..COUNT).map(|nth| self.example_of(of, file, name, nth, 0));
                    let made: Vec<Val> = made.collect();
                    *all.borrow_mut() = made;
                }
            }
            Val::State(state) => {
                let inside = ty.and_then(|ty| ty.args.first());
                let held = state.held();
                match &held {
                    Val::List(_) => {
                        // `mutableStateListOf<Item>()` is a list itself.
                        self.fill(&held, inside, name, file);
                    }
                    Val::Object(object) if object.class.sort == Sort::Data => {
                        let class = object.class.clone();
                        for param in &class.params {
                            let part = object.field(param.name());
                            if let Some(part) = part.filter(|part| !part.by) {
                                if matches!(part.value, Val::List(_)) {
                                    let (ty, name) = (Some(&param.ty), param.name());
                                    self.fill(&part.value, ty, name, class.file);
                                }
                            }
                        }
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }

    /// Whether the app itself says what `ty` is made of.
    fn is_record(&self, ty: &Type, file: u32) -> bool {
        let class = self.program.class(&ty.name, file);
        class.is_some_and(|class| {
            let is_data = class.sort == Sort::Data || !class.params.is_empty();
            is_data || given_later(class).next().is_some()
        })
    }

    pub fn example_of(&mut self, ty: &Type, file: u32, name: &str, nth: i64, deep: usize) -> Val {
        let snake = examples::snake(name);
        match &*ty.name {
            "String" | "CharSequence" => {
                if ty.nullable && examples::is_passing(&snake) {
                    return Val::Null;
                }
                return Val::text(examples::text(&snake, nth));
            }
            "Int" | "Long" | "Short" => {
                return Val::Int(examples::number(&snake, nth, self.now_ms));
            }
            "Float" | "Double" => {
                let is_part = ["progress", "fraction", "ratio", "percent", "alpha"];
                if is_part.iter().any(|word| snake.contains(word)) {
                    return Val::Float(0.25 * (nth + 1) as f64);
                }
                return Val::Float(examples::number(&snake, nth, self.now_ms) as f64);
            }
            "LocalDateTime" | "OffsetDateTime" | "ZonedDateTime" | "Instant" | "Date"
            | "LocalDate" => {
                return time::time(self.now_ms - nth * 86_400_000);
            }
            "Color" => return Val::Color(Color::hsl(200.0 + 50.0 * nth as f64, 0.5, 0.6, 1.0)),
            _ => {}
        }
        if ty.nullable || deep > 3 {
            return self.default_of(ty, file);
        }
        let Some(class) = self.program.class(&ty.name, file).cloned() else {
            let value = self.default_of(ty, file);
            if deep < 2 {
                self.fill(&value, Some(ty), name, file);
            }
            return value;
        };
        match class.sort {
            Sort::Enum => {
                let all = self
                    .entries(&class)
                    .map(|all| all.to_vec())
                    .unwrap_or_default();
                let place = nth as usize % all.len().max(1);
                all.get(place).cloned().unwrap_or(Val::Null)
            }
            Sort::Object => self.single(&class).unwrap_or(Val::Null),
            Sort::Interface => {
                let name = class.name.clone();
                let one = class
                    .classes
                    .iter()
                    .chain(self.program.classes())
                    .find(|one| {
                        one.sort == Sort::Data
                            && one.above.iter().any(|above| above.ty.name == name)
                    });
                match one.cloned() {
                    Some(one) => self.example_object(&one, name.as_ref(), nth, deep),
                    None => Val::unknown(&name),
                }
            }
            _ => self.example_object(&class, name, nth, deep),
        }
    }

    fn example_object(&mut self, class: &Rc<Class>, around: &str, nth: i64, deep: usize) -> Val {
        let mut args = Args::default();
        for param in &class.params {
            // `imageUrl: String? = null` is nicer to see with one.
            let is_empty = |default: &Expr| matches!(default.kind, Kind::Null);
            let is_shown = &*param.ty.name == "String" && param.ty.nullable;
            if param
                .default
                .as_ref()
                .is_some_and(|one| !is_shown || !is_empty(one))
            {
                continue;
            }
            // `Item(val value: String)` is called like the item.
            let name = match param.name() {
                "value" => around,
                name => name,
            };
            let value = self.example_of(&param.ty, class.file, name, nth, deep + 1);
            args.all.push((Some(param.name().into()), value));
        }
        let made = self.make(class, args, None).unwrap_or(Val::Null);
        if let Val::Object(object) = &made {
            for variable in given_later(class) {
                let Some(ty) = &variable.ty else { continue };
                let value = self.example_of(ty, class.file, &variable.name, nth, deep + 1);
                object.set(&variable.name, value);
            }
        }
        made
    }

    // ---- what is handed around ----

    /// The one of a class that everybody uses: a view model, a store. It is made when it is
    /// asked for the first time, with everything it needs.
    pub fn instance_of(&mut self, name: &str, file: u32) -> Val {
        let Some(class) = self.program.class(name, file).cloned() else {
            return self.miss(name);
        };
        self.instance(&class)
    }

    pub fn instance(&mut self, class: &Rc<Class>) -> Val {
        if class.sort == Sort::Object {
            return self.single(class).unwrap_or(Val::Null);
        }
        if let Some(known) = self.handed.get(&Rc::as_ptr(class)) {
            return known.clone();
        }
        let real = self.real_class(class);
        // Who asks for itself on the way gets nothing.
        self.handed
            .insert(Rc::as_ptr(class), Val::unknown(&class.name));
        let value = if real.sort == Sort::Interface {
            // Its functions give examples.
            Val::Object(Rc::new(crate::android::value::Object {
                class: real.clone(),
                fields: Vec::new().into(),
                scope: None,
                entry: None,
            }))
        } else {
            self.instance_with(&real, Vec::new())
        };
        self.handed.insert(Rc::as_ptr(class), value.clone());
        value
    }

    /// The object of the app itself, where many keep what all its pages share.
    pub fn application(&mut self) -> Option<Val> {
        let is_one = |class: &&Rc<Class>| {
            let above = class.above.iter();
            class.sort == Sort::Class
                && above
                    .clone()
                    .any(|one| one.ty.name.ends_with("Application"))
        };
        let class = self.program.classes().find(is_one).cloned()?;
        if let Some(known) = self.handed.get(&Rc::as_ptr(&class)) {
            return Some(known.clone());
        }
        let made = self.instance(&class);
        let scope = Scope::new(class.file, None);
        if let Val::Object(object) = &made {
            if self.function_of(object, "onCreate", 0).is_some() {
                let _ = self.method(&made, "onCreate", Args::default(), &scope);
            }
        }
        Some(made)
    }

    /// A new one, with everything it needs. What only the app can know is `given`, in its order.
    pub fn instance_with(&mut self, class: &Rc<Class>, given: Vec<Val>) -> Val {
        let mut given = given.into_iter();
        let mut args = Args::default();
        for param in class.params.iter().filter(|param| param.default.is_none()) {
            let known = self.program.class(&param.ty.name, class.file).cloned();
            let value = match known {
                Some(class) if class.sort != Sort::Enum && class.sort != Sort::Data => {
                    self.instance(&class)
                }
                known => match (given.next(), known) {
                    (Some(value), _) => value,
                    (None, Some(class)) if class.sort == Sort::Data => self.instance(&class),
                    _ => self.default_of(&param.ty, class.file),
                },
            };
            args.all.push((Some(param.name().into()), value));
        }
        self.make(class, args, None).unwrap_or(Val::Null)
    }

    /// Of an interface, the class that does what it says. One with example data is best.
    fn real_class(&self, class: &Rc<Class>) -> Rc<Class> {
        if class.sort != Sort::Interface {
            return class.clone();
        }
        let mut all: Vec<&Rc<Class>> = self
            .program
            .classes()
            .filter(|one| one.sort != Sort::Interface)
            .filter(|one| one.above.iter().any(|above| above.ty.name == class.name))
            .collect();
        all.sort_by_key(|one| {
            let pretends = PRETENDING.iter().any(|word| one.name.contains(word));
            (!pretends, one.name.clone())
        });
        all.first()
            .map_or_else(|| class.clone(), |one| (*one).clone())
    }
}

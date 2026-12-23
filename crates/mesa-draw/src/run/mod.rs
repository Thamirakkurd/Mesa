//! Runs the code of an interface just far enough to know what it shows.

mod examples;
mod later;
mod markdown;
mod methods;
pub mod node;
mod patterns;
pub mod value;
mod values;
mod views;

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use self::node::Node;
use self::value::{Closure, Fields, Kind, Slot, Value};
use crate::ast::{self, Expr, Function, Name, Path, Piece, Step, Type};
use crate::program::Program;

/// So many steps a page may take. More means that something never ends.
const STEPS: u64 = 4_000_000;
/// So deep calls may go.
const DEPTH: usize = 160;

/// The variables that can be seen from one place.
#[derive(Default)]
pub struct Scope {
    vars: RefCell<Vec<(Name, Slot)>>,
    around: Option<Rc<Scope>>,
}

impl Scope {
    fn inside(around: &Rc<Scope>) -> Rc<Scope> {
        Rc::new(Scope {
            vars: RefCell::default(),
            around: Some(around.clone()),
        })
    }

    fn put(&self, name: &str, value: Value) {
        let slot = Rc::new(RefCell::new(value));
        self.vars.borrow_mut().push((name.into(), slot));
    }

    fn find(&self, name: &str) -> Option<Slot> {
        let own = self.vars.borrow();
        let own = own.iter().rev().find(|(known, _)| &**known == name);
        match (own, &self.around) {
            (Some((_, slot)), _) => Some(slot.clone()),
            (None, Some(around)) => around.find(name),
            (None, None) => None,
        }
    }
}

/// Why the next step is not the one below.
enum Leave {
    Return(Value),
    Break(Value),
    Continue,
    /// It takes too long or goes too deep.
    Stop,
}

type Ran = Result<Value, Leave>;

/// The function that runs now.
#[derive(Clone)]
struct Frame {
    file: u32,
    of: Option<Rc<Kind>>,
    /// The way to this part of the interface, which finds its states again.
    part: Rc<str>,
}

/// An app that is shown.
pub struct Run {
    program: Rc<Program>,
    frame: Frame,
    /// The states of each part, in the order in which it asks for them.
    states: HashMap<Rc<str>, Vec<Value>>,
    /// How many states and parts the part that runs now has asked for.
    asked: usize,
    shown: HashMap<String, usize>,
    /// What every part below can use, by the name of its type.
    shared: HashMap<Name, Value>,
    /// What taps do, by number.
    actions: Vec<Value>,
    later: Vec<later::Work>,
    /// Milliseconds since the app was opened.
    pub clock: u64,
    /// How many pauses the work that runs now may still step over.
    pauses: usize,
    /// The last number that a counter gave.
    given: i64,
    /// `stop_propagation()` was called.
    enough: bool,
    steps: u64,
    depth: usize,
    /// Milliseconds since 1970, and by how many minutes the clock on the wall is ahead.
    pub now_ms: i64,
    pub ahead_min: i64,
    /// The phone is in its dark look.
    pub dark: bool,
    /// What the scripts of the app are to do.
    pub calls: Vec<String>,
    /// Names from outside that were needed, for those who want to know what is missing.
    pub missing: HashMap<String, usize>,
}

/// `Event::Text`: a variant of a type from a library, whose code is not here.
fn foreign_choice(path: &Path) -> Option<Rc<Kind>> {
    let [.., ty, name] = &path.words[..] else {
        return None;
    };
    let is_type = |word: &str| {
        word.starts_with(char::is_uppercase)
            && (word.len() == 1 || word.contains(char::is_lowercase))
    };
    (is_type(ty) && is_type(name)).then(|| {
        Rc::new(Kind {
            name: ty.clone(),
            home: u32::MAX,
        })
    })
}

/// `push_html(&mut page, events)` of `pulldown_cmark`.
fn is_push_html(function: &Expr, args: &[Expr]) -> bool {
    let named = matches!(&function.kind, ast::Kind::Path(path) if path.last() == "push_html");
    named && args.len() == 2
}

impl Run {
    pub fn new(program: Rc<Program>) -> Self {
        Self {
            program,
            frame: Frame {
                file: 0,
                of: None,
                part: "".into(),
            },
            states: HashMap::new(),
            asked: 0,
            shown: HashMap::new(),
            shared: HashMap::new(),
            actions: Vec::new(),
            later: Vec::new(),
            clock: 0,
            pauses: 0,
            given: 0,
            enough: false,
            steps: 0,
            depth: 0,
            now_ms: 1_766_512_800_000,
            ahead_min: 0,
            dark: false,
            calls: Vec::new(),
            missing: HashMap::new(),
        }
    }

    /// Go on with changed code. What the parts remember stays.
    pub fn replace(&mut self, program: Rc<Program>) {
        self.program = program;
        self.shared.clear();
        self.later.clear();
        self.missing.clear();
    }

    /// The whole page as it is now.
    pub fn page(&mut self) -> String {
        let mut nodes = self.draw();
        // What was put off can change what there is to see.
        for _ in 0..3 {
            if !self.do_later() {
                break;
            }
            nodes = self.draw();
        }
        node::write_page(&nodes, &self.program.files)
    }

    fn draw(&mut self) -> Vec<Node> {
        self.steps = 0;
        self.depth = 0;
        self.actions.clear();
        self.shown.clear();
        let Some(root) = self.program.root().cloned() else {
            return Vec::new();
        };
        self.frame.part = "".into();
        match self.show_part(&root, Vec::new(), None) {
            Ok(Value::Views(nodes)) => nodes.to_vec(),
            _ => Vec::new(),
        }
    }

    pub fn program(&self) -> &Rc<Program> {
        &self.program
    }

    pub fn has_root(&self) -> bool {
        self.program.root().is_some()
    }

    /// The user has touched something: do what belongs to it and to everything around it,
    /// from the inside out, until one says that this is enough.
    pub fn act(&mut self, numbers: &[usize], value: &str) {
        let actions: Vec<Value> = numbers
            .iter()
            .filter_map(|number| self.actions.get(*number).cloned())
            .collect();
        self.steps = 0;
        let kind = Kind {
            name: "Event".into(),
            home: u32::MAX,
        };
        let fields = vec![("value".into(), Value::text(value))];
        let event = Value::Struct(Rc::new(kind), Rc::new(RefCell::new(fields)));
        self.enough = false;
        for action in actions {
            let _ = self.call(&action, vec![event.clone()]);
            if self.enough {
                break;
            }
        }
    }

    fn miss(&mut self, what: &str) -> Value {
        *self.missing.entry(what.to_owned()).or_default() += 1;
        Value::unknown(what)
    }

    fn count(&mut self) -> Result<(), Leave> {
        self.steps += 1;
        if self.steps > STEPS {
            return Err(Leave::Stop);
        }
        Ok(())
    }

    // ---- calls ----

    /// Run `work` as if it stood in another function.
    fn within<T>(&mut self, frame: Frame, work: impl FnOnce(&mut Self) -> T) -> T {
        let before = std::mem::replace(&mut self.frame, frame);
        let done = work(self);
        self.frame = before;
        done
    }

    fn call_function(&mut self, f: &Rc<Function>, of: Option<Rc<Kind>>, args: Vec<Value>) -> Ran {
        let Some(body) = &f.body else {
            return Ok(match &f.script {
                Some(script) => self.in_script(script, f, &args),
                None => self.example(&f.result, f.place.file),
            });
        };
        if self.depth > DEPTH {
            return Err(Leave::Stop);
        }
        let frame = Frame {
            file: f.place.file,
            of,
            part: self.frame.part.clone(),
        };
        let scope = Rc::new(Scope::default());
        self.depth += 1;
        let ran = self.within(frame, |run| {
            for ((pattern, ty), arg) in f.params.iter().zip(args) {
                let arg = run.fit(arg, ty);
                run.bind(pattern, &arg, &scope)?;
            }
            run.eval(body, &scope)
        });
        self.depth -= 1;
        match ran {
            Err(Leave::Return(value)) => Ok(value),
            Err(Leave::Stop) => Err(Leave::Stop),
            Err(_) => Ok(Value::Unit),
            Ok(value) => Ok(value),
        }
    }

    /// A function of the app's own scripts, which run beside the page. A text from there takes
    /// its place when the page is shown.
    fn in_script(&mut self, script: &Name, f: &Function, args: &[Value]) -> Value {
        let args: Vec<String> = args.iter().map(Value::as_json).collect();
        let call = format!("{script} [{}]", args.join(","));
        match &*f.result.name {
            "String" => Value::text(format!("{}{call}{}", node::SCRIPT, node::SCRIPT_END)),
            "" | "()" => {
                self.calls.push(call);
                Value::Unit
            }
            _ => self.example(&f.result, f.place.file),
        }
    }

    fn call_closure(&mut self, closure: &Rc<Closure>, args: Vec<Value>) -> Ran {
        let Some(body) = &closure.function.body else {
            return Ok(Value::Unit);
        };
        if self.depth > DEPTH {
            return Err(Leave::Stop);
        }
        let frame = Frame {
            file: closure.function.place.file,
            of: closure.of.clone(),
            part: self.frame.part.clone(),
        };
        let scope = Scope::inside(&closure.scope);
        self.depth += 1;
        let ran = self.within(frame, |run| {
            for (at, (pattern, _)) in closure.function.params.iter().enumerate() {
                let arg = args.get(at).cloned().unwrap_or(Value::Unit);
                run.bind(pattern, &arg, &scope)?;
            }
            run.eval(body, &scope)
        });
        self.depth -= 1;
        match ran {
            Err(Leave::Return(value)) => Ok(value),
            other => other,
        }
    }

    /// Call whatever can be called.
    fn call(&mut self, what: &Value, args: Vec<Value>) -> Ran {
        match what {
            Value::Closure(closure) => self.call_closure(closure, args),
            Value::Signal(slot) => {
                let value = slot.borrow().clone();
                Ok(value)
            }
            Value::Unknown(name) => self.call_by_name(name, args),
            _ => Ok(Value::Unit),
        }
    }

    /// `String::new` and `Settings::default` without brackets, given to someone who calls them.
    fn call_by_name(&mut self, name: &Name, args: Vec<Value>) -> Ran {
        let Some((ty, function)) = name.rsplit_once("::") else {
            return Ok(match (&**name, args.into_iter().next()) {
                ("Some", Some(value)) => Value::some(value),
                ("Ok", Some(value)) => Value::ok(value),
                ("Err", Some(value)) => Value::err(value),
                _ => Value::Unknown(name.clone()),
            });
        };
        let ty = ty.rsplit("::").next().unwrap_or(ty);
        if let Some(value) = self.known_call(ty, function, &args)? {
            return Ok(value);
        }
        if function == "default" {
            let (ty, home) = self.real_type(ty, self.frame.file);
            return Ok(self.default_named(&ty, home));
        }
        match args.split_first() {
            Some((on, args)) => self.known_method(on, function, &[], args),
            None => Ok(Value::Unknown(name.clone())),
        }
    }

    // ---- names ----

    fn path_value(&mut self, path: &Path, scope: &Rc<Scope>) -> Ran {
        let name = path.last();
        let file = self.frame.file;
        if path.words.len() == 1 {
            if let Some(slot) = scope.find(name) {
                let value = slot.borrow().clone();
                return Ok(value);
            }
            if name == "None" {
                return Ok(Value::none());
            }
        } else {
            let (ty, home) = self.type_of(path);
            if let Some(value) = self.variant(&ty, home, name, Vec::new()) {
                return Ok(value);
            }
            let found = self.program.belonging(&ty, name, home).cloned_place();
            if let Some((file, value)) = found {
                let of = Rc::new(Kind { name: ty, home });
                return self.constant(file, Some(of), &value);
            }
            if let Some(function) = self.program.method(&ty, name, home).cloned() {
                return Ok(as_closure(function, Some(Rc::new(Kind { name: ty, home }))));
            }
            if let Some(value) = values::known(&ty, name) {
                return Ok(value);
            }
        }
        let program = self.program.clone();
        if let Some((file, (_, value))) = program.constant(name, file) {
            return self.constant(file, None, value);
        }
        if let Some(function) = program.function(name, file) {
            return Ok(as_closure(function.clone(), None));
        }
        if let Some(kind) = foreign_choice(path) {
            return Ok(Value::Variant(kind, name.into(), Rc::default()));
        }
        let words: Vec<&str> = path.words.iter().map(|word| &**word).collect();
        let name = words.join("::");
        // It may be a function that is only named here.
        Ok(Value::Unknown(name.as_str().into()))
    }

    fn constant(&mut self, file: u32, of: Option<Rc<Kind>>, value: &Expr) -> Ran {
        let frame = Frame {
            file,
            of,
            part: self.frame.part.clone(),
        };
        self.within(frame, |run| run.eval(value, &Rc::new(Scope::default())))
    }

    /// The type before the last word of a path, and the file it is from.
    fn type_of(&self, path: &Path) -> (Name, u32) {
        let file = self.frame.file;
        let name = &path.words[path.words.len() - 2];
        if &**name == "Self" {
            if let Some(of) = &self.frame.of {
                return (of.name.clone(), of.home);
            }
        }
        self.real_type(name, file)
    }

    fn real_type(&self, name: &str, file: u32) -> (Name, u32) {
        if let Some((home, found)) = self.program.choice(name, file) {
            return (found.name.clone(), home);
        }
        if let Some((home, found)) = self.program.structure(name, file) {
            return (found.name.clone(), home);
        }
        if let Some(alias) = self.program.alias(name, file) {
            if &*alias.name != name {
                return self.real_type(&alias.name, file);
            }
        }
        (name.into(), file)
    }

    fn variant(&self, ty: &str, home: u32, name: &str, held: Vec<Value>) -> Option<Value> {
        let (home, choice) = self.program.choice(ty, home)?;
        let variant = choice.variants.iter().find(|one| &*one.name == name)?;
        let kind = Rc::new(Kind {
            name: choice.name.clone(),
            home,
        });
        let names = variant.fields.iter().map(|(name, _)| name.clone());
        let fields = names.zip(held).collect();
        Some(Value::Variant(
            kind,
            variant.name.clone(),
            Rc::new(RefCell::new(fields)),
        ))
    }

    fn call_path(&mut self, path: &Path, args: Vec<Value>, scope: &Rc<Scope>) -> Ran {
        let name = path.last();
        let file = self.frame.file;
        if path.words.len() == 1 {
            if let Some(slot) = scope.find(name) {
                let value = slot.borrow().clone();
                return self.call(&value, args);
            }
            match (name, args.first()) {
                ("Some", Some(value)) => return Ok(Value::some(value.clone())),
                ("Ok", Some(value)) => return Ok(Value::ok(value.clone())),
                ("Err", Some(value)) => return Ok(Value::err(value.clone())),
                _ => {}
            }
            if let Some(value) = self.hook(name, path, &args)? {
                return Ok(value);
            }
        } else {
            let (ty, home) = self.type_of(path);
            if let Some(value) = self.variant(&ty, home, name, args.clone()) {
                return Ok(value);
            }
            if let Some(function) = self.program.method(&ty, name, home).cloned() {
                let of = Rc::new(Kind { name: ty, home });
                return self.call_function(&function, Some(of), args);
            }
            if name == "default" {
                return Ok(self.default_named(&ty, home));
            }
            if let Some(value) = self.hook(name, path, &args)? {
                return Ok(value);
            }
            if let Some(value) = self.known_call(&ty, name, &args)? {
                return Ok(value);
            }
        }
        let own = if path.words.len() == 1 {
            path.last()
        } else {
            ""
        };
        if let Some((home, structure)) = self.program.structure(own, file) {
            // `Meters(3.0)`
            let kind = Rc::new(Kind {
                name: structure.name.clone(),
                home,
            });
            let names = structure.fields.iter().map(|(name, _)| name.clone());
            let fields = names.zip(args).collect();
            return Ok(Value::Struct(kind, Rc::new(RefCell::new(fields))));
        }
        if let Some(function) = self.program.function(name, file).cloned() {
            return self.call_function(&function, None, args);
        }
        let words: Vec<&str> = path.words.iter().map(|word| &**word).collect();
        if let Some(kind) = foreign_choice(path) {
            let fields = args.into_iter().enumerate();
            let fields = fields.map(|(at, arg)| (at.to_string().as_str().into(), arg));
            let fields: Vec<(Name, Value)> = fields.collect();
            return Ok(Value::Variant(kind, name.into(), Rc::new(fields.into())));
        }
        Ok(self.miss(&words.join("::")))
    }

    // ---- expressions ----

    fn eval(&mut self, expr: &Expr, scope: &Rc<Scope>) -> Ran {
        self.count()?;
        Ok(match &expr.kind {
            ast::Kind::Bool(b) => Value::Bool(*b),
            ast::Kind::Int(n) => Value::Int(*n),
            ast::Kind::Float(n) => Value::Float(*n),
            ast::Kind::Char(c) => Value::Char(*c),
            ast::Kind::Text(text) => Value::Text(text.clone()),
            ast::Kind::Format(pieces, args) => Value::text(self.format(pieces, args, scope)?),
            ast::Kind::Path(path) => self.path_value(path, scope)?,
            ast::Kind::Unary(sign, value) => {
                let value = self.eval(value, scope)?;
                values::unary(sign, &value)
            }
            ast::Kind::Binary(sign, left, right) => {
                let left = self.eval(left, scope)?;
                match (*sign, &left) {
                    ("&&", Value::Bool(false)) | ("||", Value::Bool(true)) => return Ok(left),
                    ("&&", Value::Unknown(_)) => return Ok(Value::Bool(false)),
                    ("&&" | "||", _) => return self.eval(right, scope),
                    _ => {}
                }
                let right = self.eval(right, scope)?;
                values::binary(sign, &left, &right)
            }
            ast::Kind::Assign(sign, target, value) => {
                let mut value = self.eval(value, scope)?;
                if *sign != "=" {
                    let before = self.eval(target, scope)?;
                    value = values::binary(&sign[..sign.len() - 1], &before, &value);
                }
                self.assign(target, value, scope)?;
                Value::Unit
            }
            ast::Kind::Call(function, args) if is_push_html(function, args) => {
                let page = self.eval(&args[0], scope)?.shown();
                let events = self.eval(&args[1], scope)?.items().unwrap_or_default();
                let page = page + &markdown::write(&events);
                self.assign(&args[0], Value::text(page), scope)?;
                Value::Unit
            }
            ast::Kind::Call(function, args) => {
                let args = self.eval_all(args, scope)?;
                if let ast::Kind::Path(path) = &function.kind {
                    return self.call_path(path, args, scope);
                }
                let function = self.eval(function, scope)?;
                self.call(&function, args)?
            }
            ast::Kind::Method(on, name, types, args) => {
                return self.method(on, name, types, args, scope);
            }
            ast::Kind::Field(on, name) => {
                let on = self.eval(on, scope)?;
                self.field(&on, name)
            }
            ast::Kind::Index(on, at) => {
                let on = self.eval(on, scope)?;
                let at = self.eval(at, scope)?;
                values::index(&on, &at)
            }
            ast::Kind::If(head, then, other) => {
                let inner = Scope::inside(scope);
                if self.eval(head, &inner)?.is_true() {
                    self.eval(then, &inner)?
                } else if let Some(other) = other {
                    self.eval(other, scope)?
                } else {
                    Value::Unit
                }
            }
            ast::Kind::Let(pattern, value) => {
                let value = self.eval(value, scope)?;
                Value::Bool(self.bind(pattern, &value, scope)?)
            }
            ast::Kind::Match(value, arms) => {
                let value = self.eval(value, scope)?;
                return self.choose(&value, arms, scope);
            }
            ast::Kind::Block(steps) => return self.block(steps, scope),
            ast::Kind::Closure(function) => Value::Closure(Rc::new(Closure {
                function: function.clone(),
                scope: scope.clone(),
                of: self.frame.of.clone(),
            })),
            ast::Kind::Later(function) => Value::Closure(Rc::new(Closure {
                function: function.clone(),
                scope: scope.clone(),
                of: self.frame.of.clone(),
            })),
            ast::Kind::For(pattern, from, body) => {
                let from = self.eval(from, scope)?;
                for item in from.items().unwrap_or_default() {
                    let inner = Scope::inside(scope);
                    self.bind(pattern, &item, &inner)?;
                    match self.eval(body, &inner) {
                        Err(Leave::Break(_)) => break,
                        Ok(_) | Err(Leave::Continue) => {}
                        Err(leave) => return Err(leave),
                    }
                }
                Value::Unit
            }
            ast::Kind::While(head, body) => loop {
                let inner = Scope::inside(scope);
                if !self.eval(head, &inner)?.is_true() {
                    break Value::Unit;
                }
                match self.eval(body, &inner) {
                    Err(Leave::Break(value)) => break value,
                    Ok(_) | Err(Leave::Continue) => {}
                    Err(leave) => return Err(leave),
                }
            },
            ast::Kind::Struct(path, fields, base) => {
                return self.structure(path, fields, base.as_deref(), scope);
            }
            ast::Kind::Tuple(all) if all.is_empty() => Value::Unit,
            ast::Kind::Tuple(all) => Value::tuple(self.eval_all(all, scope)?),
            ast::Kind::List(all) => Value::list(self.eval_all(all, scope)?),
            ast::Kind::Repeat(value, count) => {
                let value = self.eval(value, scope)?;
                let count = self.eval(count, scope)?.int().unwrap_or(0).clamp(0, 4096);
                Value::list((0..count).map(|_| value.copy()).collect())
            }
            ast::Kind::Range(from, to, closed) => {
                let from = match from {
                    Some(from) => self.eval(from, scope)?.int().unwrap_or(0),
                    None => 0,
                };
                let to = match to {
                    Some(to) => self.eval(to, scope)?.int().unwrap_or(from),
                    None => from + 1000,
                };
                let to = (to + i64::from(*closed)).min(from + 10_000);
                Value::list((from..to).map(Value::Int).collect())
            }
            ast::Kind::Try(value) => {
                let value = self.eval(value, scope)?;
                match value.variant() {
                    Some(("Some" | "Ok", Some(held))) => held,
                    Some(("None" | "Err", _)) => return Err(Leave::Return(value)),
                    _ => value,
                }
            }
            ast::Kind::Cast(value, ty) => {
                let value = self.eval(value, scope)?;
                values::cast(value, &ty.name)
            }
            ast::Kind::Matches(value, pattern, guard) => {
                let value = self.eval(value, scope)?;
                let inner = Scope::inside(scope);
                let mut fits = self.bind(pattern, &value, &inner)?;
                if let (true, Some(guard)) = (fits, guard) {
                    fits = self.eval(guard, &inner)?.is_true();
                }
                Value::Bool(fits)
            }
            ast::Kind::Return(value) => {
                let value = self.maybe(value.as_deref(), scope)?;
                return Err(Leave::Return(value));
            }
            ast::Kind::Break(value) => {
                let value = self.maybe(value.as_deref(), scope)?;
                return Err(Leave::Break(value));
            }
            ast::Kind::Continue => return Err(Leave::Continue),
            ast::Kind::View(views) => Value::Views(Rc::new(self.views(views, scope)?)),
            ast::Kind::Other(_) => Value::Unit,
        })
    }

    fn maybe(&mut self, value: Option<&Expr>, scope: &Rc<Scope>) -> Ran {
        value.map_or(Ok(Value::Unit), |value| self.eval(value, scope))
    }

    fn eval_all(&mut self, all: &[Expr], scope: &Rc<Scope>) -> Result<Vec<Value>, Leave> {
        all.iter().map(|one| self.eval(one, scope)).collect()
    }

    fn block(&mut self, steps: &[Step], around: &Rc<Scope>) -> Ran {
        let mut scope = Scope::inside(around);
        let mut last = Value::Unit;
        for step in steps {
            self.count()?;
            match step {
                Step::Let(binding) => {
                    let value = match &binding.value {
                        Some(value) => self.eval_as(value, binding.ty.as_ref(), &scope)?,
                        None => Value::Unit,
                    };
                    // A closure keeps the variables from before, also when the name is used again.
                    let next = Scope::inside(&scope);
                    if !self.bind(&binding.pattern, &value, &next)? {
                        if let Some(other) = &binding.other {
                            self.eval(other, &scope)?;
                        }
                    }
                    scope = next;
                }
                Step::Do(value) => {
                    self.eval(value, &scope)?;
                }
                Step::Value(value) => last = self.eval(value, &scope)?,
                Step::Item(ast::Item::Constant(name, ty, value)) => {
                    let value = self.eval_as(value, Some(ty), &scope)?;
                    scope.put(name, value);
                }
                Step::Item(ast::Item::Function(function)) => {
                    scope.put(&function.name, as_closure(function.clone(), None));
                }
                Step::Item(_) => {}
            }
        }
        Ok(last)
    }

    /// `Default::default()` and `Vec::new()` depend on the type that is wanted.
    fn eval_as(&mut self, value: &Expr, ty: Option<&Type>, scope: &Rc<Scope>) -> Ran {
        if let (Some(ty), ast::Kind::Call(function, _)) = (ty, &value.kind) {
            if let ast::Kind::Path(path) = &function.kind {
                let words: Vec<&str> = path.words.iter().map(|word| &**word).collect();
                if words == ["Default", "default"] {
                    return Ok(self.default_of(ty, self.frame.file));
                }
            }
        }
        let value = self.eval(value, scope)?;
        Ok(match ty {
            Some(ty) => self.fit(value, ty),
            None => value,
        })
    }

    fn structure(
        &mut self,
        path: &Path,
        fields: &[(Name, Expr)],
        base: Option<&Expr>,
        scope: &Rc<Scope>,
    ) -> Ran {
        let file = self.frame.file;
        let (ty, home) = match (path.words.len(), &self.frame.of) {
            (1, Some(of)) if path.last() == "Self" => (of.name.clone(), of.home),
            (1, _) => self.real_type(path.last(), file),
            _ => {
                let (ty, home) = self.type_of(path);
                if self.program.choice(&ty, home).is_some() || foreign_choice(path).is_some() {
                    let mut held = Vec::new();
                    for (name, value) in fields {
                        held.push((name.clone(), self.eval(value, scope)?));
                    }
                    let kind = Rc::new(Kind { name: ty, home });
                    let name = path.last().into();
                    return Ok(Value::Variant(kind, name, Rc::new(RefCell::new(held))));
                }
                self.real_type(path.last(), file)
            }
        };
        let known = self.program.structure(&ty, home).map(|(_, s)| s.clone());
        let types = |name: &str| {
            let fields = known.as_ref().map(|known| known.fields.iter());
            fields.and_then(|mut all| all.find(|(field, _)| &**field == name).map(|(_, ty)| ty))
        };
        let mut all = Vec::with_capacity(fields.len());
        for (name, value) in fields {
            all.push((name.clone(), self.eval_as(value, types(name), scope)?));
        }
        if let Some(base) = base {
            let is_default = matches!(&base.kind, ast::Kind::Call(f, _)
                if matches!(&f.kind, ast::Kind::Path(p) if p.last() == "default"));
            let base = if is_default {
                self.default_named(&ty, home)
            } else {
                self.eval(base, scope)?
            };
            if let Value::Struct(_, more) = base {
                for (name, value) in more.borrow().iter() {
                    if !all.iter().any(|(known, _)| known == name) {
                        all.push((name.clone(), value.clone()));
                    }
                }
            }
        }
        let kind = Rc::new(Kind { name: ty, home });
        Ok(Value::Struct(kind, Rc::new(RefCell::new(all))))
    }

    fn format(
        &mut self,
        pieces: &[Piece],
        args: &[Expr],
        scope: &Rc<Scope>,
    ) -> Result<String, Leave> {
        let inner = Scope::inside(scope);
        let mut values = Vec::new();
        for arg in args {
            // `format!("{x}", x = 1)`
            values.push(self.eval(arg, &inner)?);
        }
        let mut next = 0;
        let mut text = String::new();
        for piece in pieces {
            let (value, look) = match piece {
                Piece::Text(plain) => {
                    text.push_str(plain);
                    continue;
                }
                Piece::Value(value, look) => (self.eval(value, &inner)?, look),
                Piece::Argument(at, look) => {
                    let at = at.unwrap_or_else(|| {
                        next += 1;
                        next - 1
                    });
                    (values.get(at).cloned().unwrap_or(Value::Unit), look)
                }
            };
            text.push_str(&self.written(&value, look)?);
        }
        Ok(text)
    }

    /// `value` as a text, the way its type wants it.
    fn written(&mut self, value: &Value, look: &str) -> Result<String, Leave> {
        let kind = match value {
            Value::Struct(kind, _) | Value::Variant(kind, _, _) if !look.contains('?') => kind,
            _ => return Ok(value.formatted(look)),
        };
        let Some(function) = self.program.written(&kind.name, kind.home).cloned() else {
            return Ok(value.formatted(look));
        };
        let out = Value::signal(Value::text(""));
        self.call_function(
            &function,
            Some(kind.clone()),
            vec![value.clone(), out.clone()],
        )?;
        Ok(out.shown())
    }

    // ---- places ----

    fn field(&mut self, on: &Value, name: &str) -> Value {
        let find = |fields: &Fields| {
            let all = fields.borrow();
            let found = all.iter().find(|(field, _)| &**field == name);
            found.map(|(_, value)| value.clone())
        };
        let found = match on {
            Value::Struct(_, fields) | Value::Variant(_, _, fields) => find(fields),
            Value::Tuple(all) => {
                let at: Option<usize> = name.parse().ok();
                at.and_then(|at| all.borrow().get(at).cloned())
            }
            // `range.start`
            Value::List(all) => {
                let all = all.borrow();
                match name {
                    "start" => Some(all.first().cloned().unwrap_or(Value::Int(0))),
                    "end" => {
                        let last = all.last().and_then(Value::int).unwrap_or(-1);
                        Some(Value::Int(last + 1))
                    }
                    _ => None,
                }
            }
            Value::Signal(slot) => {
                let inside = slot.borrow().clone();
                return self.field(&inside, name);
            }
            Value::Unknown(what) => return Value::unknown(&format!("{what}.{name}")),
            _ => None,
        };
        found.unwrap_or_else(|| self.miss(&format!(".{name}")))
    }

    fn assign(&mut self, target: &Expr, value: Value, scope: &Rc<Scope>) -> Result<(), Leave> {
        match &target.kind {
            ast::Kind::Path(path) if path.words.len() == 1 => {
                if let Some(slot) = scope.find(path.last()) {
                    let state = match &*slot.borrow() {
                        // `*state.write() = x` through a name for it.
                        Value::Signal(state) if !matches!(value, Value::Signal(_)) => {
                            Some(state.clone())
                        }
                        _ => None,
                    };
                    match state {
                        Some(state) => *state.borrow_mut() = value,
                        None => *slot.borrow_mut() = value,
                    }
                }
            }
            ast::Kind::Field(on, name) => {
                let mut on = self.eval(on, scope)?;
                if let Value::Signal(slot) = &on {
                    let inside = slot.borrow().clone();
                    on = inside;
                }
                match on {
                    Value::Struct(_, fields) | Value::Variant(_, _, fields) => {
                        let mut all = fields.borrow_mut();
                        match all.iter_mut().find(|(field, _)| field == name) {
                            Some((_, old)) => *old = value,
                            None => all.push((name.clone(), value)),
                        }
                    }
                    Value::Tuple(all) => {
                        let at: usize = name.parse().unwrap_or(usize::MAX);
                        if let Some(old) = all.borrow_mut().get_mut(at) {
                            *old = value;
                        }
                    }
                    _ => {}
                }
            }
            ast::Kind::Index(on, at) => {
                let on = self.eval(on, scope)?;
                let at = self.eval(at, scope)?.int().unwrap_or(-1);
                if let Value::List(all) = on {
                    if let Some(old) = all.borrow_mut().get_mut(at as usize) {
                        *old = value;
                    }
                }
            }
            ast::Kind::Method(on, name, _, _)
                if matches!(&**name, "write" | "borrow_mut" | "as_mut") =>
            {
                let on = self.eval(on, scope)?;
                if let Value::Signal(slot) = on {
                    *slot.borrow_mut() = value;
                }
            }
            _ => {}
        }
        Ok(())
    }
}

/// A function of the app as a value.
fn as_closure(function: Rc<Function>, of: Option<Rc<Kind>>) -> Value {
    Value::Closure(Rc::new(Closure {
        function,
        scope: Rc::new(Scope::default()),
        of,
    }))
}

/// The file and the value of a constant.
trait ClonedPlace {
    fn cloned_place(self) -> Option<(u32, Rc<Expr>)>;
}

impl ClonedPlace for Option<(u32, &(Type, Rc<Expr>))> {
    fn cloned_place(self) -> Option<(u32, Rc<Expr>)> {
        self.map(|(file, (_, value))| (file, value.clone()))
    }
}

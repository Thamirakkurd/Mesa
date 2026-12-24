//! Runs the Kotlin code of an app just far enough to know what it shows.

mod call;
mod class;
mod types;
mod work;

use std::cell::Cell;
use std::collections::HashMap;
use std::rc::Rc;

use super::compose::Compose;
use super::program::Program;
use super::resources::Resources;
use super::scope::Scope;
use super::value::{Args, Closure, Field, From, Val};
use super::views::Views;
use crate::kotlin::ast::{Class, Expr, For, Kind, Name, Names, Piece, Step, Test, Type, When};

pub use self::class::is_error;
pub use self::work::Work;

/// So many steps a page may take. More means that something never ends.
const STEPS: u64 = 6_000_000;
/// Work beside the drawing has fewer steps.
const WORK_STEPS: u64 = 1_000_000;
/// So deep calls may go.
const DEPTH: usize = 220;
/// So much of the stack may be in use. Whoever draws has [`crate::STACK_BYTES`].
const MOST_STACK: usize = crate::STACK_BYTES / 4 * 3;

/// Why the next step is not the one below.
pub enum Leave {
    /// To the function with this name, or to the nearest one that is no lambda.
    Return(Option<Name>, Val),
    Break(Option<Name>),
    Continue(Option<Name>),
    Throw(Val),
    /// `delay(…)`: go on later, and what is still to do then.
    Pause(Box<Pause>),
    /// It takes too long or goes too deep.
    Stop,
}

pub struct Pause {
    pub ms: u64,
    /// The innermost comes first.
    pub rest: Vec<Rest>,
}

/// What is left to do after a pause.
pub enum Rest {
    /// The step at this place has its value now. Those behind it follow.
    Steps(Rc<[Step]>, usize, Rc<Scope>),
    While(Option<Name>, Expr, Expr, Rc<Scope>),
    For(For, Vec<Val>, Rc<Scope>),
    /// The end of a function, or of a lambda with a name.
    Call(Name, bool),
}

pub type Ran = Result<Val, Leave>;

/// An app that is shown.
pub struct Run {
    pub program: Rc<Program>,
    pub resources: Rc<Resources>,
    /// What is on the screen, and what it remembers.
    pub ui: Compose,
    /// What is only there if the app is made of views.
    pub views: Views,
    /// The values of variables outside of classes.
    variables: HashMap<(u32, Name), Field>,
    /// What there is one of: objects, companions, the values of an enum.
    singles: HashMap<*const Class, Val>,
    entries: HashMap<*const Class, Rc<Vec<Val>>>,
    /// One of each class that is handed around: view models, stores.
    handed: HashMap<*const Class, Val>,
    /// The type that the next value is wanted for.
    want: Option<Type>,
    /// The name of the variable that the next value is for.
    hint: Option<Name>,
    pub later: Vec<Work>,
    given_out: u64,
    /// Milliseconds since the app was opened.
    pub clock: u64,
    /// Milliseconds since 1970, and by how many minutes the clock on the wall is ahead.
    pub now_ms: i64,
    pub ahead_min: i64,
    /// What the app wrote down, by the name of the place.
    pub kept: HashMap<String, Val>,
    pub dark: bool,
    steps: Cell<u64>,
    depth: usize,
    /// The variables outside of classes that get their value now.
    making: Vec<(u32, Name)>,
    /// The names of the functions that run now, and which ones ran when it had to stop.
    pub inside: Vec<Name>,
    pub stopped: Option<String>,
    /// Where the stack was when this began.
    stack: usize,
    /// Names from outside that were needed, for those who want to know what is missing.
    pub missing: HashMap<String, usize>,
}

impl Run {
    pub fn new(program: Rc<Program>, resources: Rc<Resources>) -> Self {
        Self {
            program,
            resources,
            ui: Compose::default(),
            views: Views::default(),
            variables: HashMap::new(),
            singles: HashMap::new(),
            entries: HashMap::new(),
            handed: HashMap::new(),
            want: None,
            hint: None,
            later: Vec::new(),
            given_out: 0,
            clock: 0,
            now_ms: 1_766_512_800_000,
            ahead_min: 0,
            kept: HashMap::new(),
            dark: false,
            steps: Cell::new(0),
            depth: 0,
            making: Vec::new(),
            inside: Vec::new(),
            stopped: None,
            stack: 0,
            missing: HashMap::new(),
        }
    }

    /// Begin to count steps anew.
    pub fn fresh(&mut self, is_work: bool) {
        self.steps.set(if is_work { STEPS - WORK_STEPS } else { 0 });
        self.depth = 0;
        self.stack = stack_now();
        self.want = None;
        self.hint = None;
    }

    pub fn miss(&mut self, what: &str) -> Val {
        *self.missing.entry(what.to_owned()).or_default() += 1;
        Val::unknown(what)
    }

    fn count(&self) -> Result<(), Leave> {
        let steps = self.steps.get() + 1;
        self.steps.set(steps);
        // Code that calls itself without end would take the whole program with it.
        if steps > STEPS || self.stack.abs_diff(stack_now()) > MOST_STACK {
            return Err(Leave::Stop);
        }
        Ok(())
    }

    /// A number that nobody else has.
    pub fn next_number(&mut self) -> u64 {
        self.given_out += 1;
        self.given_out
    }

    /// The name of the variable that is being made, once.
    pub fn take_hint(&mut self) -> Option<Name> {
        self.hint.take()
    }

    /// The type that is asked for, once.
    pub fn take_want(&mut self) -> Option<Type> {
        self.want.take()
    }

    pub fn set_want(&mut self, want: Option<Type>) {
        self.want = want;
    }

    // ---- steps ----

    /// Do the steps from `at` on. The value is that of the last one.
    fn steps(&mut self, steps: &Rc<[Step]>, at: usize, scope: &Rc<Scope>) -> Ran {
        let mut last = Val::Unit;
        for at in at..steps.len() {
            self.count()?;
            match self.step(&steps[at], scope) {
                Ok(value) => last = value,
                Err(Leave::Pause(mut pause)) => {
                    let rest = Rest::Steps(steps.clone(), at, scope.clone());
                    pause.rest.push(rest);
                    return Err(Leave::Pause(pause));
                }
                Err(leave) => return Err(leave),
            }
        }
        Ok(last)
    }

    fn step(&mut self, step: &Step, scope: &Rc<Scope>) -> Ran {
        let value = match step {
            Step::Value(value) => return self.eval(value, scope),
            Step::Variable(variable) => {
                let from = variable.by.as_ref().or(variable.value.as_ref());
                self.hint = Some(variable.name.clone());
                self.want.clone_from(&variable.ty);
                let value = match from {
                    Some(from) => self.eval(from, scope)?,
                    None => Val::Null,
                };
                self.hint = None;
                self.want = None;
                value
            }
            Step::Parts(_, value) => self.eval(value, scope)?,
            Step::Function(_) | Step::Class(_) => Val::Unit,
        };
        self.finish(step, value, scope)
    }

    /// Put the value of a step where it belongs.
    fn finish(&mut self, step: &Step, value: Val, scope: &Rc<Scope>) -> Ran {
        match step {
            Step::Value(expr) => {
                if let Kind::Assign("=", target, _) = &expr.kind {
                    // Only after a pause. Without one it has its value already.
                    if !matches!(value, Val::Unit) {
                        self.assign(target, value, scope)?;
                        return Ok(Val::Unit);
                    }
                }
                return Ok(value);
            }
            Step::Variable(variable) => {
                let value = match &variable.ty {
                    Some(ty) if variable.by.is_none() => self.fit(value, ty, scope.file),
                    _ => value,
                };
                scope.put_by(&variable.name, value, variable.by.is_some());
            }
            Step::Parts(names, _) => self.put_parts(names, &value, scope)?,
            Step::Function(function) => {
                let closure = Closure {
                    function: function.clone(),
                    scope: scope.clone(),
                    this: None,
                };
                scope.put(&function.name, Val::Closure(Rc::new(closure)));
            }
            Step::Class(class) => {
                scope.put(&class.name, Val::Class(class.clone()));
            }
        }
        Ok(Val::Unit)
    }

    fn put_names(&mut self, names: &Names, value: &Val, scope: &Rc<Scope>) -> Result<(), Leave> {
        match names {
            Names::One(name) => scope.put(name, value.clone()),
            Names::Parts(names) => self.put_parts(names, value, scope)?,
        }
        Ok(())
    }

    /// `val (a, _, c) = value`
    fn put_parts(
        &mut self,
        names: &[Option<Name>],
        value: &Val,
        scope: &Rc<Scope>,
    ) -> Result<(), Leave> {
        for (at, name) in names.iter().enumerate() {
            if let Some(name) = name {
                let part = self.component(value, at, scope)?;
                scope.put(name, part);
            }
        }
        Ok(())
    }

    /// Go on after a pause.
    pub fn go_on(&mut self, rest: Vec<Rest>, value: Val) -> Ran {
        let mut ran: Ran = Ok(value);
        let mut rest = rest.into_iter();
        while let Some(next) = rest.next() {
            ran = match (next, ran) {
                (Rest::Steps(steps, at, scope), Ok(value)) => {
                    match self.finish(&steps[at], value, &scope) {
                        Ok(value) if at + 1 == steps.len() => Ok(value),
                        Ok(_) => self.steps(&steps, at + 1, &scope),
                        Err(leave) => Err(leave),
                    }
                }
                (Rest::While(label, head, body, scope), ran) => match again(ran, label.as_ref()) {
                    Ok(true) => self.while_loop(label.as_ref(), &head, &body, false, &scope),
                    Ok(false) => Ok(Val::Unit),
                    Err(leave) => Err(leave),
                },
                (Rest::For(what, items, scope), ran) => match again(ran, what.label.as_ref()) {
                    Ok(true) => self.for_loop(&what, items, &scope),
                    Ok(false) => Ok(Val::Unit),
                    Err(leave) => Err(leave),
                },
                (Rest::Call(name, is_lambda), ran) => call::returned(ran, &name, is_lambda),
                (_, leave) => leave,
            };
            if let Err(Leave::Pause(mut pause)) = ran {
                pause.rest.extend(rest);
                return Err(Leave::Pause(pause));
            }
        }
        ran
    }

    // ---- expressions ----

    pub fn eval(&mut self, expr: &Expr, scope: &Rc<Scope>) -> Ran {
        self.count()?;
        Ok(match &expr.kind {
            Kind::Null => Val::Null,
            Kind::Bool(b) => Val::Bool(*b),
            Kind::Int(n) => Val::Int(*n),
            Kind::Float(n) => Val::Float(*n),
            Kind::Char(c) => Val::Char(*c),
            Kind::Text(text) => Val::Text(text.clone()),
            Kind::Template(pieces) => {
                let mut text = String::new();
                for piece in pieces {
                    match piece {
                        Piece::Words(words) => text.push_str(words),
                        Piece::Value(value) => {
                            let value = self.eval(value, scope)?;
                            text.push_str(&self.written(&value));
                        }
                    }
                }
                Val::text(text)
            }
            Kind::Name(name) => return self.name(name, scope),
            Kind::This(label) => this(scope, label.as_deref()),
            Kind::Super => this(scope, None),
            Kind::Member(on, name, safe) => {
                let on = self.eval(on, scope)?;
                if *safe && on.is_nothing() {
                    return Ok(Val::Null);
                }
                return self.member(&on, name, scope);
            }
            Kind::Call(call) => return self.call_expr(call, expr.line, scope),
            Kind::Index(on, at) => {
                let on = self.eval(on, scope)?;
                let mut given = Vec::with_capacity(at.len());
                for at in at {
                    given.push(self.eval(at, scope)?);
                }
                return self.method(&on, "get", Args::of(given), scope);
            }
            Kind::Unary(sign, value) => {
                let value = self.eval(value, scope)?;
                match (*sign, &value) {
                    ("!", Val::Bool(b)) => Val::Bool(!b),
                    ("!", _) => Val::Bool(true),
                    ("-", _) => minus(&value),
                    _ => value,
                }
            }
            Kind::Step(target, by, new_counts) => {
                let before = self.eval(target, scope)?;
                let after = match &before {
                    Val::Int(n) => Val::Int(n + by),
                    Val::Float(n) => Val::Float(n + *by as f64),
                    other => other.clone(),
                };
                self.assign(target, after.clone(), scope)?;
                if *new_counts {
                    after
                } else {
                    before
                }
            }
            Kind::Binary(sign, left, right) => return self.two(sign, left, right, scope),
            Kind::Infix(left, name, right) => {
                let left = self.eval(left, scope)?;
                let right = self.eval(right, scope)?;
                let args = Args {
                    line: expr.line,
                    file: scope.file,
                    ..Args::of(vec![right])
                };
                return self.method(&left, name, args, scope);
            }
            Kind::Sure(value) => {
                let value = self.eval(value, scope)?;
                if matches!(value, Val::Null) {
                    return Err(Leave::Throw(failure("NullPointerException", Val::Null)));
                }
                value
            }
            Kind::Assign(sign, target, value) => {
                self.set_to(sign, target, value, scope)?;
                Val::Unit
            }
            Kind::If(head, then, other) => {
                if self.eval(head, scope)?.is_true() {
                    return self.eval(then, scope);
                }
                match other {
                    Some(other) => return self.eval(other, scope),
                    None => Val::Unit,
                }
            }
            Kind::When(when) => return self.when(when, scope),
            Kind::Try(what) => {
                let ran = self.eval(&what.body, scope);
                let ran = match ran {
                    Err(Leave::Throw(thrown)) => {
                        let caught = what.catches.iter().find(|(_, ty, _)| {
                            matches!(&*ty.name, "Exception" | "Throwable" | "RuntimeException")
                                || self.is_a(&thrown, ty, scope.file)
                        });
                        match caught {
                            Some((name, _, body)) => {
                                let inner = Scope::inside(scope);
                                inner.put(name, thrown);
                                self.eval(body, &inner)
                            }
                            None => Err(Leave::Throw(thrown)),
                        }
                    }
                    other => other,
                };
                if let (Some(finally), false) = (&what.finally, matches!(ran, Err(Leave::Pause(_))))
                {
                    self.eval(finally, scope)?;
                }
                return ran;
            }
            Kind::Is(value, ty, yes) => {
                let value = self.eval(value, scope)?;
                Val::Bool(self.is_a(&value, ty, scope.file) == *yes)
            }
            Kind::As(value, ty, safe) => {
                let value = self.eval(value, scope)?;
                if *safe && !value.is_nothing() && !self.is_a(&value, ty, scope.file) {
                    return Ok(Val::Null);
                }
                value
            }
            Kind::In(value, all, yes) => {
                let value = self.eval(value, scope)?;
                let all = self.eval(all, scope)?;
                let found = self.method(&all, "contains", Args::of(vec![value]), scope)?;
                Val::Bool(found.is_true() == *yes)
            }
            Kind::Lambda(function) => Val::Closure(Rc::new(Closure {
                function: function.clone(),
                scope: scope.clone(),
                this: None,
            })),
            Kind::Object(class) => {
                return self.make(class, Args::default(), Some(scope.clone()));
            }
            Kind::Block(steps) => return self.steps(steps, 0, &Scope::inside(scope)),
            Kind::Return(value, label) => {
                let value = match value {
                    Some(value) => self.eval(value, scope)?,
                    None => Val::Unit,
                };
                return Err(Leave::Return(label.clone(), value));
            }
            Kind::Break(label) => return Err(Leave::Break(label.clone())),
            Kind::Continue(label) => return Err(Leave::Continue(label.clone())),
            Kind::Throw(value) => {
                let value = self.eval(value, scope)?;
                return Err(Leave::Throw(value));
            }
            Kind::Reference(on, name) => {
                let on = match on {
                    Some(on) => Some(self.eval(on, scope)?),
                    None => match this(scope, None) {
                        Val::Null => None,
                        this => Some(this),
                    },
                };
                match (on, &**name) {
                    (Some(on), "class" | "java") => on,
                    (Some(Val::Class(class)), name) if self.has_function(&class, name) => {
                        Val::Reference(Rc::new((None, name.into())))
                    }
                    (on, _) => Val::Reference(Rc::new((on, name.clone()))),
                }
            }
            Kind::For(what) => {
                let from = self.eval(&what.from, scope)?;
                let items = self.through(&from, scope)?;
                return self.for_loop(what, items, scope);
            }
            Kind::While(label, head, body, once) => {
                return self.while_loop(label.as_ref(), head, body, *once, scope);
            }
        })
    }

    fn for_loop(&mut self, what: &For, items: Vec<Val>, scope: &Rc<Scope>) -> Ran {
        let mut items = items.into_iter();
        while let Some(item) = items.next() {
            self.count()?;
            let inner = Scope::inside(scope);
            self.put_names(&what.names, &item, &inner)?;
            let ran = self.eval(&what.body, &inner);
            if let Err(Leave::Pause(mut pause)) = ran {
                let rest = Rest::For(what.clone(), items.collect(), scope.clone());
                pause.rest.push(rest);
                return Err(Leave::Pause(pause));
            }
            if !again(ran, what.label.as_ref())? {
                break;
            }
        }
        Ok(Val::Unit)
    }

    fn while_loop(
        &mut self,
        label: Option<&Name>,
        head: &Expr,
        body: &Expr,
        once: bool,
        scope: &Rc<Scope>,
    ) -> Ran {
        let mut first = once;
        while first || self.eval(head, scope)?.is_true() {
            self.count()?;
            first = false;
            let ran = self.eval(body, scope);
            if let Err(Leave::Pause(mut pause)) = ran {
                let rest = Rest::While(label.cloned(), head.clone(), body.clone(), scope.clone());
                pause.rest.push(rest);
                return Err(Leave::Pause(pause));
            }
            if !again(ran, label)? {
                break;
            }
        }
        Ok(Val::Unit)
    }

    fn when(&mut self, when: &When, scope: &Rc<Scope>) -> Ran {
        let scope = &Scope::inside(scope);
        let subject = match &when.subject {
            Some(subject) => {
                let subject = self.eval(subject, scope)?;
                if let Some(name) = &when.name {
                    scope.put(name, subject.clone());
                }
                Some(subject)
            }
            None => None,
        };
        for arm in &when.arms {
            let mut fits = arm.tests.is_empty();
            for test in &arm.tests {
                fits = match (test, &subject) {
                    (Test::Value(value), Some(subject)) => {
                        let value = self.eval(value, scope)?;
                        self.equal(subject, &value)?
                    }
                    (Test::Value(value), None) => self.eval(value, scope)?.is_true(),
                    (Test::Is(ty, yes), Some(subject)) => {
                        self.is_a(subject, ty, scope.file) == *yes
                    }
                    (Test::In(all, yes), Some(subject)) => {
                        let all = self.eval(all, scope)?;
                        let args = Args::of(vec![subject.clone()]);
                        self.method(&all, "contains", args, scope)?.is_true() == *yes
                    }
                    _ => false,
                };
                if fits {
                    break;
                }
            }
            if fits {
                return self.eval(&arm.body, scope);
            }
        }
        Ok(Val::Unit)
    }

    fn two(&mut self, sign: &str, left: &Expr, right: &Expr, scope: &Rc<Scope>) -> Ran {
        let left = self.eval(left, scope)?;
        match sign {
            "&&" if !left.is_true() => return Ok(Val::Bool(false)),
            "||" if left.is_true() => return Ok(left),
            "&&" | "||" => return Ok(Val::Bool(self.eval(right, scope)?.is_true())),
            "?:" if left.is_nothing() => return self.eval(right, scope),
            "?:" => return Ok(left),
            _ => {}
        }
        let right = self.eval(right, scope)?;
        self.calculate(sign, &left, &right, scope)
    }

    pub fn equal(&mut self, left: &Val, right: &Val) -> Result<bool, Leave> {
        if let Val::Object(object) = left {
            if let Some(function) = self.function_of(object, "equals", 1) {
                let args = Args::of(vec![right.clone()]);
                let same = self.call_function(&function, Some(left.clone()), args, None)?;
                return Ok(same.is_true());
            }
        }
        Ok(left.same(right))
    }

    fn calculate(&mut self, sign: &str, left: &Val, right: &Val, scope: &Rc<Scope>) -> Ran {
        let known = match sign {
            "==" => return Ok(Val::Bool(self.equal(left, right)?)),
            "!=" => return Ok(Val::Bool(!self.equal(left, right)?)),
            "===" | "!==" => return Ok(Val::Bool(left.same(right) == (sign == "==="))),
            "<" | ">" | "<=" | ">=" => {
                if left.is_nothing() || right.is_nothing() {
                    return Ok(Val::Bool(false));
                }
                let order = self.compare(left, right, scope)?;
                return Ok(Val::Bool(match sign {
                    "<" => order.is_lt(),
                    ">" => order.is_gt(),
                    "<=" => order.is_le(),
                    _ => order.is_ge(),
                }));
            }
            ".." | "..<" => {
                let known = super::library::number::range_of(sign, left, right);
                return Ok(known);
            }
            _ => super::library::number::calculate(sign, left, right),
        };
        if let Some(known) = known {
            return Ok(known);
        }
        let name = match sign {
            "+" => "plus",
            "-" => "minus",
            "*" => "times",
            "/" => "div",
            _ => "rem",
        };
        self.method(left, name, Args::of(vec![right.clone()]), scope)
    }

    pub fn compare(
        &mut self,
        left: &Val,
        right: &Val,
        scope: &Rc<Scope>,
    ) -> Result<std::cmp::Ordering, Leave> {
        if let Val::Object(object) = left {
            if self.function_of(object, "compareTo", 1).is_some() {
                let args = Args::of(vec![right.clone()]);
                let order = self.method(left, "compareTo", args, scope)?;
                return Ok(order.int().unwrap_or(0).cmp(&0));
            }
        }
        Ok(left.order(right))
    }

    // ---- names ----

    fn name(&mut self, name: &Name, scope: &Rc<Scope>) -> Ran {
        if let Some(field) = scope.local(name) {
            let field = field.borrow().clone();
            return self.read(&field);
        }
        let mut at = Some(scope);
        while let Some(here) = at {
            if let Some((_, this)) = &here.this {
                if let Some(value) = self.own_member(this, name, scope)? {
                    return Ok(value);
                }
            }
            at = here.around.as_ref();
        }
        self.outer_name(name, scope.file)
    }

    /// A name that stands in no function and no class.
    fn outer_name(&mut self, name: &Name, file: u32) -> Ran {
        let program = self.program.clone();
        if let Some(variable) = self.outer_variable(&program, name, file) {
            return self.variable(variable);
        }
        if let Some(class) = program.class(name, file) {
            return self.class_value(class);
        }
        if let Some(value) = self.library_name(name) {
            return Ok(value);
        }
        // `import com.app.Tab.Home`
        if let Some(path) = program.import(name, file) {
            let mut words = path.rsplit('.');
            let last = words.next().unwrap_or(name);
            let around = words.next().unwrap_or("");
            if let Some(class) = program.class(around, file) {
                let class = self.class_value(class)?;
                if let Some(value) = self.own_member(&class, last, &Scope::new(file, None))? {
                    return Ok(value);
                }
            }
            let is_type = |word: &str| word.starts_with(char::is_uppercase);
            if is_type(around) {
                return Ok(self.lib_member(around, last));
            }
            if is_type(last) {
                return Ok(Val::Lib(last.into()));
            }
        }
        if let Some(ty) = program.alias(name) {
            if *ty.name != **name {
                return self.outer_name(&ty.name.clone(), file);
            }
        }
        if name.starts_with(char::is_uppercase) {
            return Ok(Val::Lib(name.clone()));
        }
        // The first word of a whole path, as in `androidx.compose.ui.Modifier`.
        if [
            "androidx", "android", "com", "org", "io", "kotlin", "kotlinx", "java", "javax", "dev",
        ]
        .contains(&&**name)
        {
            return Ok(Val::Lib("".into()));
        }
        if &**name == "application" {
            if let Some(app) = self.application() {
                return Ok(app);
            }
        }
        Ok(self.miss(name))
    }

    /// An object is there itself. Of other classes there is only the class.
    pub fn class_value(&mut self, class: &Rc<Class>) -> Ran {
        use crate::kotlin::ast::Sort;
        if class.sort == Sort::Object {
            return self.single(class);
        }
        Ok(Val::Class(class.clone()))
    }

    /// In `val Typography = Typography(…)` the second name is not the variable itself.
    pub fn outer_variable<'a>(
        &self,
        program: &'a Program,
        name: &str,
        file: u32,
    ) -> Option<&'a Rc<crate::kotlin::ast::Variable>> {
        let variable = program.variable(name, file)?;
        let is_made_now = |made: &(u32, Name)| made.0 == variable.file && made.1 == variable.name;
        (!self.making.iter().any(is_made_now)).then_some(variable)
    }

    /// A variable outside of classes. It gets its value when it is asked for the first time.
    fn variable(&mut self, variable: &Rc<crate::kotlin::ast::Variable>) -> Ran {
        let key = (variable.file, variable.name.clone());
        if let Some(field) = self.variables.get(&key).cloned() {
            return self.read(&field);
        }
        let scope = Scope::new(variable.file, None);
        if let Some(getter) = &variable.getter {
            return self.call_function(getter, None, Args::default(), None);
        }
        let from = variable.by.as_ref().or(variable.value.as_ref());
        self.want.clone_from(&variable.ty);
        self.making.push(key.clone());
        let value = match from {
            Some(from) => self.eval(from, &scope),
            None => Ok(Val::Null),
        };
        self.making.pop();
        let value = value?;
        self.want = None;
        let value = match &variable.ty {
            Some(ty) if variable.by.is_none() => self.fit(value, ty, variable.file),
            _ => value,
        };
        let field = Field {
            value,
            by: variable.by.is_some(),
        };
        self.variables.insert(key, field.clone());
        self.read(&field)
    }

    /// The value of a variable, also of one that asks another for it.
    pub fn read(&mut self, field: &Field) -> Ran {
        if field.by {
            return self.value_of(&field.value);
        }
        Ok(field.value.clone())
    }

    /// What `by` gives, and what `.value` gives.
    pub fn value_of(&mut self, held: &Val) -> Ran {
        match held {
            Val::State(state) => {
                let Some(from) = &state.from else {
                    return Ok(state.held());
                };
                match from {
                    From::Work(work) => self.call(work, Args::default()),
                    From::Others(others, work) => {
                        let mut given = Vec::with_capacity(others.len());
                        for other in others {
                            given.push(self.value_of(other)?);
                        }
                        // `combine(a, b, c) { all -> all[0] }`
                        if let Val::Closure(closure) = work {
                            if given.len() > 1 && closure.function.params.len() < 2 {
                                given = vec![Val::list(given)];
                            }
                        }
                        self.call(work, Args::of(given))
                    }
                    From::Or(other, first) => {
                        let value = self.value_of(other)?;
                        Ok(if value.is_nothing() {
                            first.clone()
                        } else {
                            value
                        })
                    }
                    From::Inside(other, work) => {
                        let value = self.value_of(other)?;
                        let inner = self.call(work, Args::of(vec![value]))?;
                        self.value_of(&inner)
                    }
                }
            }
            Val::Thing(thing) if &*thing.kind == "Lazy" => {
                if let Some(value) = held.part("value") {
                    return Ok(value);
                }
                let work = held.part("work").unwrap_or(Val::Null);
                let value = self.call(&work, Args::default())?;
                thing
                    .fields
                    .borrow_mut()
                    .push(("value".into(), value.clone()));
                Ok(value)
            }
            Val::Thing(_) => Ok(held.part("value").unwrap_or_else(|| held.clone())),
            Val::Object(object) if self.function_of(object, "getValue", 2).is_some() => {
                let args = Args::of(vec![Val::Null, Val::Null]);
                self.method(held, "getValue", args, &Scope::new(0, None))
            }
            other => Ok(other.clone()),
        }
    }

    /// Give a state, or what stands for one, a new value.
    pub fn set_value(&mut self, held: &Val, value: Val) -> bool {
        match held {
            Val::State(state) => {
                state.set(value);
                true
            }
            Val::Thing(thing) => {
                set_part(thing, "value", value);
                true
            }
            Val::Object(object) if self.function_of(object, "setValue", 3).is_some() => {
                let args = Args::of(vec![Val::Null, Val::Null, value]);
                let _ = self.method(held, "setValue", args, &Scope::new(0, None));
                true
            }
            _ => false,
        }
    }

    // ---- new values ----

    fn set_to(
        &mut self,
        sign: &str,
        target: &Expr,
        value: &Expr,
        scope: &Rc<Scope>,
    ) -> Result<(), Leave> {
        let mut value = self.eval(value, scope)?;
        if sign != "=" {
            let before = self.eval(target, scope)?;
            let sign = &sign[..1];
            // A list is changed itself.
            if let Val::List(_) | Val::Set(_) | Val::Map(_) = before {
                let name = if sign == "+" {
                    "plusAssign"
                } else {
                    "minusAssign"
                };
                self.method(&before, name, Args::of(vec![value]), scope)?;
                return Ok(());
            }
            value = self.calculate(sign, &before, &value, scope)?;
        }
        self.assign(target, value, scope)
    }

    fn assign(&mut self, target: &Expr, value: Val, scope: &Rc<Scope>) -> Result<(), Leave> {
        match &target.kind {
            Kind::Name(name) => self.assign_name(name, value, scope),
            Kind::Member(on, name, _) => {
                let on = self.eval(on, scope)?;
                self.set_member(&on, name, value)?;
                Ok(())
            }
            Kind::Index(on, at) => {
                let on = self.eval(on, scope)?;
                let mut args = Vec::with_capacity(at.len() + 1);
                for at in at {
                    args.push(self.eval(at, scope)?);
                }
                args.push(value);
                self.method(&on, "set", Args::of(args), scope)?;
                Ok(())
            }
            Kind::Sure(target) => self.assign(target, value, scope),
            _ => Ok(()),
        }
    }

    fn assign_name(&mut self, name: &Name, value: Val, scope: &Rc<Scope>) -> Result<(), Leave> {
        if let Some(field) = scope.local(name) {
            let held = field.borrow().clone();
            if held.by {
                self.set_value(&held.value, value);
            } else {
                field.borrow_mut().value = value;
            }
            return Ok(());
        }
        let mut at = Some(scope);
        while let Some(here) = at {
            if let Some((_, this)) = &here.this {
                // A thing of a library takes only parts that it has.
                let takes = Self::outside_takes(this, name);
                if takes && self.set_member(this, name, value.clone())? {
                    return Ok(());
                }
            }
            at = here.around.as_ref();
        }
        let program = self.program.clone();
        if let Some(variable) = program.variable(name, scope.file) {
            // Its first value, so that a state stays the same one.
            self.variable(variable)?;
            let key = (variable.file, variable.name.clone());
            if let Some(field) = self.variables.get(&key).cloned() {
                if field.by {
                    self.set_value(&field.value, value);
                } else {
                    self.variables.insert(key, Field { value, by: false });
                }
            }
            return Ok(());
        }
        // `Paint().apply { color = red }`
        if let this @ Val::Thing(_) = this(scope, None) {
            self.set_member(&this, name, value)?;
        }
        Ok(())
    }
}

/// About where the stack is now.
fn stack_now() -> usize {
    let here = 0_u8;
    std::ptr::from_ref(&here) as usize
}

/// Whether a loop goes on after its body has ended like this.
fn again(ran: Ran, label: Option<&Name>) -> Result<bool, Leave> {
    let mine = |to: &Option<Name>| to.is_none() || to.as_ref() == label;
    match ran {
        Ok(_) => Ok(true),
        Err(Leave::Break(to)) if mine(&to) => Ok(false),
        Err(Leave::Continue(to)) if mine(&to) => Ok(true),
        Err(leave) => Err(leave),
    }
}

/// `this`, or the one with the name `label`.
pub fn this(scope: &Rc<Scope>, label: Option<&str>) -> Val {
    let mut at = Some(scope);
    while let Some(here) = at {
        if let Some((name, this)) = &here.this {
            if label.is_none_or(|label| **name == *label) {
                return this.clone();
            }
        }
        at = here.around.as_ref();
    }
    Val::Null
}

fn minus(value: &Val) -> Val {
    match value {
        Val::Int(n) => Val::Int(-n),
        Val::Float(n) => Val::Float(-n),
        Val::Dp(n) => Val::Dp(-n),
        Val::Sp(n) => Val::Sp(-n),
        other => other.clone(),
    }
}

/// The name of an error, and what it says.
pub fn name_of(thrown: &Val) -> String {
    let message = thrown.part("message").filter(|text| !text.is_nothing());
    let kind = class::kind_of(thrown);
    message.map_or(kind.to_owned(), |text| format!("{kind}: {}", text.shown()))
}

/// An error of a library.
pub fn failure(kind: &str, message: Val) -> Val {
    Val::thing(
        kind,
        vec![("message", message), ("isError", Val::Bool(true))],
    )
}

pub fn set_part(thing: &super::value::Thing, name: &str, value: Val) {
    let mut fields = thing.fields.borrow_mut();
    match fields.iter_mut().find(|(known, _)| **known == *name) {
        Some((_, held)) => {
            if !held.same(&value) {
                super::value::changed();
            }
            *held = value;
        }
        None => {
            super::value::changed();
            fields.push((name.into(), value));
        }
    }
}

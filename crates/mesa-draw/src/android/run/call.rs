//! Calling functions.

use std::rc::Rc;

use super::{Leave, Ran, Rest, Run, DEPTH};
use crate::android::scope::Scope;
use crate::android::value::{Args, Closure, Val};
use crate::kotlin::ast::{Arg, Call, Function, Kind, Name, Names, Param};

/// What a function gives after it has ended like this.
pub fn returned(ran: Ran, name: &Name, is_lambda: bool) -> Ran {
    match ran {
        Err(Leave::Return(None, value)) if !is_lambda => Ok(value),
        // A lambda between the brackets does not know its name.
        Err(Leave::Return(Some(label), value)) if label == *name || name.is_empty() => Ok(value),
        Err(Leave::Pause(mut pause)) => {
            pause.rest.push(Rest::Call(name.clone(), is_lambda));
            Err(Leave::Pause(pause))
        }
        other => other,
    }
}

impl Run {
    pub(super) fn args(
        &mut self,
        given: &[Arg],
        trailing: bool,
        scope: &Rc<Scope>,
    ) -> Result<Args, Leave> {
        let mut args = Args {
            trailing,
            file: scope.file,
            ..Args::default()
        };
        for arg in given {
            let value = self.eval(&arg.value, scope)?;
            if arg.spread {
                let all = value.items().unwrap_or_default().into_iter();
                args.all.extend(all.map(|value| (None, value)));
            } else {
                args.all.push((arg.name.clone(), value));
            }
        }
        Ok(args)
    }

    pub(super) fn call_expr(&mut self, call: &Call, line: u32, scope: &Rc<Scope>) -> Ran {
        // What a variable is called and which type it wants is for the outermost call.
        let (hint, want) = (self.hint.take(), self.want.take());
        let on = match &call.on.kind {
            Kind::Member(on, name, safe) => {
                let is_super = matches!(on.kind, Kind::Super);
                let on = self.eval(on, scope)?;
                if *safe && on.is_nothing() {
                    return Ok(Val::Null);
                }
                Some((on, name, is_super))
            }
            _ => None,
        };
        let mut args = self.args(&call.args, call.trailing, scope)?;
        args.types.clone_from(&call.types);
        args.line = line;
        (self.hint, self.want) = (hint, want);
        match (on, &call.on.kind) {
            (Some((on, name, true)), _) => self.method_above(&on, name, args, scope),
            (Some((on, name, false)), _) => self.method(&on, name, args, scope),
            (None, Kind::Name(name)) => self.call_name(name, args, scope),
            (None, _) => {
                let function = self.eval(&call.on, scope)?;
                self.call(&function, args)
            }
        }
    }

    /// `name(…)`
    fn call_name(&mut self, name: &Name, args: Args, scope: &Rc<Scope>) -> Ran {
        if let Some(field) = scope.local(name) {
            let field = field.borrow().clone();
            let value = self.read(&field)?;
            match value {
                Val::Class(class) => return self.make(&class, args, Some(scope.clone())),
                Val::Object(_) => {
                    if let Some(value) = self.own_method(&value, "invoke", &args, scope)? {
                        return Ok(value);
                    }
                }
                Val::Closure(_) | Val::Reference(_) | Val::Thing(_) | Val::Unknown(_) => {
                    return self.call(&value, args);
                }
                // In `key(all) { … }` nobody means the word that is also called `key`.
                _ => {}
            }
        }
        let mut at = Some(scope);
        while let Some(here) = at {
            if let Some((_, this)) = &here.this {
                if let Some(value) = self.own_method(this, name, &args, scope)? {
                    return Ok(value);
                }
            }
            at = here.around.as_ref();
        }
        self.call_outer(name, args, scope)
    }

    /// A function that stands in no other and in no class, or a class.
    pub fn call_outer(&mut self, name: &str, args: Args, scope: &Rc<Scope>) -> Ran {
        let program = self.program.clone();
        let functions = program.functions(name, scope.file);
        let function = best(&functions, &args);
        let class = program.class(name, scope.file);
        // `Message(…)` can be a class and also the function that shows one.
        let is_class = match (function, class) {
            (Some(function), Some(class)) => {
                fit_of(&class.params, &args) > fit_of(&function.params, &args)
            }
            (None, Some(_)) => true,
            _ => false,
        };
        if let (Some(class), true) = (class, is_class) {
            return self.make(class, args, None);
        }
        if let Some(function) = function {
            return self.call_function(function, None, args, None);
        }
        if let Some(ty) = program.alias(name) {
            if *ty.name != *name {
                return self.call_outer(&ty.name, args, scope);
            }
        }
        if let Some(variable) = self.outer_variable(&program, name, scope.file) {
            let value = self.variable(variable)?;
            return self.call(&value, args);
        }
        // `import com.app.Numbers.twice`
        if let Some(path) = program.import(name, scope.file) {
            let mut words = path.rsplit('.').skip(1);
            let around = words.next().unwrap_or("");
            if let Some(class) = program.class(around, scope.file) {
                let on = self.class_value(class)?;
                return self.method(&on, name, args, scope);
            }
        }
        // `fun RowScope.Tab()` in a row of the app that did not say which row it is.
        let added = program.added(name, scope.file);
        let scoped =
            |one: &&Rc<Function>| one.on.as_ref().is_some_and(|ty| ty.name.ends_with("Scope"));
        if let Some(function) = added.iter().find(scoped) {
            let kind = function.on.as_ref().map_or("", |ty| &ty.name);
            let this = Val::thing(kind, Vec::new());
            return self.call_function(function, Some(this), args, None);
        }
        self.library_call(name, args, scope)
    }

    /// Call whatever can be called.
    pub fn call(&mut self, what: &Val, args: Args) -> Ran {
        self.call_on(what, None, args)
    }

    /// Call it with something as `this`.
    pub fn call_on(&mut self, what: &Val, this: Option<Val>, args: Args) -> Ran {
        self.count()?;
        match what {
            Val::Closure(closure) => self.call_closure(closure, this, args),
            Val::Reference(to) => {
                let (on, name) = (&to.0, &to.1);
                let scope = Scope::new(args.file, None);
                match on.clone().or(this) {
                    Some(on) => {
                        if let Some(value) = self.own_method(&on, name, &args, &scope)? {
                            return Ok(value);
                        }
                        // `::load` in a class can mean one outside of it.
                        if !matches!(on, Val::Object(_)) {
                            return self.method(&on, name, args, &scope);
                        }
                        self.call_outer(name, args, &scope)
                    }
                    None => {
                        if !self.program.functions(name, args.file).is_empty()
                            || self.program.class(name, args.file).is_some()
                        {
                            return self.call_outer(name, args, &scope);
                        }
                        // `String::trim`
                        let mut all = args.all.into_iter();
                        let on = all.next().map_or(Val::Null, |(_, value)| value);
                        let args = Args::of(all.map(|(_, value)| value).collect());
                        if args.len() == 0 {
                            if let Some(value) = self.own_member(&on, name, &scope)? {
                                return Ok(value);
                            }
                        }
                        self.method(&on, name, args, &scope)
                    }
                }
            }
            Val::Object(_) => self.method(what, "invoke", args, &Scope::new(0, None)),
            Val::Thing(thing) if &*thing.kind == "Touch" => {
                self.touched(what, &args).map(|()| Val::Unit)
            }
            Val::Thing(thing) if &*thing.kind == "EntryProviderScope" => {
                self.entry_of(what, args.first())
            }
            Val::Thing(thing) if &*thing.kind == "Shown" => {
                self.show_held(what);
                Ok(Val::Unit)
            }
            _ => Ok(Val::Unit),
        }
    }

    fn call_closure(&mut self, closure: &Rc<Closure>, this: Option<Val>, args: Args) -> Ran {
        let function = &closure.function;
        if !function.is_lambda {
            let this = this.or_else(|| closure.this.clone());
            return self.call_function(function, this, args, Some(closure.scope.clone()));
        }
        if self.depth > DEPTH {
            return Err(Leave::Stop);
        }
        let around = Some(closure.scope.clone());
        let scope = match this {
            Some(this) => Scope::with_this(function.file, &function.name, this, around),
            None => Scope::new(function.file, around),
        };
        self.depth += 1;
        let ran = self.run_lambda(function, args, &scope);
        self.depth -= 1;
        ran
    }

    fn run_lambda(&mut self, function: &Rc<Function>, args: Args, scope: &Rc<Scope>) -> Ran {
        let mut given = args.all.into_iter();
        for param in &function.params {
            match given.next() {
                Some((_, value)) => self.put_names(&param.names, &value, scope)?,
                // Without a value, `it` can be that of the lambda around it.
                None if param.name() == "it" => {}
                None => self.put_names(&param.names, &Val::Null, scope)?,
            }
        }
        let Some(body) = &function.body else {
            return Ok(Val::Unit);
        };
        let ran = self.steps(body, 0, scope);
        returned(ran, &function.name, function.gives_last)
    }

    /// A function of the app. `around`: what can be seen from the place where it stands.
    pub fn call_function(
        &mut self,
        function: &Rc<Function>,
        this: Option<Val>,
        args: Args,
        around: Option<Rc<Scope>>,
    ) -> Ran {
        if self.depth > DEPTH {
            self.miss(&format!("endless: {}", function.name));
            return Err(Leave::Stop);
        }
        if function.body.is_none() {
            return Ok(match &function.result {
                Some(ty) => self.example(ty, &function.name, function.file),
                None => Val::Unit,
            });
        }
        let scope = match this {
            Some(this) => {
                let around = around.or_else(|| match &this {
                    Val::Object(object) => object.scope.clone(),
                    _ => None,
                });
                // `this@Home` in a function of a class means the object.
                let name = match (&function.on, &this) {
                    (None, Val::Object(object)) => object.class.name.clone(),
                    _ => function.name.clone(),
                };
                Scope::with_this(function.file, &name, this, around)
            }
            None => Scope::new(function.file, around),
        };
        self.depth += 1;
        self.inside.push(function.name.clone());
        let ran = if function.is_composable {
            self.in_part(function, args, &scope)
        } else {
            self.run_function(function, args, &scope)
        };
        if let (Err(Leave::Stop), None) = (&ran, &self.stopped) {
            let last = self.inside.iter().rev().take(5);
            self.stopped = Some(last.map(|name| &**name).collect::<Vec<_>>().join(" < "));
        }
        self.inside.pop();
        self.depth -= 1;
        let value = ran?;
        Ok(match &function.result {
            // Nobody knows it, but the app says of which type it is.
            Some(ty) => self.fit(value, ty, function.file),
            None if function.gives_last => value,
            None => Val::Unit,
        })
    }

    pub fn run_function(&mut self, function: &Rc<Function>, args: Args, scope: &Rc<Scope>) -> Ran {
        self.take_params(&function.params, args, scope)?;
        let Some(body) = &function.body else {
            return Ok(Val::Unit);
        };
        let ran = self.steps(body, 0, scope);
        returned(ran, &function.name, false)
    }

    /// Give every parameter its value: by its name, by its place, or the one it has by itself.
    pub(super) fn take_params(
        &mut self,
        params: &[Param],
        args: Args,
        scope: &Rc<Scope>,
    ) -> Result<(), Leave> {
        let mut values: Vec<Option<Val>> = vec![None; params.len()];
        let mut next = 0;
        let count = args.all.len();
        for (at, (name, value)) in args.all.into_iter().enumerate() {
            let is_last = args.trailing && at + 1 == count;
            let place = match &name {
                Some(name) => params.iter().position(|param| param.name() == &**name),
                None if is_last => Some(params.len().saturating_sub(1)),
                None => {
                    while next < params.len() && values[next].is_some() && !params[next].many {
                        next += 1;
                    }
                    Some(next)
                }
            };
            let Some(place) = place.filter(|place| *place < params.len()) else {
                continue;
            };
            if params[place].many && name.is_none() && !is_last {
                match &values[place] {
                    Some(Val::List(all)) => all.borrow_mut().push(value),
                    _ => values[place] = Some(Val::list(vec![value])),
                }
            } else {
                values[place] = Some(value);
                if name.is_none() && !is_last {
                    next = place + 1;
                }
            }
        }
        for (param, value) in params.iter().zip(values) {
            let value = match (value, &param.default) {
                (Some(value), _) => self.fit(value, &param.ty, scope.file),
                (None, Some(default)) => {
                    self.want = Some(param.ty.clone());
                    let value = self.eval(default, scope)?;
                    self.want = None;
                    self.fit(value, &param.ty, scope.file)
                }
                (None, None) if param.many => Val::list(Vec::new()),
                (None, None) => Val::Null,
            };
            if let Names::One(name) = &param.names {
                scope.put(name, value);
            }
        }
        Ok(())
    }
}

/// The function that the arguments fit best.
pub fn best<'a>(functions: &'a [Rc<Function>], args: &Args) -> Option<&'a Rc<Function>> {
    if functions.len() < 2 {
        return functions.first();
    }
    let fits = |function: &&Rc<Function>| fit_of(&function.params, args);
    // Of those that fit equally well, the first is the nearest.
    let mut best = None;
    for function in functions {
        let score = fits(&function);
        if best.is_none_or(|(most, _)| score > most) {
            best = Some((score, function));
        }
    }
    best.map(|(_, function)| function)
}

/// How well arguments fit parameters.
pub fn fit_of(params: &[Param], args: &Args) -> i64 {
    let mut score = 0;
    let mut place = 0;
    for (at, (name, value)) in args.all.iter().enumerate() {
        let param = match name {
            Some(name) => params.iter().find(|param| param.name() == &**name),
            None if args.trailing && at + 1 == args.all.len() => params.last(),
            None => {
                place += 1;
                params
                    .get(place - 1)
                    .or(params.last().filter(|param| param.many))
            }
        };
        match param {
            Some(param) => score += if seems(value, &param.ty.name) { 3 } else { -4 },
            None => score -= 20,
        }
    }
    let needed = params
        .iter()
        .filter(|param| param.default.is_none() && !param.many);
    let missing = needed.count().saturating_sub(args.all.len());
    score - 10 * missing as i64
}

/// Whether a value can be of a type with this name, as far as one can see.
fn seems(value: &Val, ty: &str) -> bool {
    match value {
        Val::Text(_) => !matches!(
            ty,
            "Int" | "Long" | "Float" | "Double" | "Boolean" | "Dp" | "Color"
        ),
        Val::Int(_) => !matches!(
            ty,
            "String" | "Boolean" | "Dp" | "Color" | "Float" | "Double"
        ),
        Val::Float(_) => matches!(ty, "Float" | "Double" | "Number" | "Any" | "T" | ""),
        Val::Bool(_) => matches!(ty, "Boolean" | "Any" | "T" | ""),
        Val::Dp(_) => !matches!(
            ty,
            "String" | "Int" | "Float" | "Boolean" | "Color" | "TextUnit"
        ),
        Val::Color(_) => !matches!(ty, "String" | "Int" | "Float" | "Boolean" | "Dp" | "Brush"),
        Val::Closure(_) => {
            ty.starts_with("fn") || !matches!(ty, "String" | "Int" | "Boolean" | "Modifier")
        }
        Val::List(_) => !matches!(ty, "String" | "Int" | "Boolean" | "Float"),
        Val::Object(object) => {
            object.class.name.as_ref() == ty
                || !matches!(ty, "String" | "Int" | "Boolean" | "Float" | "List")
        }
        _ => true,
    }
}

//! Classes, their objects, and what belongs to a value.

use std::rc::Rc;

use super::call::{best, returned};
use super::{set_part, Leave, Ran, Run, DEPTH};
use crate::android::scope::Scope;
use crate::android::value::{Args, Object, Val};
use crate::android::views;
use crate::kotlin::ast::{Class, Function, Member, Name, Sort, Variable};

impl Run {
    // ---- making ----

    /// `Name(…)`, or `object : Name { … }`. `around` is what can be seen from there.
    pub fn make(&mut self, class: &Rc<Class>, args: Args, around: Option<Rc<Scope>>) -> Ran {
        if class.sort == Sort::Interface {
            // `Listener { … }` is the function itself.
            return Ok(args.last());
        }
        if class.sort == Sort::Object && !class.name.is_empty() {
            return self.single(class);
        }
        let object = Rc::new(Object {
            class: class.clone(),
            fields: Vec::new().into(),
            scope: around.clone(),
            entry: None,
        });
        self.build(&object, class, args, around)?;
        Ok(Val::Object(object))
    }

    /// The one of an `object` or a companion.
    pub fn single(&mut self, class: &Rc<Class>) -> Ran {
        if let Some(known) = self.singles.get(&Rc::as_ptr(class)) {
            return Ok(known.clone());
        }
        let object = Rc::new(Object {
            class: class.clone(),
            fields: Vec::new().into(),
            scope: None,
            entry: None,
        });
        let value = Val::Object(object.clone());
        // Its own parts can ask for it already.
        self.singles.insert(Rc::as_ptr(class), value.clone());
        self.build(&object, class, Args::default(), None)?;
        Ok(value)
    }

    /// The values of an enum.
    pub fn entries(&mut self, class: &Rc<Class>) -> Result<Rc<Vec<Val>>, Leave> {
        if let Some(known) = self.entries.get(&Rc::as_ptr(class)) {
            return Ok(known.clone());
        }
        let mut objects = Vec::with_capacity(class.entries.len());
        for (place, entry) in class.entries.iter().enumerate() {
            // A value with functions of its own is a small class on top of the enum.
            let own = entry.body.as_ref().map(|body| {
                let mut own = Class::clone(body);
                own.above = vec![crate::kotlin::ast::Above {
                    ty: crate::kotlin::ast::Type {
                        name: class.name.clone(),
                        ..Default::default()
                    },
                    args: Vec::new(),
                    by: None,
                }];
                Rc::new(own)
            });
            objects.push(Rc::new(Object {
                class: own.unwrap_or_else(|| class.clone()),
                fields: Vec::new().into(),
                scope: None,
                entry: Some((entry.name.clone(), place)),
            }));
        }
        let all: Rc<Vec<Val>> = Rc::new(objects.iter().cloned().map(Val::Object).collect());
        self.entries.insert(Rc::as_ptr(class), all.clone());
        let scope = Scope::new(class.file, None);
        for (entry, object) in class.entries.iter().zip(&objects) {
            let args = self.args(&entry.args, false, &scope)?;
            self.build(object, class, args, None)?;
            if entry.body.is_some() {
                let own = object.class.clone();
                self.build_members(object, &own, &scope)?;
            }
        }
        Ok(all)
    }

    /// Give an object the parts that `class` says it has.
    fn build(
        &mut self,
        object: &Rc<Object>,
        class: &Rc<Class>,
        args: Args,
        around: Option<Rc<Scope>>,
    ) -> Result<(), Leave> {
        if self.depth > DEPTH {
            return Err(Leave::Stop);
        }
        self.depth += 1;
        let done = self.build_parts(object, class, args, around);
        self.depth -= 1;
        done
    }

    fn build_parts(
        &mut self,
        object: &Rc<Object>,
        class: &Rc<Class>,
        args: Args,
        around: Option<Rc<Scope>>,
    ) -> Result<(), Leave> {
        let this = Val::Object(object.clone());
        let outer = Scope::with_this(class.file, &class.name, this, around.clone());
        let scope = Scope::inside(&outer);
        // `constructor(…) : this(…)`
        let maker = class.makers.iter().find(|maker| {
            let first = super::call::fit_of(&class.params, &args);
            class.params.is_empty() && !maker.params.is_empty() && args.len() > 0
                || super::call::fit_of(&maker.params, &args) > first
        });
        if let Some(maker) = maker {
            let inner = Scope::inside(&outer);
            self.take_params(&maker.params, args, &inner)?;
            let given = self.args(&maker.given, false, &inner)?;
            self.take_params(&class.params, given, &scope)?;
        } else {
            self.take_params(&class.params, args, &scope)?;
        }
        let program = self.program.clone();
        for above in &class.above {
            if let Some(by) = &above.by {
                let other = self.eval(by, &scope)?;
                object.add(&"by".into(), other, false);
                continue;
            }
            match program.class(&above.ty.name, class.file) {
                Some(known) if known.sort != Sort::Interface => {
                    let args = self.args(&above.args, false, &scope)?;
                    self.build(object, known, args, around.clone())?;
                }
                Some(_) => {}
                None => {
                    if let Some(first) = above
                        .args
                        .first()
                        .filter(|_| above.ty.name.ends_with("Holder"))
                    {
                        let row = self.eval(&first.value, &scope)?;
                        object.add(&"itemView".into(), row, false);
                    } else if let Some((name, part)) =
                        self.outside_part(&above.ty.name, &Args::default())
                    {
                        object.add(&name.into(), part, false);
                    }
                    if let (Some(first), true) = (above.args.first(), is_error(&above.ty.name)) {
                        let message = self.eval(&first.value, &scope)?;
                        object.add(&"message".into(), message, false);
                    }
                }
            }
        }
        for param in class.params.iter().filter(|param| param.is_property) {
            let name: Name = param.name().into();
            if let Some(field) = scope.own(&name) {
                let value = field.borrow().value.clone();
                put_field(object, &name, value, false);
            }
        }
        self.build_members(object, class, &scope)?;
        if let Some(maker) = maker {
            let inner = Scope::inside(&scope);
            self.steps(&maker.body, 0, &inner).or_else(ended)?;
        }
        Ok(())
    }

    fn build_members(
        &mut self,
        object: &Rc<Object>,
        class: &Rc<Class>,
        scope: &Rc<Scope>,
    ) -> Result<(), Leave> {
        for member in &class.members {
            match member {
                Member::Init(steps) => {
                    self.steps(steps, 0, &Scope::inside(scope)).or_else(ended)?;
                }
                Member::Variable(variable) => self.build_variable(object, variable, scope)?,
            }
        }
        Ok(())
    }

    fn build_variable(
        &mut self,
        object: &Rc<Object>,
        variable: &Rc<Variable>,
        scope: &Rc<Scope>,
    ) -> Result<(), Leave> {
        let from = variable.by.as_ref().or(variable.value.as_ref());
        if variable.on.is_some() || (from.is_none() && variable.getter.is_some()) {
            return Ok(());
        }
        self.want.clone_from(&variable.ty);
        self.hint = Some(variable.name.clone());
        let value = match from {
            Some(from) => self.eval(from, scope)?,
            None => match &variable.ty {
                Some(ty) => self.default_of(ty, variable.file),
                None => Val::unknown(&variable.name),
            },
        };
        (self.want, self.hint) = (None, None);
        let is_by = variable.by.is_some();
        let value = match &variable.ty {
            Some(ty) if !is_by => self.fit(value, ty, variable.file),
            _ => value,
        };
        self.fill(&value, variable.ty.as_ref(), &variable.name, variable.file);
        put_field(object, &variable.name, value, is_by);
        Ok(())
    }

    // ---- classes above a class ----

    /// The class itself and all of the app that it builds on.
    pub fn line_of(&self, class: &Rc<Class>) -> Vec<Rc<Class>> {
        let mut all = vec![class.clone()];
        let mut at = 0;
        while at < all.len() && all.len() < 40 {
            let class = all[at].clone();
            for above in &class.above {
                if let Some(found) = self.program.class(&above.ty.name, class.file) {
                    if !all.iter().any(|known| Rc::ptr_eq(known, found)) {
                        all.push(found.clone());
                    }
                }
            }
            at += 1;
        }
        all
    }

    pub(super) fn has_function(&self, class: &Rc<Class>, name: &str) -> bool {
        let line = self.line_of(class);
        line.iter().any(|class| {
            class.functions.iter().any(|one| *one.name == *name)
                || class.params.iter().any(|one| one.name() == name)
                || class
                    .members
                    .iter()
                    .any(|one| matches!(one, Member::Variable(variable) if *variable.name == *name))
        })
    }

    /// The function `name` of a class. One with a body comes before one without.
    fn find_function(&self, line: &[Rc<Class>], name: &str, args: &Args) -> Option<Rc<Function>> {
        let mut bare = None;
        for class in line {
            let named = class.functions.iter();
            let all: Vec<Rc<Function>> = named
                .filter(|one| *one.name == *name && one.on.is_none())
                .cloned()
                .collect();
            if let Some(found) = best(&all, args) {
                if found.body.is_some() {
                    return Some(found.clone());
                }
                bare = bare.or(Some(found.clone()));
            }
        }
        bare
    }

    /// A function with a body that the class of an object has under this name.
    pub fn function_of(&self, object: &Object, name: &str, count: usize) -> Option<Rc<Function>> {
        let args = Args::of(vec![Val::Null; count]);
        let found = self.find_function(&self.line_of(&object.class), name, &args)?;
        (found.body.is_some() && found.params.len() == count).then_some(found)
    }

    // ---- what belongs to a value ----

    /// `on.name`, if the app or a library says what that is.
    pub(crate) fn own_member(
        &mut self,
        on: &Val,
        name: &str,
        scope: &Rc<Scope>,
    ) -> Result<Option<Val>, Leave> {
        match on {
            Val::Object(object) => {
                if let Some(field) = object.field(name) {
                    return self.read(&field).map(Some);
                }
                if let Some((entry, place)) = &object.entry {
                    match name {
                        "name" => return Ok(Some(Val::Text(entry.clone()))),
                        "ordinal" => return Ok(Some(Val::Int(*place as i64))),
                        _ => {}
                    }
                }
                let line = self.line_of(&object.class);
                for class in &line {
                    for member in &class.members {
                        let Member::Variable(variable) = member else {
                            continue;
                        };
                        if *variable.name != *name || variable.on.is_some() {
                            continue;
                        }
                        if let Some(getter) = &variable.getter {
                            let args = Args::default();
                            return self
                                .call_function(getter, Some(on.clone()), args, None)
                                .map(Some);
                        }
                    }
                }
                if let Some(other) = object.field("by") {
                    if let Some(value) = self.own_member(&other.value, name, scope)? {
                        return Ok(Some(value));
                    }
                }
                for class in &line {
                    if let Some(value) = self.shared_member(class, name)? {
                        return Ok(Some(value));
                    }
                }
            }
            Val::Class(class) => {
                if let Some(value) = self.shared_member(class, name)? {
                    return Ok(Some(value));
                }
                match name {
                    "simpleName" | "name" | "qualifiedName" => {
                        return Ok(Some(Val::Text(class.name.clone())));
                    }
                    _ => {}
                }
            }
            _ => {}
        }
        let program = self.program.clone();
        for variable in program.added_variables(name, scope.file) {
            let fits = variable
                .on
                .as_ref()
                .is_some_and(|ty| self.could_be(on, ty, variable.file));
            if let (true, Some(getter)) = (fits, &variable.getter) {
                let args = Args::default();
                return self
                    .call_function(getter, Some(on.clone()), args, None)
                    .map(Some);
            }
            if let (true, Some(by)) = (fits, &variable.by) {
                // `val Context.store by …`
                let value = self.eval(by, &Scope::new(variable.file, None))?;
                return self.value_of(&value).map(Some);
            }
        }
        self.library_member(on, name, scope)
    }

    /// What a class has once for all of its objects: its companion, the classes in it, and
    /// everything of that kind around it.
    fn shared_member(&mut self, class: &Rc<Class>, name: &str) -> Result<Option<Val>, Leave> {
        let program = self.program.clone();
        let mut at = Some(class);
        while let Some(class) = at {
            if class.entries.iter().any(|entry| *entry.name == *name) {
                let all = self.entries(class)?;
                let place = class.entries.iter().position(|entry| *entry.name == *name);
                return Ok(place.and_then(|place| all.get(place).cloned()));
            }
            if class.sort == Sort::Enum && matches!(name, "entries" | "values") {
                return Ok(Some(Val::list(self.entries(class)?.to_vec())));
            }
            if let Some(companion) = &class.companion {
                let has = companion.members.iter().any(
                    |one| matches!(one, Member::Variable(variable) if *variable.name == *name),
                );
                if has {
                    let object = self.single(companion)?;
                    return self.own_member(&object, name, &Scope::new(class.file, None));
                }
                if let Some(found) = companion.classes.iter().find(|one| *one.name == *name) {
                    return self.class_value(found).map(Some);
                }
            }
            if let Some(found) = class.classes.iter().find(|one| *one.name == *name) {
                return self.class_value(found).map(Some);
            }
            at = program.around(class);
            // A constant of an object around this one.
            if let Some(around) = at.filter(|around| around.sort == Sort::Object) {
                let object = self.single(around)?;
                if let Val::Object(object) = &object {
                    if let Some(field) = object.field(name) {
                        return self.read(&field).map(Some);
                    }
                }
            }
        }
        Ok(None)
    }

    pub fn member(&mut self, on: &Val, name: &str, scope: &Rc<Scope>) -> Ran {
        if let Some(value) = self.own_member(on, name, scope)? {
            return Ok(value);
        }
        Ok(match on {
            Val::Lib(path) => self.lib_member(path, name),
            // Something of a library that is asked whether it is so: mostly it is not.
            Val::Thing(_) if is_question(name) => Val::Bool(false),
            Val::Null => Val::Null,
            Val::Unknown(what) => Val::unknown(&format!("{what}.{name}")),
            _ => {
                let what = format!("{}.{name}", kind_of(on));
                self.miss(&what)
            }
        })
    }

    /// `on.name(…)`, if the app or a library says what that does.
    pub(super) fn own_method(
        &mut self,
        on: &Val,
        name: &str,
        args: &Args,
        scope: &Rc<Scope>,
    ) -> Result<Option<Val>, Leave> {
        match on {
            Val::Object(object) => {
                let line = self.line_of(&object.class);
                if let Some(function) = self.find_function(&line, name, args) {
                    if function.body.is_none() {
                        if let Some(other) = object.field("by") {
                            return self
                                .method(&other.value, name, args.clone(), scope)
                                .map(Some);
                        }
                    }
                    return self
                        .call_function(&function, Some(on.clone()), args.clone(), None)
                        .map(Some);
                }
                if let Some(field) = object.field(name) {
                    let value = self.read(&field)?;
                    if value.is_function() {
                        return self.call(&value, args.clone()).map(Some);
                    }
                    if let Val::Object(_) = value {
                        return self.method(&value, "invoke", args.clone(), scope).map(Some);
                    }
                }
                for class in &line {
                    if let Some(value) = self.shared_method(class, name, args)? {
                        return Ok(Some(value));
                    }
                }
                if name == "copy" && object.class.sort == Sort::Data {
                    return Ok(Some(self.copy(object, args)));
                }
            }
            Val::Class(class) => {
                if let Some(value) = self.shared_method(class, name, args)? {
                    return Ok(Some(value));
                }
            }
            _ => {}
        }
        let program = self.program.clone();
        let mut added = program.added(name, scope.file);
        added.retain(|one| {
            one.on
                .as_ref()
                .is_some_and(|ty| self.could_be(on, ty, one.file))
        });
        // `fun NavDestination.hasRoute(page: Page) = hasRoute(page.route)`: the inner one is
        // the library's.
        let is_within = self.inside.last().is_some_and(|last| **last == *name);
        if is_within && !added.is_empty() && !matches!(on, Val::Object(_)) {
            if let Some(value) = self.library_method(on, name, args, scope)? {
                return Ok(Some(value));
            }
        }
        if let Some(function) = best(&added, args) {
            // One that stands in a class can also see its object.
            let around = self.around_added(function, scope);
            return self
                .call_function(function, Some(on.clone()), args.clone(), around)
                .map(Some);
        }
        self.library_method(on, name, args, scope)
    }

    /// The scope with the object of the class that a function like `fun Modifier.a()` stands in.
    fn around_added(&self, function: &Rc<Function>, scope: &Rc<Scope>) -> Option<Rc<Scope>> {
        let mut at = Some(scope);
        while let Some(here) = at {
            if let Some((name, this @ Val::Object(object))) = &here.this {
                let has =
                    |class: &Rc<Class>| class.functions.iter().any(|one| Rc::ptr_eq(one, function));
                if self.line_of(&object.class).iter().any(has) {
                    let around = object.scope.clone();
                    return Some(Scope::with_this(function.file, name, this.clone(), around));
                }
            }
            at = here.around.as_ref();
        }
        None
    }

    /// A function of a companion, or a class in a class.
    fn shared_method(
        &mut self,
        class: &Rc<Class>,
        name: &str,
        args: &Args,
    ) -> Result<Option<Val>, Leave> {
        let program = self.program.clone();
        let mut at = Some(class);
        while let Some(class) = at {
            if let Some(companion) = &class.companion {
                let line = self.line_of(companion);
                if self.find_function(&line, name, args).is_some() {
                    let object = self.single(companion)?;
                    let scope = Scope::new(class.file, None);
                    return self.own_method(&object, name, args, &scope);
                }
            }
            if class.sort == Sort::Enum && matches!(name, "values" | "valueOf") {
                let all = self.entries(class)?;
                if name == "values" {
                    return Ok(Some(Val::list(all.to_vec())));
                }
                let wanted = args.first().shown();
                let found = all.iter().find(|one| one.shown() == wanted).cloned();
                let nothing = || super::failure("IllegalArgumentException", Val::Null);
                return found.ok_or_else(|| Leave::Throw(nothing())).map(Some);
            }
            if let Some(found) = class.classes.iter().find(|one| *one.name == *name) {
                return self.make(found, args.clone(), None).map(Some);
            }
            at = program.around(class);
            if let Some(around) = at.filter(|around| around.sort == Sort::Object) {
                if around.functions.iter().any(|one| *one.name == *name) {
                    let object = self.single(around)?;
                    let scope = Scope::new(class.file, None);
                    return self.own_method(&object, name, args, &scope);
                }
            }
        }
        Ok(None)
    }

    pub fn method(&mut self, on: &Val, name: &str, args: Args, scope: &Rc<Scope>) -> Ran {
        if let Some(value) = self.own_method(on, name, &args, scope)? {
            return Ok(value);
        }
        // `builder.block()`, where `block` is a variable with a function.
        if let Some(field) = scope.local(name) {
            let field = field.borrow().clone();
            let value = self.read(&field)?;
            if value.is_function() {
                return self.call_on(&value, Some(on.clone()), args);
            }
        }
        match on {
            // Something that nobody knows was said about the look. The rest still holds.
            Val::Modifier(_) => {
                self.miss(&format!("Modifier.{name}()"));
                return Ok(on.clone());
            }
            // A state or a field that holds a function.
            _ if name == "invoke" && !matches!(on, Val::Object(_)) => return self.call(on, args),
            Val::Lib(path) => return self.lib_method(path, name, args, scope),
            // `prefs.getString("name", "nobody")`: what it gives if it knows nothing.
            Val::Unknown(_) | Val::Object(_) | Val::Thing(_)
                if args.len() == 2 && (name.starts_with("get") || name == "opt") =>
            {
                let other = args.at(1);
                if !other.is_function() {
                    return Ok(other);
                }
            }
            Val::Null => return Ok(Val::Null),
            _ => {}
        }
        if let Val::Thing(thing) = on {
            // `Request.Builder(context).data(url).build()`
            if thing.kind.ends_with("Builder") {
                if args.len() > 0 {
                    set_part(thing, name, args.first());
                }
                return Ok(on.clone());
            }
        }
        let what = format!("{}.{name}()", kind_of(on));
        Ok(self.miss(&what))
    }

    /// `super.name(…)`
    pub(super) fn method_above(
        &mut self,
        on: &Val,
        name: &str,
        args: Args,
        scope: &Rc<Scope>,
    ) -> Ran {
        if let (Val::Object(object), Some((label, _))) = (on, class_scope(scope)) {
            let line = self.line_of(&object.class);
            let here = line.iter().position(|class| class.name == label);
            let above = &line[here.map_or(1, |here| here + 1).min(line.len())..];
            if let Some(function) = self.find_function(above, name, &args) {
                return self.call_function(&function, Some(on.clone()), args, None);
            }
        }
        Ok(Val::Unit)
    }

    /// `false`: it has no such thing.
    pub fn set_member(&mut self, on: &Val, name: &str, value: Val) -> Result<bool, Leave> {
        match on {
            Val::Object(object) => {
                for class in self.line_of(&object.class) {
                    for member in &class.members {
                        let Member::Variable(variable) = member else {
                            continue;
                        };
                        let Some(setter) = &variable.setter else {
                            continue;
                        };
                        if *variable.name == *name {
                            self.run_setter(object, variable, setter, value)?;
                            return Ok(true);
                        }
                    }
                }
                if let Some(field) = object.field(name) {
                    if field.by {
                        self.set_value(&field.value, value);
                    } else {
                        object.set(name, value);
                    }
                    return Ok(true);
                }
                // A variable of the companion, or of an object around it.
                let mut at = Some(object.class.clone());
                while let Some(class) = at {
                    if let Some(companion) = &class.companion {
                        if !Rc::ptr_eq(companion, &object.class) {
                            let shared = self.single(companion)?;
                            if self.set_member(&shared, name, value.clone())? {
                                return Ok(true);
                            }
                        }
                    }
                    at = self.program.around(&class).cloned();
                }
                // A class that builds on a view.
                Ok(object.field("a view").is_some()
                    && views::Views::takes(on, name)
                    && self.outside_set(on, name, &value)?)
            }
            Val::Class(class) => {
                if let Some(companion) = &class.companion {
                    let shared = self.single(companion)?;
                    return self.set_member(&shared, name, value);
                }
                Ok(false)
            }
            Val::State(state) if name == "value" || name.ends_with("Value") => {
                state.set(value);
                Ok(true)
            }
            Val::Thing(thing) => {
                if !self.outside_set(on, name, &value)? {
                    set_part(thing, name, value);
                }
                Ok(true)
            }
            _ => Ok(false),
        }
    }

    /// `set(value) { field = value }`
    fn run_setter(
        &mut self,
        object: &Rc<Object>,
        variable: &Variable,
        setter: &Rc<Function>,
        value: Val,
    ) -> Result<(), Leave> {
        let this = Val::Object(object.clone());
        let around = object.scope.clone();
        let outer = Scope::with_this(setter.file, &object.class.name, this, around);
        let scope = Scope::inside(&outer);
        let held = object.field(&variable.name);
        let before = held.map_or(Val::Null, |field| field.value);
        scope.put(&"field".into(), before);
        self.run_function(setter, Args::of(vec![value]), &scope)?;
        if let Some(field) = scope.own("field") {
            object.set(&variable.name, field.borrow().value.clone());
        }
        Ok(())
    }

    fn copy(&mut self, object: &Rc<Object>, args: &Args) -> Val {
        let copy = Object {
            class: object.class.clone(),
            fields: object.fields.borrow().clone().into(),
            scope: object.scope.clone(),
            entry: None,
        };
        let mut place = 0;
        for (name, value) in &args.all {
            let name: Name = match name {
                Some(name) => name.clone(),
                None => {
                    place += 1;
                    let param = object.class.params.get(place - 1);
                    param.map_or("", |param| param.name()).into()
                }
            };
            copy.set(&name, value.clone());
        }
        let copy = Rc::new(copy);
        // What was worked out from the parts is worked out again.
        let scope = Scope::with_this(
            object.class.file,
            &object.class.name,
            Val::Object(copy.clone()),
            object.scope.clone(),
        );
        for member in &object.class.members {
            if let Member::Variable(variable) = member {
                if variable.value.is_some() && variable.getter.is_none() {
                    let _ = self.build_variable(&copy, variable, &scope);
                }
            }
        }
        Val::Object(copy)
    }

    /// The part of a value at a place, for `val (a, b) = value`.
    pub(super) fn component(&mut self, value: &Val, at: usize, scope: &Rc<Scope>) -> Ran {
        Ok(match value {
            Val::Object(object) => {
                let name = format!("component{}", at + 1);
                if self.function_of(object, &name, 0).is_some() {
                    return self.method(value, &name, Args::default(), scope);
                }
                let parts = object.parts();
                parts.get(at).map_or(Val::Null, |(_, part)| part.clone())
            }
            Val::Thing(thing) => {
                let fields = thing.fields.borrow();
                fields.get(at).map_or(Val::Null, |(_, part)| part.clone())
            }
            Val::List(all) => all.borrow().get(at).cloned().unwrap_or(Val::Null),
            // `val (value, setValue) = remember { mutableStateOf(1) }`
            Val::State(_) if at == 0 => return self.value_of(value),
            Val::State(_) => Val::Reference(Rc::new((Some(value.clone()), "setValue".into()))),
            Val::Unknown(what) => Val::unknown(&format!("{what}.{at}")),
            _ => Val::Null,
        })
    }

    /// Like `toString()`.
    pub fn written(&mut self, value: &Val) -> String {
        if let Val::Object(object) = value {
            if self.function_of(object, "toString", 0).is_some() {
                let scope = Scope::new(object.class.file, None);
                let text = self.method(value, "toString", Args::default(), &scope);
                if let Ok(Val::Text(text)) = text {
                    return text.to_string();
                }
            }
        }
        value.shown()
    }

    /// Everything that a `for` goes through.
    pub(super) fn through(&mut self, value: &Val, scope: &Rc<Scope>) -> Result<Vec<Val>, Leave> {
        if let Some(items) = value.items() {
            return Ok(items);
        }
        if let Val::Object(object) = value {
            if self.function_of(object, "iterator", 0).is_some() {
                let items = self.method(value, "iterator", Args::default(), scope)?;
                return Ok(items.items().unwrap_or_default());
            }
        }
        Ok(Vec::new())
    }
}

/// `return` in `init` ends only that.
fn ended(leave: Leave) -> Ran {
    returned(Err(leave), &"".into(), false)
}

fn put_field(object: &Object, name: &Name, value: Val, by: bool) {
    let mut fields = object.fields.borrow_mut();
    let field = crate::android::value::Field { value, by };
    match fields.iter_mut().find(|(known, _)| known == name) {
        Some((_, held)) => {
            if !held.value.same(&field.value) {
                crate::android::value::changed();
            }
            *held = field;
        }
        None => fields.push((name.clone(), field)),
    }
}

/// The nearest object of a class around some code, and the name of that class.
fn class_scope(scope: &Rc<Scope>) -> Option<(Name, Val)> {
    let mut at = Some(scope);
    while let Some(here) = at {
        if let Some((name, this @ Val::Object(_))) = &here.this {
            return Some((name.clone(), this.clone()));
        }
        at = here.around.as_ref();
    }
    None
}

pub fn is_error(name: &str) -> bool {
    name.ends_with("Exception") || name.ends_with("Error") || name == "Throwable"
}

/// `isRunning`, `hasNext`, `canScroll`
fn is_question(name: &str) -> bool {
    let rest = ["is", "has", "can"]
        .iter()
        .find_map(|word| name.strip_prefix(word));
    rest.is_some_and(|rest| rest.starts_with(char::is_uppercase))
}

/// The name of the type of a value.
pub fn kind_of(value: &Val) -> &str {
    match value {
        Val::Null => "null",
        Val::Unit => "Unit",
        Val::Bool(_) => "Boolean",
        Val::Int(_) => "Int",
        Val::Float(_) => "Float",
        Val::Char(_) => "Char",
        Val::Text(_) => "String",
        Val::List(_) => "List",
        Val::Set(_) => "Set",
        Val::Map(_) => "Map",
        Val::Dp(_) => "Dp",
        Val::Sp(_) => "TextUnit",
        Val::Color(_) => "Color",
        Val::Modifier(_) => "Modifier",
        Val::Object(object) => &object.class.name,
        Val::Class(class) => &class.name,
        Val::Closure(_) | Val::Reference(_) => "fn",
        Val::Thing(thing) => &thing.kind,
        Val::State(_) => "State",
        Val::Lib(name) | Val::Unknown(name) => name,
    }
}

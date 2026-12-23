//! Parts of the interface, their states, and the elements they are made of.

use std::rc::Rc;

use super::node::{Node, Shown};
use super::value::{Kind, Value};
use super::{Leave, Run, Scope};
use crate::ast::{Element, Function, Name, Path, Pattern, Type, View};

/// Attributes that are only there or not there.
const SWITCHES: [&str; 12] = [
    "disabled",
    "checked",
    "readonly",
    "required",
    "selected",
    "hidden",
    "open",
    "multiple",
    "autofocus",
    "inert",
    "muted",
    "loop",
];

impl Run {
    /// A part of the app with what is given to it.
    pub(super) fn show_part(
        &mut self,
        part: &Rc<Function>,
        given: Vec<(Name, Value)>,
        key: Option<String>,
    ) -> Result<Value, Leave> {
        let around = self.frame.part.clone();
        let name = format!("{around}/{}", part.name);
        let way = match key {
            Some(key) => format!("{name}#{key}"),
            None => {
                let count = self.shown.entry(name.clone()).or_default();
                *count += 1;
                format!("{name}.{count}")
            }
        };
        let before = self.asked;
        self.asked = 0;
        self.frame.part = way.into();
        let mut args = Vec::new();
        for (pattern, ty) in &part.params {
            let name = match pattern {
                Pattern::Bind(name, _) => name.clone(),
                _ => "".into(),
            };
            let value = given.iter().find(|(known, _)| *known == name);
            args.push(match value {
                Some((_, value)) if &*ty.name == "Option" && !value.is_option() => {
                    Value::some(value.clone())
                }
                Some((_, value)) => value.clone(),
                None => self.default_of(ty, part.place.file),
            });
        }
        let shown = self.call_function(part, None, args);
        self.frame.part = around;
        self.asked = before;
        shown
    }

    pub(super) fn views(&mut self, views: &[View], scope: &Rc<Scope>) -> Result<Vec<Node>, Leave> {
        let mut nodes = Vec::new();
        for view in views {
            self.count()?;
            match view {
                View::Text(text) => {
                    let text = self.eval(text, scope)?;
                    nodes.push(Node::Text(text.shown()));
                }
                View::Value(value) => {
                    let value = self.eval(value, scope)?;
                    push_value(&mut nodes, &value);
                }
                View::If(head, then, other) => {
                    let inner = Scope::inside(scope);
                    let chosen = if self.eval(head, &inner)?.is_true() {
                        then
                    } else {
                        other
                    };
                    nodes.extend(self.views(chosen, &inner)?);
                }
                View::For(pattern, from, body) => {
                    let from = self.eval(from, scope)?;
                    for item in from.items().unwrap_or_default() {
                        let inner = Scope::inside(scope);
                        self.bind(pattern, &item, &inner)?;
                        nodes.extend(self.views(body, &inner)?);
                    }
                }
                View::Element(element) => self.element(element, scope, &mut nodes)?,
            }
        }
        Ok(nodes)
    }

    fn element(
        &mut self,
        element: &Element,
        scope: &Rc<Scope>,
        nodes: &mut Vec<Node>,
    ) -> Result<(), Leave> {
        if !element.is_part {
            let shown = self.plain_element(element, scope)?;
            nodes.push(Node::Element(Box::new(shown)));
            return Ok(());
        }
        let name = element.name.last();
        let mut given = Vec::new();
        let mut key = None;
        let part = self.program.function(name, self.frame.file).cloned();
        let types = part.as_ref().map(|part| part.params.as_slice());
        for (name, value) in &element.attributes {
            let ty = types.unwrap_or_default().iter().find_map(|(pattern, ty)| {
                matches!(pattern, Pattern::Bind(known, _) if known == name).then_some(ty)
            });
            let value = self.eval_as(value, ty, scope)?;
            if &**name == "key" {
                key = Some(value.shown());
            } else {
                given.push((name.clone(), value));
            }
        }
        if !element.children.is_empty() {
            let children = self.views(&element.children, scope)?;
            given.push(("children".into(), Value::Views(Rc::new(children))));
        }
        let Some(part) = part else {
            // A part of a library, such as `Fragment`.
            if let Some((_, Value::Views(children))) = given.last() {
                nodes.extend(children.iter().cloned());
            }
            return Ok(());
        };
        let shown = self.show_part(&part, given, key)?;
        push_value(nodes, &shown);
        Ok(())
    }

    fn plain_element(&mut self, element: &Element, scope: &Rc<Scope>) -> Result<Shown, Leave> {
        let mut shown = Shown {
            tag: element.name.last().into(),
            attributes: Vec::new(),
            on: Vec::new(),
            children: Vec::new(),
            place: element.place,
        };
        let mut markup = None;
        for (name, value) in &element.attributes {
            let value = self.eval(value, scope)?;
            if let Some(event) = name.strip_prefix("on") {
                if matches!(value, Value::Closure(_)) {
                    shown.on.push((event.to_owned(), self.actions.len()));
                    self.actions.push(value);
                    continue;
                }
            }
            if &**name == "dangerous_inner_html" {
                markup = Some(value.shown());
                continue;
            }
            let Some(text) = attribute_text(name, &value) else {
                continue;
            };
            let name = attribute_name(name);
            match shown
                .attributes
                .iter_mut()
                .find(|(known, _)| *known == name)
            {
                // `class` may be there several times.
                Some((_, all)) if name == "class" => {
                    all.push(' ');
                    all.push_str(&text);
                }
                _ => shown.attributes.push((name, text)),
            }
        }
        shown.children = self.views(&element.children, scope)?;
        shown.children.extend(markup.map(Node::Markup));
        Ok(shown)
    }

    // ---- states ----

    /// What a part remembers from one drawing to the next.
    fn state(
        &mut self,
        first: impl FnOnce(&mut Self) -> Result<Value, Leave>,
    ) -> Result<Value, Leave> {
        let at = self.asked;
        self.asked += 1;
        let part = self.frame.part.clone();
        if let Some(value) = self.states.get(&part).and_then(|all| all.get(at)) {
            return Ok(value.clone());
        }
        let value = first(self)?;
        let all = self.states.entry(part).or_default();
        while all.len() < at {
            all.push(Value::Unit);
        }
        all.push(value.clone());
        Ok(value)
    }

    /// The functions with which Dioxus keeps states. `None`: it is none of them.
    pub(super) fn hook(
        &mut self,
        name: &str,
        path: &Path,
        args: &[Value],
    ) -> Result<Option<Value>, Leave> {
        let first = args.first().cloned().unwrap_or(Value::Unit);
        Ok(Some(match name {
            "use_signal" | "use_signal_sync" => self.state(|run| {
                let value = run.call(&first, Vec::new())?;
                run.fill(&value, 0);
                Ok(Value::signal(value))
            })?,
            "use_hook" => self.state(|run| run.call(&first, Vec::new()))?,
            "use_memo" => {
                self.state(|_| Ok(Value::Unit))?;
                Value::signal(self.call(&first, Vec::new())?)
            }
            "use_callback" => first,
            "use_effect" | "use_drop" | "use_future" | "use_before_render" => Value::Unit,
            "spawn" | "spawn_local" | "spawn_forever" => {
                if let Value::Closure(work) = &first {
                    self.put_off(work);
                }
                Value::Unit
            }
            "use_context_provider" | "provide_context" => {
                let value = match &first {
                    Value::Closure(_) => self.state(|run| run.call(&first, Vec::new()))?,
                    _ => first,
                };
                let ty = match &value {
                    Value::Struct(kind, _) | Value::Variant(kind, _, _) => kind.name.clone(),
                    _ => "".into(),
                };
                self.shared.insert(ty, value.clone());
                value
            }
            "use_context" | "try_use_context" | "consume_context" => {
                let ty = path.types.first().map_or("", |ty| &*ty.name);
                match self.shared.get(ty) {
                    Some(value) => value.clone(),
                    None => self.miss(&format!("context {ty}")),
                }
            }
            _ => return Ok(None),
        }))
    }

    // ---- values for a type ----

    /// Give `value` the form that `ty` asks for.
    pub(super) fn fit(&mut self, value: Value, ty: &Type) -> Value {
        match (&value, &*ty.name) {
            (Value::Int(n), "f64" | "f32") => Value::Float(*n as f64),
            _ => value,
        }
    }

    /// What a function from outside may give.
    pub(super) fn example(&mut self, ty: &Type, file: u32) -> Value {
        self.default_of(ty, file)
    }

    /// `T::default()`
    pub(super) fn default_of(&mut self, ty: &Type, file: u32) -> Value {
        let first = ty.args.first();
        match &*ty.name {
            "" => Value::Unit,
            "String" | "str" | "PathBuf" | "Path" | "Cow" => Value::text(""),
            "bool" => Value::Bool(false),
            "f32" | "f64" => Value::Float(0.0),
            "i8" | "i16" | "i32" | "i64" | "i128" | "isize" | "u8" | "u16" | "u32" | "u64"
            | "u128" | "usize" => Value::Int(0),
            "char" => Value::Char(' '),
            "Option" => Value::none(),
            "Vec" | "VecDeque" | "HashSet" | "BTreeSet" | "[" => Value::list(Vec::new()),
            "HashMap" | "BTreeMap" => Value::Map(Rc::default()),
            "(" => {
                let all = ty.args.iter().map(|ty| self.default_of(ty, file)).collect();
                Value::tuple(all)
            }
            "Signal" | "ReadOnlySignal" | "Memo" | "RefCell" | "Cell" | "Mutex" | "RwLock" => {
                let inside = first.map_or(Value::Unit, |ty| self.default_of(ty, file));
                Value::signal(inside)
            }
            "Rc" | "Arc" | "Box" | "ReadSignal" => {
                first.map_or(Value::Unit, |ty| self.default_of(ty, file))
            }
            "EventHandler" | "Callback" | "fn" | "Element" => Value::Unit,
            "Self" => match self.frame.of.clone() {
                Some(of) => self.default_named(&of.name, of.home),
                None => Value::Unit,
            },
            name => {
                if let Some(alias) = self.program.alias(name, file).cloned() {
                    if *alias.name != *name {
                        return self.default_of(&alias, file);
                    }
                }
                let (name, home) = self.real_type(name, file);
                self.default_named(&name, home)
            }
        }
    }

    pub(super) fn default_named(&mut self, name: &Name, home: u32) -> Value {
        if self.depth > 60 {
            return Value::unknown(name);
        }
        let kind = Rc::new(Kind {
            name: name.clone(),
            home,
        });
        if let Some(function) = self.program.method(name, "default", home).cloned() {
            let made = self.call_function(&function, Some(kind), Vec::new());
            return made.unwrap_or(Value::Unit);
        }
        self.depth += 1;
        let made = self.derived_default(name, home, kind);
        self.depth -= 1;
        made
    }

    fn derived_default(&mut self, name: &Name, home: u32, kind: Rc<Kind>) -> Value {
        if let Some((home, structure)) = self.program.structure(name, home) {
            let structure = structure.clone();
            let mut fields = Vec::with_capacity(structure.fields.len());
            for (field, ty) in &structure.fields {
                fields.push((field.clone(), self.default_of(ty, home)));
            }
            return Value::Struct(kind, Rc::new(fields.into()));
        }
        if let Some((home, choice)) = self.program.choice(name, home) {
            let choice = choice.clone();
            let named = |name: &str| choice.variants.iter().find(|one| &*one.name == name);
            let chosen = match (named("Light"), named("Dark")) {
                // Light or dark like the phone.
                (Some(light), Some(dark)) => Some(if self.dark { dark } else { light }),
                _ => choice.variants.iter().find(|one| one.is_default),
            };
            if let Some(chosen) = chosen.or(choice.variants.first()) {
                let mut held = Vec::new();
                for (field, ty) in &chosen.fields {
                    held.push((field.clone(), self.default_of(ty, home)));
                }
                return Value::Variant(kind, chosen.name.clone(), Rc::new(held.into()));
            }
        }
        self.miss(&format!("type {name}"))
    }
}

fn push_value(nodes: &mut Vec<Node>, value: &Value) {
    match value {
        Value::Views(more) => nodes.extend(more.iter().cloned()),
        Value::Unit | Value::Struct(..) | Value::Closure(_) | Value::Map(_) => {}
        Value::Variant(kind, _, _) if &*kind.name == "Option" || &*kind.name == "Result" => {
            if let Some(held) = value.held() {
                push_value(nodes, &held);
            }
        }
        Value::List(all) => {
            for one in all.borrow().iter() {
                push_value(nodes, one);
            }
        }
        other => nodes.push(Node::Text(other.shown())),
    }
}

/// `None`: the attribute is not there.
fn attribute_text(name: &str, value: &Value) -> Option<String> {
    match value {
        Value::Unit | Value::Unknown(_) | Value::Closure(_) => None,
        Value::Variant(kind, _, _) if &*kind.name == "Option" => {
            attribute_text(name, &value.held()?)
        }
        Value::Bool(on) if SWITCHES.contains(&name) => on.then(String::new),
        Value::Text(text) if &**text == "false" && SWITCHES.contains(&name) => None,
        other => Some(other.shown()),
    }
}

/// `aria_label` is `aria-label` in a page, and `view_box` is `viewBox`.
fn attribute_name(name: &str) -> String {
    match name {
        "view_box" => "viewBox".to_owned(),
        "path_length" => "pathLength".to_owned(),
        "preserve_aspect_ratio" => "preserveAspectRatio".to_owned(),
        "initial_value" => "value".to_owned(),
        "initial_checked" => "checked".to_owned(),
        "for" | "r#for" => "for".to_owned(),
        _ if name.starts_with("aria_") || name.starts_with("data_") => name.replace('_', "-"),
        _ if ["stroke_", "fill_", "stop_", "text_", "font_", "clip_"]
            .iter()
            .any(|start| name.starts_with(start)) =>
        {
            name.replace('_', "-")
        }
        _ => name.to_owned(),
    }
}

//! Example data for what an app gets from outside, so that its lists are not empty.

use std::rc::Rc;

use super::value::{Kind, Value};
use super::Run;
use crate::ast::Type;

/// So many examples a list gets.
const COUNT: i64 = 3;
const HOUR_MS: i64 = 3_600_000;

/// Lists that are empty most of the time: with examples in them an app would show an error,
/// a question or a download.
const PASSING: [&str; 25] = [
    "queue",
    "pending",
    "error",
    "notice",
    "attach",
    "select",
    "result",
    "permission",
    "recent",
    "toast",
    "alert",
    "running",
    "download",
    "warning",
    "log",
    "undo",
    "expanded",
    "open",
    "history",
    "stack",
    "change",
    "conflict",
    "fault",
    "hidden",
    "dismissed",
];

impl Run {
    /// Put examples into the empty lists of a new state.
    pub(super) fn fill(&mut self, value: &Value, deep: usize) {
        let Value::Struct(kind, fields) = value else {
            return;
        };
        let Some((home, structure)) = self.program.structure(&kind.name, kind.home) else {
            return;
        };
        let structure = structure.clone();
        for (name, ty) in &structure.fields {
            let held = fields
                .borrow()
                .iter()
                .find(|(field, _)| field == name)
                .map(|(_, v)| v.clone());
            let Some(held) = held else {
                continue;
            };
            if PASSING.iter().any(|word| name.contains(word)) {
                continue;
            }
            match &held {
                Value::List(all) if all.borrow().is_empty() => {
                    let of = ty.args.first().filter(|of| self.is_record(of, home));
                    if let Some(of) = of {
                        let examples =
                            (0..COUNT).map(|nth| self.example_of(of, home, name, nth, 0));
                        let examples: Vec<Value> = examples.collect();
                        *all.borrow_mut() = examples;
                    }
                }
                Value::Struct(..) if deep < 2 => self.fill(&held, deep + 1),
                _ => {}
            }
        }
    }

    /// Whether the app itself says what `ty` is made of.
    fn is_record(&self, ty: &Type, home: u32) -> bool {
        self.program.structure(&ty.name, home).is_some()
    }

    fn example_of(&mut self, ty: &Type, home: u32, name: &str, nth: i64, deep: usize) -> Value {
        match &*ty.name {
            "String" | "str" => Value::text(example_text(name, nth)),
            "i8" | "i16" | "i32" | "i64" | "isize" | "u8" | "u16" | "u32" | "u64" | "usize" => {
                Value::Int(self.example_number(name, nth))
            }
            "f32" | "f64" => Value::Float(self.example_number(name, nth) as f64),
            "bool" => Value::Bool(false),
            _ if deep > 3 => self.default_of(ty, home),
            _ => {
                if let Some((home, structure)) = self.program.structure(&ty.name, home) {
                    let structure = structure.clone();
                    // The app knows best how it makes one.
                    if let Some(maker) = self.program.maker(&structure.name).cloned() {
                        let from = &maker.params[0].1;
                        let from = self.example_of(from, maker.place.file, name, nth, deep + 1);
                        let of = Rc::new(Kind {
                            name: structure.name.clone(),
                            home,
                        });
                        if let Ok(made @ Value::Struct(..)) =
                            self.call_function(&maker, Some(of), vec![from])
                        {
                            return made;
                        }
                    }
                    let mut fields = Vec::with_capacity(structure.fields.len());
                    for (name, ty) in &structure.fields {
                        let value = self.example_of(ty, home, name, nth, deep + 1);
                        fields.push((name.clone(), value));
                    }
                    let kind = Kind {
                        name: structure.name.clone(),
                        home,
                    };
                    return Value::Struct(Rc::new(kind), Rc::new(fields.into()));
                }
                self.example_choice(ty, home, nth)
            }
        }
    }

    /// Something ordinary: finished rather than failed. Where all are equal, each in turn.
    fn example_choice(&mut self, ty: &Type, home: u32, nth: i64) -> Value {
        let Some((home, choice)) = self.program.choice(&ty.name, home) else {
            return self.default_of(ty, home);
        };
        let choice = choice.clone();
        let good = [
            "Complete",
            "Completed",
            "Done",
            "Finished",
            "Ready",
            "Success",
            "Ok",
            "Active",
        ];
        let simple: Vec<_> = choice
            .variants
            .iter()
            .filter(|one| one.fields.is_empty())
            .collect();
        let ordinary = simple.iter().find(|one| good.contains(&&*one.name));
        let marked = simple.iter().find(|one| one.is_default);
        let chosen = ordinary
            .or(marked)
            .or(simple.get(nth as usize % simple.len().max(1)));
        match chosen {
            Some(one) => {
                let kind = Kind {
                    name: choice.name.clone(),
                    home,
                };
                Value::Variant(Rc::new(kind), one.name.clone(), Rc::default())
            }
            None => self.default_of(ty, home),
        }
    }

    fn example_number(&self, name: &str, nth: i64) -> i64 {
        let is_time = ["_ms", "time", "date", "_at", "created", "updated"];
        if is_time.iter().any(|word| name.contains(word)) && !name.contains("duration") {
            return self.now_ms - (nth * 5 + 1) * HOUR_MS;
        }
        if name.contains("bytes") || name.contains("size") {
            return (nth + 1) * 12_500_000;
        }
        nth + 1
    }
}

/// Words that fit the name of a field.
fn example_text(name: &str, nth: i64) -> String {
    let number = nth + 1;
    let has = |words: &[&str]| words.iter().any(|word| name.contains(word));
    let word = ["First", "Second", "Third"][(nth % 3) as usize];
    if name == "id" || name.ends_with("_id") || name.ends_with("key") || has(&["slug", "ref"]) {
        return format!("{}-{number}", name.trim_end_matches("_id"));
    }
    if has(&["mail"]) {
        return format!("name{number}@example.com");
    }
    if has(&["url", "link", "remote"]) {
        return "https://example.com".to_owned();
    }
    if has(&["path", "file", "dir"]) {
        return format!("folder/file-{number}.txt");
    }
    if has(&["version", "tag"]) {
        return format!("1.{number}");
    }
    if has(&["branch"]) {
        return "main".to_owned();
    }
    if has(&["error", "thumbnail", "image", "icon", "data", "json"]) {
        return String::new();
    }
    if has(&[
        "text",
        "content",
        "body",
        "message",
        "description",
        "detail",
        "summary",
        "hint",
    ]) {
        return format!("{word} example text.");
    }
    format!("{word} example")
}

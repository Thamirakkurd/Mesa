//! The functions of the standard library that interfaces use.

use std::rc::Rc;

use super::value::{Items, Slot, Value};
use super::{later, markdown, values, Leave, Ran, Run, Scope};
use crate::ast::{Expr, Name, Type};

/// These change the value they are called on.
const CHANGING: [&str; 12] = [
    "push_str",
    "push",
    "clear",
    "insert_str",
    "take",
    "replace",
    "insert",
    "pop",
    "truncate",
    "get_or_insert_with",
    "get_or_insert",
    "remove",
];

type All = Result<Vec<Value>, Leave>;

impl Run {
    pub(super) fn method(
        &mut self,
        on: &Expr,
        name: &Name,
        types: &[Type],
        args: &[Expr],
        scope: &Rc<Scope>,
    ) -> Ran {
        let target = on;
        let on = self.eval(on, scope)?;
        let args = self.eval_all(args, scope)?;
        if let Value::Struct(kind, _) | Value::Variant(kind, _, _) = &on {
            if let Some(function) = self.program.method(&kind.name, name, kind.home).cloned() {
                let mut all = vec![on.clone()];
                all.extend(args);
                return self.call_function(&function, Some(kind.clone()), all);
            }
            // A field that holds a function: `(state.close)()`
        }
        let is_simple = match &on {
            Value::Text(_) => true,
            Value::Variant(kind, _, _) => &*kind.name == "Option",
            _ => false,
        };
        if is_simple && CHANGING.contains(&&**name) {
            if let Some((new, given)) = self.changed(&on, name, &args)? {
                self.assign(target, new, scope)?;
                return Ok(given);
            }
        }
        self.known_method(&on, name, types, &args)
    }

    /// Texts and options are changed as a whole: the new one, and what the call gives.
    fn changed(
        &mut self,
        on: &Value,
        name: &str,
        args: &[Value],
    ) -> Result<Option<(Value, Value)>, Leave> {
        let first = args.first().cloned().unwrap_or(Value::Unit);
        if let Value::Text(text) = on {
            let mut text = text.to_string();
            let mut given = Value::Unit;
            match name {
                "push_str" | "push" => text.push_str(&first.shown()),
                "clear" => text.clear(),
                "insert_str" | "insert" => {
                    let at = first.int().unwrap_or(0) as usize;
                    let more = args.get(1).map(Value::shown).unwrap_or_default();
                    if text.is_char_boundary(at) {
                        text.insert_str(at, &more);
                    }
                }
                "pop" => {
                    given = Value::option(text.pop().map(Value::Char));
                }
                "truncate" => {
                    let at = first.int().unwrap_or(0) as usize;
                    if text.is_char_boundary(at) {
                        text.truncate(at);
                    }
                }
                _ => return Ok(None),
            }
            return Ok(Some((Value::text(text), given)));
        }
        Ok(Some(match name {
            "take" if args.is_empty() => (Value::none(), on.clone()),
            "replace" | "insert" => (Value::some(first), on.clone()),
            "get_or_insert_with" | "get_or_insert" => match on.held() {
                Some(held) => (on.clone(), held),
                None => {
                    let new = match &first {
                        Value::Closure(_) => self.call(&first, Vec::new())?,
                        _ => first,
                    };
                    (Value::some(new.clone()), new)
                }
            },
            _ => return Ok(None),
        }))
    }

    pub(super) fn known_method(
        &mut self,
        on: &Value,
        name: &str,
        types: &[Type],
        args: &[Value],
    ) -> Ran {
        let first = args.first().cloned().unwrap_or(Value::Unit);
        match (name, on) {
            ("await", Value::Struct(kind, _)) if &*kind.name == later::PAUSE => {
                return self.pause();
            }
            ("clone" | "cloned" | "copied", Value::Signal(slot)) if name != "clone" => {
                return Ok(slot.borrow().copy());
            }
            ("clone" | "cloned" | "copied" | "to_vec", _) if !matches!(on, Value::List(_)) => {
                return Ok(on.copy());
            }
            ("clone" | "to_vec", _) => return Ok(on.copy()),
            (
                "await" | "borrow" | "as_ref" | "as_mut" | "as_deref" | "as_deref_mut" | "into"
                | "to_owned" | "as_str" | "as_slice" | "by_ref" | "try_into" | "into_boxed_str"
                | "as_bytes" | "into_string" | "unwrap_throw" | "inspect_err" | "inspect",
                _,
            ) => {
                // `text.into()` for an option, and the others, change nothing that can be seen.
                return Ok(match (name, on) {
                    ("try_into", _) => Value::ok(on.clone()),
                    ("as_bytes", Value::Text(text)) => {
                        Value::list(text.bytes().map(|b| Value::Int(i64::from(b))).collect())
                    }
                    ("await", Value::Closure(work)) => {
                        self.put_off(work);
                        Value::Unit
                    }
                    _ => on.clone(),
                });
            }
            ("to_string", _) => return Ok(Value::text(self.written(on, "")?)),
            ("eq", _) => return Ok(Value::Bool(on.same(&first))),
            ("ne", _) => return Ok(Value::Bool(!on.same(&first))),
            ("cmp" | "total_cmp", _) => return Ok(order_value(on.order(&first))),
            ("partial_cmp", _) => return Ok(Value::some(order_value(on.order(&first)))),
            ("stop_propagation" | "stop_immediate_propagation", _) => {
                self.enough = true;
                return Ok(Value::Unit);
            }
            ("hash" | "prevent_default", _) => return Ok(Value::Unit),
            ("load", Value::Signal(slot)) => return Ok(slot.borrow().clone()),
            // A number that goes up with each call.
            ("fetch_add", _) => {
                self.given += 1;
                return Ok(Value::Int(self.given));
            }
            _ => {}
        }
        match on {
            Value::Signal(slot) => self.of_signal(&slot.clone(), name, types, args),
            Value::Text(text) => self.of_text(&text.clone(), name, types, args),
            Value::List(all) => self.of_list(&all.clone(), name, args),
            Value::Map(_) => self.of_map(on, name, args),
            Value::Int(_) | Value::Float(_) => {
                let done = of_number(on, name, args);
                Ok(done.unwrap_or_else(|| self.miss(&format!("number.{name}"))))
            }
            Value::Char(c) => {
                let done = of_char(*c, name, &first);
                Ok(done.unwrap_or_else(|| self.miss(&format!("char.{name}"))))
            }
            Value::Bool(b) => match name {
                "then" if *b => Ok(Value::some(self.call(&first, Vec::new())?)),
                "then_some" if *b => Ok(Value::some(first)),
                "then" | "then_some" => Ok(Value::none()),
                "not" => Ok(Value::Bool(!b)),
                _ => Ok(self.miss(&format!("bool.{name}"))),
            },
            Value::Closure(_) if name == "call" => {
                let args = match args {
                    [Value::Unit] => Vec::new(),
                    _ => args.to_vec(),
                };
                self.call(on, args)
            }
            Value::Variant(kind, _, _) => match &*kind.name {
                "Option" | "Result" => self.of_option(on, name, args),
                "Ordering" => Ok(match name {
                    "reverse" => reversed(on),
                    "then" if on.shown() == "Equal" => first,
                    "then_with" if on.shown() == "Equal" => self.call(&first, Vec::new())?,
                    "is_eq" => Value::Bool(on.shown() == "Equal"),
                    _ => on.clone(),
                }),
                _ => Ok(self.miss(&format!("{}.{name}", kind.name))),
            },
            Value::Struct(kind, _) if &*kind.name == "Date" => {
                let ms = self.field(on, "ms").int().unwrap_or(0);
                Ok(self.of_clock(ms, name))
            }
            Value::Struct(kind, _) if &*kind.name == "Event" => Ok(match name {
                "value" | "key" => self.field(on, "value"),
                "checked" => Value::Bool(self.field(on, "value").shown() == "true"),
                _ => Value::unknown("event"),
            }),
            Value::Unknown(what) => Ok(Value::unknown(&format!("{what}.{name}"))),
            _ => Ok(self.miss(&format!(".{name}()"))),
        }
    }

    fn clock(&self, ms: i64) -> Value {
        let kind = super::value::Kind {
            name: "Date".into(),
            home: u32::MAX,
        };
        let fields = vec![("ms".into(), Value::Int(ms))];
        Value::Struct(Rc::new(kind), Rc::new(fields.into()))
    }

    fn of_clock(&self, ms: i64, name: &str) -> Value {
        let minutes = ms / 60_000 + self.ahead_min;
        let days = minutes.div_euclid(1440);
        Value::Int(match name {
            "get_hours" => minutes.div_euclid(60).rem_euclid(24),
            "get_minutes" => minutes.rem_euclid(60),
            "get_seconds" => ms / 1000 % 60,
            // The first day of 1970 was a Thursday.
            "get_day" => (days + 4).rem_euclid(7),
            "get_timezone_offset" => -self.ahead_min,
            _ => return Value::Float(ms as f64),
        })
    }

    fn of_signal(&mut self, slot: &Slot, name: &str, types: &[Type], args: &[Value]) -> Ran {
        let first = args.first().cloned().unwrap_or(Value::Unit);
        let inside = slot.borrow().clone();
        Ok(match name {
            "read" | "peek" | "write" | "get" | "borrow_mut" | "lock" | "read_unchecked"
            | "write_unchecked" | "get_mut" | "load" => inside,
            "try_read" | "try_write" | "try_peek" => Value::ok(inside),
            "set" | "store" => {
                *slot.borrow_mut() = first;
                Value::Unit
            }
            "write_str" | "write_char" | "pad" => {
                let text = format!("{}{}", inside.shown(), first.shown());
                *slot.borrow_mut() = Value::text(text);
                Value::ok(Value::Unit)
            }
            "toggle" => {
                *slot.borrow_mut() = Value::Bool(!inside.is_true());
                Value::Unit
            }
            "with" | "with_mut" | "with_peek" => self.call(&first, vec![inside])?,
            "replace" => {
                *slot.borrow_mut() = first;
                inside
            }
            "take" => {
                let empty = match &inside {
                    Value::Text(_) => Value::text(""),
                    Value::List(_) => Value::list(Vec::new()),
                    _ => Value::none(),
                };
                *slot.borrow_mut() = empty;
                inside
            }
            "push" | "push_str" | "clear" | "insert" | "pop" => {
                match self.changed(&inside, name, args)? {
                    Some((new, given)) if !matches!(inside, Value::List(_) | Value::Map(_)) => {
                        *slot.borrow_mut() = new;
                        given
                    }
                    _ => self.known_method(&inside, name, types, args)?,
                }
            }
            _ => {
                if let Value::Struct(kind, _) | Value::Variant(kind, _, _) = &inside {
                    let found = self.program.method(&kind.name, name, kind.home).cloned();
                    if let Some(function) = found {
                        let mut all = vec![inside.clone()];
                        all.extend(args.iter().cloned());
                        return self.call_function(&function, Some(kind.clone()), all);
                    }
                }
                self.known_method(&inside, name, types, args)?
            }
        })
    }

    // ---- options and results ----

    fn of_option(&mut self, on: &Value, name: &str, args: &[Value]) -> Ran {
        let first = args.first().cloned().unwrap_or(Value::Unit);
        let held = on.held();
        let is_result = matches!(on, Value::Variant(kind, _, _) if &*kind.name == "Result");
        let wrap = |value: Value| {
            if is_result {
                Value::ok(value)
            } else {
                Value::some(value)
            }
        };
        Ok(match (name, held) {
            ("is_some" | "is_ok", held) => Value::Bool(held.is_some()),
            ("is_none" | "is_err", held) => Value::Bool(held.is_none()),
            ("is_some_and" | "is_ok_and", Some(held)) => self.call(&first, vec![held])?,
            ("is_some_and" | "is_ok_and", None) => Value::Bool(false),
            ("is_none_or", Some(held)) => self.call(&first, vec![held])?,
            ("is_none_or", None) => Value::Bool(true),
            (
                "unwrap" | "expect" | "unwrap_or" | "unwrap_or_else" | "unwrap_or_default",
                Some(held),
            ) => held,
            ("unwrap" | "expect", None) => Value::unknown("nothing"),
            ("unwrap_or", None) => first,
            ("unwrap_or_else", None) => self.call(&first, vec![Value::Unit])?,
            // The type is not known here: an empty text is right most of the time.
            ("unwrap_or_default", None) => Value::text(""),
            ("map", Some(held)) => wrap(self.call(&first, vec![held])?),
            ("and_then", Some(held)) => self.call(&first, vec![held])?,
            ("map_or", Some(held)) => {
                let then = args.get(1).cloned().unwrap_or(Value::Unit);
                self.call(&then, vec![held])?
            }
            ("map_or", None) => first,
            ("map_or_else", held) => {
                let then = args.get(1).cloned().unwrap_or(Value::Unit);
                match held {
                    Some(held) => self.call(&then, vec![held])?,
                    None => self.call(&first, vec![Value::Unit])?,
                }
            }
            ("filter", Some(held)) => {
                if self.call(&first, vec![held.clone()])?.is_true() {
                    on.clone()
                } else {
                    Value::none()
                }
            }
            ("or" | "or_else", Some(_)) => on.clone(),
            ("or", None) => first,
            ("or_else", None) => self.call(&first, vec![Value::Unit])?,
            ("xor", _) => on.clone(),
            ("ok", held) => Value::option(held),
            ("err", None) => Value::option(on.variant().and_then(|(_, held)| held)),
            ("err", Some(_)) => Value::none(),
            ("ok_or" | "ok_or_else", Some(held)) => Value::ok(held),
            ("ok_or", None) => Value::err(first),
            ("ok_or_else", None) => Value::err(self.call(&first, Vec::new())?),
            ("map_err", None) => {
                let held = on
                    .variant()
                    .and_then(|(_, held)| held)
                    .unwrap_or(Value::Unit);
                Value::err(self.call(&first, vec![held])?)
            }
            ("map_err", Some(_)) => on.clone(),
            ("flatten", Some(held)) => held,
            ("zip", Some(held)) => match first.held() {
                Some(other) => Value::some(Value::tuple(vec![held, other])),
                None => Value::none(),
            },
            ("iter" | "into_iter" | "iter_mut", held) => Value::list(held.into_iter().collect()),
            ("call", Some(held)) => self.call(&held, args.to_vec())?,
            (_, None) => on.clone(),
            (_, Some(_)) => self.miss(&format!("Option.{name}")),
        })
    }

    // ---- lists ----

    fn of_list(&mut self, list: &Items, name: &str, args: &[Value]) -> Ran {
        let first = args.first().cloned().unwrap_or(Value::Unit);
        let count = |value: &Value| value.int().unwrap_or(0).max(0) as usize;
        // These change the list itself.
        let mut own = list.borrow_mut();
        let done = match name {
            "push" | "push_back" => {
                own.push(first.clone());
                Some(Value::Unit)
            }
            "push_front" => {
                own.insert(0, first.clone());
                Some(Value::Unit)
            }
            "pop" | "pop_back" | "next_back" => Some(Value::option(own.pop())),
            "next" | "pop_front" => {
                let next = (!own.is_empty()).then(|| own.remove(0));
                Some(Value::option(next))
            }
            "insert" => {
                if args.len() == 2 {
                    let at = count(&first).min(own.len());
                    own.insert(at, args[1].clone());
                } else if !own.iter().any(|one| one.same(&first)) {
                    own.push(first.clone());
                }
                Some(Value::Bool(true))
            }
            "remove" | "swap_remove" => {
                let at = count(&first);
                Some(if at < own.len() {
                    own.remove(at)
                } else {
                    Value::unknown("item")
                })
            }
            "truncate" => {
                own.truncate(count(&first));
                Some(Value::Unit)
            }
            "clear" => {
                own.clear();
                Some(Value::Unit)
            }
            "extend" | "append" | "extend_from_slice" => {
                own.extend(first.items().unwrap_or_default());
                Some(Value::Unit)
            }
            "drain" => {
                let part = first.items().map_or(own.len(), |range| range.len());
                let part = part.min(own.len());
                Some(Value::list(own.drain(..part).collect()))
            }
            "reverse" => {
                own.reverse();
                Some(Value::Unit)
            }
            "dedup" => {
                own.dedup_by(|a, b| a.same(b));
                Some(Value::Unit)
            }
            "len" | "count" => Some(Value::Int(own.len() as i64)),
            "is_empty" => Some(Value::Bool(own.is_empty())),
            "first" | "first_mut" | "peek" | "front" => Some(Value::option(own.first().cloned())),
            "last" | "last_mut" | "back" => Some(Value::option(own.last().cloned())),
            "swap" => {
                let (a, b) = (count(&first), args.get(1).map_or(0, count));
                if a < own.len() && b < own.len() {
                    own.swap(a, b);
                }
                Some(Value::Unit)
            }
            _ => None,
        };
        let all = own.clone();
        drop(own);
        if let Some(done) = done {
            return Ok(done);
        }
        Ok(match name {
            "iter" | "into_iter" | "iter_mut" | "collect" | "peekable" | "cloned" | "copied"
            | "fuse" | "into_values" | "as_slice" | "enumerate" | "rev" | "take" | "skip"
            | "chain" | "zip" | "flatten" | "step_by" | "chunks" | "windows" => {
                Value::list(reshaped(all, name, &first))
            }
            "get" | "nth" | "get_mut" => match &first {
                Value::Int(at) => Value::option(all.get(*at as usize).cloned()),
                range => Value::some(values::index(&Value::list(all), range)),
            },
            "contains" => Value::Bool(all.iter().any(|one| one.same(&first))),
            "starts_with" => {
                let start = first.items().unwrap_or_default();
                Value::Bool(
                    start.len() <= all.len() && start.iter().zip(&all).all(|(a, b)| a.same(b)),
                )
            }
            "join" | "concat" => {
                let texts: Vec<String> = all.iter().map(Value::shown).collect();
                let between = if name == "join" {
                    first.shown()
                } else {
                    String::new()
                };
                Value::text(texts.join(&between))
            }
            "sum" => {
                let zero = Value::Int(0);
                all.iter()
                    .fold(zero, |sum, one| values::binary("+", &sum, one))
            }
            "max" => Value::option(all.into_iter().max_by(Value::order)),
            "min" => Value::option(all.into_iter().min_by(Value::order)),
            "split_first" => match all.split_first() {
                Some((one, rest)) => {
                    Value::some(Value::tuple(vec![one.clone(), Value::list(rest.to_vec())]))
                }
                None => Value::none(),
            },
            "split_last" => match all.split_last() {
                Some((one, rest)) => {
                    Value::some(Value::tuple(vec![one.clone(), Value::list(rest.to_vec())]))
                }
                None => Value::none(),
            },
            "split_at" => {
                let (a, b) = all.split_at(count(&first).min(all.len()));
                Value::tuple(vec![Value::list(a.to_vec()), Value::list(b.to_vec())])
            }
            "sort"
            | "sort_unstable"
            | "sort_by"
            | "sort_unstable_by"
            | "sort_by_key"
            | "sort_unstable_by_key"
            | "sort_by_cached_key" => {
                let sorted = self.sorted(all, name, &first)?;
                *list.borrow_mut() = sorted;
                Value::Unit
            }
            "retain" | "retain_mut" => {
                let kept = self.filtered(all, &first)?;
                *list.borrow_mut() = kept;
                Value::Unit
            }
            _ => return self.with_each(all, name, args),
        })
    }

    /// Everything that calls a function for the items.
    fn with_each(&mut self, all: Vec<Value>, name: &str, args: &[Value]) -> Ran {
        let first = args.first().cloned().unwrap_or(Value::Unit);
        Ok(match name {
            "map" => Value::list(self.mapped(all, &first)?),
            "filter" => Value::list(self.filtered(all, &first)?),
            "filter_map" | "flat_map" => {
                let found = self.mapped(all, &first)?;
                let found = found.iter().filter_map(Value::items).flatten();
                Value::list(found.collect())
            }
            "map_while" | "take_while" | "skip_while" => {
                let mut kept = Vec::new();
                let mut skipping = name == "skip_while";
                for one in all {
                    if name == "skip_while" {
                        skipping = skipping && self.call(&first, vec![one.clone()])?.is_true();
                        if !skipping {
                            kept.push(one);
                        }
                        continue;
                    }
                    let found = self.call(&first, vec![one.clone()])?;
                    match (name, found.held(), found.is_true()) {
                        ("map_while", Some(held), _) => kept.push(held),
                        ("take_while", _, true) => kept.push(one),
                        _ => break,
                    }
                }
                Value::list(kept)
            }
            "any" | "all" => {
                let wanted = name == "any";
                for one in all {
                    if self.call(&first, vec![one])?.is_true() == wanted {
                        return Ok(Value::Bool(wanted));
                    }
                }
                Value::Bool(!wanted)
            }
            "find" | "position" | "find_map" => {
                for (at, one) in all.into_iter().enumerate() {
                    let found = self.call(&first, vec![one.clone()])?;
                    match name {
                        "find_map" if found.held().is_some() => return Ok(found),
                        "find" if found.is_true() => return Ok(Value::some(one)),
                        "position" if found.is_true() => {
                            return Ok(Value::some(Value::Int(at as i64)))
                        }
                        _ => {}
                    }
                }
                Value::none()
            }
            "rposition" | "rfind" => {
                for (at, one) in all.into_iter().enumerate().rev() {
                    if self.call(&first, vec![one.clone()])?.is_true() {
                        return Ok(Value::some(if name == "rfind" {
                            one
                        } else {
                            Value::Int(at as i64)
                        }));
                    }
                }
                Value::none()
            }
            "for_each" => {
                self.mapped(all, &first)?;
                Value::Unit
            }
            "fold" => {
                let step = args.get(1).cloned().unwrap_or(Value::Unit);
                let mut sum = first;
                for one in all {
                    sum = self.call(&step, vec![sum, one])?;
                }
                sum
            }
            "max_by_key" | "min_by_key" => {
                let keys = self.mapped(all.clone(), &first)?;
                let pairs = keys.into_iter().zip(all);
                let found = if name == "max_by_key" {
                    pairs.max_by(|a, b| a.0.order(&b.0))
                } else {
                    pairs.min_by(|a, b| a.0.order(&b.0))
                };
                Value::option(found.map(|(_, one)| one))
            }
            "partition" => {
                let (mut yes, mut no) = (Vec::new(), Vec::new());
                for one in all {
                    if self.call(&first, vec![one.clone()])?.is_true() {
                        yes.push(one);
                    } else {
                        no.push(one);
                    }
                }
                Value::tuple(vec![Value::list(yes), Value::list(no)])
            }
            "union" | "difference" | "intersection" => Value::list(all),
            _ => self.miss(&format!("Vec.{name}")),
        })
    }

    fn mapped(&mut self, all: Vec<Value>, by: &Value) -> All {
        all.into_iter()
            .map(|one| self.call(by, vec![one]))
            .collect()
    }

    fn filtered(&mut self, all: Vec<Value>, by: &Value) -> All {
        let mut kept = Vec::new();
        for one in all {
            if self.call(by, vec![one.clone()])?.is_true() {
                kept.push(one);
            }
        }
        Ok(kept)
    }

    fn sorted(&mut self, mut all: Vec<Value>, name: &str, by: &Value) -> All {
        if !name.contains("_by") {
            all.sort_by(Value::order);
            return Ok(all);
        }
        if name.contains("key") {
            let keys = self.mapped(all.clone(), by)?;
            let mut pairs: Vec<(Value, Value)> = keys.into_iter().zip(all).collect();
            pairs.sort_by(|a, b| a.0.order(&b.0));
            return Ok(pairs.into_iter().map(|(_, one)| one).collect());
        }
        // Few enough to sort them one by one.
        let mut sorted: Vec<Value> = Vec::with_capacity(all.len());
        for one in all {
            let mut at = sorted.len();
            while at > 0 {
                let order = self.call(by, vec![sorted[at - 1].clone(), one.clone()])?;
                if order.shown() != "Greater" {
                    break;
                }
                at -= 1;
            }
            sorted.insert(at, one);
        }
        Ok(sorted)
    }

    // ---- maps ----

    fn of_map(&mut self, on: &Value, name: &str, args: &[Value]) -> Ran {
        let Value::Map(map) = on else {
            return Ok(Value::Unit);
        };
        let first = args.first().cloned().unwrap_or(Value::Unit);
        let at = map.borrow().iter().position(|(key, _)| key.same(&first));
        Ok(match name {
            "get" | "get_mut" => Value::option(at.map(|at| map.borrow()[at].1.clone())),
            "contains_key" | "contains" => Value::Bool(at.is_some()),
            "insert" => {
                let value = args.get(1).cloned().unwrap_or(Value::Unit);
                match at {
                    Some(at) => map.borrow_mut()[at].1 = value,
                    None => map.borrow_mut().push((first, value)),
                }
                Value::none()
            }
            "remove" => Value::option(at.map(|at| map.borrow_mut().remove(at).1)),
            "len" => Value::Int(map.borrow().len() as i64),
            "is_empty" => Value::Bool(map.borrow().is_empty()),
            "clear" => {
                map.borrow_mut().clear();
                Value::Unit
            }
            "keys" => Value::list(map.borrow().iter().map(|(key, _)| key.clone()).collect()),
            "values" | "values_mut" | "into_values" => Value::list(
                map.borrow()
                    .iter()
                    .map(|(_, value)| value.clone())
                    .collect(),
            ),
            _ => {
                let pairs = on.items().unwrap_or_default();
                self.of_list(&Rc::new(pairs.into()), name, args)?
            }
        })
    }

    // ---- texts ----

    fn of_text(&mut self, text: &str, name: &str, types: &[Type], args: &[Value]) -> Ran {
        let first = args.first().cloned().unwrap_or(Value::Unit);
        let texts = |all: Vec<&str>| Value::list(all.into_iter().map(Value::text).collect());
        let part = |found: Option<&str>| Value::option(found.map(Value::text));
        let pair = |found: Option<(&str, &str)>| {
            Value::option(found.map(|(a, b)| Value::tuple(vec![Value::text(a), Value::text(b)])))
        };
        // Whether a sign is one of those that are looked for.
        let mut signs = Vec::new();
        if matches!(first, Value::Closure(_) | Value::Unknown(_)) {
            for c in text.chars() {
                if !signs.contains(&c) && self.call(&first, vec![Value::Char(c)])?.is_true() {
                    signs.push(c);
                }
            }
        } else if let Value::List(all) = &first {
            signs.extend(
                all.borrow()
                    .iter()
                    .filter_map(|one| one.shown().chars().next()),
            );
        }
        let by_sign = matches!(
            first,
            Value::Closure(_) | Value::Unknown(_) | Value::List(_)
        );
        let is_sign = |c: char| signs.contains(&c);
        let word = first.shown();
        let word = word.as_str();
        Ok(match name {
            "len" => Value::Int(text.len() as i64),
            "is_empty" => Value::Bool(text.is_empty()),
            "trim" => Value::text(text.trim()),
            "trim_start" => Value::text(text.trim_start()),
            "trim_end" => Value::text(text.trim_end()),
            "trim_matches" if by_sign => Value::text(text.trim_matches(is_sign)),
            "trim_start_matches" if by_sign => Value::text(text.trim_start_matches(is_sign)),
            "trim_end_matches" if by_sign => Value::text(text.trim_end_matches(is_sign)),
            "trim_start_matches" => Value::text(text.trim_start_matches(word)),
            "trim_end_matches" => Value::text(text.trim_end_matches(word)),
            "trim_matches" => Value::text(text.trim_start_matches(word).trim_end_matches(word)),
            "to_lowercase" | "to_ascii_lowercase" => Value::text(text.to_lowercase()),
            "to_uppercase" | "to_ascii_uppercase" => Value::text(text.to_uppercase()),
            "eq_ignore_ascii_case" => Value::Bool(text.eq_ignore_ascii_case(word)),
            "starts_with" if by_sign => Value::Bool(text.starts_with(is_sign)),
            "starts_with" => Value::Bool(text.starts_with(word)),
            "ends_with" if by_sign => Value::Bool(text.ends_with(is_sign)),
            "ends_with" => Value::Bool(text.ends_with(word)),
            "contains" if by_sign => Value::Bool(text.contains(is_sign)),
            "contains" => Value::Bool(text.contains(word)),
            "find" if by_sign => found_at(text.find(is_sign)),
            "find" => found_at(text.find(word)),
            "rfind" if by_sign => found_at(text.rfind(is_sign)),
            "rfind" => found_at(text.rfind(word)),
            "strip_prefix" => part(text.strip_prefix(word)),
            "strip_suffix" => part(text.strip_suffix(word)),
            "split" if by_sign => texts(text.split(is_sign).collect()),
            "split" => texts(text.split(word).collect()),
            "rsplit" => texts(text.rsplit(word).collect()),
            "splitn" => {
                let count = first.int().unwrap_or(1).max(0) as usize;
                let by = args.get(1).map(Value::shown).unwrap_or_default();
                texts(text.splitn(count, &by).collect())
            }
            "split_terminator" => texts(text.split_terminator(word).collect()),
            "split_whitespace" | "split_ascii_whitespace" => {
                texts(text.split_whitespace().collect())
            }
            "split_once" if by_sign => pair(text.split_once(is_sign)),
            "split_once" => pair(text.split_once(word)),
            "rsplit_once" if by_sign => pair(text.rsplit_once(is_sign)),
            "rsplit_once" => pair(text.rsplit_once(word)),
            "split_inclusive" => {
                let mark = first.shown();
                texts(text.split_inclusive(&*mark).collect())
            }
            "lines" => texts(text.lines().collect()),
            "chars" => Value::list(text.chars().map(Value::Char).collect()),
            "char_indices" => {
                let one = |(at, c)| Value::tuple(vec![Value::Int(at as i64), Value::Char(c)]);
                Value::list(text.char_indices().map(one).collect())
            }
            "bytes" => Value::list(text.bytes().map(|b| Value::Int(i64::from(b))).collect()),
            "replace" | "replacen" => {
                let with = args.get(1).map(Value::shown).unwrap_or_default();
                if by_sign {
                    Value::text(text.replace(is_sign, &with))
                } else {
                    Value::text(text.replace(word, &with))
                }
            }
            "repeat" => {
                let count = first.int().unwrap_or(0).clamp(0, 1000) as usize;
                Value::text(text.repeat(count))
            }
            "get" => Value::some(values::index(&Value::text(text), &first)),
            "is_char_boundary" => Value::Bool(true),
            "parse" => {
                let wanted = types.first().map_or("", |ty| &*ty.name);
                parsed(text, wanted)
            }
            _ => self.miss(&format!("str.{name}")),
        })
    }

    /// Functions of the standard library that are called by their path.
    pub(super) fn known_call(
        &mut self,
        ty: &str,
        name: &str,
        args: &[Value],
    ) -> Result<Option<Value>, Leave> {
        let first = args.first().cloned().unwrap_or(Value::Unit);
        Ok(Some(match (ty, name) {
            ("String" | "PathBuf", "new" | "with_capacity") => Value::text(""),
            ("Vec" | "VecDeque" | "HashSet" | "BTreeSet", "new" | "with_capacity") => {
                Value::list(Vec::new())
            }
            ("HashMap" | "BTreeMap", "new" | "with_capacity") => Value::Map(Rc::default()),
            (
                "Signal" | "RefCell" | "Cell" | "Mutex" | "AtomicBool" | "AtomicU64"
                | "GlobalSignal",
                "new",
            ) => Value::signal(first),
            (
                "Rc" | "Arc" | "Box" | "Some" | "Cow" | "EventHandler" | "Callback",
                "new" | "clone" | "from",
            )
            | ("mem", "take") => first,
            ("mem", "replace") => first,
            (
                "String" | "PathBuf" | "str" | "Path",
                "from" | "from_utf8_lossy" | "to_owned" | "new",
            ) => first,
            ("Ordering", _) => return Ok(None),
            ("iter", "once") => Value::list(vec![first]),
            ("iter", "empty") => Value::list(Vec::new()),
            ("iter", "repeat") => Value::list(vec![first; 100]),
            ("cmp", "max") => args.iter().cloned().max_by(Value::order).unwrap_or(first),
            ("cmp", "min") => args.iter().cloned().min_by(Value::order).unwrap_or(first),
            ("Duration", "from_millis") => first,
            ("Duration", "from_secs") => values::binary("*", &first, &Value::Int(1000)),
            ("TimeoutFuture", "new") | ("time", "sleep") => later::pause_of(first),
            ("Parser", "new" | "new_ext") if matches!(first, Value::Text(_)) => {
                Value::list(markdown::read(&first.shown()))
            }
            ("Date", "now") => Value::Float(self.now_ms as f64),
            ("Date", "new_0") => self.clock(self.now_ms),
            ("Date", "new") => self.clock(first.int().unwrap_or(self.now_ms)),
            ("char", "from_digit") => {
                let digit = first.int().unwrap_or(0) as u32;
                Value::option(char::from_digit(digit, 10).map(Value::Char))
            }
            ("char", "from") => values::cast(first, "char"),
            (_, "from") if first.int().is_some() => values::cast(first, ty),
            (_, "try_from") if first.int().is_some() => Value::ok(values::cast(first, ty)),
            // `str::to_owned(x)` is `x.to_owned()`.
            (
                "str" | "String" | "f64" | "f32" | "u32" | "u64" | "i64" | "usize" | "char"
                | "Option" | "Vec" | "ToString" | "Into" | "Clone",
                _,
            ) if !args.is_empty() => self.known_method(&first, name, &[], &args[1..])?,
            _ => return Ok(None),
        }))
    }
}

fn found_at(at: Option<usize>) -> Value {
    Value::option(at.map(|at| Value::Int(at as i64)))
}

/// `text.parse::<T>()`
fn parsed(text: &str, wanted: &str) -> Value {
    let found = match wanted {
        "f32" | "f64" => text.parse().ok().map(Value::Float),
        "bool" => text.parse().ok().map(Value::Bool),
        _ => {
            let whole = text.parse().ok().map(Value::Int);
            whole.or_else(|| text.parse().ok().map(Value::Float))
        }
    };
    found.map_or_else(|| Value::err(Value::text("no number")), Value::ok)
}

/// Lists that come from another list without calling anything.
fn reshaped(all: Vec<Value>, name: &str, by: &Value) -> Vec<Value> {
    let count = by.int().unwrap_or(0).max(0) as usize;
    match name {
        "enumerate" => {
            let pair = |(at, one)| Value::tuple(vec![Value::Int(at as i64), one]);
            all.into_iter().enumerate().map(pair).collect()
        }
        "rev" => all.into_iter().rev().collect(),
        "take" => all.into_iter().take(count).collect(),
        "skip" => all.into_iter().skip(count).collect(),
        "step_by" => all.into_iter().step_by(count.max(1)).collect(),
        "chain" => {
            let more = by.items().unwrap_or_default();
            all.into_iter().chain(more).collect()
        }
        "zip" => {
            let other = by.items().unwrap_or_default();
            let pairs = all.into_iter().zip(other);
            pairs.map(|(a, b)| Value::tuple(vec![a, b])).collect()
        }
        "flatten" => all.iter().filter_map(Value::items).flatten().collect(),
        "chunks" => {
            let parts = all.chunks(count.max(1));
            parts.map(|part| Value::list(part.to_vec())).collect()
        }
        "windows" => {
            let parts = all.windows(count.max(1));
            parts.map(|part| Value::list(part.to_vec())).collect()
        }
        _ => all,
    }
}

fn of_number(on: &Value, name: &str, args: &[Value]) -> Option<Value> {
    let other = args.first().cloned().unwrap_or(Value::Unit);
    let sign = match name {
        "saturating_add" | "wrapping_add" | "add" => "+",
        "saturating_sub" | "wrapping_sub" | "abs_diff" => "-",
        "saturating_mul" | "wrapping_mul" => "*",
        "wrapping_div" | "div_euclid" | "saturating_div" => "/",
        "rem_euclid" => "%",
        _ => "",
    };
    if !sign.is_empty() {
        let done = values::binary(sign, on, &other);
        return Some(match (name, on.int(), other.int(), done.int()) {
            ("abs_diff", _, _, Some(n)) => Value::Int(n.abs()),
            // Most numbers of an interface are counts, which do not go below nothing.
            ("saturating_sub", Some(a), Some(b), Some(_)) if a >= 0 && b >= 0 && a < b => {
                Value::Int(0)
            }
            ("rem_euclid", Some(a), Some(b), _) if b != 0 => Value::Int(a.rem_euclid(b)),
            ("div_euclid", Some(a), Some(b), _) if b != 0 => Value::Int(a.div_euclid(b)),
            _ => done,
        });
    }
    let shared = match name {
        "checked_add" => Value::some(values::binary("+", on, &other)),
        "checked_sub" => {
            let done = values::binary("-", on, &other);
            let fits = done.int().is_some_and(|n| n >= 0);
            Value::option(fits.then_some(done))
        }
        "checked_mul" => Value::some(values::binary("*", on, &other)),
        "checked_div" => {
            let fits = other.int() != Some(0);
            Value::option(fits.then(|| values::binary("/", on, &other)))
        }
        "max" if on.order(&other).is_lt() => other.clone(),
        "min" if on.order(&other).is_gt() => other.clone(),
        "clamp" => {
            let most = args.get(1).cloned().unwrap_or(Value::Unit);
            if on.order(&other).is_lt() {
                other.clone()
            } else if on.order(&most).is_gt() {
                most
            } else {
                on.clone()
            }
        }
        "max" | "min" => on.clone(),
        _ => Value::Unit,
    };
    if !matches!(shared, Value::Unit) {
        return Some(shared);
    }
    if let Value::Int(n) = on {
        let power = other.int().unwrap_or(0).max(0) as u32;
        return Some(match name {
            "abs" | "unsigned_abs" => Value::Int(n.abs()),
            "pow" => Value::Int(n.wrapping_pow(power)),
            "signum" => Value::Int(n.signum()),
            "is_positive" => Value::Bool(*n > 0),
            "is_negative" => Value::Bool(*n < 0),
            "is_multiple_of" => Value::Bool(other.int().is_some_and(|b| b != 0 && n % b == 0)),
            "rotate_left" => Value::Int(n.rotate_left(power)),
            "is_ascii_digit" => Value::Bool((48..58).contains(n)),
            "is_ascii_uppercase" => Value::Bool((65..91).contains(n)),
            "div_ceil" => {
                let by = other.int().filter(|by| *by != 0)?;
                Value::Int(n.div_euclid(by) + i64::from(n.rem_euclid(by) != 0))
            }
            "isqrt" => Value::Int((*n as f64).sqrt() as i64),
            "count_ones" => Value::Int(i64::from(n.count_ones())),
            _ => return None,
        });
    }
    let n = on.float().unwrap_or(0.0);
    let b = other.float().unwrap_or(0.0);
    Some(Value::Float(match name {
        "abs" => n.abs(),
        "round" => n.round(),
        "floor" => n.floor(),
        "ceil" => n.ceil(),
        "trunc" => n.trunc(),
        "fract" => n.fract(),
        "sqrt" => n.sqrt(),
        "powf" => n.powf(b),
        "powi" => n.powi(b as i32),
        "sin" => n.sin(),
        "cos" => n.cos(),
        "ln" => n.ln(),
        "log10" => n.log10(),
        "exp" => n.exp(),
        "is_nan" | "is_infinite" => return Some(Value::Bool(!n.is_finite())),
        "is_finite" => return Some(Value::Bool(n.is_finite())),
        "to_degrees" => n.to_degrees(),
        "to_radians" => n.to_radians(),
        "mul_add" => n * b + args.get(1).and_then(Value::float)?,
        _ => return None,
    }))
}

fn of_char(c: char, name: &str, other: &Value) -> Option<Value> {
    Some(Value::Bool(match name {
        "is_whitespace" | "is_ascii_whitespace" => c.is_whitespace(),
        "is_alphabetic" | "is_ascii_alphabetic" => c.is_alphabetic(),
        "is_alphanumeric" | "is_ascii_alphanumeric" => c.is_alphanumeric(),
        "is_ascii_digit" | "is_numeric" | "is_digit" => c.is_numeric(),
        "is_uppercase" | "is_ascii_uppercase" => c.is_uppercase(),
        "is_lowercase" | "is_ascii_lowercase" => c.is_lowercase(),
        "is_control" => c.is_control(),
        "is_ascii_punctuation" => c.is_ascii_punctuation(),
        "is_ascii" => c.is_ascii(),
        "to_ascii_uppercase" => return Some(Value::Char(c.to_ascii_uppercase())),
        "to_ascii_lowercase" => return Some(Value::Char(c.to_ascii_lowercase())),
        "to_uppercase" => return Some(Value::text(c.to_uppercase().to_string())),
        "to_lowercase" => return Some(Value::text(c.to_lowercase().to_string())),
        "len_utf8" => return Some(Value::Int(c.len_utf8() as i64)),
        "to_digit" => {
            let base = other.int().unwrap_or(10).clamp(2, 36) as u32;
            return Some(Value::option(
                c.to_digit(base).map(|n| Value::Int(i64::from(n))),
            ));
        }
        "eq_ignore_ascii_case" => {
            let other = other.shown();
            c.to_string().eq_ignore_ascii_case(&other)
        }
        _ => return None,
    }))
}

fn order_value(order: std::cmp::Ordering) -> Value {
    let kind = super::value::Kind {
        name: "Ordering".into(),
        home: u32::MAX,
    };
    let name = format!("{order:?}");
    Value::Variant(Rc::new(kind), name.as_str().into(), Rc::default())
}

fn reversed(order: &Value) -> Value {
    use std::cmp::Ordering;
    order_value(match order.shown().as_str() {
        "Less" => Ordering::Greater,
        "Greater" => Ordering::Less,
        _ => Ordering::Equal,
    })
}

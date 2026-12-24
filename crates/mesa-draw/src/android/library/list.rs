//! What Kotlin can do with lists, sets and maps.

use std::cmp::Ordering;
use std::rc::Rc;

use super::super::run::{failure, Leave, Run};
use super::super::scope::Scope;
use super::super::value::{changed, entry, range, Args, Pairs, Val};

fn nothing_there() -> Leave {
    Leave::Throw(failure("NoSuchElementException", Val::Null))
}

/// The key and the value of an entry or a pair.
fn pair_of(value: &Val) -> (Val, Val) {
    let part = |a: &str, b: &str| value.part(a).or_else(|| value.part(b)).unwrap_or(Val::Null);
    (part("first", "key"), part("second", "value"))
}

impl Run {
    /// Call a function with one value.
    fn ask(&mut self, work: &Val, value: &Val) -> Result<Val, Leave> {
        // `map { (key, value) -> … }` and `forEach { key, value -> … }` for a map
        if let (Val::Closure(closure), Some(key)) = (work, value.part("key")) {
            if closure.function.params.len() == 2 {
                let value = value.part("value").unwrap_or(Val::Null);
                return self.call(work, Args::of(vec![key, value]));
            }
        }
        self.call(work, Args::of(vec![value.clone()]))
    }

    fn keep(&mut self, items: &[Val], work: &Val, wanted: bool) -> Result<Vec<Val>, Leave> {
        let mut kept = Vec::new();
        for item in items {
            if self.ask(work, item)?.is_true() == wanted {
                kept.push(item.clone());
            }
        }
        Ok(kept)
    }

    fn place_of(&mut self, items: &[Val], work: &Val) -> Result<Option<usize>, Leave> {
        for (at, item) in items.iter().enumerate() {
            if self.ask(work, item)?.is_true() {
                return Ok(Some(at));
            }
        }
        Ok(None)
    }

    /// In the order of what `work` gives for each.
    fn sorted_by(&mut self, items: &[Val], work: &Val, down: bool) -> Result<Vec<Val>, Leave> {
        let mut keyed = Vec::with_capacity(items.len());
        for item in items {
            keyed.push((self.ask(work, item)?, item.clone()));
        }
        keyed.sort_by(|(a, _), (b, _)| if down { b.order(a) } else { a.order(b) });
        Ok(keyed.into_iter().map(|(_, item)| item).collect())
    }

    /// In the order that `compareBy { … }` or a function of two values says.
    fn sorted_with(&mut self, items: &[Val], order: &Val) -> Result<Vec<Val>, Leave> {
        let mut all = items.to_vec();
        // Few enough for the simplest way, and a mistake can come from any comparison.
        for at in 1..all.len() {
            let mut place = at;
            while place > 0 && self.order_by(order, &all[place], &all[place - 1])?.is_lt() {
                all.swap(place, place - 1);
                place -= 1;
            }
        }
        Ok(all)
    }

    fn order_by(&mut self, order: &Val, a: &Val, b: &Val) -> Result<Ordering, Leave> {
        if !order.is_thing("Comparator") {
            let said = self.call(order, Args::of(vec![a.clone(), b.clone()]))?;
            return Ok(said.int().unwrap_or(0).cmp(&0));
        }
        let steps = order.part("steps").and_then(|all| all.items());
        for step in steps.unwrap_or_default() {
            let (work, down) = pair_of(&step);
            let (x, y) = (self.ask(&work, a)?, self.ask(&work, b)?);
            let order = if down.is_true() {
                y.order(&x)
            } else {
                x.order(&y)
            };
            if order.is_ne() {
                return Ok(order);
            }
        }
        Ok(Ordering::Equal)
    }

    pub(super) fn map_method(
        &mut self,
        on: &Val,
        all: &Pairs,
        name: &str,
        args: &Args,
    ) -> Result<Option<Val>, Leave> {
        let first = args.first();
        let changes = [
            "put",
            "set",
            "remove",
            "clear",
            "getOrPut",
            "compute",
            "plusAssign",
            "minusAssign",
        ];
        if changes.iter().any(|one| name.starts_with(one)) {
            changed();
        }
        let get = |key: &Val| {
            let all = all.borrow();
            let found = all.iter().find(|(known, _)| known.same(key));
            found.map(|(_, value)| value.clone())
        };
        let put = |key: Val, value: Val| {
            let mut all = all.borrow_mut();
            match all.iter_mut().find(|(known, _)| known.same(&key)) {
                Some((_, held)) => *held = value,
                None => all.push((key, value)),
            }
        };
        Ok(Some(match (name, args.len()) {
            ("get", 1) => get(&first).unwrap_or(Val::Null),
            ("getValue", 1) => return get(&first).ok_or_else(nothing_there).map(Some),
            // What was handed to a page can be asked for as what it is.
            ("getString" | "getInt" | "getLong" | "getFloat" | "getBoolean", 1 | 2) => {
                let held = get(&first).unwrap_or_else(|| args.at(1));
                let Val::Text(text) = &held else {
                    return Ok(Some(held));
                };
                match name {
                    "getInt" | "getLong" => Val::Int(text.parse().unwrap_or(0)),
                    "getFloat" => Val::Float(text.parse().unwrap_or(0.0)),
                    "getBoolean" => Val::Bool(**text == *"true"),
                    _ => held,
                }
            }
            // `JSONObject`
            ("optString", 1 | 2) => match get(&first) {
                Some(held) => Val::text(held.shown()),
                None if args.len() == 2 => args.at(1),
                None => Val::text(""),
            },
            ("optInt" | "optLong" | "optDouble" | "optBoolean", 1 | 2) => {
                let or = if args.len() == 2 {
                    args.at(1)
                } else if name == "optBoolean" {
                    Val::Bool(false)
                } else {
                    Val::Int(0)
                };
                get(&first).unwrap_or(or)
            }
            ("optJSONObject" | "optJSONArray" | "opt", 1) => get(&first).unwrap_or(Val::Null),
            ("getJSONObject" | "getJSONArray" | "getDouble", 1) => get(&first).unwrap_or(Val::Null),
            ("has", 1) => Val::Bool(get(&first).is_some()),
            ("getOrDefault", 2) => get(&first).unwrap_or_else(|| args.at(1)),
            ("getOrElse", 2) => match get(&first) {
                Some(value) => value,
                None => return self.call(&args.at(1), Args::default()).map(Some),
            },
            ("getOrPut" | "computeIfAbsent", 2) => match get(&first) {
                Some(value) => value,
                None => {
                    let value = self.call(&args.at(1), Args::of(vec![first.clone()]))?;
                    put(first, value.clone());
                    value
                }
            },
            ("containsKey" | "contains", 1) => Val::Bool(get(&first).is_some()),
            ("containsValue", 1) => {
                Val::Bool(all.borrow().iter().any(|(_, value)| value.same(&first)))
            }
            ("put" | "set", 2) => {
                put(first, args.at(1));
                Val::Unit
            }
            ("putAll" | "plusAssign", 1) => {
                let more = if first.is_thing("Pair") {
                    vec![first]
                } else {
                    first.items().unwrap_or_default()
                };
                for pair in &more {
                    let (key, value) = pair_of(pair);
                    put(key, value);
                }
                Val::Unit
            }
            ("remove" | "minusAssign", 1) => {
                let gone = get(&first);
                all.borrow_mut().retain(|(known, _)| !known.same(&first));
                gone.unwrap_or(Val::Null)
            }
            ("clear", 0) => {
                all.borrow_mut().clear();
                Val::Unit
            }
            ("plus", 1) => {
                let mut pairs = all.borrow().clone();
                let more = if first.is_thing("Pair") {
                    vec![first]
                } else {
                    first.items().unwrap_or_default()
                };
                pairs.extend(more.iter().map(pair_of));
                Val::map(pairs)
            }
            ("minus", 1) => {
                let gone = first.items().unwrap_or_else(|| vec![first.clone()]);
                let kept = all.borrow().clone().into_iter();
                Val::map(
                    kept.filter(|(key, _)| !gone.iter().any(|one| one.same(key)))
                        .collect(),
                )
            }
            ("toMap" | "toMutableMap" | "toSortedMap" | "toImmutableMap" | "orEmpty", 0) => {
                Val::map(all.borrow().clone())
            }
            (
                "mapValues" | "mapKeys" | "filterValues" | "filterKeys" | "filter" | "filterNot",
                1,
            ) => {
                let mut kept = Vec::new();
                let pairs = all.borrow().clone();
                for (key, value) in pairs {
                    let asked = match name {
                        "filterValues" => value.clone(),
                        "filterKeys" => key.clone(),
                        _ => entry(key.clone(), value.clone()),
                    };
                    let said = self.ask(&first, &asked)?;
                    match name {
                        "mapValues" => kept.push((key, said)),
                        "mapKeys" => kept.push((said, value)),
                        "filterNot" if !said.is_true() => kept.push((key, value)),
                        "filterNot" => {}
                        _ if said.is_true() => kept.push((key, value)),
                        _ => {}
                    }
                }
                Val::map(kept)
            }
            _ => {
                let items = on.items().unwrap_or_default();
                return self.list_method(on, items, name, args);
            }
        }))
    }

    /// `items` are those of `on`.
    pub(super) fn list_method(
        &mut self,
        on: &Val,
        items: Vec<Val>,
        name: &str,
        args: &Args,
    ) -> Result<Option<Val>, Leave> {
        if let Val::List(_) | Val::Set(_) = on {
            if let Some(value) = self.change_list(on, name, args)? {
                changed();
                return Ok(Some(value));
            }
        }
        let first = args.first();
        let is_ask = first.is_function();
        let count = first.int().unwrap_or(0).max(0) as usize;
        let list = Val::list;
        let or_null = |value: Option<Val>| value.unwrap_or(Val::Null);
        let more = || match &first {
            Val::List(_) | Val::Set(_) => first.items().unwrap_or_default(),
            Val::Thing(thing) if &*thing.kind == "Range" => first.items().unwrap_or_default(),
            one => vec![one.clone()],
        };
        Ok(Some(match (name, args.len()) {
            ("isEmpty" | "isNullOrEmpty" | "none", 0) => Val::Bool(items.is_empty()),
            ("isNotEmpty" | "any", 0) => Val::Bool(!items.is_empty()),
            ("count" | "size", 0) => Val::Int(items.len() as i64),
            ("get" | "elementAt", 1) => match items.get(count) {
                Some(item) if first.int().unwrap_or(0) >= 0 => item.clone(),
                _ => {
                    let what = "IndexOutOfBoundsException";
                    return Err(Leave::Throw(failure(what, Val::Null)));
                }
            },
            ("getOrNull" | "elementAtOrNull", 1) => {
                let found = first.int().filter(|n| *n >= 0);
                or_null(found.and_then(|n| items.get(n as usize)).cloned())
            }
            ("getOrElse" | "elementAtOrElse", 2) => match items.get(count) {
                Some(item) if first.int().unwrap_or(0) >= 0 => item.clone(),
                _ => return self.call(&args.at(1), Args::of(vec![first])).map(Some),
            },
            ("first" | "single" | "next", 0) => {
                return items.first().cloned().ok_or_else(nothing_there).map(Some)
            }
            ("last", 0) => return items.last().cloned().ok_or_else(nothing_there).map(Some),
            ("firstOrNull" | "singleOrNull", 0) => or_null(items.first().cloned()),
            ("lastOrNull", 0) => or_null(items.last().cloned()),
            ("random" | "randomOrNull", _) => or_null(items.get(items.len() / 2).cloned()),
            ("first" | "firstOrNull" | "find" | "single" | "singleOrNull", 1) => {
                match self.place_of(&items, &first)? {
                    Some(at) => items[at].clone(),
                    None if name == "first" || name == "single" => return Err(nothing_there()),
                    None => Val::Null,
                }
            }
            ("last" | "lastOrNull" | "findLast", 1) => {
                let back: Vec<Val> = items.into_iter().rev().collect();
                match self.place_of(&back, &first)? {
                    Some(at) => back[at].clone(),
                    None if name == "last" => return Err(nothing_there()),
                    None => Val::Null,
                }
            }
            ("firstNotNullOfOrNull" | "firstNotNullOf", 1) => {
                for item in &items {
                    let found = self.ask(&first, item)?;
                    if !found.is_nothing() {
                        return Ok(Some(found));
                    }
                }
                Val::Null
            }
            ("indexOfFirst", 1) => {
                let found = self.place_of(&items, &first)?;
                Val::Int(found.map_or(-1, |at| at as i64))
            }
            ("indexOfLast", 1) => {
                let back: Vec<Val> = items.iter().rev().cloned().collect();
                let found = self.place_of(&back, &first)?;
                Val::Int(found.map_or(-1, |at| (items.len() - 1 - at) as i64))
            }
            ("indexOf", 1) => {
                let found = items.iter().position(|item| item.same(&first));
                Val::Int(found.map_or(-1, |at| at as i64))
            }
            ("lastIndexOf", 1) => {
                let found = items.iter().rposition(|item| item.same(&first));
                Val::Int(found.map_or(-1, |at| at as i64))
            }
            ("contains", 1) => {
                if let (Val::Thing(thing), Some(n)) = (on, first.float()) {
                    if &*thing.kind == "Range" {
                        let edge = |name: &str| on.part(name).and_then(|v| v.float());
                        let from = edge("start").unwrap_or(0.0);
                        let to = edge("endInclusive").unwrap_or(0.0);
                        return Ok(Some(Val::Bool(n >= from && n <= to)));
                    }
                }
                Val::Bool(items.iter().any(|item| item.same(&first)))
            }
            ("containsAll", 1) => {
                let wanted = first.items().unwrap_or_default();
                let has = |one: &Val| items.iter().any(|item| item.same(one));
                Val::Bool(wanted.iter().all(has))
            }
            ("map" | "mapNotNull" | "mapIndexed" | "mapIndexedNotNull", 1) => {
                let mut all = Vec::with_capacity(items.len());
                for (at, item) in items.iter().enumerate() {
                    let value = if name.starts_with("mapIndexed") {
                        self.call(&first, Args::of(vec![Val::Int(at as i64), item.clone()]))?
                    } else {
                        self.ask(&first, item)?
                    };
                    if !(name.ends_with("NotNull") && value.is_nothing()) {
                        all.push(value);
                    }
                }
                list(all)
            }
            ("flatMap" | "flatMapIndexed", 1) => {
                let mut all = Vec::new();
                for (at, item) in items.iter().enumerate() {
                    let value = if name == "flatMap" {
                        self.ask(&first, item)?
                    } else {
                        self.call(&first, Args::of(vec![Val::Int(at as i64), item.clone()]))?
                    };
                    all.extend(value.items().unwrap_or_default());
                }
                list(all)
            }
            ("flatten", 0) => list(
                items
                    .iter()
                    .flat_map(|one| one.items().unwrap_or_default())
                    .collect(),
            ),
            ("filter" | "fastFilter", 1) => list(self.keep(&items, &first, true)?),
            ("filterNot", 1) => list(self.keep(&items, &first, false)?),
            ("filterIndexed", 1) => {
                let mut kept = Vec::new();
                for (at, item) in items.iter().enumerate() {
                    let args = Args::of(vec![Val::Int(at as i64), item.clone()]);
                    if self.call(&first, args)?.is_true() {
                        kept.push(item.clone());
                    }
                }
                list(kept)
            }
            ("filterNotNull" | "requireNoNulls", 0) => list(
                items
                    .into_iter()
                    .filter(|item| !item.is_nothing())
                    .collect(),
            ),
            ("filterIsInstance", _) => {
                let ty = args.types.first().cloned().unwrap_or_default();
                let mine = |item: &Val| self.is_a(item, &ty, args.file);
                list(items.into_iter().filter(mine).collect())
            }
            ("partition", 1) => {
                let yes = self.keep(&items, &first, true)?;
                let no = self.keep(&items, &first, false)?;
                Val::pair(list(yes), list(no))
            }
            ("forEach" | "fastForEach" | "onEach", 1) => {
                for item in &items {
                    self.ask(&first, item)?;
                }
                return Ok(Some(if name == "onEach" {
                    on.clone()
                } else {
                    Val::Unit
                }));
            }
            ("forEachIndexed" | "fastForEachIndexed" | "onEachIndexed", 1) => {
                for (at, item) in items.iter().enumerate() {
                    self.call(&first, Args::of(vec![Val::Int(at as i64), item.clone()]))?;
                }
                return Ok(Some(if name == "onEachIndexed" {
                    on.clone()
                } else {
                    Val::Unit
                }));
            }
            ("any" | "fastAny", 1) => Val::Bool(self.place_of(&items, &first)?.is_some()),
            ("none", 1) => Val::Bool(self.place_of(&items, &first)?.is_none()),
            ("all" | "fastAll", 1) => {
                Val::Bool(self.keep(&items, &first, true)?.len() == items.len())
            }
            ("count", 1) => Val::Int(self.keep(&items, &first, true)?.len() as i64),
            ("sum", 0) => add_up(&items),
            ("average", 0) => {
                let sum = add_up(&items).float().unwrap_or(0.0);
                Val::Float(sum / items.len().max(1) as f64)
            }
            ("sumOf" | "sumBy" | "sumByDouble", 1) => {
                let mut all = Vec::with_capacity(items.len());
                for item in &items {
                    all.push(self.ask(&first, item)?);
                }
                add_up(&all)
            }
            ("max" | "maxOrNull", 0) => {
                or_null(
                    items
                        .into_iter()
                        .reduce(|a, b| if b.order(&a).is_gt() { b } else { a }),
                )
            }
            ("min" | "minOrNull", 0) => {
                or_null(
                    items
                        .into_iter()
                        .reduce(|a, b| if b.order(&a).is_lt() { b } else { a }),
                )
            }
            ("maxBy" | "maxByOrNull", 1) => {
                or_null(self.sorted_by(&items, &first, true)?.into_iter().next())
            }
            ("minBy" | "minByOrNull", 1) => {
                or_null(self.sorted_by(&items, &first, false)?.into_iter().next())
            }
            ("maxOf" | "maxOfOrNull" | "minOf" | "minOfOrNull", 1) => {
                let mut all = Vec::with_capacity(items.len());
                for item in &items {
                    all.push(self.ask(&first, item)?);
                }
                all.sort_by(Val::order);
                or_null(if name.starts_with("max") {
                    all.pop()
                } else {
                    all.into_iter().next()
                })
            }
            ("sorted", 0) => {
                let mut all = items;
                all.sort_by(Val::order);
                list(all)
            }
            ("sortedDescending", 0) => {
                let mut all = items;
                all.sort_by(|a, b| b.order(a));
                list(all)
            }
            ("sortedBy", 1) => list(self.sorted_by(&items, &first, false)?),
            ("sortedByDescending", 1) => list(self.sorted_by(&items, &first, true)?),
            ("sortedWith", 1) => list(self.sorted_with(&items, &first)?),
            ("reversed" | "asReversed", 0) => list(items.into_iter().rev().collect()),
            ("shuffled", _) => list(items),
            ("take", 1) => list(items.into_iter().take(count).collect()),
            ("drop", 1) => list(items.into_iter().skip(count).collect()),
            ("takeLast", 1) => {
                let skip = items.len().saturating_sub(count);
                list(items.into_iter().skip(skip).collect())
            }
            ("dropLast", 1) => {
                let left = items.len().saturating_sub(count);
                list(items.into_iter().take(left).collect())
            }
            ("takeWhile" | "dropWhile", 1) => {
                let mut at = 0;
                while at < items.len() && self.ask(&first, &items[at])?.is_true() {
                    at += 1;
                }
                let (front, back) = items.split_at(at);
                list(if name == "takeWhile" { front } else { back }.to_vec())
            }
            ("slice", 1) => {
                let places = first.items().unwrap_or_default();
                let one = |at: &Val| items.get(at.int()? as usize).cloned();
                list(places.iter().filter_map(one).collect())
            }
            ("subList", 2) => {
                let to = args.at(1).int().unwrap_or(0).max(0) as usize;
                list(items.into_iter().take(to).skip(count).collect())
            }
            (
                "distinct" | "toSet" | "toMutableSet" | "toHashSet" | "toPersistentSet"
                | "toImmutableSet",
                0,
            ) => {
                let one_each = Val::set(items);
                if name == "distinct" {
                    list(one_each.items().unwrap_or_default())
                } else {
                    one_each
                }
            }
            ("distinctBy", 1) => {
                let mut keys: Vec<Val> = Vec::new();
                let mut kept = Vec::new();
                for item in items {
                    let key = self.ask(&first, &item)?;
                    if !keys.iter().any(|known| known.same(&key)) {
                        keys.push(key);
                        kept.push(item);
                    }
                }
                list(kept)
            }
            (
                "toList" | "toMutableList" | "toMutableStateList" | "asSequence" | "toTypedArray"
                | "toPersistentList" | "toImmutableList" | "orEmpty" | "asIterable" | "iterator"
                | "toIntArray" | "toFloatArray" | "toCollection" | "asList" | "toLongArray"
                | "copyOf",
                _,
            ) => list(items),
            ("toMap", 0) => Val::map(items.iter().map(pair_of).collect()),
            ("withIndex", 0) => {
                let one = |(at, item): (usize, Val)| {
                    Val::thing(
                        "IndexedValue",
                        vec![("index", Val::Int(at as i64)), ("value", item)],
                    )
                };
                list(items.into_iter().enumerate().map(one).collect())
            }
            ("associateBy" | "associate" | "associateWith" | "groupBy", 1 | 2) => {
                let mut pairs: Vec<(Val, Val)> = Vec::new();
                for item in items {
                    let said = self.ask(&first, &item)?;
                    let (key, value) = match name {
                        "associate" => pair_of(&said),
                        "associateWith" => (item, said),
                        _ if args.len() == 2 => (said, self.ask(&args.at(1), &item)?),
                        _ => (said, item),
                    };
                    let known = pairs.iter_mut().find(|(known, _)| known.same(&key));
                    match (known, name) {
                        (Some((_, Val::List(all))), "groupBy") => all.borrow_mut().push(value),
                        (Some((_, held)), _) => *held = value,
                        (None, "groupBy") => pairs.push((key, list(vec![value]))),
                        (None, _) => pairs.push((key, value)),
                    }
                }
                Val::map(pairs)
            }
            ("chunked" | "windowed", _) if !is_ask => {
                let size = count.max(1);
                if name == "windowed" {
                    let step = args.at(1).int().unwrap_or(1).max(1) as usize;
                    let all = items.windows(size).step_by(step);
                    return Ok(Some(list(all.map(|part| list(part.to_vec())).collect())));
                }
                list(items.chunks(size).map(|part| list(part.to_vec())).collect())
            }
            ("zip", 1) => {
                let other = first.items().unwrap_or_default();
                list(
                    items
                        .into_iter()
                        .zip(other)
                        .map(|(a, b)| Val::pair(a, b))
                        .collect(),
                )
            }
            ("zip", 2) => {
                let mut all = Vec::new();
                for (a, b) in items.into_iter().zip(first.items().unwrap_or_default()) {
                    all.push(self.call(&args.at(1), Args::of(vec![a, b]))?);
                }
                list(all)
            }
            ("zipWithNext", 0) => {
                let all = items.windows(2);
                list(
                    all.map(|two| Val::pair(two[0].clone(), two[1].clone()))
                        .collect(),
                )
            }
            ("plus", 1) => {
                let mut all = items;
                all.extend(more());
                if let Val::Set(_) = on {
                    Val::set(all)
                } else {
                    list(all)
                }
            }
            ("minus", 1) => {
                let gone = more();
                let left = items.into_iter();
                let left = left
                    .filter(|item| !gone.iter().any(|one| one.same(item)))
                    .collect();
                if let Val::Set(_) = on {
                    Val::set(left)
                } else {
                    list(left)
                }
            }
            ("union", 1) => Val::set(items.into_iter().chain(more()).collect()),
            ("intersect", 1) => {
                let other = more();
                let both = items.into_iter();
                Val::set(
                    both.filter(|item| other.iter().any(|one| one.same(item)))
                        .collect(),
                )
            }
            ("subtract", 1) => {
                let other = more();
                let left = items.into_iter();
                Val::set(
                    left.filter(|item| !other.iter().any(|one| one.same(item)))
                        .collect(),
                )
            }
            ("fold" | "foldIndexed", 2) => {
                let mut value = first;
                for (at, item) in items.into_iter().enumerate() {
                    let mut given = vec![value, item];
                    if name == "foldIndexed" {
                        given.insert(0, Val::Int(at as i64));
                    }
                    value = self.call(&args.at(1), Args::of(given))?;
                }
                value
            }
            ("reduce" | "reduceOrNull", 1) => {
                let mut items = items.into_iter();
                let Some(mut value) = items.next() else {
                    return Ok(Some(Val::Null));
                };
                for item in items {
                    value = self.call(&first, Args::of(vec![value, item]))?;
                }
                value
            }
            ("scan" | "runningFold", 2) => {
                let mut all = vec![first];
                for item in items {
                    let last = all[all.len() - 1].clone();
                    all.push(self.call(&args.at(1), Args::of(vec![last, item]))?);
                }
                list(all)
            }
            ("joinToString" | "joinTo", _) => {
                let given = args.named("separator prefix postfix limit truncated transform");
                let between = given.text("separator").unwrap_or_else(|| ", ".to_owned());
                let work = given.val("transform");
                let mut all = Vec::with_capacity(items.len());
                for item in &items {
                    let value = if work.is_function() {
                        self.ask(&work, item)?
                    } else {
                        item.clone()
                    };
                    all.push(self.written(&value));
                }
                if let Some(limit) = given.float("limit") {
                    if limit >= 0.0 && all.len() > limit as usize {
                        all.truncate(limit as usize);
                        all.push(given.text("truncated").unwrap_or_else(|| "...".to_owned()));
                    }
                }
                let front = given.text("prefix").unwrap_or_default();
                let back = given.text("postfix").unwrap_or_default();
                Val::text(format!("{front}{}{back}", all.join(&between)))
            }
            ("ifEmpty", 1) => {
                if items.is_empty() {
                    return self.call(&first, Args::default()).map(Some);
                }
                on.clone()
            }
            ("step", 1) => {
                let from = on.part("start").unwrap_or(Val::Int(0));
                let to = on.part("endInclusive").unwrap_or(Val::Int(0));
                let way = on.part("step").and_then(|v| v.int()).unwrap_or(1).signum();
                range(from, to, way * count.max(1) as i64)
            }
            ("equals", 1) => Val::Bool(on.same(&first)),
            ("hashCode", 0) => Val::Int(items.len() as i64),
            ("toString", 0) => Val::text(on.shown()),
            _ => return Ok(None),
        }))
    }

    /// What changes the list itself.
    fn change_list(&mut self, on: &Val, name: &str, args: &Args) -> Result<Option<Val>, Leave> {
        let (Val::List(all) | Val::Set(all)) = on else {
            return Ok(None);
        };
        let is_set = matches!(on, Val::Set(_));
        let first = args.first();
        let add = |value: Val| {
            let known = is_set && all.borrow().iter().any(|known| known.same(&value));
            if !known {
                all.borrow_mut().push(value);
            }
            Val::Bool(!known)
        };
        let place = first.int().unwrap_or(0).max(0) as usize;
        Ok(Some(match (name, args.len()) {
            ("add" | "addLast" | "offer" | "push", 1) => add(first),
            ("addFirst", 1) => {
                all.borrow_mut().insert(0, first);
                Val::Unit
            }
            ("add", 2) => {
                let place = place.min(all.borrow().len());
                all.borrow_mut().insert(place, args.at(1));
                Val::Unit
            }
            ("addAll", 1) => {
                for value in first.items().unwrap_or_default() {
                    add(value);
                }
                Val::Bool(true)
            }
            ("addAll", 2) => {
                let more = args.at(1).items().unwrap_or_default();
                let place = place.min(all.borrow().len());
                all.borrow_mut().splice(place..place, more);
                Val::Bool(true)
            }
            ("plusAssign", 1) => {
                match &first {
                    Val::List(_) | Val::Set(_) => {
                        for value in first.items().unwrap_or_default() {
                            add(value);
                        }
                    }
                    _ => {
                        add(first);
                    }
                }
                Val::Unit
            }
            ("remove" | "minusAssign", 1) => {
                let gone = match (&first, name) {
                    (Val::List(_) | Val::Set(_), "minusAssign") => {
                        first.items().unwrap_or_default()
                    }
                    _ => vec![first],
                };
                let before = all.borrow().len();
                for one in gone {
                    let at = all.borrow().iter().position(|known| known.same(&one));
                    if let Some(at) = at {
                        all.borrow_mut().remove(at);
                    }
                }
                Val::Bool(all.borrow().len() < before)
            }
            ("removeAt", 1) => {
                if place >= all.borrow().len() {
                    return Err(Leave::Throw(failure(
                        "IndexOutOfBoundsException",
                        Val::Null,
                    )));
                }
                all.borrow_mut().remove(place)
            }
            ("removeLast" | "removeLastOrNull" | "pop", 0) => {
                all.borrow_mut().pop().unwrap_or(Val::Null)
            }
            ("removeFirst" | "removeFirstOrNull" | "poll", 0) => {
                if all.borrow().is_empty() {
                    return Ok(Some(Val::Null));
                }
                all.borrow_mut().remove(0)
            }
            ("removeAll" | "retainAll" | "removeIf", 1) => {
                let items = all.borrow().clone();
                let wanted = name == "retainAll";
                let kept = if first.is_function() {
                    self.keep(&items, &first, wanted)?
                } else {
                    let other = first.items().unwrap_or_default();
                    let has = |item: &Val| other.iter().any(|one| one.same(item));
                    items
                        .into_iter()
                        .filter(|item| has(item) == wanted)
                        .collect()
                };
                *all.borrow_mut() = kept;
                Val::Bool(true)
            }
            ("clear", 0) => {
                all.borrow_mut().clear();
                Val::Unit
            }
            ("set", 2) => {
                if let Some(held) = all.borrow_mut().get_mut(place) {
                    *held = args.at(1);
                }
                Val::Unit
            }
            ("sort", 0) => {
                all.borrow_mut().sort_by(Val::order);
                Val::Unit
            }
            ("sortBy" | "sortByDescending", 1) => {
                let items = all.borrow().clone();
                let sorted = self.sorted_by(&items, &first, name != "sortBy")?;
                *all.borrow_mut() = sorted;
                Val::Unit
            }
            ("sortWith", 1) => {
                let items = all.borrow().clone();
                let sorted = self.sorted_with(&items, &first)?;
                *all.borrow_mut() = sorted;
                Val::Unit
            }
            ("reverse", 0) => {
                all.borrow_mut().reverse();
                Val::Unit
            }
            ("replaceAll", 1) => {
                let items = all.borrow().clone();
                for (at, item) in items.iter().enumerate() {
                    let value = self.ask(&first, item)?;
                    all.borrow_mut()[at] = value;
                }
                Val::Unit
            }
            _ => return Ok(None),
        }))
    }

    /// `compareBy({ it.a }, { it.b })` and what is said after it.
    pub(super) fn comparator(&mut self, before: &Val, name: &str, args: &Args) -> Option<Val> {
        let down = name.ends_with("Descending");
        let mut steps = before
            .part("steps")
            .and_then(|all| all.items())
            .unwrap_or_default();
        let is_one = matches!(
            name,
            "compareBy" | "compareByDescending" | "thenBy" | "thenByDescending"
        );
        if !is_one {
            return None;
        }
        steps.extend(
            args.values()
                .into_iter()
                .map(|work| Val::pair(work, Val::Bool(down))),
        );
        Some(Val::thing("Comparator", vec![("steps", Val::list(steps))]))
    }

    /// `List(3) { … }`
    pub(super) fn list_of(&mut self, count: &Val, work: &Val) -> Result<Val, Leave> {
        let count = count.int().unwrap_or(0).clamp(0, 10_000);
        let mut all = Vec::with_capacity(count as usize);
        for at in 0..count {
            all.push(if work.is_function() {
                self.call(work, Args::of(vec![Val::Int(at)]))?
            } else {
                Val::Int(0)
            });
        }
        Ok(Val::list(all))
    }

    /// `buildList { add(1) }`
    pub(super) fn built(&mut self, value: Val, work: &Val) -> Result<Val, Leave> {
        self.call_on(work, Some(value.clone()), Args::of(vec![value.clone()]))?;
        Ok(value)
    }
}

fn add_up(items: &[Val]) -> Val {
    let first = Val::Int(0);
    items.iter().fold(first, |sum, item| {
        super::number::calculate("+", &sum, item).unwrap_or(sum)
    })
}

pub fn size_of(value: &Val) -> Option<usize> {
    match value {
        Val::List(all) | Val::Set(all) => Some(all.borrow().len()),
        Val::Map(all) => Some(all.borrow().len()),
        Val::Text(text) => Some(text.chars().count()),
        _ => None,
    }
}

pub fn list_member(on: &Val, name: &str, _scope: &Rc<Scope>) -> Option<Val> {
    let size = size_of(on);
    Some(match name {
        "size" | "length" => Val::Int(size? as i64),
        "lastIndex" => Val::Int(size? as i64 - 1),
        "indices" => range(Val::Int(0), Val::Int(size? as i64 - 1), 1),
        "keys" | "values" | "entries" => {
            let Val::Map(all) = on else {
                return None;
            };
            let all = all.borrow();
            let one = |(key, value): &(Val, Val)| match name {
                "keys" => key.clone(),
                "values" => value.clone(),
                _ => entry(key.clone(), value.clone()),
            };
            let found: Vec<Val> = all.iter().map(one).collect();
            if name == "keys" {
                Val::set(found)
            } else {
                Val::list(found)
            }
        }
        "first" | "last" if on.is_thing("Range") => on.part(if name == "first" {
            "start"
        } else {
            "endInclusive"
        })?,
        _ => return None,
    })
}

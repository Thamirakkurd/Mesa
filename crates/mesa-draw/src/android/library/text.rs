//! What Kotlin can do with texts.

use super::super::run::{Leave, Run};
use super::super::value::{Args, Val};
use super::number::{format, text_of};

/// The hash that Java gives a text. Apps choose colors by it.
fn hash(text: &str) -> i64 {
    let mut hash = 0_i32;
    for unit in text.encode_utf16() {
        hash = hash.wrapping_mul(31).wrapping_add(i32::from(unit));
    }
    i64::from(hash)
}

/// The part of a text between two letters.
fn part(text: &str, from: usize, to: usize) -> Val {
    let count = to.saturating_sub(from);
    Val::text(text.chars().skip(from).take(count).collect::<String>())
}

fn first_letter(text: &str, change: impl Fn(char) -> String) -> Val {
    let mut letters = text.chars();
    match letters.next() {
        Some(first) => Val::text(change(first) + letters.as_str()),
        None => Val::text(""),
    }
}

impl Run {
    pub(super) fn text_method(
        &mut self,
        text: &str,
        name: &str,
        args: &Args,
    ) -> Result<Option<Val>, Leave> {
        let first = args.first();
        let one = text_of(&first);
        let word = one.as_deref().unwrap_or("");
        let count = first.int().unwrap_or(0).max(0) as usize;
        let length = text.chars().count();
        let ignore = args.all.iter().any(|(name, value)| {
            (name.as_deref() == Some("ignoreCase") || args.len() == 2) && value.is_true()
        });
        // Where a word stands, in letters.
        let place = |at: Option<usize>| at.map_or(-1, |at| text[..at].chars().count() as i64);
        let same = |text: &str| {
            if ignore {
                text.to_lowercase()
            } else {
                text.to_owned()
            }
        };
        if first.is_thing("Regex") {
            let turned = match name {
                "contains" => "containsMatchIn",
                name => name,
            };
            let mut values = args.values();
            values[0] = Val::text(text);
            return self.pattern_method(&first, turned, &Args::of(values));
        }
        let bool = |b: bool| Ok(Some(Val::Bool(b)));
        let texts = |all: Vec<&str>| Val::list(all.into_iter().map(Val::text).collect());
        Ok(Some(match (name, args.len()) {
            ("isEmpty" | "isNullOrEmpty", 0) => return bool(text.is_empty()),
            ("isNotEmpty", 0) => return bool(!text.is_empty()),
            ("isBlank" | "isNullOrBlank", 0) => return bool(text.trim().is_empty()),
            ("isNotBlank", 0) => return bool(!text.trim().is_empty()),
            ("contains", 1 | 2) => return bool(same(text).contains(&same(word))),
            ("startsWith", 1 | 2) => return bool(same(text).starts_with(&same(word))),
            ("endsWith", 1 | 2) => return bool(same(text).ends_with(&same(word))),
            ("equals", 1 | 2) => return bool(one.is_some() && same(text) == same(word)),
            ("contentEquals", 1) => return bool(text == word),
            ("trim" | "strip", 0) => Val::text(text.trim()),
            ("trimStart", 0) => Val::text(text.trim_start()),
            ("trimEnd", 0) => Val::text(text.trim_end()),
            ("trim" | "trimEnd" | "trimStart", 1) if one.is_some() => {
                let signs: Vec<char> = word.chars().collect();
                Val::text(match name {
                    "trim" => text.trim_matches(&signs[..]),
                    "trimEnd" => text.trim_end_matches(&signs[..]),
                    _ => text.trim_start_matches(&signs[..]),
                })
            }
            ("uppercase" | "toUpperCase", _) => Val::text(text.to_uppercase()),
            ("lowercase" | "toLowerCase", _) => Val::text(text.to_lowercase()),
            ("capitalize", _) => first_letter(text, |c| c.to_uppercase().collect()),
            ("decapitalize", _) => first_letter(text, |c| c.to_lowercase().collect()),
            ("replaceFirstChar", 1) => {
                let Some(letter) = text.chars().next() else {
                    return Ok(Some(Val::text("")));
                };
                let new = self.call(&first, Args::of(vec![Val::Char(letter)]))?;
                first_letter(text, |_| new.shown())
            }
            ("replace", 2 | 3) => {
                let new = text_of(&args.at(1));
                match (&one, new) {
                    (Some(_), Some(new)) if !word.is_empty() => Val::text(text.replace(word, &new)),
                    _ => Val::text(text),
                }
            }
            ("split", _) => {
                let words: Vec<String> = args
                    .all
                    .iter()
                    .filter(|(name, _)| name.is_none())
                    .filter_map(|(_, value)| text_of(value))
                    .map(|word| word.to_string())
                    .collect();
                if words.is_empty() || words.iter().any(String::is_empty) {
                    return Ok(Some(texts(text.split_whitespace().collect())));
                }
                let limit = args
                    .all
                    .iter()
                    .find(|(name, _)| name.as_deref() == Some("limit"));
                let limit = limit.and_then(|(_, limit)| limit.int()).unwrap_or(0);
                if let (true, [word]) = (limit > 0, &words[..]) {
                    return Ok(Some(texts(text.splitn(limit as usize, word).collect())));
                }
                let mut parts = vec![text];
                for word in &words {
                    parts = parts.iter().flat_map(|part| part.split(&**word)).collect();
                }
                texts(parts)
            }
            ("lines" | "lineSequence", 0) => texts(text.lines().collect()),
            ("substring" | "subSequence", 1) if first.int().is_some() => part(text, count, length),
            ("substring" | "subSequence", 2) => {
                part(text, count, args.at(1).int().unwrap_or(0).max(0) as usize)
            }
            ("take", 1) => part(text, 0, count),
            ("drop", 1) => part(text, count, length),
            ("takeLast", 1) => part(text, length.saturating_sub(count), length),
            ("dropLast", 1) => part(text, 0, length.saturating_sub(count)),
            ("substringBefore", _) => {
                let or = args.len() == 2;
                match text.find(word) {
                    Some(at) => Val::text(&text[..at]),
                    None if or => args.at(1),
                    None => Val::text(text),
                }
            }
            ("substringAfter", _) => match text.find(word) {
                Some(at) => Val::text(&text[at + word.len()..]),
                None if args.len() == 2 => args.at(1),
                None => Val::text(text),
            },
            ("substringBeforeLast", _) => match text.rfind(word) {
                Some(at) => Val::text(&text[..at]),
                None if args.len() == 2 => args.at(1),
                None => Val::text(text),
            },
            ("substringAfterLast", _) => match text.rfind(word) {
                Some(at) => Val::text(&text[at + word.len()..]),
                None if args.len() == 2 => args.at(1),
                None => Val::text(text),
            },
            ("removePrefix", 1) => Val::text(text.strip_prefix(word).unwrap_or(text)),
            ("removeSuffix", 1) => Val::text(text.strip_suffix(word).unwrap_or(text)),
            ("removeSurrounding", 1) => {
                let inside = text.strip_prefix(word).and_then(|t| t.strip_suffix(word));
                Val::text(inside.unwrap_or(text))
            }
            ("indexOf", _) if one.is_some() => Val::Int(place(text.find(word))),
            ("lastIndexOf", _) if one.is_some() => Val::Int(place(text.rfind(word))),
            ("padStart" | "padEnd", _) => {
                let with = text_of(&args.at(1)).unwrap_or_else(|| " ".into());
                let more = with.repeat(count.saturating_sub(length));
                if name == "padStart" {
                    Val::text(more + text)
                } else {
                    Val::text(text.to_owned() + &more)
                }
            }
            ("repeat", 1) => Val::text(text.repeat(count.min(1000))),
            ("reversed", 0) => Val::text(text.chars().rev().collect::<String>()),
            ("format" | "formatted", _) => {
                // `"%02d".format(Locale.US, minutes)`
                let of_place = |one: &Val| matches!(one, Val::Lib(path) if path.contains("Locale"));
                let mut all = args.values();
                if all.first().is_some_and(of_place) {
                    all.remove(0);
                }
                Val::text(format(text, &all))
            }
            ("toInt" | "toLong" | "toShort", _) => {
                Val::Int(text.trim().parse().unwrap_or_default())
            }
            ("toIntOrNull" | "toLongOrNull", 0) => text.trim().parse().map_or(Val::Null, Val::Int),
            ("toIntOrNull" | "toLongOrNull", 1) => {
                let base = first.int().unwrap_or(10).clamp(2, 36) as u32;
                i64::from_str_radix(text, base).map_or(Val::Null, Val::Int)
            }
            ("toFloat" | "toDouble", 0) => Val::Float(text.trim().parse().unwrap_or_default()),
            ("toFloatOrNull" | "toDoubleOrNull", 0) => {
                text.trim().parse().map_or(Val::Null, Val::Float)
            }
            ("toBoolean" | "toBooleanStrict" | "toBooleanStrictOrNull", 0) => {
                Val::Bool(text.eq_ignore_ascii_case("true"))
            }
            ("toString" | "trimIndent" | "trimMargin" | "orEmpty" | "intern" | "asString", 0) => {
                Val::text(match name {
                    "trimIndent" | "trimMargin" => return Ok(Some(without_indent(text))),
                    _ => text,
                })
            }
            ("ifEmpty", 1) if text.is_empty() => {
                return self.call(&first, Args::default()).map(Some)
            }
            ("ifBlank", 1) if text.trim().is_empty() => {
                return self.call(&first, Args::default()).map(Some)
            }
            ("ifEmpty" | "ifBlank", 1) => Val::text(text),
            ("hashCode", 0) => Val::Int(hash(text)),
            ("compareTo", _) => Val::Int(same(text).cmp(&same(word)) as i64),
            ("plus", 1) => {
                let more = self.written(&first);
                Val::text(text.to_owned() + &more)
            }
            ("get", 1) => text.chars().nth(count).map_or(Val::Null, Val::Char),
            ("codePointAt", 1) => {
                let found = text.chars().nth(count);
                found.map_or(Val::Int(0), |c| Val::Int(i64::from(u32::from(c))))
            }
            ("toUri" | "encodeUtf8" | "decodeURLPart", 0) => Val::text(text),
            ("toRegex", _) => Val::thing(
                "Regex",
                vec![("pattern", Val::text(text)), ("option", first)],
            ),
            ("toColorInt", 0) => {
                let color = super::super::color::Color::from_hex(text);
                color.map_or(Val::Int(0), |color| Val::Int(color.argb()))
            }
            // Everything else works letter by letter.
            ("filter" | "filterNot" | "takeWhile" | "dropWhile" | "takeLastWhile", 1) => {
                let letters = Val::text(text).items().unwrap_or_default();
                let on = Val::list(letters.clone());
                let found = self.list_method(&on, letters, name, args)?;
                let found = found.and_then(|found| found.items()).unwrap_or_default();
                Val::text(found.iter().map(Val::shown).collect::<String>())
            }
            _ => {
                let letters = Val::text(text).items().unwrap_or_default();
                let on = Val::list(letters.clone());
                return self.list_method(&on, letters, name, args);
            }
        }))
    }
}

fn without_indent(text: &str) -> Val {
    let lines: Vec<&str> = text.lines().collect();
    let full = lines.iter().filter(|line| !line.trim().is_empty());
    let indent = full.map(|line| line.len() - line.trim_start().len()).min();
    let indent = indent.unwrap_or(0);
    let cut = |line: &&str| {
        let line = line.get(indent..).unwrap_or("");
        line.strip_prefix('|').unwrap_or(line).to_owned()
    };
    let mut all: Vec<String> = lines.iter().map(cut).collect();
    if all.first().is_some_and(|line| line.trim().is_empty()) {
        all.remove(0);
    }
    if all.last().is_some_and(|line| line.trim().is_empty()) {
        all.pop();
    }
    Val::text(all.join("\n"))
}

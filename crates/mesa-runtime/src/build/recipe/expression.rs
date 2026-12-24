//! The small language between `${{` and `}}` in a GitHub recipe, with GitHub's own rules: text
//! is compared without regard to upper case, and what is not there is null.

use std::cmp::Ordering;

use serde_json::{Map, Value};

/// What a recipe can ask for while it runs.
pub trait Scope {
    /// Everything that has a name: `github`, `env`, `steps` and so on.
    fn names(&self) -> &Value;
    /// Whether all steps before this one went well.
    fn is_well(&self) -> bool;
    /// `hashFiles`: one number for the content of many files.
    fn hash_files(&self, patterns: &[String]) -> String;
}

/// A text with all its `${{ … }}` filled in.
pub fn fill(text: &str, scope: &dyn Scope) -> Result<String, String> {
    let mut filled = String::new();
    for part in parts(text)? {
        match part {
            Part::Text(text) => filled.push_str(text),
            Part::Question(question) => filled.push_str(&to_text(&answer(question, scope)?)),
        }
    }
    Ok(filled)
}

/// Whether the `if:` of a job or a step holds. Without a word about it, it only holds as long
/// as all went well.
pub fn holds(condition: &str, scope: &dyn Scope) -> Result<bool, String> {
    let condition = condition.trim();
    let question = match parts(condition)?.as_slice() {
        [Part::Question(question)] => (*question).to_owned(),
        [] => return Ok(scope.is_well()),
        [Part::Text(text)] => (*text).to_owned(),
        // Text beside a question: GitHub takes it as a text, which is always true.
        _ => return Ok(scope.is_well() && !fill(condition, scope)?.is_empty()),
    };
    let words = words(&question)?;
    let asks_itself = words.windows(2).any(|pair| {
        matches!(pair, [Word::Name(name), Word::Sign("(")]
            if ["always", "success", "failure", "cancelled"].iter().any(|one| name.eq_ignore_ascii_case(one)))
    });
    Ok((asks_itself || scope.is_well()) && is_true(&answer(&question, scope)?))
}

/// How a value reads inside of a text.
pub fn to_text(value: &Value) -> String {
    match value {
        Value::Null => String::new(),
        Value::Bool(yes) => yes.to_string(),
        Value::Number(_) => {
            let number = value.as_f64().unwrap_or(0.0);
            // Numbers have no ".0" at their end.
            format!("{number}")
        }
        Value::String(text) => text.clone(),
        Value::Array(_) => "Array".to_owned(),
        Value::Object(_) => "Object".to_owned(),
    }
}

enum Part<'a> {
    Text(&'a str),
    Question(&'a str),
}

fn parts(text: &str) -> Result<Vec<Part<'_>>, String> {
    let mut parts = Vec::new();
    let mut rest = text;
    while let Some(start) = rest.find("${{") {
        if start > 0 {
            parts.push(Part::Text(&rest[..start]));
        }
        let inside = &rest[start + 3..];
        // Two brackets may also stand in a text: 'a }} b'.
        let mut is_quoted = false;
        let end = inside.char_indices().find(|&(at, letter)| {
            if letter == '\'' {
                is_quoted = !is_quoted;
            }
            !is_quoted && inside[at..].starts_with("}}")
        });
        let (end, _) = end.ok_or_else(|| format!("\"}}}}\" is missing in: {text}"))?;
        parts.push(Part::Question(&inside[..end]));
        rest = &inside[end + 2..];
    }
    if !rest.is_empty() {
        parts.push(Part::Text(rest));
    }
    Ok(parts)
}

#[derive(Debug, Clone, PartialEq)]
enum Word {
    Name(String),
    Text(String),
    Number(f64),
    Sign(&'static str),
}

fn words(question: &str) -> Result<Vec<Word>, String> {
    // The longer signs come first.
    const SIGNS: [&str; 17] = [
        "==", "!=", "<=", ">=", "&&", "||", "<", ">", "!", "(", ")", "[", "]", ".", ",", "*", "-",
    ];
    let mut words = Vec::new();
    let mut rest = question.trim_start();
    while let Some(first) = rest.chars().next() {
        let mut taken = 0;
        if first == '\'' {
            let mut text = String::new();
            let mut letters = rest.char_indices().skip(1).peekable();
            loop {
                let Some((at, letter)) = letters.next() else {
                    return Err(format!("A quote is missing in: {question}"));
                };
                // Two quotes in a row stand for one.
                if letter == '\'' && letters.next_if(|(_, next)| *next == '\'').is_none() {
                    taken = at + 1;
                    break;
                }
                text.push(letter);
            }
            words.push(Word::Text(text));
        } else if first.is_ascii_digit()
            || (matches!(first, '-' | '+' | '.')
                && rest[1..].starts_with(|c: char| c.is_ascii_digit())
                && !matches!(words.last(), Some(Word::Name(_) | Word::Sign("]"))))
        {
            let is_part = |c: char| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '+');
            taken = rest.find(|c| !is_part(c)).unwrap_or(rest.len());
            words.push(Word::Number(number_in(&rest[..taken])));
        } else if first.is_ascii_alphabetic() || first == '_' {
            let is_part = |c: char| c.is_ascii_alphanumeric() || matches!(c, '_' | '-');
            taken = rest.find(|c| !is_part(c)).unwrap_or(rest.len());
            words.push(Word::Name(rest[..taken].to_owned()));
        } else if let Some(sign) = SIGNS.iter().find(|sign| rest.starts_with(**sign)) {
            taken = sign.len();
            words.push(Word::Sign(sign));
        }
        if taken == 0 {
            return Err(format!("\"{first}\" does not belong in: {question}"));
        }
        rest = rest[taken..].trim_start();
    }
    Ok(words)
}

/// A text as a number, or none at all.
fn number_in(text: &str) -> f64 {
    let text = text.trim();
    if text.is_empty() {
        return 0.0;
    }
    let of_base = |start: &str, base| {
        let digits = text.strip_prefix(start)?;
        i64::from_str_radix(digits, base).ok()
    };
    match of_base("0x", 16).or_else(|| of_base("0o", 8)) {
        Some(whole) => whole as f64,
        None => text.parse().unwrap_or(f64::NAN),
    }
}

fn answer(question: &str, scope: &dyn Scope) -> Result<Value, String> {
    let words = words(question)?;
    let mut reader = Reader {
        words: &words,
        at: 0,
        scope,
    };
    let value = reader.either()?;
    if reader.at < words.len() {
        return Err(format!("Mesa does not understand: {}", question.trim()));
    }
    Ok(value)
}

/// Reads a question from left to right. Each kind of sign has a function, and the ones that
/// bind less come first.
struct Reader<'a> {
    words: &'a [Word],
    at: usize,
    scope: &'a dyn Scope,
}

impl Reader<'_> {
    fn takes(&mut self, signs: &[&'static str]) -> Option<&'static str> {
        let Some(Word::Sign(sign)) = self.words.get(self.at) else {
            return None;
        };
        let found = signs.iter().find(|one| *one == sign)?;
        self.at += 1;
        Some(found)
    }

    fn needs(&mut self, sign: &'static str) -> Result<(), String> {
        let found = self.takes(&[sign]);
        found
            .map(|_| ())
            .ok_or_else(|| format!("\"{sign}\" is missing"))
    }

    fn either(&mut self) -> Result<Value, String> {
        let mut value = self.both()?;
        while self.takes(&["||"]).is_some() {
            let other = self.both()?;
            value = if is_true(&value) { value } else { other };
        }
        Ok(value)
    }

    fn both(&mut self) -> Result<Value, String> {
        let mut value = self.same()?;
        while self.takes(&["&&"]).is_some() {
            let other = self.same()?;
            value = if is_true(&value) { other } else { value };
        }
        Ok(value)
    }

    fn same(&mut self) -> Result<Value, String> {
        let mut value = self.larger()?;
        while let Some(sign) = self.takes(&["==", "!="]) {
            let other = self.larger()?;
            let is_same = compare(&value, &other) == Some(Ordering::Equal);
            value = Value::Bool(is_same == (sign == "=="));
        }
        Ok(value)
    }

    fn larger(&mut self) -> Result<Value, String> {
        let mut value = self.not()?;
        while let Some(sign) = self.takes(&["<=", ">=", "<", ">"]) {
            let order = compare(&value, &self.not()?);
            value = Value::Bool(match sign {
                "<" => order == Some(Ordering::Less),
                ">" => order == Some(Ordering::Greater),
                "<=" => matches!(order, Some(Ordering::Less | Ordering::Equal)),
                _ => matches!(order, Some(Ordering::Greater | Ordering::Equal)),
            });
        }
        Ok(value)
    }

    fn not(&mut self) -> Result<Value, String> {
        if self.takes(&["!"]).is_some() {
            return Ok(Value::Bool(!is_true(&self.not()?)));
        }
        let mut value = self.one()?;
        // `a.b`, `a['b']`, and `a.*.b` for the `b` of each of them.
        let mut is_each = false;
        loop {
            if self.takes(&["."]).is_some() {
                if self.takes(&["*"]).is_some() {
                    value = each_of(value);
                    is_each = true;
                    continue;
                }
                let Some(Word::Name(name)) = self.words.get(self.at) else {
                    return Err("A name is missing after a dot".to_owned());
                };
                self.at += 1;
                value = part_of(&value, &Value::String(name.clone()), is_each);
            } else if self.takes(&["["]).is_some() {
                if self.takes(&["*"]).is_some() {
                    value = each_of(value);
                    is_each = true;
                } else {
                    let name = self.either()?;
                    value = part_of(&value, &name, is_each);
                }
                self.needs("]")?;
            } else {
                return Ok(value);
            }
        }
    }

    fn one(&mut self) -> Result<Value, String> {
        if self.takes(&["("]).is_some() {
            let value = self.either()?;
            self.needs(")")?;
            return Ok(value);
        }
        let word = self.words.get(self.at).cloned();
        self.at += 1;
        match word {
            Some(Word::Text(text)) => Ok(Value::String(text)),
            Some(Word::Number(number)) => Ok(number_value(number)),
            Some(Word::Name(name)) if self.takes(&["("]).is_some() => {
                let mut given = Vec::new();
                while self.takes(&[")"]).is_none() {
                    if !given.is_empty() {
                        self.needs(",")?;
                    }
                    given.push(self.either()?);
                }
                call(&name, &given, self.scope)
            }
            Some(Word::Name(name)) => Ok(match name.as_str() {
                "true" => Value::Bool(true),
                "false" => Value::Bool(false),
                "null" => Value::Null,
                _ => part_of(self.scope.names(), &Value::String(name), false),
            }),
            _ => Err("Something is missing in a condition".to_owned()),
        }
    }
}

fn each_of(value: Value) -> Value {
    match value {
        Value::Object(all) => Value::Array(all.into_iter().map(|(_, one)| one).collect()),
        Value::Array(all) => Value::Array(all),
        _ => Value::Array(Vec::new()),
    }
}

fn part_of(value: &Value, name: &Value, is_each: bool) -> Value {
    let found = match value {
        Value::Array(all) if is_each => {
            let parts = all.iter().map(|one| part_of(one, name, false));
            return Value::Array(parts.filter(|part| !part.is_null()).collect());
        }
        Value::Array(all) => all.get(to_number(name) as usize),
        Value::Object(all) => {
            let name = to_text(name);
            let is_it = |known: &&String| known.eq_ignore_ascii_case(&name);
            all.get(&name)
                .or_else(|| all.get(all.keys().find(is_it)?.as_str()))
        }
        _ => None,
    };
    found.cloned().unwrap_or(Value::Null)
}

fn number_value(number: f64) -> Value {
    serde_json::Number::from_f64(number).map_or(Value::Null, Value::Number)
}

pub fn is_true(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(yes) => *yes,
        Value::Number(_) => to_number(value) != 0.0,
        Value::String(text) => !text.is_empty(),
        Value::Array(_) | Value::Object(_) => true,
    }
}

fn to_number(value: &Value) -> f64 {
    match value {
        Value::Null => 0.0,
        Value::Bool(yes) => f64::from(u8::from(*yes)),
        Value::Number(number) => number.as_f64().unwrap_or(f64::NAN),
        Value::String(text) => number_in(text),
        Value::Array(_) | Value::Object(_) => f64::NAN,
    }
}

fn compare(one: &Value, other: &Value) -> Option<Ordering> {
    if let (Value::String(one), Value::String(other)) = (one, other) {
        return Some(one.to_lowercase().cmp(&other.to_lowercase()));
    }
    to_number(one).partial_cmp(&to_number(other))
}

fn call(name: &str, given: &[Value], scope: &dyn Scope) -> Result<Value, String> {
    let one = |at: usize| given.get(at).unwrap_or(&Value::Null);
    let low = |at: usize| to_text(one(at)).to_lowercase();
    Ok(match name.to_ascii_lowercase().as_str() {
        "always" => Value::Bool(true),
        "success" => Value::Bool(scope.is_well()),
        "failure" => Value::Bool(!scope.is_well()),
        "cancelled" => Value::Bool(false),
        "contains" => Value::Bool(match one(0) {
            Value::Array(all) => all
                .iter()
                .any(|item| compare(item, one(1)) == Some(Ordering::Equal)),
            _ => low(0).contains(&low(1)),
        }),
        "startswith" => Value::Bool(low(0).starts_with(&low(1))),
        "endswith" => Value::Bool(low(0).ends_with(&low(1))),
        "format" => Value::String(format_text(&to_text(one(0)), &given[1.min(given.len())..])?),
        "join" => {
            let between = given.get(1).map_or(",".to_owned(), to_text);
            Value::String(match one(0) {
                Value::Array(all) => all.iter().map(to_text).collect::<Vec<_>>().join(&between),
                value => to_text(value),
            })
        }
        "tojson" => Value::String(serde_json::to_string_pretty(one(0)).unwrap_or_default()),
        "fromjson" => serde_json::from_str(&to_text(one(0)))
            .map_err(|err| format!("fromJSON could not read a text: {err}"))?,
        "hashfiles" => {
            let patterns = given.iter().map(to_text);
            let lines = patterns.flat_map(|all| all.lines().map(str::to_owned).collect::<Vec<_>>());
            Value::String(scope.hash_files(&lines.collect::<Vec<_>>()))
        }
        // Pairs of a condition and a value, and one value for all other cases.
        "case" => {
            let mut pairs = given.chunks_exact(2);
            let found = pairs.find(|pair| is_true(&pair[0])).map(|pair| &pair[1]);
            let other = if given.len() % 2 == 1 {
                given.last()
            } else {
                None
            };
            found.or(other).cloned().unwrap_or(Value::Null)
        }
        _ => return Err(format!("Mesa does not know {name}() in a recipe")),
    })
}

/// `{0}` stands for the first value, `{{` for a bracket.
fn format_text(text: &str, values: &[Value]) -> Result<String, String> {
    let mut made = String::new();
    let mut rest = text;
    while let Some(at) = rest.find(['{', '}']) {
        made.push_str(&rest[..at]);
        let bracket = &rest[at..=at];
        rest = &rest[at + 1..];
        if let Some(after) = rest.strip_prefix(bracket) {
            made.push_str(bracket);
            rest = after;
            continue;
        }
        let end = rest.find('}').unwrap_or(0);
        let value = rest[..end].parse().ok().and_then(|n: usize| values.get(n));
        made.push_str(&to_text(
            value.ok_or("format() asks for a value that is not there")?,
        ));
        rest = &rest[end + 1..];
    }
    made.push_str(rest);
    Ok(made)
}

/// `one` with everything of `other` in it, which wins.
pub fn join(one: &Map<String, Value>, other: &Map<String, Value>) -> Map<String, Value> {
    let both = one.iter().chain(other);
    both.map(|(name, value)| (name.clone(), value.clone()))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    struct Told {
        names: Value,
        is_well: bool,
    }

    impl Scope for Told {
        fn names(&self) -> &Value {
            &self.names
        }
        fn is_well(&self) -> bool {
            self.is_well
        }
        fn hash_files(&self, patterns: &[String]) -> String {
            patterns.join("+")
        }
    }

    fn told(is_well: bool) -> Told {
        let names = json!({
            "github": {"event_name": "push", "ref": "refs/heads/main", "repository": "me/Star"},
            "env": {"NDK": "28.2", "EMPTY": ""},
            "steps": {"cache-it": {"outputs": {"cache-hit": "true"}, "outcome": "success"}},
            "needs": {"web": {"outputs": {"up": "true"}}, "core": {"outputs": {}}},
            "matrix": {"abi": ["arm64-v8a", "x86_64"], "api": 29, "list": [{"n": 1}, {"n": 2}]},
        });
        Told { names, is_well }
    }

    fn filled(text: &str) -> String {
        fill(text, &told(true)).unwrap_or_else(|err| panic!("{text}: {err}"))
    }

    #[test]
    fn a_text_is_filled_with_what_has_a_name() {
        for (text, expected) in [
            ("plain", "plain"),
            ("ndk;${{ env.NDK }}!", "ndk;28.2!"),
            ("${{ env.nothing.at.all }}", ""),
            ("${{ steps.cache-it.outputs['cache-hit'] }}", "true"),
            ("${{ GitHub.Event_Name }}", "push"),
            ("${{ matrix.abi[1] }} ${{ matrix.api }}", "x86_64 29"),
            ("${{ join(matrix.list.*.n, '-') }}", "1-2"),
            ("${{ '}} it''s' }}", "}} it's"),
            ("${{ format('{0}{{}}{1}', 1.50, true) }}", "1.5{}true"),
            ("${{ env.EMPTY || 'other' }}", "other"),
            ("${{ github.ref == 'x' && 'yes' || 'no' }}", "no"),
            ("${{ hashFiles('a', '**/b') }}", "a+**/b"),
            ("${{ fromJSON('{\"a\":[3]}').a[0] }}", "3"),
            ("${{ case(false, 1, true, 2, 3) }}", "2"),
        ] {
            assert_eq!(filled(text), expected, "{text}");
        }
    }

    #[test]
    fn values_are_compared_as_github_does() {
        for (question, expected) in [
            ("'Main' == 'main'", true),
            ("null == ''", true),
            ("0 == false", true),
            ("'1' == 1", true),
            ("'a' == 0", false),
            ("'a' != 0", true),
            ("0xff > 254 && 1e3 >= 1000", true),
            ("!(1 < 2) || !''", true),
            ("contains(github.repository, 'STAR')", true),
            ("contains(matrix.abi, 'arm64-V8a')", true),
            ("startsWith(github.ref, 'refs/tags/')", false),
            ("endsWith(github.ref, '/main')", true),
        ] {
            let is = holds(question, &told(true)).unwrap_or_else(|err| panic!("{question}: {err}"));
            assert_eq!(is, expected, "{question}");
        }
    }

    #[test]
    fn after_a_mistake_only_those_go_on_that_say_so() {
        let holds = |condition: &str, is_well| holds(condition, &told(is_well)).expect(condition);
        assert!(holds("", true) && !holds("", false));
        assert!(holds("env.NDK == '28.2'", true) && !holds("env.NDK == '28.2'", false));
        assert!(holds("always()", false) && holds("${{ failure() }}", false));
        assert!(!holds("${{ failure() }}", true));
        assert!(holds(
            "!cancelled() && steps.cache-it.outcome == 'success'",
            false
        ));
        assert!(!holds("${{ needs.core.outputs.up == 'true' }}", true));
    }

    #[test]
    fn what_makes_no_sense_is_said() {
        for text in [
            "${{ a",
            "${{ 'a }}",
            "${{ (1 }}",
            "${{ secret() }}",
            "${{ 1 2 }}",
            "${{ # }}",
        ] {
            assert!(fill(text, &told(true)).is_err(), "{text}");
        }
    }
}

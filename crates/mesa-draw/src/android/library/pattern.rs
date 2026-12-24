//! Search patterns: `Regex("(\\d+)\\s*min").find(text)`.

use std::cell::Cell;

use super::super::run::{Leave, Run};
use super::super::value::{self, Args, Val};
use super::number::text_of;

/// How much one search may do. Some patterns would search for years otherwise.
const STEPS: u32 = 400_000;

#[derive(Debug, Clone)]
enum Node {
    Letter(char),
    Any,
    Set(Vec<Piece>, bool),
    Start,
    End,
    /// The edge of a word, or everywhere but there.
    Edge(bool),
    Seq(Vec<Node>),
    Or(Vec<Node>),
    /// What stands in brackets, and its number if it has one.
    Group(Box<Node>, Option<usize>),
    /// How often at least and at most, and whether as often as possible.
    Repeat(Box<Node>, usize, usize, bool),
    /// What stands before or after this place, or does not. For what is before: its length.
    Look(Box<Node>, Option<usize>, bool),
    Again(usize),
}

#[derive(Debug, Clone)]
enum Piece {
    Range(char, char),
    Digit(bool),
    Word(bool),
    Space(bool),
    Letter(bool),
    Upper,
    Lower,
    Mark,
    Set(Vec<Piece>, bool),
}

impl Piece {
    fn has(&self, c: char) -> bool {
        match self {
            Self::Range(from, to) => (*from..=*to).contains(&c),
            Self::Digit(yes) => c.is_ascii_digit() == *yes,
            Self::Word(yes) => is_word(c) == *yes,
            Self::Space(yes) => c.is_whitespace() == *yes,
            Self::Letter(yes) => c.is_alphabetic() == *yes,
            Self::Upper => c.is_uppercase(),
            Self::Lower => c.is_lowercase(),
            Self::Mark => c.is_ascii_punctuation(),
            Self::Set(pieces, not) => pieces.iter().any(|piece| piece.has(c)) != *not,
        }
    }
}

fn is_word(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

/// Where each pair of brackets matched.
type Places = Vec<Option<(usize, usize)>>;

pub struct Pattern {
    node: Node,
    groups: usize,
    names: Vec<(String, usize)>,
    ignores_case: bool,
    many_lines: bool,
    dot_is_all: bool,
}

struct Reader {
    signs: Vec<char>,
    at: usize,
    groups: usize,
    names: Vec<(String, usize)>,
    flags: String,
}

impl Reader {
    fn peek(&self) -> Option<char> {
        self.signs.get(self.at).copied()
    }

    fn next(&mut self) -> Option<char> {
        self.at += 1;
        self.signs.get(self.at - 1).copied()
    }

    fn eat(&mut self, word: &str) -> bool {
        let is_it = word
            .chars()
            .enumerate()
            .all(|(n, c)| self.signs.get(self.at + n) == Some(&c));
        if is_it {
            self.at += word.chars().count();
        }
        is_it
    }

    fn until(&mut self, end: char) -> Option<String> {
        let mut word = String::new();
        loop {
            match self.next()? {
                c if c == end => return Some(word),
                c => word.push(c),
            }
        }
    }

    fn either(&mut self) -> Option<Node> {
        let mut ways = vec![self.sequence()?];
        while self.eat("|") {
            ways.push(self.sequence()?);
        }
        Some(if ways.len() == 1 {
            ways.remove(0)
        } else {
            Node::Or(ways)
        })
    }

    fn sequence(&mut self) -> Option<Node> {
        let mut all = Vec::new();
        while let Some(c) = self.peek() {
            if matches!(c, '|' | ')') {
                break;
            }
            let one = self.one()?;
            all.push(self.repeated(one)?);
        }
        Some(Node::Seq(all))
    }

    fn repeated(&mut self, one: Node) -> Option<Node> {
        let (least, most) = match self.peek() {
            Some('*') => (0, usize::MAX),
            Some('+') => (1, usize::MAX),
            Some('?') => (0, 1),
            Some('{') => {
                self.at += 1;
                let inside = self.until('}')?;
                let (least, most) = inside.split_once(',').unwrap_or((&inside, &inside));
                self.at -= 1;
                (
                    least.parse().ok()?,
                    if most.is_empty() {
                        usize::MAX
                    } else {
                        most.parse().ok()?
                    },
                )
            }
            _ => return Some(one),
        };
        self.at += 1;
        let is_short = self.eat("?");
        if !is_short {
            self.eat("+");
        }
        Some(Node::Repeat(Box::new(one), least, most, !is_short))
    }

    fn one(&mut self) -> Option<Node> {
        Some(match self.next()? {
            '.' => Node::Any,
            '^' => Node::Start,
            '$' => Node::End,
            '[' => {
                let (pieces, not) = self.set()?;
                Node::Set(pieces, not)
            }
            '(' => return self.group(),
            '\\' => match self.next()? {
                'b' => Node::Edge(true),
                'B' => Node::Edge(false),
                'A' => Node::Start,
                'z' | 'Z' => Node::End,
                'Q' => {
                    let mut all = Vec::new();
                    while self.peek().is_some() && !self.eat("\\E") {
                        all.push(Node::Letter(self.next()?));
                    }
                    Node::Seq(all)
                }
                c @ '1'..='9' => Node::Again(c as usize - '0' as usize),
                c => match self.class(c)? {
                    Piece::Range(from, to) if from == to => Node::Letter(from),
                    piece => Node::Set(vec![piece], false),
                },
            },
            c => Node::Letter(c),
        })
    }

    /// What follows a `\`.
    fn class(&mut self, c: char) -> Option<Piece> {
        let sign = |c: char| Some(Piece::Range(c, c));
        match c {
            'd' | 'D' => Some(Piece::Digit(c == 'd')),
            'w' | 'W' => Some(Piece::Word(c == 'w')),
            's' | 'S' => Some(Piece::Space(c == 's')),
            'n' => sign('\n'),
            't' => sign('\t'),
            'r' => sign('\r'),
            'f' => sign('\u{c}'),
            'u' => {
                let code: String = (0..4).filter_map(|_| self.next()).collect();
                sign(char::from_u32(u32::from_str_radix(&code, 16).ok()?)?)
            }
            'p' | 'P' => {
                let name = if self.eat("{") {
                    self.until('}')?
                } else {
                    self.next()?.to_string()
                };
                Some(match name.as_str() {
                    "L" | "Alpha" | "IsAlphabetic" => Piece::Letter(c == 'p'),
                    "Lu" | "Upper" => Piece::Upper,
                    "Ll" | "Lower" => Piece::Lower,
                    "N" | "Nd" | "Digit" => Piece::Digit(c == 'p'),
                    "P" | "Punct" => Piece::Mark,
                    "Space" | "Z" | "Zs" => Piece::Space(c == 'p'),
                    _ => return None,
                })
            }
            c => sign(c),
        }
    }

    fn set(&mut self) -> Option<(Vec<Piece>, bool)> {
        let not = self.eat("^");
        let mut pieces = Vec::new();
        let mut is_first = true;
        loop {
            let c = self.next()?;
            let piece = match c {
                ']' if !is_first => return Some((pieces, not)),
                '[' => {
                    let (inside, not) = self.set()?;
                    Piece::Set(inside, not)
                }
                '\\' => {
                    let c = self.next()?;
                    self.class(c)?
                }
                c => Piece::Range(c, c),
            };
            is_first = false;
            let is_range = self.peek() == Some('-')
                && !matches!(self.signs.get(self.at + 1), None | Some(']' | '['));
            let Piece::Range(from, _) = piece else {
                pieces.push(piece);
                continue;
            };
            if !is_range {
                pieces.push(piece);
                continue;
            }
            self.at += 1;
            let to = match self.next()? {
                '\\' => {
                    let c = self.next()?;
                    self.class(c)?
                }
                c => Piece::Range(c, c),
            };
            let Piece::Range(to, _) = to else {
                return None;
            };
            pieces.push(Piece::Range(from, to));
        }
    }

    fn group(&mut self) -> Option<Node> {
        let mut number = None;
        let mut look = None;
        if self.eat("?") {
            if self.eat("=") || self.eat("!") {
                look = Some((false, self.signs[self.at - 1] == '='));
            } else if self.eat("<=") || self.eat("<!") {
                look = Some((true, self.signs[self.at - 1] == '='));
            } else if self.eat("<") {
                self.groups += 1;
                number = Some(self.groups);
                let name = self.until('>')?;
                self.names.push((name, self.groups));
            } else if !self.eat(":") && !self.eat(">") {
                // `(?i)`, or `(?i:…)`
                loop {
                    match self.next()? {
                        ')' => return Some(Node::Seq(Vec::new())),
                        ':' => break,
                        c => self.flags.push(c),
                    }
                }
            }
        } else {
            self.groups += 1;
            number = Some(self.groups);
        }
        let inside = self.either()?;
        if !self.eat(")") {
            return None;
        }
        let inside = Box::new(inside);
        Some(match look {
            Some((is_before, yes)) => {
                let long = if is_before {
                    Some(long(&inside)?)
                } else {
                    None
                };
                Node::Look(inside, long, yes)
            }
            None => Node::Group(inside, number),
        })
    }
}

/// How many letters a pattern always has.
fn long(node: &Node) -> Option<usize> {
    Some(match node {
        Node::Letter(_) | Node::Any | Node::Set(..) => 1,
        Node::Start | Node::End | Node::Edge(_) | Node::Look(..) => 0,
        Node::Seq(all) => all.iter().map(long).sum::<Option<usize>>()?,
        Node::Or(ways) => {
            let first = long(ways.first()?)?;
            ways.iter()
                .all(|way| long(way) == Some(first))
                .then_some(first)?
        }
        Node::Group(inside, _) => long(inside)?,
        Node::Repeat(one, least, most, _) if least == most => long(one)? * least,
        Node::Repeat(..) | Node::Again(_) => return None,
    })
}

struct Search<'a> {
    pattern: &'a Pattern,
    text: &'a [char],
    steps: Cell<u32>,
}

type Then<'a> = &'a mut dyn FnMut(usize, &mut Places) -> bool;

impl Search<'_> {
    fn same(&self, a: char, b: char) -> bool {
        a == b || self.pattern.ignores_case && a.to_lowercase().eq(b.to_lowercase())
    }

    /// Whether the pattern is only one letter, and it is this one.
    fn letter(&self, node: &Node, at: usize) -> Option<bool> {
        let c = self.text.get(at).copied();
        Some(match node {
            Node::Letter(wanted) => c.is_some_and(|c| self.same(*wanted, c)),
            Node::Any => c.is_some_and(|c| c != '\n' || self.pattern.dot_is_all),
            Node::Set(pieces, not) => c.is_some_and(|c| {
                let has = |c: char| pieces.iter().any(|piece| piece.has(c));
                let mut found = has(c);
                if self.pattern.ignores_case && !found {
                    found = c.to_lowercase().any(has) || c.to_uppercase().any(has);
                }
                found != *not
            }),
            _ => return None,
        })
    }

    fn go(&self, node: &Node, at: usize, places: &mut Places, then: Then) -> bool {
        self.steps.set(self.steps.get() + 1);
        if self.steps.get() > STEPS {
            return false;
        }
        if let Some(is_it) = self.letter(node, at) {
            return is_it && then(at + 1, places);
        }
        match node {
            Node::Start => {
                let is_line = self.pattern.many_lines && at > 0 && self.text[at - 1] == '\n';
                (at == 0 || is_line) && then(at, places)
            }
            Node::End => {
                let is_line = self.pattern.many_lines && self.text.get(at) == Some(&'\n');
                (at == self.text.len() || is_line) && then(at, places)
            }
            Node::Edge(yes) => {
                let is_word = |at: Option<usize>| {
                    at.and_then(|at| self.text.get(at))
                        .is_some_and(|c| is_word(*c))
                };
                let is_edge = is_word(at.checked_sub(1)) != is_word(Some(at));
                is_edge == *yes && then(at, places)
            }
            Node::Seq(all) => self.sequence(all, at, places, then),
            Node::Or(ways) => ways.iter().any(|way| {
                let before = places.clone();
                let found = self.go(way, at, places, then);
                if !found {
                    *places = before;
                }
                found
            }),
            Node::Group(inside, None) => self.go(inside, at, places, then),
            Node::Group(inside, Some(number)) => self.go(inside, at, places, &mut |end, places| {
                let before = places[*number].replace((at, end));
                let found = then(end, places);
                if !found {
                    places[*number] = before;
                }
                found
            }),
            Node::Repeat(one, least, most, is_long) => {
                if self.letter(one, at).is_some() {
                    return self.letters(one, (*least, *most, *is_long), at, places, then);
                }
                self.repeat(one, (*least, *most, *is_long), at, places, then)
            }
            Node::Look(inside, before, yes) => {
                let from = match before {
                    Some(long) if *long > at => return !yes && then(at, places),
                    Some(long) => at - long,
                    None => at,
                };
                let mut inner = places.clone();
                let found = self.go(inside, from, &mut inner, &mut |_, _| true);
                if found && *yes {
                    *places = inner;
                }
                found == *yes && then(at, places)
            }
            Node::Again(number) => {
                let Some((from, to)) = places.get(*number).copied().flatten() else {
                    return false;
                };
                let end = at + to - from;
                end <= self.text.len()
                    && (0..to - from).all(|n| self.same(self.text[from + n], self.text[at + n]))
                    && then(end, places)
            }
            Node::Letter(_) | Node::Any | Node::Set(..) => false,
        }
    }

    fn sequence(&self, all: &[Node], at: usize, places: &mut Places, then: Then) -> bool {
        match all.split_first() {
            None => then(at, places),
            Some((first, [])) => self.go(first, at, places, then),
            Some((first, rest)) => self.go(first, at, places, &mut |at, places| {
                self.sequence(rest, at, places, then)
            }),
        }
    }

    /// The same letter many times, which most patterns have.
    fn letters(
        &self,
        one: &Node,
        (least, most, is_long): (usize, usize, bool),
        at: usize,
        places: &mut Places,
        then: Then,
    ) -> bool {
        let is_one = |count: usize| self.letter(one, at + count) == Some(true);
        let mut count = 0;
        while count < least {
            if !is_one(count) {
                return false;
            }
            count += 1;
        }
        if !is_long {
            loop {
                if then(at + count, places) {
                    return true;
                }
                if count >= most || !is_one(count) {
                    return false;
                }
                count += 1;
            }
        }
        while count < most && is_one(count) {
            count += 1;
        }
        loop {
            if then(at + count, places) {
                return true;
            }
            if count == least || self.steps.get() > STEPS {
                return false;
            }
            self.steps.set(self.steps.get() + 1);
            count -= 1;
        }
    }

    fn repeat(
        &self,
        one: &Node,
        (least, most, is_long): (usize, usize, bool),
        at: usize,
        places: &mut Places,
        then: Then,
    ) -> bool {
        let more = |places: &mut Places, then: Then| {
            most > 0
                && self.go(one, at, places, &mut |next, places| {
                    // Something empty could be there without end.
                    let less = (least.saturating_sub(1), most.saturating_sub(1), is_long);
                    (next > at || least > 0) && self.repeat(one, less, next, places, then)
                })
        };
        let is_enough = least == 0;
        if is_enough && !is_long {
            return then(at, places) || more(places, then);
        }
        more(places, then) || is_enough && then(at, places)
    }
}

impl Pattern {
    /// `None`: nobody here can read it.
    pub fn read(pattern: &str, options: &str) -> Option<Self> {
        let mut reader = Reader {
            signs: pattern.chars().collect(),
            at: 0,
            groups: 0,
            names: Vec::new(),
            flags: String::new(),
        };
        let node = reader.either()?;
        if reader.at < reader.signs.len() {
            return None;
        }
        let has =
            |flag: char, option: &str| reader.flags.contains(flag) || options.contains(option);
        Some(Self {
            ignores_case: has('i', "IGNORE_CASE"),
            many_lines: has('m', "MULTILINE"),
            dot_is_all: has('s', "DOT_MATCHES_ALL"),
            node,
            groups: reader.groups,
            names: reader.names,
        })
    }

    /// The first place from `from` on where it matches. The first of the places is all of it.
    fn find(&self, text: &[char], from: usize, is_all: bool) -> Option<Places> {
        let search = Search {
            pattern: self,
            text,
            steps: Cell::new(0),
        };
        let starts = if is_all {
            from..from + 1
        } else {
            from..text.len() + 1
        };
        for start in starts {
            let mut places = vec![None; self.groups + 1];
            let mut end = 0;
            let found = search.go(&self.node, start, &mut places, &mut |at, _| {
                end = at;
                !is_all || at == text.len()
            });
            if found {
                places[0] = Some((start, end));
                return Some(places);
            }
        }
        None
    }

    fn all(&self, text: &[char]) -> Vec<Places> {
        let mut all = Vec::new();
        let mut from = 0;
        while let Some(places) = (from <= text.len())
            .then(|| self.find(text, from, false))
            .flatten()
        {
            let (start, end) = places[0].unwrap_or((from, from));
            from = end.max(start + 1);
            all.push(places);
        }
        all
    }
}

fn piece(text: &[char], place: Option<(usize, usize)>) -> Val {
    place.map_or(Val::Null, |(from, to)| {
        Val::text(text[from..to].iter().collect::<String>())
    })
}

fn range(place: Option<(usize, usize)>) -> Val {
    let (from, to) = place.unwrap_or((0, 0));
    value::range(Val::Int(from as i64), Val::Int(to as i64 - 1), 1)
}

fn group(text: &[char], place: Option<(usize, usize)>) -> Val {
    if place.is_none() {
        return Val::Null;
    }
    Val::thing(
        "MatchGroup",
        vec![("value", piece(text, place)), ("range", range(place))],
    )
}

/// `MatchResult`: what was found, and where.
fn found(pattern: &Pattern, text: &[char], places: &Places) -> Val {
    let words = places.iter().map(|place| match place {
        Some(_) => piece(text, *place),
        None => Val::text(""),
    });
    let words: Vec<Val> = words.collect();
    let parts = Val::list(words[1..].to_vec());
    let groups = places.iter().map(|place| group(text, *place)).collect();
    let mut fields = vec![
        ("value", piece(text, places[0])),
        ("range", range(places[0])),
        ("groupValues", Val::list(words)),
        ("groups", Val::list(groups)),
        ("destructured", parts),
    ];
    if !pattern.names.is_empty() {
        let named = pattern.names.iter();
        let named = named.map(|(name, at)| (Val::text(name), group(text, places[*at])));
        let named =
            named.chain((0..places.len()).map(|at| (Val::Int(at as i64), group(text, places[at]))));
        fields[3].1 = Val::map(named.collect());
    }
    Val::thing("MatchResult", fields)
}

/// `$1` and `${name}` in what comes instead.
fn filled(pattern: &Pattern, new: &str, text: &[char], places: &Places) -> String {
    let word = |at: usize| match places.get(at) {
        Some(Some((from, to))) => text[*from..*to].iter().collect(),
        _ => String::new(),
    };
    let mut all = String::new();
    let mut signs = new.chars().peekable();
    while let Some(c) = signs.next() {
        match (c, signs.peek()) {
            ('\\', Some(_)) => all.extend(signs.next()),
            ('$', Some(digit)) if digit.is_ascii_digit() => {
                all.push_str(&word(*digit as usize - '0' as usize));
                signs.next();
            }
            ('$', Some('{')) => {
                signs.next();
                let name: String = signs.by_ref().take_while(|c| *c != '}').collect();
                let known = pattern.names.iter().find(|(known, _)| *known == name);
                all.push_str(&word(known.map_or(usize::MAX, |(_, at)| *at)));
            }
            _ => all.push(c),
        }
    }
    all
}

/// The pattern that a value stands for.
pub fn pattern_of(value: &Val) -> Option<Pattern> {
    if !value.is_thing("Regex") {
        return None;
    }
    let options = value.part("option").map(|option| match option.items() {
        Some(all) => all.iter().map(Val::shown).collect(),
        None => option.shown(),
    });
    let pattern = value
        .part("pattern")
        .map(|text| text.shown())
        .unwrap_or_default();
    Pattern::read(&pattern, &options.unwrap_or_default())
}

impl Run {
    pub(super) fn pattern_method(
        &mut self,
        on: &Val,
        name: &str,
        args: &Args,
    ) -> Result<Option<Val>, Leave> {
        let Some(pattern) = pattern_of(on) else {
            let what = on
                .part("pattern")
                .map(|text| text.shown())
                .unwrap_or_default();
            self.miss(&format!("pattern {what}"));
            return Ok(None);
        };
        let text = args.first();
        let text = text_of(&text).unwrap_or_else(|| self.written(&text).into());
        let signs: Vec<char> = text.chars().collect();
        let result = |places: Option<Places>| {
            places.map_or(Val::Null, |places| found(&pattern, &signs, &places))
        };
        Ok(Some(match name {
            "find" => {
                let from = args.at(1).int().unwrap_or(0).max(0) as usize;
                result(pattern.find(&signs, from.min(signs.len()), false))
            }
            "findAll" => {
                let all = pattern.all(&signs);
                Val::list(
                    all.iter()
                        .map(|places| found(&pattern, &signs, places))
                        .collect(),
                )
            }
            "matchEntire" => result(pattern.find(&signs, 0, true)),
            "matches" => Val::Bool(pattern.find(&signs, 0, true).is_some()),
            "containsMatchIn" => Val::Bool(pattern.find(&signs, 0, false).is_some()),
            "split" => {
                let limit = args.at(1).int().unwrap_or(0).max(0) as usize;
                let mut parts = Vec::new();
                let mut from = 0;
                for places in pattern.all(&signs) {
                    let (start, end) = places[0].unwrap_or((0, 0));
                    if limit > 0 && parts.len() + 1 >= limit || start == end {
                        continue;
                    }
                    parts.push(piece(&signs, Some((from, start))));
                    from = end;
                }
                parts.push(piece(&signs, Some((from, signs.len()))));
                Val::list(parts)
            }
            "replace" | "replaceFirst" => {
                let mut new = String::new();
                let mut from = 0;
                let count = if name == "replace" { usize::MAX } else { 1 };
                for places in pattern.all(&signs).iter().take(count) {
                    let (start, end) = places[0].unwrap_or((0, 0));
                    new.extend(&signs[from..start]);
                    let work = args.at(1);
                    if work.is_function() {
                        let given = Args::of(vec![found(&pattern, &signs, places)]);
                        let word = self.call(&work, given)?;
                        new.push_str(&self.written(&word));
                    } else {
                        new.push_str(&filled(&pattern, &work.shown(), &signs, places));
                    }
                    from = end;
                }
                new.extend(&signs[from..]);
                Val::text(new)
            }
            _ => return Ok(None),
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn all(pattern: &str, text: &str) -> Vec<String> {
        let pattern = Pattern::read(pattern, "").expect("a pattern");
        let text: Vec<char> = text.chars().collect();
        let all = pattern.all(&text);
        all.iter()
            .map(|places| piece(&text, places[0]).shown())
            .collect()
    }

    #[test]
    fn what_patterns_find() {
        assert_eq!(all(r"\d+", "10 of 250"), ["10", "250"]);
        assert_eq!(
            all(r"(@\w+)|(\*[\w]+\*)", "hi @ali and *bold*"),
            ["@ali", "*bold*"]
        );
        assert_eq!(
            all(r"<b>(.+?)</b>", "<b>a</b> <b>c</b>"),
            ["<b>a</b>", "<b>c</b>"]
        );
        assert_eq!(all(r"(?<=\$)\d+(?!\d*%)", "$45 $30%"), ["45"]);
        assert_eq!(all(r"(\w)\1", "hello moon"), ["ll", "oo"]);
        assert_eq!(
            all(r"(?i)season\s*(\d{1,2})", "SEASON 3 x Season12"),
            ["SEASON 3", "Season12"]
        );
        assert_eq!(all(r"[^a-c\s]+", "abc de"), ["de"]);
        assert_eq!(all("x*", "ab"), ["", "", ""]);
    }

    #[test]
    fn a_pattern_that_would_never_end() {
        assert_eq!(all(r"(a+)+$", &format!("{}b", "a".repeat(60))), [""; 0]);
    }

    #[test]
    fn new_words_with_parts_of_the_old_ones() {
        let pattern = Pattern::read(r"(\w+) (?<last>\w+)", "").expect("a pattern");
        let text: Vec<char> = "Ada Lovelace".chars().collect();
        let places = pattern.find(&text, 0, false).expect("a place");
        assert_eq!(
            filled(&pattern, "${last}, $1", &text, &places),
            "Lovelace, Ada"
        );
    }
}

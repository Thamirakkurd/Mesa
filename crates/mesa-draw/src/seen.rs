//! The code of what is on the screen.

use std::collections::{HashMap, HashSet};
use std::rc::Rc;

/// A function, as it stands in its file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Piece {
    /// The function.
    pub name: String,
    pub path: String,
    pub from: u32,
    pub to: u32,
    pub text: String,
}

/// A piece of code that was stepped over.
#[derive(Debug, Clone)]
pub struct Unclear {
    pub path: String,
    pub line: u32,
    pub why: String,
}

/// A function: its name, its first and its last line.
pub type Found = (Rc<str>, u32, u32);
/// When a function was found, and those of its lines that are seen.
type Drawn = (usize, Found, HashSet<u32>);

/// The functions that draw `places`, those that draw the most of it first.
pub fn functions<'a>(
    places: impl Iterator<Item = (&'a str, u32)>,
    find: impl Fn(&str, u32) -> Option<Found>,
) -> Vec<(String, Found)> {
    // By file and line: which one it was, and how many of its lines are seen.
    let mut lines: HashMap<(String, u32), Drawn> = HashMap::new();
    for (path, line) in places {
        let Some(function) = find(path, line) else {
            continue;
        };
        let nth = lines.len();
        let key = (path.to_owned(), function.1);
        let (_, _, seen) = lines.entry(key).or_insert((nth, function, HashSet::new()));
        seen.insert(line);
    }
    let mut all: Vec<_> = lines.into_iter().collect();
    all.sort_by_key(|(_, (nth, _, seen))| (std::cmp::Reverse(seen.len()), *nth));
    let named = all
        .into_iter()
        .map(|((path, _), (_, function, _))| (path, function));
    named.collect()
}

/// The lines `from` to `to` of a text.
pub fn lines(text: &str, from: u32, to: u32) -> String {
    let count = (to + 1).saturating_sub(from) as usize;
    let wanted = text
        .lines()
        .skip(from.saturating_sub(1) as usize)
        .take(count);
    wanted.collect::<Vec<_>>().join("\n")
}

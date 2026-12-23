//! The code of what is on the screen, so that nobody has to look for it.

use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use crate::ast::Function;

/// A piece of a file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Piece {
    /// The function, or the selector of a style.
    pub name: String,
    pub path: String,
    pub from: u32,
    pub to: u32,
    pub text: String,
}

/// When a function was found, and those of its lines that are seen.
type Drawn = (usize, Rc<Function>, HashSet<u32>);

/// The functions that draw `places`, those that draw the most of it first.
pub fn functions<'a>(
    places: impl Iterator<Item = (&'a str, u32)>,
    find: impl Fn(&str, u32) -> Option<Rc<Function>>,
) -> Vec<(String, Rc<Function>)> {
    // By file and line: which one it was, and how many of its lines are seen.
    let mut lines: HashMap<(String, u32), Drawn> = HashMap::new();
    for (path, line) in places {
        let Some(function) = find(path, line) else {
            continue;
        };
        let nth = lines.len();
        let key = (path.to_owned(), function.place.line);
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

/// One rule of a style sheet.
struct Rule {
    selector: String,
    from: u32,
    to: u32,
}

/// The rules of `styles` for things with `classes`, and the movements that they use.
pub fn rules(path: &str, styles: &str, classes: &HashSet<&str>) -> Vec<Piece> {
    let all = read_rules(styles);
    let piece = |rule: &Rule| Piece {
        name: rule.selector.clone(),
        path: path.to_owned(),
        from: rule.from,
        to: rule.to,
        text: lines(styles, rule.from, rule.to),
    };
    let fits = |rule: &&Rule| {
        !rule.selector.starts_with('@')
            && rule.selector.split(',').any(|part| {
                let mut names = class_names(part).peekable();
                names.peek().is_some() && names.all(|name| classes.contains(name))
            })
    };
    let found: Vec<Piece> = all.iter().filter(fits).map(piece).collect();
    let moves = all.iter().filter(|rule| {
        let name = rule.selector.strip_prefix("@keyframes ").map(str::trim);
        name.is_some_and(|name| found.iter().any(|one| one.text.contains(name)))
    });
    let moves: Vec<Piece> = moves.map(piece).collect();
    found.into_iter().chain(moves).collect()
}

/// `.row.on > .label` has `row`, `on` and `label`.
fn class_names(selector: &str) -> impl Iterator<Item = &str> {
    selector.split('.').skip(1).map(|part| {
        let end = part.find(|c: char| !(c.is_alphanumeric() || c == '-' || c == '_'));
        &part[..end.unwrap_or(part.len())]
    })
}

fn read_rules(styles: &str) -> Vec<Rule> {
    let mut all = Vec::new();
    let mut line = 1;
    let mut head = String::new();
    let mut head_line = 1;
    // The open rules: selector and first line.
    let mut open: Vec<(String, u32)> = Vec::new();
    let mut rest = styles.chars().peekable();
    while let Some(c) = rest.next() {
        match c {
            '\n' => {
                line += 1;
                head.push(' ');
            }
            '/' if rest.peek() == Some(&'*') => {
                let mut before = ' ';
                for c in rest.by_ref() {
                    line += u32::from(c == '\n');
                    if before == '*' && c == '/' {
                        break;
                    }
                    before = c;
                }
            }
            '{' => {
                open.push((head.trim().to_owned(), head_line));
                head.clear();
            }
            '}' => {
                head.clear();
                let Some((selector, from)) = open.pop() else {
                    continue;
                };
                // `@media` only stands around others.
                let around = selector.starts_with('@') && !selector.starts_with("@keyframes");
                let inside_move = open.iter().any(|(name, _)| name.starts_with("@keyframes"));
                if !around && !inside_move {
                    all.push(Rule {
                        selector,
                        from,
                        to: line,
                    });
                }
            }
            ';' => head.clear(),
            c => {
                if head.trim().is_empty() {
                    head.clear();
                    head_line = line;
                }
                head.push(c);
            }
        }
    }
    all
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_rules_of_what_is_seen() {
        let styles =
            "/* a\n b */\n.row { color: red; }\n.row.on,\n.other {\n  animation: turn 1s;\n}\n\
                      @media (x) {\n  .label { top: 0; }\n}\n.gone { top: 1px; }\n\
                      @keyframes turn { from { top: 0; } to { top: 1px; } }\n@keyframes no { }\n";
        let classes = ["row", "on", "label"].into_iter().collect();
        let found = rules("a.css", styles, &classes);
        let names: Vec<(&str, u32, u32)> = found
            .iter()
            .map(|one| (one.name.as_str(), one.from, one.to))
            .collect();
        assert_eq!(
            names,
            [
                (".row", 3, 3),
                (".row.on, .other", 4, 7),
                (".label", 9, 9),
                ("@keyframes turn", 12, 12),
            ]
        );
        assert!(found[1].text.ends_with("animation: turn 1s;\n}"));
    }
}

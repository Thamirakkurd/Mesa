//! Markdown as `pulldown_cmark` reads and writes it, for answers of a chat and the like. Only
//! what everyday texts use: headings, lists, code, bold, italics and links.

use std::rc::Rc;

use super::value::{Kind, Value};

fn variant(of: &str, name: &str, held: Vec<(&str, Value)>) -> Value {
    let kind = Kind {
        name: of.into(),
        home: u32::MAX,
    };
    let held: Vec<_> = held.into_iter().map(|(n, v)| (n.into(), v)).collect();
    Value::Variant(Rc::new(kind), name.into(), Rc::new(held.into()))
}

fn text(name: &str, words: &str) -> Value {
    variant("Event", name, vec![("0", Value::text(words))])
}

/// What begins and ends: its name, and what the beginning holds.
struct Events(Vec<Value>);

impl Events {
    fn start(&mut self, tag: &str, held: Vec<(&str, Value)>) {
        let tag = variant("Tag", tag, held);
        self.0.push(variant("Event", "Start", vec![("0", tag)]));
    }

    fn end(&mut self, tag: &str) {
        let tag = variant("TagEnd", tag, Vec::new());
        self.0.push(variant("Event", "End", vec![("0", tag)]));
    }

    fn within(&mut self, tag: &str, line: &str) {
        self.start(tag, Vec::new());
        self.words(line);
        self.end(tag);
    }

    /// The words of a line, with what is bold, code or a link in them.
    fn words(&mut self, line: &str) {
        let mut plain = 0;
        let mut at = 0;
        while at < line.len() {
            let rest = &line[at..];
            let found = [("**", "Strong"), ("*", "Emphasis"), ("`", "Code")]
                .into_iter()
                .find_map(|(mark, tag)| {
                    let inside = rest.strip_prefix(mark)?;
                    let end = inside.find(mark).filter(|end| *end > 0)?;
                    Some((tag, &inside[..end], end + 2 * mark.len()))
                });
            let link = || {
                let (words, after) = rest.strip_prefix('[')?.split_once("](")?;
                let (to, _) = after.split_once(')')?;
                Some((words, to, words.len() + to.len() + 4))
            };
            if let Some((tag, inside, long)) = found {
                self.plain(&line[plain..at]);
                match tag {
                    "Code" => self.0.push(text("Code", inside)),
                    _ => self.within(tag, inside),
                }
                at += long;
                plain = at;
            } else if let Some((words, to, long)) = link() {
                self.plain(&line[plain..at]);
                let none = || Value::text("");
                let held = vec![
                    ("link_type", Value::Unit),
                    ("dest_url", Value::text(to)),
                    ("title", none()),
                    ("id", none()),
                ];
                self.start("Link", held);
                self.plain(words);
                self.end("Link");
                at += long;
                plain = at;
            } else {
                at += rest.chars().next().map_or(1, char::len_utf8);
            }
        }
        self.plain(&line[plain..]);
    }

    fn plain(&mut self, words: &str) {
        if !words.is_empty() {
            self.0.push(text("Text", words));
        }
    }
}

/// The words after the mark of a list, and whether the list is numbered.
fn point(line: &str) -> Option<(bool, &str)> {
    let line = line.trim_start();
    if let Some(rest) = line.strip_prefix("- ").or(line.strip_prefix("* ")) {
        return Some((false, rest));
    }
    let (number, rest) = line.split_once(". ")?;
    number.parse::<u32>().ok().map(|_| (true, rest))
}

pub fn read(all: &str) -> Vec<Value> {
    let mut events = Events(Vec::new());
    let mut lines = all.lines().peekable();
    while let Some(line) = lines.next() {
        if let Some(fence) = line.trim_start().strip_prefix("```") {
            let kind = variant(
                "CodeBlockKind",
                "Fenced",
                vec![("0", Value::text(fence.trim()))],
            );
            events.start("CodeBlock", vec![("0", kind)]);
            for code in lines.by_ref() {
                if code.trim_start().starts_with("```") {
                    break;
                }
                events.0.push(text("Text", &format!("{code}\n")));
            }
            events.end("CodeBlock");
        } else if let Some((numbered, _)) = point(line) {
            let first = if numbered {
                Value::some(Value::Int(1))
            } else {
                Value::none()
            };
            events.start("List", vec![("0", first)]);
            let mut next = Some(line);
            while let Some((_, words)) = next.and_then(point) {
                events.within("Item", words);
                next = lines.next_if(|line| point(line).is_some());
            }
            events.end("List");
        } else if line.starts_with('#') {
            let level = line.chars().take_while(|c| *c == '#').count().min(6);
            let level_value = variant("HeadingLevel", &format!("H{level}"), Vec::new());
            events.start("Heading", vec![("level", level_value)]);
            events.words(line.trim_start_matches('#').trim());
            events.end("Heading");
        } else if line.trim() == "---" {
            events.0.push(variant("Event", "Rule", Vec::new()));
        } else if !line.trim().is_empty() {
            events.start("Paragraph", Vec::new());
            events.words(line);
            while let Some(line) = lines.next_if(|line| {
                let starts_other = line.starts_with(['#', '`']) || point(line).is_some();
                !line.trim().is_empty() && !starts_other
            }) {
                events.0.push(variant("Event", "SoftBreak", Vec::new()));
                events.words(line);
            }
            events.end("Paragraph");
        }
    }
    events.0
}

/// The page of `events`, as `push_html` writes it.
pub fn write(events: &[Value]) -> String {
    let mut page = String::new();
    let mut ends: Vec<&str> = Vec::new();
    for event in events {
        let Value::Variant(_, name, held) = event else {
            continue;
        };
        let held = held.borrow();
        let first = held.first().map(|(_, value)| value);
        let words = first.map(Value::shown).unwrap_or_default();
        match (&**name, first) {
            ("Text", _) => page.push_str(&super::node::escape(&words)),
            ("Html" | "InlineHtml", _) => page.push_str(&words),
            ("Code", _) => {
                page.push_str("<code>");
                page.push_str(&super::node::escape(&words));
                page.push_str("</code>");
            }
            ("SoftBreak", _) => page.push('\n'),
            ("HardBreak", _) => page.push_str("<br>"),
            ("Rule", _) => page.push_str("<hr>"),
            ("Start", Some(Value::Variant(_, tag, inside))) => {
                let inside = inside.borrow();
                let of = |name: &str| {
                    let found = inside.iter().find(|(field, _)| &**field == name);
                    found.map(|(_, value)| value)
                };
                let element = match &**tag {
                    "Strong" => "strong",
                    "Emphasis" => "em",
                    "Item" => "li",
                    "List" if of("0").is_some_and(|first| first.held().is_some()) => "ol",
                    "List" => "ul",
                    "CodeBlock" => "pre",
                    "Link" => "a",
                    "Heading" => match of("level").map(Value::shown).as_deref() {
                        Some("H1") => "h1",
                        Some("H2") => "h2",
                        Some("H3") => "h3",
                        _ => "h4",
                    },
                    _ => "p",
                };
                ends.push(element);
                page.push('<');
                page.push_str(element);
                if let Some(to) = of("dest_url") {
                    page.push_str(" href=\"");
                    page.push_str(&super::node::escape(&to.shown()));
                    page.push('"');
                }
                page.push('>');
            }
            ("End", _) => {
                if let Some(element) = ends.pop() {
                    page.push_str("</");
                    page.push_str(element);
                    page.push('>');
                }
            }
            _ => {}
        }
    }
    page
}

#[cfg(test)]
mod tests {
    use super::{read, write};

    #[test]
    fn everyday_markdown_becomes_a_page() {
        let page = write(&read("# Hi\nA **bold** `x < y` [site](https://a.b).\nMore\n\n- one\n- *two*\n\n1. first\n\n```rust\nfn a() {}\n```\n"));
        assert_eq!(
            page,
            "<h1>Hi</h1><p>A <strong>bold</strong> <code>x &lt; y</code> \
             <a href=\"https://a.b\">site</a>.\nMore</p><ul><li>one</li><li><em>two</em></li></ul>\
             <ol><li>first</li></ol><pre>fn a() {}\n</pre>"
        );
    }
}

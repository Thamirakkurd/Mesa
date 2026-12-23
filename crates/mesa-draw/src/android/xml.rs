//! Reads the XML files of Android apps.

use std::rc::Rc;

#[derive(Debug, Clone, Default)]
pub struct Tag {
    pub name: Rc<str>,
    /// Without the part before the colon: `android:id` is `id`.
    pub attributes: Vec<(Rc<str>, String)>,
    pub children: Vec<Tag>,
    /// The words right in it.
    pub text: String,
    pub line: u32,
}

impl Tag {
    pub fn get(&self, name: &str) -> Option<&str> {
        let found = self.attributes.iter().find(|(known, _)| **known == *name);
        found.map(|(_, value)| value.as_str())
    }

    /// All words in it, also those in other tags: `<b>so</b>`.
    pub fn words(&self) -> String {
        let mut all = self.text.clone();
        for child in &self.children {
            all.push_str(&child.words());
        }
        all
    }
}

fn resolved(text: &str) -> String {
    if !text.contains('&') {
        return text.to_owned();
    }
    let mut all = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find('&') {
        all.push_str(&rest[..at]);
        rest = &rest[at..];
        let Some(end) = rest.find(';').filter(|end| *end < 12) else {
            all.push('&');
            rest = &rest[1..];
            continue;
        };
        let name = &rest[1..end];
        let code = name.strip_prefix('#').and_then(|n| match n.strip_prefix('x') {
            Some(hex) => u32::from_str_radix(hex, 16).ok(),
            None => n.parse().ok(),
        });
        all.extend(match name {
            "amp" => Some('&'),
            "lt" => Some('<'),
            "gt" => Some('>'),
            "quot" => Some('"'),
            "apos" => Some('\''),
            _ => code.and_then(char::from_u32),
        });
        rest = &rest[end + 1..];
    }
    all.push_str(rest);
    all
}

/// The outermost tag of a file.
pub fn read(text: &str) -> Option<Tag> {
    let mut open: Vec<Tag> = vec![Tag::default()];
    let mut rest = text;
    let mut line = 1;
    let mut skip = |rest: &mut &str, count: usize| {
        line += rest[..count].matches('\n').count() as u32;
        *rest = &rest[count..];
        line
    };
    while let Some(at) = rest.find('<') {
        let words = resolved(&rest[..at]);
        open.last_mut()?.text.push_str(&words);
        let line = skip(&mut rest, at);
        if rest.starts_with("<!--") {
            let end = rest.find("-->").map_or(rest.len(), |end| end + 3);
            skip(&mut rest, end);
        } else if let Some(inside) = rest.strip_prefix("<![CDATA[") {
            let end = inside.find("]]>").unwrap_or(inside.len());
            open.last_mut()?.text.push_str(&inside[..end]);
            let end = (end + 12).min(rest.len());
            skip(&mut rest, end);
        } else if rest.starts_with("<?") || rest.starts_with("<!") {
            let end = rest.find('>').map_or(rest.len(), |end| end + 1);
            skip(&mut rest, end);
        } else if rest.starts_with("</") {
            let end = rest.find('>').map_or(rest.len(), |end| end + 1);
            skip(&mut rest, end);
            if open.len() > 1 {
                let done = open.pop()?;
                open.last_mut()?.children.push(done);
            }
        } else {
            let end = tag_end(rest);
            let inside = &rest[1..end];
            let is_closed = inside.ends_with('/');
            let tag = tag_of(inside.trim_end_matches('/'), line);
            let end = (end + 1).min(rest.len());
            skip(&mut rest, end);
            if is_closed {
                open.last_mut()?.children.push(tag);
            } else {
                open.push(tag);
            }
        }
    }
    while open.len() > 1 {
        let done = open.pop()?;
        open.last_mut()?.children.push(done);
    }
    let mut root = open.pop()?;
    (!root.children.is_empty()).then(|| root.children.swap_remove(0))
}

/// Where a tag ends. A `>` between quotes is not the end.
fn tag_end(text: &str) -> usize {
    let mut quote = None;
    for (at, c) in text.char_indices() {
        match (quote, c) {
            (None, '>') => return at,
            (None, '"' | '\'') => quote = Some(c),
            (Some(open), c) if c == open => quote = None,
            _ => {}
        }
    }
    text.len()
}

fn tag_of(text: &str, line: u32) -> Tag {
    let text = text.trim();
    let end = text.find(char::is_whitespace).unwrap_or(text.len());
    let mut tag = Tag {
        name: text[..end].into(),
        line,
        ..Tag::default()
    };
    let mut rest = text[end..].trim_start();
    while let Some(at) = rest.find('=') {
        let name = rest[..at].trim();
        let name = name.rsplit(':').next().unwrap_or(name);
        let value = rest[at + 1..].trim_start();
        let Some(quote) = value.chars().next().filter(|c| matches!(c, '"' | '\'')) else {
            break;
        };
        let inside = &value[1..];
        let end = inside.find(quote).unwrap_or(inside.len());
        tag.attributes.push((name.into(), resolved(&inside[..end])));
        rest = inside.get(end + 1..).unwrap_or("").trim_start();
    }
    tag
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tags_in_tags() {
        let text = "<?xml version=\"1.0\"?>\n<!-- a <b> -->\n<a x:id=\"1 > 0\"\n  b='&amp;'>\
                    hi <i>you</i><c/></a>";
        let root = read(text).expect("a tag");
        assert_eq!(&*root.name, "a");
        assert_eq!(root.get("id"), Some("1 > 0"));
        assert_eq!(root.get("b"), Some("&"));
        assert_eq!(root.words(), "hi you");
        assert_eq!(root.children.len(), 2);
        assert_eq!(root.line, 3);
    }
}

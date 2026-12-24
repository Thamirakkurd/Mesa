//! Letters: their kinds, and words of which each part looks different.

use std::fmt::Write;

use super::super::modifier::short;
use super::super::run::{set_part, Run};
use super::super::value::{Args, Val};
use super::{dp, drawable};
use crate::run::node::escape;

/// `Typeface.create("sans-serif-medium", Typeface.BOLD)`
pub fn typeface(args: &Args) -> Val {
    let first = args.first();
    let mut parts = match &first {
        Val::Text(_) => vec![("family", first.clone())],
        Val::Lib(path) => vec![("name", Val::Lib(path.clone()))],
        Val::Thing(thing) => {
            let fields = thing.fields.borrow();
            let known = ["family", "font", "name"];
            known
                .iter()
                .filter_map(|name| {
                    let found = fields.iter().find(|(known, _)| &**known == *name)?;
                    Some((*name, found.1.clone()))
                })
                .collect()
        }
        _ => Vec::new(),
    };
    // A third one says whether it is slanted; the second is then how bold it is.
    if args.len() > 2 {
        parts.push(("weight", args.at(1)));
        parts.push(("style", Val::Int(if args.at(2).is_true() { 2 } else { 0 })));
    } else {
        parts.push(("style", args.at(1)));
    }
    Val::thing("Typeface", parts)
}

/// `SpannableString("…")`, `ForegroundColorSpan(color)`
pub fn call(name: &str, args: &Args) -> Option<Val> {
    let first = args.first();
    Some(match name {
        "SpannableString" | "SpannableStringBuilder" => {
            let spans = first
                .part("spans")
                .and_then(|all| all.items())
                .unwrap_or_default();
            let text = match &first {
                Val::Null => Val::text(""),
                Val::Thing(_) => first.part("text").unwrap_or_else(|| Val::text("")),
                other => Val::text(other.shown()),
            };
            Val::thing(
                "Spannable",
                vec![("text", text), ("spans", Val::list(spans))],
            )
        }
        _ if name.ends_with("Span")
            && name.len() > 4
            && !args.values().iter().any(Val::is_function) =>
        {
            Val::thing(
                "Span",
                vec![
                    ("kind", Val::text(name)),
                    ("value", first),
                    ("more", args.at(1)),
                ],
            )
        }
        _ => return None,
    })
}

/// Words with simple tags: `<b>`, `<i>`, `<u>`, `<br>`. Everything else is left out.
pub fn from_html(text: &str) -> Val {
    let mut html = String::new();
    let mut plain = String::new();
    let mut rest = text;
    while let Some(at) = rest.find('<') {
        html.push_str(&rest[..at]);
        plain.push_str(&rest[..at]);
        let Some(end) = rest[at..].find('>') else {
            break;
        };
        let tag = &rest[at + 1..at + end];
        let is_end = tag.starts_with('/');
        let name = tag
            .trim_start_matches('/')
            .split([' ', '/'])
            .next()
            .unwrap_or("")
            .to_lowercase();
        match name.as_str() {
            "b" | "strong" | "i" | "em" | "u" | "s" | "sup" | "sub" | "big" | "small" => {
                let _ = write!(html, "<{}{name}>", if is_end { "/" } else { "" });
            }
            "br" => {
                html.push_str("<br>");
                plain.push('\n');
            }
            "p" | "div" | "li" if is_end => {
                html.push_str("<br>");
                plain.push('\n');
            }
            "li" => html.push_str("• "),
            _ => {}
        }
        rest = &rest[at + end + 1..];
    }
    html.push_str(rest);
    plain.push_str(rest);
    Val::thing(
        "Annotated",
        vec![("text", Val::text(plain)), ("html", Val::text(html))],
    )
}

impl Run {
    /// `append`, `setSpan` and the rest of what is done to such words.
    pub(crate) fn styled_method(&mut self, on: &Val, name: &str, args: &Args) -> Option<Val> {
        let Val::Thing(thing) = on else {
            return None;
        };
        let text = on
            .part("text")
            .map(|text| text.shown().to_string())
            .unwrap_or_default();
        let length = text.chars().count() as i64;
        let add = |span: Val, from: Val, to: Val| {
            if let Some(Val::List(all)) = on.part("spans") {
                all.borrow_mut().push(Val::list(vec![span, from, to]));
            }
        };
        Some(match name {
            "append" => {
                let first = args.first();
                let more = self.words_of(&first);
                let end = Val::Int(length + more.chars().count() as i64);
                // Words that have spans themselves keep them.
                for one in first
                    .part("spans")
                    .and_then(|all| all.items())
                    .unwrap_or_default()
                {
                    let Some(one) = one.items().filter(|one| one.len() == 3) else {
                        continue;
                    };
                    let moved = |at: &Val| Val::Int(at.int().unwrap_or(0) + length);
                    add(one[0].clone(), moved(&one[1]), moved(&one[2]));
                }
                set_part(thing, "text", Val::text(text + &more));
                if args.at(1).is_thing("Span") {
                    add(args.at(1), Val::Int(length), end);
                }
                on.clone()
            }
            "setSpan" => {
                add(args.first(), args.at(1), args.at(2));
                Val::Unit
            }
            "removeSpan" | "clearSpans" => Val::Unit,
            "bold" | "italic" | "underline" | "color" | "scale" | "backgroundColor"
            | "strikeThrough" | "inSpans" => {
                self.call_on(&args.last(), Some(on.clone()), Args::default())
                    .ok()?;
                let kind = match name {
                    "bold" | "italic" => "StyleSpan",
                    "underline" => "UnderlineSpan",
                    "strikeThrough" => "StrikethroughSpan",
                    "color" => "ForegroundColorSpan",
                    "backgroundColor" => "BackgroundColorSpan",
                    "scale" => "RelativeSizeSpan",
                    _ => "",
                };
                let value = match name {
                    "bold" => Val::Int(1),
                    "italic" => Val::Int(2),
                    _ => args.first(),
                };
                let span = if name == "inSpans" {
                    args.first()
                } else {
                    Val::thing("Span", vec![("kind", Val::text(kind)), ("value", value)])
                };
                let now = on
                    .part("text")
                    .map(|text| text.shown().chars().count())
                    .unwrap_or(0);
                add(span, Val::Int(length), Val::Int(now as i64));
                on.clone()
            }
            "toString" => Val::text(text),
            _ => return None,
        })
    }

    /// Words with spans as markup.
    pub(super) fn styled_html(&mut self, on: &Val) -> String {
        let text: Vec<char> = on
            .part("text")
            .map(|text| text.shown().chars().collect())
            .unwrap_or_default();
        let spans: Vec<(String, usize, usize)> = on
            .part("spans")
            .and_then(|all| all.items())
            .unwrap_or_default()
            .iter()
            .filter_map(|one| {
                let one = one.items().filter(|one| one.len() == 3)?;
                let at = |value: &Val| value.int().map(|n| (n.max(0) as usize).min(text.len()));
                Some((self.span_css(&one[0]), at(&one[1])?, at(&one[2])?))
            })
            .collect();
        let mut edges: Vec<usize> = spans
            .iter()
            .flat_map(|(_, from, to)| [*from, *to])
            .collect();
        edges.extend([0, text.len()]);
        edges.sort_unstable();
        edges.dedup();
        let mut html = String::new();
        for pair in edges.windows(2) {
            let words = escape(&text[pair[0]..pair[1]].iter().collect::<String>());
            let css = spans
                .iter()
                .filter(|(_, from, to)| *from <= pair[0] && *to >= pair[1]);
            let css: String = css.map(|(css, ..)| css.as_str()).collect();
            if css.is_empty() {
                html.push_str(&words);
            } else {
                let _ = write!(html, "<span style=\"{}\">{words}</span>", escape(&css));
            }
        }
        html
    }

    fn span_css(&mut self, span: &Val) -> String {
        let value = span.part("value").unwrap_or(Val::Null);
        let number = value.float().unwrap_or(1.0);
        match &*span.part("kind").unwrap_or(Val::Null).shown() {
            "StyleSpan" => {
                let style = value.int().unwrap_or(0);
                let bold = if style & 1 != 0 {
                    "font-weight:700;"
                } else {
                    ""
                };
                let slanted = if style & 2 != 0 {
                    "font-style:italic;"
                } else {
                    ""
                };
                format!("{bold}{slanted}")
            }
            "ForegroundColorSpan" => {
                let color = drawable::color_in(self, &value);
                color
                    .map(|color| format!("color:{};", color.css()))
                    .unwrap_or_default()
            }
            "BackgroundColorSpan" => {
                let color = drawable::color_in(self, &value);
                color
                    .map(|color| format!("background:{};", color.css()))
                    .unwrap_or_default()
            }
            "RelativeSizeSpan" => format!("font-size:{}em;", short(number)),
            "AbsoluteSizeSpan" => {
                let is_dp = span.part("more").is_some_and(|more| more.is_true());
                format!(
                    "font-size:{}px;",
                    short(if is_dp { number } else { dp(number) })
                )
            }
            "UnderlineSpan" => "text-decoration:underline;".to_owned(),
            "StrikethroughSpan" => "text-decoration:line-through;".to_owned(),
            "TypefaceSpan" => self.typeface_css(&typeface(&Args::of(vec![value]))),
            "SuperscriptSpan" => "vertical-align:super;".to_owned(),
            "SubscriptSpan" => "vertical-align:sub;".to_owned(),
            "URLSpan" => "text-decoration:underline;".to_owned(),
            _ => String::new(),
        }
    }

    /// A kind of letters as CSS.
    pub(super) fn typeface_css(&mut self, face: &Val) -> String {
        let mut css = String::new();
        let name = match face {
            Val::Lib(path) => path.rsplit('.').next().unwrap_or("").to_owned(),
            other => other
                .part("name")
                .map(|name| name.word().to_owned())
                .unwrap_or_default(),
        };
        let family = face
            .part("family")
            .map(|family| family.shown().to_string())
            .unwrap_or_default();
        let weight = face.part("weight").and_then(|weight| weight.int());
        let style = face
            .part("style")
            .and_then(|style| style.int())
            .unwrap_or(0);
        let weight = weight.or(match family.as_str() {
            "sans-serif-thin" => Some(100),
            "sans-serif-light" => Some(300),
            "sans-serif-medium" => Some(500),
            "sans-serif-black" => Some(900),
            _ if name == "DEFAULT_BOLD" => Some(700),
            _ => None,
        });
        // Bold letters of a kind that is bold already are bolder still.
        let weight = match (weight, style & 1 != 0) {
            (Some(weight), true) => Some(weight.max(700)),
            (None, true) => Some(700),
            (weight, false) => weight,
        };
        if let Some(weight) = weight {
            let _ = write!(css, "font-weight:{weight};");
        }
        if style & 2 != 0 {
            css.push_str("font-style:italic;");
        }
        let kind = match (family.as_str(), name.as_str()) {
            ("serif", _) | (_, "SERIF") => "serif",
            ("monospace" | "sans-serif-monospace", _) | (_, "MONOSPACE") => "monospace",
            ("sans-serif-condensed", _) => "'Roboto Condensed',sans-serif",
            ("cursive", _) => "cursive",
            _ => "",
        };
        if !kind.is_empty() {
            let _ = write!(css, "font-family:{kind};");
        }
        if let Some(font) = face.part("font") {
            let made = Val::thing("Font", vec![("resId", font)]);
            if let Some(family) = self.family_of(&made) {
                let _ = write!(css, "font-family:{family};");
            }
        }
        css
    }
}

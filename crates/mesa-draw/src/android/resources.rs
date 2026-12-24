//! What stands in the `res` folders of an app: words, colors, sizes and drawings.

use std::cell::RefCell;
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use super::color::Color;
use super::xml::{self, Tag};
use crate::look;

/// A kind and a name.
type Key = (String, String);
/// By name: the style that each one builds on, and what it says itself.
type Styles = HashMap<String, (Option<String>, Vec<(String, String)>)>;

#[derive(Default)]
pub struct Resources {
    /// By kind and name, the plain ones and those for the dark.
    values: HashMap<Key, String>,
    dark: HashMap<Key, String>,
    lists: HashMap<String, Vec<String>>,
    plurals: HashMap<String, Vec<(String, String)>>,
    /// Files by kind and name.
    files: HashMap<Key, PathBuf>,
    styles: Styles,
    dark_styles: Styles,
    /// Files that were read already.
    tags: RefCell<HashMap<Key, Option<Rc<Tag>>>>,
    /// What was made from files already.
    made: RefCell<HashMap<String, Option<Rc<Drawing>>>>,
    pub version: String,
    /// The name of the theme of the app.
    pub theme: Option<String>,
}

/// A picture of the app.
pub enum Drawing {
    /// The inside of an `svg` element, and how wide and high it is.
    Lines(String, f64, f64),
    /// A picture as an address.
    Picture(String),
}

/// `Theme.App` for `@style/Theme.App`, `colorPrimary` for `android:colorPrimary`.
fn bare(name: &str) -> &str {
    name.rsplit(['/', ':']).next().unwrap_or(name)
}

/// The words of a text in a resource file: escapes are resolved, quotes and extra spaces gone.
pub fn plain(text: &str) -> String {
    let text = text.trim();
    let quoted = text.len() > 1 && text.starts_with('"') && text.ends_with('"');
    let text = if quoted {
        text[1..text.len() - 1].to_owned()
    } else {
        text.split_whitespace().collect::<Vec<_>>().join(" ")
    };
    let mut all = String::with_capacity(text.len());
    let mut letters = text.chars();
    while let Some(c) = letters.next() {
        if c != '\\' {
            all.push(c);
            continue;
        }
        match letters.next() {
            Some('n') => all.push('\n'),
            Some('t') => all.push('\t'),
            Some('u') => {
                let hex: String = letters.by_ref().take(4).collect();
                let c = u32::from_str_radix(&hex, 16).ok().and_then(char::from_u32);
                all.extend(c);
            }
            Some(other) => all.push(other),
            None => {}
        }
    }
    all
}

impl Resources {
    /// `folders` are the `res` folders, that of the app itself first.
    pub fn read(folders: &[PathBuf]) -> Self {
        let mut all = Self::default();
        for folder in folders {
            let Ok(entries) = fs::read_dir(folder) else {
                continue;
            };
            let mut parts: Vec<PathBuf> = entries.flatten().map(|entry| entry.path()).collect();
            // The sharpest pictures come first, and `drawable` before `drawable-v24`.
            parts.sort_by_key(|path| rank(path));
            for part in parts {
                all.read_part(&part);
            }
        }
        all
    }

    fn read_part(&mut self, part: &Path) {
        let name = part
            .file_name()
            .map(|name| name.to_string_lossy().into_owned());
        let Some(name) = name else {
            return;
        };
        let (kind, rest) = name.split_once('-').unwrap_or((&name, ""));
        let is_dark = rest.contains("night");
        // Other languages, sizes of screens and versions are left out.
        if kind == "values" && !(rest.is_empty() || is_dark) {
            return;
        }
        let Ok(entries) = fs::read_dir(part) else {
            return;
        };
        for path in entries.flatten().map(|entry| entry.path()) {
            let Some(stem) = path.file_stem().map(|stem| stem.to_string_lossy()) else {
                continue;
            };
            if kind == "values" {
                if let Ok(text) = fs::read_to_string(&path) {
                    self.read_values(&text, is_dark);
                }
                continue;
            }
            let stem = stem.trim_end_matches(".9").to_owned();
            let key = (kind.to_owned(), stem);
            self.files.entry(key).or_insert(path);
        }
    }

    fn read_values(&mut self, text: &str, is_dark: bool) {
        let Some(root) = xml::read(text) else {
            return;
        };
        for tag in &root.children {
            let Some(name) = tag.get("name").map(str::to_owned) else {
                continue;
            };
            match &*tag.name {
                "string-array" | "array" | "integer-array" => {
                    let all = tag.children.iter().map(|one| plain(&one.words()));
                    self.lists.entry(name).or_insert_with(|| all.collect());
                }
                "plurals" => {
                    let one = |one: &Tag| {
                        (
                            one.get("quantity").unwrap_or("other").to_owned(),
                            plain(&one.words()),
                        )
                    };
                    let all = tag.children.iter().map(one);
                    self.plurals.entry(name).or_insert_with(|| all.collect());
                }
                "style" => {
                    // `Theme.App.Dark` builds on `Theme.App`, also without saying so.
                    let above = match tag.get("parent") {
                        Some(above) => Some(bare(above).to_owned()),
                        None => name.rsplit_once('.').map(|(above, _)| above.to_owned()),
                    };
                    let one = |one: &Tag| {
                        let name = one.get("name").unwrap_or("");
                        (bare(name).to_owned(), plain(&one.words()))
                    };
                    let all = tag.children.iter().map(one).collect();
                    let styles = if is_dark {
                        &mut self.dark_styles
                    } else {
                        &mut self.styles
                    };
                    styles.entry(name).or_insert((above, all));
                }
                kind => {
                    let kind = tag.get("type").unwrap_or(kind).to_owned();
                    let values = if is_dark {
                        &mut self.dark
                    } else {
                        &mut self.values
                    };
                    let value = plain(&tag.words());
                    values.entry((kind, name)).or_insert(value);
                }
            }
        }
    }

    /// The value, also if it only names another one: `@string/name`.
    fn value(&self, kind: &str, name: &str, dark: bool) -> Option<String> {
        let mut key = (kind.to_owned(), name.to_owned());
        for _ in 0..8 {
            let found = dark.then(|| self.dark.get(&key)).flatten();
            let value = found.or_else(|| self.values.get(&key))?;
            let Some(to) = value.strip_prefix('@') else {
                return Some(value.clone());
            };
            let (kind, name) = to.split_once('/')?;
            key = (kind.to_owned(), name.to_owned());
        }
        None
    }

    pub fn string(&self, name: &str) -> Option<String> {
        self.value("string", name, false)
    }

    pub fn color(&self, name: &str, dark: bool) -> Option<Color> {
        Color::from_hex(&self.value("color", name, dark)?)
    }

    pub fn dimen(&self, name: &str) -> Option<f64> {
        size(&self.value("dimen", name, false)?)
    }

    pub fn integer(&self, name: &str) -> Option<i64> {
        self.value("integer", name, false)?.parse().ok()
    }

    pub fn bool(&self, name: &str) -> Option<bool> {
        self.value("bool", name, false)?.parse().ok()
    }

    pub fn array(&self, name: &str) -> Vec<String> {
        self.lists.get(name).cloned().unwrap_or_default()
    }

    pub fn plural(&self, name: &str, count: i64) -> Option<String> {
        let all = self.plurals.get(name)?;
        let wanted = if count == 1 { "one" } else { "other" };
        let found = all.iter().find(|(quantity, _)| quantity == wanted);
        found.or(all.last()).map(|(_, text)| text.clone())
    }

    /// A color as it stands in a file: `#fff`, `@color/name`.
    pub fn color_of(&self, value: &str, dark: bool) -> Option<Color> {
        match value.strip_prefix("@color/") {
            Some(name) => self.color(name, dark),
            None if value == "@android:color/white" => Color::known("White"),
            None if value == "@android:color/black" => Color::known("Black"),
            None if value == "@android:color/transparent" => Color::known("Transparent"),
            None => Color::from_hex(value),
        }
    }

    /// Everything that a style says, also what it has from those it builds on. What stands
    /// first counts.
    pub fn style(&self, name: &str, dark: bool) -> Vec<(String, String)> {
        let mut all: Vec<(String, String)> = Vec::new();
        let mut name = Some(bare(name).to_owned());
        for _ in 0..12 {
            let Some(now) = name else { break };
            let night = dark.then(|| self.dark_styles.get(&now)).flatten();
            let Some((above, own)) = night.or_else(|| self.styles.get(&now)) else {
                break;
            };
            for (part, value) in own {
                if !all.iter().any(|(known, _)| known == part) {
                    all.push((part.clone(), value.clone()));
                }
            }
            name = above.clone();
        }
        all
    }

    /// Whether a style builds on one with this word in its name.
    pub fn builds_on(&self, name: &str, word: &str) -> bool {
        let mut name = Some(bare(name).to_owned());
        for _ in 0..12 {
            let Some(now) = name else { break };
            if now.contains(word) {
                return true;
            }
            name = self.styles.get(&now).and_then(|(above, _)| above.clone());
        }
        false
    }

    /// The outermost tag of a file: a layout, a menu, a drawing.
    pub fn tag(&self, kind: &str, name: &str) -> Option<Rc<Tag>> {
        let key = (kind.to_owned(), name.to_owned());
        if let Some(known) = self.tags.borrow().get(&key) {
            return known.clone();
        }
        let file = self.files.get(&key).or_else(|| {
            (kind == "drawable")
                .then(|| self.file("mipmap", name))
                .flatten()
        });
        let file = file.filter(|file| file.extension().is_some_and(|ending| ending == "xml"));
        let made = file
            .and_then(|file| xml::read(&fs::read_to_string(file).ok()?))
            .map(Rc::new);
        self.tags.borrow_mut().insert(key, made.clone());
        made
    }

    pub fn file(&self, kind: &str, name: &str) -> Option<&PathBuf> {
        self.files.get(&(kind.to_owned(), name.to_owned()))
    }

    /// A drawing or a picture of the app.
    pub fn drawing(&self, name: &str, dark: bool) -> Option<Rc<Drawing>> {
        if let Some(known) = self.made.borrow().get(name) {
            return known.clone();
        }
        let file = ["drawable", "mipmap"]
            .iter()
            .find_map(|kind| self.file(kind, name));
        let made = file.and_then(|file| self.make_drawing(file, dark, 0));
        let made = made.map(Rc::new);
        self.made.borrow_mut().insert(name.to_owned(), made.clone());
        made
    }

    fn make_drawing(&self, file: &Path, dark: bool, deep: usize) -> Option<Drawing> {
        if file.extension().is_some_and(|ending| ending == "xml") {
            let root = xml::read(&fs::read_to_string(file).ok()?)?;
            return self.drawing_of(&root, dark, deep);
        }
        look::as_data(file).map(Drawing::Picture)
    }

    fn drawing_of(&self, root: &Tag, dark: bool, deep: usize) -> Option<Drawing> {
        if deep > 6 {
            return None;
        }
        match &*root.name {
            "vector" => Some(vector(root, |value| self.color_of(value, dark))),
            // Drawings on top of each other, such as the icon of the app.
            "layer-list" | "adaptive-icon" => {
                let mut all = String::new();
                let (mut wide, mut high) = (108.0, 108.0);
                for layer in &root.children {
                    let from = layer.get("drawable").unwrap_or("");
                    let inner = if let Some(color) = self.color_of(from, dark) {
                        let css = color.css();
                        all.push_str(&format!(
                            "<rect width=\"100%\" height=\"100%\" fill=\"{css}\"/>"
                        ));
                        continue;
                    } else if let Some((_, name)) = from.split_once('/') {
                        let file = ["drawable", "mipmap"]
                            .iter()
                            .find_map(|kind| self.file(kind, name));
                        file.and_then(|file| self.make_drawing(file, dark, deep + 1))
                    } else {
                        let first = layer.children.first();
                        first.and_then(|tag| self.drawing_of(tag, dark, deep + 1))
                    };
                    match inner {
                        Some(Drawing::Lines(lines, w, h)) => {
                            (wide, high) = (w, h);
                            all.push_str(&lines);
                        }
                        Some(Drawing::Picture(data)) => all.push_str(&format!(
                            "<image href=\"{data}\" width=\"100%\" height=\"100%\"/>"
                        )),
                        None => {}
                    }
                }
                Some(Drawing::Lines(all, wide, high))
            }
            "bitmap" => {
                let (_, name) = root.get("src")?.split_once('/')?;
                let file = self.file("drawable", name)?;
                self.make_drawing(file, dark, deep + 1)
            }
            "shape" => {
                let solid = root.children.iter().find(|tag| &*tag.name == "solid");
                let color = solid.and_then(|tag| self.color_of(tag.get("color")?, dark));
                let color = color.map_or("none".to_owned(), Color::css);
                let round = if root.get("shape") == Some("oval") {
                    "50%"
                } else {
                    "0"
                };
                Some(Drawing::Lines(
                    format!("<rect width=\"24\" height=\"24\" rx=\"{round}\" fill=\"{color}\"/>"),
                    24.0,
                    24.0,
                ))
            }
            _ => None,
        }
    }
}

/// The order in which folders are read: sharp pictures first.
fn rank(path: &Path) -> (usize, String) {
    let name = path
        .file_name()
        .map_or(String::new(), |name| name.to_string_lossy().into_owned());
    let sharp = ["nodpi", "xxhdpi", "xxxhdpi", "xhdpi", "hdpi", "mdpi"];
    let rest = name.split_once('-').map_or("", |(_, rest)| rest);
    let place = if rest.is_empty() {
        0
    } else {
        sharp
            .iter()
            .position(|one| rest.contains(one))
            .map_or(9, |at| at + 1)
    };
    (place + if name.contains("night") { 20 } else { 0 }, name)
}

/// `16dp`, `14sp` or `2px`
pub fn size(text: &str) -> Option<f64> {
    let digits = text.trim().trim_end_matches(char::is_alphabetic);
    let n: f64 = digits.parse().ok()?;
    if text.trim().ends_with("px") {
        return Some(n / super::library::number::DENSITY);
    }
    Some(n)
}

/// A drawing made of lines, as the inside of an `svg` element.
fn vector(root: &Tag, color: impl Fn(&str) -> Option<Color>) -> Drawing {
    let number = |name: &str| root.get(name).and_then(size).unwrap_or(24.0);
    let (across, down) = (number("viewportWidth"), number("viewportHeight"));
    let (wide, high) = (number("width"), number("height"));
    let mut all = format!(
        "<g{}><g transform=\"scale({} {})\">",
        if root.get("autoMirrored") == Some("true") {
            " class=\"turns\""
        } else {
            ""
        },
        crate::android::modifier::short(wide / across),
        crate::android::modifier::short(high / down)
    );
    let tint = root.get("tint").and_then(&color);
    for child in &root.children {
        vector_part(child, &mut all, tint, &color);
    }
    all.push_str("</g></g>");
    Drawing::Lines(all, wide, high)
}

fn vector_part(
    tag: &Tag,
    all: &mut String,
    tint: Option<Color>,
    color: &impl Fn(&str) -> Option<Color>,
) {
    use std::fmt::Write;
    let number = |name: &str, or: f64| tag.get(name).and_then(|n| n.parse().ok()).unwrap_or(or);
    match &*tag.name {
        "group" => {
            let (x, y) = (number("pivotX", 0.0), number("pivotY", 0.0));
            let _ = write!(
                all,
                "<g transform=\"translate({} {}) rotate({}) scale({} {}) translate({} {})\">",
                x + number("translateX", 0.0),
                y + number("translateY", 0.0),
                number("rotation", 0.0),
                number("scaleX", 1.0),
                number("scaleY", 1.0),
                -x,
                -y
            );
            for child in &tag.children {
                vector_part(child, all, tint, color);
            }
            all.push_str("</g>");
        }
        "path" => {
            let paint = |name: &str| {
                let own = tag.get(name).and_then(color);
                // A gradient stands in the tag itself. Its middle color is close enough.
                let inner = tag
                    .children
                    .iter()
                    .find(|one| one.get("name").is_some_and(|n| n.ends_with(name)));
                let inner = inner
                    .and_then(|one| one.children.first())
                    .and_then(|gradient| {
                        let stop = gradient.children.first().and_then(|stop| stop.get("color"));
                        let start = gradient.get("startColor").or(stop);
                        start.and_then(color)
                    });
                own.or(inner)
            };
            let fill = paint("fillColor").map(|own| tint.map_or(own, |tint| tint.alpha(own.a)));
            let fill = fill
                .map(|c| c.alpha(c.a * number("fillAlpha", 1.0)))
                .filter(|c| c.a > 0.0);
            let _ = write!(
                all,
                "<path d=\"{}\" fill=\"{}\"",
                tag.get("pathData")
                    .unwrap_or("")
                    .split_whitespace()
                    .collect::<Vec<_>>()
                    .join(" "),
                fill.map_or("none".to_owned(), Color::css)
            );
            if tag.get("fillType") == Some("evenOdd") {
                all.push_str(" fill-rule=\"evenodd\"");
            }
            if let Some(line) = paint("strokeColor") {
                let line = tint.map_or(line, |tint| tint.alpha(line.a));
                let _ = write!(
                    all,
                    " stroke=\"{}\" stroke-width=\"{}\" stroke-linecap=\"{}\" stroke-linejoin=\"{}\"",
                    line.alpha(line.a * number("strokeAlpha", 1.0)).css(),
                    number("strokeWidth", 0.0),
                    tag.get("strokeLineCap").unwrap_or("butt"),
                    tag.get("strokeLineJoin").unwrap_or("miter")
                );
            }
            all.push_str("/>");
        }
        _ => {}
    }
}

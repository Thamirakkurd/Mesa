//! Words: how they look, how they are put together, and the fields for typing them.

use std::fmt::Write;

use super::super::library::given;
use super::super::modifier::{short, Mod, Tell};
use super::super::run::{set_part, Leave, Run};
use super::super::value::{Args, Val};
use super::layout::mods_of;
use super::paint::paint_of;
use super::ui::{Field, Kind, Ui};
use crate::run::node::escape;

/// All that can be said about letters.
const LOOKS: [&str; 13] = [
    "color",
    "fontSize",
    "fontWeight",
    "fontStyle",
    "fontFamily",
    "letterSpacing",
    "textDecoration",
    "textAlign",
    "lineHeight",
    "background",
    "shadow",
    "brush",
    "baselineShift",
];

/// Whether a style says nothing here: `Color.Unspecified`, `TextUnit.Unspecified`.
fn is_open(value: &Val) -> bool {
    match value {
        Val::Color(color) => color.none,
        Val::Sp(n) => n.is_nan(),
        other => other.is_nothing(),
    }
}

fn weight_of(value: &Val) -> Option<i64> {
    if let Some(weight) = given(value, "weight", 0) {
        return weight.int();
    }
    Some(match value.word() {
        "Thin" | "W100" => 100,
        "ExtraLight" | "W200" => 200,
        "Light" | "W300" => 300,
        "Normal" | "W400" => 400,
        "Medium" | "W500" => 500,
        "SemiBold" | "W600" => 600,
        "Bold" | "W700" => 700,
        "ExtraBold" | "W800" => 800,
        "Black" | "W900" => 900,
        _ => return None,
    })
}

impl Run {
    /// `first` with everything that `second` says as well.
    pub(super) fn merged(&self, first: &Val, second: &Val) -> Val {
        let kind = if first.is_thing("SpanStyle") {
            "SpanStyle"
        } else {
            "TextStyle"
        };
        let looks = LOOKS.iter().filter_map(|name| {
            let own = second.part(name).filter(|value| !is_open(value));
            let value = own.or_else(|| first.part(name))?;
            Some((*name, value))
        });
        Val::thing(kind, looks.collect())
    }

    /// A style as CSS.
    pub(super) fn style_css(&mut self, style: &Val) -> String {
        let mut css = String::new();
        let part = |name: &str| style.part(name).filter(|value| !is_open(value));
        if let Some(paint) = part("brush").as_ref().and_then(paint_of) {
            let _ = write!(
                css,
                "background:{};-webkit-background-clip:text;color:transparent;",
                paint.css()
            );
        } else if let Some(paint) = part("color").as_ref().and_then(paint_of) {
            let _ = write!(css, "color:{};", paint.color().css());
        }
        let size = part("fontSize").and_then(|n| n.float());
        if let Some(size) = size {
            let _ = write!(css, "font-size:{}px;", short(size));
        }
        if let Some(high) = part("lineHeight").and_then(|n| n.float()) {
            let _ = write!(css, "line-height:{}px;", short(high));
        }
        if let Some(weight) = part("fontWeight").as_ref().and_then(weight_of) {
            let _ = write!(css, "font-weight:{weight};");
        }
        if let Some(gap) = part("letterSpacing").and_then(|n| n.float()) {
            let _ = write!(css, "letter-spacing:{}px;", short(gap));
        }
        match part("fontStyle").as_ref().map(Val::word) {
            Some("Italic") => css.push_str("font-style:italic;"),
            Some("Normal") => css.push_str("font-style:normal;"),
            _ => {}
        }
        if let Some(family) = part("fontFamily").and_then(|family| self.family_of(&family)) {
            let _ = write!(css, "font-family:{family};");
        }
        if let Some(line) = part("textDecoration") {
            css.push_str(match line.word() {
                "Underline" => "text-decoration:underline;",
                "LineThrough" => "text-decoration:line-through;",
                "None" => "text-decoration:none;",
                _ => "",
            });
        }
        if let Some(to) = part("textAlign") {
            let to = match to.word() {
                "Center" => "center",
                "End" | "Right" => "end",
                "Justify" => "justify",
                _ => "start",
            };
            let _ = write!(css, "text-align:{to};");
        }
        if let Some(paint) = part("background").as_ref().and_then(paint_of) {
            let _ = write!(css, "background:{};", paint.css());
        }
        if let Some(shadow) = part("shadow") {
            let color = given(&shadow, "color", 0).as_ref().and_then(paint_of);
            let blur = given(&shadow, "blurRadius", 2)
                .and_then(|n| n.float())
                .unwrap_or(0.0);
            let at = given(&shadow, "offset", 1);
            let way = |name: &str| {
                let n = at
                    .as_ref()
                    .and_then(|at| at.part(name))
                    .and_then(|n| n.float());
                short(n.unwrap_or(0.0) / super::super::library::number::DENSITY)
            };
            if let Some(color) = color {
                let blur = short(blur / super::super::library::number::DENSITY);
                let color = color.color().css();
                let _ = write!(
                    css,
                    "text-shadow:{}px {}px {blur}px {color};",
                    way("x"),
                    way("y")
                );
            }
        }
        match part("baselineShift").as_ref().map(Val::word) {
            Some("Superscript") => css.push_str("vertical-align:super;"),
            Some("Subscript") => css.push_str("vertical-align:sub;"),
            _ => {}
        }
        css
    }

    /// The name of a family of letters for CSS. Those of the app itself come with the page.
    pub(crate) fn family_of(&mut self, family: &Val) -> Option<String> {
        match family.word() {
            "Serif" => return Some("serif".to_owned()),
            "Monospace" => return Some("monospace".to_owned()),
            "Cursive" => return Some("cursive".to_owned()),
            "SansSerif" | "Default" => return Some("sans-serif".to_owned()),
            _ => {}
        }
        let fonts = match family {
            Val::Thing(thing) if &*thing.kind == "FontFamily" => {
                let fields = thing.fields.borrow();
                let mut all = Vec::new();
                for (_, value) in fields.iter() {
                    all.extend(value.items().unwrap_or_else(|| vec![value.clone()]));
                }
                all
            }
            Val::Thing(thing) if &*thing.kind == "Font" => vec![family.clone()],
            _ => return None,
        };
        let mut name = None;
        for font in &fonts {
            let Some(Val::Lib(path)) = given(font, "resId", 0) else {
                continue;
            };
            let file = path.rsplit('.').next().unwrap_or("").to_owned();
            let resources = self.resources.clone();
            let Some(found) = resources.file("font", &file) else {
                continue;
            };
            let weight = given(font, "weight", 1)
                .as_ref()
                .and_then(weight_of)
                .unwrap_or(400);
            let slanted = given(font, "style", 2).is_some_and(|style| style.word() == "Italic");
            let family = name.get_or_insert_with(|| format!("app-{file}")).clone();
            let known = (format!("{family}|{weight}|{slanted}"), found.clone());
            if !self.ui.fonts.contains(&known) {
                self.ui.fonts.push(known);
            }
        }
        name.map(|name| format!("'{name}',sans-serif"))
    }

    /// The words of a `String` or an `AnnotatedString` as markup.
    pub(super) fn words_html(&mut self, text: &Val) -> String {
        if let Some(html) = text.part("html").filter(|_| text.is_thing("Annotated")) {
            return html.shown();
        }
        escape(&self.written(text))
    }

    /// Words in a style, on top of the style that all words here have.
    pub(super) fn words(&mut self, text: &Val, style: &Val) -> Ui {
        let around = self.local("LocalTextStyle");
        let mut style = self.merged(&around, style);
        if style.part("color").is_none_or(|color| is_open(&color)) {
            let color = Val::Color(self.content_color());
            style = self.merged(&style, &Val::thing("TextStyle", vec![("color", color)]));
        }
        let kind = Kind::Words {
            html: self.words_html(text),
            css: self.style_css(&style),
            most: None,
            dots: false,
            wraps: true,
        };
        Ui::new(kind, Vec::new(), Vec::new())
    }

    pub(super) fn words_call(&mut self, name: &str, args: &Args) -> Result<Option<Val>, Leave> {
        match name {
            "buildAnnotatedString" => {
                let builder = Val::thing(
                    "Words",
                    vec![("html", Val::text("")), ("text", Val::text(""))],
                );
                self.call_on(&args.last(), Some(builder.clone()), Args::default())?;
                Ok(Some(finished(&builder)))
            }
            "AnnotatedString" => {
                let text = args.named("text spanStyles").val("text");
                let html = Val::text(self.words_html(&text));
                let fields = vec![("text", Val::text(self.written(&text))), ("html", html)];
                Ok(Some(Val::thing("Annotated", fields)))
            }
            "Text" | "BasicText" if self.ui.drawing => {
                let given = args.named(if name == "Text" {
                    "text modifier color fontSize fontStyle fontWeight fontFamily letterSpacing \
                     textDecoration textAlign lineHeight overflow softWrap maxLines minLines \
                     inlineContent onTextLayout style"
                } else {
                    "text modifier style onTextLayout overflow softWrap maxLines minLines \
                     inlineContent color"
                });
                let own = LOOKS
                    .iter()
                    .filter_map(|look| Some((*look, given.get(look)?.clone())));
                let own = Val::thing("TextStyle", own.collect());
                let style = given.val("style");
                let style = self.merged(&style, &own);
                let mut ui = if name == "Text" {
                    self.words(&given.val("text"), &style)
                } else {
                    // A bare text knows nothing of the theme.
                    let bare = Val::thing("TextStyle", vec![("fontSize", Val::Sp(14.0))]);
                    let looks = self.merged(&bare, &style);
                    Ui::new(
                        Kind::Words {
                            html: self.words_html(&given.val("text")),
                            css: self.style_css(&looks),
                            most: None,
                            dots: false,
                            wraps: true,
                        },
                        Vec::new(),
                        Vec::new(),
                    )
                };
                if let Kind::Words {
                    most,
                    dots,
                    wraps,
                    css,
                    ..
                } = &mut ui.kind
                {
                    *most = given
                        .get("maxLines")
                        .and_then(Val::int)
                        .filter(|n| *n < 1000);
                    *dots = given.val("overflow").word() == "Ellipsis";
                    *wraps = given.is("softWrap", true);
                    if let Some(least) = given.get("minLines").and_then(Val::int).filter(|n| *n > 1)
                    {
                        let _ = write!(css, "min-height:{least}lh;");
                    }
                }
                ui.mods = mods_of(&given);
                self.drawn(ui, args).map(Some)
            }
            "BasicTextField" | "BasicTextField2" | "BasicSecureTextField" if self.ui.drawing => {
                self.bare_field(args).map(Some)
            }
            _ => Ok(None),
        }
    }

    /// `append("a")`, `withStyle(SpanStyle(…)) { … }`
    pub(super) fn words_method(
        &mut self,
        on: &Val,
        name: &str,
        args: &Args,
    ) -> Result<Option<Val>, Leave> {
        let Val::Thing(thing) = on else {
            return Ok(None);
        };
        if &*thing.kind == "Annotated" {
            return match name {
                "toString" => Ok(on.part("text")),
                "getStringAnnotations" | "getLinkAnnotations" => Ok(Some(Val::list(Vec::new()))),
                _ => Ok(None),
            };
        }
        if &*thing.kind != "Words" {
            return Ok(None);
        }
        let add = |html: &str, text: &str| {
            for (name, more) in [("html", html), ("text", text)] {
                let before = on.part(name).map(|v| v.shown()).unwrap_or_default();
                set_part(thing, name, Val::text(before + more));
            }
        };
        let first = args.first();
        Ok(Some(match name {
            "append" => {
                let html = self.words_html(&first);
                add(&html, &self.written(&first));
                Val::Unit
            }
            "withStyle" | "withLink" | "withAnnotation" => {
                let style = match name {
                    "withLink" => given(&first, "styles", 1).and_then(|s| given(&s, "style", 0)),
                    _ => Some(first),
                };
                let css = style
                    .map(|style| self.style_css(&style))
                    .unwrap_or_default();
                add(&format!("<span style=\"{}\">", escape(&css)), "");
                let value =
                    self.call_on(&args.last(), Some(on.clone()), Args::of(vec![on.clone()]))?;
                add("</span>", "");
                value
            }
            "pushStyle" | "pushStringAnnotation" | "pushLink" => {
                let css = self.style_css(&first);
                add(&format!("<span style=\"{}\">", escape(&css)), "");
                Val::Int(0)
            }
            "pop" => {
                add("</span>", "");
                Val::Unit
            }
            "addStyle" | "addStringAnnotation" | "addLink" => Val::Unit,
            "appendInlineContent" => Val::Unit,
            "toAnnotatedString" => finished(on),
            "length" => {
                let text = on.part("text").map(|v| v.shown()).unwrap_or_default();
                Val::Int(text.chars().count() as i64)
            }
            _ => return Ok(None),
        }))
    }

    /// What a field shows, and what it says when something is typed.
    pub(super) fn field(&mut self, given: &super::super::value::Given, style: &Val) -> Field {
        let value = given.val("value");
        let state = given.val("state");
        let shown = match (&value, &state) {
            (_, Val::Thing(_)) => state.part("text").map(|text| text.shown()),
            (Val::Thing(_), _) => value.part("text").map(|text| text.shown()),
            (Val::Null | Val::Unknown(_), _) => None,
            (value, _) => Some(value.shown()),
        };
        let tell = if value.is_thing("TextFieldValue") {
            Tell::Field
        } else {
            Tell::Words
        };
        let action = match given.get("onValueChange") {
            Some(work) => Some((work.clone(), tell)),
            // `BasicTextField(state)` keeps the words itself.
            None if state.is_thing("TextFieldState") => {
                let set = Val::Reference(std::rc::Rc::new((Some(state), "setText".into())));
                Some((set, Tell::Words))
            }
            None => None,
        };
        let options = given.val("keyboardOptions");
        let kind = match options.part("keyboardType").as_ref().map(Val::word) {
            Some("Password" | "NumberPassword") => "password",
            Some("Number" | "Decimal") => "decimal",
            Some("Email") => "email",
            Some("Uri") => "url",
            Some("Phone") => "tel",
            _ => "text",
        };
        let hidden = given
            .get("visualTransformation")
            .is_some_and(|how| how.is_thing("PasswordVisualTransformation"));
        let actions = given.val("keyboardActions");
        let done = ["onDone", "onSearch", "onSend", "onGo", "onNext", "onAny"]
            .iter()
            .find_map(|name| given_action(&actions, name));
        let around = self.local("LocalTextStyle");
        let mut looks = self.merged(&around, style);
        if looks.part("color").is_none_or(|color| is_open(&color)) {
            let color = Val::Color(self.content_color());
            looks = self.merged(&looks, &Val::thing("TextStyle", vec![("color", color)]));
        }
        let most = given.get("maxLines").and_then(Val::int).unwrap_or(1000);
        Field {
            value: shown.unwrap_or_default(),
            css: self.style_css(&looks),
            one_line: given.is("singleLine", false) || most == 1,
            kind: if hidden { "password" } else { kind },
            off: !given.is("enabled", true) || given.is("readOnly", false),
            action,
            done,
            lines: given.get("minLines").and_then(Val::int).unwrap_or(1),
        }
    }

    fn bare_field(&mut self, args: &Args) -> Result<Val, Leave> {
        let is_state = args.first().is_thing("TextFieldState") || args.has("state");
        let given = args.named(if is_state {
            "state modifier enabled readOnly inputTransformation textStyle keyboardOptions \
             onKeyboardAction lineLimits onTextLayout interactionSource cursorBrush \
             outputTransformation decorator scrollState"
        } else {
            "value onValueChange modifier enabled readOnly textStyle keyboardOptions \
             keyboardActions singleLine maxLines minLines visualTransformation onTextLayout \
             interactionSource cursorBrush decorationBox"
        });
        let field = self.field(&given, &given.val("textStyle"));
        let inner = Ui::new(
            Kind::Field(Box::new(field)),
            vec![Mod::FillWidth(1.0)],
            Vec::new(),
        );
        let mods = mods_of(&given);
        let around = given
            .get("decorationBox")
            .or(given.get("decorator"))
            .cloned();
        let Some(around) = around.filter(Val::is_function) else {
            return self.drawn(Ui::stack(mods, vec![inner]), args);
        };
        // The app draws around the field, and says where it goes by calling it.
        let field = self.hold(inner);
        let children = self.inside(&mods, &around, None, vec![field])?;
        self.drawn(Ui::stack(mods, children), args)
    }

    /// Something drawn as a function that puts it on the screen.
    pub(super) fn hold(&mut self, ui: Ui) -> Val {
        self.ui.held.push(ui);
        let number = Val::Int(self.ui.held.len() as i64 - 1);
        Val::thing("Shown", vec![("number", number)])
    }

    pub(crate) fn show_held(&mut self, what: &Val) {
        let number = what.part("number").and_then(|n| n.int()).unwrap_or(-1);
        if let Some(ui) = self.ui.held.get(number as usize).cloned() {
            self.put(ui);
        }
    }
}

fn given_action(actions: &Val, name: &str) -> Option<Val> {
    actions.part(name).filter(Val::is_function)
}

fn finished(builder: &Val) -> Val {
    let part = |name: &str| builder.part(name).unwrap_or(Val::text(""));
    // A style that was never taken back ends with the words.
    let mut html = part("html").shown();
    let open = html
        .matches("<span")
        .count()
        .saturating_sub(html.matches("</span>").count());
    html.push_str(&"</span>".repeat(open));
    Val::thing(
        "Annotated",
        vec![("text", part("text")), ("html", Val::text(html))],
    )
}

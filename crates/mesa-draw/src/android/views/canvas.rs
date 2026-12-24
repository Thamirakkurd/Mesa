//! `onDraw(canvas)`: what a view of the app paints itself.

use std::fmt::Write;

use super::super::compose::paint::arc;
use super::super::library::number::DENSITY;
use super::super::modifier::short;
use super::super::run::{set_part, Leave, Run};
use super::super::scope::Scope;
use super::super::value::{Args, Val};
use super::drawable::color_in;
use super::number;
use crate::run::node::escape;

impl Run {
    /// The lines that a view paints, `w` wide and `h` high.
    pub(crate) fn painted_view(&mut self, view: &Val, w: f64, h: f64) -> Result<String, Leave> {
        self.views.painted = Some((w * DENSITY, h * DENSITY));
        let before = std::mem::take(&mut self.ui.canvas);
        let fields = vec![
            ("width", Val::Int((w * DENSITY) as i64)),
            ("height", Val::Int((h * DENSITY) as i64)),
            // How many groups are open, for each `save()`.
            ("open", Val::list(vec![Val::Int(0)])),
        ];
        let canvas = Val::thing("Canvas", fields);
        let scope = Scope::new(0, None);
        // Many views make their paths when they learn how large they are.
        let sizes = [w * DENSITY, h * DENSITY, 0.0, 0.0].map(|n| Val::Int(n as i64));
        let told = self.method(view, "onSizeChanged", Args::of(sizes.to_vec()), &scope);
        let ran =
            told.and_then(|_| self.method(view, "onDraw", Args::of(vec![canvas.clone()]), &scope));
        self.views.painted = None;
        while self.restore(&canvas) {}
        let lines = std::mem::replace(&mut self.ui.canvas, before);
        ran?;
        Ok(lines.concat())
    }

    /// Close the groups since the last `save()`. `false`: that was the last one.
    fn restore(&mut self, canvas: &Val) -> bool {
        let Some(Val::List(open)) = canvas.part("open") else {
            return false;
        };
        let count = open.borrow_mut().pop().and_then(|count| count.int());
        for _ in 0..count.unwrap_or(0) {
            self.ui.canvas.push("</g>".to_owned());
        }
        count.is_some()
    }

    fn begin(&mut self, canvas: &Val, how: &str) {
        self.ui.canvas.push(format!("<g {how}>"));
        if let Some(Val::List(open)) = canvas.part("open") {
            if let Some(last) = open.borrow_mut().last_mut() {
                *last = Val::Int(last.int().unwrap_or(0) + 1);
            }
        }
    }

    /// How a `Paint` looks: filled or as a line, in which color.
    fn paint_look(&mut self, paint: &Val, is_line: bool) -> String {
        let color = paint.part("color").and_then(|color| color_in(self, &color));
        let mut css = color.map_or_else(
            || "#000".to_owned(),
            |color| {
                let alpha = number(paint, "alpha").map_or(1.0, |alpha| alpha / 255.0);
                color.alpha(if alpha < 1.0 { alpha } else { color.a }).css()
            },
        );
        if let Some(shader) = paint.part("shader").filter(|one| one.is_thing("Shader")) {
            if let Some(colors) = shader.part("colors").and_then(|all| all.items()) {
                let middle = colors
                    .get(colors.len() / 2)
                    .and_then(|one| color_in(self, one));
                css = middle.map_or(css, |color| color.css());
            }
        }
        let wide = short(number(paint, "strokeWidth").unwrap_or(1.0).max(1.0));
        let round = |name: &str| {
            if paint.part(name).is_some_and(|one| one.word() == "ROUND") {
                "round"
            } else {
                "butt"
            }
        };
        let (cap, join) = (
            round("strokeCap"),
            round("strokeJoin").replace("butt", "miter"),
        );
        let line = format!("stroke=\"{css}\" stroke-width=\"{wide}\" stroke-linecap=\"{cap}\" stroke-linejoin=\"{join}\"");
        match paint.part("style").as_ref().map(Val::word) {
            _ if is_line => line,
            Some("STROKE") => format!("fill=\"none\" {line}"),
            Some("FILL_AND_STROKE") => format!("fill=\"{css}\" {line}"),
            _ => format!("fill=\"{css}\""),
        }
    }

    pub(super) fn paint_with(
        &mut self,
        on: &Val,
        name: &str,
        args: &Args,
    ) -> Result<Option<Val>, Leave> {
        let n = |at: usize| args.at(at).float().unwrap_or(0.0);
        let paint = args
            .values()
            .into_iter()
            .rev()
            .find(|one| one.is_thing("Paint"));
        let look = match &paint {
            Some(paint) if name.starts_with("draw") => self.paint_look(paint, name == "drawLine"),
            _ => String::new(),
        };
        let first = args.first();
        // A rectangle, or its four sides.
        let sides = |at: usize| {
            let rect = args.at(at);
            match rect.part("left") {
                Some(_) => {
                    let side = |name: &str| number(&rect, name).unwrap_or(0.0);
                    (
                        [side("left"), side("top"), side("right"), side("bottom")],
                        at + 1,
                    )
                }
                None => ([n(at), n(at + 1), n(at + 2), n(at + 3)], at + 4),
            }
        };
        let mut line = String::new();
        match name {
            "drawColor" | "drawPaint" => {
                let color = if name == "drawColor" {
                    color_in(self, &first)
                } else {
                    None
                };
                let fill = color.map_or(look, |color| format!("fill=\"{}\"", color.css()));
                let _ = write!(line, "<rect width=\"100%\" height=\"100%\" {fill}/>");
            }
            "drawRect" | "drawRoundRect" => {
                let ([l, t, r, b], next) = sides(0);
                let round = if name == "drawRoundRect" {
                    n(next)
                } else {
                    0.0
                };
                let _ = write!(
                    line,
                    "<rect x=\"{}\" y=\"{}\" width=\"{}\" height=\"{}\" rx=\"{}\" {look}/>",
                    short(l),
                    short(t),
                    short((r - l).max(0.0)),
                    short((b - t).max(0.0)),
                    short(round)
                );
            }
            "drawCircle" => {
                let _ = write!(
                    line,
                    "<circle cx=\"{}\" cy=\"{}\" r=\"{}\" {look}/>",
                    short(n(0)),
                    short(n(1)),
                    short(n(2).max(0.0))
                );
            }
            "drawOval" | "drawArc" => {
                let ([l, t, r, b], next) = sides(0);
                let (at, by) = (
                    ((l + r) / 2.0, (t + b) / 2.0),
                    ((r - l) / 2.0, (b - t) / 2.0),
                );
                if name == "drawOval" || n(next + 1).abs() >= 360.0 {
                    let _ = write!(
                        line,
                        "<ellipse cx=\"{}\" cy=\"{}\" rx=\"{}\" ry=\"{}\" {look}/>",
                        short(at.0),
                        short(at.1),
                        short(by.0),
                        short(by.1)
                    );
                } else {
                    let d = arc(at, by, n(next), n(next + 1), args.at(next + 2).is_true());
                    let _ = write!(line, "<path d=\"{d}\" {look}/>");
                }
            }
            "drawLine" => {
                let _ = write!(
                    line,
                    "<path d=\"M{} {}L{} {}\" {look}/>",
                    short(n(0)),
                    short(n(1)),
                    short(n(2)),
                    short(n(3))
                );
            }
            "drawPath" => {
                let d = first.part("d").map(|d| d.shown()).unwrap_or_default();
                let _ = write!(line, "<path d=\"{d}\" {look}/>");
            }
            "drawText" => {
                let paint = paint.unwrap_or(Val::Null);
                let size = number(&paint, "textSize").unwrap_or(12.0);
                let to = match paint.part("textAlign").as_ref().map(Val::word) {
                    Some("CENTER") => "middle",
                    Some("RIGHT") => "end",
                    _ => "start",
                };
                let face = paint.part("typeface").filter(|face| !face.is_nothing());
                let face = face
                    .map(|face| self.typeface_css(&face))
                    .unwrap_or_default();
                let words = self.words_of(&first);
                let _ = write!(
                    line,
                    "<text x=\"{}\" y=\"{}\" font-size=\"{}\" text-anchor=\"{to}\" style=\"{}\" {look}>{}</text>",
                    short(n(1)), short(n(2)), short(size), escape(&face), escape(&words)
                );
            }
            "save" | "saveLayer" => {
                if let Some(Val::List(open)) = on.part("open") {
                    open.borrow_mut().push(Val::Int(0));
                    return Ok(Some(Val::Int(open.borrow().len() as i64 - 1)));
                }
            }
            "restore" => {
                self.restore(on);
            }
            "restoreToCount" => {
                let until = first.int().unwrap_or(1).max(1) as usize;
                while on
                    .part("open")
                    .and_then(|open| open.items())
                    .map_or(0, |all| all.len())
                    > until
                {
                    self.restore(on);
                }
            }
            "translate" => self.begin(
                on,
                &format!("transform=\"translate({} {})\"", short(n(0)), short(n(1))),
            ),
            "rotate" => {
                let at = if args.len() > 2 {
                    format!(" {} {}", short(n(1)), short(n(2)))
                } else {
                    String::new()
                };
                self.begin(on, &format!("transform=\"rotate({}{at})\"", short(n(0))));
            }
            "scale" => {
                let (x, y) = (n(0), n(1));
                let (a, b) = if args.len() > 3 {
                    (n(2), n(3))
                } else {
                    (0.0, 0.0)
                };
                let how = format!(
                    "transform=\"translate({} {}) scale({} {})\"",
                    short(a - a * x),
                    short(b - b * y),
                    short(x),
                    short(y)
                );
                self.begin(on, &how);
            }
            "drawBitmap" => line = super::bitmap::on_canvas(args).unwrap_or_default(),
            "clipRect" | "clipPath" | "clipOutPath" | "drawPoint" | "drawPoints"
            | "drawTextOnPath" | "setBitmap" => {}
            _ => return Ok(None),
        }
        if !line.is_empty() {
            self.ui.canvas.push(line);
        }
        Ok(Some(Val::Unit))
    }

    /// `paint.measureText("…")` and the rest of what a `Paint` can do.
    pub(super) fn paint_tool(&mut self, on: &Val, name: &str, args: &Args) -> Option<Val> {
        let Val::Thing(thing) = on else {
            return None;
        };
        let size = number(on, "textSize").unwrap_or(12.0);
        Some(match name {
            "measureText" => {
                let count = self.words_of(&args.first()).chars().count() as f64;
                Val::Float(count * size * 0.52)
            }
            "getTextBounds" => {
                let count = self.words_of(&args.first()).chars().count() as f64;
                let rect = args.last();
                for (side, n) in [
                    ("left", 0.0),
                    ("top", -size * 0.75),
                    ("right", count * size * 0.52),
                    ("bottom", 0.0),
                ] {
                    super::set_field(&rect, side, Val::Int(n as i64));
                }
                Val::Unit
            }
            "ascent" => Val::Float(-size * 0.93),
            "descent" => Val::Float(size * 0.24),
            "getFontMetrics" | "getFontMetricsInt" => Val::thing(
                "FontMetrics",
                vec![
                    ("ascent", Val::Float(-size * 0.93)),
                    ("descent", Val::Float(size * 0.24)),
                    ("top", Val::Float(-size * 1.06)),
                    ("bottom", Val::Float(size * 0.27)),
                    ("leading", Val::Float(0.0)),
                ],
            ),
            "setShadowLayer" | "clearShadowLayer" | "reset" | "setXfermode" => Val::Unit,
            "setARGB" => {
                let n = |at: usize| args.at(at).int().unwrap_or(0) & 0xff;
                set_part(
                    thing,
                    "color",
                    Val::Int(n(0) << 24 | n(1) << 16 | n(2) << 8 | n(3)),
                );
                Val::Unit
            }
            _ => {
                let rest = name.strip_prefix("set").filter(|_| args.len() == 1)?;
                let mut letters = rest.chars();
                let first = letters.next()?.to_lowercase().to_string();
                set_part(thing, &(first + letters.as_str()), args.first());
                Val::Unit
            }
        })
    }
}

/// `Paint(Paint.ANTI_ALIAS_FLAG)`, `LinearGradient(…)`, `Rect(…)`
pub fn call(name: &str, args: &Args) -> Option<Val> {
    Some(match name {
        "Paint" | "TextPaint" => {
            let from = args.first();
            let paint = Val::thing("Paint", vec![("color", Val::Int(0xff00_0000))]);
            if let (Val::Thing(from), Val::Thing(to)) = (&from, &paint) {
                to.fields.borrow_mut().clone_from(&from.fields.borrow());
            }
            paint
        }
        "LinearGradient" | "RadialGradient" | "SweepGradient" => {
            let colors = args.values().into_iter().find(|one| one.items().is_some());
            let colors = colors.unwrap_or_else(|| Val::list(vec![args.at(4), args.at(5)]));
            Val::thing("Shader", vec![("colors", colors)])
        }
        "Rect" | "RectF" => {
            let side = |at: usize| match args.at(at) {
                Val::Null => Val::Int(0),
                other => other,
            };
            if let from @ Val::Thing(_) = args.first() {
                let part = |name: &str| from.part(name).unwrap_or(Val::Int(0));
                return Some(rect(
                    part("left"),
                    part("top"),
                    part("right"),
                    part("bottom"),
                ));
            }
            rect(side(0), side(1), side(2), side(3))
        }
        _ => return None,
    })
}

fn rect(left: Val, top: Val, right: Val, bottom: Val) -> Val {
    Val::thing(
        "Rect",
        vec![
            ("left", left),
            ("top", top),
            ("right", right),
            ("bottom", bottom),
        ],
    )
}

pub fn rect_member(on: &Val, name: &str) -> Option<Val> {
    let side = |name: &str| number(on, name).unwrap_or(0.0);
    Some(match name {
        "width" => Val::Float(side("right") - side("left")),
        "height" => Val::Float(side("bottom") - side("top")),
        "centerX" => Val::Float((side("left") + side("right")) / 2.0),
        "centerY" => Val::Float((side("top") + side("bottom")) / 2.0),
        "isEmpty" => Val::Bool(side("right") <= side("left") || side("bottom") <= side("top")),
        _ => return None,
    })
}

pub fn rect_method(on: &Val, name: &str, args: &Args) -> Option<Val> {
    if let Some(value) = rect_member(on, name).filter(|_| args.len() == 0) {
        return Some(value);
    }
    match name {
        "set" if args.len() == 4 => {
            for (at, side) in ["left", "top", "right", "bottom"].iter().enumerate() {
                super::set_field(on, side, args.at(at));
            }
        }
        "inset" => {
            for (side, by) in [("left", 0), ("top", 1), ("right", 0), ("bottom", 1)] {
                let sign = if matches!(side, "left" | "top") {
                    1.0
                } else {
                    -1.0
                };
                let n = number(on, side).unwrap_or(0.0) + sign * args.at(by).float().unwrap_or(0.0);
                super::set_field(on, side, Val::Float(n));
            }
        }
        "offset" | "offsetTo" => {
            let (x, y) = (
                args.first().float().unwrap_or(0.0),
                args.at(1).float().unwrap_or(0.0),
            );
            for (side, by) in [("left", x), ("right", x), ("top", y), ("bottom", y)] {
                super::set_field(on, side, Val::Float(number(on, side).unwrap_or(0.0) + by));
            }
        }
        "contains" => {
            let (x, y) = (
                args.first().float().unwrap_or(0.0),
                args.at(1).float().unwrap_or(0.0),
            );
            let side = |name: &str| number(on, name).unwrap_or(0.0);
            let is_in =
                x >= side("left") && x < side("right") && y >= side("top") && y < side("bottom");
            return Some(Val::Bool(is_in));
        }
        _ => return None,
    }
    Some(Val::Unit)
}

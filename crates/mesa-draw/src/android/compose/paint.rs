//! Shapes, brushes, pictures, icons, and what an app paints itself.

use std::fmt::Write;
use std::rc::Rc;

use super::super::color::Color;
use super::super::library::given;
use super::super::library::number::DENSITY;
use super::super::modifier::{short, Corner, Paint, Shape, Stop, CIRCLE, RECT};
use super::super::resources::Drawing;
use super::super::run::{set_part, Leave, Run};
use super::super::value::{Args, Val};
use super::effect::{offset, size};
use super::ui::Kind;

const CORNERS: [&str; 4] = ["topStart", "topEnd", "bottomEnd", "bottomStart"];
/// The fonts with the signs of Material, by the name of their style.
pub const FILLED: &str = "mf";
pub const OUTLINED: &str = "mo";
pub const ROUNDED: &str = "mr";
const SIGNS: &str = include_str!("../../../assets/icons.txt");

/// `RoundedCornerShape(8.dp)`, `RoundedCornerShape(50)`, `RoundedCornerShape(topStart = 8.dp)`
pub fn shape_call(name: &str, args: &Args) -> Option<Val> {
    let kind = match name {
        "RoundedCornerShape" | "AbsoluteRoundedCornerShape" => "Round",
        "CutCornerShape" => "Cut",
        _ => return None,
    };
    let named = CORNERS.iter().any(|corner| args.has(corner)) || args.len() == 4;
    let given = args.named("topStart topEnd bottomEnd bottomStart");
    let corner = |place: usize| {
        if named {
            given.get(CORNERS[place]).cloned().unwrap_or(Val::Dp(0.0))
        } else {
            args.first()
        }
    };
    let corners = CORNERS.iter().enumerate();
    Some(Val::thing(
        kind,
        corners.map(|(at, name)| (*name, corner(at))).collect(),
    ))
}

pub fn shape_of(value: &Val) -> Shape {
    let Val::Thing(thing) = value else {
        return match value.word() {
            "CircleShape" => CIRCLE,
            _ => RECT,
        };
    };
    let corner = |name: &str| match value.part(name) {
        // A whole number is a part of a hundred, a broken one counts pixels.
        Some(Val::Int(part)) => Corner::Percent(part as f64),
        Some(Val::Float(px)) => Corner::Dp(px / DENSITY),
        Some(Val::Thing(size)) if &*size.kind == "CornerSize" => {
            match given(&Val::Thing(size.clone()), "size", 0) {
                Some(Val::Int(part)) => Corner::Percent(part as f64),
                Some(other) => Corner::Dp(other.float().unwrap_or(0.0)),
                None => Corner::Dp(0.0),
            }
        }
        Some(other) => Corner::Dp(other.float().unwrap_or(0.0)),
        None => Corner::Dp(0.0),
    };
    match &*thing.kind {
        "Round" => Shape::Round(CORNERS.map(corner)),
        "Cut" => Shape::Cut(CORNERS.map(corner)),
        _ => RECT,
    }
}

fn point_of(value: &Val) -> Option<(f64, f64)> {
    Some((value.part("x")?.float()?, value.part("y")?.float()?))
}

pub fn paint_of(value: &Val) -> Option<Paint> {
    match value {
        Val::Color(color) => Some(Paint::Flat(*color)),
        Val::Thing(thing) => match &*thing.kind {
            "SolidColor" => paint_of(&given(value, "value", 0)?),
            "Brush" => {
                let stops = value.part("stops")?.items()?;
                let stop = |one: &Val| match one.part("second") {
                    Some(Val::Color(color)) => Some(Stop {
                        at: one.part("first").and_then(|at| at.float()),
                        color,
                    }),
                    _ => match one {
                        Val::Color(color) => Some(Stop {
                            at: None,
                            color: *color,
                        }),
                        _ => None,
                    },
                };
                let stops: Vec<Stop> = stops.iter().filter_map(stop).collect();
                if stops.is_empty() {
                    return None;
                }
                let px = |point: (f64, f64)| (point.0 / DENSITY, point.1 / DENSITY);
                let from = value.part("from").and_then(|at| point_of(&at)).map(px);
                let to = value.part("to").and_then(|at| point_of(&at)).map(px);
                let way = value.part("way").map(|way| way.shown());
                Some(match way.as_deref() {
                    Some("radial") => {
                        let radius = value.part("radius").and_then(|n| n.float());
                        Paint::Radial(stops, from, radius.map(|r| r / DENSITY))
                    }
                    Some("sweep") => Paint::Sweep(stops),
                    _ => Paint::Linear(
                        stops,
                        from.unwrap_or((0.0, 0.0)),
                        to.unwrap_or((f64::INFINITY, f64::INFINITY)),
                    ),
                })
            }
            _ => None,
        },
        _ => None,
    }
}

/// `Brush.verticalGradient(…)` and its likes.
pub fn brush_call(name: &str, args: &Args) -> Option<Val> {
    let way = match name {
        "verticalGradient" | "horizontalGradient" | "linearGradient" => "linear",
        "radialGradient" => "radial",
        "sweepGradient" => "sweep",
        _ => return None,
    };
    let given = args.named(match name {
        "verticalGradient" => "colors startY endY tileMode",
        "horizontalGradient" => "colors startX endX tileMode",
        "linearGradient" => "colors start end tileMode",
        "radialGradient" => "colors center radius tileMode",
        _ => "colors center",
    });
    // `0.5f to Color.Red` one by one, or a list of colors.
    let pairs: Vec<Val> = args
        .all
        .iter()
        .filter(|(name, _)| name.as_deref().is_none_or(|name| name == "colorStops"))
        .flat_map(|(_, value)| match value {
            Val::List(all) => all.borrow().clone(),
            other => vec![other.clone()],
        })
        .filter(|value| value.is_thing("Pair"))
        .collect();
    let stops = if pairs.is_empty() {
        given.val("colors")
    } else {
        Val::list(pairs)
    };
    let number = |name: &str, or: f64| given.float(name).unwrap_or(or);
    let far = f64::INFINITY;
    let (from, to) = match name {
        "verticalGradient" => (
            offset(0.0, number("startY", 0.0)),
            offset(0.0, number("endY", far)),
        ),
        "horizontalGradient" => (
            offset(number("startX", 0.0), 0.0),
            offset(number("endX", far), 0.0),
        ),
        "linearGradient" => (
            given.get("start").cloned().unwrap_or(offset(0.0, 0.0)),
            given.get("end").cloned().unwrap_or(offset(far, far)),
        ),
        _ => (given.val("center"), Val::Null),
    };
    // A gradient that ends where it begins would be no line at all.
    let to = if name == "verticalGradient" || name == "horizontalGradient" {
        match point_of(&to) {
            Some((x, y)) if x == 0.0 && y == 0.0 => offset(far, 0.0),
            _ => to,
        }
    } else {
        to
    };
    Some(Val::thing(
        "Brush",
        vec![
            ("way", Val::text(way)),
            ("stops", stops),
            ("from", from),
            ("to", to),
            ("radius", given.val("radius")),
        ],
    ))
}

/// The font and the sign of `Icons.Rounded.Home`.
pub fn sign_of(path: &str) -> Option<(&'static str, char)> {
    let mut words = path.rsplit('.');
    let name = words.next()?.replace('_', "").to_lowercase();
    let font = match words.next()? {
        "Outlined" => OUTLINED,
        "Rounded" => ROUNDED,
        _ => FILLED,
    };
    let line = SIGNS
        .lines()
        .find(|line| line.split(' ').next() == Some(&name))?;
    // A few signs stand elsewhere in each font. All others have one number.
    let place = [FILLED, OUTLINED, ROUNDED]
        .iter()
        .position(|one| *one == font)?;
    let codes: Vec<&str> = line.split(' ').skip(1).collect();
    let code = u32::from_str_radix(codes.get(place).or(codes.first())?, 16).ok()?;
    Some((font, char::from_u32(code)?))
}

/// How a picture fits its place, as CSS says it.
pub fn scale_of(value: &Val) -> &'static str {
    match value.word() {
        "Crop" => "cover",
        "FillBounds" => "fill",
        "None" => "none",
        "FillWidth" => "width",
        "FillHeight" => "height",
        "Inside" => "scale-down",
        _ => "contain",
    }
}

impl Run {
    /// What a painter, an icon, or the address of a picture shows.
    pub(crate) fn picture(&mut self, from: &Val, fit: &'static str, tint: Option<Color>) -> Kind {
        let color = tint.filter(|tint| !tint.none).map(Color::css);
        match from {
            Val::Lib(path) if path.starts_with("Icons") || path.contains(".Icons.") => {
                if let Some((font, sign)) = sign_of(path) {
                    if !self.ui.signs.contains(&font) {
                        self.ui.signs.push(font);
                    }
                    let color = color.unwrap_or_else(|| "currentColor".to_owned());
                    return Kind::Sign(font, sign, color, path.contains("AutoMirrored"));
                }
                self.miss(path);
                Kind::Picture(String::new(), "none")
            }
            Val::Lib(path) => {
                let mut words = path.rsplit('.');
                let name = words.next().unwrap_or("");
                let kind = words.next().unwrap_or("");
                if kind == "drawable" || kind == "mipmap" {
                    let resources = self.resources.clone();
                    if let Some(drawing) = resources.drawing(name, self.dark) {
                        return shown(&drawing, fit, color);
                    }
                }
                self.miss(path);
                Kind::Picture(String::new(), fit)
            }
            Val::Thing(thing) => match &*thing.kind {
                "Vector" => {
                    let number = |name: &str| from.part(name).and_then(|n| n.float());
                    let (w, h) = (
                        number("across").unwrap_or(24.0),
                        number("down").unwrap_or(24.0),
                    );
                    let lines = from.part("lines").map(|l| l.shown()).unwrap_or_default();
                    Kind::Lines(lines, (w, h), fit, color)
                }
                "Bitmap" => super::super::views::bitmap::drawn(from, fit, color),
                "ColorPainter" => {
                    let paint = given(from, "color", 0).and_then(|color| paint_of(&color));
                    let color = paint.map_or_else(String::new, |paint| paint.css());
                    let lines = format!("<rect width=\"100%\" height=\"100%\" fill=\"{color}\"/>");
                    Kind::Lines(lines, (24.0, 24.0), "fill", None)
                }
                // `ImageRequest.Builder(context).data(url).build()`
                _ => {
                    let data = ["data", "model", "url", "image", "0"]
                        .iter()
                        .find_map(|name| from.part(name));
                    match data {
                        Some(data) if !data.is_nothing() => self.picture(&data, fit, tint),
                        _ => Kind::Picture(String::new(), fit),
                    }
                }
            },
            Val::Text(address) => Kind::Picture(address.to_string(), fit),
            _ => Kind::Picture(String::new(), fit),
        }
    }

    /// `drawCircle(…)` and everything else that paints or helps with it.
    pub(super) fn paint_method(
        &mut self,
        on: &Val,
        name: &str,
        args: &Args,
    ) -> Result<Option<Val>, Leave> {
        let Val::Thing(thing) = on else {
            return Ok(None);
        };
        match &*thing.kind {
            "DrawScope" => return self.draw_method(on, name, args),
            "Path" => return Ok(path_method(on, name, args)),
            "Vector builder" => {
                let mut lines = on.part("lines").map(|l| l.shown()).unwrap_or_default();
                match name {
                    "path" | "addPath" => {
                        let path = Val::thing("Path", vec![("d", Val::text(""))]);
                        let given = args.named(
                            "name fill fillAlpha stroke strokeAlpha strokeLineWidth \
                             strokeLineCap strokeLineJoin strokeLineMiter pathFillType pathBuilder",
                        );
                        let work = args.last();
                        if work.is_function() {
                            self.call_on(&work, Some(path.clone()), Args::default())?;
                        }
                        let d = path.part("d").map(|d| d.shown()).unwrap_or_default();
                        let paint = |name: &str| {
                            let paint = given.get(name).and_then(paint_of)?;
                            Some(paint.color().css())
                        };
                        let fill = paint("fill").unwrap_or_else(|| {
                            if given.get("stroke").is_some() {
                                "none".to_owned()
                            } else {
                                "currentColor".to_owned()
                            }
                        });
                        let _ = write!(lines, "<path d=\"{d}\" fill=\"{fill}\"");
                        if let Some(line) = paint("stroke") {
                            let width = given.float("strokeLineWidth").unwrap_or(1.0);
                            let round = given.val("strokeLineCap").word().to_lowercase();
                            let _ = write!(
                                lines,
                                " stroke=\"{line}\" stroke-width=\"{width}\" \
                                 stroke-linecap=\"{round}\" stroke-linejoin=\"round\""
                            );
                        }
                        lines.push_str("/>");
                    }
                    "group" => {
                        self.call_on(&args.last(), Some(on.clone()), Args::default())?;
                        return Ok(Some(on.clone()));
                    }
                    "build" => {
                        let part = |name: &str| on.part(name).unwrap_or(Val::Float(24.0));
                        return Ok(Some(Val::thing(
                            "Vector",
                            vec![
                                ("lines", Val::text(lines)),
                                ("across", part("viewportWidth")),
                                ("down", part("viewportHeight")),
                                ("defaultWidth", part("defaultWidth")),
                                ("defaultHeight", part("defaultHeight")),
                            ],
                        )));
                    }
                    _ => return Ok(None),
                }
                set_part(thing, "lines", Val::text(lines));
                return Ok(Some(on.clone()));
            }
            "Gestures" => {
                if name == "detectTapGestures" {
                    let given = args.named("onDoubleTap onLongPress onPress onTap");
                    for event in ["onTap", "onLongPress"] {
                        if let Some(work) = given.get(event) {
                            set_part(thing, event, work.clone());
                        }
                    }
                    return Ok(Some(Val::Unit));
                }
                if name.starts_with("detect") || name.starts_with("await") {
                    return Ok(Some(Val::Unit));
                }
            }
            _ => {}
        }
        Ok(None)
    }

    /// The lines of an `svg` that the app paints in a place of this size.
    pub(super) fn painted(&mut self, work: &Val, w: f64, h: f64) -> String {
        if super::super::views::view_of(work).is_some() {
            return self.painted_view(work, w, h).unwrap_or_default();
        }
        let scope = draw_scope(w * DENSITY, h * DENSITY);
        let before = std::mem::take(&mut self.ui.canvas);
        let ran = if work.is_thing("Pair") {
            // `drawWithCache { onDrawBehind { … } }`
            let work = work.part("first").unwrap_or(Val::Null);
            self.call_on(&work, Some(scope), Args::default())
        } else {
            self.call_on(work, Some(scope), Args::default())
        };
        if let Err(leave) = ran {
            self.note(&leave, "a drawing");
        }
        let lines = std::mem::replace(&mut self.ui.canvas, before);
        lines.concat()
    }

    fn draw_method(&mut self, on: &Val, name: &str, args: &Args) -> Result<Option<Val>, Leave> {
        let whole = on.part("size").unwrap_or_else(|| size(0.0, 0.0));
        let of = |value: &Val, a: &str, b: &str| {
            let part = |name: &str| value.part(name).and_then(|n| n.float()).unwrap_or(0.0);
            (part(a), part(b))
        };
        let (w, h) = of(&whole, "width", "height");
        let work = args.last();
        let mut line = String::new();
        match name {
            "drawContent" => {}
            "onDrawBehind" | "onDrawWithContent" => {
                self.call_on(&work, Some(on.clone()), Args::default())?;
            }
            "drawRect" | "drawRoundRect" | "drawOval" | "drawArc" => {
                let given = args.named(match name {
                    "drawRoundRect" => {
                        "color topLeft size cornerRadius style alpha colorFilter blendMode brush"
                    }
                    "drawArc" => {
                        "color startAngle sweepAngle useCenter topLeft size alpha style brush"
                    }
                    _ => "color topLeft size alpha style colorFilter blendMode brush",
                });
                let at = given
                    .get("topLeft")
                    .map_or((0.0, 0.0), |at| of(at, "x", "y"));
                let (w, h) = given
                    .get("size")
                    .map_or((w - at.0, h - at.1), |size| of(size, "width", "height"));
                let (x, y) = at;
                let look = self.look(&given, (x, y, w, h));
                let [x, y, w, h] = [x, y, w.max(0.0), h.max(0.0)].map(short);
                match name {
                    "drawRect" => {
                        let _ = write!(
                            line,
                            "<rect x=\"{x}\" y=\"{y}\" width=\"{w}\" height=\"{h}\" {look}/>"
                        );
                    }
                    "drawRoundRect" => {
                        let round = given.get("cornerRadius").map_or(0.0, |r| of(r, "x", "y").0);
                        let _ = write!(
                            line,
                            "<rect x=\"{x}\" y=\"{y}\" width=\"{w}\" height=\"{h}\" rx=\"{}\" {look}/>",
                            short(round)
                        );
                    }
                    _ => {
                        let rx = of(given.get("size").unwrap_or(&whole), "width", "height");
                        let (rx, ry) = (rx.0 / 2.0, rx.1 / 2.0);
                        let (cx, cy) = (at.0 + rx, at.1 + ry);
                        let sweep = given.float("sweepAngle").unwrap_or(360.0);
                        if name == "drawOval" || sweep.abs() >= 360.0 {
                            let _ = write!(
                                line,
                                "<ellipse cx=\"{}\" cy=\"{}\" rx=\"{}\" ry=\"{}\" {look}/>",
                                short(cx),
                                short(cy),
                                short(rx),
                                short(ry)
                            );
                        } else {
                            let from = given.float("startAngle").unwrap_or(0.0);
                            let d = arc(
                                (cx, cy),
                                (rx, ry),
                                from,
                                sweep,
                                given.is("useCenter", false),
                            );
                            let _ = write!(line, "<path d=\"{d}\" {look}/>");
                        }
                    }
                }
            }
            "drawCircle" => {
                let given =
                    args.named("color radius center alpha style colorFilter blendMode brush");
                let radius = given.float("radius").unwrap_or(w.min(h) / 2.0);
                let (x, y) = given
                    .get("center")
                    .map_or((w / 2.0, h / 2.0), |at| of(at, "x", "y"));
                let look = self.look(&given, (x - radius, y - radius, 2.0 * radius, 2.0 * radius));
                let [x, y, r] = [x, y, radius.max(0.0)].map(short);
                let _ = write!(line, "<circle cx=\"{x}\" cy=\"{y}\" r=\"{r}\" {look}/>");
            }
            "drawLine" => {
                let given = args.named(
                    "color start end strokeWidth cap pathEffect alpha colorFilter blendMode brush",
                );
                let (a, b) = given.get("start").map_or((0.0, 0.0), |at| of(at, "x", "y"));
                let (c, d) = given.get("end").map_or((0.0, 0.0), |at| of(at, "x", "y"));
                let paint = given.get("color").or(given.get("brush")).and_then(paint_of);
                let color = paint.map_or(Color::NONE, |paint| paint.color());
                let color = color.alpha(color.a * given.float("alpha").unwrap_or(1.0));
                let round = given.val("cap").word() == "Round";
                let _ = write!(
                    line,
                    "<path d=\"M{} {}L{} {}\" stroke=\"{}\" stroke-width=\"{}\" stroke-linecap=\"{}\"{}/>",
                    short(a), short(b), short(c), short(d),
                    color.css(),
                    short(given.float("strokeWidth").unwrap_or(1.0)),
                    if round { "round" } else { "butt" },
                    dashes(&given.val("pathEffect"))
                );
            }
            "drawPath" | "drawOutline" => {
                let given =
                    args.named("path color alpha style colorFilter blendMode brush outline");
                let path = given
                    .get("path")
                    .or(given.get("outline"))
                    .cloned()
                    .unwrap_or(Val::Null);
                if path.is_thing("Path") {
                    let look = self.look(&given, (0.0, 0.0, w, h));
                    let d = path.part("d").map(|d| d.shown()).unwrap_or_default();
                    let _ = write!(line, "<path d=\"{d}\" {look}/>");
                }
            }
            "drawPoints" => {
                let given = args.named("points pointMode color strokeWidth cap");
                let points = given.val("points").items().unwrap_or_default();
                let mut d = String::new();
                for (at, point) in points.iter().enumerate() {
                    let (x, y) = of(point, "x", "y");
                    let _ = write!(
                        d,
                        "{}{} {}",
                        if at == 0 { "M" } else { "L" },
                        short(x),
                        short(y)
                    );
                }
                let color = given.get("color").and_then(paint_of);
                let _ = write!(
                    line,
                    "<path d=\"{d}\" fill=\"none\" stroke=\"{}\" stroke-width=\"{}\" stroke-linecap=\"round\"/>",
                    color.map_or(Color::NONE, |paint| paint.color()).css(),
                    short(given.float("strokeWidth").unwrap_or(1.0))
                );
            }
            "rotate" | "scale" | "translate" | "inset" | "withTransform" | "clipRect"
            | "clipPath" => {
                let how = match name {
                    "rotate" => {
                        let given = args.named("degrees pivot block");
                        let (x, y) = given
                            .get("pivot")
                            .map_or((w / 2.0, h / 2.0), |at| of(at, "x", "y"));
                        let turn = given.float("degrees").unwrap_or(0.0);
                        format!("rotate({} {} {})", short(turn), short(x), short(y))
                    }
                    "translate" => {
                        let given = args.named("left top block");
                        let (x, y) = (given.float("left"), given.float("top"));
                        format!(
                            "translate({} {})",
                            short(x.unwrap_or(0.0)),
                            short(y.unwrap_or(0.0))
                        )
                    }
                    "scale" => {
                        let given = args.named("scaleX scaleY pivot block");
                        let x = given
                            .float("scaleX")
                            .or(args.first().float())
                            .unwrap_or(1.0);
                        let y = given.float("scaleY").unwrap_or(x);
                        let (a, b) = given
                            .get("pivot")
                            .map_or((w / 2.0, h / 2.0), |at| of(at, "x", "y"));
                        format!(
                            "translate({} {}) scale({} {})",
                            short(a - a * x),
                            short(b - b * y),
                            short(x),
                            short(y)
                        )
                    }
                    _ => String::new(),
                };
                self.ui.canvas.push(format!("<g transform=\"{how}\">"));
                self.call_on(&work, Some(on.clone()), Args::default())?;
                line.push_str("</g>");
            }
            "drawImage" | "drawText" | "draw" | "drawIntoCanvas" => {}
            _ => return Ok(None),
        }
        if !line.is_empty() {
            self.ui.canvas.push(line);
        }
        Ok(Some(Val::Unit))
    }

    /// The color and the kind of line of something that is painted.
    fn look(&mut self, given: &super::super::value::Given, _place: (f64, f64, f64, f64)) -> String {
        let paint = given.get("color").or(given.get("brush")).and_then(paint_of);
        let alpha = given.float("alpha").unwrap_or(1.0);
        let color = match &paint {
            None => "none".to_owned(),
            Some(Paint::Flat(color)) => color.alpha(color.a * alpha).css(),
            Some(paint) => self.gradient(&paint.clone().faded(alpha)),
        };
        let style = given.val("style");
        if !style.is_thing("Stroke") {
            return format!("fill=\"{color}\"");
        }
        let width = style.part("width").and_then(|w| w.float()).unwrap_or(1.0);
        let round = style.part("cap").is_some_and(|cap| cap.word() == "Round");
        let joins = style
            .part("join")
            .is_some_and(|join| join.word() == "Round");
        format!(
            "fill=\"none\" stroke=\"{color}\" stroke-width=\"{}\" stroke-linecap=\"{}\" stroke-linejoin=\"{}\"{}",
            short(width.max(1.0)),
            if round { "round" } else { "butt" },
            if joins { "round" } else { "miter" },
            dashes(&style.part("pathEffect").unwrap_or(Val::Null))
        )
    }

    /// Put a gradient into the drawing and give its name.
    fn gradient(&mut self, paint: &Paint) -> String {
        // The same gradient has the same name on every page: only what is new is sent.
        let id = super::number_of(format!("{paint:?}"));
        let (stops, open, close) = match paint {
            Paint::Linear(stops, from, to) => {
                let edge = |n: f64| {
                    if n.is_finite() {
                        short(n * DENSITY)
                    } else {
                        "100%".to_owned()
                    }
                };
                let open = format!(
                    "<linearGradient id=\"g{id}\" gradientUnits=\"userSpaceOnUse\" x1=\"{}\" y1=\"{}\" x2=\"{}\" y2=\"{}\">",
                    edge(from.0), edge(from.1), edge(to.0), edge(to.1)
                );
                (stops, open, "</linearGradient>")
            }
            Paint::Radial(stops, at, radius) => {
                let mut open = format!("<radialGradient id=\"g{id}\"");
                if let (Some(at), Some(radius)) = (at, radius) {
                    let _ = write!(
                        open,
                        " gradientUnits=\"userSpaceOnUse\" cx=\"{}\" cy=\"{}\" r=\"{}\"",
                        short(at.0 * DENSITY),
                        short(at.1 * DENSITY),
                        short(radius * DENSITY)
                    );
                }
                open.push('>');
                (stops, open, "</radialGradient>")
            }
            other => return other.color().css(),
        };
        let mut all = open;
        let last = stops.len().saturating_sub(1).max(1) as f64;
        for (nth, stop) in stops.iter().enumerate() {
            let at = stop.at.unwrap_or(nth as f64 / last);
            let _ = write!(
                all,
                "<stop offset=\"{}\" stop-color=\"{}\"/>",
                short(at),
                stop.color.css()
            );
        }
        all.push_str(close);
        self.ui.canvas.push(all);
        format!("url(#g{id})")
    }
}

/// A picture of the app as something to show.
fn shown(drawing: &Rc<Drawing>, fit: &'static str, tint: Option<String>) -> Kind {
    match &**drawing {
        Drawing::Lines(lines, w, h) => Kind::Lines(lines.clone(), (*w, *h), fit, tint),
        Drawing::Picture(data) => match tint {
            // A picture in one color is a hole in that color.
            Some(color) => Kind::Markup(format!(
                "<div class=\"mask\" style=\"background:{color};-webkit-mask-image:url({data})\"></div>"
            )),
            None => Kind::Picture(data.clone(), fit),
        },
    }
}

fn draw_scope(w: f64, h: f64) -> Val {
    Val::thing(
        "DrawScope",
        vec![
            ("size", size(w, h)),
            ("density", Val::Float(DENSITY)),
            ("fontScale", Val::Float(1.0)),
            ("layoutDirection", Val::Lib("LayoutDirection.Ltr".into())),
        ],
    )
}

fn dashes(effect: &Val) -> String {
    let Some(all) = given(effect, "intervals", 0).and_then(|all| all.items()) else {
        return String::new();
    };
    let all: Vec<String> = all.iter().filter_map(|n| n.float()).map(short).collect();
    format!(" stroke-dasharray=\"{}\"", all.join(" "))
}

/// A part of an ellipse, from an angle on, clockwise from the right.
pub fn arc(at: (f64, f64), r: (f64, f64), from: f64, sweep: f64, whole: bool) -> String {
    let point = |angle: f64| {
        let turn = angle.to_radians();
        (at.0 + r.0 * turn.cos(), at.1 + r.1 * turn.sin())
    };
    let (a, b) = (point(from), point(from + sweep));
    let start = if whole {
        format!(
            "M{} {}L{} {}",
            short(at.0),
            short(at.1),
            short(a.0),
            short(a.1)
        )
    } else {
        format!("M{} {}", short(a.0), short(a.1))
    };
    format!(
        "{start}A{} {} 0 {} {} {} {}{}",
        short(r.0),
        short(r.1),
        u8::from(sweep.abs() > 180.0),
        u8::from(sweep > 0.0),
        short(b.0),
        short(b.1),
        if whole { "Z" } else { "" }
    )
}

/// `path.lineTo(x, y)`: the lines are kept as `svg` writes them.
fn path_method(on: &Val, name: &str, args: &Args) -> Option<Val> {
    let Val::Thing(thing) = on else {
        return None;
    };
    let numbers: Vec<f64> = args
        .all
        .iter()
        .filter_map(|(_, value)| value.float())
        .collect();
    let mut d = on.part("d").map(|d| d.shown()).unwrap_or_default();
    let sign = match name {
        "moveTo" => "M",
        "moveToRelative" | "relativeMoveTo" => "m",
        "lineTo" => "L",
        "lineToRelative" | "relativeLineTo" => "l",
        "horizontalLineTo" => "H",
        "horizontalLineToRelative" => "h",
        "verticalLineTo" => "V",
        "verticalLineToRelative" => "v",
        "quadraticTo" | "quadTo" | "quadraticBezierTo" => "Q",
        "quadraticToRelative" | "relativeQuadraticTo" | "relativeQuadraticBezierTo" => "q",
        "cubicTo" | "curveTo" => "C",
        "curveToRelative" | "relativeCubicTo" => "c",
        "reflectiveCurveTo" => "S",
        "reflectiveCurveToRelative" => "s",
        "reflectiveQuadTo" => "T",
        "close" => "Z",
        "reset" | "rewind" => {
            set_part(thing, "d", Val::text(""));
            return Some(Val::Unit);
        }
        "arcTo" | "arcToRelative" if args.len() == 7 => {
            let on = |at: usize| u8::from(args.at(at).is_true());
            let n = |at: usize| short(args.at(at).float().unwrap_or(0.0));
            let _ = write!(
                d,
                "{}{} {} {} {} {} {} {}",
                if name == "arcTo" { "A" } else { "a" },
                n(0),
                n(1),
                n(2),
                on(3),
                on(4),
                n(5),
                n(6)
            );
            set_part(thing, "d", Val::text(d));
            return Some(on_done());
        }
        "addRect" | "addRoundRect" | "addOval" | "arcTo" | "addArc" => {
            let rect = args.first();
            let part = |name: &str| rect.part(name).and_then(|n| n.float()).unwrap_or(0.0);
            let (l, t, r, b) = (part("left"), part("top"), part("right"), part("bottom"));
            if name == "addOval" {
                d.push_str(&arc(
                    ((l + r) / 2.0, (t + b) / 2.0),
                    ((r - l) / 2.0, (b - t) / 2.0),
                    0.0,
                    359.99,
                    false,
                ));
                d.push('Z');
            } else if name == "arcTo" || name == "addArc" {
                let from = args.at(1).float().unwrap_or(0.0);
                let sweep = args.at(2).float().unwrap_or(0.0);
                let part = arc(
                    ((l + r) / 2.0, (t + b) / 2.0),
                    ((r - l) / 2.0, (b - t) / 2.0),
                    from,
                    sweep,
                    false,
                );
                // Go on from where the path is.
                d.push_str(&if d.is_empty() {
                    part
                } else {
                    part.replacen('M', "L", 1)
                });
            } else {
                let _ = write!(
                    d,
                    "M{} {}H{}V{}H{}Z",
                    short(l),
                    short(t),
                    short(r),
                    short(b),
                    short(l)
                );
            }
            set_part(thing, "d", Val::text(d));
            return Some(on_done());
        }
        "addPath" | "op" => {
            if let Some(more) = args.first().part("d") {
                d.push_str(&more.shown());
            }
            set_part(thing, "d", Val::text(d));
            return Some(on_done());
        }
        _ => return None,
    };
    d.push_str(sign);
    let numbers: Vec<String> = numbers.into_iter().map(short).collect();
    d.push_str(&numbers.join(" "));
    set_part(thing, "d", Val::text(d));
    Some(on_done())
}

fn on_done() -> Val {
    Val::Bool(true)
}

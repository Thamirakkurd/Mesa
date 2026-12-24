//! What Compose can say about the place and the look of something.

use std::fmt::Write;

use super::color::Color;
use super::value::Val;

#[derive(Debug, Clone, PartialEq)]
pub enum Paint {
    Flat(Color),
    /// Where it begins and ends. Numbers that are not finite mean the edges.
    Linear(Vec<Stop>, (f64, f64), (f64, f64)),
    /// The middle and how far it reaches, if the app says so.
    Radial(Vec<Stop>, Option<(f64, f64)>, Option<f64>),
    Sweep(Vec<Stop>),
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Stop {
    pub at: Option<f64>,
    pub color: Color,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Corner {
    Dp(f64),
    /// Of the shorter side.
    Percent(f64),
}

/// The corners from the top at the start, clockwise.
#[derive(Debug, Clone, PartialEq)]
pub enum Shape {
    Round([Corner; 4]),
    Cut([Corner; 4]),
}

/// What an action is told.
#[derive(Clone)]
pub enum Tell {
    Nothing,
    /// The words that were typed.
    Words,
    /// The words, with where the cursor stands.
    Field,
    Bool(bool),
    /// A number from the first to the second.
    Number(f64, f64),
    /// The page of a pager that was swiped to.
    Page(Val),
    /// How far the finger went down, to someone who follows it: `NestedScrollConnection`.
    Pull,
    /// This value.
    Value(Val),
}

#[derive(Clone)]
pub enum Mod {
    /// At the start, the top, the end and the bottom.
    Padding([f64; 4]),
    /// `true`: also if there is no room for it.
    Width(f64, bool),
    Height(f64, bool),
    AtLeast(Option<f64>, Option<f64>),
    AtMost(Option<f64>, Option<f64>),
    FillWidth(f64),
    FillHeight(f64),
    WrapWidth(&'static str),
    WrapHeight(&'static str),
    Weight(f64, bool),
    /// `true`: from right to left, with everything in it.
    Direction(bool),
    /// Two words for down and across, as in CSS.
    Align(Option<&'static str>, Option<&'static str>),
    MatchParent,
    Aspect(f64),
    Offset(f64, f64),
    Paint(Paint, Shape),
    Border(f64, Paint, Shape),
    Clip(Shape),
    Shadow(f64, Shape, Option<Color>),
    Alpha(f64),
    Rotate(f64),
    /// Around the x and the y axis.
    Tilt(f64, f64),
    Scale(f64, f64),
    /// The point around which it is turned and scaled, from 0 to 1.
    Origin(f64, f64),
    Blur(f64),
    /// Glass: how much of what is behind it is blurred, and its own color.
    Glass(f64, Color),
    On(&'static str, Val, Tell),
    /// `true`: up and down.
    Scroll(bool),
    /// Something painted by the app. `true`: behind the content.
    Draw(Val, bool),
    Order(f64),
    /// As wide or as high as the content needs at least or at most.
    Intrinsic {
        wide: bool,
        least: bool,
    },
    Label(String),
    /// It stands at a corner and takes no room.
    MatchCorner,
    /// It stays at the top while the rest of the list goes on.
    Sticky,
    /// So many columns of a grid.
    Span(i64),
    /// Touches do not go through it.
    Solid,
    /// It comes in softly when it is new.
    Appears,
    /// It changes little by little.
    Moves,
}

pub const RECT: Shape = Shape::Round([Corner::Dp(0.0); 4]);
pub const CIRCLE: Shape = Shape::Round([Corner::Percent(50.0); 4]);

pub fn round(dp: f64) -> Shape {
    Shape::Round([Corner::Dp(dp); 4])
}

impl Corner {
    fn css(self) -> String {
        match self {
            Self::Dp(dp) => format!("{}px", short(dp)),
            // A circle, or round ends for what is wider than high.
            Self::Percent(p) if p >= 50.0 => "999px".to_owned(),
            Self::Percent(p) => format!("{}%", short(p)),
        }
    }
}

impl Shape {
    pub fn is_rect(&self) -> bool {
        match self {
            Self::Round(all) | Self::Cut(all) => all
                .iter()
                .all(|one| matches!(one, Corner::Dp(dp) if *dp <= 0.0)),
        }
    }

    /// The styles that give a box this shape.
    pub fn css(&self) -> String {
        if self.is_rect() {
            return String::new();
        }
        match self {
            Self::Round(all) => {
                let [a, b, c, d] = all.map(Corner::css);
                if a == b && b == c && c == d {
                    return format!("border-radius:{a};");
                }
                format!("border-radius:{a} {b} {c} {d};")
            }
            Self::Cut(all) => {
                let [a, b, c, d] = all.map(|corner| match corner {
                    Corner::Dp(dp) => format!("{}px", short(dp)),
                    Corner::Percent(p) => format!("{}%", short(p)),
                });
                format!(
                    "clip-path:polygon({a} 0,calc(100% - {b}) 0,100% {b},100% calc(100% - {c}),\
                     calc(100% - {c}) 100%,{d} 100%,0 calc(100% - {d}),0 {a});"
                )
            }
        }
    }
}

impl Paint {
    pub fn is_nothing(&self) -> bool {
        matches!(self, Self::Flat(color) if color.none || color.a == 0.0)
    }

    /// The color, or the one in the middle.
    pub fn color(&self) -> Color {
        match self {
            Self::Flat(color) => *color,
            Self::Linear(stops, ..) | Self::Radial(stops, ..) | Self::Sweep(stops) => stops
                .get(stops.len() / 2)
                .map_or(Color::NONE, |stop| stop.color),
        }
    }

    pub fn faded(self, alpha: f64) -> Self {
        let fade = |stops: Vec<Stop>| {
            let faded = stops.into_iter().map(|stop| Stop {
                color: stop.color.alpha(stop.color.a * alpha),
                ..stop
            });
            faded.collect()
        };
        match self {
            Self::Flat(color) => Self::Flat(color.alpha(color.a * alpha)),
            Self::Linear(stops, from, to) => Self::Linear(fade(stops), from, to),
            Self::Radial(stops, at, far) => Self::Radial(fade(stops), at, far),
            Self::Sweep(stops) => Self::Sweep(fade(stops)),
        }
    }

    pub fn css(&self) -> String {
        match self {
            Self::Flat(color) => color.css(),
            Self::Linear(stops, from, to) => {
                let (dx, dy) = way(*from, *to);
                // Compose goes from corner to corner, and so does `to bottom right`.
                let to = match (dx.abs() < 1e-6, dy.abs() < 1e-6) {
                    (true, _) if dy < 0.0 => "to top".to_owned(),
                    (true, _) => "to bottom".to_owned(),
                    (_, true) if dx < 0.0 => "to left".to_owned(),
                    (_, true) => "to right".to_owned(),
                    _ if !(from.0.is_finite() && to.0.is_finite() && to.1.is_finite()) => {
                        let down = if dy > 0.0 { "bottom" } else { "top" };
                        let right = if dx > 0.0 { "right" } else { "left" };
                        format!("to {down} {right}")
                    }
                    _ => format!("{}deg", short(dx.atan2(-dy).to_degrees())),
                };
                format!("linear-gradient({to},{})", stops_css(stops, 1.0))
            }
            Self::Radial(stops, at, far) => {
                let far = far.filter(|far| far.is_finite());
                let size = far.map_or("closest-side".to_owned(), |far| format!("{}px", short(far)));
                let at = at.filter(|at| at.0.is_finite() && at.1.is_finite());
                let at = at.map_or("center".to_owned(), |(x, y)| {
                    format!("{}px {}px", short(x), short(y))
                });
                let shape = if far.is_some() { "circle " } else { "" };
                format!(
                    "radial-gradient({shape}{size} at {at},{})",
                    stops_css(stops, 1.0)
                )
            }
            Self::Sweep(stops) => {
                format!("conic-gradient(from 90deg,{})", stops_css(stops, 1.0))
            }
        }
    }
}

/// From where to where a gradient goes, as 1, 0 and -1 for the edges.
fn way(from: (f64, f64), to: (f64, f64)) -> (f64, f64) {
    let between = |from: f64, to: f64| match (from.is_finite(), to.is_finite()) {
        (true, true) => to - from,
        (true, false) => 1.0,
        (false, true) => -1.0,
        (false, false) => 0.0,
    };
    (between(from.0, to.0), between(from.1, to.1))
}

fn stops_css(stops: &[Stop], times: f64) -> String {
    let mut css = String::new();
    for stop in stops {
        if !css.is_empty() {
            css.push(',');
        }
        css.push_str(&stop.color.css());
        if let Some(at) = stop.at {
            let _ = write!(css, " {}%", short(at * 100.0 * times));
        }
    }
    if stops.len() == 1 {
        css = format!("{css},{css}");
    }
    css
}

/// A number with at most three digits after the point.
pub fn short(n: f64) -> String {
    let n = (n * 1000.0).round() / 1000.0;
    if n == 0.0 {
        return "0".to_owned();
    }
    n.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shapes_and_paints_as_css() {
        assert_eq!(round(12.0).css(), "border-radius:12px;");
        assert_eq!(RECT.css(), "");
        let top = Shape::Round([
            Corner::Dp(8.0),
            Corner::Dp(8.0),
            Corner::Dp(0.0),
            Corner::Dp(0.0),
        ]);
        assert_eq!(top.css(), "border-radius:8px 8px 0px 0px;");
        let stop = |name: &str, at| Stop {
            at,
            color: Color::known(name).expect("color"),
        };
        let stops = vec![stop("Black", Some(0.0)), stop("White", Some(0.5))];
        let down = Paint::Linear(stops, (0.0, 0.0), (0.0, f64::INFINITY));
        assert_eq!(
            down.css(),
            "linear-gradient(to bottom,#000000 0%,#ffffff 50%)"
        );
    }
}

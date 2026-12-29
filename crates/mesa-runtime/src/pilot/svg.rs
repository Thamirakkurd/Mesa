//! Small SVG pictures as finger strokes. A model writes them quickly and briefly, and does not
//! have to work out where every point lies on the screen.

use std::f64::consts::{FRAC_PI_2, TAU};

type Point = (f64, f64);

/// Distance between two touches on a curve, in pixels.
const STEP: f64 = 16.0;
const MAX_CHARS: usize = 40_000;
const MAX_STROKES: usize = 200;
const MAX_POINTS: usize = 8_000;

enum Piece {
    Line(Point),
    /// Two handles and the end.
    Curve(Point, Point, Point),
}

/// One line of the picture, drawn without lifting the finger.
struct Outline {
    start: Point,
    pieces: Vec<Piece>,
}

impl Outline {
    fn new(start: Point) -> Self {
        Self {
            start,
            pieces: Vec::new(),
        }
    }

    fn through(points: &[Point], closed: bool) -> Option<Self> {
        let (first, rest) = points.split_first()?;
        let mut outline = Self::new(*first);
        outline.pieces.extend(rest.iter().copied().map(Piece::Line));
        if closed {
            outline.pieces.push(Piece::Line(*first));
        }
        Some(outline)
    }

    fn oval((x, y): Point, radii: Point) -> Self {
        let (right, left) = ((x + radii.0, y), (x - radii.0, y));
        let mut outline = Self::new(right);
        outline.pieces = arc(right, radii, 0.0, false, true, left);
        outline
            .pieces
            .extend(arc(left, radii, 0.0, false, true, right));
        outline
    }

    /// The points along it after `place` moved everything. `steps` tells how many a curve of
    /// some length gets.
    fn points(&self, place: impl Fn(Point) -> Point, steps: impl Fn(f64) -> u32) -> Vec<Point> {
        let mut at = place(self.start);
        let mut points = vec![at];
        for piece in &self.pieces {
            match piece {
                Piece::Line(to) => {
                    at = place(*to);
                    points.push(at);
                }
                Piece::Curve(a, b, to) => {
                    let (from, a, b, to) = (at, place(*a), place(*b), place(*to));
                    let length = distance(from, a) + distance(a, b) + distance(b, to);
                    let steps = steps(length).max(1);
                    for step in 1..=steps {
                        let t = f64::from(step) / f64::from(steps);
                        let u = 1.0 - t;
                        let mix = |from: f64, a: f64, b: f64, to: f64| {
                            u * u * u * from
                                + 3.0 * u * u * t * a
                                + 3.0 * u * t * t * b
                                + t * t * t * to
                        };
                        points.push((mix(from.0, a.0, b.0, to.0), mix(from.1, a.1, b.1, to.1)));
                    }
                    at = to;
                }
            }
        }
        points
    }
}

fn distance(a: Point, b: Point) -> f64 {
    (a.0 - b.0).hypot(a.1 - b.1)
}

/// The lines of a picture, as large as they fit between two corners of the screen. `svg` is a
/// whole SVG or only the data of a path. Its own size and units do not matter.
pub fn strokes(
    svg: &str,
    (left, top): (i32, i32),
    (right, bottom): (i32, i32),
) -> Result<Vec<Vec<(i32, i32)>>, String> {
    if svg.len() > MAX_CHARS {
        return Err(format!(
            "svg: at most {MAX_CHARS} characters; draw it in parts"
        ));
    }
    let outlines = if svg.trim_start().starts_with('<') {
        elements(svg)?
    } else {
        path(svg)?
    };
    if outlines.is_empty() {
        return Err("svg: there is nothing to draw in it".to_owned());
    }
    if outlines.len() > MAX_STROKES {
        return Err(format!(
            "svg: {} lines; at most {MAX_STROKES}",
            outlines.len()
        ));
    }
    let (mut low, mut high) = ((f64::MAX, f64::MAX), (f64::MIN, f64::MIN));
    for (x, y) in outlines
        .iter()
        .flat_map(|outline| outline.points(|point| point, |_| 24))
    {
        low = (low.0.min(x), low.1.min(y));
        high = (high.0.max(x), high.1.max(y));
    }
    let size = (high.0 - low.0, high.1 - low.1);
    let space = (f64::from(right - left), f64::from(bottom - top));
    let fit = |space: f64, size: f64| {
        if size > 1e-9 {
            space / size
        } else {
            f64::INFINITY
        }
    };
    let scale = fit(space.0, size.0).min(fit(space.1, size.1));
    let scale = if scale.is_finite() { scale } else { 1.0 };
    let middle = (low.0 + size.0 / 2.0, low.1 + size.1 / 2.0);
    let place = |(x, y): Point| {
        (
            f64::from(left) + space.0 / 2.0 + (x - middle.0) * scale,
            f64::from(top) + space.1 / 2.0 + (y - middle.1) * scale,
        )
    };
    let mut total = 0;
    let mut strokes = Vec::with_capacity(outlines.len());
    for outline in &outlines {
        let points = outline.points(place, |length| (length / STEP).ceil().min(400.0) as u32);
        let mut stroke: Vec<(i32, i32)> = points
            .into_iter()
            .map(|(x, y)| (x.round() as i32, y.round() as i32))
            .collect();
        stroke.dedup();
        if let [(x, y)] = stroke[..] {
            // A finger that does not move at all leaves no dot in many apps.
            stroke.push((x + 1, y));
        }
        total += stroke.len();
        strokes.push(stroke);
    }
    if total > MAX_POINTS {
        return Err(format!(
            "svg: {total} points; at most {MAX_POINTS}, so draw it in parts"
        ));
    }
    Ok(strokes)
}

/// Every shape in an SVG, in its order.
fn elements(svg: &str) -> Result<Vec<Outline>, String> {
    let mut all = Vec::new();
    let mut rest = svg;
    while let Some(at) = rest.find('<') {
        rest = &rest[at + 1..];
        if let Some(comment) = rest.strip_prefix("!--") {
            rest = comment.find("-->").map_or("", |end| &comment[end + 3..]);
            continue;
        }
        let end = rest.find('>').ok_or("svg: a tag is not closed")?;
        let tag = &rest[..end];
        rest = &rest[end + 1..];
        let name_end = tag
            .find(|c: char| c.is_whitespace() || c == '/')
            .unwrap_or(tag.len());
        let (name, tag) = tag.split_at(name_end);
        if attribute(tag, "transform").is_some() {
            return Err("svg: transform does not work here; write the final numbers".to_owned());
        }
        let number = |key: &str| {
            attribute(tag, key)
                .and_then(|value| value.trim().trim_end_matches("px").parse::<f64>().ok())
                .filter(|number| number.is_finite())
        };
        let place = |key: &str| number(key).unwrap_or(0.0);
        let size = |key: &str| {
            number(key)
                .filter(|size| *size > 0.0)
                .ok_or_else(|| format!("svg: <{name}> needs a positive {key}"))
        };
        match name {
            "path" => {
                all.extend(path(
                    attribute(tag, "d").ok_or("svg: <path> has no d attribute")?,
                )?);
            }
            "circle" => {
                let r = size("r")?;
                all.push(Outline::oval((place("cx"), place("cy")), (r, r)));
            }
            "ellipse" => {
                let radii = (size("rx")?, size("ry")?);
                all.push(Outline::oval((place("cx"), place("cy")), radii));
            }
            "line" => {
                let ends = [(place("x1"), place("y1")), (place("x2"), place("y2"))];
                all.extend(Outline::through(&ends, false));
            }
            "rect" => {
                let (x, y) = (place("x"), place("y"));
                let (right, bottom) = (x + size("width")?, y + size("height")?);
                let corners = [(x, y), (right, y), (right, bottom), (x, bottom)];
                all.extend(Outline::through(&corners, true));
            }
            "polyline" | "polygon" => {
                let mut read = Reader(attribute(tag, "points").unwrap_or_default());
                let mut points = Vec::new();
                read.skip();
                while !read.0.is_empty() || points.is_empty() {
                    let point = read.point((0.0, 0.0));
                    points.push(
                        point.ok_or_else(|| format!("svg: <{name}> needs points as x,y pairs"))?,
                    );
                    read.skip();
                }
                all.extend(Outline::through(&points, name == "polygon"));
            }
            "text" | "use" | "image" => {
                return Err(format!(
                    "svg: <{name}> cannot be drawn; use path, circle, ellipse, line, polyline, \
                     polygon and rect"
                ));
            }
            _ => {}
        }
    }
    Ok(all)
}

/// The value of one attribute in the rest of a tag.
fn attribute<'a>(tag: &'a str, name: &str) -> Option<&'a str> {
    let mut rest = tag;
    loop {
        let equals = rest.find('=')?;
        let key = rest[..equals].trim().rsplit(char::is_whitespace).next();
        let value = rest[equals + 1..].trim_start();
        let quote = value.chars().next().filter(|c| matches!(c, '"' | '\''))?;
        let value = &value[1..];
        let end = value.find(quote)?;
        if key == Some(name) {
            return Some(&value[..end]);
        }
        rest = &value[end + 1..];
    }
}

/// Reads numbers and letters of a path.
struct Reader<'a>(&'a str);

impl Reader<'_> {
    fn skip(&mut self) {
        self.0 = self
            .0
            .trim_start_matches(|c: char| c.is_whitespace() || c == ',');
    }

    fn letter(&mut self) -> Option<char> {
        self.skip();
        let letter = self.0.chars().next().filter(char::is_ascii_alphabetic)?;
        self.0 = &self.0[1..];
        Some(letter)
    }

    /// Numbers may stand without a gap, such as `1.5.5-2`.
    fn number(&mut self) -> Option<f64> {
        self.skip();
        let bytes = self.0.as_bytes();
        let digits = |mut at: usize| {
            while bytes.get(at).is_some_and(u8::is_ascii_digit) {
                at += 1;
            }
            at
        };
        let sign = |at: usize| at + usize::from(matches!(bytes.get(at), Some(b'+' | b'-')));
        let mut end = digits(sign(0));
        if bytes.get(end) == Some(&b'.') {
            end = digits(end + 1);
        }
        if matches!(bytes.get(end), Some(b'e' | b'E')) {
            let from = sign(end + 1);
            let to = digits(from);
            if to > from {
                end = to;
            }
        }
        let (number, rest) = self.0.split_at(end);
        let number = number
            .parse()
            .ok()
            .filter(|number: &f64| number.is_finite())?;
        self.0 = rest;
        Some(number)
    }

    fn point(&mut self, base: Point) -> Option<Point> {
        Some((self.number()? + base.0, self.number()? + base.1))
    }

    /// The two switches of an arc may stand without a gap too.
    fn switch(&mut self) -> Option<bool> {
        self.skip();
        let on = match self.0.as_bytes().first()? {
            b'0' => false,
            b'1' => true,
            _ => return None,
        };
        self.0 = &self.0[1..];
        Some(on)
    }
}

/// The lines in the `d` of a path.
fn path(data: &str) -> Result<Vec<Outline>, String> {
    let mut read = Reader(data);
    let mut all: Vec<Outline> = Vec::new();
    let (mut at, mut start) = ((0.0, 0.0), (0.0, 0.0));
    let mut command = ' ';
    // The last handle, which S and T continue, and whether it was one of a cubic curve.
    let mut handle: Option<(bool, Point)> = None;
    loop {
        read.skip();
        if read.0.is_empty() {
            return Ok(all);
        }
        command = match (read.letter(), command) {
            (Some(letter), _) => letter,
            // More numbers repeat the command, and after a move they are lines.
            (None, 'M') => 'L',
            (None, 'm') => 'l',
            (None, 'Z' | 'z' | ' ') => return Err("svg: a path begins with M".to_owned()),
            (None, same) => same,
        };
        let kind = command.to_ascii_uppercase();
        if kind != 'M' && all.is_empty() {
            return Err("svg: a path begins with M".to_owned());
        }
        let base = if command.is_ascii_lowercase() {
            at
        } else {
            (0.0, 0.0)
        };
        let before = handle.take();
        let mirrored = |cubic: bool| match before {
            Some((was, point)) if was == cubic => (2.0 * at.0 - point.0, 2.0 * at.1 - point.1),
            _ => at,
        };
        // A curve with one handle, written as one with two.
        let quadratic = |q: Point, to: Point| {
            let toward = |end: Point| {
                (
                    end.0 + (q.0 - end.0) * 2.0 / 3.0,
                    end.1 + (q.1 - end.1) * 2.0 / 3.0,
                )
            };
            Piece::Curve(toward(at), toward(to), to)
        };
        let next = (|| {
            Some(match kind {
                'M' => (read.point(base)?, Vec::new()),
                'Z' => (start, vec![Piece::Line(start)]),
                'L' => {
                    let to = read.point(base)?;
                    (to, vec![Piece::Line(to)])
                }
                'H' => {
                    let to = (read.number()? + base.0, at.1);
                    (to, vec![Piece::Line(to)])
                }
                'V' => {
                    let to = (at.0, read.number()? + base.1);
                    (to, vec![Piece::Line(to)])
                }
                'C' | 'S' => {
                    let a = if kind == 'C' {
                        read.point(base)?
                    } else {
                        mirrored(true)
                    };
                    let (b, to) = (read.point(base)?, read.point(base)?);
                    handle = Some((true, b));
                    (to, vec![Piece::Curve(a, b, to)])
                }
                'Q' | 'T' => {
                    let q = if kind == 'Q' {
                        read.point(base)?
                    } else {
                        mirrored(false)
                    };
                    let to = read.point(base)?;
                    handle = Some((false, q));
                    (to, vec![quadratic(q, to)])
                }
                'A' => {
                    let radii = (read.number()?, read.number()?);
                    let turn = read.number()?;
                    let (large, sweep) = (read.switch()?, read.switch()?);
                    let to = read.point(base)?;
                    (to, arc(at, radii, turn, large, sweep, to))
                }
                _ => return None,
            })
        })();
        let Some((to, pieces)) = next else {
            return Err(format!(
                "svg: the path has a mistake at {command}, before {:?}",
                read.0.chars().take(20).collect::<String>()
            ));
        };
        if kind == 'M' {
            start = to;
            all.push(Outline::new(to));
        } else if let Some(outline) = all.last_mut() {
            outline.pieces.extend(pieces);
        }
        at = to;
    }
}

/// Part of an oval between two points, as SVG describes it, in curves of a quarter at most.
fn arc(from: Point, radii: Point, turn: f64, large: bool, sweep: bool, to: Point) -> Vec<Piece> {
    let (mut rx, mut ry) = (radii.0.abs(), radii.1.abs());
    if rx < 1e-9 || ry < 1e-9 || distance(from, to) < 1e-9 {
        return vec![Piece::Line(to)];
    }
    let (sin, cos) = turn.to_radians().sin_cos();
    let half = ((from.0 - to.0) / 2.0, (from.1 - to.1) / 2.0);
    let (x, y) = (cos * half.0 + sin * half.1, cos * half.1 - sin * half.0);
    // Radii that are too small grow until they reach.
    let reach = (x / rx).hypot(y / ry).max(1.0);
    rx *= reach;
    ry *= reach;
    let under = (rx * y).powi(2) + (ry * x).powi(2);
    let mut away = (((rx * ry).powi(2) - under) / under).max(0.0).sqrt();
    if large == sweep {
        away = -away;
    }
    let (mx, my) = (away * rx * y / ry, -away * ry * x / rx);
    let middle = (
        cos * mx - sin * my + (from.0 + to.0) / 2.0,
        sin * mx + cos * my + (from.1 + to.1) / 2.0,
    );
    let first = ((y - my) / ry).atan2((x - mx) / rx);
    let mut swing = ((-y - my) / ry).atan2((-x - mx) / rx) - first;
    if sweep && swing < 0.0 {
        swing += TAU;
    } else if !sweep && swing > 0.0 {
        swing -= TAU;
    }
    let parts = (swing.abs() / FRAC_PI_2 - 1e-6).ceil().max(1.0);
    let part = swing / parts;
    let handle = 4.0 / 3.0 * (part / 4.0).tan();
    let on = |angle: f64, ahead: f64| {
        let (s, c) = angle.sin_cos();
        let (x, y) = (rx * (c - ahead * s), ry * (s + ahead * c));
        (middle.0 + cos * x - sin * y, middle.1 + sin * x + cos * y)
    };
    (0..parts as u32)
        .map(|index| {
            let from = first + part * f64::from(index);
            let to = from + part;
            Piece::Curve(on(from, handle), on(to, -handle), on(to, 0.0))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn draw(svg: &str) -> Vec<Vec<(i32, i32)>> {
        strokes(svg, (100, 200), (500, 600)).expect(svg)
    }

    #[test]
    fn a_picture_fills_its_box_and_keeps_its_shape() {
        // Twice as wide as high: it takes the whole width, in the middle of the height.
        let drawn = draw("M0 0H20V10H0Z");
        assert_eq!(
            drawn,
            [[(100, 300), (500, 300), (500, 500), (100, 500), (100, 300)]]
        );
        // The units and the place inside of the SVG make no difference.
        assert_eq!(
            draw("<svg viewBox='0 0 9 9'><rect x='7' y='-3' width='.2' height=\".1\"/></svg>"),
            drawn
        );
    }

    #[test]
    fn round_things_are_round_and_stay_in_the_box() {
        for svg in [
            "<circle cx='5' cy='5' r='4'/>",
            "M1 5a4 4 0 1 1 8 0a4 4 0 1 1-8 0",
            "M1 5a4 4 0 118 0 4 4 0 11-8 0z",
        ] {
            let drawn = draw(svg);
            assert_eq!(drawn.len(), 1, "{svg}");
            assert!(drawn[0].len() > 40, "{svg}: {}", drawn[0].len());
            for (x, y) in &drawn[0] {
                let r = f64::from(x - 300).hypot(f64::from(y - 400));
                assert!((r - 200.0).abs() < 1.6, "{svg}: {x} {y} is {r} away");
            }
        }
    }

    #[test]
    fn every_kind_of_path_command_is_understood() {
        let same = |a: &str, b: &str| assert_eq!(draw(a), draw(b), "{a} and {b}");
        same("M0 0 10 0 10 10", "m0,0l10,0l0,10");
        same("M0 0h10v10", "M0,0L10,0L10,10");
        same(
            "M0 0C0 5 5 10 10 10S20 5 20 0",
            "M0 0c0 5 5 10 10 10s10-5 10-10",
        );
        same("M0 0Q5 10 10 0T20 0", "m0 0q5 10 10 0t10 0");
        same("M.5.5 1e1-2", "M 0.5 0.5 L 10 -2");
        assert_eq!(draw("M0 0H10M0 5H10").len(), 2, "the finger is lifted");
    }

    #[test]
    fn a_whole_drawing_comes_in_its_order() {
        let drawn = draw(
            "<?xml version='1.0'?><!-- <circle r='9'/> --><svg><g stroke=\"#000\">\
             <line x1='0' y1='0' x2='10' y2='10'/><polyline points='0,0 5,5 10,0'/>\
             <polygon points='0 0 5 5 10 0'/><ellipse cx='5' cy='5' rx='2' ry='1'/>\
             <path d='M5 5'/></g></svg>",
        );
        assert_eq!(drawn.len(), 5);
        assert_eq!(drawn[0], [(100, 200), (500, 600)]);
        assert_eq!((drawn[1].len(), drawn[2].len()), (3, 4));
        assert_eq!(drawn[4], [(300, 400), (301, 400)], "a dot");
    }

    #[test]
    fn mistakes_are_named_and_nothing_is_drawn() {
        for (svg, word) in [
            ("", "nothing"),
            ("<svg></svg>", "nothing"),
            ("10 10", "begins with M"),
            ("L1 1", "begins with M"),
            ("M0 0L5", "mistake at L"),
            ("M0 0X", "mistake at X"),
            ("M0 0L1 1Z5", "begins with M"),
            ("<path/>", "no d"),
            ("<circle cx='1'/>", "positive r"),
            ("<polyline points='1 2 3'/>", "pairs"),
            (
                "<g transform='scale(2)'><path d='M0 0h1'/></g>",
                "transform",
            ),
            ("<text>hi</text>", "cannot be drawn"),
            ("<path d='M0 0h1'", "not closed"),
        ] {
            let err = strokes(svg, (0, 0), (9, 9)).expect_err(svg);
            assert!(err.contains(word), "{svg}: {err}");
        }
        let many = "M0 0h1".repeat(MAX_STROKES + 1);
        assert!(strokes(&many, (0, 0), (9, 9)).is_err());
    }
}

//! Lines drawn with the finger, in apps that take drawings.

use super::commands::CoordSpace;

type Point = (i32, i32);

/// Most points a model may write for one stroke.
const MAX_POINTS: usize = 120;
/// Distance between two points of a curve, in pixels. The eye sees no corners there.
const CURVE_STEP: f64 = 12.0;
/// How fast the finger moves, in pixels per millisecond.
const SPEED: f64 = 2.0;

/// One movement: press, go along it, and lift.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Stroke {
    /// Straight from point to point. A single point is a dot.
    Line(Vec<Point>),
    /// Smoothly through all points.
    Curve(Vec<Point>),
    /// Its middle, and half its width and height.
    Oval(Point, Point),
}

impl Stroke {
    /// `X Y X Y ...`, `curve X Y X Y ...`, `oval X Y RX RY` or `circle X Y R`. Points may
    /// also be written as `X,Y`. A stroke that leaves the screen ends at its edge.
    pub fn parse(
        args: &[String],
        width: i32,
        height: i32,
        space: CoordSpace,
    ) -> Result<Self, String> {
        let text = args.join(" ").to_lowercase();
        let mut parts = text
            .split(|c: char| c.is_whitespace() || ",;()[]".contains(c))
            .filter(|part| !part.is_empty())
            .peekable();
        let kind = parts
            .next_if(|part| part.starts_with(char::is_alphabetic))
            .unwrap_or("line");
        let numbers = parts
            .map(|part| part.parse::<f64>().ok().filter(|number| number.is_finite()))
            .collect::<Option<Vec<f64>>>()
            .ok_or("stroke takes only numbers after its kind")?;
        let scale = |value: f64, extent: i32| match space {
            CoordSpace::Pixels => value.round() as i32,
            CoordSpace::Norm1000 => (value * f64::from(extent) / 1000.0).round() as i32,
        };
        let point = |x: f64, y: f64| {
            let (x, y) = (scale(x, width), scale(y, height));
            (x.clamp(0, width - 1), y.clamp(0, height - 1))
        };
        if matches!(kind, "oval" | "ellipse" | "circle") {
            let (x, y, rx, ry) = match numbers[..] {
                [x, y, r] => (x, y, r, r),
                [x, y, rx, ry] => (x, y, rx, ry),
                _ => return Err("stroke oval needs X Y RX RY".to_owned()),
            };
            let radii = (scale(rx, width).max(1), scale(ry, height).max(1));
            return Ok(Self::Oval(point(x, y), radii));
        }
        if numbers.is_empty() || numbers.len() % 2 != 0 || numbers.len() > MAX_POINTS * 2 {
            return Err(format!(
                "stroke needs 1 to {MAX_POINTS} points as X Y pairs"
            ));
        }
        let points = numbers.chunks(2).map(|pair| point(pair[0], pair[1]));
        match kind {
            "line" => Ok(Self::Line(points.collect())),
            "curve" => Ok(Self::Curve(points.collect())),
            other => Err(format!("unknown stroke {other:?}")),
        }
    }

    /// As a model would write it.
    pub fn to_canonical(&self) -> String {
        let list = |points: &[Point]| {
            let points: Vec<String> = points.iter().map(|(x, y)| format!("{x} {y}")).collect();
            points.join(" ")
        };
        match self {
            Self::Line(points) => format!("stroke {}", list(points)),
            Self::Curve(points) => format!("stroke curve {}", list(points)),
            Self::Oval((x, y), (rx, ry)) => format!("stroke oval {x} {y} {rx} {ry}"),
        }
    }

    /// The points the finger passes, close enough together to look smooth.
    pub fn path(&self) -> Vec<Point> {
        match self {
            Self::Line(points) => match points[..] {
                // A finger that does not move at all leaves no dot in many apps.
                [(x, y)] => vec![(x, y), (x + 1, y)],
                _ => points.clone(),
            },
            Self::Curve(points) if points.len() < 3 => Self::Line(points.clone()).path(),
            Self::Curve(points) => smooth(points),
            Self::Oval((x, y), (rx, ry)) => {
                let around = std::f64::consts::TAU * f64::from(*rx.max(ry));
                let steps = (around / CURVE_STEP).clamp(10.0, 90.0) as i32;
                let at = |step: i32| {
                    let angle = std::f64::consts::TAU * f64::from(step) / f64::from(steps);
                    let x = f64::from(*x) + f64::from(*rx) * angle.cos();
                    let y = f64::from(*y) + f64::from(*ry) * angle.sin();
                    (x.round() as i32, y.round() as i32)
                };
                (0..=steps).map(at).collect()
            }
        }
    }

    /// How long the finger takes for a path.
    pub fn duration_ms(path: &[Point]) -> u32 {
        let length: f64 = path.windows(2).map(|pair| distance(pair[0], pair[1])).sum();
        (length / SPEED).clamp(40.0, 4000.0) as u32
    }
}

fn distance(a: Point, b: Point) -> f64 {
    f64::from(a.0 - b.0).hypot(f64::from(a.1 - b.1))
}

/// A Catmull-Rom curve: it passes through every point. Where the first point is also
/// the last, it closes without a corner.
fn smooth(points: &[Point]) -> Vec<Point> {
    let last = points.len() - 1;
    let closed = points[0] == points[last];
    let at = |index: i64| {
        let index = match index {
            ..0 if closed => last - 1,
            index if index as usize > last && closed => 1,
            index => (index.max(0) as usize).min(last),
        };
        (f64::from(points[index].0), f64::from(points[index].1))
    };
    let mut path = vec![points[0]];
    for (index, pair) in points.windows(2).enumerate() {
        let index = index as i64;
        let (a, b, c, d) = (at(index - 1), at(index), at(index + 1), at(index + 2));
        let steps = (distance(pair[0], pair[1]) / CURVE_STEP).ceil().max(1.0);
        for step in 1..=steps as i32 {
            let t = f64::from(step) / steps;
            let mix = |a: f64, b: f64, c: f64, d: f64| {
                0.5 * (2.0 * b
                    + (c - a) * t
                    + (2.0 * a - 5.0 * b + 4.0 * c - d) * t * t
                    + (3.0 * b - a - 3.0 * c + d) * t * t * t)
            };
            let (x, y) = (mix(a.0, b.0, c.0, d.0), mix(a.1, b.1, c.1, d.1));
            path.push((x.round() as i32, y.round() as i32));
        }
    }
    path.dedup();
    path
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stroke(text: &str) -> Result<Stroke, String> {
        let args: Vec<String> = text.split(' ').map(str::to_owned).collect();
        Stroke::parse(&args, 1000, 2000, CoordSpace::Pixels)
    }

    #[test]
    fn strokes_are_read_as_models_write_them() {
        let line = Stroke::Line(vec![(10, 20), (30, 40)]);
        for text in [
            "10 20 30 40",
            "10,20 30,40",
            "(10, 20) (30, 40)",
            "line 10 20 30 40",
        ] {
            assert_eq!(stroke(text), Ok(line.clone()), "{text}");
        }
        assert_eq!(stroke("circle 500 500 50"), stroke("oval 500 500 50 50"));
        assert_eq!(stroke("-50 20 5000 40"), stroke("0 20 999 40"));
        for text in ["", "10 20 30", "oval 1 2", "zigzag 1 2 3 4", "10 20 a b"] {
            assert!(stroke(text).is_err(), "{text}");
        }
        for text in ["10 20 30 40", "curve 1 2 3 4 5 6", "oval 5 6 7 8"] {
            let written = stroke(text).expect("a stroke").to_canonical();
            assert_eq!(written, format!("stroke {text}"));
        }
    }

    #[test]
    fn a_curve_passes_through_its_points_without_corners() {
        let points = [(100, 500), (300, 300), (500, 500), (700, 300)];
        let path = Stroke::Curve(points.to_vec()).path();
        for point in points {
            assert!(path.contains(&point), "{point:?}");
        }
        assert!(path.len() > 60);
        let turn = |points: &[Point]| {
            let angle = |a: Point, b: Point| f64::from(b.1 - a.1).atan2(f64::from(b.0 - a.0));
            let turn = (angle(points[1], points[2]) - angle(points[0], points[1])).abs();
            turn.min(std::f64::consts::TAU - turn)
        };
        assert!(path.windows(3).all(|points| turn(points) < 0.4));
        let closed = [(300, 300), (500, 500), (300, 700), (100, 500), (300, 300)];
        let path = Stroke::Curve(closed.to_vec()).path();
        assert_eq!(path.first(), path.last());
    }

    #[test]
    fn ovals_close_and_dots_are_visible() {
        let path = Stroke::Oval((500, 500), (100, 50)).path();
        assert_eq!(path.first(), path.last());
        assert!(path.contains(&(600, 500)));
        assert_eq!(Stroke::Line(vec![(5, 5)]).path(), [(5, 5), (6, 5)]);
        assert_eq!(Stroke::duration_ms(&[(0, 0), (1000, 0)]), 500);
        assert_eq!(Stroke::duration_ms(&[(5, 5), (6, 5)]), 40);
    }
}

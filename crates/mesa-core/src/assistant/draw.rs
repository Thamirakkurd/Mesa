//! Draw commands: annotation shapes the assistant paints over the screen.

use super::commands::CoordSpace;

/// Most points of a free line.
const MAX_POINTS: usize = 120;

pub type Point = (i32, i32);

/// Where a shape is, in pixels.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Place {
    /// Cards have a place of their own.
    None,
    /// The corners of a box, the middle and the edge of a circle, or the points of a line.
    Points(Vec<Point>),
    /// At the control with this number.
    Element(u32),
    /// At the control with this name.
    Named(String),
}

/// What a draw command paints.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DrawKind {
    Box,
    Circle,
    Line,
    Arrow,
    /// Between two legs. The corner is the second of its three points.
    Angle,
    /// A line through many points.
    Path,
    Step {
        n: u32,
    },
    Label,
    Card,
    Answer,
    Erase {
        id: String,
    },
    Clear,
}

impl DrawKind {
    fn named(verb: &str) -> Option<Self> {
        Some(match verb {
            "box" | "frame" => Self::Box,
            "circle" => Self::Circle,
            "line" => Self::Line,
            "arrow" => Self::Arrow,
            "angle" => Self::Angle,
            "path" => Self::Path,
            "step" => Self::Step { n: 1 },
            "label" | "text" => Self::Label,
            "card" => Self::Card,
            "answer" => Self::Answer,
            "erase" => Self::Erase { id: String::new() },
            "clear" => Self::Clear,
            _ => return None,
        })
    }

    pub fn name(&self) -> &'static str {
        match self {
            Self::Box => "box",
            Self::Circle => "circle",
            Self::Line => "line",
            Self::Arrow => "arrow",
            Self::Angle => "angle",
            Self::Path => "path",
            Self::Step { .. } => "step",
            Self::Label => "label",
            Self::Card => "card",
            Self::Answer => "answer",
            Self::Erase { .. } => "erase",
            Self::Clear => "clear",
        }
    }

    /// How many numbers say where it is, and how to write them.
    fn numbers(&self) -> (usize, &'static str) {
        match self {
            Self::Box => (4, "X Y W H"),
            Self::Circle => (3, "X Y R"),
            Self::Line | Self::Arrow => (4, "X1 Y1 X2 Y2"),
            Self::Angle => (6, "X Y of one leg, the corner, and the other leg"),
            Self::Path => (4, "X Y X Y ..."),
            Self::Step { .. } | Self::Label => (2, "X Y"),
            Self::Card | Self::Answer | Self::Erase { .. } | Self::Clear => (0, ""),
        }
    }
}

/// One annotation, as emitted by the planner or a live tool call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DrawCmd {
    pub id: Option<String>,
    pub kind: DrawKind,
    pub place: Place,
    pub text: String,
    pub color: String,
    pub keep: bool,
}

impl DrawCmd {
    /// Whether this annotation puts free text in front of the user, so the
    /// secret-request guard must inspect it.
    pub fn has_user_text(&self) -> bool {
        !self.text.is_empty()
    }

    pub fn to_canonical(&self) -> String {
        let id = self.id.iter().map(|id| format!("@{id}"));
        let number = match &self.kind {
            DrawKind::Step { n } => Some(n.to_string()),
            DrawKind::Erase { id } => Some(id.clone()),
            _ => None,
        };
        let place = match &self.place {
            Place::None => None,
            Place::Element(index) => Some(format!("#{index}")),
            Place::Named(name) => Some(format!("{name:?}")),
            Place::Points(points) => {
                let points = points.iter().map(|(x, y)| format!("{x},{y}"));
                Some(points.collect::<Vec<_>>().join(" "))
            }
        };
        let words = ["draw", self.kind.name()].map(str::to_owned).into_iter();
        let words = words.chain(id).chain(number).chain(place);
        let words = words.chain([self.text.trim().to_owned()]);
        let words: Vec<String> = words.filter(|word| !word.is_empty()).collect();
        words.join(" ")
    }
}

/// The angle at the second of three points, in degrees.
pub fn degrees((ax, ay): Point, (x, y): Point, (bx, by): Point) -> f64 {
    let one = f64::from(ay - y).atan2(f64::from(ax - x));
    let other = f64::from(by - y).atan2(f64::from(bx - x));
    let turn = (one - other).abs().to_degrees();
    turn.min(360.0 - turn)
}

/// Named colours accepted in `color=`.
const NAMED_COLORS: [&str; 8] = [
    "red", "orange", "yellow", "green", "blue", "purple", "white", "black",
];

/// Validate `color=`: a named colour or `#RRGGBB` / `#RRGGBBAA` with a visible
/// alpha channel. Returns the normalized colour string.
pub fn parse_color(raw: &str) -> Result<String, String> {
    let lower = raw.to_ascii_lowercase();
    if NAMED_COLORS.contains(&lower.as_str()) {
        return Ok(lower);
    }
    let hex = lower
        .strip_prefix('#')
        .ok_or_else(|| format!("invalid color {raw:?}"))?;
    if !hex.chars().all(|c| c.is_ascii_hexdigit()) || !(hex.len() == 6 || hex.len() == 8) {
        return Err(format!("invalid color {raw:?}"));
    }
    if hex.len() == 8 {
        let alpha =
            u8::from_str_radix(&hex[6..], 16).map_err(|_| format!("invalid color {raw:?}"))?;
        if alpha < 0x40 {
            return Err(format!("color {raw:?} is too transparent to see"));
        }
    }
    Ok(lower)
}

/// Strip Markdown links so overlay cards never look clickable.
pub fn strip_markdown_links(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let chars: Vec<char> = text.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        if chars[i] == '[' {
            if let Some(close) = find_from(&chars, i + 1, ']') {
                if chars.get(close + 1) == Some(&'(') {
                    if let Some(paren) = find_from(&chars, close + 2, ')') {
                        out.extend(&chars[i + 1..close]);
                        i = paren + 1;
                        continue;
                    }
                }
            }
        }
        if chars[i] == '<' {
            if let Some(close) = find_from(&chars, i + 1, '>') {
                let inner: String = chars[i + 1..close].iter().collect();
                if inner.starts_with("http://") || inner.starts_with("https://") {
                    out.push_str(&inner);
                    i = close + 1;
                    continue;
                }
            }
        }
        out.push(chars[i]);
        i += 1;
    }
    out
}

fn find_from(chars: &[char], start: usize, needle: char) -> Option<usize> {
    (start..chars.len()).find(|i| chars[*i] == needle)
}

/// Terms that mean the overlay is asking the user for a secret.
const SECRET_TERMS: [&str; 22] = [
    "password",
    "passcode",
    "pin code",
    "pin number",
    "otp",
    "one-time",
    "verification code",
    "security code",
    "2fa",
    "two-factor",
    "cvv",
    "card number",
    "credit card",
    "seed phrase",
    "recovery phrase",
    "private key",
    "كلمة المرور",
    "كلمة السر",
    "رمز التحقق",
    "وشەی نهێنی",
    "پاسۆرد",
    "کۆدی دڵنیاکردنەوە",
];

/// Verbs that, together with a secret noun, mean we are asking for it.
const REQUEST_VERBS: [&str; 16] = [
    "enter",
    "type",
    "share",
    "give",
    "tell",
    "read out",
    "send",
    "provide",
    "paste",
    "write",
    "أدخل",
    "ادخل",
    "بفرست",
    "بنێرە",
    "بنووسە",
    "بپارێزە",
];

/// Whether overlay text asks the user to hand over a credential.
pub fn asks_for_secret(text: &str) -> bool {
    let lower = text.to_lowercase();
    let has_secret = SECRET_TERMS.iter().any(|term| lower.contains(term))
        || lower.contains("ڕەمز")
        || lower.contains("رمز");
    if !has_secret {
        return false;
    }
    REQUEST_VERBS.iter().any(|verb| lower.contains(verb))
}

/// Per-turn and per-window budget for annotations.
#[derive(Debug, Clone)]
pub struct DrawBudget {
    pub per_turn: u32,
    pub per_window: u32,
    pub window_ms: u64,
    pub max_kept: u32,
    pub answers_per_turn: u32,
    turn_used: u32,
    answers_used: u32,
    window_start_ms: u64,
    window_used: u32,
    kept: u32,
}

impl Default for DrawBudget {
    fn default() -> Self {
        Self {
            per_turn: 12,
            per_window: 24,
            window_ms: 10_000,
            max_kept: 8,
            answers_per_turn: 2,
            turn_used: 0,
            answers_used: 0,
            window_start_ms: 0,
            window_used: 0,
            kept: 0,
        }
    }
}

impl DrawBudget {
    pub fn new() -> Self {
        Self::default()
    }

    /// Start a new planner turn.
    pub fn new_turn(&mut self) {
        self.turn_used = 0;
        self.answers_used = 0;
    }

    /// Forget everything (screen cleared).
    pub fn clear(&mut self) {
        self.turn_used = 0;
        self.answers_used = 0;
        self.window_used = 0;
        self.kept = 0;
        self.window_start_ms = 0;
    }

    /// Charge one command against the budgets.
    pub fn check(&mut self, cmd: &DrawCmd, now_ms: u64) -> Result<(), String> {
        if matches!(cmd.kind, DrawKind::Clear | DrawKind::Erase { .. }) {
            if matches!(cmd.kind, DrawKind::Clear) {
                self.kept = 0;
            }
            return Ok(());
        }
        if now_ms.saturating_sub(self.window_start_ms) >= self.window_ms {
            self.window_start_ms = now_ms;
            self.window_used = 0;
        }
        if self.turn_used >= self.per_turn {
            return Err(format!(
                "draw budget exhausted for this turn ({})",
                self.per_turn
            ));
        }
        if self.window_used >= self.per_window {
            return Err(format!(
                "draw budget exhausted for this window ({})",
                self.per_window
            ));
        }
        let is_answer = matches!(cmd.kind, DrawKind::Answer);
        if is_answer && self.answers_used >= self.answers_per_turn {
            return Err(format!(
                "answer budget exhausted for this turn ({})",
                self.answers_per_turn
            ));
        }
        if cmd.keep && self.kept >= self.max_kept {
            return Err(format!("too many kept annotations ({})", self.max_kept));
        }
        self.turn_used += 1;
        self.window_used += 1;
        if is_answer {
            self.answers_used += 1;
        }
        if cmd.keep {
            self.kept += 1;
        }
        Ok(())
    }
}

/// Parse one draw line. `verb` is the already-lowercased leading token and
/// `args` its tokenized remainder.
///
/// First comes the place, as numbers, as `#N` or as the `"name"` of a control, and then the
/// words. `@id`, `color=` and `keep` may stand anywhere.
pub fn parse_draw_line(
    verb: &str,
    args: &[String],
    width: i32,
    height: i32,
    space: CoordSpace,
) -> Result<Option<DrawCmd>, String> {
    let Some(mut kind) = DrawKind::named(verb) else {
        return Ok(None);
    };
    let mut id = None;
    let mut color = "red".to_owned();
    let mut keep = false;
    let mut words: Vec<&str> = Vec::new();
    for arg in args {
        let is_id = |id: &str| {
            let fits = |c: char| c.is_ascii_alphanumeric() || c == '_' || c == '-';
            (1..=24).contains(&id.len()) && id.chars().all(fits)
        };
        match arg.strip_prefix('@').filter(|id| is_id(id)) {
            Some(name) => id = Some(name.to_owned()),
            None if arg.starts_with("color=") => color = parse_color(&arg["color=".len()..])?,
            None if arg == "keep" => keep = true,
            None => words.push(arg),
        }
    }
    match &mut kind {
        DrawKind::Erase { id: which } => {
            let name = id
                .take()
                .or_else(|| words.first().map(|&word| word.to_owned()));
            *which = name.ok_or("draw erase needs the @id of a shape")?;
        }
        DrawKind::Step { n } if !words.is_empty() => {
            let number = words.remove(0);
            *n = number.parse().map_err(|_| "draw step needs its number")?;
        }
        _ => {}
    }
    let place = place(&kind, &mut words, width, height, space)?;
    let text = strip_markdown_links(&words.join(" "));
    let longest = match kind {
        DrawKind::Card => 600,
        DrawKind::Answer => 4000,
        _ => 120,
    };
    Ok(Some(DrawCmd {
        id,
        kind,
        place,
        text: text.chars().take(longest).collect(),
        color,
        keep,
    }))
}

/// Take the place out of the words.
fn place(
    kind: &DrawKind,
    words: &mut Vec<&str>,
    width: i32,
    height: i32,
    space: CoordSpace,
) -> Result<Place, String> {
    let (needed, form) = kind.numbers();
    if needed == 0 {
        return Ok(Place::None);
    }
    let at_element = matches!(
        kind,
        DrawKind::Box
            | DrawKind::Circle
            | DrawKind::Arrow
            | DrawKind::Step { .. }
            | DrawKind::Label
    );
    let first = words.first().copied().unwrap_or_default();
    if let Some(index) = first.strip_prefix('#').filter(|_| at_element) {
        let index = index
            .parse()
            .map_err(|_| format!("no control is called {first}"))?;
        words.remove(0);
        return Ok(Place::Element(index));
    }
    let numbers = words.iter().map_while(|word| {
        let word = word.trim_matches(|c| ",()".contains(c));
        word.parse::<f64>().ok().filter(|number| number.is_finite())
    });
    let mut numbers: Vec<f64> = numbers.collect();
    if numbers.is_empty() && at_element && !first.is_empty() {
        let name = words.remove(0).to_owned();
        return Ok(Place::Named(name));
    }
    let is_path = *kind == DrawKind::Path;
    if is_path {
        numbers.truncate(numbers.len() / 2 * 2);
    }
    if numbers.len() < needed || numbers.len() > MAX_POINTS * 2 {
        return Err(format!("draw {} needs {form}", kind.name()));
    }
    if !is_path {
        // "line 1 2 3 4 5 cm": what follows is the label.
        numbers.truncate(needed);
    }
    words.drain(..numbers.len());
    let scale = |value: f64, extent: i32| match space {
        CoordSpace::Pixels => value.round() as i32,
        CoordSpace::Norm1000 => (value * f64::from(extent) / 1000.0).round() as i32,
    };
    let point = |x: f64, y: f64| (scale(x, width), scale(y, height));
    Ok(Place::Points(match (kind, &numbers[..]) {
        (DrawKind::Box, &[x, y, w, h]) => vec![point(x, y), point(x + w, y + h)],
        (DrawKind::Circle, &[x, y, r]) => {
            let (x, y) = point(x, y);
            vec![(x, y), (x + scale(r, width), y)]
        }
        (_, numbers) => numbers
            .chunks(2)
            .map(|pair| point(pair[0], pair[1]))
            .collect(),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn draw(line: &str) -> Option<DrawCmd> {
        let tokens: Vec<String> = line.split_whitespace().map(str::to_owned).collect();
        let (verb, rest) = tokens.split_first().expect("tokens");
        parse_draw_line(
            &verb.to_ascii_lowercase(),
            rest,
            1080,
            2400,
            CoordSpace::Pixels,
        )
        .expect("parses")
    }

    #[test]
    fn parses_kind_options_and_text() {
        let cmd = draw("label @a1 color=blue keep 10 20 hello world").expect("cmd");
        assert_eq!(cmd.id.as_deref(), Some("a1"));
        assert_eq!(cmd.kind, DrawKind::Label);
        assert_eq!(cmd.color, "blue");
        assert!(cmd.keep);
        assert_eq!(cmd.place, Place::Points(vec![(10, 20)]));
        assert_eq!(cmd.text, "hello world");
        assert_eq!(cmd.to_canonical(), "draw label @a1 10,20 hello world");
    }

    #[test]
    fn unknown_verbs_return_none() {
        assert_eq!(draw("dance now"), None);
    }

    #[test]
    fn every_shape_has_its_place() {
        for (line, place, text) in [
            (
                "box 300 200 200 100 here",
                vec![(300, 200), (500, 300)],
                "here",
            ),
            ("circle 300 200 50", vec![(300, 200), (350, 200)], ""),
            ("line 1 2 3 4 5 cm", vec![(1, 2), (3, 4)], "5 cm"),
            ("arrow 1 2 3 4", vec![(1, 2), (3, 4)], ""),
            (
                "angle 0 100 0 0 100 0",
                vec![(0, 100), (0, 0), (100, 0)],
                "",
            ),
            ("path 1 2 3 4 5 6 way", vec![(1, 2), (3, 4), (5, 6)], "way"),
            ("step 2 30 40", vec![(30, 40)], ""),
        ] {
            let cmd = draw(line).expect("cmd");
            assert_eq!(cmd.place, Place::Points(place), "{line}");
            assert_eq!(cmd.text, text, "{line}");
        }
    }

    #[test]
    fn shapes_may_stand_at_a_control() {
        let cmd = draw("circle #3 look here").expect("cmd");
        assert_eq!(cmd.place, Place::Element(3));
        assert_eq!(cmd.text, "look here");
        let words = ["Send now", "press this"].map(str::to_owned);
        let cmd = parse_draw_line("box", &words, 1080, 2400, CoordSpace::Norm1000);
        let cmd = cmd.expect("parses").expect("cmd");
        assert_eq!(cmd.place, Place::Named("Send now".to_owned()));
        assert_eq!(cmd.text, "press this");
    }

    #[test]
    fn numbers_may_be_shares_of_the_screen() {
        let words = ["0", "500", "1000", "500"].map(str::to_owned);
        let cmd = parse_draw_line("line", &words, 1080, 2400, CoordSpace::Norm1000);
        let place = cmd.expect("parses").expect("cmd").place;
        assert_eq!(place, Place::Points(vec![(0, 1200), (1080, 1200)]));
    }

    #[test]
    fn a_shape_without_its_numbers_is_told_so() {
        let words = ["1", "2"].map(str::to_owned);
        let refused = parse_draw_line("line", &words, 1080, 2400, CoordSpace::Pixels);
        assert_eq!(refused, Err("draw line needs X1 Y1 X2 Y2".to_owned()));
    }

    #[test]
    fn angles_are_measured() {
        assert_eq!(degrees((0, 100), (0, 0), (100, 0)).round(), 90.0);
        assert_eq!(degrees((100, 0), (0, 0), (100, 100)).round(), 45.0);
        // Over the point where the counting begins.
        assert_eq!(degrees((-100, 10), (0, 0), (-100, -10)).round(), 11.0);
        assert_eq!(degrees((100, 0), (0, 0), (-100, 0)).round(), 180.0);
    }

    #[test]
    fn colors_are_validated() {
        assert_eq!(parse_color("#FF8800").expect("hex"), "#ff8800");
        assert!(parse_color("#FF880010").is_err());
        assert_eq!(parse_color("#FF8800FF").expect("alpha"), "#ff8800ff");
        assert!(parse_color("chartreuse").is_err());
    }

    #[test]
    fn markdown_links_are_stripped() {
        assert_eq!(
            strip_markdown_links("see [docs](https://x.y) now"),
            "see docs now"
        );
        assert_eq!(strip_markdown_links("go <https://a.b>"), "go https://a.b");
        assert_eq!(
            strip_markdown_links("plain [not a link] text"),
            "plain [not a link] text"
        );
    }

    #[test]
    fn secret_requests_are_detected() {
        for text in [
            "Please enter your password",
            "type the OTP we sent",
            "share your CVV",
            "أدخل كلمة المرور",
            "وشەی نهێنی بنێرە",
        ] {
            assert!(asks_for_secret(text), "{text:?} should be blocked");
        }
        for text in ["Password manager icon", "Tap Send", "here is your card"] {
            assert!(!asks_for_secret(text), "{text:?} should pass");
        }
    }

    #[test]
    fn budget_enforces_turn_window_and_answers() {
        let mut budget = DrawBudget::new();
        let label = DrawCmd {
            id: None,
            kind: DrawKind::Label,
            place: Place::None,
            text: "hi".to_owned(),
            color: "red".to_owned(),
            keep: false,
        };
        for i in 0..12 {
            budget
                .check(&label, 0)
                .unwrap_or_else(|err| panic!("call {i}: {err}"));
        }
        assert!(budget.check(&label, 0).is_err());

        let mut fresh = DrawBudget::new();
        let answer = DrawCmd {
            kind: DrawKind::Answer,
            ..label.clone()
        };
        fresh.check(&answer, 0).expect("first");
        fresh.check(&answer, 100).expect("second");
        assert!(fresh.check(&answer, 200).is_err(), "answers_per_turn = 2");

        let mut window = DrawBudget::new();
        for i in 0..24 {
            window.new_turn();
            window.check(&label, i as u64).expect("within window");
        }
        window.new_turn();
        assert!(window.check(&label, 10).is_err(), "window cap holds");
        window.check(&label, 10_000).expect("new window resets");
    }

    #[test]
    fn kept_budget_is_bounded_and_cleared() {
        let mut budget = DrawBudget::new();
        let kept = DrawCmd {
            id: None,
            kind: DrawKind::Label,
            place: Place::None,
            text: "k".to_owned(),
            color: "red".to_owned(),
            keep: true,
        };
        for _ in 0..8 {
            budget.check(&kept, 0).expect("kept");
        }
        assert!(budget.check(&kept, 0).is_err());
        let clear = DrawCmd {
            kind: DrawKind::Clear,
            ..kept.clone()
        };
        budget.check(&clear, 0).expect("clear");
        budget.new_turn();
        budget.check(&kept, 20_000).expect("after clear");
    }
}

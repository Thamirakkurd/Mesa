//! Draw commands: annotation shapes the assistant paints over the screen.

use super::commands::CoordSpace;

/// Where a shape is anchored.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DrawAnchor {
    Point { x: i32, y: i32 },
    Element { index: u32 },
}

/// What a draw command paints.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DrawKind {
    Box { w: i32, h: i32 },
    Circle { r: i32 },
    Arrow { x2: i32, y2: i32 },
    Step { n: u32 },
    Label,
    Card,
    Answer,
    Erase { id: String },
    Clear,
}

/// One annotation, as emitted by the planner or a live tool call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DrawCmd {
    pub id: Option<String>,
    pub kind: DrawKind,
    pub anchor: Option<DrawAnchor>,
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
        let kind = match &self.kind {
            DrawKind::Box { w, h } => format!("box {w} {h}"),
            DrawKind::Circle { r } => format!("circle {r}"),
            DrawKind::Arrow { x2, y2 } => format!("arrow {x2} {y2}"),
            DrawKind::Step { n } => format!("step {n}"),
            DrawKind::Label => "label".to_owned(),
            DrawKind::Card => "card".to_owned(),
            DrawKind::Answer => "answer".to_owned(),
            DrawKind::Erase { id } => format!("erase {id}"),
            DrawKind::Clear => "clear".to_owned(),
        };
        let id = self
            .id
            .as_ref()
            .map(|id| format!("@{id} "))
            .unwrap_or_default();
        format!("draw {id}{kind} {}", self.text.trim())
            .trim_end()
            .to_owned()
    }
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
pub fn parse_draw_line(
    verb: &str,
    args: &[String],
    width: i32,
    height: i32,
    space: CoordSpace,
) -> Result<Option<DrawCmd>, String> {
    let kind = match verb {
        "box" => DrawKind::Box {
            w: args.first().and_then(|v| v.parse().ok()).unwrap_or(120),
            h: args.get(1).and_then(|v| v.parse().ok()).unwrap_or(80),
        },
        "circle" => DrawKind::Circle {
            r: args.first().and_then(|v| v.parse().ok()).unwrap_or(48),
        },
        "arrow" => DrawKind::Arrow {
            x2: args.first().and_then(|v| v.parse().ok()).unwrap_or(0),
            y2: args.get(1).and_then(|v| v.parse().ok()).unwrap_or(0),
        },
        "step" => DrawKind::Step {
            n: args.first().and_then(|v| v.parse().ok()).unwrap_or(1),
        },
        "label" => DrawKind::Label,
        "card" => DrawKind::Card,
        "answer" => DrawKind::Answer,
        "erase" => DrawKind::Erase {
            id: args.first().cloned().unwrap_or_default(),
        },
        "clear" => DrawKind::Clear,
        _ => return Ok(None),
    };

    let mut id = None;
    let mut color = "red".to_owned();
    let mut keep = false;
    let mut anchor = None;
    let mut words: Vec<String> = Vec::new();
    // Shape geometry is positional and may precede the anchor; keep it so the
    // anchor scan can consume exactly the two leading numbers.
    let geometry = match kind {
        DrawKind::Box { .. } | DrawKind::Circle { .. } | DrawKind::Arrow { .. } => 2,
        DrawKind::Step { .. } => 1,
        _ => 0,
    };
    for arg in args {
        if let Some(rest) = arg.strip_prefix('@') {
            // `@tN` is an element anchor; every other `@` word names the shape.
            if let Some(index) = rest.strip_prefix('t').and_then(|n| n.parse::<u32>().ok()) {
                anchor = Some(DrawAnchor::Element { index });
                continue;
            }
            if rest
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
                && !rest.is_empty()
                && rest.len() <= 24
            {
                id = Some(rest.to_owned());
                continue;
            }
        }
        if let Some(value) = arg.strip_prefix("color=") {
            color = parse_color(value)?;
            continue;
        }
        if arg == "keep" {
            keep = true;
            continue;
        }
        words.push(arg.clone());
    }
    // `box|circle|arrow W H X Y text` and `step N X Y text`: the anchor is the
    // pair right after the geometry.
    if anchor.is_none() && geometry > 0 {
        let pair: Vec<i32> = words
            .iter()
            .skip(geometry)
            .take(2)
            .map_while(|word| word.parse::<i32>().ok())
            .collect();
        if let [x, y] = pair[..] {
            if (0..width).contains(&x) && (0..height).contains(&y) {
                anchor = Some(DrawAnchor::Point { x, y });
                // Geometry and anchor are both positional: drop them from text.
                words.drain(0..geometry + 2);
            }
        }
    }
    // Coordinates are already device pixels; `space` only affects command
    // parsing, annotations are anchored or free text.
    let _ = space;
    let text = strip_markdown_links(&words.join(" "));
    let text = match kind {
        DrawKind::Label => text.chars().take(120).collect(),
        DrawKind::Card => text.chars().take(600).collect(),
        DrawKind::Answer => text.chars().take(4000).collect(),
        _ => text,
    };
    Ok(Some(DrawCmd {
        id,
        kind,
        anchor,
        text,
        color,
        keep,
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
        let cmd = draw("label @a1 color=blue keep hello world").expect("cmd");
        assert_eq!(cmd.id.as_deref(), Some("a1"));
        assert_eq!(cmd.kind, DrawKind::Label);
        assert_eq!(cmd.color, "blue");
        assert!(cmd.keep);
        assert_eq!(cmd.text, "hello world");
    }

    #[test]
    fn unknown_verbs_return_none() {
        assert_eq!(draw("dance now"), None);
    }

    #[test]
    fn numeric_anchor_is_extracted() {
        // box W H X Y text
        let cmd = draw("box 200 100 300 200 hello").expect("cmd");
        assert_eq!(cmd.kind, DrawKind::Box { w: 200, h: 100 });
        assert_eq!(cmd.anchor, Some(DrawAnchor::Point { x: 300, y: 200 }));
        assert_eq!(cmd.text, "hello");
        let element = draw("circle @t3 look here").expect("cmd");
        assert_eq!(element.anchor, Some(DrawAnchor::Element { index: 3 }));
        // Out-of-screen numbers stay part of the text.
        let offscreen = draw("label 5000 5000 nope").expect("cmd");
        assert_eq!(offscreen.anchor, None);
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
            anchor: None,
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
            anchor: None,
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

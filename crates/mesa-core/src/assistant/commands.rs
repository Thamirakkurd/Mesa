//! Parsing of one Skydive command line into a typed [`AssistantCmd`].
//!
//! The planner model streams plain text; each line is either a command, a
//! comment, or blank. Parsing is strict: anything malformed is an error so the
//! planner can feed it back to the model instead of silently mis-tapping.

use super::clock::Clock;
use super::draw::{parse_draw_line, DrawCmd};
use super::stroke::Stroke;

/// Coordinate space a model emitted its numbers in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CoordSpace {
    /// Raw device pixels.
    Pixels,
    /// Normalised 0..=1000 coordinates, scaled to the screen extent.
    Norm1000,
}

/// One action the assistant can take.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AssistantCmd {
    Tap {
        x: i32,
        y: i32,
    },
    TapElement {
        index: u32,
    },
    TapTarget {
        target: String,
    },
    DoubleTap {
        x: i32,
        y: i32,
    },
    LongPress {
        x: i32,
        y: i32,
        duration_ms: u32,
    },
    LongPressElement {
        index: u32,
        duration_ms: u32,
    },
    LongPressTarget {
        target: String,
        duration_ms: u32,
    },
    Swipe {
        x1: i32,
        y1: i32,
        x2: i32,
        y2: i32,
        duration_ms: u32,
    },
    Scroll {
        x: i32,
        y: i32,
        dx: i32,
        dy: i32,
    },
    /// Draw a line in the app. [`Self::Draw`] only marks something over the screen.
    Stroke(Stroke),
    TypeText {
        text: String,
    },
    TypeElement {
        index: u32,
        text: String,
    },
    /// Look for something inside the app that is open.
    Search {
        text: String,
    },
    PressKey {
        key: String,
    },
    Open {
        target: String,
    },
    Intent {
        action: String,
        data: Option<String>,
    },
    /// Set an alarm or start a timer.
    Clock(Clock),
    Wait {
        ms: u32,
    },
    Inspect {
        x: i32,
        y: i32,
        w: i32,
        h: i32,
    },
    Say {
        text: String,
    },
    Done {
        summary: String,
    },
    Draw(DrawCmd),
}

impl AssistantCmd {
    /// Whether executing this command injects input into the device.
    pub fn is_acting(&self) -> bool {
        !matches!(
            self,
            Self::Say { .. }
                | Self::Done { .. }
                | Self::Inspect { .. }
                | Self::Wait { .. }
                | Self::Draw(_)
        )
    }

    /// Canonical single-line form, used for transcript display and de-duping.
    pub fn to_canonical(&self) -> String {
        match self {
            Self::Tap { x, y } => format!("tap {x} {y}"),
            Self::TapElement { index } => format!("tap #{index}"),
            Self::TapTarget { target } => format!("tap @\"{target}\""),
            Self::DoubleTap { x, y } => format!("double_tap {x} {y}"),
            Self::LongPress { x, y, duration_ms } => format!("long_press {x} {y} {duration_ms}"),
            Self::LongPressTarget {
                target,
                duration_ms,
            } => format!("long_press \"{target}\" {duration_ms}"),
            Self::LongPressElement { index, duration_ms } => {
                format!("long_press #{index} {duration_ms}")
            }
            Self::Swipe {
                x1,
                y1,
                x2,
                y2,
                duration_ms,
            } => {
                format!("swipe {x1} {y1} {x2} {y2} {duration_ms}")
            }
            Self::Scroll { x, y, dx, dy } => format!("scroll {x} {y} {dx} {dy}"),
            Self::Stroke(stroke) => stroke.to_canonical(),
            Self::TypeText { text } => format!("type \"{text}\""),
            Self::TypeElement { index, text } => format!("type #{index} \"{text}\""),
            Self::Search { text } => format!("search \"{text}\""),
            Self::PressKey { key } => format!("key {key}"),
            Self::Open { target } => format!("open {target}"),
            Self::Intent { action, data } => match data {
                Some(uri) => format!("intent {action} {uri}"),
                None => format!("intent {action}"),
            },
            Self::Clock(clock) => clock.to_canonical(),
            Self::Wait { ms } => format!("wait {ms}"),
            Self::Inspect { x, y, w, h } => format!("inspect {x} {y} {w} {h}"),
            Self::Say { text } => format!("say \"{text}\""),
            Self::Done { summary } => format!("done \"{summary}\""),
            Self::Draw(cmd) => cmd.to_canonical(),
        }
    }
}

/// Keys accepted by [`AssistantCmd::PressKey`], uppercased.
pub const ALLOWED_KEYS: [&str; 21] = [
    "BACK",
    "HOME",
    "RECENTS",
    "APP_SWITCH",
    "ENTER",
    "DEL",
    "FORWARD_DEL",
    "TAB",
    "SPACE",
    "ESCAPE",
    "VOLUME_UP",
    "VOLUME_DOWN",
    "VOLUME_MUTE",
    "MEDIA_PLAY_PAUSE",
    "MEDIA_PLAY",
    "MEDIA_PAUSE",
    "MEDIA_NEXT",
    "MEDIA_PREVIOUS",
    "NOTIFICATION",
    "SLEEP",
    "SYSRQ",
];

/// Simple words for keys with a technical name. The first word is the one shown.
const KEY_WORDS: [(&str, &[&str]); 11] = [
    ("ENTER", &["ENTER", "RETURN"]),
    ("DEL", &["DEL", "BACKSPACE"]),
    ("ESCAPE", &["ESCAPE", "ESC"]),
    ("VOLUME_MUTE", &["MUTE"]),
    ("MEDIA_PLAY", &["PLAY", "RESUME"]),
    ("MEDIA_PAUSE", &["PAUSE"]),
    ("MEDIA_NEXT", &["NEXT_SONG", "NEXT_TRACK"]),
    ("MEDIA_PREVIOUS", &["PREVIOUS_SONG", "PREVIOUS_TRACK"]),
    ("NOTIFICATION", &["NOTIFICATIONS"]),
    ("SLEEP", &["LOCK"]),
    ("SYSRQ", &["SCREENSHOT"]),
];

/// Map a raw key name to its canonical form.
fn normalize_key(raw: &str) -> Option<&'static str> {
    let upper = raw.trim().to_ascii_uppercase().replace(' ', "_");
    let word = KEY_WORDS
        .iter()
        .find(|(_, words)| words.contains(&&*upper))
        .map(|(key, _)| *key);
    word.or_else(|| ALLOWED_KEYS.iter().copied().find(|key| *key == upper))
}

/// What a key is called in words: "pause" for `MEDIA_PAUSE`.
pub fn key_name(key: &str) -> String {
    let word = KEY_WORDS.iter().find(|(name, _)| *name == key);
    let name = word.map_or(key, |(_, words)| words[0]);
    name.to_lowercase().replace('_', " ")
}

/// Whether a key changes the sound or the phone itself, and not what an app shows.
pub fn is_device_key(key: &str) -> bool {
    key.starts_with("VOLUME_") || key.starts_with("MEDIA_") || ["SLEEP", "SYSRQ"].contains(&key)
}

/// Split an argument string into whitespace-separated tokens, honouring
/// double-quoted spans with `\"`, `\\`, `\n` and `\t` escapes.
pub fn tokenize(raw: &str) -> Result<Vec<String>, String> {
    Ok(scan(raw)?.into_iter().map(|(token, _)| token).collect())
}

/// As [`tokenize`], also reporting which tokens started with a quote, so typed
/// text such as `"#sale"` or `"42"` is never mistaken for an element.
fn scan(raw: &str) -> Result<Vec<(String, bool)>, String> {
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut in_token = false;
    let mut quoted = false;
    let mut chars = raw.chars();
    while let Some(c) = chars.next() {
        match c {
            '"' => {
                quoted |= !in_token;
                in_token = true;
                loop {
                    match chars.next() {
                        Some('"') => break,
                        Some('\\') => match chars.next() {
                            Some('"') => current.push('"'),
                            Some('\\') => current.push('\\'),
                            Some('n') => current.push('\n'),
                            Some('t') => current.push('\t'),
                            Some(other) => {
                                current.push('\\');
                                current.push(other);
                            }
                            None => return Err("unterminated escape in string".to_owned()),
                        },
                        Some(other) => current.push(other),
                        None => return Err("unterminated quoted string".to_owned()),
                    }
                }
            }
            c if c.is_whitespace() => {
                if in_token {
                    tokens.push((std::mem::take(&mut current), quoted));
                    in_token = false;
                    quoted = false;
                }
            }
            c => {
                in_token = true;
                current.push(c);
            }
        }
    }
    if in_token {
        tokens.push((current, quoted));
    }
    Ok(tokens)
}

/// Scale one coordinate into pixels and bounds-check it.
fn coord(raw: &str, extent: i32, space: CoordSpace) -> Result<i32, String> {
    let value: i64 = raw
        .parse()
        .map_err(|_| format!("invalid coordinate {raw:?}"))?;
    let pixels = match space {
        CoordSpace::Pixels => value,
        // The edge itself is still on the screen.
        CoordSpace::Norm1000 => {
            let place = value.clamp(0, 1000) * extent as i64 / 1000;
            place.min(extent as i64 - 1)
        }
    };
    if pixels < 0 || pixels >= extent as i64 {
        return Err(format!("coordinate {pixels} outside 0..{extent}"));
    }
    Ok(pixels as i32)
}

/// Parse a numeric argument with a default and clamp range.
fn number(raw: Option<&String>, default: u32, lo: u32, hi: u32, name: &str) -> Result<u32, String> {
    match raw {
        None => Ok(default),
        Some(text) => {
            let value: u32 = text
                .parse()
                .map_err(|_| format!("invalid {name} {text:?}"))?;
            Ok(value.clamp(lo, hi))
        }
    }
}

/// Cap a free-form text field on a char boundary.
fn capped(text: &str, max_chars: usize) -> String {
    text.chars().take(max_chars).collect()
}

/// `#7` or a bare `7`, as written for one listed element.
fn element_index(raw: &str) -> Option<u32> {
    let digits = raw.strip_prefix('#').unwrap_or(raw);
    (!digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()))
        .then(|| digits.parse().ok())
        .flatten()
}

/// `scroll down` and friends, as a drag across the middle of the screen.
fn scroll_direction(raw: &str, width: i32, height: i32) -> Option<AssistantCmd> {
    let (x, y, dx, dy) = match raw.to_ascii_lowercase().as_str() {
        "down" => (width / 2, height * 7 / 10, 0, height * 9 / 20),
        "up" => (width / 2, height * 3 / 10, 0, -(height * 9 / 20)),
        "right" => (width * 4 / 5, height / 2, width * 3 / 5, 0),
        "left" => (width / 5, height / 2, -(width * 3 / 5), 0),
        _ => return None,
    };
    Some(AssistantCmd::Scroll { x, y, dx, dy })
}

/// Parse one line. Blank lines and comments yield `Ok(None)`.
pub fn parse_command_line(
    raw: &str,
    width: i32,
    height: i32,
    space: CoordSpace,
) -> Result<Option<AssistantCmd>, String> {
    let line = raw.trim();
    if line.is_empty() || line.starts_with('#') || line.starts_with("//") {
        return Ok(None);
    }
    if width <= 0 || height <= 0 {
        return Err(format!("invalid screen size {width}x{height}"));
    }
    let scanned = scan(line)?;
    let first_quoted = scanned.get(1).is_some_and(|(_, quoted)| *quoted);
    let tokens: Vec<String> = scanned.into_iter().map(|(token, _)| token).collect();
    let Some(verb) = tokens.first() else {
        return Ok(None);
    };
    let args = &tokens[1..];
    let verb = verb.to_ascii_lowercase();
    let arg = |i: usize| args.get(i);
    let cmd = match verb.as_str() {
        "tap" | "click" => match (arg(0), arg(1)) {
            (Some(first), _) if first.starts_with('#') => {
                let index = first[1..]
                    .parse()
                    .map_err(|_| format!("invalid element {first:?}"))?;
                AssistantCmd::TapElement { index }
            }
            (Some(first), _) if first.starts_with('@') => AssistantCmd::TapTarget {
                target: first.trim_start_matches('@').trim_matches('"').to_owned(),
            },
            // `tap "9"` is the button that says 9, not item 9.
            (Some(_), _) if first_quoted => AssistantCmd::TapTarget {
                target: args.join(" "),
            },
            (Some(x), Some(y)) => AssistantCmd::Tap {
                x: coord(x, width, space)?,
                y: coord(y, height, space)?,
            },
            // Small models often drop the `#`; one number can only be an item.
            (Some(only), None) if element_index(only).is_some() => AssistantCmd::TapElement {
                index: element_index(only).unwrap_or_default(),
            },
            _ => return Err("tap needs coordinates, #N or @\"target\"".to_owned()),
        },
        "double_tap" | "doubletap" => AssistantCmd::DoubleTap {
            x: coord(arg(0).ok_or("double_tap needs x")?, width, space)?,
            y: coord(arg(1).ok_or("double_tap needs y")?, height, space)?,
        },
        "long_press" | "longpress" => match arg(0) {
            Some(target) if first_quoted || target.starts_with('@') => {
                AssistantCmd::LongPressTarget {
                    target: target.trim_start_matches('@').trim_matches('"').to_owned(),
                    duration_ms: number(arg(1), 700, 300, 5000, "duration")?,
                }
            }
            Some(first) if first.starts_with('#') => {
                let index = first[1..]
                    .parse()
                    .map_err(|_| format!("invalid element {first:?}"))?;
                let duration_ms = number(arg(1), 700, 300, 5000, "duration")?;
                AssistantCmd::LongPressElement { index, duration_ms }
            }
            Some(x) => AssistantCmd::LongPress {
                x: coord(x, width, space)?,
                y: coord(arg(1).ok_or("long_press needs y")?, height, space)?,
                duration_ms: number(arg(2), 700, 300, 5000, "duration")?,
            },
            None => return Err("long_press needs coordinates or #N".to_owned()),
        },
        "swipe" => AssistantCmd::Swipe {
            x1: coord(arg(0).ok_or("swipe needs x1")?, width, space)?,
            y1: coord(arg(1).ok_or("swipe needs y1")?, height, space)?,
            x2: coord(arg(2).ok_or("swipe needs x2")?, width, space)?,
            y2: coord(arg(3).ok_or("swipe needs y2")?, height, space)?,
            duration_ms: number(arg(4), 350, 100, 5000, "duration")?,
        },
        "scroll" if args.len() == 1 => scroll_direction(&args[0], width, height)
            .ok_or("scroll needs a direction or coordinates")?,
        "scroll" => AssistantCmd::Scroll {
            x: coord(arg(0).ok_or("scroll needs x")?, width, space)?,
            y: coord(arg(1).ok_or("scroll needs y")?, height, space)?,
            dx: arg(2)
                .map(|v| v.parse())
                .transpose()
                .map_err(|_| "invalid dx".to_owned())?
                .unwrap_or(0),
            dy: arg(3)
                .map(|v| v.parse())
                .transpose()
                .map_err(|_| "invalid dy".to_owned())?
                .unwrap_or(0),
        },
        "stroke" => AssistantCmd::Stroke(Stroke::parse(args, width, height, space)?),
        "type" | "input" => match arg(0).filter(|_| !first_quoted && args.len() > 1) {
            Some(first) if element_index(first).is_some() => AssistantCmd::TypeElement {
                index: element_index(first).unwrap_or_default(),
                text: args[1..].join(" "),
            },
            _ => AssistantCmd::TypeText {
                text: args.join(" "),
            },
        },
        "search" if !args.is_empty() => AssistantCmd::Search {
            text: args.join(" "),
        },
        "key" | "press" | "press_key" => AssistantCmd::PressKey {
            key: normalize_key(&args.join(" "))
                .or_else(|| normalize_key(arg(0)?))
                .ok_or_else(|| format!("unsupported key {:?}", args.join(" ")))?
                .to_owned(),
        },
        "open" => AssistantCmd::Open {
            target: args.join(" "),
        },
        "intent" => {
            let action = arg(0).ok_or("intent needs an action")?;
            let data = arg(1).map(String::as_str);
            let resolved = super::intents::validate_intent(action, data)?;
            AssistantCmd::Intent {
                action: resolved.action,
                data: resolved.data,
            }
        }
        "alarm" => Clock::alarm(args)?.into(),
        "timer" => Clock::timer(args)?.into(),
        "wait" | "sleep" => AssistantCmd::Wait {
            ms: number(arg(0), 500, 0, 10_000, "wait")?,
        },
        "inspect" => AssistantCmd::Inspect {
            x: coord(arg(0).ok_or("inspect needs x")?, width, space)?,
            y: coord(arg(1).ok_or("inspect needs y")?, height, space)?,
            w: arg(2).and_then(|v| v.parse().ok()).unwrap_or(0),
            h: arg(3).and_then(|v| v.parse().ok()).unwrap_or(0),
        },
        "say" => AssistantCmd::Say {
            text: capped(&args.join(" "), 300),
        },
        "done" => AssistantCmd::Done {
            summary: capped(&args.join(" "), 300),
        },
        "draw" => {
            let shape = arg(0).ok_or("draw needs a shape")?.to_ascii_lowercase();
            let cmd = parse_draw_line(&shape, &args[1..], width, height, space)?;
            AssistantCmd::Draw(cmd.ok_or_else(|| format!("unknown shape {shape:?}"))?)
        }
        // Other shapes are words that a sentence may begin with.
        "card" | "answer" | "clear" => {
            let cmd = parse_draw_line(&verb, args, width, height, space)?;
            AssistantCmd::Draw(cmd.ok_or_else(|| format!("unknown shape {verb:?}"))?)
        }
        other => return Err(format!("unknown command {other:?}")),
    };
    Ok(Some(cmd))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(line: &str) -> Option<AssistantCmd> {
        parse_command_line(line, 1080, 2400, CoordSpace::Pixels).expect("parses")
    }

    #[test]
    fn blank_and_comment_lines_yield_none() {
        assert_eq!(parse(""), None);
        assert_eq!(parse("   "), None);
        assert_eq!(parse("# a note"), None);
        assert_eq!(parse("// another"), None);
    }

    #[test]
    fn taps_parse_in_pixels_and_norm1000() {
        assert_eq!(
            parse("tap 100 200"),
            Some(AssistantCmd::Tap { x: 100, y: 200 })
        );
        let norm =
            parse_command_line("tap 500 500", 1080, 2400, CoordSpace::Norm1000).expect("parses");
        assert_eq!(norm, Some(AssistantCmd::Tap { x: 540, y: 1200 }));
    }

    #[test]
    fn quoted_names_are_labels_even_when_they_are_numbers() {
        for (line, name) in [
            ("tap \"9\"", "9"),
            ("tap \"Dark mode\"", "Dark mode"),
            ("tap @\"Dark mode\"", "Dark mode"),
        ] {
            let target = name.to_owned();
            assert_eq!(parse(line), Some(AssistantCmd::TapTarget { target }));
        }
        let press = parse("long_press \"Sara\"").expect("a command");
        assert_eq!(parse(&press.to_canonical()), Some(press));
        let search = parse("search \"oud music\"").expect("a command");
        assert_eq!(search.to_canonical(), "search \"oud music\"");
    }

    #[test]
    fn out_of_bounds_coordinates_are_rejected() {
        assert!(parse_command_line("tap 1080 10", 1080, 2400, CoordSpace::Pixels).is_err());
        assert!(parse_command_line("tap 10 2400", 1080, 2400, CoordSpace::Pixels).is_err());
        assert!(parse_command_line("tap 10 10", 0, 0, CoordSpace::Pixels).is_err());
    }

    #[test]
    fn element_and_target_taps_parse() {
        assert_eq!(parse("tap #3"), Some(AssistantCmd::TapElement { index: 3 }));
        assert_eq!(
            parse("tap @\"Send button\""),
            Some(AssistantCmd::TapTarget {
                target: "Send button".to_owned()
            })
        );
    }

    #[test]
    fn bare_numbers_name_elements_but_quoted_text_never_does() {
        assert_eq!(
            parse("tap 12"),
            Some(AssistantCmd::TapElement { index: 12 })
        );
        for line in ["type 7 \"hi you\"", "type #7 \"hi you\""] {
            assert_eq!(
                parse(line),
                Some(AssistantCmd::TypeElement {
                    index: 7,
                    text: "hi you".to_owned()
                })
            );
        }
        for text in ["#sale", "42", "#1 fan", "42 km"] {
            assert_eq!(
                parse(&format!("type \"{text}\"")),
                Some(AssistantCmd::TypeText {
                    text: text.to_owned()
                })
            );
        }
    }

    #[test]
    fn scroll_directions_stay_on_the_screen() {
        for (word, sign_x, sign_y) in [
            ("down", 0, 1),
            ("up", 0, -1),
            ("right", 1, 0),
            ("left", -1, 0),
        ] {
            let Some(AssistantCmd::Scroll { x, y, dx, dy }) = parse(&format!("scroll {word}"))
            else {
                panic!("{word} is a scroll");
            };
            assert_eq!((dx.signum(), dy.signum()), (sign_x, sign_y), "{word}");
            assert!((0..1080).contains(&(x - dx)), "{word}");
            assert!((0..2400).contains(&(y - dy)), "{word}");
        }
        assert!(parse_command_line("scroll sideways", 1080, 2400, CoordSpace::Pixels).is_err());
    }

    #[test]
    fn quoted_strings_honour_escapes() {
        assert_eq!(
            parse("type \"a \\\"b\\\" c\\nd\""),
            Some(AssistantCmd::TypeText {
                text: "a \"b\" c\nd".to_owned()
            })
        );
        assert!(parse_command_line("type \"unterminated", 1080, 2400, CoordSpace::Pixels).is_err());
    }

    #[test]
    fn durations_are_clamped() {
        assert_eq!(
            parse("long_press 10 10 10"),
            Some(AssistantCmd::LongPress {
                x: 10,
                y: 10,
                duration_ms: 300
            })
        );
        assert_eq!(
            parse("swipe 0 0 10 10 99999"),
            Some(AssistantCmd::Swipe {
                x1: 0,
                y1: 0,
                x2: 10,
                y2: 10,
                duration_ms: 5000
            })
        );
        assert_eq!(
            parse("wait 999999"),
            Some(AssistantCmd::Wait { ms: 10_000 })
        );
    }

    #[test]
    fn keys_are_normalized_and_validated() {
        assert_eq!(
            parse("key back"),
            Some(AssistantCmd::PressKey {
                key: "BACK".to_owned()
            })
        );
        assert_eq!(
            parse("key return"),
            Some(AssistantCmd::PressKey {
                key: "ENTER".to_owned()
            })
        );
        assert_eq!(
            parse("key backspace"),
            Some(AssistantCmd::PressKey {
                key: "DEL".to_owned()
            })
        );
        assert!(parse_command_line("key F13", 1080, 2400, CoordSpace::Pixels).is_err());
    }

    #[test]
    fn keys_for_sound_and_the_phone_have_simple_names() {
        for (line, key) in [
            ("key pause", "MEDIA_PAUSE"),
            ("key play", "MEDIA_PLAY"),
            ("key next song", "MEDIA_NEXT"),
            ("key volume up", "VOLUME_UP"),
            ("key mute", "VOLUME_MUTE"),
            ("key lock", "SLEEP"),
            ("key screenshot", "SYSRQ"),
        ] {
            let key = key.to_owned();
            assert!(is_device_key(&key), "{line}");
            assert_eq!(format!("key {}", key_name(&key)), line);
            assert_eq!(parse(line), Some(AssistantCmd::PressKey { key }));
        }
        assert_eq!(key_name("BACK"), "back");
        assert!(!is_device_key("BACK") && !is_device_key("ENTER"));
    }

    #[test]
    fn say_and_done_are_capped() {
        let long = "x".repeat(400);
        match parse(&format!("say {long}")) {
            Some(AssistantCmd::Say { text }) => assert_eq!(text.chars().count(), 300),
            other => panic!("unexpected {other:?}"),
        }
        match parse(&format!("done {long}")) {
            Some(AssistantCmd::Done { summary }) => assert_eq!(summary.chars().count(), 300),
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn acting_classification() {
        assert!(AssistantCmd::Tap { x: 1, y: 1 }.is_acting());
        assert!(!AssistantCmd::Say {
            text: "hi".to_owned()
        }
        .is_acting());
        assert!(!AssistantCmd::Wait { ms: 10 }.is_acting());
        assert!(!AssistantCmd::Inspect {
            x: 0,
            y: 0,
            w: 1,
            h: 1
        }
        .is_acting());
    }

    #[test]
    fn canonical_round_trips_through_parser() {
        for line in ["tap 10 20", "key BACK", "say hello there", "wait 250"] {
            let cmd = parse(line).expect("command");
            assert_eq!(parse(&cmd.to_canonical()), Some(cmd), "line {line:?}");
        }
    }
}

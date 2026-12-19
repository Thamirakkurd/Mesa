//! Zero-LLM instant matcher: the cheapest possible path from a user phrase to
//! a command. Anything ambiguous deliberately falls through to the model.

use super::commands::AssistantCmd;

/// A phrase we can satisfy without a model call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InstantMatch {
    Scroll {
        dy_pct: Option<i32>,
        repeat_scale_pct: Option<u32>,
    },
    PressKey(&'static str),
    Open(String),
    TypeText(String),
}

/// Prefixes that carry no meaning for the matcher.
const POLITE_PREFIXES: [&str; 6] = [
    "please ",
    "hey mesa ",
    "mesa ",
    "can you ",
    "could you ",
    "would you ",
];

/// Fragment pairs that make a phrase multi-clause (and therefore model work).
const CLAUSE_MARKERS: [&str; 6] = [" and ", " then ", ",", ";", " و ", " ئینجا "];

/// Words that make `open ...` too vague to act on.
const OPEN_STOPWORDS: [&str; 7] = ["the", "my", "it", "this", "that", "a", "an"];

fn normalize(text: &str) -> String {
    let mut out = text.trim().to_lowercase();
    while let Some(stripped) = out.strip_suffix(['.', '!']).map(str::to_owned) {
        out = stripped;
    }
    loop {
        let before = out.clone();
        for prefix in POLITE_PREFIXES {
            if let Some(rest) = out.strip_prefix(prefix) {
                out = rest.trim_start().to_owned();
            }
        }
        if out == before {
            return out;
        }
    }
}

/// Whether a phrase contains multiple clauses outside a quoted body.
fn is_multi_clause(text: &str) -> bool {
    // Blank out quoted spans so `type "a and b"` stays a single clause.
    let mut outside = String::with_capacity(text.len());
    let mut in_quotes = false;
    for c in text.chars() {
        match c {
            '"' => in_quotes = !in_quotes,
            c if !in_quotes => outside.push(c),
            _ => {}
        }
    }
    let lower = outside.to_lowercase();
    CLAUSE_MARKERS.iter().any(|marker| lower.contains(marker))
}

fn match_key(word: &str) -> Option<&'static str> {
    Some(match word {
        "back" | "go back" | "رجوع" | "اررجع" | "بگەڕێوە" | "پاشڤە" | "زڤڕین" => {
            "BACK"
        }
        "home" | "go home" | "الرئيسية" | "ماڵەوە" | "سەرەکی" => "HOME",
        "recents" | "recent apps" | "التطبيقات الأخيرة" | "ئەپە دوایینەکان" => {
            "APP_SWITCH"
        }
        _ => return None,
    })
}

fn match_scroll(text: &str, has_recent_scroll: bool) -> Option<InstantMatch> {
    let down = ["scroll down", "اسفل", "خوارەوە", "بو خوارێ"];
    let up = ["scroll up", "اعلى", "سەرەوە", "بو سەرێ"];
    let page_down = ["scroll down a page", "page down"];
    let page_up = ["scroll up a page", "page up"];
    let repeat = ["again", "more", "keep scrolling"];
    let little = ["a little more"];
    let has = |list: &[&str]| list.iter().any(|entry| text.contains(entry));
    if has(&page_down) {
        return Some(InstantMatch::Scroll {
            dy_pct: Some(85),
            repeat_scale_pct: None,
        });
    }
    if has(&page_up) {
        return Some(InstantMatch::Scroll {
            dy_pct: Some(-85),
            repeat_scale_pct: None,
        });
    }
    if has(&down) {
        return Some(InstantMatch::Scroll {
            dy_pct: Some(50),
            repeat_scale_pct: None,
        });
    }
    if has(&up) {
        return Some(InstantMatch::Scroll {
            dy_pct: Some(-50),
            repeat_scale_pct: None,
        });
    }
    if has_recent_scroll {
        if has(&little) {
            return Some(InstantMatch::Scroll {
                dy_pct: None,
                repeat_scale_pct: Some(50),
            });
        }
        if has(&repeat) {
            return Some(InstantMatch::Scroll {
                dy_pct: None,
                repeat_scale_pct: Some(100),
            });
        }
    }
    None
}

fn match_open(text: &str) -> Option<InstantMatch> {
    let raw_rest = text.strip_prefix("open ")?.trim();
    let rest = if let Some(inner) = raw_rest.strip_prefix('"') {
        inner.strip_suffix('"')?.trim()
    } else if raw_rest.contains('"') {
        // Reject malformed/unbalanced quotes safely.
        return None;
    } else {
        raw_rest
    };
    let words: Vec<&str> = rest.split_whitespace().collect();
    if words.is_empty() || words.len() > 4 {
        return None;
    }
    if words.iter().any(|word| OPEN_STOPWORDS.contains(word)) {
        return None;
    }
    if !words.iter().all(|word| {
        word.chars()
            .all(|c| c.is_alphanumeric() || c == '.' || c == '-')
    }) {
        return None;
    }
    Some(InstantMatch::Open(words.join(" ")))
}

fn match_type(text: &str) -> Option<InstantMatch> {
    let body = text.strip_prefix("type \"")?;
    let inner = body.strip_suffix('"')?;
    if inner.chars().count() > 500 || inner.contains(['\n', '\r']) {
        return None;
    }
    if !inner.chars().all(|c| !c.is_control() || c == '\t') {
        return None;
    }
    Some(InstantMatch::TypeText(inner.to_owned()))
}

/// Try to satisfy `text` without a model. `has_recent_scroll` enables the
/// relative phrases (`again`, `a little more`).
pub fn match_instant(text: &str, has_recent_scroll: bool) -> Option<InstantMatch> {
    let text = normalize(text);
    if text.is_empty() || is_multi_clause(&text) {
        return None;
    }
    if let Some(key) = match_key(&text) {
        return Some(InstantMatch::PressKey(key));
    }
    if let Some(scroll) = match_scroll(&text, has_recent_scroll) {
        return Some(scroll);
    }
    if let Some(typed) = match_type(&text) {
        return Some(typed);
    }
    match_open(&text)
}

/// Turn an instant match into a ready-to-run command. `last_dy` is the dy of
/// the previous scroll, used by relative repeats.
pub fn plan_instant(
    m: InstantMatch,
    width: i32,
    height: i32,
    last_dy: Option<i32>,
) -> Option<AssistantCmd> {
    if width <= 0 || height <= 0 {
        return None;
    }
    let cx = width / 2;
    let cy = height / 2;
    Some(match m {
        InstantMatch::PressKey(key) => AssistantCmd::PressKey {
            key: key.to_owned(),
        },
        InstantMatch::Open(target) => AssistantCmd::Open { target },
        InstantMatch::TypeText(text) => AssistantCmd::TypeText { text },
        InstantMatch::Scroll {
            dy_pct,
            repeat_scale_pct,
        } => {
            let dy = match (dy_pct, repeat_scale_pct, last_dy) {
                (Some(pct), _, _) => (height as i64 * pct as i64 / 100) as i32,
                (None, Some(scale), Some(last)) => (last as i64 * scale as i64 / 100) as i32,
                (None, Some(scale), None) => (height as i64 * scale as i64 / 200) as i32,
                _ => return None,
            };
            // Swipe opposite to the content direction: scrolling down moves
            // the finger up.
            AssistantCmd::Swipe {
                x1: cx,
                y1: cy,
                x2: cx,
                y2: cy - dy,
                duration_ms: 350,
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_match_in_three_languages() {
        assert_eq!(
            match_instant("Back", false),
            Some(InstantMatch::PressKey("BACK"))
        );
        assert_eq!(
            match_instant("hey mesa go home", false),
            Some(InstantMatch::PressKey("HOME"))
        );
        assert_eq!(
            match_instant("رجوع", false),
            Some(InstantMatch::PressKey("BACK"))
        );
        assert_eq!(
            match_instant("بگەڕێوە", false),
            Some(InstantMatch::PressKey("BACK"))
        );
    }

    #[test]
    fn scrolls_map_to_percentages() {
        assert_eq!(
            match_instant("scroll down", false),
            Some(InstantMatch::Scroll {
                dy_pct: Some(50),
                repeat_scale_pct: None
            })
        );
        assert_eq!(
            match_instant("page up", false),
            Some(InstantMatch::Scroll {
                dy_pct: Some(-85),
                repeat_scale_pct: None
            })
        );
        assert_eq!(match_instant("again", false), None, "needs a recent scroll");
        assert_eq!(
            match_instant("again", true),
            Some(InstantMatch::Scroll {
                dy_pct: None,
                repeat_scale_pct: Some(100)
            })
        );
    }

    #[test]
    fn multi_clause_phrases_fall_through() {
        assert_eq!(match_instant("back and home", false), None);
        assert_eq!(match_instant("scroll down, then tap", false), None);
        assert_eq!(match_instant("open the settings", false), None);
        assert_eq!(
            match_instant("type \"a and b\"", false),
            Some(InstantMatch::TypeText("a and b".to_owned()))
        );
    }

    #[test]
    fn open_rejects_articles_and_long_targets() {
        assert_eq!(
            match_instant("open camera", false),
            Some(InstantMatch::Open("camera".to_owned()))
        );
        assert_eq!(match_instant("open my camera", false), None);
        assert_eq!(match_instant("open one two three four five", false), None);
    }

    #[test]
    fn plan_scrolls_from_geometry() {
        let cmd = plan_instant(
            InstantMatch::Scroll {
                dy_pct: Some(50),
                repeat_scale_pct: None,
            },
            1000,
            2000,
            None,
        )
        .expect("cmd");
        assert_eq!(
            cmd,
            AssistantCmd::Swipe {
                x1: 500,
                y1: 1000,
                x2: 500,
                y2: 0,
                duration_ms: 350
            }
        );
        let up = plan_instant(
            InstantMatch::Scroll {
                dy_pct: Some(-50),
                repeat_scale_pct: None,
            },
            1000,
            2000,
            None,
        )
        .expect("cmd");
        assert_eq!(
            up,
            AssistantCmd::Swipe {
                x1: 500,
                y1: 1000,
                x2: 500,
                y2: 2000,
                duration_ms: 350
            }
        );
    }

    #[test]
    fn plan_repeats_scale_the_last_scroll() {
        let cmd = plan_instant(
            InstantMatch::Scroll {
                dy_pct: None,
                repeat_scale_pct: Some(50),
            },
            1000,
            2000,
            Some(-400),
        )
        .expect("cmd");
        assert_eq!(
            cmd,
            AssistantCmd::Swipe {
                x1: 500,
                y1: 1000,
                x2: 500,
                y2: 1200,
                duration_ms: 350
            }
        );
        assert_eq!(
            plan_instant(
                InstantMatch::Scroll {
                    dy_pct: None,
                    repeat_scale_pct: Some(50)
                },
                0,
                0,
                None
            ),
            None
        );
    }
}

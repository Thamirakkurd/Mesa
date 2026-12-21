//! Zero-LLM instant matcher: the cheapest possible path from a user phrase to
//! a command. Anything ambiguous deliberately falls through to the model.

use super::commands::AssistantCmd;

/// A phrase we can satisfy without a model call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InstantMatch {
    Scroll {
        dy_pct: Option<i32>,
        repeat_scale_pct: Option<u32>,
        duration_ms: u32,
    },
    SwipeHorizontal {
        /// Negative = swipe left (next), positive = swipe right (previous).
        dx_pct: i32,
    },
    PressKey(&'static str),
    Open(String),
    TypeText(String),
}

/// Prefixes that carry no meaning for the matcher.
const POLITE_PREFIXES: [&str; 10] = [
    "please ",
    "hey mesa ",
    "mesa ",
    "can you ",
    "could you ",
    "would you ",
    "okay ",
    "ok ",
    "now ",
    "just ",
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
        "volume up" | "turn up the volume" | "louder" => "VOLUME_UP",
        "volume down" | "turn down the volume" | "quieter" => "VOLUME_DOWN",
        "play" | "pause" | "resume" | "play pause" => "MEDIA_PLAY_PAUSE",
        _ => return None,
    })
}

fn match_swipe_horizontal(text: &str) -> Option<InstantMatch> {
    match text {
        "swipe left" | "next" => Some(InstantMatch::SwipeHorizontal { dx_pct: -60 }),
        "swipe right" | "previous" => Some(InstantMatch::SwipeHorizontal { dx_pct: 60 }),
        _ => None,
    }
}

fn match_scroll(text: &str, has_recent_scroll: bool) -> Option<InstantMatch> {
    let slow_down = ["scroll down slowly", "scroll slowly"];
    let slow_up = ["scroll up slowly"];
    let down = ["scroll down", "اسفل", "خوارەوە", "بو خوارێ"];
    let up = ["scroll up", "اعلى", "سەرەوە", "بو سەرێ"];
    let page_down = ["scroll down a page", "page down"];
    let page_up = ["scroll up a page", "page up"];
    let repeat = ["again", "more", "keep scrolling"];
    let little = ["a little more"];
    let has = |list: &[&str]| list.iter().any(|entry| text.contains(entry));
    if has(&slow_down) {
        return Some(InstantMatch::Scroll {
            dy_pct: Some(30),
            repeat_scale_pct: None,
            duration_ms: 650,
        });
    }
    if has(&slow_up) {
        return Some(InstantMatch::Scroll {
            dy_pct: Some(-30),
            repeat_scale_pct: None,
            duration_ms: 650,
        });
    }
    if has(&page_down) {
        return Some(InstantMatch::Scroll {
            dy_pct: Some(85),
            repeat_scale_pct: None,
            duration_ms: 350,
        });
    }
    if has(&page_up) {
        return Some(InstantMatch::Scroll {
            dy_pct: Some(-85),
            repeat_scale_pct: None,
            duration_ms: 350,
        });
    }
    if has(&down) {
        return Some(InstantMatch::Scroll {
            dy_pct: Some(50),
            repeat_scale_pct: None,
            duration_ms: 350,
        });
    }
    if has(&up) {
        return Some(InstantMatch::Scroll {
            dy_pct: Some(-50),
            repeat_scale_pct: None,
            duration_ms: 350,
        });
    }
    if has_recent_scroll {
        if has(&little) {
            return Some(InstantMatch::Scroll {
                dy_pct: None,
                repeat_scale_pct: Some(50),
                duration_ms: 350,
            });
        }
        if has(&repeat) {
            return Some(InstantMatch::Scroll {
                dy_pct: None,
                repeat_scale_pct: Some(100),
                duration_ms: 350,
            });
        }
    }
    None
}

/// Only derive links under YouTube's own origin, never from a supplied URL.
fn youtube_search(query: &str) -> Option<InstantMatch> {
    use std::fmt::Write;
    let query = query.trim();
    if query.is_empty() || query.len() > 480 || query.chars().any(char::is_control) {
        return None;
    }
    let mut url = String::from("https://www.youtube.com/results?search_query=");
    for byte in query.bytes() {
        if byte.is_ascii_alphanumeric() || b"-._~".contains(&byte) {
            url.push(char::from(byte));
        } else {
            write!(url, "%{byte:02X}").ok()?;
        }
    }
    Some(InstantMatch::Open(url))
}

fn youtube(text: &str) -> Option<InstantMatch> {
    const HISTORY: &str = "https://www.youtube.com/feed/history";
    const SUBSCRIPTIONS: &str = "https://www.youtube.com/feed/subscriptions";
    let target = text
        .strip_prefix("open ")
        .or_else(|| text.strip_prefix("go to "))
        .or_else(|| text.strip_prefix("show "))
        .map(|rest| rest.strip_prefix("my ").unwrap_or(rest))
        .map(|rest| rest.strip_prefix("the ").unwrap_or(rest));
    if let Some(page) = target {
        match page {
            "youtube history"
            | "youtube watch history"
            | "history on youtube"
            | "watch history on youtube" => return Some(InstantMatch::Open(HISTORY.into())),
            "youtube subscriptions" | "subscriptions on youtube" => {
                return Some(InstantMatch::Open(SUBSCRIPTIONS.into()));
            }
            _ => {}
        }
        let handle = page
            .strip_prefix("youtube channel @")
            .or_else(|| page.strip_prefix("youtube @"))
            .or_else(|| page.strip_prefix('@')?.strip_suffix(" on youtube"));
        if let Some(name) = handle {
            if (1..=100).contains(&name.len())
                && name
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
            {
                return Some(InstantMatch::Open(format!(
                    "https://www.youtube.com/@{name}"
                )));
            }
        }
    }
    let query = text
        .strip_prefix("search youtube for ")
        .or_else(|| text.strip_prefix("search on youtube for "))
        .or_else(|| {
            text.strip_prefix("search for ")?
                .strip_suffix(" on youtube")
        })
        .or_else(|| text.strip_prefix("search ")?.strip_suffix(" on youtube"))?;
    youtube_search(query)
}

/// Only take this shortcut after the runtime verifies the foreground package.
pub fn youtube_follow_up(raw: &str) -> Option<InstantMatch> {
    let text = normalize(raw);
    if is_multi_clause(&text) {
        return None;
    }
    match text.as_str() {
        "history"
        | "go to history"
        | "go to the history"
        | "open history"
        | "watch history"
        | "open watch history"
        | "go to watch history" => youtube("open youtube history"),
        "go to subscriptions" | "open subscriptions" => youtube("open youtube subscriptions"),
        _ => {
            let query = text.strip_prefix("search for ")?;
            if query.contains(" on ") || query.contains(" in ") {
                return None;
            }
            youtube_search(query)
        }
    }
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
    // An unresolved destination inside an app is a planning request.
    if rest.starts_with("youtube ") && rest != "youtube music" && rest != "youtube kids" {
        return None;
    }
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

/// Vague targets that must fall through to the model instead of local tapping.
const TAP_STOPWORDS: [&str; 10] = [
    "it",
    "this",
    "that",
    "there",
    "here",
    "something",
    "one",
    "first",
    "second",
    "last",
];

/// Match a single-clause tap phrase (`"tap create button"`, `"click search"`,
/// `"press subscribe"`) so the runtime can try a high-confidence local UI-tree
/// lookup before paying for a screenshot or LLM call.
pub fn match_tap_target(raw: &str) -> Option<String> {
    let text = normalize(raw);
    if text.is_empty() || is_multi_clause(&text) || match_key(&text).is_some() {
        return None;
    }
    let rest = ["tap ", "click ", "press ", "select ", "hit "]
        .iter()
        .find_map(|prefix| text.strip_prefix(prefix))?
        .trim();
    let rest = rest
        .strip_prefix("the ")
        .or_else(|| rest.strip_prefix("on "))
        .unwrap_or(rest)
        .trim();
    let rest = if let Some(inner) = rest.strip_prefix('"') {
        inner.strip_suffix('"')?.trim()
    } else if rest.contains('"') {
        return None;
    } else {
        rest
    };
    let words: Vec<&str> = rest.split_whitespace().collect();
    if words.is_empty() || words.len() > 5 {
        return None;
    }
    if words.iter().all(|w| TAP_STOPWORDS.contains(w)) {
        return None;
    }
    // Skip hardware/navigation key phrases so they stay on the key path.
    if match_key(&words.join(" ")).is_some() {
        return None;
    }
    Some(words.join(" "))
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
    if let Some(swipe) = match_swipe_horizontal(&text) {
        return Some(swipe);
    }
    if let Some(scroll) = match_scroll(&text, has_recent_scroll) {
        return Some(scroll);
    }
    if let Some(typed) = match_type(&text) {
        return Some(typed);
    }
    youtube(&text).or_else(|| match_open(&text))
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
        InstantMatch::SwipeHorizontal { dx_pct } => {
            let half = ((width as i64 * dx_pct.abs() as i64) / 200) as i32;
            let margin = (width / 10).max(60).min(cx);
            let (x1, x2) = if dx_pct < 0 {
                ((cx + half).min(width - margin), (cx - half).max(margin))
            } else {
                ((cx - half).max(margin), (cx + half).min(width - margin))
            };
            AssistantCmd::Swipe {
                x1,
                y1: cy,
                x2,
                y2: cy,
                duration_ms: 280,
            }
        }
        InstantMatch::Scroll {
            dy_pct,
            repeat_scale_pct,
            duration_ms,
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
                y2: (cy - dy).clamp(0, height - 1),
                duration_ms,
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn youtube_shortcuts_preserve_scope_and_encode_queries() {
        let history = InstantMatch::Open("https://www.youtube.com/feed/history".into());
        assert_eq!(
            match_instant("Open YouTube history", false),
            Some(history.clone())
        );
        assert_eq!(youtube_follow_up("Go to the history"), Some(history));
        assert_eq!(match_instant("go to history", false), None);
        assert_eq!(youtube_follow_up("search for dogs on Google"), None);
        assert_eq!(
            match_instant("Search YouTube for C++ & Rust", false),
            Some(InstantMatch::Open(
                "https://www.youtube.com/results?search_query=c%2B%2B%20%26%20rust".into()
            ))
        );
        assert_eq!(
            match_instant("Open YouTube channel @test", false),
            Some(InstantMatch::Open("https://www.youtube.com/@test".into()))
        );
        for prompt in [
            "open youtube channel @bad/path",
            "open youtube channel cats",
            "search youtube for cats and play the first one",
            "search youtube for",
        ] {
            assert_eq!(match_instant(prompt, false), None);
        }
    }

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
                repeat_scale_pct: None,
                duration_ms: 350,
            })
        );
        assert_eq!(
            match_instant("scroll slowly", false),
            Some(InstantMatch::Scroll {
                dy_pct: Some(30),
                repeat_scale_pct: None,
                duration_ms: 650,
            })
        );
        assert_eq!(
            match_instant("page up", false),
            Some(InstantMatch::Scroll {
                dy_pct: Some(-85),
                repeat_scale_pct: None,
                duration_ms: 350,
            })
        );
        assert_eq!(match_instant("again", false), None, "needs a recent scroll");
        assert_eq!(
            match_instant("again", true),
            Some(InstantMatch::Scroll {
                dy_pct: None,
                repeat_scale_pct: Some(100),
                duration_ms: 350,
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
                duration_ms: 350,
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
                duration_ms: 350,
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
                y2: 1999,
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
                duration_ms: 350,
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
                    repeat_scale_pct: Some(50),
                    duration_ms: 350,
                },
                0,
                0,
                None
            ),
            None
        );
    }

    #[test]
    fn polite_open_and_media_keys_match_instantly() {
        assert_eq!(
            match_instant("okay open TikTok!", false),
            Some(InstantMatch::Open("tiktok".to_owned()))
        );
        assert_eq!(
            match_instant("volume up", false),
            Some(InstantMatch::PressKey("VOLUME_UP"))
        );
        assert_eq!(
            match_instant("swipe left", false),
            Some(InstantMatch::SwipeHorizontal { dx_pct: -60 })
        );
    }

    #[test]
    fn tap_target_matches_simple_phrases_only() {
        assert_eq!(
            match_tap_target("tap the create button"),
            Some("create button".to_owned())
        );
        assert_eq!(match_tap_target("click search"), Some("search".to_owned()));
        assert_eq!(match_tap_target("press back"), None);
        assert_eq!(match_tap_target("tap it"), None);
        assert_eq!(match_tap_target("tap search and type cats"), None);
    }
}

//! Pilot Live (Preview): target interpretation and control matching.
//!
//! One pure matcher serves both the Settings "Try demo" (mesa-ui) and the
//! Rust runtime, so the demo and a real preview agree on what a target means.
//! Nothing here touches Android, the shell or the network, and nothing here
//! is logged: labels are user content.

use serde::{Deserialize, Serialize};

/// Longest target or label the preview accepts, in characters.
pub const MAX_LIVE_TARGET_CHARS: usize = 64;

/// Shortest and longest run identifiers accepted from the host (hex text).
const RUN_ID_MIN_LEN: usize = 16;
const RUN_ID_MAX_LEN: usize = 64;

/// Why a typed or spoken target was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LiveTargetError {
    Empty,
    TooLong,
}

impl LiveTargetError {
    /// Short inline explanation shown under the target field.
    pub fn message(self) -> &'static str {
        match self {
            Self::Empty => "Type or say the control to find.",
            Self::TooLong => "Keep the control name under 64 characters.",
        }
    }
}

/// Characters that carry no meaning on screen and are dropped before
/// comparing or displaying a label: soft hyphens, zero-width and bidi
/// controls, word joiners and the byte-order mark.
fn is_ignorable(ch: char) -> bool {
    matches!(
        ch,
        '\u{00AD}'
            | '\u{200B}'..='\u{200F}'
            | '\u{202A}'..='\u{202E}'
            | '\u{2060}'..='\u{2064}'
            | '\u{2066}'..='\u{206F}'
            | '\u{FEFF}'
    )
}

/// Drop ignorable characters, then turn every run of whitespace and control
/// characters (including NBSP) into one ASCII space and trim the ends.
fn collapse(text: &str) -> String {
    let cleaned: String = text.chars().filter(|ch| !is_ignorable(*ch)).collect();
    cleaned
        .split(|ch: char| ch.is_whitespace() || ch.is_control())
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

/// Turn what the user typed or spoke into the label to look for.
///
/// A leading `Find` or `Tap` (ASCII case-insensitive) followed by a label is
/// dropped, so `Find Search` and `Tap Search` both look for `Search`. Any
/// other text, in any language, is taken literally. Empty and oversized
/// input is refused.
pub fn interpret_live_target(raw: &str) -> Result<String, LiveTargetError> {
    let collapsed = collapse(raw);
    if collapsed.is_empty() {
        return Err(LiveTargetError::Empty);
    }
    if collapsed.chars().count() > MAX_LIVE_TARGET_CHARS {
        return Err(LiveTargetError::TooLong);
    }
    if let Some((verb, rest)) = collapsed.split_once(' ') {
        let action = verb.eq_ignore_ascii_case("find") || verb.eq_ignore_ascii_case("tap");
        if action && !rest.is_empty() {
            return Ok(rest.to_owned());
        }
    }
    Ok(collapsed)
}

/// A label taken literally, as the user typed or edited it: only whitespace is
/// collapsed. A leading `Find` or `Tap` is part of the label here, so a
/// hand-edited "Find Me" looks for "Find Me".
pub fn validate_live_label(raw: &str) -> Result<String, LiveTargetError> {
    let collapsed = collapse(raw);
    if collapsed.is_empty() {
        return Err(LiveTargetError::Empty);
    }
    if collapsed.chars().count() > MAX_LIVE_TARGET_CHARS {
        return Err(LiveTargetError::TooLong);
    }
    Ok(collapsed)
}

/// Comparison form of a label: format characters removed, whitespace
/// collapsed, every character lowercased. Matching is exact on this form;
/// there is no substring or prefix matching.
pub fn normalize_live_label(text: &str) -> String {
    let collapsed = collapse(text);
    let mut out = String::with_capacity(collapsed.len());
    for ch in collapsed.chars() {
        out.extend(ch.to_lowercase());
    }
    out
}

/// One control that carries a label, as seen by a caller.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LiveCandidate {
    /// Identity of the control. Several labels on one control share this
    /// value and count once.
    pub control: usize,
    /// The label text (a `text` or `content-desc` value).
    pub label: String,
    /// Whether the control is enabled. Disabled matches are reported, never
    /// chosen.
    pub enabled: bool,
}

/// Outcome of matching a target against candidates.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LiveMatch {
    /// Exactly one enabled control carries the label.
    One(usize),
    /// Two or more distinct enabled controls carry the label.
    Several(usize),
    /// The label is only on disabled controls.
    Disabled,
    /// No control carries the label.
    None,
}

/// Match `target` against `candidates` by normalized, exact label.
pub fn match_live_label(target: &str, candidates: &[LiveCandidate]) -> LiveMatch {
    let wanted = normalize_live_label(target);
    if wanted.is_empty() {
        return LiveMatch::None;
    }
    let mut enabled: Vec<usize> = Vec::new();
    let mut disabled = false;
    for candidate in candidates {
        if normalize_live_label(&candidate.label) != wanted {
            continue;
        }
        if !candidate.enabled {
            disabled = true;
            continue;
        }
        if !enabled.contains(&candidate.control) {
            enabled.push(candidate.control);
        }
    }
    match enabled.len() {
        0 if disabled => LiveMatch::Disabled,
        0 => LiveMatch::None,
        1 => LiveMatch::One(enabled[0]),
        count => LiveMatch::Several(count),
    }
}

/// Whether `id` looks like a run identifier this runtime minted: 16 to 64
/// hexadecimal characters, so it is safe inside a shell path and a payload.
pub fn valid_live_run_id(id: &str) -> bool {
    (RUN_ID_MIN_LEN..=RUN_ID_MAX_LEN).contains(&id.len())
        && id.bytes().all(|byte| byte.is_ascii_hexdigit())
}

/// Where a preview run is, as shown in Settings.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum PilotLivePhase {
    #[default]
    Idle,
    /// Warming the shell in the foreground.
    Arming,
    /// The pill is up and Rust is waiting for Point here (no screen read).
    Waiting,
    /// One screen read in progress, after Point here.
    Inspecting,
    /// One match is outlined on screen.
    Showing,
    /// The run ended; the message says how.
    Finished,
}

/// Visual weight of a status line.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum PilotLiveTone {
    #[default]
    Neutral,
    Working,
    Success,
    Warning,
    Failure,
}

/// Settings → Phone control → Pilot Live state, pushed whole on every change.
///
/// `target` is the raw field, `label` the interpreted label the user can
/// edit. Neither is persisted or logged.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PilotLiveView {
    /// The target draft as last set by the runtime (speech fills it).
    pub target: String,
    /// Bumped each time the runtime sets `target`, so the UI adopts a new
    /// target exactly once and never overwrites text typed since.
    pub target_revision: u64,
    pub label: String,
    /// Why `label` is unusable; empty when Start would be accepted.
    pub label_error: String,
    pub phase: PilotLivePhase,
    /// The current run identifier, or empty when idle.
    pub run_id: String,
    /// Whether the one-shot microphone is listening for the target.
    pub listening: bool,
    pub message: String,
    pub tone: PilotLiveTone,
}

/// Why a preview could not read the screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PilotLiveBlock {
    /// The UI dump timed out, failed or produced nothing.
    ScreenUnreadable,
    /// The dump was cut short or could not be parsed.
    ScreenIncomplete,
    /// Mesa or a system screen was in front, not an app.
    NotAnApp,
    /// The shell could not be warmed.
    ShellUnavailable,
    /// The floating pill never reported that it appeared.
    PillMissing,
    /// The outline could not be drawn over the app.
    OutlineUnavailable,
}

/// How one preview run ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PilotLiveOutcome {
    Found,
    NoMatch,
    Several(usize),
    Disabled,
    Blocked(PilotLiveBlock),
    /// App, display or rotation changed across the read.
    ContextChanged,
    TimedOut,
    Stopped,
}

/// Tone and user-facing text for one outcome. `label` is the target label;
/// the text may show it, but callers must never log it.
pub fn describe_live_outcome(outcome: PilotLiveOutcome, label: &str) -> (PilotLiveTone, String) {
    match outcome {
        PilotLiveOutcome::Found => (
            PilotLiveTone::Success,
            format!("Found one “{label}”. Outline shown for 2 seconds."),
        ),
        PilotLiveOutcome::NoMatch => (
            PilotLiveTone::Warning,
            format!("No “{label}” on that screen. Nothing was tapped."),
        ),
        PilotLiveOutcome::Several(count) => (
            PilotLiveTone::Warning,
            format!("{count} controls match “{label}”. Nothing outlined; use a more exact label."),
        ),
        PilotLiveOutcome::Disabled => (
            PilotLiveTone::Warning,
            format!("“{label}” is only on disabled controls. Nothing outlined."),
        ),
        PilotLiveOutcome::Blocked(PilotLiveBlock::ScreenUnreadable) => (
            PilotLiveTone::Failure,
            "The screen could not be read. Nothing was tapped.".to_owned(),
        ),
        PilotLiveOutcome::Blocked(PilotLiveBlock::ScreenIncomplete) => (
            PilotLiveTone::Failure,
            "The screen was only partly readable. Nothing was outlined.".to_owned(),
        ),
        PilotLiveOutcome::Blocked(PilotLiveBlock::NotAnApp) => (
            PilotLiveTone::Failure,
            "Mesa or a system screen was in front. Switch to the app, then start again."
                .to_owned(),
        ),
        PilotLiveOutcome::Blocked(PilotLiveBlock::ShellUnavailable) => (
            PilotLiveTone::Failure,
            "Shizuku could not start the shell. Check Shizuku, then start again.".to_owned(),
        ),
        PilotLiveOutcome::Blocked(PilotLiveBlock::OutlineUnavailable) => (
            PilotLiveTone::Failure,
            "The outline could not be drawn over the app. Nothing was tapped.".to_owned(),
        ),
        PilotLiveOutcome::Blocked(PilotLiveBlock::PillMissing) => (
            PilotLiveTone::Failure,
            "The floating pill did not appear. Allow Mesa to draw over other apps, then start again."
                .to_owned(),
        ),
        PilotLiveOutcome::ContextChanged => (
            PilotLiveTone::Failure,
            "The app, display or rotation changed during the read. Nothing was outlined."
                .to_owned(),
        ),
        PilotLiveOutcome::TimedOut => (
            PilotLiveTone::Warning,
            "No Point here press within 30 seconds. Nothing was read.".to_owned(),
        ),
        PilotLiveOutcome::Stopped => (PilotLiveTone::Neutral, "Stopped.".to_owned()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn candidate(control: usize, label: &str, enabled: bool) -> LiveCandidate {
        LiveCandidate {
            control,
            label: label.to_owned(),
            enabled,
        }
    }

    #[test]
    fn an_edited_label_is_literal_and_only_collapses_whitespace() {
        assert_eq!(validate_live_label("Find Me").as_deref(), Ok("Find Me"));
        assert_eq!(
            validate_live_label("  tap   Save ").as_deref(),
            Ok("tap Save")
        );
        assert_eq!(validate_live_label("   "), Err(LiveTargetError::Empty));
        let over = "x".repeat(MAX_LIVE_TARGET_CHARS + 1);
        assert_eq!(validate_live_label(&over), Err(LiveTargetError::TooLong));
    }

    #[test]
    fn find_and_tap_prefixes_are_interpreted_and_nothing_else_is() {
        assert_eq!(interpret_live_target("Search").as_deref(), Ok("Search"));
        assert_eq!(
            interpret_live_target("Find Search").as_deref(),
            Ok("Search")
        );
        assert_eq!(
            interpret_live_target("tap  Search ").as_deref(),
            Ok("Search")
        );
        // A bare verb is a label, not an instruction.
        assert_eq!(interpret_live_target("Find").as_deref(), Ok("Find"));
        // Other languages stay literal.
        assert_eq!(interpret_live_target("بحث").as_deref(), Ok("بحث"));
        assert_eq!(
            interpret_live_target("Find بحث").as_deref(),
            Ok("بحث"),
            "the English verb is still removed in front of any label"
        );
    }

    #[test]
    fn empty_and_oversized_targets_are_refused() {
        assert_eq!(interpret_live_target("   "), Err(LiveTargetError::Empty));
        assert_eq!(
            interpret_live_target("\u{200B}\n\t"),
            Err(LiveTargetError::Empty)
        );
        let exact = "a".repeat(MAX_LIVE_TARGET_CHARS);
        assert_eq!(interpret_live_target(&exact).as_deref(), Ok(exact.as_str()));
        let over = "a".repeat(MAX_LIVE_TARGET_CHARS + 1);
        assert_eq!(interpret_live_target(&over), Err(LiveTargetError::TooLong));
    }

    #[test]
    fn exact_and_unicode_labels_match_after_normalization() {
        assert_eq!(normalize_live_label("  Search\u{00A0}Now "), "search now");
        assert_eq!(normalize_live_label("Gmail\u{200B}"), "gmail");
        assert_eq!(normalize_live_label("ÉCOLE"), "école");
        let candidates = [candidate(1, "Ok", true), candidate(2, "موافق", true)];
        assert_eq!(match_live_label("ok", &candidates), LiveMatch::One(1));
        assert_eq!(match_live_label("OK", &candidates), LiveMatch::One(1));
        assert_eq!(match_live_label("موافق", &candidates), LiveMatch::One(2));
        // Substrings and prefixes never match.
        assert_eq!(
            match_live_label("Sea", &[candidate(1, "Search", true)]),
            LiveMatch::None
        );
    }

    #[test]
    fn several_distinct_controls_are_ambiguous_but_one_control_counts_once() {
        let two = [candidate(1, "Search", true), candidate(2, "Search", true)];
        assert_eq!(match_live_label("Search", &two), LiveMatch::Several(2));
        // The label node and its clickable parent are one control.
        let one = [candidate(7, "Search", true), candidate(7, "search", true)];
        assert_eq!(match_live_label("Search", &one), LiveMatch::One(7));
    }

    #[test]
    fn disabled_matches_are_reported_never_chosen() {
        let only_disabled = [candidate(1, "Send", false)];
        assert_eq!(
            match_live_label("Send", &only_disabled),
            LiveMatch::Disabled
        );
        let mixed = [candidate(1, "Send", false), candidate(2, "Send", true)];
        assert_eq!(match_live_label("Send", &mixed), LiveMatch::One(2));
        assert_eq!(match_live_label("", &mixed), LiveMatch::None);
    }

    #[test]
    fn run_ids_must_be_bounded_hex() {
        assert!(valid_live_run_id("0123456789abcdef"));
        assert!(!valid_live_run_id("0123456789abcde"));
        assert!(!valid_live_run_id("0123456789abcdeg"));
        assert!(!valid_live_run_id("0123456789abcdef; rm -rf /"));
        assert!(!valid_live_run_id(&"a".repeat(RUN_ID_MAX_LEN + 1)));
    }

    #[test]
    fn every_outcome_has_distinct_text() {
        let outcomes = [
            PilotLiveOutcome::Found,
            PilotLiveOutcome::NoMatch,
            PilotLiveOutcome::Several(2),
            PilotLiveOutcome::Disabled,
            PilotLiveOutcome::Blocked(PilotLiveBlock::ScreenUnreadable),
            PilotLiveOutcome::Blocked(PilotLiveBlock::ScreenIncomplete),
            PilotLiveOutcome::Blocked(PilotLiveBlock::NotAnApp),
            PilotLiveOutcome::Blocked(PilotLiveBlock::ShellUnavailable),
            PilotLiveOutcome::Blocked(PilotLiveBlock::PillMissing),
            PilotLiveOutcome::Blocked(PilotLiveBlock::OutlineUnavailable),
            PilotLiveOutcome::ContextChanged,
            PilotLiveOutcome::TimedOut,
            PilotLiveOutcome::Stopped,
        ];
        let texts: Vec<String> = outcomes
            .iter()
            .map(|outcome| describe_live_outcome(*outcome, "Search").1)
            .collect();
        for (index, text) in texts.iter().enumerate() {
            assert!(!text.is_empty());
            assert!(
                !texts[..index].contains(text),
                "duplicate outcome text: {text}"
            );
        }
        assert!(describe_live_outcome(PilotLiveOutcome::TimedOut, "x")
            .1
            .contains("30 seconds"));
    }
}

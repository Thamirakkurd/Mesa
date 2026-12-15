//! One normalised Reviewer decision shared by the runtime and the UI.
//!
//! The Orchestrator Reviewer answers with a JSON verdict. [`parse_review`]
//! is the only place that interprets that answer: the runtime routes on the
//! returned [`ReviewOutcome`] and the UI renders the very same value, so the
//! two can never disagree. Display fallbacks (such as a "tools used" line)
//! never control routing; an unusable answer is
//! [`ReviewOutcome::Incomplete`], which never starts a Fixer.

use serde_json::Value;

/// Prefix of the persisted summary line for an incomplete review.
pub const REVIEW_INCOMPLETE_LABEL: &str = "Review incomplete";

/// Legacy display text a tools-only reviewer used to persist as its output.
const TOOLS_ONLY_PLACEHOLDER: &str = "_No final summary was written.";
/// Longest prose detail kept as a finding.
const MAX_PROSE_DETAIL: usize = 240;
/// Longest reply scanned for JSON objects.
const MAX_SCAN_BYTES: usize = 64 * 1024;

/// One blocking finding from a reviewer verdict.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReviewIssue {
    pub file: String,
    pub line: Option<u32>,
    pub detail: String,
}

impl ReviewIssue {
    fn location(&self) -> Option<String> {
        match (self.file.as_str(), self.line) {
            ("", _) | (".", _) => None,
            (file, Some(line)) => Some(format!("{file}:{line}")),
            (file, None) => Some(file.to_owned()),
        }
    }

    /// Single-line rendering for prompts and run summaries.
    pub fn render(&self) -> String {
        let location = self.location().unwrap_or_else(|| "review".to_owned());
        format!("- {location}: {}", self.detail.trim())
    }

    /// Markdown bullet for a Review step.
    pub fn markdown(&self) -> String {
        match self.location() {
            Some(location) => format!("- `{location}` — {}", self.detail.trim()),
            None => format!("- {}", self.detail.trim()),
        }
    }
}

/// Why a reviewer answer could not be turned into a decision.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IncompleteReason {
    /// No text and no tool use.
    Empty,
    /// Tools were used but no answer text was written.
    ToolsOnly,
    /// Text without a pass/fail verdict.
    MissingVerdict,
    /// A JSON verdict that does not parse.
    MalformedJson,
    /// Several verdicts, or `pass` and `verdict` disagreeing, without findings.
    Contradictory,
    /// Verdict fields of the wrong type or with unknown words.
    InvalidFields,
    /// An `issues` list with no usable entry.
    InvalidIssues,
    /// An explicit failure that lists no usable finding.
    NoDetails,
}

impl IncompleteReason {
    /// Short human reason shown next to "Review incomplete".
    pub fn describe(self) -> &'static str {
        match self {
            Self::Empty => "the reviewer returned no answer",
            Self::ToolsOnly => "the reviewer used tools but wrote no verdict",
            Self::MissingVerdict => "the reply had no pass/fail verdict",
            Self::MalformedJson => "the verdict JSON could not be read",
            Self::Contradictory => "the verdict contradicted itself",
            Self::InvalidFields => "the verdict fields were invalid",
            Self::InvalidIssues => "the issue list had no usable entry",
            Self::NoDetails => "the reviewer failed the change without a usable issue",
        }
    }
}

impl std::fmt::Display for IncompleteReason {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.describe())
    }
}

/// The one routing decision for a finished review.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReviewOutcome {
    /// Unambiguous approval with zero findings.
    Pass,
    /// Concrete blocking findings (never empty).
    NeedsChanges(Vec<ReviewIssue>),
    /// No usable verdict: never starts a Fixer.
    Incomplete(IncompleteReason),
}

impl ReviewOutcome {
    pub fn is_pass(&self) -> bool {
        matches!(self, Self::Pass)
    }

    /// Blocking findings; empty unless the review needs changes.
    pub fn issues(&self) -> &[ReviewIssue] {
        match self {
            Self::NeedsChanges(issues) => issues,
            _ => &[],
        }
    }

    pub fn incomplete_reason(&self) -> Option<IncompleteReason> {
        match self {
            Self::Incomplete(reason) => Some(*reason),
            _ => None,
        }
    }

    /// Plain summary persisted into a run's merged output.
    pub fn summary(&self) -> String {
        match self {
            Self::Pass => "Review: PASS".to_owned(),
            Self::NeedsChanges(issues) => {
                let mut text = format!("Review: FAIL ({} issue(s))", issues.len());
                for issue in issues {
                    text.push('\n');
                    text.push_str(&issue.render());
                }
                text
            }
            Self::Incomplete(reason) => format!("{REVIEW_INCOMPLETE_LABEL}: {reason}"),
        }
    }

    /// Markdown shown for a settled Review step.
    pub fn markdown(&self) -> String {
        match self {
            Self::Pass => "**Review: PASS**".to_owned(),
            Self::NeedsChanges(issues) => {
                let mut text = format!("**Review: FAIL ({} issue(s))**", issues.len());
                for issue in issues {
                    text.push('\n');
                    text.push_str(&issue.markdown());
                }
                text
            }
            Self::Incomplete(reason) => format!("**{REVIEW_INCOMPLETE_LABEL}** — {reason}"),
        }
    }
}

/// Decide a finished review from the reviewer's raw answer and the number
/// of tool calls it made. An empty answer is incomplete, never a pass.
pub fn review_outcome(raw: &str, tools_used: usize) -> ReviewOutcome {
    if raw.trim().is_empty() {
        let reason = if tools_used > 0 {
            IncompleteReason::ToolsOnly
        } else {
            IncompleteReason::Empty
        };
        return ReviewOutcome::Incomplete(reason);
    }
    parse_review(raw)
}

/// Parse a reviewer answer into one decision.
///
/// Accepts strict JSON, JSON fenced or wrapped in prose, `pass` booleans or
/// `verdict` words (`pass`/`approved`, `fail`/`rejected`, ...), and `issues`
/// items written as objects (`file`/`path`, optional `line`,
/// `detail`/`message`/`issue`/`description`) or plain strings. Without JSON
/// only an unambiguous leading verdict counts. Everything else is
/// [`ReviewOutcome::Incomplete`]: a silent or confused reviewer can never
/// wave changes through, and can never launch a Fixer either.
pub fn parse_review(raw: &str) -> ReviewOutcome {
    let text = raw.trim();
    if text.is_empty() {
        return ReviewOutcome::Incomplete(IncompleteReason::Empty);
    }
    if text.starts_with(TOOLS_ONLY_PLACEHOLDER) {
        return ReviewOutcome::Incomplete(IncompleteReason::ToolsOnly);
    }
    let (spans, mut malformed) = json_object_spans(text);
    let mut parsed_spans: Vec<(usize, usize)> = Vec::new();
    let mut decisive: Vec<((usize, usize), ReviewOutcome)> = Vec::new();
    let mut parsed_any = false;
    for span in spans {
        let Ok(value) = serde_json::from_str::<Value>(span.raw) else {
            if looks_like_json(span.raw) || span.raw.to_ascii_lowercase().contains("\"issues\"") {
                malformed = true;
            }
            continue;
        };
        parsed_any = true;
        parsed_spans.push((span.start, span.end));
        if let Some(outcome) = outcome_from_object(&value) {
            decisive.push(((span.start, span.end), outcome));
        }
    }
    if malformed {
        return ReviewOutcome::Incomplete(IncompleteReason::MalformedJson);
    }
    if let Some((first_range, first)) = decisive.first() {
        let all_match = decisive.iter().all(|(_, other)| match (first, other) {
            (ReviewOutcome::NeedsChanges(a), ReviewOutcome::NeedsChanges(b)) => a == b,
            _ => same_kind(other, first),
        });
        if !all_match {
            return ReviewOutcome::Incomplete(IncompleteReason::Contradictory);
        }
        if has_competing_prose(text, &parsed_spans, first_range.0, first) {
            return ReviewOutcome::Incomplete(IncompleteReason::Contradictory);
        }
        return first.clone();
    }
    if parsed_any {
        return ReviewOutcome::Incomplete(IncompleteReason::MissingVerdict);
    }
    if looks_like_json(text) {
        return ReviewOutcome::Incomplete(IncompleteReason::MalformedJson);
    }
    prose_outcome(text)
}

struct JsonSpan<'a> {
    start: usize,
    end: usize,
    raw: &'a str,
}

/// Whether `text` (outside parsed JSON spans) has a competing verdict or
/// introduces the JSON object as an embedded example alongside prose text.
fn has_competing_prose(
    text: &str,
    parsed_spans: &[(usize, usize)],
    first_start: usize,
    json_outcome: &ReviewOutcome,
) -> bool {
    let prefix = strip_fence_markers(&text[..first_start]);
    if is_example_lead_in(&prefix) {
        return true;
    }
    let outside = text_outside_spans(text, parsed_spans);
    let outside_clean = strip_fence_markers(&outside);
    if outside_clean.trim().is_empty() {
        return false;
    }
    const PROSE_REJECTS: &[&str] = &[
        "not approved",
        "not pass",
        "do not approve",
        "don't approve",
    ];
    let lower_outside = outside_clean.to_ascii_lowercase();
    if json_outcome.is_pass()
        && PROSE_REJECTS
            .iter()
            .any(|phrase| lower_outside.contains(phrase))
    {
        return true;
    }
    for line in outside_clean.lines() {
        let plain: String = line.chars().filter(|ch| !matches!(ch, '*' | '`')).collect();
        let plain = plain.trim_matches(|ch: char| ch.is_whitespace() || matches!(ch, '#' | '>'));
        if plain.is_empty() {
            continue;
        }
        let lower = plain.to_ascii_lowercase();
        let Some((prose_passed, rest_start)) = leading_verdict(&lower) else {
            continue;
        };
        match json_outcome {
            ReviewOutcome::Pass => {
                if !prose_passed {
                    return true;
                }
                let scan = lower[rest_start..]
                    .replace("no blocking issues", "")
                    .replace("no issues", "");
                if has_doubt(&scan) {
                    return true;
                }
            }
            ReviewOutcome::NeedsChanges(_) => {
                if prose_passed {
                    return true;
                }
            }
            ReviewOutcome::Incomplete(_) => return true,
        }
    }
    false
}

/// Whether the text right before a JSON object introduces it as an example
/// (e.g. `Example:`, `For example:`, `e.g.:`).
fn is_example_lead_in(prefix: &str) -> bool {
    let trimmed = prefix
        .trim_end_matches(|ch: char| ch.is_whitespace() || matches!(ch, ':' | '-' | '—' | '–'))
        .to_ascii_lowercase();
    trimmed.ends_with("example") || trimmed.ends_with("e.g.") || trimmed.ends_with("e.g")
}

/// Copy `text` omitting byte ranges in `spans` (assumed sorted, non-overlapping).
fn text_outside_spans(text: &str, spans: &[(usize, usize)]) -> String {
    let mut out = String::with_capacity(text.len());
    let mut cursor = 0;
    for &(start, end) in spans {
        if start > cursor && start <= text.len() {
            out.push_str(&text[cursor..start]);
        }
        cursor = end.min(text.len());
    }
    if cursor < text.len() {
        out.push_str(&text[cursor..]);
    }
    out
}

/// Remove markdown code fence delimiter lines (e.g. ```` ```json ```` / ```` ``` ````).
fn strip_fence_markers(text: &str) -> String {
    text.lines()
        .filter(|line| !line.trim_start().starts_with("```"))
        .collect::<Vec<_>>()
        .join("\n")
}

/// Whether two outcomes are the same kind of decision.
fn same_kind(a: &ReviewOutcome, b: &ReviewOutcome) -> bool {
    std::mem::discriminant(a) == std::mem::discriminant(b)
}

/// Whether a reply that parsed no object was an attempt at a JSON verdict.
fn looks_like_json(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    text.starts_with('{')
        || text.starts_with("```")
        || lower.contains("\"pass\"")
        || lower.contains("\"verdict\"")
}

/// Top-level balanced `{...}` spans of `text`, honouring strings.
/// Returns `(spans, malformed)` where `malformed` is `true` if an unclosed
/// `{` looks like a truncated JSON object.
fn json_object_spans(text: &str) -> (Vec<JsonSpan<'_>>, bool) {
    let mut end = text.len().min(MAX_SCAN_BYTES);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    let text = &text[..end];
    let mut spans = Vec::new();
    let mut from = 0;
    let mut malformed = false;
    while let Some(offset) = text[from..].find('{') {
        let start = from + offset;
        match balanced_end(&text[start..]) {
            Some(len) => {
                spans.push(JsonSpan {
                    start,
                    end: start + len,
                    raw: &text[start..start + len],
                });
                from = start + len;
            }
            None => {
                let tail = &text[start..];
                let after_brace = tail[1..].trim_start();
                if after_brace.is_empty()
                    || after_brace.starts_with('"')
                    || looks_like_json(tail)
                    || tail.to_ascii_lowercase().contains("\"issues\"")
                {
                    malformed = true;
                    break;
                }
                from = start + 1;
            }
        }
    }
    (spans, malformed)
}

/// Byte length of the balanced object starting at `text[0] == '{'`.
fn balanced_end(text: &str) -> Option<usize> {
    let mut depth = 0i32;
    let mut in_string = false;
    let mut escaped = false;
    for (index, ch) in text.char_indices() {
        if in_string {
            match ch {
                '\\' => escaped = !escaped,
                '"' if !escaped => in_string = false,
                _ => escaped = false,
            }
            continue;
        }
        match ch {
            '"' => in_string = true,
            '{' => depth += 1,
            '}' => {
                depth -= 1;
                if depth == 0 {
                    return Some(index + ch.len_utf8());
                }
            }
            _ => {}
        }
    }
    None
}

/// What a verdict field claims.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Claim {
    Absent,
    Pass,
    Fail,
    Invalid,
}

/// The `issues` list of a verdict object.
struct IssueList {
    valid: Vec<ReviewIssue>,
    /// The list was not an array, or an entry had no usable detail.
    broken: bool,
}

/// Decision for one parsed JSON object; `None` when it carries neither a
/// `pass` nor a `verdict` field (an unrelated object in the reply).
fn outcome_from_object(value: &Value) -> Option<ReviewOutcome> {
    let map = value.as_object()?;
    let pass_field = map.get("pass");
    let verdict_field = map.get("verdict");
    if pass_field.is_none() && verdict_field.is_none() {
        return None;
    }
    let flag = match pass_field {
        None => Claim::Absent,
        Some(Value::Bool(true)) => Claim::Pass,
        Some(Value::Bool(false)) => Claim::Fail,
        Some(_) => Claim::Invalid,
    };
    let word = match verdict_field {
        None => Claim::Absent,
        Some(Value::String(word)) => verdict_word(word),
        Some(_) => Claim::Invalid,
    };
    let issues = collect_issues(map.get("issues"));
    let conflict = flag != Claim::Absent && word != Claim::Absent && flag != word;
    let invalid = flag == Claim::Invalid || word == Claim::Invalid;
    if !issues.valid.is_empty() {
        // A non-empty valid list overrides a contradictory pass flag, but
        // verdict fields of the wrong type are not trusted at all.
        if invalid {
            return Some(ReviewOutcome::Incomplete(IncompleteReason::InvalidFields));
        }
        return Some(ReviewOutcome::NeedsChanges(issues.valid));
    }
    // An invalid list never becomes a pass by dropping its bad entries.
    if issues.broken {
        return Some(ReviewOutcome::Incomplete(IncompleteReason::InvalidIssues));
    }
    if invalid {
        return Some(ReviewOutcome::Incomplete(IncompleteReason::InvalidFields));
    }
    if conflict {
        return Some(ReviewOutcome::Incomplete(IncompleteReason::Contradictory));
    }
    let claim = if flag == Claim::Absent { word } else { flag };
    Some(match claim {
        Claim::Pass => ReviewOutcome::Pass,
        _ => ReviewOutcome::Incomplete(IncompleteReason::NoDetails),
    })
}

/// A `verdict` word as a claim.
fn verdict_word(word: &str) -> Claim {
    let normal = word.trim().to_ascii_lowercase().replace(['-', ' '], "_");
    match normal.as_str() {
        "pass" | "passed" | "approve" | "approved" | "lgtm" => Claim::Pass,
        "fail" | "failed" | "reject" | "rejected" => Claim::Fail,
        "block" | "blocked" | "needs_changes" => Claim::Fail,
        "changes_requested" | "request_changes" => Claim::Fail,
        _ => Claim::Invalid,
    }
}

fn collect_issues(value: Option<&Value>) -> IssueList {
    let mut list = IssueList {
        valid: Vec::new(),
        broken: false,
    };
    match value {
        None | Some(Value::Null) => {}
        Some(Value::Array(items)) => {
            for item in items {
                match issue_from_value(item) {
                    Some(issue) => list.valid.push(issue),
                    None => list.broken = true,
                }
            }
        }
        Some(_) => list.broken = true,
    }
    list
}

/// One issue object/string from a verdict's `issues` array.
fn issue_from_value(value: &Value) -> Option<ReviewIssue> {
    if let Some(text) = value.as_str() {
        let detail = text.trim();
        if detail.is_empty() || is_unusable_issue_detail(detail) {
            return None;
        }
        return Some(ReviewIssue {
            file: String::new(),
            line: None,
            detail: detail.to_owned(),
        });
    }
    let object = value.as_object()?;
    let text_of = |keys: &[&str]| {
        keys.iter()
            .find_map(|key| object.get(*key))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|text| !text.is_empty())
    };
    let detail = text_of(&["detail", "message", "issue", "description"])?;
    if is_unusable_issue_detail(detail) {
        return None;
    }
    Some(ReviewIssue {
        file: text_of(&["file", "path"]).unwrap_or_default().to_owned(),
        line: object
            .get("line")
            .and_then(Value::as_u64)
            .and_then(|n| u32::try_from(n).ok()),
        detail: detail.to_owned(),
    })
}

/// Multi-word phrases that make a prose "pass" ambiguous or conditional.
const DOUBT_PHRASES: &[&str] = &[
    "not approved",
    "not pass",
    "do not approve",
    "don't approve",
    "only if",
    "provided that",
    "as long as",
    "on condition",
    "need to",
    "needs to",
    "data loss",
    "unable to",
];

/// Single words (checked on word boundaries) that make a prose "pass"
/// ambiguous or conditional.
const DOUBT_WORDS: &[&str] = &[
    "reject",
    "rejected",
    "rejects",
    "fail",
    "failed",
    "fails",
    "failing",
    "issue",
    "issues",
    "problem",
    "problems",
    "bug",
    "bugs",
    "error",
    "errors",
    "however",
    "but",
    "although",
    "though",
    "yet",
    "unless",
    "if",
    "assuming",
    "conditional",
    "conditionally",
    "except",
    "caveat",
    "concern",
    "concerns",
    "blocker",
    "blockers",
    "incorrect",
    "broken",
    "missing",
    "must",
    "should",
    "needs",
    "need",
    "pending",
    "until",
    "still",
    "wrong",
    "flaw",
    "flaws",
    "defect",
    "defects",
    "incomplete",
    "partial",
    "partially",
    "untested",
    "warning",
    "warnings",
    "regression",
    "cannot",
    "can't",
];

fn has_doubt(scan: &str) -> bool {
    DOUBT_PHRASES.iter().any(|phrase| scan.contains(phrase))
        || DOUBT_WORDS.iter().any(|word| contains_word(scan, word))
}

fn contains_word(text: &str, word: &str) -> bool {
    text.match_indices(word).any(|(start, _)| {
        let before = text[..start].chars().next_back();
        let after = text[start + word.len()..].chars().next();
        !before.is_some_and(|ch| ch.is_alphanumeric() || ch == '_')
            && !after.is_some_and(|ch| ch.is_alphanumeric() || ch == '_')
    })
}

/// Decision for a reply without JSON: only an unambiguous leading verdict.
fn prose_outcome(text: &str) -> ReviewOutcome {
    let plain: String = text.chars().filter(|ch| !matches!(ch, '*' | '`')).collect();
    let plain = plain.trim_matches(|ch: char| ch.is_whitespace() || matches!(ch, '#' | '>'));
    let lower = plain.to_ascii_lowercase();
    let Some((passed, rest_start)) = leading_verdict(&lower) else {
        return ReviewOutcome::Incomplete(IncompleteReason::MissingVerdict);
    };
    if passed {
        let scan = lower[rest_start..]
            .replace("no blocking issues", "")
            .replace("no issues", "");
        if has_doubt(&scan) {
            return ReviewOutcome::Incomplete(IncompleteReason::MissingVerdict);
        }
        return ReviewOutcome::Pass;
    }
    let rest = plain[rest_start..].trim_matches(is_separator);
    if rest.chars().count() < 8 || is_unusable_issue_detail(rest) {
        return ReviewOutcome::Incomplete(IncompleteReason::NoDetails);
    }
    let detail: String = rest.chars().take(MAX_PROSE_DETAIL).collect();
    ReviewOutcome::NeedsChanges(vec![ReviewIssue {
        file: String::new(),
        line: None,
        detail,
    }])
}

/// Whether `ch` may directly follow a verdict word.
fn is_word_end(ch: char) -> bool {
    ch.is_whitespace() || matches!(ch, '.' | ',' | ';' | ':' | '!')
}

/// Whitespace and punctuation between a verdict label, word and detail.
fn is_separator(ch: char) -> bool {
    ch.is_whitespace() || matches!(ch, '.' | '!' | ':' | '-' | '—' | '–' | '=')
}

/// Whether an issue detail is a placeholder or Mesa's own diagnostic note
/// rather than a real code finding.
fn is_unusable_issue_detail(detail: &str) -> bool {
    let trimmed = detail
        .trim_matches(|ch: char| ch.is_whitespace() || matches!(ch, '*' | '_' | '`'))
        .trim_end_matches(|ch: char| {
            ch.is_whitespace() || matches!(ch, '.' | '!' | '?' | ':' | ';' | ',')
        });
    if !trimmed.chars().any(char::is_alphanumeric) {
        return true;
    }
    let normal = trimmed
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_ascii_lowercase();
    if normal.starts_with("no final summary was written")
        || normal.starts_with("review incomplete")
        || normal.starts_with("stage finished with no output")
    {
        return true;
    }
    matches!(
        normal.as_str(),
        "na" | "n/a"
            | "n a"
            | "none"
            | "nil"
            | "null"
            | "nothing"
            | "empty"
            | "tbd"
            | "todo"
            | "placeholder"
            | "unknown"
            | "unspecified"
            | "no details"
            | "no details given"
            | "no details provided"
            | "no issue"
            | "no issues"
            | "no issues found"
            | "no issues listed"
            | "no blocking issues"
            | "no blocking issues found"
            | "no findings"
            | "no errors"
            | "no problems"
            | "none found"
            | "none listed"
            | "nothing found"
            | "nothing to fix"
            | "all good"
            | "looks good"
            | "lgtm"
            | "pass"
            | "passed"
            | "approved"
            | "no final summary"
            | "no summary"
            | "no verdict"
            | "no output"
            | "the reviewer returned no answer"
            | "the reviewer used tools but wrote no verdict"
            | "the reply had no pass/fail verdict"
            | "the verdict json could not be read"
            | "the verdict contradicted itself"
            | "the verdict fields were invalid"
            | "the issue list had no usable entry"
            | "the reviewer failed the change without a usable issue"
    )
}

/// Leading verdict of a lowercase reply: `(passed, byte offset after it)`.
///
/// Only the start of the reply counts (`verdict: pass`, `review: fail`, a
/// bare `approved`, `review passed`, ...); an approval word buried in the
/// middle of a sentence is incidental and ignored.
fn leading_verdict(lower: &str) -> Option<(bool, usize)> {
    const PASS: [&str; 5] = ["passed", "pass", "approved", "approve", "lgtm"];
    const FAIL: [&str; 5] = ["failed", "fail", "rejected", "reject", "blocked"];
    const LABELS: [&str; 3] = ["review verdict", "verdict", "review"];
    for clean in ["no blocking issues", "no issues"] {
        if lower.starts_with(clean) {
            return Some((true, clean.len()));
        }
    }
    let mut offset = 0;
    for label in LABELS {
        let Some(after) = lower.strip_prefix(label) else {
            continue;
        };
        let trimmed = after.trim_start_matches(is_separator);
        if trimmed.len() != after.len() {
            offset = lower.len() - trimmed.len();
            break;
        }
    }
    let body = &lower[offset..];
    for (words, passed) in [(PASS, true), (FAIL, false)] {
        for word in words {
            let Some(after) = body.strip_prefix(word) else {
                continue;
            };
            let boundary = after.chars().next().is_none_or(is_word_end);
            if boundary {
                return Some((passed, offset + word.len()));
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::{
        parse_review, review_outcome, IncompleteReason, ReviewOutcome, REVIEW_INCOMPLETE_LABEL,
    };

    fn assert_reason(raw: &str, reason: IncompleteReason) {
        assert_eq!(reason_of(raw), reason, "{raw}");
    }

    fn reason_of(raw: &str) -> IncompleteReason {
        match parse_review(raw) {
            ReviewOutcome::Incomplete(reason) => reason,
            other => panic!("expected incomplete for {raw:?}, got {other:?}"),
        }
    }

    #[test]
    fn strict_pass_and_fail_json() {
        assert_eq!(parse_review(r#"{"pass":true}"#), ReviewOutcome::Pass);
        let pass = parse_review(r#"{"pass":true,"issues":[]}"#);
        assert!(pass.is_pass());
        let raw = r#"{"pass":false,"issues":[{"file":"src/lib.rs","line":12,"detail":"off"}]}"#;
        let issues = parse_review(raw).issues().to_vec();
        assert_eq!(issues.len(), 1);
        assert_eq!(issues[0].file, "src/lib.rs");
        assert_eq!(issues[0].line, Some(12));
        assert_eq!(issues[0].detail, "off");
    }

    #[test]
    fn fenced_wrapped_and_alias_verdicts() {
        let fenced = "Verdict:\n```json\n{\"verdict\":\"fail\",\"issues\":[\"broken\"]}\n```";
        assert_eq!(parse_review(fenced).issues()[0].detail, "broken");
        let wrapped = r#"prefix {"verdict":"PASS"} suffix"#;
        assert!(parse_review(wrapped).is_pass());
        assert!(parse_review(r#"{"verdict":"Approved"}"#).is_pass());
        let raw = r#"noise {"pass" : false, "issues":[{"path":"a.rs","message":"bad"}]}"#;
        let spaced = parse_review(raw);
        assert_eq!(spaced.issues()[0].file, "a.rs");
        assert_eq!(spaced.issues()[0].detail, "bad");
    }

    #[test]
    fn empty_whitespace_and_tools_only_are_incomplete() {
        assert_eq!(reason_of(""), IncompleteReason::Empty);
        assert_eq!(reason_of("  \n\t "), IncompleteReason::Empty);
        let tools = review_outcome("", 5);
        let expected = ReviewOutcome::Incomplete(IncompleteReason::ToolsOnly);
        assert_eq!(tools, expected);
        let none = review_outcome(" ", 0);
        assert_eq!(none, ReviewOutcome::Incomplete(IncompleteReason::Empty));
        // The legacy display placeholder is never a finding.
        let placeholder = "_No final summary was written. Tools used: read_file ×4._";
        assert_eq!(reason_of(placeholder), IncompleteReason::ToolsOnly);
    }

    #[test]
    fn broken_missing_and_contradictory_verdicts_are_incomplete() {
        use IncompleteReason as R;
        assert_reason(r#"{"pass": true, "issues": ["#, R::MalformedJson);
        assert_reason(r#"{"pass": tru}"#, R::MalformedJson);
        assert_reason(r#"{"summary":"fine"}"#, R::MissingVerdict);
        assert_reason(r#"{"pass":true,"verdict":"fail"}"#, R::Contradictory);
        assert_reason(r#"{"pass":true} {"pass":false}"#, R::Contradictory);
        assert_reason(r#"{"pass":"yes"}"#, R::InvalidFields);
        assert_reason(r#"{"verdict":"maybe"}"#, R::InvalidFields);
    }

    #[test]
    fn fail_without_details_is_incomplete() {
        for raw in [
            r#"{"pass":false,"issues":[]}"#,
            r#"{"pass":false}"#,
            r#"{"verdict":"fail"}"#,
            "Verdict: FAIL",
        ] {
            assert_eq!(reason_of(raw), IncompleteReason::NoDetails, "{raw}");
        }
    }

    #[test]
    fn real_issue_overrides_a_pass_flag() {
        let raw = r#"{"pass":true,"issues":[{"file":"a.rs","detail":"still broken"}]}"#;
        let flagged = parse_review(raw);
        assert_eq!(flagged.issues().len(), 1);
        assert!(!flagged.is_pass());
        let mixed = parse_review(r#"{"pass":true,"issues":["real problem", ""]}"#);
        assert_eq!(mixed.issues().len(), 1);
    }

    #[test]
    fn invalid_issue_lists_never_pass() {
        for raw in [
            r#"{"pass":true,"issues":[""]}"#,
            r#"{"pass":true,"issues":[{"file":"a.rs"}]}"#,
            r#"{"pass":true,"issues":[42, null]}"#,
            r#"{"pass":true,"issues":"none"}"#,
            r#"{"pass":false,"issues":[{"file":"a.rs"}]}"#,
        ] {
            assert_eq!(reason_of(raw), IncompleteReason::InvalidIssues, "{raw}");
        }
    }

    #[test]
    fn prose_needs_an_unambiguous_leading_verdict() {
        assert!(parse_review("Verdict: PASS — looks good").is_pass());
        assert!(parse_review("**Review: PASS**").is_pass());
        assert!(parse_review("Approved.").is_pass());
        assert!(parse_review("No blocking issues found.").is_pass());
        let fail = parse_review("Verdict: FAIL — broken auth");
        assert_eq!(fail.issues().len(), 1);
        assert_eq!(fail.issues()[0].detail, "broken auth");
        for vague in [
            "This change is not approved",
            "I do not approve this diff",
            "This fails: the parser drops input",
            "Looks fine to me, I think it was approved by the team",
            "The diff touches three files.",
            "Verdict: pass, but the parser has a bug",
            "approved-ish",
        ] {
            assert!(!parse_review(vague).is_pass(), "{vague}");
            assert!(parse_review(vague).issues().is_empty(), "{vague}");
        }
    }

    #[test]
    fn summaries_and_markdown_stay_distinct() {
        let raw = r#"{"pass":false,"issues":[{"file":"a.rs","line":12,"detail":"bad"}]}"#;
        let fail = parse_review(raw);
        assert_eq!(fail.summary(), "Review: FAIL (1 issue(s))\n- a.rs:12: bad");
        let markdown = "**Review: FAIL (1 issue(s))**\n- `a.rs:12` — bad";
        assert_eq!(fail.markdown(), markdown);
        assert_eq!(ReviewOutcome::Pass.summary(), "Review: PASS");
        assert_eq!(ReviewOutcome::Pass.markdown(), "**Review: PASS**");
        let incomplete = ReviewOutcome::Incomplete(IncompleteReason::ToolsOnly);
        assert!(incomplete.summary().starts_with(REVIEW_INCOMPLETE_LABEL));
        assert!(!incomplete.summary().contains("FAIL"));
        assert!(!incomplete.markdown().contains("PASS"));
    }

    #[test]
    fn truncated_mixed_and_placeholder_verdicts_are_incomplete() {
        use IncompleteReason as R;
        // Truncated second object cannot be dropped in favour of the first.
        assert_reason(
            r#"{"pass":true} {"pass":false,"issues":["#,
            R::MalformedJson,
        );
        assert_reason(r#"{"pass":true} {"pass": tru}"#, R::MalformedJson);
        // Embedded example cannot override an explicit prose rejection.
        assert_reason(
            r#"Verdict: FAIL — data loss. Example: {"pass":true}"#,
            R::Contradictory,
        );
        assert_reason(
            "Verdict: PASS only if the data loss is fixed.\n```json\n{\"pass\":true}\n```",
            R::Contradictory,
        );
        // Conditional prose approvals are never passes.
        assert_reason("PASS only if the data loss is fixed.", R::MissingVerdict);
        assert_reason("Approved unless the migration fails.", R::MissingVerdict);
        assert_reason("PASS if tests are added.", R::MissingVerdict);
        // Placeholders and diagnostic notes are never actionable findings.
        assert_reason(r#"{"pass":false,"issues":["N/A"]}"#, R::InvalidIssues);
        assert_reason(
            r#"{"pass":false,"issues":["No final summary was written."]}"#,
            R::InvalidIssues,
        );
        assert_reason(
            r#"{"pass":false,"issues":[{"file":"a.rs","detail":"N/A"}]}"#,
            R::InvalidIssues,
        );
        let diag_issue = concat!(
            r#"{"pass":false,"issues":[{"file":"a.rs","#,
            r#""detail":"_No final summary was written. Tools used: read_file ×4._"}]}"#,
        );
        assert_reason(diag_issue, R::InvalidIssues);
        assert_reason(
            "Verdict: FAIL — No final summary was written.",
            R::NoDetails,
        );
        // Clean wrapped/fenced verdicts and neutral prose remain accepted.
        assert!(parse_review("PASS — all tests passed and diff is clean.").is_pass());
        assert!(parse_review("Checked error handling.\n{\"pass\":true}").is_pass());
        let valid_fail = "Verdict: FAIL\n```json\n{\"pass\":false,\"issues\":[\"broken\"]}\n```";
        assert_eq!(parse_review(valid_fail).issues().len(), 1);
    }
}

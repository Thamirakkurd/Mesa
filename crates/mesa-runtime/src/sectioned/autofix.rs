//! Auto-fix loop: reviewer verdicts, fix prompts and the one-shot resolver.
//!
//! The reviewer always runs in a fresh context and sees only the diff plus
//! verification output — never the executor's chat history. It answers with
//! a JSON verdict; [`parse_verdict`] tolerates prose around the JSON and
//! common spelling variants. [`next_after_review`] is the pure loop
//! decision: pass or hitting the cycle cap ends the run, otherwise the
//! Fix stage runs with only the issues and their hunks.

use mesa_proto::SectionedSettings;

use super::pipeline::{Role, Stage};

/// Max diff/verification lines handed to the reviewer in one prompt.
const MAX_REVIEW_LINES: usize = 400;
/// Max lines of any single hunk list handed to a fixer or resolver.
const MAX_HUNK_LINES: usize = 256;
/// Prefix marking a one-shot conflict-resolver prompt in a section job.
pub const RESOLVER_PREFIX: &str = "[mesa-resolver]";

/// One blocking finding from a reviewer verdict.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReviewIssue {
    pub file: String,
    pub line: Option<u32>,
    pub detail: String,
}

impl ReviewIssue {
    /// Single-line rendering for prompts and run summaries.
    pub fn render(&self) -> String {
        let location = match (&self.file, self.line) {
            (file, Some(line)) if !file.is_empty() => format!("{file}:{line}"),
            (file, None) if !file.is_empty() => file.clone(),
            _ => "review".to_owned(),
        };
        format!("- {location}: {}", self.detail.trim())
    }
}

/// Structured reviewer outcome: pass, or the issues that block merging.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReviewVerdict {
    pub pass: bool,
    pub issues: Vec<ReviewIssue>,
}

impl ReviewVerdict {
    /// One-line summary persisted into the run's merged output.
    pub fn summary(&self) -> String {
        if self.pass {
            "Review: PASS".to_owned()
        } else if self.issues.is_empty() {
            "Review: FAIL (no issues listed)".to_owned()
        } else {
            let mut text = format!("Review: FAIL ({} issue(s))", self.issues.len());
            for issue in &self.issues {
                text.push('\n');
                text.push_str(&issue.render());
            }
            text
        }
    }
}

/// Parse a reviewer verdict tolerantly.
///
/// Accepts strict JSON, JSON fenced/wrapped in prose, `pass` booleans or
/// `verdict: "pass"|"fail"` spellings, and `issues` items written as
/// objects (`file`/`path`, optional `line`, `detail`/`message`) or plain
/// strings. Without any JSON, an explicit approval phrase passes and
/// anything else fails with the (bounded) reply quoted as the issue, so a
/// silent or confused reviewer can never wave changes through.
pub fn parse_verdict(text: &str) -> ReviewVerdict {
    if let Some(json) = extract_json_object(text) {
        if let Ok(verdict) = serde_json::from_str::<serde_json::Value>(&json) {
            return verdict_from_value(&verdict, text);
        }
    }
    let lower = text.to_ascii_lowercase();
    let rejected = [
        "not approved",
        "not pass",
        "do not approve",
        "don't approve",
        "verdict: fail",
        "verdict:fail",
        "review failed",
        "rejected",
    ]
    .iter()
    .any(|needle| lower.contains(needle));
    let approved = [
        "verdict: pass",
        "verdict:pass",
        "\"pass\": true",
        "\"pass\":true",
        "review passed",
        "approved",
        "no blocking issues",
    ]
    .iter()
    .any(|needle| lower.contains(needle));
    let explicit_clean = lower.contains("no blocking issues") || lower.contains("no issues");
    if approved && !rejected && (explicit_clean || !lower.contains("issue")) {
        return ReviewVerdict {
            pass: true,
            issues: Vec::new(),
        };
    }
    let detail: String = text.trim().chars().take(240).collect();
    ReviewVerdict {
        pass: false,
        issues: vec![ReviewIssue {
            file: String::new(),
            line: None,
            detail: if detail.is_empty() {
                "reviewer returned no verdict".to_owned()
            } else {
                detail
            },
        }],
    }
}

/// First balanced `{...}` span of `text`, honouring nested objects/strings.
fn extract_json_object(text: &str) -> Option<String> {
    let start = text.find('{')?;
    let mut depth = 0i32;
    let mut in_string = false;
    let mut escaped = false;
    for (index, ch) in text[start..].char_indices() {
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
                    return Some(text[start..start + index + ch.len_utf8()].to_owned());
                }
            }
            _ => {}
        }
    }
    None
}

/// Build a verdict from a parsed JSON value, tolerating key variants.
fn verdict_from_value(value: &serde_json::Value, raw: &str) -> ReviewVerdict {
    let object = value.as_object();
    let pass_flag = object
        .and_then(|map| map.get("pass"))
        .and_then(|v| v.as_bool());
    let verdict_word = object
        .and_then(|map| map.get("verdict"))
        .and_then(|v| v.as_str())
        .map(|word| word.trim().eq_ignore_ascii_case("pass"));
    let mut issues: Vec<ReviewIssue> = object
        .and_then(|map| map.get("issues"))
        .and_then(|v| v.as_array())
        .map(|items| items.iter().filter_map(issue_from_value).collect())
        .unwrap_or_default();
    let pass = match (pass_flag, verdict_word) {
        (Some(flag), _) => flag,
        (None, Some(word)) => word,
        _ => {
            raw.to_ascii_lowercase().contains("\"pass\":true")
                || raw.to_ascii_lowercase().contains("\"pass\": true")
        }
    };
    // A pass flag never waves listed issues through: any blocking issue
    // keeps the verdict a fail so Auto-fix can hand them to the Fixer.
    let pass = pass && issues.is_empty();
    if pass {
        issues.clear();
        return ReviewVerdict { pass: true, issues };
    }
    if issues.is_empty() {
        issues.push(ReviewIssue {
            file: String::new(),
            line: None,
            detail: "reviewer failed without listing issues".to_owned(),
        });
    }
    ReviewVerdict {
        pass: false,
        issues,
    }
}

/// One issue object/string from a verdict's `issues` array.
fn issue_from_value(value: &serde_json::Value) -> Option<ReviewIssue> {
    if let Some(text) = value.as_str() {
        let detail = text.trim();
        if detail.is_empty() {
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
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|text| !text.is_empty())
    };
    let detail = text_of(&["detail", "message", "issue", "description"])?;
    Some(ReviewIssue {
        file: text_of(&["file", "path"]).unwrap_or_default().to_owned(),
        line: object
            .get("line")
            .and_then(|v| v.as_u64())
            .and_then(|n| u32::try_from(n).ok()),
        detail: detail.to_owned(),
    })
}

/// Pure loop decision after a review.
///
/// `cycle` is the number of Fix stages already run; `max_cycles` is the
/// configured cap (`0` when Auto-fix is off). Pass, or reaching the cap,
/// ends the run as [`Stage::Done`]; otherwise the loop continues at
/// [`Stage::Fix`].
pub fn next_after_review(verdict: &ReviewVerdict, cycle: u32, max_cycles: u32) -> Stage {
    if verdict.pass || cycle >= max_cycles {
        Stage::Done
    } else {
        Stage::Fix
    }
}

/// Who runs a Fix stage: the Fixer when role routing is on, else Executor.
pub fn fix_role(settings: &SectionedSettings) -> Role {
    if settings.role_routing {
        Role::Fixer
    } else {
        Role::Executor
    }
}

/// Effective fix-cycle cap for a run: the setting, or `0` when Auto-fix off.
pub fn effective_max_cycles(settings: &SectionedSettings) -> u32 {
    if settings.auto_fix {
        settings.max_fix_cycles.clamp(1, 5)
    } else {
        0
    }
}

/// Whether the `Sectioned` pipeline runs its post-merge Reviewer stage.
///
/// There is no dedicated review toggle in [`SectionedSettings`]: the
/// Auto-fix switch enables the whole review/fix loop, and explicitly
/// routing a Reviewer model (role routing on with a canonical reviewer
/// slug) enables a review-only pass with no fixes.
/// Default settings therefore keep the historical no-review behaviour.
pub fn post_merge_review_enabled(settings: &SectionedSettings) -> bool {
    if settings.auto_fix {
        return true;
    }
    let routed = settings
        .reviewer
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty());
    settings.role_routing && routed.is_some()
}

/// Fresh-context reviewer prompt: diff + verification output only.
pub fn review_prompt(diff: &str, verification: &str) -> String {
    let diff = bounded_lines(diff, MAX_REVIEW_LINES);
    let verification = bounded_lines(verification, MAX_REVIEW_LINES);
    format!(
        "You are an independent Reviewer. You did not write this change and \
         have no other context. Audit the diff and verification output \
         below; reply with ONLY a JSON verdict:\n\
         {{\"pass\": true, \"issues\": []}} or \
         {{\"pass\": false, \"issues\": [{{\"file\": \"path\", \"line\": 12, \
         \"detail\": \"blocking problem\"}}]}}\n\
         Flag only blocking correctness, safety or test issues.\n\n\
         Diff:\n{diff}\n\nVerification output:\n{verification}"
    )
}

/// Fixer prompt carrying ONLY the review issues and their relevant hunks.
pub fn fix_prompt(issues: &[ReviewIssue], hunks: &[String]) -> String {
    let relevant = relevant_hunks(issues, hunks);
    let mut prompt = String::from(
        "Fix exactly the blocking review issues below. Touch nothing else, \
         then re-run verification and summarise the fix.\n\nIssues:\n",
    );
    if issues.is_empty() {
        prompt.push_str("- (none listed)\n");
    }
    for issue in issues {
        prompt.push_str(&issue.render());
        prompt.push('\n');
    }
    prompt.push_str("\nRelevant hunks:\n");
    prompt.push_str(&relevant);
    prompt
}

/// One-shot merge-conflict resolver prompt: hunks only, no chat history.
///
/// The [`RESOLVER_PREFIX`] lets the actor recognise (and consume) this job.
pub fn resolver_prompt(branch: &str, files: &[String], hunks: &[String]) -> String {
    let mut prompt = format!(
        "{RESOLVER_PREFIX} Resolve the merge conflict between HEAD and \
         branch `{branch}`. The merge was aborted, so edit the conflicted \
         files in this working tree to their resolved content, verify no \
         conflict markers remain, and commit the resolution.\n\n\
         Conflicted files:\n"
    );
    for file in files {
        prompt.push_str(&format!("- {file}\n"));
    }
    prompt.push_str("\nConflict hunks:\n");
    prompt.push_str(&bounded_lines(&hunks.join("\n"), MAX_HUNK_LINES));
    prompt
}

/// Hunks mentioning an issue's file (or all hunks when none match), bounded.
fn relevant_hunks(issues: &[ReviewIssue], hunks: &[String]) -> String {
    let files: Vec<&str> = issues
        .iter()
        .map(|issue| issue.file.as_str())
        .filter(|file| !file.is_empty())
        .collect();
    let picked: Vec<&String> = hunks
        .iter()
        .filter(|hunk| files.is_empty() || files.iter().any(|file| hunk.contains(file)))
        .collect();
    let source: Vec<String> = if picked.is_empty() {
        hunks.to_vec()
    } else {
        picked.into_iter().cloned().collect()
    };
    bounded_lines(&source.join("\n"), MAX_HUNK_LINES)
}

/// Join at most `max` lines of `text`, marking truncation.
fn bounded_lines(text: &str, max: usize) -> String {
    let mut out = String::new();
    for (index, line) in text.lines().enumerate() {
        if index >= max {
            out.push_str("\n... (truncated)");
            break;
        }
        if index > 0 {
            out.push('\n');
        }
        out.push_str(line);
    }
    out
}

#[cfg(test)]
mod tests {
    use mesa_proto::SectionedSettings;

    use super::{
        effective_max_cycles, fix_prompt, fix_role, next_after_review, parse_verdict,
        post_merge_review_enabled, relevant_hunks, resolver_prompt, review_prompt, ReviewIssue,
        ReviewVerdict, RESOLVER_PREFIX,
    };
    use crate::sectioned::pipeline::{Role, Stage};

    fn fail_verdict() -> ReviewVerdict {
        ReviewVerdict {
            pass: false,
            issues: vec![ReviewIssue {
                file: "src/lib.rs".to_owned(),
                line: Some(12),
                detail: "off-by-one".to_owned(),
            }],
        }
    }

    #[test]
    fn parses_strict_pass_and_fail_verdicts() {
        let pass = parse_verdict(r#"{"pass":true,"issues":[]}"#);
        assert!(pass.pass);
        assert!(pass.issues.is_empty());
        let fail = parse_verdict(
            r#"{"pass":false,"issues":[{"file":"src/lib.rs","line":12,"detail":"off-by-one"}]}"#,
        );
        assert!(!fail.pass);
        assert_eq!(fail.issues.len(), 1);
        assert_eq!(fail.issues[0].file, "src/lib.rs");
        assert_eq!(fail.issues[0].line, Some(12));
        assert_eq!(fail.issues[0].detail, "off-by-one");
    }

    #[test]
    fn parses_prose_wrapped_and_variant_verdicts() {
        let fenced = "Here is my verdict:\n```json\n\
            {\"verdict\":\"fail\",\"issues\":[\"broken\"]}\n```";
        let verdict = parse_verdict(fenced);
        assert!(!verdict.pass);
        assert_eq!(verdict.issues[0].detail, "broken");
        let passed = parse_verdict(r#"prefix {"verdict":"PASS"} suffix"#);
        assert!(passed.pass);
        let spaced =
            parse_verdict(r#"noise {"pass" : false, "issues":[{"path":"a.rs","message":"bad"}]}"#);
        assert!(!spaced.pass);
        assert_eq!(spaced.issues[0].file, "a.rs");
    }

    #[test]
    fn prose_only_verdicts_are_conservative() {
        assert!(parse_verdict("Verdict: PASS — looks good").pass);
        // Negated approvals must never read as a pass.
        assert!(!parse_verdict("This change is not approved").pass);
        assert!(!parse_verdict("I do not approve this diff").pass);
        assert!(!parse_verdict("Verdict: FAIL — broken auth").pass);
        // A pass flag carrying listed issues is still a fail.
        let flagged =
            parse_verdict(r#"{"pass":true,"issues":[{"file":"a.rs","detail":"still broken"}]}"#);
        assert!(!flagged.pass);
        assert_eq!(flagged.issues.len(), 1);
        let rejected = parse_verdict("This fails: the parser drops input");
        assert!(!rejected.pass);
        assert_eq!(rejected.issues.len(), 1);
        let empty = parse_verdict("   ");
        assert!(!empty.pass);
        assert!(empty.issues[0].detail.contains("no verdict"));
    }

    #[test]
    fn loop_passes_on_retry_and_stops_at_max_cycles() {
        let fail = fail_verdict();
        assert_eq!(next_after_review(&fail, 0, 2), Stage::Fix);
        let pass = ReviewVerdict {
            pass: true,
            issues: Vec::new(),
        };
        assert_eq!(next_after_review(&pass, 1, 2), Stage::Done);
        assert_eq!(next_after_review(&fail, 2, 2), Stage::Done);
        assert_eq!(next_after_review(&fail, 5, 2), Stage::Done);
        assert_eq!(next_after_review(&fail, 0, 0), Stage::Done);
    }

    #[test]
    fn fix_role_follows_role_routing() {
        let settings = SectionedSettings::default();
        assert_eq!(fix_role(&settings), Role::Executor);
        let settings = SectionedSettings {
            role_routing: true,
            ..settings
        };
        assert_eq!(fix_role(&settings), Role::Fixer);
        let settings = SectionedSettings {
            auto_fix: true,
            max_fix_cycles: 99,
            ..settings
        };
        assert_eq!(effective_max_cycles(&settings), 5);
        let settings = SectionedSettings {
            auto_fix: false,
            ..settings
        };
        assert_eq!(effective_max_cycles(&settings), 0);
    }

    #[test]
    fn post_merge_review_gate_follows_auto_fix_or_routed_reviewer() {
        let plain = SectionedSettings::default();
        assert!(!post_merge_review_enabled(&plain));
        let auto_fix = SectionedSettings {
            auto_fix: true,
            ..plain.clone()
        };
        assert!(post_merge_review_enabled(&auto_fix));
        // A routed reviewer alone enables a review-only pass.
        let routed = SectionedSettings {
            role_routing: true,
            reviewer: Some("anthropic::claude".to_owned()),
            ..plain.clone()
        };
        assert!(post_merge_review_enabled(&routed));
        // A legacy-only reviewer slug enables review after `normalized`
        // migrates it into the canonical `reviewer` field (the only field
        // this gate — and the wire — still reads).
        let legacy = SectionedSettings {
            role_routing: true,
            reviewer_model: "claude".to_owned(),
            ..plain.clone()
        }
        .normalized();
        assert!(post_merge_review_enabled(&legacy));
        // Without role routing a stray slug enables nothing.
        let unrouted = SectionedSettings {
            reviewer: Some("anthropic::claude".to_owned()),
            ..plain
        };
        assert!(!post_merge_review_enabled(&unrouted));
    }

    #[test]
    fn review_prompt_carries_only_diff_and_verification() {
        let prompt = review_prompt("+bad line", "cargo test: 1 failed");
        assert!(prompt.contains("+bad line"));
        assert!(prompt.contains("cargo test: 1 failed"));
        assert!(prompt.contains("ONLY a JSON verdict"));
    }

    #[test]
    fn fix_prompt_contains_only_issues_and_relevant_hunks() {
        let issues = vec![ReviewIssue {
            file: "src/lib.rs".to_owned(),
            line: Some(3),
            detail: "panic on empty input".to_owned(),
        }];
        let hunks = vec![
            "diff --git a/src/lib.rs\n@@ src/lib.rs\n-let x = 1;\n+let x = xs[0];".to_owned(),
            "unrelated-do-not-include".to_owned(),
        ];
        let prompt = fix_prompt(&issues, &hunks);
        assert!(prompt.contains("panic on empty input"));
        assert!(prompt.contains("src/lib.rs:3"));
        assert!(prompt.contains("let x = xs[0];"));
        assert!(!prompt.contains("unrelated-do-not-include"));
        let picked = relevant_hunks(&issues, &hunks);
        assert!(picked.contains("src/lib.rs"));
    }

    #[test]
    fn resolver_prompt_is_marked_one_shot() {
        let prompt = resolver_prompt(
            "mesa/run-1/sec-1",
            &["src/lib.rs".to_owned()],
            &["<<<<<<< HEAD\nours\n=======\ntheirs".to_owned()],
        );
        assert!(prompt.starts_with(RESOLVER_PREFIX));
        assert!(prompt.contains("mesa/run-1/sec-1"));
        assert!(prompt.contains("src/lib.rs"));
        assert!(prompt.contains("<<<<<<< HEAD"));
    }
}

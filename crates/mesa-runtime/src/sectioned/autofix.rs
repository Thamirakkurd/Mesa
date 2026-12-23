//! Auto-fix loop: reviewer verdicts, fix prompts and the one-shot resolver.
//!
//! The reviewer always runs in a fresh context and sees only the task, the diff
//! and the verification output — never the executor's chat history. It answers with
//! a JSON verdict; [`parse_verdict`] tolerates prose around the JSON and
//! common spelling variants. [`next_after_review`] is the pure loop
//! decision: only concrete blocking issues can start the Fix stage, and
//! only below the cycle cap; a pass, an incomplete review or the cap ends
//! the run.

use mesa_proto::SectionedSettings;
pub use mesa_proto::{IncompleteReason, ReviewIssue, ReviewOutcome};

use super::pipeline::{Role, Stage};

/// Max diff/verification lines handed to the reviewer in one prompt.
const MAX_REVIEW_LINES: usize = 400;
/// Max lines of the task that the reviewer checks the change against.
const MAX_TASK_LINES: usize = 80;
/// Max lines of any single hunk list handed to a fixer or resolver.
const MAX_HUNK_LINES: usize = 256;
/// Prefix marking a one-shot conflict-resolver prompt in a section job.
pub const RESOLVER_PREFIX: &str = "[mesa-resolver]";

/// Structured reviewer outcome, kept under its historical name.
///
/// The decision itself lives in `mesa-proto` so the UI renders exactly the
/// value the runtime routes on: pass, concrete blocking issues, or an
/// incomplete review that never starts a Fixer.
pub type ReviewVerdict = ReviewOutcome;

/// Parse a reviewer answer into the one normalised decision.
///
/// Delegates to [`mesa_proto::parse_review`]: JSON (bare, fenced or wrapped
/// in prose, with the `pass` / `verdict` aliases) or an unambiguous leading
/// verdict. Empty, tools-only, malformed or contradictory answers are
/// [`ReviewOutcome::Incomplete`], never a pass and never a fix request.
pub fn parse_verdict(text: &str) -> ReviewVerdict {
    mesa_proto::parse_review(text)
}

/// Pure loop decision after a review.
///
/// `cycle` is the number of Fix stages already run; `max_cycles` is the
/// configured cap (`0` when Auto-fix is off or the run is read-only). Only
/// [`ReviewOutcome::NeedsChanges`] below the cap continues at
/// [`Stage::Fix`]; a pass, an incomplete review or the cap ends the run as
/// [`Stage::Done`].
pub fn next_after_review(verdict: &ReviewVerdict, cycle: u32, max_cycles: u32) -> Stage {
    if matches!(verdict, ReviewOutcome::NeedsChanges(_)) && cycle < max_cycles {
        Stage::Fix
    } else {
        Stage::Done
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
pub fn review_prompt(task: &str, diff: &str, verification: &str) -> String {
    let task = bounded_lines(task, MAX_TASK_LINES);
    let diff = bounded_lines(diff, MAX_REVIEW_LINES);
    let verification = bounded_lines(verification, MAX_REVIEW_LINES);
    format!(
        "You are an independent Reviewer. You did not write this change and \
         have no other context. Audit the task, the diff and the verification \
         output below. Read the files yourself where the diff is truncated or \
         too short to judge. Reply with ONLY a JSON verdict:\n\
         {{\"pass\": true, \"issues\": []}} or \
         {{\"pass\": false, \"issues\": [{{\"file\": \"path\", \"line\": 12, \
         \"detail\": \"blocking problem\"}}]}}\n\
         Flag only blocking issues: something is wrong or unsafe, a test \
         fails, or a part of the task is missing.\n\n\
         Task:\n{task}\n\n\
         Diff:\n{diff}\n\nVerification output:\n{verification}"
    )
}

/// Prompt for the single fresh Reviewer retry of one logical review.
///
/// Reuses the original bounded diff and verification context and asks for
/// the JSON verdict again, explicitly.
pub fn review_retry_prompt(original: &str) -> String {
    format!(
        "{original}\n\nYour previous reply for this review contained no usable \
         verdict. Answer again now. Reply with ONLY the JSON verdict \
         {{\"pass\": true, \"issues\": []}} or \
         {{\"pass\": false, \"issues\": [{{\"file\": \"path\", \"line\": 12, \
         \"detail\": \"blocking problem\"}}]}}. Do not answer with prose or tool \
         calls alone."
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
         branch `{branch}`. The merge is in progress in this working tree. \
         Edit the conflicted files to their resolved content and verify that \
         no conflict markers remain. Do not commit and do not abort the \
         merge: that is done for you afterwards.\n\n\
         Conflicted files:\n"
    );
    for file in files {
        prompt.push_str(&format!("- {file}\n"));
    }
    prompt.push_str("\nConflict hunks:\n");
    prompt.push_str(&bounded_lines(&hunks.join("\n"), MAX_HUNK_LINES));
    prompt
}

/// The diff cut into one piece for each file, as [`fix_prompt`] takes them.
pub fn file_hunks(diff: &str) -> Vec<String> {
    let mut files: Vec<String> = Vec::new();
    for line in diff.lines() {
        match files.last_mut() {
            Some(file) if !line.starts_with("diff --git ") => {
                file.push('\n');
                file.push_str(line);
            }
            _ => files.push(line.to_owned()),
        }
    }
    files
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
        effective_max_cycles, file_hunks, fix_prompt, fix_role, next_after_review, parse_verdict,
        post_merge_review_enabled, relevant_hunks, resolver_prompt, review_prompt,
        review_retry_prompt, IncompleteReason, ReviewIssue, ReviewOutcome, ReviewVerdict,
        RESOLVER_PREFIX,
    };
    use crate::sectioned::pipeline::{Role, Stage};

    fn fail_verdict() -> ReviewVerdict {
        ReviewOutcome::NeedsChanges(vec![ReviewIssue {
            file: "src/lib.rs".to_owned(),
            line: Some(12),
            detail: "off-by-one".to_owned(),
        }])
    }

    #[test]
    fn parse_verdict_delegates_to_the_shared_decision() {
        let pass = parse_verdict(r#"{"pass":true,"issues":[]}"#);
        assert!(pass.is_pass());
        let raw = r#"{"pass":false,"issues":[{"file":"src/lib.rs","line":12,"detail":"bad"}]}"#;
        let fail = parse_verdict(raw);
        assert_eq!(fail.issues().len(), 1);
        assert_eq!(fail.issues()[0].file, "src/lib.rs");
        let empty = parse_verdict("   ");
        assert_eq!(empty, ReviewOutcome::Incomplete(IncompleteReason::Empty));
    }

    #[test]
    fn loop_continues_only_for_blocking_issues_below_the_cap() {
        let fail = fail_verdict();
        assert_eq!(next_after_review(&fail, 0, 2), Stage::Fix);
        assert_eq!(next_after_review(&fail, 1, 2), Stage::Fix);
        assert_eq!(next_after_review(&ReviewOutcome::Pass, 1, 2), Stage::Done);
        assert_eq!(next_after_review(&fail, 2, 2), Stage::Done);
        assert_eq!(next_after_review(&fail, 5, 2), Stage::Done);
        assert_eq!(next_after_review(&fail, 0, 0), Stage::Done);
    }

    #[test]
    fn incomplete_reviews_never_reach_the_fixer() {
        for reason in [
            IncompleteReason::Empty,
            IncompleteReason::ToolsOnly,
            IncompleteReason::MissingVerdict,
            IncompleteReason::MalformedJson,
            IncompleteReason::Contradictory,
            IncompleteReason::InvalidFields,
            IncompleteReason::InvalidIssues,
            IncompleteReason::NoDetails,
        ] {
            let outcome = ReviewOutcome::Incomplete(reason);
            assert_eq!(next_after_review(&outcome, 0, 5), Stage::Done);
        }
    }

    #[test]
    fn retry_prompt_keeps_the_original_context_and_asks_for_json() {
        let original = review_prompt("the task", "+bad line", "cargo test: 1 failed");
        let retry = review_retry_prompt(&original);
        assert!(retry.starts_with(&original));
        assert!(retry.contains("+bad line"));
        assert!(retry.contains("ONLY the JSON verdict"));
        assert!(retry.contains("\"pass\": false"));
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
    fn review_prompt_carries_only_task_diff_and_verification() {
        let prompt = review_prompt("Fix the parser", "+bad line", "cargo test: 1 failed");
        assert!(prompt.contains("Task:\nFix the parser\n"));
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
    fn the_fixer_gets_the_code_of_the_file_and_not_of_others() {
        let diff = "diff --git a/src/a.rs b/src/a.rs\n--- a/src/a.rs\n+++ b/src/a.rs\n\
                    @@ -1 +1 @@\n-old a\n+new a\n\
                    diff --git a/src/b.rs b/src/b.rs\n@@ -1 +1 @@\n+new b";
        let files = file_hunks(diff);
        assert_eq!(files.len(), 2);
        assert_eq!(files.join("\n"), diff);
        let issues = vec![ReviewIssue {
            file: "src/a.rs".to_owned(),
            line: Some(1),
            detail: "wrong".to_owned(),
        }];
        let prompt = fix_prompt(&issues, &files);
        assert!(prompt.contains("+new a"));
        assert!(!prompt.contains("+new b"));
        assert!(file_hunks("").is_empty());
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
        assert!(prompt.contains("Do not commit"));
    }
}

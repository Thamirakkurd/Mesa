//! Pure planning and merging helpers for parallel sectioned turns.
//!
//! Planning and merging stay deterministic and LLM-free; the actor owns
//! execution, while [`worktree`] performs git-only section integration.

pub mod autofix;
pub mod pipeline;
pub mod worktree;

use mesa_proto::{SectionStatus, SectionSummary};

pub use autofix::{
    effective_max_cycles, fix_prompt, fix_role, next_after_review, parse_verdict, resolver_prompt,
    review_prompt, ReviewIssue, ReviewVerdict, RESOLVER_PREFIX,
};
pub use pipeline::{
    executor_prompt, is_quota_error, parallel_limit, pauses_for_approval, planner_prompt,
    resolve_quota_fallback, resolve_role, steps, steps_for, Dispatch, ModelRef, Role, Stage,
};
pub use worktree::{
    bounded_diff_text, commit_section_changes, create_worktree, merge_section_branch,
    remove_worktree, save_pre_merge_checkpoint, section_branch, worktree_dir, MergeOutcome,
};

/// Hard cap on concurrently spawned sections in one turn.
pub const MAX_SECTIONS: u32 = 6;

/// One planned section before any execution begins.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SectionSpec {
    pub title: String,
    pub prompt: String,
}

/// Split one user prompt into bounded, independent section prompts.
///
/// Bullet headings win when present; otherwise the prompt is split into
/// sentence-sized chunks. A single section is still a valid sectioned turn.
pub fn split_sections(prompt: &str, max: u32) -> Vec<SectionSpec> {
    let cap = max.clamp(1, MAX_SECTIONS) as usize;
    let from_bullets = bullet_sections(prompt);
    let specs = if from_bullets.len() >= 2 {
        from_bullets
    } else {
        sentence_sections(prompt)
    };
    specs.into_iter().take(cap).collect()
}

/// Named entry point used by session ops when splitting a plan prompt.
pub fn split_plan_prompt(prompt: &str, max_sections: u32) -> Vec<SectionSpec> {
    split_sections(prompt, max_sections)
}

/// Parse `- item`, `* item`, `1. item` and `## Heading` lines.
fn bullet_sections(prompt: &str) -> Vec<SectionSpec> {
    let mut specs = Vec::new();
    for line in prompt.lines() {
        let trimmed = line.trim();
        let content = if let Some(value) = trimmed.strip_prefix("## ") {
            Some(value)
        } else if let Some(value) = trimmed.strip_prefix("- ") {
            Some(value)
        } else if let Some(value) = trimmed.strip_prefix("* ") {
            Some(value)
        } else {
            numbered_item(trimmed)
        };
        if let Some(content) = content.filter(|value| !value.is_empty()) {
            specs.push(SectionSpec {
                title: title_from(content),
                prompt: format!("{prompt}\n\nSection: {content}"),
            });
        }
    }
    specs
}

/// Recognise a leading `1. ` / `1) ` list marker, or `None` for plain text.
fn numbered_item(line: &str) -> Option<&str> {
    let bytes = line.as_bytes();
    let mut index = 0;
    while index < bytes.len() && bytes[index].is_ascii_digit() {
        index += 1;
    }
    if index > 0
        && index + 1 < bytes.len()
        && (bytes[index] == b'.' || bytes[index] == b')')
        && matches!(bytes[index + 1], b' ' | b'\t')
    {
        let rest = line[index + 1..].trim_start();
        if !rest.is_empty() {
            return Some(rest);
        }
    }
    None
}

/// Short human-readable section title.
fn title_from(content: &str) -> String {
    let first = content.lines().next().unwrap_or(content).trim();
    let words: Vec<&str> = first.split_whitespace().take(6).collect();
    words.join(" ")
}

/// Split free-form prose into sentence-sized chunks.
fn sentence_sections(prompt: &str) -> Vec<SectionSpec> {
    let sentences: Vec<&str> = prompt
        .split(['.', '!', '?'])
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .collect();
    if sentences.len() < 2 {
        return vec![SectionSpec {
            title: "Turn".to_owned(),
            prompt: prompt.to_owned(),
        }];
    }
    sentences
        .into_iter()
        .enumerate()
        .map(|(index, value)| SectionSpec {
            title: format!("Part {}", index + 1),
            prompt: value.to_owned(),
        })
        .collect()
}

/// True when every section reached a terminal state.
pub fn all_terminal(sections: &[SectionSummary]) -> bool {
    !sections.is_empty()
        && sections.iter().all(|section| {
            matches!(
                section.status,
                SectionStatus::Completed | SectionStatus::Failed | SectionStatus::Cancelled
            )
        })
}

/// Deterministic merged output; section order is the persisted creation order.
pub fn merge_sections(sections: &[SectionSummary]) -> String {
    let mut merged = String::new();
    for section in sections {
        if !merged.is_empty() {
            merged.push_str("\n\n");
        }
        merged.push_str(&format!("## {}\n\n", section.title));
        if section.status == SectionStatus::Completed {
            merged.push_str(&section.output);
        } else if section.error.is_empty() {
            merged.push_str(&format!("_{}_", section.status.as_str()));
        } else {
            merged.push_str(&format!("Failed: {}", section.error));
        }
    }
    merged
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bullet_prompts_are_split_into_sections() {
        let specs = split_sections("Investigate:\n- Review logs\n- Fix parser\n- Add test", 6);
        assert_eq!(specs.len(), 3);
        assert_eq!(specs[0].title, "Review logs");
        assert!(specs[1].prompt.contains("Section: Fix parser"));
    }

    #[test]
    fn free_form_prompt_is_split_into_parts() {
        let specs = split_sections("First task. Second task. Third task.", 2);
        assert_eq!(specs.len(), 2);
        assert_eq!(specs[0].title, "Part 1");
    }

    #[test]
    fn section_cap_and_single_section_are_bounded() {
        assert_eq!(split_sections("Only one thought", 6).len(), 1);
        let prompt = "- A\n- B\n- C\n- D\n- E\n- F\n- G";
        assert_eq!(split_sections(prompt, 99).len(), MAX_SECTIONS as usize);
    }

    #[test]
    fn merge_and_terminal_state_are_deterministic() {
        let section = SectionSummary {
            title: "Review".to_owned(),
            status: SectionStatus::Running,
            output: "ok".to_owned(),
            ..SectionSummary::default()
        };
        assert!(!all_terminal(std::slice::from_ref(&section)));
        let done = SectionSummary {
            status: SectionStatus::Completed,
            ..section
        };
        assert!(all_terminal(std::slice::from_ref(&done)));
        assert_eq!(merge_sections(&[done]), "## Review\n\nok");
    }
}

//! Pure planning and merging helpers for parallel sectioned turns.
//!
//! Planning and merging stay deterministic and LLM-free; the actor owns
//! execution, while [`worktree`] performs git-only section integration.
//! The Planner stage of the `Sectioned` pipeline is the one exception to
//! LLM-free planning: it asks the configured Planner role for a structured
//! JSON section plan ([`planner_prompt`] / [`parse_planner_sections`]),
//! falling back to the deterministic [`split_sections`] bullets when the
//! reply cannot be used.

pub mod autofix;
pub mod pipeline;
pub mod worktree;

use std::collections::HashSet;

use mesa_proto::{SectionStatus, SectionSummary};

pub use autofix::{
    effective_max_cycles, fix_prompt, fix_role, next_after_review, parse_verdict,
    post_merge_review_enabled, resolver_prompt, review_prompt, review_retry_prompt,
    IncompleteReason, ReviewIssue, ReviewOutcome, ReviewVerdict, RESOLVER_PREFIX,
};
pub use pipeline::{
    executor_prompt, is_quota_error, parallel_limit, pauses_for_approval, resolve_quota_fallback,
    resolve_role, stage_harness_permission_mode, steps, steps_for, Dispatch, ModelRef, Role, Stage,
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

/// One section of a Planner-produced plan, before any execution begins.
///
/// `id` is the planner-local handle other sections reference from
/// `depends_on`; the actor maps it to a persisted section row id when the
/// plan is installed. Dependency and verification data stay in the
/// daemon's in-memory job state (an interrupted run is failed on restart,
/// so they never need to survive one).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PlannedSection {
    pub id: String,
    pub title: String,
    pub scope_files: Vec<String>,
    pub depends_on: Vec<String>,
    pub standalone_prompt: String,
    pub verify_cmd: Option<String>,
}

/// Prompt for the Planner stage of the `Sectioned` pipeline: split the
/// task into at most `max_sections` independent, self-contained sections
/// and answer with exactly the JSON schema [`parse_planner_sections`]
/// reads. `workspace_summary` is the bounded project snapshot (branch,
/// status, top-level listing) the sections should be scoped against.
pub fn planner_prompt(user_prompt: &str, max_sections: u32, workspace_summary: &str) -> String {
    let cap = max_sections.clamp(1, MAX_SECTIONS);
    let summary = workspace_summary.trim();
    let summary_block = if summary.is_empty() {
        String::new()
    } else {
        format!("\n\nWorkspace summary:\n{summary}")
    };
    format!(
        "You are the Planner in Mesa's Sectioned Orchestrator pipeline. \
         Split the task below into at most {cap} independent sections that \
         different agents can implement in parallel in isolated git \
         worktrees, then merge. Reply with ONLY a JSON object in exactly \
         this shape (no prose, no markdown fences):\n\
         {{\"sections\":[{{\"id\":\"s1\",\"title\":\"Short title\",\
         \"scope_files\":[\"src/lib.rs\"],\"depends_on\":[],\
         \"standalone_prompt\":\"A self-contained prompt for this section \
         including all context its agent needs\",\"verify_cmd\":\"cargo test\"}}]}}\n\
         Rules: every `standalone_prompt` must be non-empty and fully \
         self-contained; `id` values must be unique; list a section id in \
         `depends_on` only when that section must finish first, using \
         only ids you defined, with no cycles; `scope_files` names the \
         files the section may touch; `verify_cmd` is the exact command \
         that verifies the section, or null. Sections that touch disjoint \
         files should have no dependencies.{summary_block}\n\nTask:\n{user_prompt}"
    )
}

/// Field of a planner JSON object: the first key holding a string value,
/// trimmed. Non-string values are skipped so a stray typed field cannot
/// poison the whole parse.
fn planner_text_field(
    map: &serde_json::Map<String, serde_json::Value>,
    keys: &[&str],
) -> Option<String> {
    keys.iter()
        .find_map(|key| map.get(*key))
        .and_then(|value| value.as_str())
        .map(|text| text.trim().to_owned())
}

/// String list field of a planner JSON object (a lone string counts as a
/// one-item list), trimmed, de-blanked and de-duplicated in order.
fn planner_string_list(
    map: &serde_json::Map<String, serde_json::Value>,
    keys: &[&str],
) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let push = |out: &mut Vec<String>, raw: &str| {
        let value = raw.trim();
        if !value.is_empty() && !out.iter().any(|item| item == value) {
            out.push(value.to_owned());
        }
    };
    for key in keys {
        match map.get(*key) {
            Some(serde_json::Value::Array(items)) => {
                for item in items {
                    if let Some(text) = item.as_str() {
                        push(&mut out, text);
                    }
                }
                return out;
            }
            Some(serde_json::Value::String(text)) => {
                push(&mut out, text);
                return out;
            }
            _ => {}
        }
    }
    out
}

/// One planner JSON item -> [`PlannedSection`]; `None` when it is not an
/// object or carries no usable prompt. Key aliases (`prompt` for
/// `standalone_prompt`, `files` for `scope_files`, ...) keep a planner
/// that paraphrases the schema from wasting the whole plan.
fn planned_from_value(value: &serde_json::Value, index: usize) -> Option<PlannedSection> {
    let map = value.as_object()?;
    let prompt = planner_text_field(map, &["standalone_prompt", "prompt", "description"])?;
    if prompt.is_empty() {
        return None;
    }
    let id = planner_text_field(map, &["id"])
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| format!("section-{}", index + 1));
    let title = planner_text_field(map, &["title"])
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| title_from(&prompt));
    let title = if title.is_empty() { id.clone() } else { title };
    let verify_cmd = planner_text_field(map, &["verify_cmd", "verify", "verification"])
        .filter(|value| !value.is_empty());
    Some(PlannedSection {
        id,
        title,
        scope_files: planner_string_list(map, &["scope_files", "files", "scope"]),
        depends_on: planner_string_list(map, &["depends_on", "dependsOn", "dependencies"]),
        standalone_prompt: prompt,
        verify_cmd,
    })
}

/// Validate a parsed plan: non-empty prompts, unique ids, every
/// `depends_on` naming a known, different section, and no cycles.
fn validate_planned(sections: &[PlannedSection]) -> bool {
    let mut ids: HashSet<&str> = HashSet::new();
    for section in sections {
        if section.id.is_empty()
            || section.standalone_prompt.trim().is_empty()
            || !ids.insert(section.id.as_str())
        {
            return false;
        }
    }
    for section in sections {
        if section
            .depends_on
            .iter()
            .any(|dep| dep == &section.id || !ids.contains(dep.as_str()))
        {
            return false;
        }
    }
    dependency_waves(sections)
        .iter()
        .map(Vec::len)
        .sum::<usize>()
        == sections.len()
}

/// Parse the Planner stage reply into planned sections.
///
/// Accepts the first fenced JSON block when present, otherwise the first
/// bare balanced JSON span: either an array of section objects or an
/// object wrapping them as `{"sections": [...]}`. The plan is validated
/// (see [`validate_planned`]) and capped at `max` (clamped to
/// `1..=MAX_SECTIONS`); dependencies on capped-out sections are dropped.
/// Any failure yields `None` so the caller can fall back to
/// [`split_sections`].
pub fn parse_planner_sections(text: &str, max: u32) -> Option<Vec<PlannedSection>> {
    let cap = max.clamp(1, MAX_SECTIONS) as usize;
    let candidate = planner_json_candidate(text)?;
    let value: serde_json::Value = serde_json::from_str(&candidate).ok()?;
    let items = match &value {
        serde_json::Value::Array(items) => items,
        serde_json::Value::Object(map) => map.get("sections")?.as_array()?,
        _ => return None,
    };
    if items.is_empty() {
        return None;
    }
    let mut sections = Vec::with_capacity(items.len());
    for (index, item) in items.iter().enumerate() {
        sections.push(planned_from_value(item, index)?);
    }
    if !validate_planned(&sections) {
        return None;
    }
    sections.truncate(cap);
    let retained: HashSet<String> = sections.iter().map(|section| section.id.clone()).collect();
    for section in &mut sections {
        section.depends_on.retain(|dep| retained.contains(dep));
    }
    Some(sections)
}

/// The JSON text to parse: the first fenced block when one exists (its
/// balanced span when it does not start with a bracket), otherwise the
/// first balanced `{...}` / `[...]` span of the reply.
fn planner_json_candidate(text: &str) -> Option<String> {
    if let Some(fenced) = first_fenced_block(text) {
        let trimmed = fenced.trim();
        if trimmed.starts_with(['{', '[']) {
            return Some(trimmed.to_owned());
        }
        let span = trimmed
            .find(['{', '['])
            .and_then(|start| balanced_json_span(trimmed, start));
        if let Some(span) = span {
            return Some(span);
        }
        return Some(trimmed.to_owned());
    }
    let start = text.find(['{', '['])?;
    balanced_json_span(text, start)
}

/// Body of the first ``` fenced block, without the fence lines.
fn first_fenced_block(text: &str) -> Option<String> {
    let mut body = String::new();
    let mut inside = false;
    for line in text.lines() {
        if line.trim_start().starts_with("```") {
            if inside {
                return Some(body);
            }
            inside = true;
            continue;
        }
        if inside {
            body.push_str(line);
            body.push('\n');
        }
    }
    if inside && !body.trim().is_empty() {
        Some(body)
    } else {
        None
    }
}

/// Balanced JSON span starting at the bracket at byte `start`, honouring
/// nested brackets and strings. `None` when the span never closes.
fn balanced_json_span(text: &str, start: usize) -> Option<String> {
    let mut stack: Vec<char> = Vec::new();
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
            '{' | '[' => stack.push(ch),
            '}' => {
                if stack.pop() != Some('{') {
                    return None;
                }
                if stack.is_empty() {
                    return Some(text[start..start + index + ch.len_utf8()].to_owned());
                }
            }
            ']' => {
                if stack.pop() != Some('[') {
                    return None;
                }
                if stack.is_empty() {
                    return Some(text[start..start + index + ch.len_utf8()].to_owned());
                }
            }
            _ => {}
        }
    }
    None
}

/// Sections grouped into execution waves: wave 0 has no dependencies,
/// wave `n` depends only on earlier waves. Input order is preserved
/// within a wave. Sections in (or below) a cycle never become ready and
/// are omitted, so callers can detect them by the shortfall.
pub fn dependency_waves(sections: &[PlannedSection]) -> Vec<Vec<String>> {
    let mut done: HashSet<String> = HashSet::new();
    let mut remaining: Vec<&PlannedSection> = sections.iter().collect();
    let mut waves = Vec::new();
    loop {
        let ready: Vec<String> = remaining
            .iter()
            .filter(|section| section.depends_on.iter().all(|dep| done.contains(dep)))
            .map(|section| section.id.clone())
            .collect();
        if ready.is_empty() {
            return waves;
        }
        for id in &ready {
            done.insert(id.clone());
        }
        remaining.retain(|section| !ready.contains(&section.id));
        waves.push(ready);
    }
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

    fn planned(id: &str, depends_on: &[&str]) -> PlannedSection {
        PlannedSection {
            id: id.to_owned(),
            title: id.to_owned(),
            depends_on: depends_on.iter().map(|dep| dep.to_string()).collect(),
            standalone_prompt: format!("Do {id}"),
            ..PlannedSection::default()
        }
    }

    #[test]
    fn planner_prompt_asks_for_the_exact_json_schema() {
        let prompt = planner_prompt("Fix the parser", 4, "Branch: main");
        assert!(prompt.contains("at most 4 independent sections"));
        assert!(prompt.contains("\"sections\""));
        assert!(prompt.contains("\"standalone_prompt\""));
        assert!(prompt.contains("\"depends_on\""));
        assert!(prompt.contains("Workspace summary:\nBranch: main"));
        assert!(prompt.ends_with("Task:\nFix the parser"));
    }

    #[test]
    fn parses_fenced_planner_json_object() {
        let text = "Here is the plan:\n```json\n{\"sections\":[\
            {\"id\":\"s1\",\"title\":\"Parser\",\"scope_files\":[\"src/lib.rs\"],\
            \"depends_on\":[],\"standalone_prompt\":\"Fix the parser\",\
            \"verify_cmd\":\"cargo test\"},\
            {\"id\":\"s2\",\"title\":\"Docs\",\"depends_on\":[\"s1\"],\
            \"standalone_prompt\":\"Document the parser\"}]}\n```\nThanks.";
        let sections = parse_planner_sections(text, 6).expect("fenced plan parses");
        assert_eq!(sections.len(), 2);
        assert_eq!(sections[0].scope_files, ["src/lib.rs"]);
        assert_eq!(sections[0].verify_cmd.as_deref(), Some("cargo test"));
        assert_eq!(sections[1].depends_on, ["s1"]);
        assert_eq!(sections[1].verify_cmd, None);
    }

    #[test]
    fn parses_bare_planner_json_array_in_prose() {
        let text = "Plan: [{\"id\":\"a\",\"standalone_prompt\":\"Do A\"},\
            {\"id\":\"b\",\"standalone_prompt\":\"Do B\",\"depends_on\":[\"a\"]}] done";
        let sections = parse_planner_sections(text, 6).expect("bare plan parses");
        assert_eq!(sections.len(), 2);
        assert_eq!(sections[1].title, "Do B");
    }

    #[test]
    fn bad_planner_json_yields_none() {
        assert_eq!(parse_planner_sections("no json here", 6), None);
        assert_eq!(parse_planner_sections("```json\n{bad json}\n```", 6), None);
        assert_eq!(parse_planner_sections("{\"plan\":[]}", 6), None);
        assert_eq!(parse_planner_sections("{\"sections\":[]}", 6), None);
    }

    #[test]
    fn planner_validation_rejects_bad_plans() {
        // Duplicate ids.
        let dup = "[{\"id\":\"a\",\"standalone_prompt\":\"One\"},\
            {\"id\":\"a\",\"standalone_prompt\":\"Two\"}]";
        assert_eq!(parse_planner_sections(dup, 6), None);
        // Unknown dependency.
        let unknown = "[{\"id\":\"a\",\"standalone_prompt\":\"One\",\
            \"depends_on\":[\"missing\"]}]";
        assert_eq!(parse_planner_sections(unknown, 6), None);
        // Empty prompt.
        let empty = "[{\"id\":\"a\",\"standalone_prompt\":\"  \"}]";
        assert_eq!(parse_planner_sections(empty, 6), None);
    }

    #[test]
    fn planner_dependency_cycle_yields_none() {
        let cyclic = "{\"sections\":[\
            {\"id\":\"s1\",\"standalone_prompt\":\"One\",\"depends_on\":[\"s2\"]},\
            {\"id\":\"s2\",\"standalone_prompt\":\"Two\",\"depends_on\":[\"s1\"]}]}";
        assert_eq!(parse_planner_sections(cyclic, 6), None);
        let self_dep = "[{\"id\":\"s1\",\"standalone_prompt\":\"One\",\
            \"depends_on\":[\"s1\"]}]";
        assert_eq!(parse_planner_sections(self_dep, 6), None);
    }

    #[test]
    fn planner_plan_is_capped_at_max() {
        let text = "[{\"id\":\"a\",\"standalone_prompt\":\"One\"},\
            {\"id\":\"b\",\"standalone_prompt\":\"Two\"},\
            {\"id\":\"c\",\"standalone_prompt\":\"Three\",\"depends_on\":[\"b\"]}]";
        let sections = parse_planner_sections(text, 2).expect("plan parses");
        assert_eq!(sections.len(), 2);
        // A zero cap still clamps to one section.
        assert_eq!(
            parse_planner_sections(text, 0).expect("plan parses").len(),
            1
        );
    }

    #[test]
    fn dependency_waves_group_by_ready_dependencies() {
        let sections = vec![
            planned("s1", &[]),
            planned("s2", &["s1"]),
            planned("s3", &["s1"]),
            planned("s4", &["s2", "s3"]),
            planned("s5", &[]),
        ];
        assert_eq!(
            dependency_waves(&sections),
            vec![
                vec!["s1".to_owned(), "s5".to_owned()],
                vec!["s2".to_owned(), "s3".to_owned()],
                vec!["s4".to_owned()],
            ]
        );
        // Cyclic sections never become ready and are omitted.
        let cyclic = vec![planned("a", &["b"]), planned("b", &["a"])];
        assert!(dependency_waves(&cyclic).is_empty());
    }
}

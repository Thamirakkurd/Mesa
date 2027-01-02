//! Parsing and rendering of the `SKILL.md` frontmatter format.
//!
//! A skill file starts with a `---` line, carries simple `key: value` fields,
//! closes with another `---` line, and then keeps the Markdown body verbatim.
//! Only the small YAML subset used by skills is supported: scalars plus folded
//! (`>`/`|`) descriptions, so no YAML dependency is needed.

/// One parsed `SKILL.md` document.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedSkill {
    pub name: String,
    pub description: String,
    pub category: String,
    pub version: String,
    pub author: String,
    pub tags: Vec<String>,
    pub body: String,
}

/// Parse a `SKILL.md` document; errors are human-readable and never panic.
pub fn parse_skill_md(raw: &str) -> Result<ParsedSkill, String> {
    let raw = raw.strip_prefix('\u{feff}').unwrap_or(raw);
    let (first, mut rest) = take_line(raw);
    if first != "---" {
        return Err("frontmatter must start with a line containing only ---".to_string());
    }
    let mut lines = Vec::new();
    let mut closed = false;
    loop {
        let (line, tail) = take_line(rest);
        if line == "---" {
            rest = tail;
            closed = true;
            break;
        }
        if rest.is_empty() {
            break;
        }
        lines.push(line);
        rest = tail;
    }
    if !closed {
        return Err("frontmatter is missing a closing --- line".to_string());
    }
    let mut skill = parse_fields(&lines)?;
    let body = strip_one_newline(rest);
    if body.trim().is_empty() {
        return Err("skill body is empty".to_string());
    }
    skill.body = body.to_string();
    Ok(skill)
}

/// Slug grammar shared by install, sync and import: lowercase, digits, dashes.
///
/// Path separators, `..`, uppercase and leading/trailing dashes are rejected.
pub fn valid_slug(slug: &str) -> bool {
    if slug.is_empty() || slug.len() > 64 {
        return false;
    }
    slug.bytes().enumerate().all(|(i, b)| {
        let alpha = b.is_ascii_lowercase();
        if i == 0 {
            alpha || b.is_ascii_digit()
        } else {
            alpha || b.is_ascii_digit() || b == b'-'
        }
    })
}

/// Render a parsed skill back to `SKILL.md` form.
///
/// Ordinary scalar values round-trip through [`parse_skill_md`]. A description
/// containing newlines is emitted as a literal (`|`) block so folded values
/// round-trip too.
pub fn render_skill_md(skill: &ParsedSkill) -> String {
    let mut out = String::from("---\n");
    push_field(&mut out, "name", &skill.name);
    if skill.description.contains('\n') {
        out.push_str("description: |\n");
        for line in skill.description.lines() {
            out.push_str("  ");
            out.push_str(line);
            out.push('\n');
        }
    } else {
        push_field(&mut out, "description", &skill.description);
    }
    push_field(&mut out, "category", &skill.category);
    push_field(&mut out, "version", &skill.version);
    push_field(&mut out, "author", &skill.author);
    push_field(&mut out, "tags", &skill.tags.join(", "));
    out.push_str("---\n\n");
    out.push_str(&skill.body);
    out
}

/// Split the first line off `s`, dropping a trailing `CR` from CRLF input.
fn take_line(s: &str) -> (&str, &str) {
    match s.find('\n') {
        Some(idx) => {
            let line = &s[..idx];
            (line.strip_suffix('\r').unwrap_or(line), &s[idx + 1..])
        }
        None => (s.strip_suffix('\r').unwrap_or(s), ""),
    }
}

/// Remove at most one leading newline from the body after the closing marker.
fn strip_one_newline(s: &str) -> &str {
    if let Some(tail) = s.strip_prefix("\r\n") {
        tail
    } else if let Some(tail) = s.strip_prefix('\n') {
        tail
    } else {
        s
    }
}

fn parse_fields(lines: &[&str]) -> Result<ParsedSkill, String> {
    let mut name = String::new();
    let mut description = String::new();
    let mut category = String::new();
    let mut version = String::new();
    let mut author = String::new();
    let mut tags = Vec::new();
    let mut i = 0;
    while i < lines.len() {
        let line = lines[i].trim_end();
        if line.trim().is_empty() || line.trim_start().starts_with('#') {
            i += 1;
            continue;
        }
        let Some((key, raw_value)) = line.split_once(':') else {
            return Err(format!("malformed frontmatter line: {line}"));
        };
        let key = key.trim();
        let value = raw_value.trim();
        if key == "description" && is_block_scalar(value) {
            let (folded, next) = gather_folded(lines, i + 1, value.starts_with('|'));
            description = folded;
            i = next;
            continue;
        }
        if key == "tags" && value.is_empty() {
            let (list, next) = gather_list(lines, i + 1);
            tags = list;
            i = next;
            continue;
        }
        match key {
            "name" => name = strip_quotes(value),
            "description" => description = strip_quotes(value),
            "category" => category = strip_quotes(value),
            "version" => version = strip_quotes(value),
            "author" => author = strip_quotes(value),
            "tags" => tags = split_tags(value),
            _ => {}
        }
        i += 1;
        // Skip indented continuation lines (e.g. YAML lists or nested maps
        // under optional keys like `metadata:` or `allowed-tools:`).
        while i < lines.len() && (lines[i].trim().is_empty() || is_indented(lines[i])) {
            i += 1;
        }
    }
    if name.trim().is_empty() {
        return Err("frontmatter requires a non-empty name".to_string());
    }
    if description.trim().is_empty() {
        return Err("frontmatter requires a non-empty description".to_string());
    }
    if category.is_empty() {
        category = "General".to_string();
    }
    Ok(ParsedSkill {
        name,
        description,
        category,
        version,
        author,
        tags,
        body: String::new(),
    })
}

fn is_block_scalar(value: &str) -> bool {
    matches!(value, ">" | ">-" | ">+" | "|" | "|-" | "|+")
}

/// Gather indented continuation lines for a folded description.
fn gather_folded(lines: &[&str], start: usize, literal: bool) -> (String, usize) {
    let mut parts = Vec::new();
    let mut i = start;
    while i < lines.len() && (lines[i].trim().is_empty() || is_indented(lines[i])) {
        let trimmed = lines[i].trim();
        if !trimmed.is_empty() {
            parts.push(trimmed.to_string());
        }
        i += 1;
    }
    let separator = if literal { "\n" } else { " " };
    (parts.join(separator), i)
}

/// Gather indented YAML list items (`- value`) under a multi-line key.
fn gather_list(lines: &[&str], start: usize) -> (Vec<String>, usize) {
    let mut items = Vec::new();
    let mut i = start;
    while i < lines.len() && (lines[i].trim().is_empty() || is_indented(lines[i])) {
        let trimmed = lines[i].trim();
        if let Some(rest) = trimmed.strip_prefix('-') {
            let value = strip_quotes(rest.trim());
            if !value.is_empty() {
                items.push(value);
            }
        }
        i += 1;
    }
    (items, i)
}

fn is_indented(line: &str) -> bool {
    line.starts_with(' ') || line.starts_with('\t')
}

fn strip_quotes(value: &str) -> String {
    if value.len() >= 2 {
        let bytes = value.as_bytes();
        let first = bytes[0];
        let last = bytes[bytes.len() - 1];
        if (first == b'"' && last == b'"') || (first == b'\'' && last == b'\'') {
            return value[1..value.len() - 1].to_string();
        }
    }
    value.to_string()
}

fn split_tags(value: &str) -> Vec<String> {
    let inner = value
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(value);
    inner
        .split(',')
        .map(|tag| strip_quotes(tag.trim()))
        .filter(|tag| !tag.is_empty())
        .collect()
}

fn push_field(out: &mut String, key: &str, value: &str) {
    out.push_str(key);
    out.push_str(": ");
    out.push_str(value);
    out.push('\n');
}

#[cfg(test)]
mod tests {
    use super::{parse_skill_md, render_skill_md, valid_slug, ParsedSkill};

    #[test]
    fn parses_folded_description_and_body() {
        let raw = concat!(
            "\u{feff}---\nname: Demo\nversion: \"1.2\"\ndescription: >\n",
            "  First line\n  Second line\ntags: ui, motion\n",
            "---\n\n# Body\n\nText.\n",
        );
        let parsed = parse_skill_md(raw).expect("parse");
        assert_eq!(parsed.name, "Demo");
        assert_eq!(parsed.description, "First line Second line");
        assert_eq!(parsed.category, "General");
        assert_eq!(parsed.version, "1.2");
        assert_eq!(parsed.tags, vec!["ui", "motion"]);
        assert_eq!(parsed.body, "# Body\n\nText.\n");
    }

    #[test]
    fn rejects_incomplete_documents() {
        let missing_name = parse_skill_md("---\ndescription: hi\n---\n\nbody").unwrap_err();
        assert!(missing_name.contains("name"), "{missing_name}");
        let missing_description = parse_skill_md("---\nname: hi\n---\n\nbody").unwrap_err();
        assert!(
            missing_description.contains("description"),
            "{missing_description}"
        );
        let empty_body = parse_skill_md("---\nname: hi\ndescription: hi\n---\n\n").unwrap_err();
        assert!(empty_body.contains("body"), "{empty_body}");
        let unclosed = parse_skill_md("---\nname: hi\ndescription: hi\n").unwrap_err();
        assert!(unclosed.contains("closing"), "{unclosed}");
    }

    #[test]
    fn slug_validation_rejects_paths() {
        assert!(valid_slug("a"));
        assert!(valid_slug("rust-architecture-2"));
        assert!(!valid_slug("../evil"));
        assert!(!valid_slug("a/b"));
        assert!(!valid_slug("A-ok"));
        assert!(!valid_slug("-lead"));
        assert!(!valid_slug("a".repeat(65).as_str()));
    }

    #[test]
    fn render_round_trips_scalars() {
        let skill = ParsedSkill {
            name: "Android 16 / Shizuku Pilot".to_string(),
            description: "Pilot guest commands through Shizuku.".to_string(),
            category: "Android".to_string(),
            version: "1.0".to_string(),
            author: "Mesa".to_string(),
            tags: vec!["android".to_string(), "shizuku".to_string()],
            body: "# Steps\n\n- Check authorization\n".to_string(),
        };
        let rendered = render_skill_md(&skill);
        assert_eq!(parse_skill_md(&rendered).expect("reparse"), skill);
    }

    #[test]
    fn parses_real_world_yaml_lists_chomped_blocks_and_nested_metadata() {
        let raw = concat!(
            "---\n",
            "name: Agent Helper\n",
            "description: >-\n",
            "  Helps with workflows\n",
            "  across repositories.\n",
            "tags:\n",
            "  - rust\n",
            "  - \"cli\"\n",
            "allowed-tools:\n",
            "  - Read\n",
            "  - Edit\n",
            "metadata:\n",
            "  source: local\n",
            "---\n\n",
            "# Agent Helper\n\nFollow the checklist.\n",
        );
        let parsed = parse_skill_md(raw).expect("parse real-world SKILL.md");
        assert_eq!(parsed.name, "Agent Helper");
        assert_eq!(
            parsed.description,
            "Helps with workflows across repositories."
        );
        assert_eq!(parsed.tags, vec!["rust", "cli"]);
        assert_eq!(parsed.body, "# Agent Helper\n\nFollow the checklist.\n");

        let inline_tags = "---\nname: Inline\ndescription: ok\ntags: [a, 'b']\n---\n\nbody\n";
        let parsed = parse_skill_md(inline_tags).expect("parse bracketed tags");
        assert_eq!(parsed.tags, vec!["a", "b"]);
    }
}

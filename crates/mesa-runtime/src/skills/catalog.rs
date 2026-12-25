//! Curated, one-tap-installable skills for the Discover tab.
//!
//! Each catalog entry is a real `SKILL.md` document rendered through
//! `frontmatter::render_skill_md`, so installing a catalog skill goes through
//! the exact same parser as a user-provided file.

use mesa_proto::CatalogSkill;

use super::frontmatter::{render_skill_md, ParsedSkill};
use crate::pilot::ci_tools::PILOT_CONTRACT;
use crate::pilot::mcp::builtin_tool_specs;

/// Slug of the always-active built-in pilot workflow skill.
pub const BUILTIN_PILOT_SLUG: &str = "mesa-pilot-workflow";
pub const BUILTIN_PROGRAMS_SLUG: &str = "mesa-linux-programs";

/// A discoverable skill plus its complete, ready-to-install `SKILL.md`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CatalogEntry {
    pub meta: CatalogSkill,
    pub body: String,
}

const FRONTEND_BODY: &str = r#"# Frontend design craft

- Start from the brief: audience, tone, and the one action the screen must drive.
- Establish a type scale, spacing scale and color roles before writing layout CSS.
- Favor a distinctive composition over stock component-library defaults.
- Check contrast, focus states and a 320px-wide viewport before calling it done.
"#;

const MOTION_BODY: &str = r#"# UI and motion principles

- Animate meaning: show where an element came from and where it went.
- Keep transitions short (150-300ms) with easing that decelerates into rest.
- Honor prefers-reduced-motion with an instant, static fallback.
- Prototype the interaction in the smallest component before wiring global state.
"#;

const DEBUG_BODY: &str = r#"# Systematic debugging

- Reproduce the failure deterministically and write down the exact steps.
- Reduce to a minimal case, then state one hypothesis you can falsify.
- Change one variable at a time and record what you observed before continuing.
- After the fix, add a regression check that fails on the original bug.
"#;

const RUST_BODY: &str = r#"# Rust architecture

- Keep pure logic in leaf crates; push FFI, async runtimes and platform I/O to edges.
- Model state transitions with enums so invalid states are unrepresentable.
- Return Result with context from library code; keep unwrap for tests and fixtures.
- Split functions early and enforce crate boundaries with dependency checks.
"#;

const ANDROID_BODY: &str = r#"# Android 16 / Shizuku pilot

- Confirm Shizuku authorization before any guest command; report denials clearly.
- Keep long-running guest processes in a foreground service with a held wake lock.
- Bind-mount the project cwd read-write only where the guest actually needs it.
- Verify teardown by process group: kill the group, then check for orphan children.
"#;

const ARTIFACT_BODY: &str = r#"# Project artifact inspector

- List only artifacts inside the active project root; never follow `..` out of it.
- Report kind, size and timestamp, plus the producing step when that is known.
- Verify the checksum before presenting a build as valid for download.
- Summarize failures with file and line references instead of raw stack dumps.
"#;

/// The complete curated catalog, in stable Discover order.
pub fn catalog_entries() -> Vec<CatalogEntry> {
    vec![
        entry(
            "anthropic-frontend-design",
            "Anthropic Frontend Design",
            "UI & Motion",
            "Design distinctive, production-ready interfaces with a clear type and spacing system.",
            FRONTEND_BODY,
        ),
        entry(
            "emil-kowalski-ui-motion",
            "Emil Kowalski UI & Motion",
            "UI & Motion",
            "Apply motion that explains UI state changes and respects reduced-motion preferences.",
            MOTION_BODY,
        ),
        entry(
            "systematic-debugging",
            "Systematic Debugging",
            "Debugging",
            "Reproduce, isolate and fix bugs with one falsifiable hypothesis at a time.",
            DEBUG_BODY,
        ),
        entry(
            "rust-architecture",
            "Rust Architecture",
            "Rust",
            "Structure Rust crates with pure logic at the core and platform edges outside.",
            RUST_BODY,
        ),
        entry(
            "android16-shizuku-pilot",
            "Android 16 / Shizuku Pilot",
            "Android",
            "Drive Android 16 guest tooling through Shizuku with safe foreground execution.",
            ANDROID_BODY,
        ),
        entry(
            "project-artifact-inspector",
            "Project Artifact Inspector",
            "Artifacts",
            "Inspect project build artifacts with checksum and path-safety checks.",
            ARTIFACT_BODY,
        ),
    ]
}

/// The built-in, always-active pilot workflow skill.
///
/// Unlike catalog entries this skill has no SQLite row and no uninstall
/// affordance: `sync` mirrors it into every harness tree on each sync, so it
/// cannot be deleted or disabled from the UI (`builtin: true`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BuiltinSkill {
    pub slug: String,
    pub name: String,
    pub description: String,
    pub category: String,
    pub builtin: bool,
    /// Complete rendered `SKILL.md` (frontmatter plus contract body).
    pub markdown: String,
}

/// Build the built-in `mesa-pilot-workflow` skill: the pilot contract plus
/// the current `mesa-pilot` tool list, rendered as a real `SKILL.md`.
pub fn builtin_pilot_workflow() -> BuiltinSkill {
    let body = format!(
        "{PILOT_CONTRACT}\n\n## mesa-pilot tools\n\n{}\n",
        pilot_tool_list()
    );
    let parsed = ParsedSkill {
        name: "Mesa Pilot Workflow".to_string(),
        description: "Closed-loop CI/release/install workflow and Android inspection contract."
            .to_owned(),
        category: "Android".to_string(),
        version: String::new(),
        author: String::new(),
        tags: vec!["mesa-pilot".to_string(), "ci".to_string()],
        body,
    };
    BuiltinSkill {
        slug: BUILTIN_PILOT_SLUG.to_string(),
        name: parsed.name.clone(),
        description: parsed.description.clone(),
        category: parsed.category.clone(),
        builtin: true,
        markdown: render_skill_md(&parsed),
    }
}

/// The programs of Linux that a model can use, and how it gets them.
pub fn builtin_programs() -> BuiltinSkill {
    let parsed = ParsedSkill {
        name: "Linux Programs".to_owned(),
        description: "Real programs of Linux on this phone, installed when they are needed: 3D \
                      models and game assets (Blender), photos, logos and drawings, music, sound \
                      and video, Word, Excel, PowerPoint and PDF, text from scans, maps and KML, \
                      circuits, 3D printing, games with Godot, and thousands more. Read it before \
                      making or changing any such file."
            .to_owned(),
        category: "Programs".to_owned(),
        version: String::new(),
        author: String::new(),
        tags: vec!["programs".to_owned()],
        body: crate::programs::guide().to_owned(),
    };
    BuiltinSkill {
        slug: BUILTIN_PROGRAMS_SLUG.to_owned(),
        name: parsed.name.clone(),
        description: parsed.description.clone(),
        category: parsed.category.clone(),
        builtin: true,
        markdown: render_skill_md(&parsed),
    }
}

/// The skills that come with Mesa and are always there.
pub fn builtin_skills() -> [BuiltinSkill; 2] {
    [builtin_pilot_workflow(), builtin_programs()]
}

pub fn is_builtin(slug: &str) -> bool {
    [BUILTIN_PILOT_SLUG, BUILTIN_PROGRAMS_SLUG].contains(&slug)
}

/// One `- \`tool\` — description` line per registered pilot tool.
fn pilot_tool_list() -> String {
    let mut lines: Vec<String> = builtin_tool_specs()
        .iter()
        .map(|spec| {
            let description: String = spec
                .description
                .chars()
                .map(|ch| if ch == '\n' { ' ' } else { ch })
                .collect();
            format!("- `{}` — {}", spec.name, description.trim())
        })
        .collect();
    lines.sort();
    lines.join("\n")
}

/// Look up one curated skill by its stable slug.
pub fn catalog_detail(slug: &str) -> Option<CatalogEntry> {
    catalog_entries()
        .into_iter()
        .find(|entry| entry.meta.slug == slug)
}

fn entry(slug: &str, name: &str, category: &str, description: &str, body: &str) -> CatalogEntry {
    let parsed = ParsedSkill {
        name: name.to_string(),
        description: description.to_string(),
        category: category.to_string(),
        version: String::new(),
        author: String::new(),
        tags: Vec::new(),
        body: body.to_string(),
    };
    CatalogEntry {
        meta: CatalogSkill {
            slug: slug.to_string(),
            name: name.to_string(),
            description: description.to_string(),
            category: category.to_string(),
        },
        body: render_skill_md(&parsed),
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::{
        builtin_pilot_workflow, catalog_detail, catalog_entries, CatalogEntry, BUILTIN_PILOT_SLUG,
    };
    use crate::pilot::ci_tools::PILOT_CONTRACT;
    use crate::skills::frontmatter::{parse_skill_md, valid_slug};

    #[test]
    fn catalog_has_six_unique_installable_skills() {
        let entries = catalog_entries();
        assert_eq!(entries.len(), 6);
        let mut slugs = HashSet::new();
        for entry in &entries {
            let slug = &entry.meta.slug;
            assert!(valid_slug(slug), "{slug}");
            assert!(slugs.insert(slug.as_str()), "duplicate slug");
            assert!(entry.body.contains("\n---\n\n"), "missing body delimiter");
            let parsed = parse_skill_md(&entry.body).expect("catalog SKILL.md parses");
            assert!(!parsed.body.trim().is_empty(), "empty body");
            assert_eq!(parsed.name, entry.meta.name);
            assert_eq!(parsed.description, entry.meta.description);
            assert_eq!(parsed.category, entry.meta.category);
        }
        assert!(catalog_detail("systematic-debugging").is_some());
        assert_eq!(catalog_detail("not-a-skill"), None);
    }

    #[test]
    fn builtin_pilot_workflow_is_always_active_and_carries_the_contract() {
        let skill = builtin_pilot_workflow();
        assert_eq!(skill.slug, BUILTIN_PILOT_SLUG);
        assert!(skill.builtin);
        assert!(valid_slug(&skill.slug));
        let parsed = parse_skill_md(&skill.markdown).expect("builtin SKILL.md parses");
        assert_eq!(parsed.name, skill.name);
        assert!(parsed.body.contains(PILOT_CONTRACT), "contract in body");
        for tool in [
            "ci_trigger_or_watch",
            "ci_create_release",
            "ci_download_and_install_apk",
            "install_apk",
            "capture_burst",
            "return_to_mesa",
        ] {
            assert!(parsed.body.contains(tool), "tool list mentions {tool}");
        }
    }

    #[test]
    fn detail_returns_the_same_entry_as_the_list() {
        let listed: Vec<CatalogEntry> = catalog_entries();
        let detailed = catalog_detail(&listed[3].meta.slug).expect("detail");
        assert_eq!(detailed, listed[3]);
    }
}

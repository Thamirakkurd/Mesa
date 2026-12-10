//! Dynamic `agy models` discovery.
//!
//! The CLI owns the model list; Mesa never hard-codes one. Every line is parsed
//! as `<slug>  <Display Name>`, so a model shipped after this build appears in
//! the picker automatically. Probe output is internal only: it is never
//! forwarded to the UI as a `HarnessLog` line.

use std::fs;
use std::path::Path;
use std::process::{Command, Stdio};

use mesa_proto::HarnessModelEntry;

use super::ansi::strip_ansi;
use super::spec::{AGY_BIN, GUEST_BIN_DIR, SENTINEL};
use crate::shell::{build_exec_plan, ExecPlan, GuestExec, LaunchOptions, ShellLauncher};
use crate::ubuntu::cstrings_to_args;

/// `dsh` settings file, relative to the Ubuntu rootfs.
pub const DSH_SETTINGS_REL: &str = "root/.dsh/settings.yaml";

const MAX_SETTINGS_BYTES: u64 = 256 * 1024;

/// Models `dsh` ships with when `settings.yaml` names none.
pub fn default_dsh_models() -> Vec<HarnessModelEntry> {
    [
        ("deepseek-v4-pro", "DeepSeek V4 Pro"),
        ("deepseek-v4-flash", "DeepSeek V4 Flash"),
    ]
    .into_iter()
    .map(|(slug, display_name)| HarnessModelEntry {
        slug: slug.to_owned(),
        display_name: display_name.to_owned(),
    })
    .collect()
}

/// Parse model slugs out of a `dsh` `settings.yaml` document.
///
/// Tolerant by design (no YAML dependency): `model:`/`default_model:` scalars,
/// `- <slug>` list items and `- id: <slug>` entries under a `models:` list
/// are collected in order, duplicates and non-slug tokens are skipped, and
/// JSON-shaped documents (valid YAML) parse the same way.
pub fn parse_dsh_settings_models(raw: &str) -> Vec<HarnessModelEntry> {
    let clean = strip_ansi(raw);
    let mut models: Vec<HarnessModelEntry> = Vec::new();
    for line in clean.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let was_list_item = trimmed.starts_with("- ");
        let candidate = trimmed.strip_prefix("- ").unwrap_or(trimmed);
        let token_source = match candidate.split_once(':') {
            Some((key, value)) => {
                let key = key
                    .trim()
                    .trim_matches(|c: char| matches!(c, '{' | '}' | '"' | '\'' | ',' | ' ' | '\t'));
                if matches!(key, "model" | "default_model" | "default" | "id") {
                    value
                } else if was_list_item {
                    candidate
                } else {
                    continue;
                }
            }
            None => candidate,
        };
        let token = token_source
            .trim()
            .trim_matches(|c: char| matches!(c, '"' | '\'' | ','))
            .split_whitespace()
            .next()
            .unwrap_or_default()
            .trim_matches(|c: char| matches!(c, '"' | '\'' | ','));
        if is_slug(token) && !has_slug(&models, token) {
            models.push(HarnessModelEntry {
                slug: token.to_owned(),
                display_name: token.to_owned(),
            });
        }
    }
    models
}

/// Models for the picker: whatever `settings.yaml` names, plus the shipped
/// defaults it does not mention. Read host-side only (model names are not
/// secrets); a missing or oversized file falls back to the defaults alone.
pub fn dsh_models_at(rootfs: &Path) -> Vec<HarnessModelEntry> {
    let path = rootfs.join(DSH_SETTINGS_REL);
    let mut models = match fs::metadata(&path) {
        Ok(meta) if meta.is_file() && meta.len() <= MAX_SETTINGS_BYTES => fs::read(&path)
            .map(|bytes| parse_dsh_settings_models(&String::from_utf8_lossy(&bytes)))
            .unwrap_or_default(),
        _ => Vec::new(),
    };
    for fallback in default_dsh_models() {
        if !has_slug(&models, &fallback.slug) {
            models.push(fallback);
        }
    }
    models
}

/// Script that lists the models known to the installed `agy` build.
///
/// `COLUMNS=200` stops the CLI wrapping/truncating display names at the
/// narrow PTY width, and the exported `PATH` mirrors the interactive guest
/// shell so helpers the CLI spawns resolve the same way. `timeout` bounds a
/// hung CLI, stderr is merged into stdout so a version that prints its table
/// there still parses, and the sentinel is the success signal (the Android
/// reaper can steal exit codes).
pub fn agy_models_script() -> String {
    format!(
        "set +e\n\
         if [ ! -x {GUEST_BIN_DIR}/{AGY_BIN} ]; then \
         echo '{AGY_BIN} is not installed'; exit 127; fi\n\
         export PATH={GUEST_BIN_DIR}:/usr/local/bin:$PATH; \
         COLUMNS=200 timeout -k 2 10 {GUEST_BIN_DIR}/{AGY_BIN} models 2>&1\n\
         echo {SENTINEL}\n"
    )
}

/// Parse `<slug>  <Display Name>` lines, stopping at the sentinel.
///
/// ANSI escapes, blank lines, table headers (`MODEL`, `SLUG`, `Available …`)
/// and separator rules are skipped; duplicate slugs keep their first display
/// name so the picker never shows the same model twice.
pub fn parse_agy_models_output(raw: &str) -> Vec<HarnessModelEntry> {
    let clean = strip_ansi(raw);
    let mut models: Vec<HarnessModelEntry> = Vec::new();
    for line in clean.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if trimmed.contains(SENTINEL) {
            break;
        }
        if is_header_line(trimmed) {
            continue;
        }
        let (slug, rest) = match trimmed.split_once(char::is_whitespace) {
            Some((slug, rest)) => (slug, rest.trim()),
            None => (trimmed, ""),
        };
        if !is_slug(slug) || has_slug(&models, slug) {
            continue;
        }
        let display_name = if rest.is_empty() {
            slug.to_owned()
        } else {
            rest.to_owned()
        };
        models.push(HarnessModelEntry {
            slug: slug.to_owned(),
            display_name,
        });
    }
    models
}

/// Quietly run `agy models` inside PRoot.
///
/// Returns `None` when the binary is missing, the probe times out or nothing
/// parseable arrives, so a failed probe can never look like an install failure.
pub async fn probe_agy_models(launcher: &ShellLauncher) -> Option<Vec<HarnessModelEntry>> {
    let launcher = launcher.clone();
    tokio::task::spawn_blocking(move || {
        let plan = build_exec_plan(
            &launcher,
            &LaunchOptions {
                no_seccomp: false,
                // Match the script's COLUMNS=200 so a width-aware CLI never
                // wraps the table at the default 80 columns.
                cols: 200,
                rows: 24,
                workspace: None,
                guest_cwd: Some("/root".to_owned()),
                exec: Some(GuestExec {
                    script: agy_models_script(),
                    args: Vec::new(),
                }),
                extra_env: Vec::new(),
            },
        )
        .ok()?;
        let output = command(&plan).output().ok()?;
        let text = String::from_utf8_lossy(&output.stdout);
        if !text.contains(SENTINEL) {
            return None;
        }
        let models = parse_agy_models_output(&text);
        (!models.is_empty()).then_some(models)
    })
    .await
    .unwrap_or(None)
}

/// Model id token: `[a-z0-9][a-z0-9._-]*`, never a header or a message.
fn is_slug(token: &str) -> bool {
    let mut chars = token.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if !(first.is_ascii_lowercase() || first.is_ascii_digit()) {
        return false;
    }
    chars.all(|ch| ch.is_ascii_lowercase() || ch.is_ascii_digit() || matches!(ch, '.' | '_' | '-'))
}

/// Table header, notice line or separator rule.
fn is_header_line(line: &str) -> bool {
    let lower = line.to_ascii_lowercase();
    if lower.starts_with("available") {
        return true;
    }
    let first = lower.split_whitespace().next().unwrap_or_default();
    if first == "model" || first == "slug" {
        return true;
    }
    line.chars()
        .all(|ch| matches!(ch, '-' | '=' | '+' | '|' | ' ' | '\t'))
}

fn has_slug(models: &[HarnessModelEntry], slug: &str) -> bool {
    models.iter().any(|model| model.slug == slug)
}

/// Command builder mirroring the install/version probes.
fn command(plan: &ExecPlan) -> Command {
    let mut cmd = Command::new(plan.program.to_string_lossy().as_ref());
    cmd.args(cstrings_to_args(&plan.argv).iter().skip(1));
    cmd.env_clear();
    for pair in cstrings_to_args(&plan.envp) {
        if let Some((key, value)) = pair.split_once('=') {
            cmd.env(key, value);
        }
    }
    cmd.stdin(Stdio::null());
    cmd.stdout(Stdio::piped()).stderr(Stdio::piped());
    cmd
}

#[cfg(test)]
mod tests {
    use mesa_proto::{format_harness_model_label, group_harness_models, resolve_grouped_slug};

    use super::{
        agy_models_script, default_dsh_models, dsh_models_at, parse_agy_models_output,
        parse_dsh_settings_models, SENTINEL,
    };

    /// The verified `agy 1.5.27` listing: 20 model rows.
    const AGY_MODELS_FIXTURE: &str = r#"SLUG                          MODEL
----------------------------  ----------------------------------
gemini-4-neon-low             Gemini 4 Neon (Low)
gemini-4-neon-medium          Gemini 4 Neon (Medium)
gemini-4-neon-high            Gemini 4 Neon (High)
gemini-4-neon-xhigh           Gemini 4 Neon (XHigh)
gemini-4-carbon-low           Gemini 4 Carbon (Low)
gemini-4-carbon-medium        Gemini 4 Carbon (Medium)
gemini-4-carbon-high          Gemini 4 Carbon (High)
gemini-4-hydrogen-low         Gemini 4 Hydrogen (Low)
gemini-4-hydrogen-medium      Gemini 4 Hydrogen (Medium)
gemini-4-hydrogen-high        Gemini 4 Hydrogen (High)
gemini-4-hydrogen-xhigh       Gemini 4 Hydrogen (XHigh)
claude-opus-5-5-low           Claude Opus 5.5 (Low)
claude-opus-5-5-medium        Claude Opus 5.5 (Medium)
claude-opus-5-5-high          Claude Opus 5.5 (High)
claude-sonnet-5-5-low         Claude Sonnet 5.5 (Low)
claude-sonnet-5-5-medium      Claude Sonnet 5.5 (Medium)
claude-sonnet-5-5-high        Claude Sonnet 5.5 (High)
gemini-pro-orchestrator-neon  Orchestrator
gemini-pro-orchestrator       Orchestrator
gemini-pro-orchestrator-argon Orchestrator
MESA_HARNESS_OK
"#;

    fn group<'a>(
        groups: &'a [mesa_proto::GroupedHarnessModel],
        base: &str,
    ) -> &'a mesa_proto::GroupedHarnessModel {
        groups
            .iter()
            .find(|group| group.base_slug == base)
            .unwrap_or_else(|| panic!("missing base model {base}"))
    }

    fn levels(model: &mesa_proto::GroupedHarnessModel) -> Vec<&str> {
        model.variants.iter().map(|v| v.level.as_str()).collect()
    }

    #[test]
    fn script_runs_the_absolute_binary_and_ends_with_the_sentinel() {
        let script = agy_models_script();
        assert!(script.contains(
            "export PATH=/root/.local/bin:/usr/local/bin:$PATH; \
             COLUMNS=200 timeout -k 2 10 /root/.local/bin/agy models 2>&1"
        ));
        assert!(script.ends_with(&format!("echo {SENTINEL}\n")));
        assert!(script.starts_with("set +e\n"));
    }

    #[test]
    fn parses_the_verified_twenty_line_fixture() {
        let models = parse_agy_models_output(AGY_MODELS_FIXTURE);
        assert_eq!(models.len(), 20);
        assert_eq!(models[0].slug, "gemini-4-neon-low");
        assert_eq!(models[0].display_name, "Gemini 4 Neon (Low)");
        assert_eq!(models[19].slug, "gemini-pro-orchestrator-argon");
        assert_eq!(models[19].display_name, "Orchestrator");
    }

    #[test]
    fn strips_ansi_and_skips_headers_and_separator_rules() {
        let raw = "\x1b[1mAvailable models:\x1b[0m\r\n\
                   MODEL  SLUG\r\n\
                   ----  ----\r\n\
                   foo-bar-low  Foo (Low)\r\n\
                   MESA_HARNESS_OK\r\n";
        let models = parse_agy_models_output(raw);
        assert_eq!(models.len(), 1);
        assert_eq!(models[0].slug, "foo-bar-low");
        assert_eq!(models[0].display_name, "Foo (Low)");
    }

    #[test]
    fn groups_variants_into_one_clean_base_model_entry() {
        let models = parse_agy_models_output(AGY_MODELS_FIXTURE);
        let groups = group_harness_models(&models);
        assert_eq!(groups.len(), 8);

        let neon = group(&groups, "gemini-4-neon");
        assert_eq!(neon.display_name, "Gemini 4 Neon");
        assert_eq!(levels(neon), vec!["low", "medium", "high", "xhigh"]);
        assert_eq!(
            group(&groups, "gemini-4-carbon").display_name,
            "Gemini 4 Carbon"
        );
        assert_eq!(levels(group(&groups, "gemini-4-carbon")).len(), 3);
        assert_eq!(
            group(&groups, "gemini-4-hydrogen").display_name,
            "Gemini 4 Hydrogen"
        );
        assert_eq!(levels(group(&groups, "gemini-4-hydrogen")).len(), 4);
        assert_eq!(
            group(&groups, "claude-opus-5-5").display_name,
            "Claude Opus 5.5"
        );
        assert_eq!(
            group(&groups, "claude-sonnet-5-5").display_name,
            "Claude Sonnet 5.5"
        );

        // No duplicated `-low`/`-medium`/`-high`/`-xhigh` rows in the picker.
        for base in [
            "gemini-4-neon",
            "gemini-4-carbon",
            "gemini-4-hydrogen",
            "claude-opus-5-5",
            "claude-sonnet-5-5",
        ] {
            assert_eq!(
                groups.iter().filter(|g| g.base_slug == base).count(),
                1,
                "{base} must appear exactly once"
            );
        }

        // The three orchestrator slugs share no thinking suffix.
        for base in [
            "gemini-pro-orchestrator-neon",
            "gemini-pro-orchestrator",
            "gemini-pro-orchestrator-argon",
        ] {
            let orchestrator = group(&groups, base);
            assert_eq!(orchestrator.variants.len(), 1);
            assert_eq!(orchestrator.variants[0].level, "");
            assert_eq!(orchestrator.variants[0].slug, base);
        }
        assert_eq!(
            group(&groups, "gemini-pro-orchestrator").display_name,
            "Orchestrator (Carbon)"
        );
        assert_eq!(
            group(&groups, "gemini-pro-orchestrator-neon").display_name,
            "Orchestrator (Neon)"
        );
        assert_eq!(
            group(&groups, "gemini-pro-orchestrator-argon").display_name,
            "Orchestrator (Argon)"
        );
    }

    #[test]
    fn fixture_groups_into_the_six_verified_base_models() {
        // The fixture carries all six verified bases (Gemini 4 Neon, Carbon
        // and Hydrogen, Claude Opus 5.5, Claude Sonnet 5.5 and Orchestrator)
        // plus the `-xhigh` slugs for Neon and Hydrogen.
        let models = parse_agy_models_output(AGY_MODELS_FIXTURE);
        let groups = group_harness_models(&models);
        let names: Vec<&str> = groups
            .iter()
            .map(|group| group.display_name.as_str())
            .collect();
        for expected in [
            "Gemini 4 Neon",
            "Gemini 4 Carbon",
            "Gemini 4 Hydrogen",
            "Claude Opus 5.5",
            "Claude Sonnet 5.5",
        ] {
            assert!(
                names.contains(&expected),
                "missing grouped base model {expected}"
            );
        }
        assert!(
            names.iter().any(|name| name.starts_with("Orchestrator")),
            "missing Orchestrator base model"
        );

        // XHigh is offered only where a `-xhigh` slug actually exists:
        // Neon and Hydrogen ship one, the other thinking bases do not.
        for base in ["gemini-4-neon", "gemini-4-hydrogen"] {
            assert!(
                levels(group(&groups, base)).contains(&"xhigh"),
                "{base} must offer XHigh"
            );
        }
        for base in ["gemini-4-carbon", "claude-opus-5-5", "claude-sonnet-5-5"] {
            assert!(
                !levels(group(&groups, base)).contains(&"xhigh"),
                "{base} must not offer XHigh"
            );
            assert_eq!(levels(group(&groups, base)), vec!["low", "medium", "high"]);
        }
    }

    #[test]
    fn unknown_future_models_are_discovered_not_hard_coded() {
        let raw = "gemini-5-titan-xhigh  Gemini 5 Titan (XHigh)\n\
                   gemini-5-titan-low  Gemini 5 Titan Low\n\
                   mystery-model-9  Mystery Model 9\n\
                   gemini-6-halo  Gemini 6 Halo\n\
                   MESA_HARNESS_OK\n";
        let models = parse_agy_models_output(raw);
        assert_eq!(models.len(), 4);
        assert_eq!(models[2].slug, "mystery-model-9");
        let groups = group_harness_models(&models);
        assert_eq!(groups.len(), 3);
        let titan = group(&groups, "gemini-5-titan");
        assert_eq!(titan.display_name, "Gemini 5 Titan");
        assert_eq!(levels(titan), vec!["low", "xhigh"]);
        let halo = group(&groups, "gemini-6-halo");
        assert_eq!(halo.display_name, "Gemini 6 Halo");
        assert_eq!(halo.variants[0].level, "");
        assert_eq!(group(&groups, "mystery-model-9").variants[0].level, "");
    }

    #[test]
    fn resolves_the_closest_supported_thinking_level() {
        let models = parse_agy_models_output(AGY_MODELS_FIXTURE);
        let groups = group_harness_models(&models);
        let carbon = group(&groups, "gemini-4-carbon");
        assert_eq!(
            resolve_grouped_slug(carbon, "xhigh"),
            "gemini-4-carbon-high"
        );
        assert_eq!(
            resolve_grouped_slug(carbon, "medium"),
            "gemini-4-carbon-medium"
        );
        assert_eq!(resolve_grouped_slug(carbon, "low"), "gemini-4-carbon-low");
        assert_eq!(resolve_grouped_slug(carbon, "bogus"), "gemini-4-carbon-low");
        assert_eq!(
            resolve_grouped_slug(group(&groups, "gemini-4-neon"), "xhigh"),
            "gemini-4-neon-xhigh"
        );
    }

    #[test]
    fn dsh_settings_models_parse_scalars_lists_and_json() {
        let yaml = "# comment\n\
                    model: deepseek-v4-pro\n\
                    models:\n\
                      - deepseek-v4-flash\n\
                      - id: deepseek-r2\n\
                      - deepseek-r2\n\
                    theme: dark\n";
        let models = parse_dsh_settings_models(yaml);
        let slugs: Vec<&str> = models.iter().map(|model| model.slug.as_str()).collect();
        assert_eq!(
            slugs,
            vec!["deepseek-v4-pro", "deepseek-v4-flash", "deepseek-r2"]
        );
        let json = "{\"model\": \"deepseek-v4-flash\", \"theme\": \"dark\"}";
        let models = parse_dsh_settings_models(json);
        assert_eq!(models.len(), 1);
        assert_eq!(models[0].slug, "deepseek-v4-flash");
        assert!(parse_dsh_settings_models("theme: dark\n").is_empty());
        let defaults = default_dsh_models();
        assert_eq!(defaults[0].slug, "deepseek-v4-pro");
        assert_eq!(defaults[1].slug, "deepseek-v4-flash");
    }

    #[test]
    fn dsh_models_at_falls_back_to_the_shipped_defaults() {
        let dir = tempfile::tempdir().unwrap();
        let models = dsh_models_at(dir.path());
        assert_eq!(models.len(), 2);
        let settings = dir.path().join("root/.dsh/settings.yaml");
        std::fs::create_dir_all(settings.parent().unwrap()).unwrap();
        std::fs::write(&settings, "models:\n  - deepseek-r2\n").unwrap();
        let models = dsh_models_at(dir.path());
        let slugs: Vec<&str> = models.iter().map(|model| model.slug.as_str()).collect();
        assert_eq!(
            slugs,
            vec!["deepseek-r2", "deepseek-v4-pro", "deepseek-v4-flash"]
        );
    }

    #[test]
    fn formats_friendly_labels_for_the_header_pill() {
        let models = parse_agy_models_output(AGY_MODELS_FIXTURE);
        assert_eq!(format_harness_model_label(&models, "default"), "Default");
        assert_eq!(
            format_harness_model_label(&models, "gemini-4-neon-xhigh"),
            "Gemini 4 Neon · XHigh"
        );
        assert_eq!(
            format_harness_model_label(&models, "claude-sonnet-5-5-medium"),
            "Claude Sonnet 5.5 · Medium"
        );
        assert_eq!(
            format_harness_model_label(&models, "gemini-pro-orchestrator"),
            "Orchestrator (Carbon)"
        );
        assert_eq!(
            format_harness_model_label(&models, "gemini-pro-orchestrator-argon"),
            "Orchestrator (Argon)"
        );
        assert_eq!(
            format_harness_model_label(&models, "unknown-slug"),
            "unknown-slug"
        );
    }
}

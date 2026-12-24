//! Permission-mode mapping from Mesa's canonical modes to each hosted CLI.
//!
//! Mesa speaks three modes (`plan`, `accept-edits`, `auto`); every harness
//! spells them differently, so this module is the single translation table
//! for the argv builders in [`super::run`]. The Orchestrator **Read-only**
//! safety switch (`SectionedSettings::read_only`) overrides the selected
//! mode: with `read_only` set, every harness receives its plan-equivalent
//! flag and nothing else.
//!
//! `dsh` takes its policy as a `--permission-mode <policy>` flag pair;
//! [`dsh_permission_args`] exposes the bare policy name for callers that
//! wrap it differently.

use mesa_proto::HarnessId;

/// Canonical Mesa permission mode, independent of any harness spelling.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PermMode {
    /// Inspect only; the harness must not modify files.
    Plan,
    /// Apply edits in the workspace, but ask before anything wider.
    AcceptEdits,
    /// Run without asking (each harness's least restrictive spelling).
    Auto,
}

impl PermMode {
    /// Parse any harness spelling of a Mesa mode.
    ///
    /// Accepts the `agy` spellings (`plan`, `accept-edits`, `auto`), the
    /// Claude spellings (`plan`, `acceptEdits`, `bypassPermissions`) and the
    /// `dsh` policy names (`read-only`, `workspace-write`,
    /// `danger-full-access`). Blank or unknown input returns `None`, which
    /// callers treat as "CLI default" (no flag), matching the historical
    /// behaviour of the argv builders.
    pub fn from_mode_str(mode: &str) -> Option<Self> {
        match mode.trim() {
            "plan" | "read-only" => Some(Self::Plan),
            "accept-edits" | "acceptEdits" | "workspace-write" => Some(Self::AcceptEdits),
            "auto" | "bypassPermissions" | "danger-full-access" => Some(Self::Auto),
            _ => None,
        }
    }

    /// Canonical Mesa spelling (`agy` dialect), for persistence and display.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Plan => "plan",
            Self::AcceptEdits => "accept-edits",
            Self::Auto => "auto",
        }
    }
}

/// The mode a harness actually runs under: Read-only always wins.
fn effective_mode(mode: PermMode, read_only: bool) -> PermMode {
    if read_only {
        PermMode::Plan
    } else {
        mode
    }
}

/// Effective mode string-or-default for a run: `read_only` always wins,
/// otherwise the parsed mode, else CLI default (`None` → interactive stdio
/// for Claude, never bypass).
pub fn effective_perm_mode(mode: &str, read_only: bool) -> Option<PermMode> {
    if read_only {
        Some(PermMode::Plan)
    } else {
        PermMode::from_mode_str(mode)
    }
}

/// CLI flags selecting `mode` on harness `id`.
///
/// `read_only` overrides `mode` entirely: `agy` gets `--mode=plan` and
/// Claude gets `--permission-mode plan` no matter what was selected. For
/// `agy`, `auto` keeps the verified PRoot spelling
/// `--dangerously-skip-permissions` (inside PRoot `--mode=auto` silently
/// falls back to the default); see [`super::spec::agy_mode_flag`], whose
/// table this must stay in sync with.
pub fn permission_args(id: HarnessId, mode: PermMode, read_only: bool) -> Vec<String> {
    let mode = effective_mode(mode, read_only);
    match id {
        HarnessId::Agy => match mode {
            PermMode::Plan => vec!["--mode=plan".to_owned()],
            PermMode::AcceptEdits => vec!["--mode=accept-edits".to_owned()],
            PermMode::Auto => vec!["--dangerously-skip-permissions".to_owned()],
        },
        HarnessId::Claude => match mode {
            PermMode::Plan => claude_permission_args("plan"),
            PermMode::AcceptEdits => claude_permission_args("acceptEdits"),
            PermMode::Auto => claude_permission_args("bypassPermissions"),
        },
        HarnessId::Deepseek => {
            let mut args = vec!["--permission-mode".to_owned()];
            args.extend(dsh_permission_args(mode, false));
            args
        }
        // Its mode goes with each thread, not as an argument.
        HarnessId::Codex => Vec::new(),
    }
}

fn claude_permission_args(mode: &'static str) -> Vec<String> {
    vec!["--permission-mode".to_owned(), mode.to_owned()]
}

/// `dsh` permission policy for `mode`; Read-only overrides it to `read-only`.
///
/// Returns the bare policy name (`read-only` / `workspace-write` /
/// `danger-full-access`); [`permission_args`] wraps it for the `dsh` argv.
pub fn dsh_permission_args(mode: PermMode, read_only: bool) -> Vec<String> {
    let policy = match effective_mode(mode, read_only) {
        PermMode::Plan => "read-only",
        PermMode::AcceptEdits => "workspace-write",
        PermMode::Auto => "danger-full-access",
    };
    vec![policy.to_owned()]
}

#[cfg(test)]
mod tests {
    use mesa_proto::HarnessId;

    use super::{dsh_permission_args, permission_args, PermMode};

    #[test]
    fn agy_permission_args_map_every_mode() {
        let cases = [
            (PermMode::Plan, vec!["--mode=plan"]),
            (PermMode::AcceptEdits, vec!["--mode=accept-edits"]),
            (PermMode::Auto, vec!["--dangerously-skip-permissions"]),
        ];
        for (mode, expected) in cases {
            assert_eq!(
                permission_args(HarnessId::Agy, mode, false),
                expected,
                "{mode:?}"
            );
        }
    }

    #[test]
    fn claude_permission_args_map_every_mode() {
        let cases = [
            (PermMode::Plan, vec!["--permission-mode", "plan"]),
            (
                PermMode::AcceptEdits,
                vec!["--permission-mode", "acceptEdits"],
            ),
            (
                PermMode::Auto,
                vec!["--permission-mode", "bypassPermissions"],
            ),
        ];
        for (mode, expected) in cases {
            assert_eq!(
                permission_args(HarnessId::Claude, mode, false),
                expected,
                "{mode:?}"
            );
        }
    }

    #[test]
    fn deepseek_permission_args_wrap_the_policy_flag() {
        let cases = [
            (PermMode::Plan, vec!["--permission-mode", "read-only"]),
            (
                PermMode::AcceptEdits,
                vec!["--permission-mode", "workspace-write"],
            ),
            (
                PermMode::Auto,
                vec!["--permission-mode", "danger-full-access"],
            ),
        ];
        for (mode, expected) in cases {
            assert_eq!(
                permission_args(HarnessId::Deepseek, mode, false),
                expected,
                "{mode:?}"
            );
        }
    }

    #[test]
    fn dsh_permission_args_map_every_mode() {
        let cases = [
            (PermMode::Plan, vec!["read-only"]),
            (PermMode::AcceptEdits, vec!["workspace-write"]),
            (PermMode::Auto, vec!["danger-full-access"]),
        ];
        for (mode, expected) in cases {
            assert_eq!(dsh_permission_args(mode, false), expected, "{mode:?}");
        }
    }

    #[test]
    fn read_only_overrides_every_mode_for_every_harness() {
        for mode in [PermMode::Plan, PermMode::AcceptEdits, PermMode::Auto] {
            assert_eq!(
                permission_args(HarnessId::Agy, mode, true),
                ["--mode=plan"],
                "agy {mode:?}"
            );
            assert_eq!(
                permission_args(HarnessId::Claude, mode, true),
                ["--permission-mode", "plan"],
                "claude {mode:?}"
            );
            assert_eq!(
                permission_args(HarnessId::Deepseek, mode, true),
                ["--permission-mode", "read-only"],
                "deepseek {mode:?}"
            );
            assert_eq!(
                dsh_permission_args(mode, true),
                ["read-only"],
                "dsh {mode:?}"
            );
        }
    }

    #[test]
    fn mode_parsing_accepts_every_harness_spelling() {
        let cases = [
            ("plan", PermMode::Plan),
            ("read-only", PermMode::Plan),
            ("accept-edits", PermMode::AcceptEdits),
            ("acceptEdits", PermMode::AcceptEdits),
            ("workspace-write", PermMode::AcceptEdits),
            ("auto", PermMode::Auto),
            ("bypassPermissions", PermMode::Auto),
            ("danger-full-access", PermMode::Auto),
            (" accept-edits ", PermMode::AcceptEdits),
        ];
        for (spelling, expected) in cases {
            assert_eq!(
                PermMode::from_mode_str(spelling),
                Some(expected),
                "{spelling:?}"
            );
            assert_eq!(PermMode::from_mode_str(expected.as_str()), Some(expected));
        }
        for unknown in ["", " ", "--verbose", "--approval-mode", "yolo"] {
            assert_eq!(PermMode::from_mode_str(unknown), None, "{unknown:?}");
        }
    }
}

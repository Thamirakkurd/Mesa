//! GitHub credentials for PRoot guest processes, injected via environment.
//!
//! When a GitHub token exists in the AndroidKeyStore vault, every guest
//! process receives `GH_TOKEN`/`GITHUB_TOKEN` plus a `GIT_ASKPASS` helper
//! that reads the token from the environment at prompt time. The token is
//! never written to `.git/config`, a guest file, SQLite or a log line: the
//! askpass script below contains no credential material.

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

/// Guest path of the generated `GIT_ASKPASS` helper.
pub const GUEST_ASKPASS_PATH: &str = "/usr/local/bin/mesa-git-askpass";

/// `GIT_ASKPASS` helper: answers credential prompts from the environment.
///
/// Git asks the username first, then the password; the token travels only
/// as `$GITHUB_TOKEN` in the child environment, never in this file.
pub const ASKPASS_SCRIPT: &str = concat!(
    "#!/bin/sh\n",
    "case \"$1\" in *Username*) echo x-access-token;; *) echo \"$GITHUB_TOKEN\";; esac\n"
);

/// Environment entries for one guest process, given the vault token.
///
/// A non-empty token yields `GH_TOKEN`, `GITHUB_TOKEN`,
/// `GIT_TERMINAL_PROMPT=0` and `GIT_ASKPASS`; without a token only
/// `GIT_TERMINAL_PROMPT=0` is set so git fails fast instead of hanging on
/// a credential prompt nobody can answer.
pub fn github_env(token: Option<&str>) -> Vec<(String, String)> {
    let token = token.map(str::trim).filter(|value| !value.is_empty());
    let Some(token) = token else {
        return vec![("GIT_TERMINAL_PROMPT".to_owned(), "0".to_owned())];
    };
    vec![
        ("GH_TOKEN".to_owned(), token.to_owned()),
        ("GITHUB_TOKEN".to_owned(), token.to_owned()),
        ("GIT_TERMINAL_PROMPT".to_owned(), "0".to_owned()),
        ("GIT_ASKPASS".to_owned(), GUEST_ASKPASS_PATH.to_owned()),
    ]
}

/// Write `<rootfs>/usr/local/bin/mesa-git-askpass` (`0755`) when its content
/// differs from [`ASKPASS_SCRIPT`], mirroring `pilot::bridge::ensure_guest_bridge`.
pub fn ensure_askpass(rootfs: &Path) -> Result<PathBuf, String> {
    let bin_dir = rootfs.join("usr/local/bin");
    std::fs::create_dir_all(&bin_dir)
        .map_err(|err| format!("cannot create {}: {err}", bin_dir.display()))?;
    let path = bin_dir.join("mesa-git-askpass");
    let current = std::fs::read_to_string(&path).ok();
    if current.as_deref() != Some(ASKPASS_SCRIPT) {
        std::fs::write(&path, ASKPASS_SCRIPT)
            .map_err(|err| format!("cannot write {}: {err}", path.display()))?;
    }
    let mut permissions = std::fs::metadata(&path)
        .map_err(|err| format!("missing {}: {err}", path.display()))?
        .permissions();
    permissions.set_mode(0o755);
    std::fs::set_permissions(&path, permissions)
        .map_err(|err| format!("cannot chmod {}: {err}", path.display()))?;
    Ok(path)
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt;

    use super::{ensure_askpass, github_env, ASKPASS_SCRIPT, GUEST_ASKPASS_PATH};

    #[test]
    fn github_env_without_a_token_only_disables_terminal_prompts() {
        let prompt_only = vec![("GIT_TERMINAL_PROMPT".to_owned(), "0".to_owned())];
        assert_eq!(github_env(None), prompt_only);
        assert_eq!(github_env(Some("")), prompt_only);
        assert_eq!(github_env(Some("   ")), prompt_only);
    }

    #[test]
    fn github_env_with_a_token_injects_both_spellings_and_the_askpass() {
        let env = github_env(Some("ghp_example"));
        assert_eq!(
            env,
            vec![
                ("GH_TOKEN".to_owned(), "ghp_example".to_owned()),
                ("GITHUB_TOKEN".to_owned(), "ghp_example".to_owned()),
                ("GIT_TERMINAL_PROMPT".to_owned(), "0".to_owned()),
                ("GIT_ASKPASS".to_owned(), GUEST_ASKPASS_PATH.to_owned()),
            ]
        );
        // Surrounding whitespace from the vault is trimmed before injection.
        assert_eq!(github_env(Some("  ghp_example  ")), env);
    }

    #[test]
    fn askpass_script_reads_the_token_from_the_environment_only() {
        assert!(ASKPASS_SCRIPT.starts_with("#!/bin/sh\n"));
        assert!(ASKPASS_SCRIPT.contains("*Username*) echo x-access-token"));
        assert!(ASKPASS_SCRIPT.contains("echo \"$GITHUB_TOKEN\""));
        // No credential value is ever baked into the helper script.
        assert!(!ASKPASS_SCRIPT.contains("ghp_"));
    }

    #[test]
    fn ensure_askpass_writes_an_executable_helper_only_when_stale() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = ensure_askpass(dir.path()).expect("askpass");
        assert_eq!(path, dir.path().join("usr/local/bin/mesa-git-askpass"));
        assert_eq!(
            std::fs::read_to_string(&path).expect("script"),
            ASKPASS_SCRIPT
        );
        let mode = std::fs::metadata(&path)
            .expect("metadata")
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o755);
        // A tampered helper is rewritten on the next ensure.
        std::fs::write(&path, "tampered").expect("tamper");
        ensure_askpass(dir.path()).expect("askpass again");
        assert_eq!(
            std::fs::read_to_string(&path).expect("script"),
            ASKPASS_SCRIPT
        );
    }
}

//! Guest git execution through the configured vroot launcher.
//!
//! The PAT is injected only through `GIT_CONFIG_*` environment variables of a
//! short-lived child process. It is never written to `.git/config`, SQLite, a
//! frame, a log line or shell history.

use std::path::Path;

use mesa_proto::{GitOp, GitResult};

use super::auth_env::github_env;
use super::parse::{error_detail, read_guest_output};
use crate::shell::{build_exec_plan, LaunchOptions, ShellLauncher};
use crate::util::shell::shell_quote;

/// Derive a project name from a clone URL.
///
/// Handles `https://host/owner/repo(.git)`, trailing slashes, query strings and
/// the scp-like `git@host:owner/repo.git` form. Returns `repo` when no usable
/// segment is present.
pub fn repo_name_from_url(url: &str) -> String {
    let without_query = url.split('?').next().unwrap_or("");
    let trimmed = without_query.trim().trim_end_matches('/');
    let stripped = trimmed.strip_suffix(".git").unwrap_or(trimmed);
    let segment = stripped.rsplit('/').next().unwrap_or("");
    let segment = segment.rsplit(':').next().unwrap_or(segment);
    let name: String = segment
        .chars()
        .filter(|ch| !matches!(ch, '/' | '\\' | ' '))
        .collect();
    if name.is_empty() {
        "repo".to_owned()
    } else {
        name
    }
}

/// Render one git invocation, keeping user-supplied strings quoted.
fn git_argv(op: &GitOp) -> String {
    match op {
        GitOp::Status => "git status --short --branch".to_owned(),
        GitOp::Log => "git log --oneline -20".to_owned(),
        GitOp::Fetch => "git fetch --prune".to_owned(),
        GitOp::Pull => "git pull --ff-only".to_owned(),
        GitOp::Push => "git push".to_owned(),
        GitOp::Commit { message } => format!("git commit -am {}", shell_quote(message)),
        // Full clone: complete history and the repository's current branch.
        // Cloned beside Mesa's hidden `.mesa/` folder (attachments may
        // already live there), so the target never has to be empty.
        // Pin `core.hooksPath=/dev/null` on both `clone` and `reset` so a
        // remote's config or hooks can never execute during initial checkout.
        GitOp::Clone { url } => format!(
            "if [ -d .git ]; then echo 'Already a Git repository.' >&2; exit 1; fi; \
             rm -rf .mesa-clone && git -c core.hooksPath=/dev/null clone --no-checkout -- {} \
             .mesa-clone && mv .mesa-clone/.git .git && rm -rf .mesa-clone && \
             git -c core.hooksPath=/dev/null reset -q --hard",
            shell_quote(url)
        ),
        // Existing files become the first commit so worktrees see them;
        // Mesa's own `.mesa/` folder never does.
        GitOp::Init => "[ -d .git ] || { git init -q -b main && \
             printf '.mesa/\\n' >> .git/info/exclude && git add -A && \
             git commit -q --allow-empty -m 'Initial commit'; }"
            .to_owned(),
        GitOp::CommitAll { message } => {
            format!("git add -A && git commit -m {}", shell_quote(message))
        }
        GitOp::CommitPush { message } => format!(
            "git add -A && git commit -m {} && git push -u origin HEAD",
            shell_quote(message)
        ),
        GitOp::Tag { name, message } => format!(
            "git tag -a -m {message} {name} && git push origin {tag_ref}",
            message = shell_quote(message),
            name = shell_quote(name),
            tag_ref = shell_quote(&format!("refs/tags/{name}")),
        ),
        GitOp::Tags => "git tag --sort=-v:refname | head -5; echo '--'; \
             if t=$(git describe --tags --abbrev=0 2>/dev/null); then \
             git log --oneline \"$t..HEAD\" | head -40; else git log --oneline -40; fi"
            .to_owned(),
    }
}

/// Whether `name` is a tag name Mesa will pass to git: letters, digits and
/// `. _ - /`, starting with a letter or digit, at most 64 characters.
pub fn valid_tag_name(name: &str) -> bool {
    let mut chars = name.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    name.len() <= 64
        && first.is_ascii_alphanumeric()
        && chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-' | '/'))
        && !name.contains("..")
        && !name.ends_with('/')
        && !name.ends_with(".lock")
}

/// Arguments appended to the shell exec plan so the guest shell runs `script`.
fn shell_args(script: &str) -> [&str; 2] {
    ["-c", script]
}

/// Build a script whose final line reports the real git exit code in-band.
fn script_for(op: &GitOp) -> String {
    format!(
        "set +e\n{ENSURE_GIT}\n{}\ncode=$?\nprintf '\\n@@MESA_EXIT %d\\n' \"$code\"\n",
        git_argv(op)
    )
}

/// Installs git first when the guest has none (an earlier toolchain install
/// can fail part-way), so a git action never dies on "command not found".
const ENSURE_GIT: &str = "command -v git >/dev/null 2>&1 || { export DEBIAN_FRONTEND=noninteractive; \
apt-get -o DPkg::Lock::Timeout=60 update -qq >/dev/null 2>&1; \
apt-get -o DPkg::Lock::Timeout=60 install -y -qq --no-install-recommends git ca-certificates >/dev/null 2>&1; }";

/// Minimal RFC 4648 base64 encoder for a GitHub basic-auth header.
fn basic_header(pat: &str) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let raw = format!("x-access-token:{pat}").into_bytes();
    let mut out = String::with_capacity(raw.len().div_ceil(3) * 4);
    for chunk in raw.chunks(3) {
        let first = chunk[0] as u32;
        let second = chunk.get(1).copied().unwrap_or(0) as u32;
        let third = chunk.get(2).copied().unwrap_or(0) as u32;
        let value = (first << 16) | (second << 8) | third;
        out.push(TABLE[((value >> 18) & 63) as usize] as char);
        out.push(TABLE[((value >> 12) & 63) as usize] as char);
        out.push(if chunk.len() > 1 {
            TABLE[((value >> 6) & 63) as usize] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            TABLE[(value & 63) as usize] as char
        } else {
            '='
        });
    }
    out
}

/// `GIT_CONFIG_VALUE_0` payload for one child process, if a PAT is set.
///
/// This env value is the only place the token travels: the rendered shell
/// script (and therefore `.git/config`, written by git from the script's
/// clone URL) never contains the token or its base64 form.
fn git_auth_env_value(token: &str) -> Option<String> {
    let token = token.trim();
    if token.is_empty() {
        return None;
    }
    Some(format!("AUTHORIZATION: basic {}", basic_header(token)))
}

/// Whether this op talks to a remote and therefore needs the PAT.
///
/// Local-only ops (status, log, commit, init, tag listing) never get the
/// token: a hook or a malicious config in the checkout would otherwise be
/// able to read it out of the environment.
fn needs_network_auth(op: &GitOp) -> bool {
    matches!(
        op,
        GitOp::Fetch
            | GitOp::Pull
            | GitOp::Push
            | GitOp::Clone { .. }
            | GitOp::CommitPush { .. }
            | GitOp::Tag { .. }
    )
}

/// Keep git output bounded before it reaches a frame.
fn shorten(text: &str) -> String {
    let collapsed = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.chars().count() <= 600 {
        return collapsed;
    }
    let cut = collapsed
        .char_indices()
        .nth(600)
        .map(|(index, _)| index)
        .unwrap_or(collapsed.len());
    format!("{}…", &collapsed[..cut])
}

/// Bound git output while keeping line breaks for readable status/log frames.
fn shorten_lines(text: &str) -> String {
    const LIMIT: usize = 4000;
    if text.chars().count() <= LIMIT {
        return text.to_owned();
    }
    let cut = text
        .char_indices()
        .nth(LIMIT)
        .map(|(index, _)| index)
        .unwrap_or(text.len());
    format!("{}…", &text[..cut])
}

/// Run one git operation in the guest and decode its in-band exit code.
pub fn run_git(
    launcher: &ShellLauncher,
    workspace: &Path,
    project_root: Option<&str>,
    op: GitOp,
    pat: Option<&str>,
) -> Result<GitResult, String> {
    let op_name = op.name().to_owned();
    let guest_cwd = match project_root {
        Some(root) => format!("/workspace/{root}"),
        None => "/workspace".to_owned(),
    };
    // The PAT only ever reaches a child that must talk to the network.
    let network = needs_network_auth(&op);
    let auth_pat = pat.filter(|_| network);
    let options = LaunchOptions {
        cols: 80,
        rows: 24,
        workspace: Some(workspace.to_path_buf()),
        guest_cwd: Some(guest_cwd),
        exec: None,
        extra_env: github_env(auth_pat),
    };
    let plan = build_exec_plan(launcher, &options).map_err(|err| err.to_string())?;
    let script = script_for(&op);
    let mut command = plan.into_std_command(&shell_args(&script));
    command.env("GIT_TERMINAL_PROMPT", "0");
    command.env("GIT_AUTHOR_NAME", "Mesa");
    command.env("GIT_AUTHOR_EMAIL", "mesa@localhost");
    command.env("GIT_COMMITTER_NAME", "Mesa");
    command.env("GIT_COMMITTER_EMAIL", "mesa@localhost");
    if let Some(value) = auth_pat.and_then(git_auth_env_value) {
        command.env("GIT_CONFIG_COUNT", "1");
        command.env("GIT_CONFIG_KEY_0", "http.https://github.com/.extraHeader");
        command.env("GIT_CONFIG_VALUE_0", value);
    }
    let output = command.output().map_err(|err| err.to_string())?;
    let (clean, code) = read_guest_output(&output.stdout, &output.stderr);
    let ok = code == Some(0);
    let text = if ok {
        shorten_lines(&clean)
    } else {
        shorten(&error_detail(&clean).unwrap_or_else(|| clean.clone()))
    };
    let text = redact_secrets(text, pat);
    Ok(GitResult {
        op: op_name,
        ok,
        output: text,
        has_pat: pat.is_some_and(|value| !value.is_empty()),
    })
}

/// Redact a git result's message: the raw PAT and the base64 `AUTHORIZATION`
/// header git puts in `http.extraHeader` must both disappear.
fn redact_secrets(text: String, pat: Option<&str>) -> String {
    match pat.filter(|value| !value.is_empty()) {
        Some(token) => {
            let mut text = text.replace(token, "***");
            let header = basic_header(token);
            if !header.is_empty() {
                text = text.replace(&header, "***");
            }
            text
        }
        None => text,
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use mesa_proto::GitOp;

    use super::{
        basic_header, git_argv, git_auth_env_value, needs_network_auth, redact_secrets,
        repo_name_from_url, script_for, shell_args, valid_tag_name, ENSURE_GIT,
    };
    use crate::util::shell::shell_quote;

    #[test]
    fn piped_git_status_and_release_notes_have_no_shell_diagnostics() {
        use std::fs;
        use std::os::unix::fs::PermissionsExt;

        let tmp = tempfile::tempdir().unwrap();
        let rootfs = tmp.path().join("ubuntu");
        let workspace = tmp.path().join("workspace");
        let repo = workspace.join("project");
        fs::create_dir_all(rootfs.join("usr/bin")).unwrap();
        fs::create_dir_all(&repo).unwrap();
        std::os::unix::fs::symlink("/bin/bash", rootfs.join("usr/bin/bash")).unwrap();

        // Forward the exact guest shell arguments to Bash with pipes and no PTY.
        let vroot = tmp.path().join("vroot");
        fs::write(
            &vroot,
            r#"#!/bin/sh
set -e
HOME=$(dirname "$0")
export HOME XDG_CONFIG_HOME="$HOME/.config"
cd "$HOME/workspace/project"
while [ "$#" -gt 0 ] && [ "$1" != /bin/bash ]; do shift; done
[ "$1" = /bin/bash ]
exec "$@"
"#,
        )
        .unwrap();
        fs::set_permissions(&vroot, fs::Permissions::from_mode(0o755)).unwrap();
        let launcher = super::ShellLauncher::Vroot { vroot, rootfs };
        let git = |op| {
            let result = super::run_git(&launcher, &workspace, Some("project"), op, None).unwrap();
            assert!(result.ok, "{}", result.output);
            result.output
        };
        git(GitOp::Init);
        assert_eq!(git(GitOp::Status), "## main");
        let tags = git(GitOp::Tags);
        assert_eq!(tags.lines().count(), 2, "{tags}");
        assert!(
            tags.starts_with("--\n") && tags.ends_with(" Initial commit"),
            "{tags}"
        );
    }

    #[test]
    fn user_strings_are_shell_quoted() {
        assert_eq!(shell_quote("a'b"), "'a'\\''b'");
        assert_eq!(
            git_argv(&GitOp::Commit {
                message: "hi there".into(),
            }),
            "git commit -am 'hi there'"
        );
        assert_eq!(
            git_argv(&GitOp::Clone {
                url: "https://x/y".into(),
            }),
            "if [ -d .git ]; then echo 'Already a Git repository.' >&2; exit 1; fi; \
             rm -rf .mesa-clone && git -c core.hooksPath=/dev/null clone --no-checkout -- \
             'https://x/y' .mesa-clone && mv .mesa-clone/.git .git && rm -rf .mesa-clone && \
             git -c core.hooksPath=/dev/null reset -q --hard"
        );
        assert_eq!(
            git_argv(&GitOp::CommitAll {
                message: "it's".into(),
            }),
            "git add -A && git commit -m 'it'\\''s'"
        );
        assert_eq!(
            git_argv(&GitOp::Tag {
                name: "v1.2.3".into(),
                message: "Release".into(),
            }),
            "git tag -a -m 'Release' 'v1.2.3' && git push origin 'refs/tags/v1.2.3'"
        );
        assert!(script_for(&GitOp::Status).ends_with("@@MESA_EXIT %d\\n' \"$code\"\n"));
    }

    #[test]
    fn only_network_ops_receive_the_pat() {
        // Local-only ops must never see the token in their environment.
        for op in [
            GitOp::Status,
            GitOp::Log,
            GitOp::Commit {
                message: "m".into(),
            },
            GitOp::CommitAll {
                message: "m".into(),
            },
            GitOp::Init,
            GitOp::Tags,
        ] {
            assert!(!needs_network_auth(&op), "{:?}", op.name());
        }
        for op in [
            GitOp::Fetch,
            GitOp::Pull,
            GitOp::Push,
            GitOp::Clone {
                url: "https://x/y".into(),
            },
            GitOp::CommitPush {
                message: "m".into(),
            },
            GitOp::Tag {
                name: "v1".into(),
                message: "m".into(),
            },
        ] {
            assert!(needs_network_auth(&op), "{:?}", op.name());
        }
    }

    #[test]
    fn tag_names_are_validated() {
        assert!(valid_tag_name("v5.3.0"));
        assert!(valid_tag_name("release/1_2"));
        assert!(!valid_tag_name(""));
        assert!(!valid_tag_name("-v1"));
        assert!(!valid_tag_name("v1 2"));
        assert!(!valid_tag_name("a..b"));
        assert!(!valid_tag_name("v1; rm -rf"));
    }

    #[test]
    fn clone_script_is_full_and_never_contains_the_token() {
        let token = "ghp_SENTINELTOKEN123";
        let op = GitOp::Clone {
            url: "https://github.com/owner/repo.git".to_owned(),
        };
        let script = script_for(&op);
        // Exact rendering: interpolating the credential (or its base64
        // form) into the script template would break this equality, which
        // is what keeps the token out of shell history and `.git/config`.
        assert_eq!(
            script,
            format!(
                "set +e\n{ENSURE_GIT}\n\
                 if [ -d .git ]; then echo 'Already a Git repository.' >&2; exit 1; fi; \
                 rm -rf .mesa-clone && git -c core.hooksPath=/dev/null clone --no-checkout -- \
                 'https://github.com/owner/repo.git' .mesa-clone && mv .mesa-clone/.git .git && \
                 rm -rf .mesa-clone && git -c core.hooksPath=/dev/null reset -q --hard\n\
                 code=$?\nprintf '\\n@@MESA_EXIT %d\\n' \"$code\"\n"
            )
        );
        assert!(script.contains("git -c core.hooksPath=/dev/null clone"));
        assert!(script.contains("git -c core.hooksPath=/dev/null reset"));
        assert_eq!(shell_args(&script), ["-c", script.as_str()]);
        assert!(!script.contains(token));
        assert!(!script.contains(&basic_header(token)));
        assert!(!script.contains("@github.com"));
        assert!(!script.contains("--depth"));
        // The only credential channel is the child-process env value.
        let env_value = git_auth_env_value(token).expect("env value");
        assert!(env_value.contains(&basic_header(token)));
        assert!(!env_value.contains(token));
        assert_eq!(git_auth_env_value("  "), None);
        assert_eq!(git_auth_env_value(""), None);
    }

    #[test]
    fn clone_urls_yield_project_names() {
        assert_eq!(
            repo_name_from_url("https://github.com/owner/repo.git"),
            "repo"
        );
        assert_eq!(repo_name_from_url("https://github.com/owner/repo/"), "repo");
        assert_eq!(
            repo_name_from_url("https://github.com/owner/repo?ref=main"),
            "repo"
        );
        assert_eq!(repo_name_from_url("git@github.com:owner/repo.git"), "repo");
        assert_eq!(repo_name_from_url(""), "repo");
    }

    #[test]
    fn redaction_strips_both_the_pat_and_its_basic_header() {
        let token = "ghp_SENTINELTOKEN123";
        let header = basic_header(token);
        let raw = format!("fatal: bad auth for {token} (header {header})");
        let cleaned = redact_secrets(raw, Some(token));
        assert!(!cleaned.contains(token), "{cleaned}");
        assert!(!cleaned.contains(&header), "{cleaned}");
        assert_eq!(redact_secrets("plain".to_owned(), None), "plain");
    }

    #[test]
    fn basic_header_matches_rfc4648() {
        assert_eq!(basic_header("t"), "eC1hY2Nlc3MtdG9rZW46dA==");
        assert_eq!(basic_header("ghp_abc"), "eC1hY2Nlc3MtdG9rZW46Z2hwX2FiYw==");
        assert_eq!(PathBuf::from("/workspace").to_str(), Some("/workspace"));
    }
}

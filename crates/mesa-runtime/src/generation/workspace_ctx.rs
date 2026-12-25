//! Workspace system context for direct API-provider turns.
//!
//! API models (Anthropic, OpenAI-compatible, Gemini, OpenCode Go) run outside
//! the PRoot guest and cannot see the project filesystem, so inside a cloned
//! repo they used to reply that no repository was attached. Whenever a real
//! project is active, [`collect_workspace_context`] snapshots its git state
//! through the existing shell launcher and [`render_workspace_block`] renders
//! a concise system block that `gen_ops` prepends to every API turn
//! (Anthropic `system`, OpenAI system message, Gemini `systemInstruction`).
//! Outside a project (`General`) no block is ever produced.

use std::path::Path;

use mesa_proto::ProjectSummary;

use crate::git::strip_exit_marker;
use crate::shell::{build_exec_plan, LaunchOptions, ShellLauncher};
use crate::util::process::output_within;
use crate::util::shell::shell_quote;

/// The question waits for this, so it goes on without the details when Ubuntu is stuck.
const GUEST_LIMIT: std::time::Duration = std::time::Duration::from_secs(8);

/// `git status --short` lines kept in the rendered block.
const MAX_STATUS_LINES: usize = 40;
/// Top-level entries kept in the rendered block.
const MAX_TOP_LEVEL: usize = 60;

const REMOTE_MARKER: &str = "@@MESA_REMOTE";
const BRANCH_MARKER: &str = "@@MESA_BRANCH";
const STATUS_MARKER: &str = "@@MESA_STATUS";
const TOP_MARKER: &str = "@@MESA_TOP";

/// Non-secret snapshot of the active project, taken before one API turn.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkspaceContext {
    /// Display name of the project (for example `KML-creator`).
    pub project: String,
    /// Guest working directory, always `/workspace/<root_path>`.
    pub cwd: String,
    /// `origin` URL from `git remote get-url origin`, or the stored remote.
    pub remote: String,
    /// Current branch from `git rev-parse --abbrev-ref HEAD`, or the default.
    pub branch: String,
    /// Raw `git status --short` lines; bounding happens at render time.
    pub status_short: Vec<String>,
    /// `ls -1A` entries of the project root; bounding happens at render time.
    pub top_level: Vec<String>,
}

/// Render the concise system block prepended to one API turn.
///
/// Status lines are capped at [`MAX_STATUS_LINES`] and top-level entries at
/// [`MAX_TOP_LEVEL`]; either cap is followed by an `… N more` marker so the
/// model knows the snapshot was truncated instead of complete. When the
/// `mesa-pilot` server is enabled or a GitHub token is connected, the
/// deterministic [`PILOT_CONTRACT`](crate::pilot::ci_tools::PILOT_CONTRACT)
/// is appended after the snapshot so API models follow the same closed-loop
/// CI workflow as harness agents.
pub fn render_workspace_block(
    ctx: &WorkspaceContext,
    pilot_enabled: bool,
    github_connected: bool,
) -> String {
    let mut out = String::from(concat!(
        "You are working inside the Mesa project workspace attached to this chat. ",
        "The working directory below is a real repository on this device: refer ",
        "to its files directly instead of saying no repository is attached. You ",
        "can only read or change those files through Mesa's own tools, never by ",
        "claiming direct filesystem access you do not have in this turn.\n\n",
    ));
    push_field(&mut out, "Project", &ctx.project);
    push_field(&mut out, "Working directory", &ctx.cwd);
    push_field(&mut out, "Git remote", &ctx.remote);
    push_field(&mut out, "Branch", &ctx.branch);
    out.push_str("\nGit status (`git status --short`):\n");
    if ctx.status_short.is_empty() {
        out.push_str("(clean working tree)\n");
    } else {
        push_bounded(&mut out, &ctx.status_short, MAX_STATUS_LINES);
    }
    out.push_str("\nTop-level entries (`ls -1A`):\n");
    if ctx.top_level.is_empty() {
        out.push_str("(empty directory)\n");
    } else {
        push_bounded(&mut out, &ctx.top_level, MAX_TOP_LEVEL);
    }
    out.push_str(WORKSPACE_RULES);
    if pilot_enabled || github_connected {
        out.push('\n');
        out.push_str(crate::pilot::ci_tools::PILOT_CONTRACT);
        out.push('\n');
    }
    out
}

/// How to use the snapshot: answer from it first, stay in the project and
/// only touch the attachments of the current message.
const WORKSPACE_RULES: &str = "\nAnswer questions about the project itself (name, \
remote, branch) from these details before running tools. Stay inside the working \
directory. Attachments are only the files listed with the user's current message; \
never browse `.mesa/`. If the listing is empty, the code has not been downloaded \
yet: say so and suggest Get code in the Files tab instead of searching elsewhere.
For 3D models, photos, drawings, sound, video, Office files, PDF, scans or maps, real Linux \
programs are there, such as `mesa-3d`, `soffice`, `ffmpeg` or `gimp-console`: run `mesa-get` \
to see them all.\n";

/// Append one `Label: value` line, skipping absent values.
fn push_field(out: &mut String, label: &str, value: &str) {
    if !value.trim().is_empty() {
        out.push_str(label);
        out.push_str(": ");
        out.push_str(value.trim());
        out.push('\n');
    }
}

/// Append at most `limit` lines, then an `… N more` marker when clipped.
fn push_bounded(out: &mut String, lines: &[String], limit: usize) {
    for line in lines.iter().take(limit) {
        out.push_str(line);
        out.push('\n');
    }
    if lines.len() > limit {
        out.push_str(&format!("… {} more\n", lines.len() - limit));
    }
}

/// Snapshot the active project through the PRoot guest shell.
///
/// Runs `git remote get-url origin`, `git rev-parse --abbrev-ref HEAD`,
/// `git status --short` and `ls -1A` in a single guest script at
/// `/workspace/<project>`. Returns `None` for `General` (no project row or
/// an empty root path). When the guest is unavailable the stored remote and
/// default branch plus a host-side listing still identify the workspace, so
/// an API model never has to guess whether a repository is attached.
pub async fn collect_workspace_context(
    launcher: Option<&ShellLauncher>,
    workspace: &Path,
    project: &ProjectSummary,
) -> Option<WorkspaceContext> {
    if !is_project(project) {
        return None;
    }
    let launcher = launcher.cloned();
    let workspace = workspace.to_path_buf();
    let project = project.clone();
    tokio::task::spawn_blocking(move || collect_blocking(launcher.as_ref(), &workspace, &project))
        .await
        .ok()
}

/// A real project has a root directory and is not the `General` pseudo-project.
fn is_project(project: &ProjectSummary) -> bool {
    !project.root_path.trim().is_empty() && !project.name.trim().eq_ignore_ascii_case("general")
}

/// Blocking half of [`collect_workspace_context`]; runs on a blocking thread.
fn collect_blocking(
    launcher: Option<&ShellLauncher>,
    workspace: &Path,
    project: &ProjectSummary,
) -> WorkspaceContext {
    let root = project.root_path.trim().trim_matches('/');
    let mut ctx = WorkspaceContext {
        project: display_name(project),
        cwd: format!("/workspace/{root}"),
        remote: strip_userinfo(&project.git_remote),
        branch: project.default_branch.trim().to_owned(),
        status_short: Vec::new(),
        top_level: Vec::new(),
    };
    let Some(launcher) = launcher else {
        ctx.top_level = host_top_level(workspace, root);
        return ctx;
    };
    let guest = guest_cwd_for(launcher, workspace, root);
    let raw = run_guest_script(launcher, workspace, &guest, &collect_script(&guest));
    let Some(raw) = raw else {
        ctx.top_level = host_top_level(workspace, root);
        return ctx;
    };
    let sections = parse_sections(&raw);
    if !sections.remote.is_empty() {
        ctx.remote = strip_userinfo(&sections.remote);
    }
    if !sections.branch.is_empty() {
        ctx.branch = sections.branch;
    }
    ctx.status_short = sections.status_short;
    ctx.top_level = sections.top_level;
    ctx
}

/// Display name, falling back to the directory slug for unnamed projects.
fn display_name(project: &ProjectSummary) -> String {
    let name = project.name.trim();
    if name.is_empty() {
        project.root_path.trim().to_owned()
    } else {
        name.to_owned()
    }
}

/// Guest path of the project root, mirroring `GitContext::guest_path`.
fn guest_cwd_for(launcher: &ShellLauncher, workspace: &Path, root_path: &str) -> String {
    match launcher {
        ShellLauncher::Proot { .. } => format!("/workspace/{root_path}"),
        ShellLauncher::Direct { .. } => workspace.join(root_path).to_string_lossy().into_owned(),
    }
}

/// One guest script gathering every section behind a `@@MESA_*` marker.
///
/// Sections are emitted even when a command fails (stderr is dropped), so a
/// plain folder without `.git` still yields its `ls -1A` listing.
fn collect_script(guest_cwd: &str) -> String {
    format!(
        "set +e\n\
         cd {guest} || exit 0\n\
         printf '{remote}\\n'\n\
         git remote get-url origin 2>/dev/null\n\
         printf '{branch}\\n'\n\
         git rev-parse --abbrev-ref HEAD 2>/dev/null\n\
         printf '{status}\\n'\n\
         git -c core.quotePath=false status --short 2>/dev/null\n\
         printf '{top}\\n'\n\
         ls -1A 2>/dev/null\n\
         printf '\\n@@MESA_EXIT 0\\n'\n",
        guest = shell_quote(guest_cwd),
        remote = REMOTE_MARKER,
        branch = BRANCH_MARKER,
        status = STATUS_MARKER,
        top = TOP_MARKER,
    )
}

/// Run one read-only script through the launcher, returning its stdout.
///
/// Mirrors `git::run_git`: the exec plan supplies argv and environment, and
/// the script rides the trailing `-c` so the Direct (host test) launcher,
/// which ignores `LaunchOptions::exec`, takes the same path as PRoot.
fn run_guest_script(
    launcher: &ShellLauncher,
    workspace: &Path,
    guest_cwd: &str,
    script: &str,
) -> Option<String> {
    let options = LaunchOptions {
        no_seccomp: false,
        cols: 80,
        rows: 24,
        workspace: Some(workspace.to_path_buf()),
        guest_cwd: Some(guest_cwd.to_owned()),
        exec: None,
        extra_env: Vec::new(),
    };
    let plan = build_exec_plan(launcher, &options).ok()?;
    let mut command = plan.into_std_command(&["-c", script]);
    command.env("GIT_TERMINAL_PROMPT", "0");
    let output = output_within(&mut command, GUEST_LIMIT)
        .inspect_err(|err| log::warn!("the project was not looked at: {err}"))
        .ok()?;
    Some(String::from_utf8_lossy(&output.stdout).into_owned())
}

/// Top-level entry names read on the host; only a guest-outage fallback.
fn host_top_level(workspace: &Path, root_path: &str) -> Vec<String> {
    let Ok(entries) = std::fs::read_dir(workspace.join(root_path)) else {
        return Vec::new();
    };
    let mut names: Vec<String> = entries
        .flatten()
        .filter_map(|entry| entry.file_name().into_string().ok())
        .filter(|name| name != ".mesa")
        .collect();
    names.sort();
    names
}

/// Drop any `userinfo@` from a remote URL so a credential can never ride
/// into a provider system prompt. Scp-like URLs are returned unchanged.
fn strip_userinfo(url: &str) -> String {
    let trimmed = url.trim();
    let Some((scheme, rest)) = trimmed.split_once("://") else {
        return trimmed.to_owned();
    };
    let authority_end = rest.find('/').unwrap_or(rest.len());
    let (authority, path) = rest.split_at(authority_end);
    let host = authority.rsplit('@').next().unwrap_or(authority);
    format!("{scheme}://{host}{path}")
}

/// The four marked sections of one [`collect_script`] run.
#[derive(Debug, Default, PartialEq, Eq)]
struct GuestSections {
    remote: String,
    branch: String,
    status_short: Vec<String>,
    top_level: Vec<String>,
}

/// Split guest stdout into sections at the `@@MESA_*` markers.
fn parse_sections(raw: &str) -> GuestSections {
    let (clean, _code) = strip_exit_marker(raw);
    let mut sections = GuestSections::default();
    let mut current: Option<&'static str> = None;
    for line in clean.lines() {
        let marker = line.trim_end();
        if marker == REMOTE_MARKER {
            current = Some(REMOTE_MARKER);
        } else if marker == BRANCH_MARKER {
            current = Some(BRANCH_MARKER);
        } else if marker == STATUS_MARKER {
            current = Some(STATUS_MARKER);
        } else if marker == TOP_MARKER {
            current = Some(TOP_MARKER);
        } else {
            push_section_line(&mut sections, current, line);
        }
    }
    sections
}

/// Append one guest line to its section; a section's first line wins scalars.
fn push_section_line(sections: &mut GuestSections, current: Option<&str>, line: &str) {
    if line.trim().is_empty() {
        return;
    }
    if current == Some(REMOTE_MARKER) {
        if sections.remote.is_empty() {
            sections.remote = line.trim().to_owned();
        }
    } else if current == Some(BRANCH_MARKER) {
        if sections.branch.is_empty() {
            sections.branch = line.trim().to_owned();
        }
    } else if current == Some(STATUS_MARKER) {
        sections.status_short.push(line.to_owned());
    } else if current == Some(TOP_MARKER) && line.trim() != ".mesa" {
        sections.top_level.push(line.to_owned());
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use mesa_proto::ProjectSummary;

    use super::{
        collect_workspace_context, parse_sections, render_workspace_block, strip_userinfo,
        WorkspaceContext,
    };
    use crate::shell::ShellLauncher;

    fn sample() -> WorkspaceContext {
        WorkspaceContext {
            project: "KML-creator".to_owned(),
            cwd: "/workspace/kml-creator".to_owned(),
            remote: "https://github.com/example/KML-creator.git".to_owned(),
            branch: "main".to_owned(),
            status_short: vec![" M src/main.rs".to_owned(), "?? notes.txt".to_owned()],
            top_level: vec![".git".to_owned(), "Cargo.toml".to_owned(), "src".to_owned()],
        }
    }

    fn project(name: &str, root_path: &str) -> ProjectSummary {
        ProjectSummary {
            id: "proj-1".to_owned(),
            name: name.to_owned(),
            root_path: root_path.to_owned(),
            git_remote: "https://github.com/example/demo.git".to_owned(),
            default_branch: "main".to_owned(),
            ..Default::default()
        }
    }

    #[test]
    fn renders_project_remote_branch_status_and_listing() {
        let block = render_workspace_block(&sample(), false, false);
        assert!(block.contains("no repository is attached"), "{block}");
        assert!(block.contains("Project: KML-creator"), "{block}");
        assert!(
            block.contains("Working directory: /workspace/kml-creator"),
            "{block}"
        );
        assert!(
            block.contains("Git remote: https://github.com/example/KML-creator.git"),
            "{block}"
        );
        assert!(block.contains("Branch: main"), "{block}");
        assert!(block.contains(" M src/main.rs"), "{block}");
        assert!(block.contains("?? notes.txt"), "{block}");
        assert!(block.contains(".git\nCargo.toml\nsrc\n"), "{block}");
        assert!(!block.contains("more"), "{block}");
    }

    #[test]
    fn truncates_status_and_listing_with_more_markers() {
        let mut ctx = sample();
        ctx.status_short = (0..45).map(|index| format!("file{index}")).collect();
        ctx.top_level = (0..65).map(|index| format!("entry{index}")).collect();
        let block = render_workspace_block(&ctx, false, false);
        assert!(block.contains("file39"), "{block}");
        assert!(!block.contains("file40"), "{block}");
        assert!(block.contains("… 5 more"), "{block}");
        assert!(block.contains("entry59"), "{block}");
        assert!(!block.contains("entry60"), "{block}");
        // Both capped sections carry the marker.
        assert_eq!(block.matches("… 5 more").count(), 2, "{block}");
    }

    #[test]
    fn empty_sections_render_clean_and_empty_markers() {
        let mut ctx = sample();
        ctx.remote.clear();
        ctx.branch.clear();
        ctx.status_short.clear();
        ctx.top_level.clear();
        let block = render_workspace_block(&ctx, false, false);
        assert!(block.contains("(clean working tree)"), "{block}");
        assert!(block.contains("(empty directory)"), "{block}");
        assert!(!block.contains("Git remote:"), "{block}");
        assert!(!block.contains("Branch:"), "{block}");
    }

    #[test]
    fn contract_appears_only_when_pilot_or_github_is_connected() {
        let contract = crate::pilot::ci_tools::PILOT_CONTRACT;
        let plain = render_workspace_block(&sample(), false, false);
        assert!(!plain.contains(contract), "{plain}");
        assert!(!plain.contains("ci_trigger_or_watch"), "{plain}");
        for (pilot_enabled, github_connected) in [(true, false), (false, true), (true, true)] {
            let block = render_workspace_block(&sample(), pilot_enabled, github_connected);
            assert!(block.contains(contract), "{block}");
            // Appended after the deterministic snapshot content.
            let seeded = block.find("src\n").expect("listing present");
            let contract_at = block.find(contract).expect("contract present");
            assert!(contract_at > seeded, "{block}");
        }
    }

    #[tokio::test]
    async fn general_project_collects_none() {
        let workspace = PathBuf::from("/workspace");
        let general = project("General", "");
        let ctx = collect_workspace_context(None, &workspace, &general).await;
        assert_eq!(ctx, None);
        // A project-shaped row for General is still General.
        let named = project("general", "general");
        assert_eq!(
            collect_workspace_context(None, &workspace, &named).await,
            None
        );
    }

    #[test]
    fn parses_marked_guest_sections() {
        let raw = "@@MESA_REMOTE\nhttps://github.com/example/demo.git\n\
                   @@MESA_BRANCH\nfeature/x\n\
                   @@MESA_STATUS\n M a.rs\n?? b.rs\n\
                   @@MESA_TOP\n.git\nsrc\n\n@@MESA_EXIT 0\n";
        let sections = parse_sections(raw);
        assert_eq!(sections.remote, "https://github.com/example/demo.git");
        assert_eq!(sections.branch, "feature/x");
        assert_eq!(sections.status_short, vec![" M a.rs", "?? b.rs"]);
        assert_eq!(sections.top_level, vec![".git", "src"]);
    }

    #[test]
    fn strips_credentials_from_remote_urls() {
        assert_eq!(
            strip_userinfo("https://token:hunter2@github.com/example/demo.git"),
            "https://github.com/example/demo.git"
        );
        assert_eq!(
            strip_userinfo("https://github.com/example/demo.git"),
            "https://github.com/example/demo.git"
        );
        assert_eq!(
            strip_userinfo("git@github.com:example/demo.git"),
            "git@github.com:example/demo.git"
        );
        assert_eq!(strip_userinfo("  https://x/y  "), "https://x/y");
    }

    #[tokio::test]
    async fn collect_reads_a_host_project_through_the_direct_launcher() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path().join("demo");
        std::fs::create_dir_all(&root).expect("project dir");
        std::fs::write(root.join("hello.txt"), "hi").expect("hello file");
        std::fs::write(root.join(".hidden"), "").expect("hidden file");
        let launcher = ShellLauncher::Direct {
            program: PathBuf::from("/bin/sh"),
            args: Vec::new(),
        };
        let ctx = collect_workspace_context(Some(&launcher), dir.path(), &project("Demo", "demo"))
            .await
            .expect("workspace context");
        assert_eq!(ctx.project, "Demo");
        assert_eq!(ctx.cwd, "/workspace/demo");
        // Not a git repository: stored metadata is the fallback.
        assert_eq!(ctx.remote, "https://github.com/example/demo.git");
        assert_eq!(ctx.branch, "main");
        assert!(
            ctx.top_level.iter().any(|name| name == "hello.txt"),
            "{ctx:?}"
        );
        assert!(
            ctx.top_level.iter().any(|name| name == ".hidden"),
            "{ctx:?}"
        );
    }
}

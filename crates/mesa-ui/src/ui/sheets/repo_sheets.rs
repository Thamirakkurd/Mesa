//! The three Files-header sheets: commit and push, tag and release, and
//! get code. Each runs plain git operations through the daemon; none
//! carries a token (the vault supplies it).

use dioxus::prelude::*;
use mesa_proto::{ClientBody, GitOp, GitResult};

use crate::bridge;
use crate::model::AppModel;
use crate::ui::kit::parts::{FieldLabel, Group, GroupNote, Row, RowEnd};
use crate::ui::kit::sheet::Sheet;
use crate::ui::shell::overlay::Overlay;

fn send_git(project_id: &str, op: GitOp) {
    bridge::send_body(ClientBody::GitCommand {
        project_id: project_id.to_owned(),
        op,
    });
}

/// The last git result when it belongs to `op` (its wire name).
fn result_for(app: Signal<AppModel>, op: &str) -> Option<GitResult> {
    app.read().git.clone().filter(|result| result.op == op)
}

/// A finished commit or tag result worth showing under the form.
fn outcome(app: Signal<AppModel>, ops: &[&str]) -> Option<GitResult> {
    app.read()
        .git
        .clone()
        .filter(|result| ops.contains(&result.op.as_str()))
}

/// Changed paths from `git status --short --branch` output.
pub fn changed_files(status: &str) -> Vec<String> {
    status
        .lines()
        .filter(|line| !line.starts_with("##") && !line.trim().is_empty())
        .map(|line| line.trim().to_owned())
        .collect()
}

/// A one-line commit message naming up to three changed files.
pub fn suggest_message(changes: &[String]) -> String {
    let names: Vec<&str> = changes
        .iter()
        .map(|line| line.split_whitespace().last().unwrap_or(""))
        .filter(|name| !name.is_empty())
        .collect();
    match names.len() {
        0 => String::new(),
        1..=3 => format!("Update {}", names.join(", ")),
        count => format!("Update {} and {} more", names[..3].join(", "), count - 3),
    }
}

/// Newest tag and the commit subjects since it, from the `Tags` output.
pub fn parse_tags(output: &str) -> (String, Vec<String>) {
    // No tags at all leaves the separator as the very first line.
    let (tags, commits) = match output.strip_prefix("--\n") {
        Some(rest) => ("", rest),
        None => output.split_once("\n--\n").unwrap_or((output, "")),
    };
    let latest = tags.lines().next().unwrap_or("").trim().to_owned();
    let subjects = commits
        .lines()
        .filter_map(|line| line.split_once(' ').map(|(_, text)| text.trim().to_owned()))
        .filter(|text| !text.is_empty())
        .collect();
    (latest, subjects)
}

/// The next version after `latest`: bump its last number, or start at v0.1.0.
pub fn next_version(latest: &str) -> String {
    let Some(end) = latest.rfind(|c: char| c.is_ascii_digit()) else {
        return "v0.1.0".to_owned();
    };
    let start = latest[..=end]
        .rfind(|c: char| !c.is_ascii_digit())
        .map_or(0, |index| index + 1);
    let number: u64 = latest[start..=end].parse().unwrap_or(0);
    format!("{}{}{}", &latest[..start], number + 1, &latest[end + 1..])
}

/// Release notes: one bullet per commit subject, newest first.
pub fn notes_from(subjects: &[String]) -> String {
    subjects
        .iter()
        .take(30)
        .map(|subject| format!("- {subject}"))
        .collect::<Vec<_>>()
        .join("\n")
}

fn valid_tag(name: &str) -> bool {
    let mut chars = name.chars();
    chars.next().is_some_and(|c| c.is_ascii_alphanumeric())
        && name.len() <= 64
        && chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-' | '/'))
        && !name.contains("..")
}

#[component]
fn ProjectMissing() -> Element {
    rsx! { GroupNote { text: "Open a project from the Menu first.".to_owned() } }
}

/// Changed files, a message and Commit or Commit and push.
#[component]
pub fn CommitSheet(app: Signal<AppModel>, mut overlay: Signal<Overlay>) -> Element {
    let project_id = app.read().active_project_id.clone().unwrap_or_default();
    let name = app.read().active_project_name();
    let mut message = use_signal(String::new);
    let fetch_id = project_id.clone();
    use_effect(move || {
        if !fetch_id.is_empty() {
            send_git(&fetch_id, GitOp::Status);
        }
    });
    let status = result_for(app, "status");
    let changes = status
        .as_ref()
        .map(|result| changed_files(&result.output))
        .unwrap_or_default();
    let done = outcome(app, &["commit", "commit_push"]);
    let ready = !project_id.is_empty() && !message.read().trim().is_empty();
    let suggestion = suggest_message(&changes);
    let changes_text = changes.join("\n");
    let (commit_id, push_id) = (project_id.clone(), project_id.clone());
    rsx! {
        Sheet {
            title: "Commit and push".to_owned(),
            on_close: move |_| overlay.set(Overlay::None),
            if project_id.is_empty() {
                ProjectMissing {}
            } else {
                FieldLabel { text: format!("Changes in {name}") }
                if status.is_none() {
                    GroupNote { text: "Checking for changes…".to_owned() }
                } else if changes.is_empty() {
                    GroupNote { text: "No changes to commit.".to_owned() }
                } else {
                    pre { class: "git-output", "{changes_text}" }
                }
                FieldLabel { text: "Message".to_owned() }
                input {
                    r#type: "text",
                    placeholder: "What changed",
                    value: "{message()}",
                    oninput: move |event| message.set(event.value()),
                }
                div { class: "sheet-actions",
                    button {
                        class: "pill-btn",
                        r#type: "button",
                        disabled: suggestion.is_empty(),
                        onclick: move |_| message.set(suggestion.clone()),
                        "Suggest"
                    }
                    button {
                        class: "pill-btn",
                        r#type: "button",
                        disabled: !ready,
                        onclick: move |_| {
                            send_git(&commit_id, GitOp::CommitAll { message: message.read().trim().to_owned() });
                        },
                        "Commit"
                    }
                    button {
                        class: "pill-btn primary",
                        r#type: "button",
                        disabled: !ready,
                        onclick: move |_| {
                            send_git(&push_id, GitOp::CommitPush { message: message.read().trim().to_owned() });
                        },
                        "Commit and push"
                    }
                }
                if let Some(result) = done {
                    GroupNote { text: if result.ok { "Done.".to_owned() } else { "Failed.".to_owned() } }
                    pre { class: "git-output", "{result.output}" }
                }
            }
        }
    }
}

/// Version, notes from the commits since the last tag, then Tag and push.
#[component]
pub fn ReleaseSheet(app: Signal<AppModel>, mut overlay: Signal<Overlay>) -> Element {
    let project_id = app.read().active_project_id.clone().unwrap_or_default();
    let mut version = use_signal(String::new);
    let mut notes = use_signal(String::new);
    let fetch_id = project_id.clone();
    use_effect(move || {
        if !fetch_id.is_empty() {
            send_git(&fetch_id, GitOp::Tags);
        }
    });
    use_effect(move || {
        let Some(result) = result_for(app, "tags").filter(|result| result.ok) else {
            return;
        };
        if version.peek().is_empty() {
            let (latest, subjects) = parse_tags(&result.output);
            version.set(next_version(&latest));
            notes.set(notes_from(&subjects));
        }
    });
    let latest = result_for(app, "tags")
        .map(|result| parse_tags(&result.output).0)
        .unwrap_or_default();
    let done = outcome(app, &["tag"]);
    let ready = !project_id.is_empty() && valid_tag(version.read().trim());
    rsx! {
        Sheet {
            title: "Tag and release".to_owned(),
            on_close: move |_| overlay.set(Overlay::None),
            if project_id.is_empty() {
                ProjectMissing {}
            } else {
                FieldLabel { text: if latest.is_empty() { "Version".to_owned() } else { format!("Version (last: {latest})") } }
                input {
                    r#type: "text",
                    placeholder: "v1.0.0",
                    value: "{version()}",
                    oninput: move |event| version.set(event.value()),
                }
                FieldLabel { text: "Notes".to_owned() }
                textarea {
                    rows: "6",
                    value: "{notes()}",
                    oninput: move |event| notes.set(event.value()),
                }
                GroupNote { text: "Pushing a v* tag starts the release build on GitHub.".to_owned() }
                div { class: "sheet-actions",
                    button {
                        class: "pill-btn primary",
                        r#type: "button",
                        disabled: !ready,
                        onclick: move |_| {
                            let name = version.read().trim().to_owned();
                            let message = format!("{name}\n\n{}", notes.read().trim());
                            send_git(&project_id, GitOp::Tag { name, message });
                        },
                        "Tag and push"
                    }
                }
                if let Some(result) = done {
                    GroupNote { text: if result.ok { "Tag pushed.".to_owned() } else { "Failed.".to_owned() } }
                    pre { class: "git-output", "{result.output}" }
                }
            }
        }
    }
}

/// True when the last pull failed because the project folder has no `.git`.
fn missing_git_repo(result: Option<&GitResult>) -> bool {
    result.is_some_and(|result| {
        result.op == "pull"
            && !result.ok
            && result
                .output
                .to_lowercase()
                .contains("not a git repository")
    })
}

/// Pull the active project, or clone a repository into a new project.
#[component]
pub fn GetCodeSheet(app: Signal<AppModel>, mut overlay: Signal<Overlay>) -> Element {
    let (project_id, name, git_remote) = {
        let model = app.read();
        let active = model.active_project_id.as_deref();
        let project = model
            .projects
            .iter()
            .find(|project| Some(project.id.as_str()) == active);
        match project {
            Some(project) => (
                project.id.clone(),
                project.name.clone(),
                project.git_remote.trim().to_owned(),
            ),
            None => (
                active.unwrap_or_default().to_owned(),
                model.active_project_name(),
                String::new(),
            ),
        }
    };
    let repos = app.read().github_repos.clone();
    let has_pat = app.read().has_git_pat;
    let mut url = use_signal(String::new);
    use_effect(move || {
        if app.peek().github_repos.is_empty() && app.peek().has_git_pat {
            bridge::send_body(ClientBody::ListGitHubRepos);
        }
    });
    let done = outcome(app, &["pull", "clone"]);
    let needs_clone = missing_git_repo(done.as_ref());
    let can_clone = !url.read().trim().is_empty();
    let pull_id = project_id.clone();
    let clone_id = project_id.clone();
    let remote_url = git_remote.clone();
    rsx! {
        Sheet {
            title: "Get code".to_owned(),
            on_close: move |_| overlay.set(Overlay::None),
            if !project_id.is_empty() {
                FieldLabel { text: "This project".to_owned() }
                Group {
                    Row {
                        label: format!("Pull latest into {name}"),
                        sub: "Fast-forward from its remote".to_owned(),
                        end: RowEnd::Chevron,
                        on_tap: move |_| send_git(&pull_id, GitOp::Pull),
                    }
                    if needs_clone && !git_remote.is_empty() {
                        Row {
                            label: format!("Download {name} from remote"),
                            sub: git_remote.clone(),
                            end: RowEnd::Chevron,
                            on_tap: move |_| {
                                send_git(
                                    &clone_id,
                                    GitOp::Clone {
                                        url: remote_url.clone(),
                                    },
                                );
                            },
                        }
                    }
                }
                if let Some(result) = done {
                    GroupNote {
                        text: if result.ok {
                            if result.op == "clone" {
                                "Downloaded.".to_owned()
                            } else {
                                "Up to date.".to_owned()
                            }
                        } else {
                            "Failed.".to_owned()
                        },
                    }
                    pre { class: "git-output", "{result.output}" }
                }
            }
            FieldLabel { text: "Clone into a new project".to_owned() }
            if repos.is_empty() {
                GroupNote {
                    text: if has_pat {
                        "No repositories yet. Paste a URL below.".to_owned()
                    } else {
                        "Save a GitHub token in Git to browse your repositories.".to_owned()
                    },
                }
            } else {
                Group {
                    for repo in repos.into_iter().take(12) {
                        {
                            let body = ClientBody::CloneGitHubRepo {
                                full_name: repo.full_name.clone(),
                                clone_url: repo.clone_url.clone(),
                                default_branch: repo.default_branch.clone(),
                            };
                            rsx! {
                                Row {
                                    key: "{repo.full_name}",
                                    label: repo.full_name.clone(),
                                    sub: repo.default_branch.clone(),
                                    end: RowEnd::Chevron,
                                    on_tap: move |_| {
                                        bridge::send_body(body.clone());
                                        overlay.set(Overlay::None);
                                    },
                                }
                            }
                        }
                    }
                }
            }
            input {
                r#type: "text",
                placeholder: "https://github.com/owner/repo.git",
                value: "{url()}",
                oninput: move |event| url.set(event.value()),
            }
            div { class: "sheet-actions",
                button {
                    class: "pill-btn primary",
                    r#type: "button",
                    disabled: !can_clone,
                    onclick: move |_| {
                        bridge::send_body(ClientBody::CloneProjectUrl {
                            url: url.read().trim().to_owned(),
                        });
                        overlay.set(Overlay::None);
                    },
                    "Clone"
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_bump_the_last_number() {
        assert_eq!(next_version("v5.2.30"), "v5.2.31");
        assert_eq!(next_version("v9"), "v10");
        assert_eq!(next_version("rc-3-beta"), "rc-4-beta");
        assert_eq!(next_version(""), "v0.1.0");
    }

    #[test]
    fn tags_output_splits_into_latest_and_subjects() {
        let (latest, subjects) = parse_tags("v1.2.0\nv1.1.0\n--\nabc123 Fix a\ndef456 Add b");
        assert_eq!(latest, "v1.2.0");
        assert_eq!(subjects, ["Fix a", "Add b"]);
        assert_eq!(notes_from(&subjects), "- Fix a\n- Add b");
        assert_eq!(parse_tags("--\nabc Only").0, "");
    }

    #[test]
    fn commit_messages_name_the_changed_files() {
        let status = "## main\n M a.rs\n?? b.rs\n";
        let changes = changed_files(status);
        assert_eq!(suggest_message(&changes), "Update a.rs, b.rs");
        assert_eq!(suggest_message(&[]), "");
    }

    #[test]
    fn tag_names_are_checked() {
        assert!(valid_tag("v1.0.0"));
        assert!(!valid_tag("v 1"));
        assert!(!valid_tag(""));
    }

    #[test]
    fn detects_missing_git_repo_after_pull() {
        let missing = GitResult {
            op: "pull".to_owned(),
            ok: false,
            output: "fatal: not a git repository (or any of the parent directories): .git"
                .to_owned(),
            has_pat: true,
        };
        assert!(missing_git_repo(Some(&missing)));
        let ok = GitResult {
            ok: true,
            ..missing.clone()
        };
        assert!(!missing_git_repo(Some(&ok)));
        let clone_fail = GitResult {
            op: "clone".to_owned(),
            ..missing
        };
        assert!(!missing_git_repo(Some(&clone_fail)));
        assert!(!missing_git_repo(None));
    }
}

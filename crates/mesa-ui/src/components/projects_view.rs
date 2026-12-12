//! Projects tab: a scannable project list plus an inside-project overview.
//!
//! The list is sorted newest-activity first; the overview is a nested
//! slide-in view (`[data-swipe-back]` container, `[data-back]` button)
//! holding a recent files/diffs strip, threads grouped as Waiting on
//! you / Idle, and a Project Settings sub-view. Selecting a thread
//! dispatches `SelectSession` (the same call the drawer makes) and sets
//! Chat. Sorting/grouping are pure functions with unit tests.

use dioxus::prelude::*;
use mesa_proto::{ClientBody, GitOp, MessageStatus, ProjectSummary, SessionSummary};

use crate::app_model::AppModel;
use crate::bridge;
use crate::components::header::View;
use crate::components::overlay::Overlay;

/// One list row per project: identity, branch/remote status, last
/// activity, and derived session flags (streaming / unread).
pub struct ProjectRow<'a> {
    pub project: &'a ProjectSummary,
    pub status_label: String,
    /// Newest of the project's sessions, or when it was last opened.
    pub last_active_ms: u64,
    pub streaming: bool,
    pub unread: bool,
    pub active: bool,
}

/// Threads of one project split into those awaiting permission approval
/// and the rest, each newest first.
pub struct ThreadGroups {
    pub waiting: Vec<SessionSummary>,
    pub idle: Vec<SessionSummary>,
}

/// Pure: rows for `projects`, newest activity first. A project is
/// streaming when any of its sessions is; unread when it has activity
/// outside the currently open session (or while streaming).
pub fn project_rows<'a>(
    projects: &'a [ProjectSummary],
    sessions: &[SessionSummary],
    streaming_ids: &std::collections::HashSet<String>,
    open_session: Option<&str>,
    active_project: Option<&str>,
) -> Vec<ProjectRow<'a>> {
    let mut rows: Vec<ProjectRow<'a>> = projects
        .iter()
        .map(|project| {
            let last_active_ms = sessions
                .iter()
                .filter(|s| s.project_id.as_deref() == Some(project.id.as_str()))
                .map(|s| s.updated_at_ms)
                .max()
                .unwrap_or(project.last_opened_at_ms);
            let streaming = sessions.iter().any(|s| {
                s.project_id.as_deref() == Some(project.id.as_str())
                    && streaming_ids.contains(&s.id)
            });
            let unread = streaming
                || sessions.iter().any(|s| {
                    s.project_id.as_deref() == Some(project.id.as_str())
                        && open_session != Some(s.id.as_str())
                        && s.updated_at_ms > 0
                });
            ProjectRow {
                project,
                status_label: git_status_label(project),
                last_active_ms,
                streaming,
                unread,
                active: active_project == Some(project.id.as_str()),
            }
        })
        .collect();
    rows.sort_by(|a, b| {
        b.last_active_ms.cmp(&a.last_active_ms).then_with(|| {
            a.project
                .name
                .to_lowercase()
                .cmp(&b.project.name.to_lowercase())
        })
    });
    rows
}

/// Branch/remote caption: the remote when one is configured, else a
/// plain local marker. `default_branch` is informational only.
pub fn git_status_label(project: &ProjectSummary) -> String {
    if project.git_remote.is_empty() {
        "Local project".to_owned()
    } else {
        project.git_remote.clone()
    }
}

/// Pure: partition one project's sessions into Waiting on you / Idle.
pub fn group_threads(
    sessions: &[SessionSummary],
    project_id: &str,
    pending: &std::collections::HashSet<String>,
) -> ThreadGroups {
    let mut waiting: Vec<SessionSummary> = Vec::new();
    let mut idle: Vec<SessionSummary> = Vec::new();
    for session in sessions {
        if session.project_id.as_deref() != Some(project_id) {
            continue;
        }
        if pending.contains(&session.id) {
            waiting.push(session.clone());
        } else {
            idle.push(session.clone());
        }
    }
    let newest = |a: &SessionSummary, b: &SessionSummary| b.updated_at_ms.cmp(&a.updated_at_ms);
    waiting.sort_by(newest);
    idle.sort_by(newest);
    ThreadGroups { waiting, idle }
}

/// Compact relative time for epoch-ms stamps (0 renders "—").
pub fn relative_time(ms: u64, now_ms: u64) -> String {
    if ms == 0 {
        return "—".to_owned();
    }
    let delta = now_ms.saturating_sub(ms);
    const MIN: u64 = 60_000;
    const HOUR: u64 = 60 * MIN;
    const DAY: u64 = 24 * HOUR;
    if delta < MIN {
        "now".to_owned()
    } else if delta < HOUR {
        format!("{}m", delta / MIN)
    } else if delta < DAY {
        format!("{}h", delta / HOUR)
    } else {
        format!("{}d", delta / DAY)
    }
}

/// Sessions with a live streaming reply. `AppModel` keeps no streaming
/// id set; a message still in `MessageStatus::Streaming` is the signal.
fn streaming_session_ids(model: &AppModel) -> std::collections::HashSet<String> {
    model
        .messages
        .iter()
        .filter(|view| view.msg.status == MessageStatus::Streaming)
        .map(|view| view.msg.session_id.clone())
        .collect()
}

fn pending_session_ids(model: &AppModel) -> std::collections::HashSet<String> {
    model
        .permission_queue
        .iter()
        .map(|request| request.session_id.clone())
        .collect()
}

/// The Projects tab: list, or the selected project's overview.
#[component]
pub fn ProjectsView(
    app: Signal<AppModel>,
    mut view: Signal<View>,
    mut overlay: Signal<Overlay>,
) -> Element {
    let mut open_project = use_signal(|| Option::<String>::None);
    let mut show_settings = use_signal(|| false);
    let search = use_signal(String::new);

    let snapshot = app.read();
    let streaming = streaming_session_ids(&snapshot);
    let rows = project_rows(
        &snapshot.projects,
        &snapshot.sessions,
        &streaming,
        snapshot.active_session_id.as_deref(),
        snapshot.active_project_id.as_deref(),
    );
    let query = search.read().trim().to_lowercase();
    let visible: Vec<&ProjectRow<'_>> = rows
        .iter()
        .filter(|row| query.is_empty() || row.project.name.to_lowercase().contains(&query))
        .collect();
    let open_id = (*open_project.read()).clone();
    drop(snapshot);

    if let Some(project_id) = open_id {
        return rsx! {
            ProjectOverview {
                app,
                view,
                project_id,
                show_settings,
                on_back: move |_| open_project.set(None),
                on_open_settings: move |_| show_settings.set(true),
            }
        };
    }

    rsx! {
        div { class: "projects-tab",
            header { class: "projects-head",
                h1 { class: "projects-title", "Projects" }
                span { class: "projects-count", "{visible.len()}" }
            }
            div { class: "projects-search",
                span { class: "projects-search-icon", aria_hidden: "true", "🔍" }
                input {
                    class: "text-input projects-search-input",
                    r#type: "search",
                    placeholder: "Search projects",
                    value: "{search}",
                    oninput: move |event| search.set(event.value()),
                }
            }
            div { class: "projects-list",
                if visible.is_empty() {
                    p { class: "files-empty", "No projects yet. Tap + New project to start one." }
                }
                for row in visible {
                    {
                        let pid = row.project.id.clone();
                        rsx! {
                            button {
                                key: "{pid}",
                                class: "project-row press",
                                r#type: "button",
                                onclick: move |_| open_project.set(Some(pid.clone())),
                                span { class: "project-row-icon", aria_hidden: "true", "▤" }
                                span { class: "project-row-main",
                                    span { class: "project-row-name", "{row.project.name}" }
                                    span { class: "project-row-status", "{row.status_label}" }
                                }
                                span { class: "project-row-meta",
                                    if row.streaming {
                                        span { class: "spinner", aria_hidden: "true" }
                                    }
                                    span { class: "project-row-time", "{relative_time(row.last_active_ms, now_ms())}" }
                                    if row.unread {
                                        span { class: "unread-dot", aria_hidden: "true" }
                                    }
                                }
                            }
                        }
                    }
                }
            }
            div { class: "projects-fab-row",
                button {
                    class: "icon-btn projects-search-fab press",
                    r#type: "button",
                    title: "Search projects",
                    onclick: move |_| {},
                    "🔍"
                }
                button {
                    class: "btn primary projects-new press",
                    r#type: "button",
                    onclick: move |_| overlay.set(Overlay::NewProject),
                    "+ New project"
                }
            }
        }
    }
}

fn now_ms() -> u64 {
    js_sys::Date::now() as u64
}

/// Inside-project overview: back header, recent strip, thread groups,
/// and (nested) Project Settings.
#[component]
fn ProjectOverview(
    app: Signal<AppModel>,
    mut view: Signal<View>,
    project_id: String,
    mut show_settings: Signal<bool>,
    on_back: EventHandler<()>,
    on_open_settings: EventHandler<()>,
) -> Element {
    let snapshot = app.read();
    let project = snapshot
        .projects
        .iter()
        .find(|p| p.id == project_id)
        .cloned();
    let pending = pending_session_ids(&snapshot);
    let groups = group_threads(&snapshot.sessions, &project_id, &pending);
    let diff_files: Vec<mesa_proto::DiffFile> = snapshot
        .turn_diff
        .as_ref()
        .map(|diff| diff.files.clone())
        .unwrap_or_default();
    let listing_files: Vec<String> = snapshot
        .files_listing
        .as_ref()
        .map(|listing| {
            listing
                .entries
                .iter()
                .filter(|entry| !entry.is_dir)
                .map(|entry| entry.path.clone())
                .collect()
        })
        .unwrap_or_default();
    let is_settings = *show_settings.read();
    drop(snapshot);

    let Some(project) = project else {
        return rsx! {
            div { class: "project-overview", "data-swipe-back": "true",
                p { class: "files-empty", "Project unavailable." }
            }
        };
    };
    let changes = recent_changes(&diff_files, &listing_files);
    let open_thread = {
        let mut view = view;
        move |session_id: String| {
            bridge::send_body(ClientBody::SelectSession { session_id });
            bridge::save_view_pref(View::Chat.pref());
            view.set(View::Chat);
        }
    };

    rsx! {
        div { class: "project-overview", "data-swipe-back": "true",
            div { class: "project-overview-head",
                button {
                    class: "btn ghost press",
                    r#type: "button",
                    "data-back": "true",
                    onclick: move |_| on_back.call(()),
                    "‹ Projects"
                }
                h2 { class: "project-overview-title", "{project.name}" }
                button {
                    class: "btn ghost press",
                    r#type: "button",
                    onclick: move |_| on_open_settings.call(()),
                    "⚙"
                }
            }
            if is_settings {
                ProjectSettingsBody {
                    app,
                    view,
                    project_id: project_id.clone(),
                    on_close_settings: move |_| show_settings.set(false),
                }
            } else {
                ProjectOverviewBody {
                    project: project.clone(),
                    changes,
                    groups,
                    open_thread,
                }
            }
        }
    }
}

/// Recent strip chips: latest diff files first, then listing files.
fn recent_changes(diffs: &[mesa_proto::DiffFile], files: &[String]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for file in diffs.iter().take(8) {
        out.push(file.path.clone());
    }
    for path in files {
        if out.len() >= 8 {
            break;
        }
        if !out.contains(path) {
            out.push(path.clone());
        }
    }
    out
}

/// Overview body: recent strip plus Waiting / Idle threads.
#[component]
fn ProjectOverviewBody(
    project: ProjectSummary,
    changes: Vec<String>,
    groups: ThreadGroups,
    open_thread: EventHandler<String>,
) -> Element {
    rsx! {
        div { class: "project-overview-scroll",
            p { class: "menu-group-title", "Recent" }
            if changes.is_empty() {
                p { class: "menu-note", "No recent file changes in this project yet." }
            } else {
                div { class: "hscroll recent-strip",
                    for path in changes {
                        span { key: "{path}", class: "recent-chip", "{path}" }
                    }
                }
            }
            ThreadSection {
                title: "Waiting on you".to_owned(),
                threads: groups.waiting,
                empty_note: "Nothing waiting on you.".to_owned(),
                open_thread,
            }
            ThreadSection {
                title: "Idle".to_owned(),
                threads: groups.idle,
                empty_note: "No threads yet.".to_owned(),
                open_thread,
            }
            p { class: "menu-note", "{project.name} · {project.root_path}" }
        }
    }
}

/// One thread group: rows switch the session and jump to Chat.
#[component]
fn ThreadSection(
    title: String,
    threads: Vec<SessionSummary>,
    empty_note: String,
    open_thread: EventHandler<String>,
) -> Element {
    rsx! {
        div { class: "thread-group",
            p { class: "menu-group-title", "{title}" }
            if threads.is_empty() {
                p { class: "menu-note", "{empty_note}" }
            }
            for thread in threads {
                {
                    let session_id = thread.id.clone();
                    let heading = if thread.title.is_empty() {
                        "Untitled thread".to_owned()
                    } else {
                        thread.title.clone()
                    };
                    let bump = thread.updated_at_ms;
                    rsx! {
                        button {
                            key: "{thread.id}",
                            class: "thread-row press",
                            r#type: "button",
                            onclick: move |_| open_thread.call(session_id.clone()),
                            span { class: "thread-row-main",
                                span { class: "thread-row-title", "{heading}" }
                                span { class: "thread-row-sub", "{thread.model_id}" }
                            }
                            span { class: "thread-row-time", "{relative_time(bump, now_ms())}" }
                        }
                    }
                }
            }
        }
    }
}

/// Project Settings sub-view: switch active project, git, clone/import,
/// delete — the drawer's actions via the same dispatches.
#[component]
fn ProjectSettingsBody(
    app: Signal<AppModel>,
    mut view: Signal<View>,
    project_id: String,
    on_close_settings: EventHandler<()>,
) -> Element {
    let mut confirm_delete = use_signal(|| false);
    let mut clone_url = use_signal(String::new);
    let snapshot = app.read();
    let project = snapshot
        .projects
        .iter()
        .find(|p| p.id == project_id)
        .cloned();
    let is_active = snapshot.active_project_id.as_deref() == Some(project_id.as_str());
    let git = if is_active {
        snapshot.git.clone()
    } else {
        None
    };
    drop(snapshot);

    let Some(project) = project else {
        return rsx! { p { class: "files-empty", "Project unavailable." } };
    };
    let pid = project.id.clone();
    let pid_switch = pid.clone();
    let pid_delete = pid.clone();
    rsx! {
        div { class: "project-settings",
            div { class: "project-overview-head",
                button {
                    class: "btn ghost press",
                    r#type: "button",
                    onclick: move |_| on_close_settings.call(()),
                    "‹ Overview"
                }
                h3 { class: "project-overview-title", "Project Settings" }
                span { class: "sheet-head-spacer" }
            }
            p { class: "menu-note", "{project.name} · {project.root_path}" }
            if !project.git_remote.is_empty() {
                p { class: "menu-note", "Remote: {project.git_remote}" }
            }
            div { class: "menu-group",
                if !is_active {
                    button {
                        class: "row-btn press",
                        r#type: "button",
                        onclick: move |_| {
                            bridge::send_body(ClientBody::SelectProject {
                                project_id: pid_switch.clone(),
                            });
                        },
                        "Switch to this project"
                    }
                }
                GitActions { project_id: pid.clone(), git, view }
            }
            div { class: "menu-group",
                p { class: "menu-group-title", "Clone / import" }
                input {
                    class: "text-input",
                    r#type: "url",
                    placeholder: "https://github.com/owner/repo.git",
                    value: "{clone_url}",
                    oninput: move |event| clone_url.set(event.value()),
                }
                button {
                    class: "row-btn press",
                    r#type: "button",
                    disabled: clone_url.read().trim().is_empty(),
                    onclick: move |_| {
                        let url = clone_url.read().trim().to_owned();
                        if !url.is_empty() {
                            bridge::send_body(ClientBody::CloneProjectUrl { url });
                        }
                    },
                    "Clone repository"
                }
                p { class: "menu-note", "Creates a new project from a public HTTPS repository." }
            }
            div { class: "menu-group",
                if confirm_delete() {
                    p { class: "field-warn", "Remove this project? Its files stay on disk." }
                    button {
                        class: "row-btn danger press",
                        r#type: "button",
                        onclick: move |_| {
                            bridge::send_body(ClientBody::DeleteProject {
                                project_id: pid_delete.clone(),
                                delete_files: false,
                            });
                            confirm_delete.set(false);
                        },
                        "Confirm remove"
                    }
                    button {
                        class: "row-btn press",
                        r#type: "button",
                        onclick: move |_| confirm_delete.set(false),
                        "Cancel"
                    }
                } else {
                    button {
                        class: "row-btn danger press",
                        r#type: "button",
                        onclick: move |_| confirm_delete.set(true),
                        "Delete project"
                    }
                }
            }
        }
    }
}

/// One git op button: disables itself while its command is in flight.
#[component]
fn GitOpRow(pid: String, label: &'static str, op: GitOp, busy: Signal<bool>) -> Element {
    rsx! {
        button {
            class: "row-btn press",
            r#type: "button",
            disabled: busy(),
            onclick: move |_| {
                bridge::send_body(ClientBody::GitCommand {
                    project_id: pid.clone(),
                    op,
                });
                busy.set(true);
            },
            "{label}"
        }
    }
}

/// Git actions for the (active) project: status/log/pull/push.
#[component]
fn GitActions(
    project_id: String,
    git: Option<mesa_proto::GitResult>,
    mut view: Signal<View>,
) -> Element {
    let mut op_busy = use_signal(|| false);
    let pid = project_id.clone();
    rsx! {
        if let Some(git) = git.as_ref() {
            pre { class: "git-output hscroll", data_no_swipe: "true", "{git.output}" }
        } else {
            p { class: "menu-note", "Git output will appear here." }
        }
        GitOpRow { pid: pid.clone(), label: "Git status", op: GitOp::Status, busy: op_busy }
        GitOpRow { pid: pid.clone(), label: "Git log", op: GitOp::Log, busy: op_busy }
        GitOpRow { pid: pid.clone(), label: "Git pull", op: GitOp::Pull, busy: op_busy }
        GitOpRow { pid: pid.clone(), label: "Git push", op: GitOp::Push, busy: op_busy }
        button {
            class: "row-btn press",
            r#type: "button",
            onclick: move |_| view.set(View::Files),
            "Open in Files"
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mesa_proto::ThinkingLevel;

    fn session(id: &str, project: &str, updated: u64) -> SessionSummary {
        SessionSummary {
            id: id.to_owned(),
            title: String::new(),
            provider_id: String::new(),
            model_id: "m".to_owned(),
            thinking_level: ThinkingLevel::Off,
            created_at_ms: 0,
            updated_at_ms: updated,
            project_id: Some(project.to_owned()),
        }
    }

    fn project(id: &str, name: &str, opened: u64) -> ProjectSummary {
        ProjectSummary {
            id: id.to_owned(),
            name: name.to_owned(),
            root_path: id.to_owned(),
            git_remote: String::new(),
            default_branch: "main".to_owned(),
            created_at_ms: 0,
            last_opened_at_ms: opened,
            auto_commit: None,
        }
    }

    #[test]
    fn rows_sort_newest_first() {
        let projects = vec![project("a", "Alpha", 10), project("b", "Beta", 20)];
        let sessions = vec![session("s1", "a", 30)];
        let empty = std::collections::HashSet::new();
        let rows = project_rows(&projects, &sessions, &empty, None, None);
        assert_eq!(rows[0].project.id, "b");
        assert_eq!(rows[1].project.id, "a");
        assert_eq!(rows[1].last_active_ms, 30);
    }

    #[test]
    fn rows_flag_streaming_project() {
        let projects = vec![project("a", "Alpha", 1)];
        let sessions = vec![session("s1", "a", 5)];
        let mut streaming = std::collections::HashSet::new();
        streaming.insert("s1".to_owned());
        let rows = project_rows(&projects, &sessions, &streaming, Some("other"), None);
        assert!(rows[0].streaming);
        assert!(rows[0].unread);
    }

    #[test]
    fn threads_group_waiting_first() {
        let sessions = vec![
            session("s1", "p", 10),
            session("s2", "p", 20),
            session("s3", "other", 99),
        ];
        let mut pending = std::collections::HashSet::new();
        pending.insert("s2".to_owned());
        let groups = group_threads(&sessions, "p", &pending);
        assert_eq!(groups.waiting.len(), 1);
        assert_eq!(groups.waiting[0].id, "s2");
        assert_eq!(groups.idle.len(), 1);
        assert_eq!(groups.idle[0].id, "s1");
    }

    #[test]
    fn relative_time_ladder() {
        assert_eq!(relative_time(0, 100_000), "—");
        assert_eq!(relative_time(99_000, 100_000), "now");
        assert_eq!(relative_time(40_000, 100_000), "1m");
        assert_eq!(
            relative_time(100_000 - 7_200_000, 100_000 + 7_200_000),
            "2h"
        );
        assert_eq!(relative_time(0, 0), "—");
    }
}

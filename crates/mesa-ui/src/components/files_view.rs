//! Files tab: project directory explorer over the daemon's host-side tree.
//!
//! One directory per listing (drilled into by tapping rows), a filename
//! filter, a hidden/ignored toggle and Git badges (`M`/`??`). Tapping a file
//! swaps the pane to [`crate::components::code_view::CodeView`].

use dioxus::prelude::*;
use mesa_proto::FileEntry;

use crate::app_model::AppModel;
use crate::components::code_view::CodeView;
use crate::components::header::View;
use crate::components::icons::{Icon, IconName};
use crate::format::format_size;

#[component]
pub fn FilesView(app: Signal<AppModel>, view: Signal<View>) -> Element {
    let filter = use_signal(String::new);
    // Fetch the project root the first time this tab is shown (and again on a
    // project switch while staying here); later navigation is click-driven.
    let mut fetched_for = use_signal(String::new);
    use_effect(move || {
        if view() != View::Files {
            return;
        }
        let project_id = app.read().active_project_id.clone();
        if let Some(project_id) = project_id {
            if fetched_for() != project_id {
                fetched_for.set(project_id);
                app.read().list_dir("");
            }
        }
    });

    let snapshot = app.read();
    let has_project = snapshot.active_project_id.is_some();
    let project_name = snapshot.active_project_name();
    let rel = snapshot.files_rel.clone();
    let show_hidden = snapshot.files_show_hidden;
    let notice = snapshot.notice.clone().filter(|note| note.scope == "files");
    let open_file = snapshot.files_file.clone();
    let listing = snapshot.files_listing.clone();
    drop(snapshot);

    if let Some(file) = open_file {
        return rsx! {
            div { class: "files-pane",
                CodeView { key: "{file.rel}", app }
            }
        };
    }

    let needle = filter.read().trim().to_lowercase();
    let entries: Vec<FileEntry> = listing
        .as_ref()
        .map(|listing| {
            listing
                .entries
                .iter()
                .filter(|entry| needle.is_empty() || entry.name.to_lowercase().contains(&needle))
                .cloned()
                .collect()
        })
        .unwrap_or_default();
    let truncated = listing.as_ref().is_some_and(|listing| listing.truncated);
    let crumbs: Vec<(String, String)> = breadcrumb(&rel);
    let parent = parent_rel(&rel);

    rsx! {
        div { class: "files-pane",
            div { class: "files-toolbar",
                span { class: "files-project", "{project_name}" }
                button {
                    class: if show_hidden { "btn primary" } else { "btn ghost" },
                    r#type: "button",
                    title: "Show dotfiles and .gitignore'd entries",
                    onclick: move |_| {
                        let target = app.read().files_rel.clone();
                        app.write().files_show_hidden = !show_hidden;
                        app.read().list_dir(&target);
                    },
                    "Hidden"
                }
                button {
                    class: "btn ghost",
                    r#type: "button",
                    onclick: move |_| app.read().list_dir(&app.read().files_rel.clone()),
                    "Refresh"
                }
            }
            if let Some(note) = notice {
                p {
                    class: if note.ok { "status-badge ok" } else { "field-warn" },
                    "{note.text}"
                }
            }
            if !has_project {
                p { class: "files-empty",
                    "Select a project in the drawer to browse its files."
                }
            } else {
                FilesBody {
                    app,
                    filter,
                    crumbs,
                    parent,
                    needle,
                    entries,
                    loading: listing.is_none(),
                    truncated,
                }
            }
        }
    }
}

/// Breadcrumb/filter/list region shown once a project is selected.
#[component]
fn FilesBody(
    app: Signal<AppModel>,
    mut filter: Signal<String>,
    crumbs: Vec<(String, String)>,
    parent: Option<String>,
    needle: String,
    entries: Vec<FileEntry>,
    loading: bool,
    truncated: bool,
) -> Element {
    rsx! {
        div { class: "files-crumbs",
            for (label, target) in crumbs {
                button {
                    key: "crumb-{target}",
                    class: "crumb-btn",
                    r#type: "button",
                    onclick: {
                        let target = target.clone();
                        move |_| app.read().list_dir(&target)
                    },
                    "{label}"
                }
            }
        }
        div { class: "files-filter-row",
            input {
                class: "text-input files-filter",
                r#type: "text",
                placeholder: "Filter by filename",
                value: "{filter}",
                oninput: move |event| filter.set(event.value()),
            }
        }
        if let Some(parent) = parent {
            button {
                class: "file-row up-row",
                r#type: "button",
                onclick: move |_| app.read().list_dir(&parent),
                span { class: "file-name", ".." }
            }
        }
        div { class: "file-list",
            if loading {
                p { class: "files-empty", "Loading…" }
            } else if entries.is_empty() {
                p {
                    class: "files-empty",
                    if needle.is_empty() { "(empty)" } else { "No matches." }
                }
            }
            for entry in entries {
                FileRow { entry, app }
            }
        }
        if truncated {
            p { class: "files-empty", "Listing capped at 2000 entries." }
        }
    }
}

/// `(label, target_rel)` crumbs from the root to the current directory.
fn breadcrumb(rel: &str) -> Vec<(String, String)> {
    let mut crumbs = vec![("⌂".to_owned(), String::new())];
    let mut prefix = String::new();
    for segment in rel.split('/').filter(|part| !part.is_empty()) {
        if !prefix.is_empty() {
            prefix.push('/');
        }
        prefix.push_str(segment);
        crumbs.push((segment.to_owned(), prefix.clone()));
    }
    crumbs
}

fn parent_rel(rel: &str) -> Option<String> {
    let trimmed = rel.trim_end_matches('/');
    if trimmed.is_empty() {
        return None;
    }
    match trimmed.rsplit_once('/') {
        Some((parent, _)) => Some(parent.to_owned()),
        None => Some(String::new()),
    }
}

#[component]
fn FileRow(entry: FileEntry, app: Signal<AppModel>) -> Element {
    let path = entry.path.clone();
    let dir_path = entry.path.clone();
    let badge = entry.badge.clone();
    let badge_class = match badge.as_str() {
        "M" => "file-badge mod",
        "??" => "file-badge new",
        "" => "file-badge",
        _ => "file-badge other",
    };
    let size = if entry.is_dir {
        "/".to_owned()
    } else {
        format_size(entry.size_bytes)
    };
    let label = if entry.is_dir {
        format!("{}/", entry.name)
    } else {
        entry.name.clone()
    };
    let is_dir = entry.is_dir;
    rsx! {
        button {
            key: "{path}",
            class: if is_dir { "file-row dir" } else { "file-row" },
            r#type: "button",
            onclick: move |_| {
                if is_dir {
                    app.read().list_dir(&dir_path);
                } else {
                    app.write().open_file(&path);
                }
            },
            span { class: "file-name", "{label}" }
            if !badge.is_empty() {
                span { class: "{badge_class}", "{badge}" }
            }
            span { class: "file-size", "{size}" }
            if is_dir {
                span { class: "file-chev", Icon { name: IconName::ChevronRight, size: 16 } }
            }
        }
    }
}

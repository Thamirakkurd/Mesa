//! Files tab: project directory explorer over the daemon's host-side tree.
//!
//! One directory per listing (drilled into by tapping rows), a filename
//! filter behind the header search icon and Git badges (`M`/`??`). With no
//! project it lists projects instead. Tapping a file
//! swaps the pane to [`crate::components::code_view::CodeView`].

use dioxus::prelude::*;
use mesa_proto::{ClientBody, FileEntry};

use crate::app_model::AppModel;
use crate::bridge;
use crate::components::code_view::CodeView;
use crate::components::icons::{Icon, IconName};
use crate::components::kit::{Chip, ListRow};
use crate::components::nav::{Nav, View};
use crate::components::overlay::Overlay;
use crate::format::format_size;

#[component]
pub fn FilesView(
    app: Signal<AppModel>,
    overlay: Signal<Overlay>,
    files_search: Signal<bool>,
) -> Element {
    let nav = use_context::<Nav>();
    let mut filter = use_signal(String::new);
    // Fetch the project root the first time this tab is shown (and again on a
    // project switch while staying here); later navigation is click-driven.
    let mut fetched_for = use_signal(String::new);
    use_effect(move || {
        if (nav.view)() != View::Files {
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
    let rel = snapshot.files_rel.clone();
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
    if !has_project {
        return rsx! {
            div { class: "files-pane",
                ProjectChooser { app, overlay }
            }
        };
    }

    let needle = if files_search() {
        filter.read().trim().to_lowercase()
    } else {
        String::new()
    };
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

    rsx! {
        div { class: "files-pane",
            FilesBody {
                app,
                filter,
                show_filter: files_search(),
                crumbs,
                needle,
                entries,
                loading: listing.is_none(),
                truncated,
            }
        }
    }
}

/// Shown when no project is selected: every project, plus a new-project pill.
#[component]
fn ProjectChooser(app: Signal<AppModel>, mut overlay: Signal<Overlay>) -> Element {
    let projects = app.read().projects.clone();
    rsx! {
        div { class: "choose-project",
            p { class: "section-label", "Choose a project" }
            if projects.is_empty() {
                p { class: "empty-note", "Projects are folders Mesa can read, edit and run in." }
            }
            for project in projects {
                {
                    let id = project.id.clone();
                    rsx! {
                        ListRow {
                            key: "{project.id}",
                            icon: IconName::Folder,
                            title: project.name.clone(),
                            sub: project.root_path.clone(),
                            trailing: String::new(),
                            busy: false,
                            active: false,
                            on_tap: move |_| bridge::send_body(ClientBody::SelectProject {
                                project_id: id.clone(),
                            }),
                            on_long: move |_| {},
                        }
                    }
                }
            }
            button {
                class: "pill-btn primary floating-pill",
                r#type: "button",
                onclick: move |_| overlay.set(Overlay::NewProject),
                Icon { name: IconName::Plus, size: 16 }
                "New project"
            }
        }
    }
}

/// Breadcrumb chips, optional filter field and the unboxed file list.
#[component]
fn FilesBody(
    app: Signal<AppModel>,
    mut filter: Signal<String>,
    show_filter: bool,
    crumbs: Vec<(String, String)>,
    needle: String,
    entries: Vec<FileEntry>,
    loading: bool,
    truncated: bool,
) -> Element {
    let last = crumbs.len().saturating_sub(1);
    rsx! {
        div { class: "files-crumbs",
            for (index, (label, target)) in crumbs.into_iter().enumerate() {
                Chip {
                    key: "crumb-{target}",
                    label,
                    on: index == last,
                    on_tap: move |_| app.read().list_dir(&target),
                }
            }
        }
        if show_filter {
            input {
                class: "search-field",
                r#type: "text",
                placeholder: "Filter by filename",
                value: "{filter}",
                oninput: move |event| filter.set(event.value()),
            }
        }
        div { class: "file-list",
            if loading {
                p { class: "empty-note", "Loading…" }
            } else if entries.is_empty() {
                p {
                    class: "empty-note",
                    if needle.is_empty() { "This folder is empty." } else { "No matches." }
                }
            }
            for entry in entries {
                FileRow { entry, app }
            }
        }
        if truncated {
            p { class: "empty-note", "Listing capped at 2000 entries." }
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

pub(crate) fn parent_rel(rel: &str) -> Option<String> {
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
        _ => "file-badge other",
    };
    let is_dir = entry.is_dir;
    let icon = if is_dir {
        IconName::Folder
    } else {
        IconName::File
    };
    let size = if is_dir {
        String::new()
    } else {
        format_size(entry.size_bytes)
    };
    rsx! {
        button {
            key: "{path}",
            class: if is_dir { "list-row file-row dir" } else { "list-row file-row" },
            r#type: "button",
            onclick: move |_| {
                if is_dir {
                    app.read().list_dir(&dir_path);
                } else {
                    app.write().open_file(&path);
                }
            },
            span { class: "list-icon", Icon { name: icon, size: 20 } }
            span { class: "list-text",
                span { class: "list-title", "{entry.name}" }
            }
            if !badge.is_empty() {
                span { class: "{badge_class}", "{badge}" }
            }
            if is_dir {
                span { class: "list-trailing", Icon { name: IconName::ChevronRight, size: 16 } }
            } else {
                span { class: "list-trailing", "{size}" }
            }
        }
    }
}

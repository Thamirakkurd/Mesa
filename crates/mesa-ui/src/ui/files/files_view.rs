//! Files tab: project directory explorer over the daemon's host-side tree.
//!
//! One directory per listing (drilled into by tapping rows), a filename
//! filter behind the header search icon and Git badges (`M`/`??`). With no
//! project it lists projects instead. Tapping a file
//! swaps the pane to [`crate::ui::files::code_view::CodeView`]. Holding one selects it; what
//! can be done with it is in [`crate::ui::files::pick`].

use std::rc::Rc;

use dioxus::prelude::*;
use mesa_proto::{made_kind, Assets as AssetList, ClientBody, FileEntry, FilesListing};

use crate::bridge;

use crate::format::format_size;
use crate::model::AppModel;
use crate::ui::files::assets::Assets;
use crate::ui::files::code_view::CodeView;
use crate::ui::kit::icons::{Icon, IconName};
use crate::ui::kit::{Chip, Press, Tile};
use crate::ui::menu::menu_home::ProjectCard;
use crate::ui::shell::nav::{Nav, View};
use crate::ui::shell::overlay::Overlay;

/// DOM id of the field that filters by name.
const FILTER_ID: &str = "files-filter";

#[component]
pub fn FilesView(
    app: Signal<AppModel>,
    overlay: Signal<Overlay>,
    files_search: Signal<bool>,
) -> Element {
    let nav = use_context::<Nav>();
    let filter = use_signal(String::new);
    // Fetch the project root the first time this tab is shown (and again on a
    // project switch while staying here); later navigation is click-driven.
    let mut fetched_for = use_signal(String::new);
    let project = use_memo(move || app.read().active_project_id.clone());
    use_effect(move || {
        // Each time: a model may have made new ones meanwhile.
        if (nav.view)() == View::Files && project().is_some() {
            bridge::send_body(ClientBody::ListAssets);
        }
    });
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

    let shown = use_memo(move || {
        let snapshot = app.read();
        let has_project = snapshot.active_project_id.is_some();
        let folder = snapshot.files_rel.split('/').filter(|s| !s.is_empty());
        let file = snapshot.files_file.as_ref().map(|file| file.rel.clone());
        let depth = usize::from(has_project) + folder.count() + usize::from(file.is_some());
        (has_project, file, depth)
    });
    let (has_project, file, depth) = shown();
    rsx! {
        div { class: "files-pane", "data-nav-depth": "{depth}",
            if let Some(rel) = file {
                CodeView { key: "{rel}", app }
            } else if !has_project {
                ProjectChooser { app, overlay }
            } else {
                Directory { app, filter, files_search }
            }
        }
    }
}

/// What the page needs to know about the open folder. The lists are shared, so that asking for
/// it costs nothing while another part of the app changes.
#[derive(Clone, PartialEq)]
struct Folder {
    rel: String,
    listing: Option<Rc<FilesListing>>,
    picked: Vec<String>,
    assets: Rc<AssetList>,
    assets_open: bool,
}

#[component]
fn Directory(app: Signal<AppModel>, filter: Signal<String>, files_search: Signal<bool>) -> Element {
    let folder = use_memo(move || {
        let model = app.read();
        Folder {
            rel: model.files_rel.clone(),
            listing: model.files_listing.clone(),
            picked: model.files_picked.clone(),
            assets: model.assets.clone(),
            assets_open: model.assets_open,
        }
    });
    let folder = folder.read();
    let rel = &folder.rel;
    let listing = folder.listing.as_ref();
    let needle = if files_search() {
        filter.read().trim().to_lowercase()
    } else {
        String::new()
    };
    let entries: Vec<FileEntry> = listing
        .map(|listing| {
            listing
                .entries
                .iter()
                .filter(|entry| needle.is_empty() || entry.name.to_lowercase().contains(&needle))
                .cloned()
                .collect()
        })
        .unwrap_or_default();
    let truncated = listing.is_some_and(|listing| listing.truncated);
    let crumbs: Vec<(String, String)> = breadcrumb(rel);

    rsx! {
        FilesBody {
            app,
            filter,
            files_search,
            crumbs,
            needle,
            entries,
            picked: folder.picked.clone(),
            loading: listing.is_none(),
            truncated,
            assets: folder.assets.clone(),
            assets_open: folder.assets_open && rel.is_empty(),
        }
    }
}

/// Shown when no project is selected: every project, plus a new-project pill.
#[component]
fn ProjectChooser(app: Signal<AppModel>, mut overlay: Signal<Overlay>) -> Element {
    let projects = app.read().projects.clone();
    rsx! {
        div { class: "files-scroll choose-project",
            p { class: "section-label", "Choose a project" }
            if projects.is_empty() {
                p { class: "empty-note", "Projects are folders Mesa can read, edit and run in." }
            }
            div { class: "choose-cards",
                for project in projects {
                    {
                        let id = project.id.clone();
                        rsx! {
                            ProjectCard {
                                key: "{project.id}",
                                name: project.name.clone(),
                                branch: project.default_branch.clone(),
                                active: false,
                                on_open: move |_| app.read().switch_project(&id),
                                on_long: move |_| {},
                            }
                        }
                    }
                }
                button {
                    class: "project-card project-new",
                    r#type: "button",
                    onclick: move |_| overlay.set(Overlay::NewProject),
                    Icon { name: IconName::Plus, size: 26 }
                    span { "New project" }
                }
            }
        }
    }
}

/// Breadcrumb chips, optional filter field and the file list.
#[component]
fn FilesBody(
    app: Signal<AppModel>,
    mut filter: Signal<String>,
    mut files_search: Signal<bool>,
    crumbs: Vec<(String, String)>,
    needle: String,
    entries: Vec<FileEntry>,
    picked: Vec<String>,
    loading: bool,
    truncated: bool,
    assets: Rc<AssetList>,
    assets_open: bool,
) -> Element {
    let last = crumbs.len().saturating_sub(1);
    let has_assets = last == 0 && !assets.files.is_empty();
    let show_filter = files_search();
    rsx! {
        div { class: "files-scroll",
            div { class: "files-bar",
                div { class: "files-crumbs",
                    for (index, (label, target)) in crumbs.into_iter().enumerate() {
                        Chip {
                            key: "crumb-{target}",
                            label,
                            on: index == last && !assets_open,
                            on_tap: move |_| {
                                app.write().assets_open = false;
                                app.read().list_dir(&target);
                            },
                        }
                    }
                    if has_assets {
                        Chip {
                            label: "Assets",
                            on: assets_open,
                            on_tap: move |_| {
                                app.write().assets_open = true;
                                bridge::send_body(ClientBody::ListAssets);
                            },
                        }
                    }
                }
                button {
                    class: if show_filter { "icon-btn on" } else { "icon-btn" },
                    r#type: "button",
                    title: "Filter files",
                    aria_pressed: show_filter.to_string(),
                    onclick: move |_| files_search.set(!files_search()),
                    Icon { name: IconName::Search, size: 20 }
                }
            }
            if show_filter {
                input {
                    id: FILTER_ID,
                    class: "search-field",
                    r#type: "text",
                    placeholder: "Filter by filename",
                    // It was opened to type into it.
                    onmounted: move |_| {
                        let _ = bridge::focus_selectable(FILTER_ID);
                    },
                    value: "{filter}",
                    oninput: move |event| filter.set(event.value()),
                }
            }
            if assets_open {
                Assets { all: assets, needle }
            } else {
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
                        FileRow {
                            key: "{entry.path}",
                            entry: entry.clone(),
                            picked: picked.contains(&entry.name),
                            picking: !picked.is_empty(),
                            app,
                        }
                    }
                }
                if truncated {
                    p { class: "empty-note", "Listing capped at 2000 entries." }
                }
            }
        }
    }
}

/// `(label, target_rel)` crumbs from the root to the current directory.
pub(crate) fn breadcrumb(rel: &str) -> Vec<(String, String)> {
    let mut crumbs = vec![("All files".to_owned(), String::new())];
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

/// One file or folder. While something is selected, a tap selects too.
#[component]
fn FileRow(entry: FileEntry, picked: bool, picking: bool, mut app: Signal<AppModel>) -> Element {
    let path = entry.path.clone();
    let name = entry.name.clone();
    let held = entry.name.clone();
    let badge = entry.badge.clone();
    let badge_class = match badge.as_str() {
        "M" => "file-badge mod",
        "??" => "file-badge new",
        _ => "file-badge other",
    };
    let is_dir = entry.is_dir;
    let size = if is_dir {
        String::new()
    } else {
        format_size(entry.size_bytes)
    };
    let icon = match (picked, is_dir) {
        (true, _) => IconName::Check,
        (false, true) => IconName::Folder,
        (false, false) => IconName::File,
    };
    let state = if picked { " active" } else { "" };
    let kind = if is_dir { " dir" } else { "" };
    rsx! {
        Press {
            class: format!("list-row file-row{kind}{state}"),
            label: entry.name.clone(),
            on_tap: move |()| {
                if picking {
                    app.write().pick_file(&name);
                } else if is_dir {
                    app.read().list_dir(&path);
                } else if made_kind(&path).is_some() {
                    if let Some(id) = &app.peek().active_project_id {
                        bridge::open_made(&format!("project:{id}/{path}"));
                    }
                } else {
                    app.write().open_file(&path);
                }
            },
            on_long: move |()| app.write().pick_file(&held),
            Tile { icon, square: !is_dir }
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

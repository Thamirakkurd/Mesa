//! What the user can do with the selected files: the bar at the bottom of the Files tab, and
//! the sheets that ask for a place, a name or a yes.

use dioxus::prelude::*;
use mesa_proto::{FileWork, SameName};

use crate::model::{AppModel, FilesGoing};
use crate::ui::files::files_view::breadcrumb;
use crate::ui::kit::icons::{Icon, IconName};
use crate::ui::kit::parts::{FieldLabel, Group, Row, RowEnd};
use crate::ui::kit::sheet::{Sheet, SheetFrame, SheetSize};
use crate::ui::kit::{ActionRow, ActionSheet, Chip};
use crate::ui::programs;
use crate::ui::shell::layers::close_action;
use crate::ui::shell::nav::{use_back_layer, ActionTarget, Nav};

/// "“notes.txt”" or "3 items".
fn these(names: &[String]) -> String {
    match names {
        [name] => format!("“{name}”"),
        names => format!("{} items", names.len()),
    }
}

/// Pictures that the 3D maker can read.
fn shows_a_thing(name: &str) -> bool {
    let kind = name
        .rsplit_once('.')
        .map(|(_, kind)| kind.to_ascii_lowercase());
    kind.is_some_and(|kind| matches!(kind.as_str(), "png" | "jpg" | "jpeg"))
}

/// The bar above the tabs while files are selected.
#[component]
pub fn PickBar(mut app: Signal<AppModel>) -> Element {
    let nav = use_context::<Nav>();
    let (count, busy, picture) = {
        let model = app.read();
        let picture = match model.files_picked.as_slice() {
            [name] if shows_a_thing(name) => Some(model.path_in_folder(name)),
            _ => None,
        };
        (model.files_picked.len(), model.files_busy, picture)
    };
    let ask = move |target: ActionTarget| {
        let mut action = nav.action;
        action.set(Some(target));
    };
    rsx! {
        div { class: "pickbar",
            if let Some(doing) = busy {
                span { class: "pickbar-busy",
                    Icon { name: IconName::Spinner, size: 20, class: "icon-spin" }
                    "{doing}…"
                }
            } else {
                PickButton {
                    icon: IconName::Close,
                    label: count.to_string(),
                    title: "Select nothing",
                    on_tap: move |()| app.write().files_picked.clear(),
                }
                PickButton {
                    icon: IconName::Copy,
                    label: "Copy",
                    title: "Copy to a project",
                    on_tap: move |()| app.write().ask_where(false),
                }
                PickButton {
                    icon: IconName::Move,
                    label: "Move",
                    title: "Move to a project",
                    on_tap: move |()| app.write().ask_where(true),
                }
                PickButton {
                    icon: IconName::Download,
                    label: "Save",
                    title: "Save on the phone",
                    on_tap: move |()| app.write().work_on_picked("Saving", FileWork::Save),
                }
                if let Some(rel) = picture {
                    PickButton {
                        icon: IconName::Cube,
                        label: "3D",
                        title: "Make a 3D model from it",
                        on_tap: move |()| {
                            app.write().files_picked.clear();
                            programs::make_shape(app, nav, rel.clone());
                        },
                    }
                }
                if count == 1 {
                    PickButton {
                        icon: IconName::Edit,
                        label: "Rename",
                        title: "Rename",
                        on_tap: move |()| ask(ActionTarget::RenameFile),
                    }
                }
                PickButton {
                    icon: IconName::Trash,
                    label: "Delete",
                    title: "Delete",
                    on_tap: move |()| ask(ActionTarget::DeleteFiles),
                }
            }
        }
    }
}

#[component]
fn PickButton(
    icon: IconName,
    label: String,
    title: &'static str,
    on_tap: EventHandler<()>,
) -> Element {
    rsx! {
        button {
            class: "pick",
            r#type: "button",
            title,
            aria_label: title,
            onclick: move |_| on_tap.call(()),
            Icon { name: icon, size: 22 }
            span { "{label}" }
        }
    }
}

/// Asks for the project and the folder that the selected files go to.
#[component]
pub fn GoingSheet(mut app: Signal<AppModel>) -> Element {
    let close = use_callback(move |()| app.write().files_going = None);
    use_back_layer(true, close);
    let model = app.read();
    let going = model.files_going.clone().unwrap_or_default();
    if !going.same_names.is_empty() {
        return rsx! { SameNamesSheet { app, names: going.same_names, close } };
    }
    let projects: Vec<(String, String)> = model
        .projects
        .iter()
        .map(|project| (project.id.clone(), project.name.clone()))
        .collect();
    let FilesGoing {
        moving,
        project_id,
        rel,
        folders,
        ..
    } = going;
    let word = if moving { "Move" } else { "Copy" };
    let title = format!("{word} {}", these(&model.files_picked));
    let ready = folders.is_some();
    rsx! {
        Sheet { title, on_close: close,
            FieldLabel { text: "Project".to_owned() }
            div { class: "files-crumbs",
                for (id, name) in projects {
                    Chip {
                        key: "{id}",
                        label: name,
                        on: id == project_id,
                        on_tap: move |()| app.write().look_at_target(&id, ""),
                    }
                }
            }
            FieldLabel { text: "Folder".to_owned() }
            div { class: "files-crumbs",
                for (label, target) in breadcrumb(&rel) {
                    Chip {
                        key: "{target}",
                        label,
                        on: target == rel,
                        on_tap: {
                            let project_id = project_id.clone();
                            move |()| app.write().look_at_target(&project_id, &target)
                        },
                    }
                }
            }
            button {
                class: "btn primary going-here",
                r#type: "button",
                disabled: !ready,
                onclick: move |_| app.write().bring_files(SameName::Ask),
                "{word} here"
            }
            if let Some(folders) = folders {
                Group {
                    for folder in folders {
                        Row {
                            key: "{folder.path}",
                            icon: IconName::Folder,
                            label: folder.name.clone(),
                            end: RowEnd::Chevron,
                            on_tap: {
                                let project_id = project_id.clone();
                                move |()| app.write().look_at_target(&project_id, &folder.path)
                            },
                        }
                    }
                }
            } else {
                p { class: "empty-note", "Loading…" }
            }
        }
    }
}

/// Files of these names are already there.
#[component]
fn SameNamesSheet(mut app: Signal<AppModel>, names: Vec<String>, close: Callback<()>) -> Element {
    let title = match names.as_slice() {
        [name] => format!("“{name}” is already there"),
        names => format!("{} names are already there", names.len()),
    };
    rsx! {
        ActionSheet { title, on_close: close,
            ActionRow {
                label: "Keep both".to_owned(),
                danger: false,
                on_tap: move |()| app.write().bring_files(SameName::KeepBoth),
            }
            ActionRow {
                label: "Skip".to_owned(),
                danger: false,
                on_tap: move |()| app.write().bring_files(SameName::Skip),
            }
            ActionRow {
                label: "Replace".to_owned(),
                danger: true,
                on_tap: move |()| app.write().bring_files(SameName::Replace),
            }
        }
    }
}

#[component]
pub fn RenameFileSheet(mut app: Signal<AppModel>) -> Element {
    let name = app.peek().files_picked.first().cloned().unwrap_or_default();
    rsx! {
        NameSheet {
            title: "Rename",
            name,
            on_name: move |to| app.write().work_on_picked("Renaming", FileWork::Rename { to }),
        }
    }
}

#[component]
pub fn NewFolderSheet(app: Signal<AppModel>) -> Element {
    rsx! {
        NameSheet {
            title: "New folder",
            name: String::new(),
            on_name: move |name| {
                app.peek().work_on_files(Vec::new(), FileWork::NewFolder { name });
            },
        }
    }
}

/// Asks for a name. Nothing happens when it is empty or stays the same.
#[component]
fn NameSheet(title: &'static str, name: String, on_name: EventHandler<String>) -> Element {
    let nav = use_context::<Nav>();
    let before = name.clone();
    let mut text = use_signal(|| name);
    let save = move |()| {
        let name = text.peek().trim().to_owned();
        if !name.is_empty() && name != before {
            on_name.call(name);
        }
        close_action(nav);
    };
    rsx! {
        SheetFrame {
            title: title.to_owned(),
            size: SheetSize::Auto,
            confirm: true,
            on_close: move |()| close_action(nav),
            on_confirm: save,
            input {
                class: "text-input",
                r#type: "text",
                autocapitalize: "off",
                placeholder: "Name",
                value: "{text}",
                oninput: move |event| text.set(event.value()),
            }
        }
    }
}

#[component]
pub fn DeleteFilesSheet(mut app: Signal<AppModel>) -> Element {
    let nav = use_context::<Nav>();
    let title = format!(
        "Delete {}? This cannot be undone.",
        these(&app.peek().files_picked)
    );
    rsx! {
        ActionSheet { title, on_close: move |()| close_action(nav),
            ActionRow {
                label: "Delete".to_owned(),
                danger: true,
                on_tap: move |()| {
                    app.write().work_on_picked("Deleting", FileWork::Delete);
                    close_action(nav);
                },
            }
        }
    }
}

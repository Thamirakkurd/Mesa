//! Skills Hub sheet: Discover catalog, installed skills and the create/import tab.
//!
//! Only non-secret metadata lives in the UI model. Inspecting a skill fetches
//! its full `SKILL.md` from the daemon on demand and never caches it locally.

use dioxus::prelude::*;
use mesa_proto::{ClientBody, SKILL_CATEGORIES};

use crate::bridge;
use crate::model::AppModel;
use crate::ui::kit::parts::Segmented;
use crate::ui::kit::sheet::Sheet;
use crate::ui::shell::nav::use_back_layer;
use crate::ui::shell::overlay::Overlay;

#[component]
pub fn SkillsHubSheet(app: Signal<AppModel>, mut overlay: Signal<Overlay>) -> Element {
    let mut tab = use_signal(|| 0usize);
    let installed = app.read().skills.len();
    let notice = app.read().notice.clone();
    let skill_notice = notice.filter(|notice| notice.scope == "skills");
    rsx! {
        Sheet {
            title: "Skills Hub".to_string(),
            on_close: move |_| overlay.set(Overlay::None),
            div { class: "skills-sheet",
                div { class: "skill-tabs",
                    Segmented {
                        label: "Skills".to_owned(),
                        options: vec!["Discover".to_owned(), format!("Installed ({installed})"), "Add".to_owned()],
                        selected: tab(),
                        on_select: move |index| tab.set(index),
                    }
                }
                if let Some(note) = skill_notice {
                    p {
                        class: if note.ok { "status-badge ok" } else { "field-warn" },
                        "{note.text}"
                    }
                }
                div { class: "skill-pane", hidden: tab() != 0, DiscoverTab { app } }
                if tab() == 1 {
                    div { class: "skill-pane", InstalledTab { app } }
                }
                // Retain in-progress Markdown and import URLs when browsing.
                div { class: "skill-pane", hidden: tab() != 2, CreateTab {} }
            }
        }
    }
}

/// Searchable, category-filtered one-tap catalog.
#[component]
fn DiscoverTab(app: Signal<AppModel>) -> Element {
    let mut query = use_signal(String::new);
    let mut category = use_signal(|| "All".to_owned());
    let catalog = app.read().skill_catalog.clone();
    let installed: Vec<String> = app
        .read()
        .skills
        .iter()
        .map(|row| row.slug.clone())
        .collect();
    let search = query.read().trim().to_ascii_lowercase();
    let selected = category();
    let rows: Vec<_> = catalog
        .into_iter()
        .filter(|skill| selected == "All" || skill.category == selected)
        .filter(|skill| {
            search.is_empty()
                || skill.name.to_ascii_lowercase().contains(&search)
                || skill.description.to_ascii_lowercase().contains(&search)
                || skill.slug.contains(&search)
        })
        .collect();
    rsx! {
        div { class: "skill-discover",
            input {
                class: "menu-filter",
                aria_label: "Search skills",
                r#type: "search",
                placeholder: "Search skills",
                value: "{query()}",
                oninput: move |event| query.set(event.value()),
            }
            div { class: "skill-categories", role: "group", aria_label: "Category",
                for name in SKILL_CATEGORIES {
                    button {
                        key: "{name}",
                        class: if selected == name { "level-pill on" } else { "level-pill" },
                        r#type: "button",
                        aria_pressed: (selected == name).to_string(),
                        onclick: move |_| category.set(name.to_owned()),
                        "{name}"
                    }
                }
            }
            if rows.is_empty() {
                p { class: "mcp-detail", "No skills match this filter." }
            }
            for skill in rows {
                div { key: "{skill.slug}", class: "skill-row",
                    div { class: "skill-row-text",
                        strong { "{skill.name}" }
                        span { class: "skill-category", "{skill.category}" }
                        p { class: "skill-description", "{skill.description}" }
                    }
                    if installed.contains(&skill.slug) {
                        span { class: "status-badge ok", "Installed" }
                    } else {
                        button {
                            class: "btn",
                            r#type: "button",
                            onclick: move |_| bridge::send_body(ClientBody::InstallCatalogSkill {
                                slug: skill.slug.clone(),
                            }),
                            "Install"
                        }
                    }
                }
            }
        }
    }
}

/// Installed rows with toggle, inspect, update and uninstall actions.
#[component]
fn InstalledTab(mut app: Signal<AppModel>) -> Element {
    let rows = app.read().skills.clone();
    let detail = app.read().skill_detail.clone();
    let close = use_callback(move |()| app.write().skill_detail = None);
    use_back_layer(detail.is_some(), close);
    let depth = usize::from(detail.is_some());
    let detail_view = detail.map(|detail| {
        let scripts = if detail.scripts.is_empty() {
            String::new()
        } else {
            format!("scripts: {}", detail.scripts.join(", "))
        };
        let references = if detail.references.is_empty() {
            String::new()
        } else {
            format!("references: {}", detail.references.join(", "))
        };
        (detail, scripts, references)
    });
    rsx! {
        div { class: "skill-installed", "data-nav-depth": "{depth}",
            if let Some((detail, scripts, references)) = detail_view {
                div { class: "skill-detail",
                    div { class: "row",
                        strong { "{detail.slug}" }
                        button {
                            class: "btn ghost",
                            r#type: "button",
                            onclick: move |_| close.call(()),
                            "Back to installed"
                        }
                    }
                    pre { class: "skill-md-pre", "{detail.raw_markdown}" }
                    if !scripts.is_empty() {
                        p { class: "mcp-detail", "{scripts}" }
                    }
                    if !references.is_empty() {
                        p { class: "mcp-detail", "{references}" }
                    }
                }
            } else if rows.is_empty() {
                p { class: "mcp-detail", "No skills installed yet." }
            } else {
                for skill in rows {
                    SkillRowView { key: "{skill.slug}", skill }
                }
            }
        }
    }
}

/// One installed skill row.
#[component]
fn SkillRowView(skill: mesa_proto::SkillSummary) -> Element {
    let slug = skill.slug.clone();
    let update_slug = slug.clone();
    let remove_slug = slug.clone();
    let toggle_slug = slug.clone();
    let mut removing = use_signal(|| false);
    let cancel = use_callback(move |()| removing.set(false));
    use_back_layer(removing(), cancel);
    let enabled = skill.enabled;
    let source = !skill.source_url.is_empty();
    rsx! {
        div { class: "skill-row",
            div { class: "skill-row-text",
                div { class: "row",
                    strong { "{skill.name}" }
                    span {
                        class: if enabled { "status-badge ok" } else { "status-badge" },
                        if enabled { "Active" } else { "Disabled" }
                    }
                }
                p { class: "skill-description", "{skill.description}" }
            }
            if removing() {
                div { class: "skill-actions", role: "alert",
                    button {
                        class: "btn ghost",
                        r#type: "button",
                        onclick: move |_| cancel.call(()),
                        "Keep"
                    }
                    button {
                        class: "btn danger",
                        r#type: "button",
                        onclick: move |_| {
                            bridge::send_body(ClientBody::UninstallSkill { slug: remove_slug.clone() });
                            cancel.call(());
                        },
                        "Confirm uninstall"
                    }
                }
            } else {
                div { class: "skill-actions",
                    button {
                        class: "btn ghost",
                        r#type: "button",
                        onclick: move |_| bridge::send_body(ClientBody::ToggleSkill {
                            slug: toggle_slug.clone(), enabled: !enabled,
                        }),
                        if enabled { "Disable" } else { "Enable" }
                    }
                    button {
                        class: "btn ghost",
                        r#type: "button",
                        onclick: move |_| bridge::send_body(ClientBody::InspectSkill {
                            slug: slug.clone(),
                        }),
                        "Inspect"
                    }
                    if source {
                        button {
                            class: "btn ghost",
                            r#type: "button",
                            onclick: move |_| bridge::send_body(ClientBody::UpdateSkill {
                                slug: update_slug.clone(),
                            }),
                            "Update"
                        }
                    }
                    button {
                        class: "btn danger",
                        r#type: "button",
                        onclick: move |_| removing.set(true),
                        "Uninstall…"
                    }
                }
            }
        }
    }
}

/// Inline creation, GitHub/URL import and local `SKILL.md` file import form.
#[component]
fn CreateTab() -> Element {
    let mut mode = use_signal(|| 0usize);
    rsx! {
        div { class: "skill-create",
            Segmented {
                label: "Add a skill".to_owned(),
                options: vec![
                    "Write".to_owned(),
                    "From URL".to_owned(),
                    "From file".to_owned(),
                ],
                selected: mode(),
                on_select: move |index| mode.set(index),
            }
            div { hidden: mode() != 0, CustomForm {} }
            div { hidden: mode() != 1, ImportForm {} }
            div { hidden: mode() != 2, ImportFileForm {} }
        }
    }
}

/// Fields for the inline SKILL.md editor.
#[component]
fn CustomForm() -> Element {
    let mut slug = use_signal(String::new);
    let mut name = use_signal(String::new);
    let mut description = use_signal(String::new);
    let mut category = use_signal(|| "General".to_owned());
    let mut body = use_signal(String::new);
    rsx! {
        div { class: "skill-form",
            input { class: "field-input", r#type: "text", placeholder: "slug (lowercase)",
                value: "{slug()}", oninput: move |e| slug.set(e.value()) }
            input { class: "field-input", r#type: "text", placeholder: "Name",
                value: "{name()}", oninput: move |e| name.set(e.value()) }
            input { class: "field-input", r#type: "text", placeholder: "Description",
                value: "{description()}", oninput: move |e| description.set(e.value()) }
            input { class: "field-input", r#type: "text", placeholder: "Category",
                value: "{category()}", oninput: move |e| category.set(e.value()) }
            textarea { class: "skill-body-input", rows: "8", placeholder: "# Markdown body",
                value: "{body()}", oninput: move |e| body.set(e.value()) }
            button {
                class: "btn primary",
                r#type: "button",
                onclick: move |_| bridge::send_body(ClientBody::CreateCustomSkill {
                    slug: slug.read().trim().to_owned(),
                    name: name.read().trim().to_owned(),
                    description: description.read().trim().to_owned(),
                    category: category.read().trim().to_owned(),
                    body: body.read().clone(),
                }),
                "Create skill"
            }
        }
    }
}

/// Import a skill from a GitHub repo/tree URL or a raw SKILL.md URL.
#[component]
fn ImportForm() -> Element {
    let mut url = use_signal(String::new);
    rsx! {
        div { class: "skill-form",
            input { class: "field-input", r#type: "url",
                placeholder: "owner/repo or https://github.com/owner/repo/tree/main/skills/foo",
                value: "{url()}", oninput: move |e| url.set(e.value()) }
            button {
                class: "btn primary",
                r#type: "button",
                onclick: move |_| bridge::send_body(ClientBody::ImportSkillFromUrl {
                    url: url.read().trim().to_owned(),
                }),
                "Import skill"
            }
        }
    }
}

/// Import a local `SKILL.md` file through the Android file picker.
#[component]
fn ImportFileForm() -> Element {
    rsx! {
        div { class: "skill-form",
            p { class: "mcp-detail",
                "Choose a SKILL.md file from your device. Frontmatter (name and description) is read automatically."
            }
            button {
                class: "btn primary",
                r#type: "button",
                onclick: move |_| bridge::send_body(ClientBody::ImportSkillFromFile),
                "Choose SKILL.md file…"
            }
        }
    }
}

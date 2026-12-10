//! Skills Hub sheet: Discover catalog, installed skills and the create/import tab.
//!
//! Only non-secret metadata lives in the UI model. Inspecting a skill fetches
//! its full `SKILL.md` from the daemon on demand and never caches it locally.

use dioxus::prelude::*;
use mesa_proto::{ClientBody, SKILL_CATEGORIES};

use crate::app_model::AppModel;
use crate::bridge;
use crate::components::overlay::Overlay;
use crate::components::sheet::Sheet;

const TABS: [&str; 3] = ["Discover", "Installed", "+"];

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
                div { class: "pill-row skill-tabs",
                    for (index, label) in TABS.into_iter().enumerate() {
                        button {
                            key: "{label}",
                            class: if tab() == index { "level-pill on" } else { "level-pill" },
                            r#type: "button",
                            onclick: move |_| tab.set(index),
                            if label == "Installed" { "{label} ({installed})" } else { "{label}" }
                        }
                    }
                }
                if let Some(note) = skill_notice {
                    p {
                        class: if note.ok { "status-badge ok" } else { "field-warn" },
                        "{note.text}"
                    }
                }
                match tab() {
                    0 => rsx! { DiscoverTab { app } },
                    1 => rsx! { InstalledTab { app } },
                    _ => rsx! { CreateTab {} },
                }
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
                class: "skill-search",
                r#type: "search",
                placeholder: "Search skills",
                value: "{query()}",
                oninput: move |event| query.set(event.value()),
            }
            div { class: "pill-row",
                for name in SKILL_CATEGORIES {
                    button {
                        key: "{name}",
                        class: if selected == name { "level-pill on" } else { "level-pill" },
                        r#type: "button",
                        onclick: move |_| category.set(name.to_owned()),
                        "{name}"
                    }
                }
            }
            if rows.is_empty() {
                p { class: "mcp-detail", "No skills match this filter." }
            }
            for skill in rows {
                div { class: "skill-row",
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
        div { class: "skill-installed",
            if rows.is_empty() {
                p { class: "mcp-detail", "No skills installed yet." }
            }
            for skill in rows {
                SkillRowView { skill }
            }
            if let Some((detail, scripts, references)) = detail_view {
                div { class: "skill-detail",
                    div { class: "row",
                        strong { "{detail.slug}" }
                        button {
                            class: "btn ghost",
                            r#type: "button",
                            onclick: move |_| app.write().skill_detail = None,
                            "Close"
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
                    onclick: move |_| bridge::send_body(ClientBody::UninstallSkill {
                        slug: remove_slug.clone(),
                    }),
                    "Uninstall"
                }
            }
        }
    }
}

/// Inline creation and GitHub/URL import form.
#[component]
fn CreateTab() -> Element {
    let mut mode = use_signal(|| false);
    rsx! {
        div { class: "skill-create",
            div { class: "pill-row",
                button {
                    class: if !mode() { "level-pill on" } else { "level-pill" },
                    r#type: "button",
                    onclick: move |_| mode.set(false),
                    "Create custom"
                }
                button {
                    class: if mode() { "level-pill on" } else { "level-pill" },
                    r#type: "button",
                    onclick: move |_| mode.set(true),
                    "Import from URL"
                }
            }
            if mode() {
                ImportForm {}
            } else {
                CustomForm {}
            }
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

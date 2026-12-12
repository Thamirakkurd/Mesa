//! The Model sheet: run mode, every provider's models, the thinking level
//! and the harness permission mode in one place.

use std::collections::HashMap;

use dioxus::prelude::*;
use mesa_proto::{
    resolve_grouped_slug, thinking_level_pill, ClientBody, GroupedHarnessModel, HarnessId,
    HarnessOp, ThinkingLevel,
};

use crate::app_model::{AppModel, ModelSelection};
use crate::bridge;
use crate::components::mod_menu::ModMenu;
use crate::components::nav::{Nav, SettingsPage};
use crate::components::overlay::Overlay;
use crate::components::sheet::{SheetFrame, SheetSize};

/// One rendered row of the harness model list.
struct HarnessRow {
    slug: String,
    label: String,
    /// Muted slug shown only when two base models share a display name.
    sub: String,
    selected: bool,
}

#[component]
pub fn ModelPicker(mut overlay: Signal<Overlay>, app: Signal<AppModel>) -> Element {
    let nav = use_context::<Nav>();
    let options = app.read().model_options();
    let selection = app.read().selection.clone();
    let flags: HashMap<String, (bool, bool)> = app
        .read()
        .providers
        .iter()
        .map(|provider| {
            (
                provider.config.provider_id.clone(),
                (
                    provider.has_api_key,
                    provider.config.base_url.trim().is_empty(),
                ),
            )
        })
        .collect();
    let harness = HarnessId::parse(&selection.provider_id);
    let harness_info = harness.and_then(|id| app.read().harnesses.get(&id).cloned());
    let current_mode = harness_info
        .as_ref()
        .map(|info| info.permission_mode.clone())
        .unwrap_or_default();
    let model_override = harness_info
        .as_ref()
        .map(|info| info.model_override.clone())
        .unwrap_or_default();
    let modes: &[&str] = harness.map(HarnessId::permission_modes).unwrap_or(&[]);
    // Rows per group: a harness with discovered models shows one clean
    // base-model row each, never a row per thinking level.
    let rows: HashMap<String, Vec<HarnessRow>> = options
        .iter()
        .map(|group| {
            let grouped = HarnessId::parse(&group.provider_id)
                .map(|id| app.read().grouped_harness_models(id))
                .unwrap_or_default();
            let rows = if grouped.is_empty() {
                flat_rows(&group.models, &group.provider_id, &selection)
            } else {
                harness_rows(&grouped, &group.provider_id, &selection)
            };
            (group.provider_id.clone(), rows)
        })
        .collect();
    rsx! {
        SheetFrame {
            title: "Model".to_owned(),
            size: SheetSize::Full,
            confirm: true,
            on_close: move |_| overlay.set(Overlay::None),
            on_confirm: move |_| overlay.set(Overlay::None),
            div { class: "model-sheet",
            div { class: "menu-group",
                div { class: "menu-group-title", "Run mode" }
                ModMenu { app, compact: true }
            }
            for group in options {
                div { class: "menu-group",
                    div { class: "menu-group-title",
                        "{group.label}"
                        if let Some(tag) = group.tag.as_ref() {
                            span { class: "no-key", " · {tag}" }
                        }
                        if let Some(&(has_key, empty_base)) = flags.get(&group.provider_id) {
                            if !has_key && group.provider_id != "custom" {
                                span { class: "no-key", " · no key" }
                            }
                            if group.provider_id == "custom" && empty_base {
                                span { class: "no-key", " · no base URL" }
                            }
                        }
                    }
                    for row in rows.get(&group.provider_id).into_iter().flatten() {
                        {harness_row(app, overlay, &group.provider_id, row)}
                    }
                }
            }
            div { class: "menu-group",
                div { class: "menu-group-title", "Session approvals" }
                button {
                    class: "menu-item",
                    r#type: "button",
                    onclick: move |_| {
                        app.write().reset_session_approvals();
                        overlay.set(Overlay::None);
                    },
                    span { class: "menu-item-label", "Reset session approvals" }
                }
            }
            {thinking_control(app, &selection)}
            if let Some(id) = harness {
                {permission_group(id, &current_mode, &model_override, modes)}
            }
            button {
                class: "menu-item menu-note",
                r#type: "button",
                onclick: move |_| {
                    overlay.set(Overlay::None);
                    nav.open_settings(app, SettingsPage::Providers);
                },
                "Providers & Models…"
            }
            }
        }
    }
}

/// Plain rows for one provider, or for a harness without a model table.
fn flat_rows(models: &[String], provider_id: &str, selection: &ModelSelection) -> Vec<HarnessRow> {
    models
        .iter()
        .map(|model| HarnessRow {
            slug: model.clone(),
            label: model.clone(),
            sub: String::new(),
            selected: selection.provider_id == provider_id && selection.model_id == *model,
        })
        .collect()
}

/// The single `Default` row plus one clean row per discovered base model.
fn harness_rows(
    models: &[GroupedHarnessModel],
    provider_id: &str,
    selection: &ModelSelection,
) -> Vec<HarnessRow> {
    let owned = selection.provider_id == provider_id;
    let mut rows = vec![HarnessRow {
        slug: "default".to_owned(),
        label: "Default".to_owned(),
        sub: String::new(),
        selected: owned && matches!(selection.model_id.trim(), "" | "default"),
    }];
    rows.extend(models.iter().map(|group| {
        let duplicate = models
            .iter()
            .filter(|other| other.base_slug != group.base_slug)
            .any(|other| other.display_name == group.display_name);
        let current = group
            .variants
            .iter()
            .find(|variant| variant.slug == selection.model_id)
            .map(|variant| variant.level.as_str())
            .unwrap_or("high");
        HarnessRow {
            slug: resolve_grouped_slug(group, current),
            label: group.display_name.clone(),
            sub: if duplicate {
                group.base_slug.clone()
            } else {
                String::new()
            },
            selected: owned
                && group
                    .variants
                    .iter()
                    .any(|variant| variant.slug == selection.model_id),
        }
    }));
    rows
}

/// One picker row: selects the exact slug and closes the sheet.
fn harness_row(
    mut app: Signal<AppModel>,
    mut overlay: Signal<Overlay>,
    provider_id: &str,
    row: &HarnessRow,
) -> Element {
    let slug = row.slug.clone();
    let label = row.label.clone();
    let sub = row.sub.clone();
    let selected = row.selected;
    let key = slug.clone();
    let provider = provider_id.to_owned();
    let show_sub = !sub.is_empty();
    rsx! {
        button {
            key: "{key}",
            class: if selected { "menu-item selected" } else { "menu-item" },
            r#type: "button",
            onclick: move |_| {
                app.write().select_model(&provider, &slug);
                overlay.set(Overlay::None);
            },
            span { class: "menu-item-label", "{label}" }
            if show_sub {
                span { class: "menu-sub", "{sub}" }
            }
        }
    }
}

/// The single compact thinking control shared by every selected model.
fn thinking_control(app: Signal<AppModel>, selection: &ModelSelection) -> Element {
    if HarnessId::parse(&selection.provider_id).is_some() {
        return harness_thinking_pills(app, selection);
    }
    api_thinking_pills(app, selection)
}

/// Only the levels the selected base model actually advertises.
fn harness_thinking_pills(app: Signal<AppModel>, selection: &ModelSelection) -> Element {
    let Some(group) = app.read().selected_grouped_model() else {
        return rsx! {};
    };
    let current = group
        .variants
        .iter()
        .find(|variant| variant.slug == selection.model_id)
        .map(|variant| variant.level.clone())
        .unwrap_or_default();
    // An ungrouped model has no thinking suffix: no control at all.
    if current.is_empty() {
        return rsx! {};
    }
    let provider = selection.provider_id.clone();
    rsx! {
        div { class: "menu-group",
            div { class: "menu-group-title", "Thinking level" }
            div { class: "pill-row",
                for level in mesa_proto::THINKING_LEVELS {
                    {
                        let supported = group.variants.iter().any(|variant| variant.level == level);
                        level_pill(
                            app,
                            provider.clone(),
                            group.clone(),
                            level,
                            current == level,
                            supported,
                        )
                    }
                }
            }
        }
    }
}

fn level_pill(
    mut app: Signal<AppModel>,
    provider: String,
    group: GroupedHarnessModel,
    level: &'static str,
    active: bool,
    supported: bool,
) -> Element {
    let slug = resolve_grouped_slug(&group, level);
    let label = thinking_level_pill(level).to_owned();
    let key = slug.clone();
    rsx! {
        button {
            key: "{key}",
            class: if active { "level-pill on" } else { "level-pill" },
            r#type: "button",
            disabled: !supported,
            title: if supported { "" } else { "Not offered for this model" },
            onclick: move |_| app.write().select_model(&provider, &slug),
            "{label}"
        }
    }
}

/// API providers keep the five budget tiers on the same compact control.
/// `XHigh` is disabled unless the provider accepts it: Anthropic budgets
/// and Gemini (clamped to its ceiling) do; OpenAI-compatible reasoning
/// effort values top out at `high`, so the pill is not offered there.
fn api_thinking_pills(mut app: Signal<AppModel>, selection: &ModelSelection) -> Element {
    let current = app.read().thinking;
    let xhigh_offered = matches!(selection.provider_id.as_str(), "anthropic" | "gemini");
    let mut pills: Vec<(ThinkingLevel, &'static str, bool, bool)> = Vec::new();
    for level in [
        ThinkingLevel::Off,
        ThinkingLevel::Low,
        ThinkingLevel::Medium,
        ThinkingLevel::High,
        ThinkingLevel::XHigh,
    ] {
        let supported = level != ThinkingLevel::XHigh || xhigh_offered;
        pills.push((level, level.label(), level == current, supported));
    }
    rsx! {
        div { class: "menu-group",
            div { class: "menu-group-title", "Thinking level" }
            div { class: "pill-row",
                for (level, label, active, supported) in pills {
                    button {
                        key: "{label}",
                        class: if active { "level-pill on" } else { "level-pill" },
                        r#type: "button",
                        disabled: !supported,
                        title: if supported { "" } else { "Not offered for this model" },
                        onclick: move |_| app.write().set_thinking(level),
                        "{label}"
                    }
                }
            }
        }
    }
}

fn permission_group(
    id: HarnessId,
    current_mode: &str,
    model_override: &str,
    modes: &[&str],
) -> Element {
    let current = current_mode.to_owned();
    let override_model = model_override.to_owned();
    let modes: Vec<String> = modes.iter().map(|mode| (*mode).to_owned()).collect();
    rsx! {
        div { class: "menu-group",
            div { class: "menu-group-title", "Permission mode" }
            select {
                class: "input",
                value: "{current}",
                onchange: move |event| bridge::send_body(ClientBody::HarnessCommand {
                    harness: id,
                    op: HarnessOp::SetPrefs {
                        permission_mode: event.value(),
                        model_override: override_model.clone(),
                    },
                }),
                option {
                    value: "",
                    selected: current.is_empty(),
                    "CLI default"
                }
                for mode in modes {
                    option {
                        value: "{mode}",
                        selected: current == mode,
                        "{mode}"
                    }
                }
            }
            if id == HarnessId::Claude {
                p { class: "menu-note",
                    "Scoped to the active project; may be refused when running as root."
                }
            }
        }
    }
}

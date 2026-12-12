//! Model sheet behind the composer pill: a vertical scroll-snap wheel with
//! a highlighted center band. Tabs select the run mode — Model (Single),
//! Orchestrator, Table — staying in sync with whatever
//! [`AppModel::composer_mode`] derives (`table_mode` /
//! `sectioned_settings.enabled`), the same state the old `ModMenu` drove.
//! This file owns the selection dispatch the deleted header picker had:
//! API providers keep the five budget tiers, harnesses keep their grouped
//! thinking slugs, and appending/setting thinking persists through
//! [`AppModel::select_model`]/[`AppModel::set_thinking`].

use std::collections::HashMap;

use dioxus::prelude::*;
use mesa_proto::{
    format_usd, resolve_grouped_slug, ClientBody, HarnessId, OrchestratorPipeline, TableSeatRef,
    ThinkingLevel, TABLE_MAX_SEATS, TABLE_MIN_SEATS,
};

use crate::app_model::{AppModel, ComposerMode};
use crate::bridge;
use crate::components::overlay::Overlay;
use crate::components::sheet::Sheet;

/// Ordinal of a thinking tier on the Off→XHigh track (no `order()` exists
/// on the proto enum). Used to fill the dot glyphs and the slider
/// `aria-valuenow`.
fn effort_order(level: ThinkingLevel) -> usize {
    match level {
        ThinkingLevel::Off => 0,
        ThinkingLevel::Low => 1,
        ThinkingLevel::Medium => 2,
        ThinkingLevel::High => 3,
        ThinkingLevel::XHigh => 4,
    }
}

/// Tabs of the sheet; mapped onto [`ComposerMode`] so the composer pill and
/// this sheet never disagree.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PickerTab {
    Model,
    Orchestrator,
    Table,
}

impl PickerTab {
    fn label(self) -> &'static str {
        match self {
            PickerTab::Model => "Model",
            PickerTab::Orchestrator => "Orchestrator",
            PickerTab::Table => "Table",
        }
    }

    fn mode(self) -> ComposerMode {
        match self {
            PickerTab::Model => ComposerMode::Single,
            PickerTab::Orchestrator => ComposerMode::Orchestrator,
            PickerTab::Table => ComposerMode::Table,
        }
    }

    fn from_mode(mode: ComposerMode) -> PickerTab {
        match mode {
            ComposerMode::Single => PickerTab::Model,
            ComposerMode::Orchestrator => PickerTab::Orchestrator,
            PickerTab::Table => PickerTab::Table,
        }
    }
}

/// One priced row of the wheel: a configured model plus its effort slider.
#[derive(Debug, Clone, PartialEq)]
struct WheelRow {
    provider_id: String,
    model_id: String,
    /// Human label (harness display names differ from the slug).
    label: String,
    /// Inline rule hint under the name (tag/price/capability).
    hint: String,
    supports_thinking: bool,
    offered_levels: Vec<ThinkingLevel>,
    active: bool,
}

/// Wheel group: a named section with its rows in picker order.
#[derive(Debug, Clone, PartialEq)]
struct WheelSection {
    title: String,
    rows: Vec<WheelRow>,
}

/// Order the wheel sections: API providers in picker order, then CLI
/// harnesses (ready ones only — `in_model_picker` keeps installed pickers),
/// then Local GGUF last.
pub fn wheel_sections(app: &AppModel, usage: &HashMap<String, u64>) -> Vec<WheelSection> {
    let selection = &app.selection;
    let mut api: Vec<WheelSection> = Vec::new();
    let mut cli: Vec<WheelSection> = Vec::new();
    let mut local: Vec<WheelSection> = Vec::new();
    for group in app.model_options() {
        let provider_id = group.provider_id.clone();
        if let Some(id) = HarnessId::parse(&provider_id) {
            let info = app.harnesses.get(&id);
            if !info.is_some_and(|info| info.in_model_picker()) {
                continue;
            }
            let grouped = app.grouped_harness_models(id);
            let mut rows: Vec<WheelRow> = Vec::new();
            if grouped.is_empty() {
                for model in &group.models {
                    rows.push(WheelRow {
                        provider_id: provider_id.clone(),
                        model_id: model.clone(),
                        label: model.clone(),
                        hint: group.tag.clone().unwrap_or_default(),
                        supports_thinking: false,
                        offered_levels: Vec::new(),
                        active: selection.provider_id == provider_id
                            && selection.model_id == *model,
                    });
                }
            } else {
                // One clean row per base model; its variant slugs carry
                // the effort (the effort slider steps between them).
                let current_slug = selection.model_id.clone();
                for entry in &grouped {
                    let offered: Vec<ThinkingLevel> = entry
                        .variants
                        .iter()
                        .filter_map(|variant| effort_step(index_of(&variant.level), true))
                        .collect();
                    let row_slug = current_slug.clone();
                    rows.push(WheelRow {
                        provider_id: provider_id.clone(),
                        model_id: row_slug,
                        label: entry.display_name.clone(),
                        hint: String::new(),
                        supports_thinking: offered.len() > 1,
                        offered_levels: offered,
                        active: entry
                            .variants
                            .iter()
                            .any(|variant| variant.slug == selection.model_id),
                    });
                }
            }
            if !rows.is_empty() {
                cli.push(WheelSection {
                    title: group.label.clone(),
                    rows,
                });
            }
            continue;
        }
        let is_local = provider_id == mesa_proto::LOCAL_GGUF_PROVIDER_ID;
        let xhigh_offered = matches!(provider_id.as_str(), "anthropic" | "gemini");
        let mut rows: Vec<WheelRow> = Vec::new();
        for model in &group.models {
            let hint = row_hint(&group.tag, usage.get(&format!("{provider_id}/{model}")));
            rows.push(WheelRow {
                provider_id: provider_id.clone(),
                model_id: model.clone(),
                label: model.clone(),
                hint,
                supports_thinking: !is_local,
                offered_levels: offered_levels(xhigh_offered),
                active: selection.provider_id == provider_id && selection.model_id == *model,
            });
        }
        if rows.is_empty() {
            continue;
        }
        let section = WheelSection {
            title: group.label.clone(),
            rows,
        };
        if is_local {
            local.push(section);
        } else {
            api.push(section);
        }
    }
    [api, cli, local].concat()
}

fn index_of(level: &str) -> usize {
    match level {
        "low" => 2,
        "medium" => 3,
        "high" => 4,
        _ => 5,
    }
}

fn offered_levels(xhigh_offered: bool) -> Vec<ThinkingLevel> {
    [
        ThinkingLevel::Off,
        ThinkingLevel::Low,
        ThinkingLevel::Medium,
        ThinkingLevel::High,
        ThinkingLevel::XHigh,
    ]
    .into_iter()
    .filter(|level| *level != ThinkingLevel::XHigh || xhigh_offered)
    .collect()
}

fn row_hint(tag: &Option<String>, last_usage: Option<&u64>) -> String {
    let mut parts: Vec<String> = Vec::new();
    if let Some(tag) = tag {
        if !tag.trim().is_empty() {
            parts.push(tag.trim().to_owned());
        }
    }
    if let Some(cost) = last_usage {
        parts.push(format!("last run {}", format_usd(*cost)));
    }
    parts.join(" · ")
}

/// Inline effort-dots slider stepping. Tap the n-th dot (1-based) to set
/// that tier; a drag moves by the same 1-based index clamped to the
/// offered levels. Returns `None` when the level is not offered (e.g.
/// `XHigh` on an OpenAI-compatible provider). `supports_thinking` is baked
/// into the offered list: non-reasoning models pass an empty list.
pub fn effort_step(tapped_index: usize, xhigh_offered: bool) -> Option<ThinkingLevel> {
    effort_step_supports(tapped_index, xhigh_offered, true)
}

fn effort_step_supports(
    tapped_index: usize,
    xhigh_offered: bool,
    supports_thinking: bool,
) -> Option<ThinkingLevel> {
    if !supports_thinking {
        return None;
    }
    let level = match tapped_index {
        1 => ThinkingLevel::Off,
        2 => ThinkingLevel::Low,
        3 => ThinkingLevel::Medium,
        4 => ThinkingLevel::High,
        _ => ThinkingLevel::XHigh,
    };
    if level == ThinkingLevel::XHigh && !xhigh_offered {
        return None;
    }
    Some(level)
}

#[component]
pub fn ModelPicker(overlay: Signal<Overlay>, app: Signal<AppModel>) -> Element {
    let mut overlay = overlay;
    let mut app = app;
    let mut tab = use_signal(|| PickerTab::Model);
    let mut roles_open = use_signal(|| false);
    let current_tab = PickerTab::from_mode(app.read().composer_mode());
    if tab() == PickerTab::Model && current_tab != PickerTab::Model {
        tab.set(current_tab);
    }
    rsx! {
        Sheet { title: "Model".to_owned(), on_close: move |_| overlay.set(Overlay::None),
            div { class: "wheel-header",
                div { class: "wheel-segments", role: "tablist",
                    for seg_tab in [PickerTab::Model, PickerTab::Orchestrator, PickerTab::Table] {
                        button {
                            key: "{seg_tab.label()}",
                            class: if tab() == seg_tab { "wheel-segment on press" } else { "wheel-segment press" },
                            r#type: "button",
                            role: "tab",
                            aria_selected: "{tab() == seg_tab}",
                            onclick: move |_| {
                                tab.set(seg_tab);
                                app.write().set_composer_mode(seg_tab.mode());
                            },
                            "{seg_tab.label()}"
                        }
                    }
                }
                button {
                    class: "wheel-confirm press",
                    r#type: "button",
                    title: "Done",
                    aria_label: "Done",
                    onclick: move |_| overlay.set(Overlay::None),
                    "✓"
                }
            }
            match tab() {
                PickerTab::Model => rsx! { ModelWheelTab { app }},
                PickerTab::Orchestrator => rsx! {
                    OrchestratorTab { app, overlay, roles_open }
                },
                PickerTab::Table => rsx! { TableTab { app, overlay }},
            }
        }
    }
}

#[component]
fn ModelWheelTab(app: Signal<AppModel>) -> Element {
    let state = app.read();
    let usage: HashMap<String, u64> = state
        .messages
        .iter()
        .filter_map(|message| {
            let cost = message.usage_cost_micro_usd;
            (cost > 0).then_some((
                format!("{}/{}", message.provider_id, message.model_id),
                cost,
            ))
        })
        .collect();
    let sections = wheel_sections(&state, &usage);
    let generation = state.is_generating();
    drop(state);
    rsx! {
        div { class: "wheel",
            div { class: "wheel-band" }
            div { class: "wheel-scroll",
                for section in sections.into_iter() {
                    div { key: "{section.title}", class: "wheel-section",
                        div { class: "wheel-section-title", "{section.title}" }
                        for row in section.rows {
                            WheelRowView { row, generating, app }
                        }
                    }
                }
            }
        }
    }
}

#[component]
fn WheelRowView(row: WheelRow, generating: bool, mut app: Signal<AppModel>) -> Element {
    let active = row.active;
    let disabled = generating;
    let provider_id = row.provider_id.clone();
    let model_id = row.model_id.clone();
    rsx! {
        div {
            class: if active { "wheel-row active" } else { "wheel-row" },
            onclick: {
                let provider_id = provider_id.clone();
                let model_id = model_id.clone();
                move |_| {
                    if !disabled {
                        app.write().select_model(&provider_id, &model_id);
                    }
                }
            },
            div { class: "wheel-row-main",
                span { class: "wheel-model", "{row.label}" }
                if !row.hint.is_empty() {
                    span { class: "wheel-hint", "{row.hint}" }
                }
            }
            if row.supports_thinking && !row.offered_levels.is_empty() {
                EffortSlider {
                    provider_id: row.provider_id.clone(),
                    model_id: row.model_id.clone(),
                    offered_levels: row.offered_levels.clone(),
                    app,
                }
            } else if row.supports_thinking {
                // Harness slug already carries the chosen level; no slider.
                span { class: "wheel-check", if active { "✓" } else { "" } }
            }
        }
    }
}

/// Inline effort dot-slider on the active row: one dot per tier (Off, Low,
/// Medium, High, XHigh). Tap or drag to step; `set_thinking` persists the
/// choice for API models, harness rows select their variant slug via
/// [`harness_variant_slug`]. Hidden for non-reasoning models.
#[component]
fn EffortSlider(
    provider_id: String,
    model_id: String,
    offered_levels: Vec<ThinkingLevel>,
    mut app: Signal<AppModel>,
) -> Element {
    let mut dragging = use_signal(|| false);
    let current = app.read().thinking;
    let xhigh_offered = offered_levels.contains(&ThinkingLevel::XHigh);
    let dots = [
        ThinkingLevel::Off,
        ThinkingLevel::Low,
        ThinkingLevel::Medium,
        ThinkingLevel::High,
        ThinkingLevel::XHigh,
    ];
    rsx! {
        div {
            class: "effort-slider press",
            role: "slider",
            "aria-label": format!("Thinking effort: {}", current.label()),
            "aria-valuemin": "0",
            "aria-valuemax": "4",
            "aria-valuenow": "{effort_order(current)}",
            onpointerdown: move |_| dragging.set(true),
            onpointerup: move |_| dragging.set(false),
            onpointerleave: move |_| dragging.set(false),
            for (index, dot_level) in dots.iter().enumerate() {
                {
                    let active = *dot_level == current;
                    let enabled = offered_levels.contains(dot_level);
                    let provider_id = provider_id.clone();
                    let model_id = model_id.clone();
                    rsx! {
                        span {
                            key: "{dot_level.label()}",
                            class: if active { "effort-dot on" } else if enabled { "effort-dot" } else { "effort-dot off" },
                            title: if enabled { format!("{}", dot_level.label()) } else { "Not offered for this model".to_owned() },
                            onclick: move |_| apply_effort_level(
                                app, &provider_id, &model_id, index + 1, xhigh_offered,
                            ),
                            onpointerenter: move |_| {
                                if dragging() {
                                    apply_effort_level(
                                        app, &provider_id, &model_id, index + 1, xhigh_offered,
                                    );
                                }
                            },
                            {if active { "●" } else { "○" }}
                        }
                    }
                }
            }
        }
    }
}

fn apply_effort_level(
    mut app: Signal<AppModel>,
    provider_id: &str,
    model_id: &str,
    tapped_index: usize,
    xhigh_offered: bool,
) {
    if let Some(next) = effort_step(tapped_index, xhigh_offered) {
        // Harness rows encode the effort in the slug itself.
        if let Some(slug) = harness_variant_slug(&app, provider_id, model_id, next.label()) {
            app.write().set_thinking(next);
            app.write().select_model(provider_id, &slug);
        } else {
            app.write().set_thinking(next);
            app.write().select_model(provider_id, model_id);
        }
    }
}
#[component]
fn OrchestratorTab(
    app: Signal<AppModel>,
    overlay: Signal<Overlay>,
    mut roles_open: Signal<bool>,
) -> Element {
    let state = app.read();
    let pipeline = state.sectioned_settings.pipeline;
    let read_only = state.sectioned_settings.read_only;
    let auto_fix = state.sectioned_settings.auto_fix;
    let max_cycles = state.sectioned_settings.max_fix_cycles.clamp(1, 5);
    let recent = state.sectioned_runs.first().cloned();
    drop(state);
    rsx! {
        div { class: "orch-tab", "data-swipe-back": "true",
            div {
                class: if roles_open() { "orch-stack roles" } else { "orch-stack" },
                div { class: "orch-page",
                    OrchPipelinePicker { app, pipeline, read_only, auto_fix, max_cycles }
                    OrchRoleSummary { app }
                    button {
                        class: "orch-roles-link press",
                        r#type: "button",
                        onclick: move |_| roles_open.set(true),
                        span { "Configure Roles" }
                        span { class: "orch-chevron", "›" }
                    }
                    button {
                        class: "orch-recent press",
                        r#type: "button",
                        onclick: move |_| {
                            let mut overlay = overlay;
                            overlay.set(Overlay::Sections);
                        },
                        if let Some(run) = &recent {
                            span { class: "orch-recent-label", "Recent run" }
                            span { class: "orch-recent-title", "{run.title}" }
                        } else {
                            span { class: "orch-recent-label", "Recent runs" }
                        }
                    }
                }
                div { class: "orch-page roles-page",
                    button {
                        class: "orch-back press",
                        r#type: "button",
                        "data-back": "true",
                        aria_label: "Back",
                        onclick: move |_| roles_open.set(false),
                        "‹ Roles"
                    }
                    OrchRolesEditor { app }
                }
            }
        }
    }
}

#[component]
fn OrchPipelinePicker(
    mut app: Signal<AppModel>,
    pipeline: OrchestratorPipeline,
    read_only: bool,
    auto_fix: bool,
    max_cycles: u32,
) -> Element {
    let pipelines = [
        OrchestratorPipeline::ExecutorReview,
        OrchestratorPipeline::PlannerExecutor,
        OrchestratorPipeline::PlannerExecutorReviewer,
        OrchestratorPipeline::Sectioned,
    ];
    rsx! {
        div { class: "menu-group",
            div { class: "menu-group-title", "Pipeline" }
            div { class: "pill-column",
                for pipe in pipelines {
                    button {
                        key: "{pipe.label()}",
                        class: if pipe == pipeline { "level-pill on" } else { "level-pill" },
                        r#type: "button",
                        aria_pressed: "{pipe == pipeline}",
                        onclick: move |_| set_sectioned(app, |settings| settings.pipeline = pipe),
                        "{pipe.label()}"
                    }
                }
            }
            label { class: "toggle-row",
                span { "Read-only" }
                input {
                    r#type: "checkbox",
                    checked: read_only,
                    onchange: move |event| {
                        let checked = event.value().parse::<bool>().unwrap_or(false);
                        set_sectioned(app, |settings| settings.read_only = checked);
                    },
                }
            }
            label { class: "toggle-row",
                span { "Auto-fix" }
                input {
                    r#type: "checkbox",
                    checked: auto_fix,
                    onchange: move |event| {
                        let checked = event.value().parse::<bool>().unwrap_or(false);
                        set_sectioned(app, |settings| settings.auto_fix = checked);
                    },
                }
            }
            if auto_fix {
                div { class: "stepper-row",
                    span { "Fix cycles" }
                    div { class: "stepper",
                        button {
                            class: "stepper-btn press",
                            r#type: "button",
                            disabled: max_cycles <= 1,
                            aria_label: "Fewer fix cycles",
                            onclick: move |_| add_fix_cycles(app, -1),
                            "−"
                        }
                        span { class: "stepper-value", "{max_cycles}" }
                        button {
                            class: "stepper-btn press",
                            r#type: "button",
                            disabled: max_cycles >= 5,
                            aria_label: "More fix cycles",
                            onclick: move |_| add_fix_cycles(app, 1),
                            "+"
                        }
                    }
                }
            }
        }
    }
}

#[component]
fn OrchRoleSummary(app: Signal<AppModel>) -> Element {
    let state = app.read();
    let options = state.role_model_options();
    let settings = &state.sectioned_settings;
    let default_label = options
        .iter()
        .find(|(value, _)| value.is_empty())
        .map(|(_, label)| label.clone())
        .unwrap_or_default();
    let rows = [
        ("Planner", settings.planner.clone()),
        ("Executor", settings.executor.clone()),
        ("Reviewer", settings.reviewer.clone()),
        ("Fixer", settings.fixer.clone()),
        ("Fallback", settings.quota_fallback.clone()),
    ];
    let mut summary: Vec<(String, String)> = Vec::new();
    for (role, slug) in rows {
        let label = match slug {
            Some(value) if !value.is_empty() => options
                .iter()
                .find(|(option_value, _)| *option_value == value)
                .map(|(_, label)| label.clone())
                .unwrap_or(value),
            _ => default_label.clone(),
        };
        summary.push((role.to_owned(), label));
    }
    rsx! {
        div { class: "menu-group",
            div { class: "menu-group-title", "Role routing" }
            for (role, label) in summary {
                div { key: "{role}", class: "role-summary-row",
                    span { class: "role-summary-name", "{role}" }
                    span { class: "role-summary-model", "{label}" }
                }
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RoleField {
    Planner,
    Executor,
    Reviewer,
    Fixer,
    Fallback,
}

/// Write-through helper for the orchestrator settings: mirror into the
/// model (so the pill/tab derivation reacts immediately) and persist via
/// `SetSectionedSettings`, exactly as `section_sheet.rs` does.
fn set_sectioned<F>(mut app: Signal<AppModel>, change: F)
where
    F: FnOnce(&mut mesa_proto::SectionedSettings),
{
    let mut state = app.write();
    let mut settings = state.sectioned_settings.clone();
    change(&mut settings);
    state.sectioned_settings = settings.clone();
    drop(state);
    bridge::send_body(ClientBody::SetSectionedSettings { settings });
}

fn set_sectioned_role(mut app: Signal<AppModel>, field: RoleField, value: String) {
    let slot = (!value.trim().is_empty()).then(|| value.trim().to_owned());
    set_sectioned(app, |settings| match field {
        RoleField::Planner => settings.planner = slot.clone(),
        RoleField::Executor => settings.executor = slot.clone(),
        RoleField::Reviewer => settings.reviewer = slot.clone(),
        RoleField::Fixer => settings.fixer = slot.clone(),
        RoleField::Fallback => settings.quota_fallback = slot.clone(),
    });
}

fn add_fix_cycles(app: Signal<AppModel>, delta: i32) {
    set_sectioned(app, |settings| {
        let next = (settings.max_fix_cycles as i32 + delta).clamp(1, 5) as u32;
        settings.max_fix_cycles = next;
    });
}

/// The effort slider on a harness row has to land a variant slug, not the
/// generic tier; resolve it from the grouped model when the provider is a
/// harness.
fn harness_variant_slug(
    app: &Signal<AppModel>,
    provider_id: &str,
    model_id: &str,
    level: &str,
) -> Option<String> {
    let id = HarnessId::parse(provider_id)?;
    let state = app.read();
    let grouped = state.grouped_harness_models(id);
    drop(state);
    for entry in &grouped {
        if entry
            .variants
            .iter()
            .any(|variant| variant.slug == model_id)
        {
            return Some(resolve_grouped_slug(entry, level));
        }
    }
    None
}

#[component]
fn OrchRolesEditor(mut app: Signal<AppModel>) -> Element {
    let state = app.read();
    let options = state.role_model_options();
    let settings = state.sectioned_settings.clone();
    let enabled = settings.role_routing;
    drop(state);
    let defaults = options
        .iter()
        .find(|(value, _)| value.is_empty())
        .map(|(_, label)| label.clone())
        .unwrap_or_default();
    rsx! {
        div {
            label { class: "toggle-row",
                span { "Role routing" }
                input {
                    r#type: "checkbox",
                    checked: enabled,
                    onchange: move |event| {
                        let checked = event.value().parse::<bool>().unwrap_or(false);
                        set_sectioned(app, |settings| settings.role_routing = checked);
                    },
                }
            }
            if enabled {
                OrchRolePicker { app, label: "Planner", current: settings.planner.clone().unwrap_or_default(), options: options.clone(), field: RoleField::Planner, defaults: defaults.clone() }
                OrchRolePicker { app, label: "Executor", current: settings.executor.clone().unwrap_or_default(), options: options.clone(), field: RoleField::Executor, defaults: defaults.clone() }
                OrchRolePicker { app, label: "Reviewer", current: settings.reviewer.clone().unwrap_or_default(), options: options.clone(), field: RoleField::Reviewer, defaults: defaults.clone() }
                OrchRolePicker { app, label: "Fixer", current: settings.fixer.clone().unwrap_or_default(), options: options.clone(), field: RoleField::Fixer, defaults: defaults.clone() }
                OrchRolePicker { app, label: "Fallback", current: settings.quota_fallback.clone().unwrap_or_default(), options, field: RoleField::Fallback, defaults }
            }
        }
    }
}

#[component]
fn OrchRolePicker(
    mut app: Signal<AppModel>,
    label: &'static str,
    current: String,
    options: Vec<(String, String)>,
    field: RoleField,
    defaults: String,
) -> Element {
    rsx! {
        div { class: "menu-group",
            div { class: "menu-group-title", "{label}" }
            select {
                class: "input",
                value: "{current}",
                onchange: move |event| {
                    set_sectioned_role(app, field, event.value());
                },
                option { value: "", "{defaults}" }
                for (value, text) in options.into_iter().filter(|(value, _)| !value.is_empty()) {
                    option { value: "{value}", "{text}" }
                }
            }
        }
    }
}

#[component]
fn TableTab(app: Signal<AppModel>, mut overlay: Signal<Overlay>) -> Element {
    let state = app.read();
    let seats = state.table_seats.clone();
    let chair = state.table_chair_ref();
    let table_mode = state.table_mode;
    let read_only = state.table_read_only_ctx;
    let cross_critique = state.table_cross_critique;
    let options = state.role_model_options();
    let mut seat_options: Vec<(String, String)> = options
        .iter()
        .filter(|(value, _)| !value.is_empty())
        .cloned()
        .collect();
    seat_options.dedup();
    drop(state);
    rsx! {
        div { class: "table-tab",
            div { class: "menu-group",
                div { class: "menu-group-title", "Seats ({seats_len(seats.len())})" }
                for (index, seat) in seats.clone().into_iter().enumerate() {
                    div { key: "{seat.provider_id}::{seat.model_id}::{index}", class: "seat-row",
                        span { class: "seat-index", "{index + 1}" }
                        span { class: "seat-label", "{seat_label(&seat_options, &seat)}" }
                        button {
                            class: "seat-remove press",
                            r#type: "button",
                            aria_label: "Remove seat",
                            onclick: {
                                let seat = seat.clone();
                                move |_| {
                                    let mut state = app.write();
                                    state.table_seats.retain(|candidate| {
                                        candidate.provider_id != seat.provider_id
                                            || candidate.model_id != seat.model_id
                                    });
                                }
                            },
                            "×"
                        }
                    }
                }
                if seats.len() < TABLE_MAX_SEATS {
                    select {
                        class: "input seat-add",
                        value: "",
                        onchange: move |event| {
                            let value = event.value();
                            if !value.is_empty() {
                                if let Some(seat) = seat_from_value(&value) {
                                    let mut state = app.write();
                                    if state.table_seats.len() < TABLE_MAX_SEATS {
                                        state.table_seats.push(seat);
                                    }
                                }
                            }
                        },
                        option { value: "", "Add seat…" }
                        for (value, text) in seat_options.clone().into_iter() {
                            option { value: "{value}", "{text}" }
                        }
                    }
                } else {
                    div { class: "menu-hint", "Table seats are full" }
                }
            }
            div { class: "menu-group",
                div { class: "menu-group-title", "Chair" }
                if let Some(chair_seat) = chair.clone() {
                    select {
                        class: "input",
                        value: "{seat_value(&chair_seat)}",
                        onchange: move |event| {
                            let value = event.value();
                            if let Some(seat) = seat_from_value(&value) {
                                app.write().table_chair = vec![seat];
                            }
                        },
                        for seat in seats.clone() {
                            option { value: "{seat_value(&seat)}", "{seat_label(&seat_options, &seat)}" }
                        }
                    }
                } else {
                    div { class: "menu-hint", "The first seat chairs the table" }
                }
            }
            label { class: "toggle-row",
                span { "Read-only context" }
                input {
                    r#type: "checkbox",
                    checked: read_only,
                    onchange: move |event| {
                        let checked = event.value().parse::<bool>().unwrap_or(false);
                        app.write().table_read_only_ctx = checked;
                    },
                }
            }
            label { class: "toggle-row",
                span { "Cross-critique" }
                input {
                    r#type: "checkbox",
                    checked: cross_critique,
                    onchange: move |event| {
                        let checked = event.value().parse::<bool>().unwrap_or(false);
                        app.write().table_cross_critique = checked;
                    },
                }
            }
            label { class: "toggle-row",
                span { "Table Mode for the next turn" }
                input {
                    r#type: "checkbox",
                    checked: table_mode,
                    onchange: move |event| {
                        let checked = event.value().parse::<bool>().unwrap_or(false);
                        if let Ok(checked) = event.value().parse::<bool>() {
                            app.write().set_composer_mode(if checked {
                                ComposerMode::Table
                            } else {
                                ComposerMode::Single
                            });
                        }
                    },
                }
            }
            button {
                class: "btn ghost table-open press",
                r#type: "button",
                disabled: !(TABLE_MIN_SEATS..=TABLE_MAX_SEATS).contains(&seats.len()),
                onclick: move |_| overlay.set(Overlay::Table),
                "Open Table"
            }
        }
    }
}

fn seats_len(count: usize) -> String {
    format!("{count}/{TABLE_MAX_SEATS}")
}

fn seat_value(seat: &TableSeatRef) -> String {
    format!("{}::{}", seat.provider_id, seat.model_id)
}

fn seat_from_value(value: &str) -> Option<TableSeatRef> {
    value
        .split_once("::")
        .map(|(provider_id, model_id)| TableSeatRef {
            provider_id: provider_id.to_owned(),
            model_id: model_id.to_owned(),
        })
}

fn seat_label(options: &[(String, String)], seat: &TableSeatRef) -> String {
    let value = seat_value(seat);
    options
        .iter()
        .find(|(option_value, _)| *option_value == value)
        .map(|(_, label)| label.clone())
        .unwrap_or_else(|| format!("{} · {}", seat.provider_id, seat.model_id))
}

#[cfg(test)]
mod tests {
    use super::{effort_step, PickerTab};
    use crate::app_model::ComposerMode;
    use mesa_proto::ThinkingLevel;

    #[test]
    fn effort_step_gates_xhigh_on_support() {
        assert_eq!(effort_step(1, false), Some(ThinkingLevel::Off));
        assert_eq!(effort_step(2, false), Some(ThinkingLevel::Low));
        assert_eq!(effort_step(4, false), Some(ThinkingLevel::High));
        assert_eq!(effort_step(5, false), None);
        assert_eq!(effort_step(5, true), Some(ThinkingLevel::XHigh));
        assert_eq!(effort_step(3, true), Some(ThinkingLevel::Medium));
    }

    #[test]
    fn tabs_map_to_composer_modes() {
        assert_eq!(PickerTab::Model.mode(), ComposerMode::Single);
        assert_eq!(PickerTab::Orchestrator.mode(), ComposerMode::Orchestrator);
        assert_eq!(PickerTab::Table.mode(), ComposerMode::Table);
        assert_eq!(PickerTab::from_mode(ComposerMode::Table), PickerTab::Table);
        assert_eq!(
            PickerTab::from_mode(ComposerMode::Orchestrator),
            PickerTab::Orchestrator
        );
    }
}

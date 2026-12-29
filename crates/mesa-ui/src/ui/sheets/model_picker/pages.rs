//! Pages pushed inside the model picker: Effort, More models, Pipeline,
//! Role, Seats and Chair.

use dioxus::prelude::*;
use mesa_proto::{
    resolve_grouped_slug, thinking_level_pill, HarnessId, OrchestratorPipeline, Shelf,
    ThinkingLevel, TABLE_MAX_SEATS, TABLE_MIN_SEATS, THINKING_LEVELS,
};

use super::orchestrator::{
    chat_model_parts, pipeline_label, role_options, set_slot, slot_value, split_role_option, update,
};
use super::rows::{model_count_label, pick_groups, PickRow};
use super::table::prune_stale_seats;
use super::{Page, Role};
use crate::model::{seat_value, AppModel};
use crate::ui::kit::icons::{Icon, IconName};
use crate::ui::kit::parts::{EffortDots, FieldLabel, Group, GroupNote, Row, RowEnd};
use crate::ui::shell::nav::{Nav, SettingsPage};
use crate::ui::shell::overlay::Overlay;

/// What picking one effort dot does.
#[derive(Clone, Debug, PartialEq, Eq)]
enum LevelAction {
    Api(ThinkingLevel),
    Harness(String),
}

/// One effort dot with its label.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Level {
    label: String,
    active: bool,
    action: LevelAction,
}

/// Current effort as a short label, or `None` when the model has no levels.
pub fn effort_label(app: &AppModel) -> Option<String> {
    if let Some(id) = HarnessId::parse(&app.selection.provider_id) {
        if id == HarnessId::Claude {
            return Some(app.thinking.label().to_owned());
        }
        let group = app.selected_grouped_model()?;
        let level = group
            .variants
            .iter()
            .find(|variant| variant.slug == app.selection.model_id)
            .map(|variant| variant.level.clone())
            .unwrap_or_default();
        if level.is_empty() {
            return None;
        }
        return Some(thinking_level_pill(&level).to_owned());
    }
    Some(app.thinking.label().to_owned())
}

/// The effort levels the selected model offers, in ascending order.
fn effort_levels(app: &AppModel) -> Vec<Level> {
    if HarnessId::parse(&app.selection.provider_id).is_some_and(|id| id != HarnessId::Claude) {
        let Some(group) = app.selected_grouped_model() else {
            return Vec::new();
        };
        let current = group
            .variants
            .iter()
            .find(|variant| variant.slug == app.selection.model_id)
            .map(|variant| variant.level.clone())
            .unwrap_or_default();
        return THINKING_LEVELS
            .into_iter()
            .filter(|level| group.variants.iter().any(|variant| variant.level == *level))
            .map(|level| Level {
                label: thinking_level_pill(level).to_owned(),
                active: current == level,
                action: LevelAction::Harness(resolve_grouped_slug(&group, level)),
            })
            .collect();
    }
    // `XHigh` is offered only where the provider or CLI accepts it.
    let xhigh = matches!(
        app.selection.provider_id.as_str(),
        "anthropic" | "gemini" | "cli-claude"
    );
    [
        ThinkingLevel::Off,
        ThinkingLevel::Low,
        ThinkingLevel::Medium,
        ThinkingLevel::High,
        ThinkingLevel::XHigh,
    ]
    .into_iter()
    .filter(|level| xhigh || *level != ThinkingLevel::XHigh)
    .map(|level| Level {
        label: level.label().to_owned(),
        active: level == app.thinking,
        action: LevelAction::Api(level),
    })
    .collect()
}

fn apply_level(mut app: Signal<AppModel>, provider: &str, action: &LevelAction) {
    match action {
        LevelAction::Api(level) => app.write().set_thinking(*level),
        LevelAction::Harness(slug) => app.write().select_model(provider, slug),
    }
}

/// The chosen model with effort dots: tap a dot to change how long it thinks.
#[component]
pub fn EffortPage(app: Signal<AppModel>) -> Element {
    let name = app.read().selection_label();
    let provider = app.read().selection.provider_id.clone();
    let levels = effort_levels(&app.read());
    if levels.is_empty() {
        return rsx! {
            div { class: "kit-page",
                p { class: "kit-note", "{name} has no effort setting." }
            }
        };
    }
    let current = levels.iter().position(|level| level.active).unwrap_or(0);
    let shown = levels
        .get(current)
        .map(|level| level.label.clone())
        .unwrap_or_default();
    let count = levels.len();
    let actions: Vec<LevelAction> = levels.into_iter().map(|level| level.action).collect();
    rsx! {
        div { class: "kit-page",
            div { class: "kit-spacer" }
            Group {
                div { class: "kit-row static effort",
                    span { class: "kit-row-label", "{name}" }
                    span { class: "kit-row-value", "{shown}" }
                    EffortDots {
                        count,
                        current,
                        on_pick: move |index: usize| {
                            if let Some(action) = actions.get(index) {
                                apply_level(app, &provider, action);
                            }
                        },
                    }
                }
            }
            GroupNote { text: "Higher effort thinks longer and uses more tokens.".to_owned() }
        }
    }
}

/// Connected providers/CLIs for choosing the Orchestrator Lead model.
#[component]
pub fn LeadModelPage(
    app: Signal<AppModel>,
    mut overlay: Signal<Overlay>,
    mut page: Signal<Page>,
) -> Element {
    let nav = use_context::<Nav>();
    let groups = pick_groups(&app.read());
    let active_provider = app.read().selection.provider_id.clone();
    let active_label = app.read().selection_label();
    rsx! {
        div { class: "kit-page",
            if groups.is_empty() {
                div { class: "kit-spacer" }
                Group {
                    Row {
                        label: "Connect a provider".to_owned(),
                        sub: "Add an API key, a local model or a CLI to get started.".to_owned(),
                        end: RowEnd::Chevron,
                        on_tap: move |_| {
                            overlay.set(Overlay::None);
                            nav.open_settings(app, SettingsPage::Providers);
                        },
                    }
                }
            } else {
                FieldLabel { text: "Connected".to_owned() }
                Group {
                    for group in groups {
                        {
                            let provider_id = group.provider_id.clone();
                            let title = group.label.clone();
                            let count = model_count_label(group.rows.len());
                            let sub = if provider_id == active_provider {
                                format!("Active · {active_label}")
                            } else {
                                String::new()
                            };
                            rsx! {
                                Row {
                                    key: "{provider_id}",
                                    label: title.clone(),
                                    sub,
                                    value: count,
                                    end: RowEnd::Chevron,
                                    on_tap: move |_| page.set(Page::LeadProvider {
                                        provider_id: provider_id.clone(),
                                        title: title.clone(),
                                    }),
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

fn provider_pick_row(
    mut app: Signal<AppModel>,
    mut overlay: Signal<Overlay>,
    mut page: Signal<Page>,
    row: PickRow,
    close_on_pick: bool,
) -> Element {
    let provider = row.provider.clone();
    let slug = row.slug.clone();
    let end = if row.selected {
        RowEnd::Check
    } else {
        RowEnd::None
    };
    rsx! {
        Row {
            key: "{provider}::{slug}",
            label: row.label.clone(),
            sub: row.sub.clone(),
            end,
            on_tap: move |_| {
                app.write().select_model(&provider, &slug);
                if close_on_pick {
                    overlay.set(Overlay::None);
                } else {
                    page.set(Page::Root);
                }
            },
        }
    }
}

/// Clean base model names for one selected provider or CLI harness.
#[component]
pub fn ProviderModelsPage(
    app: Signal<AppModel>,
    overlay: Signal<Overlay>,
    page: Signal<Page>,
    provider_id: String,
    close_on_pick: bool,
) -> Element {
    let mut query = use_signal(String::new);
    let mut unfolded = use_signal(|| false);
    let mut rows = pick_groups(&app.read())
        .into_iter()
        .find(|group| group.provider_id == provider_id)
        .map(|group| group.rows)
        .unwrap_or_default();
    let searchable = rows.len() > 6;
    let needle = query.read().trim().to_lowercase();
    if searchable && !needle.is_empty() {
        rows.retain(|row| {
            row.label.to_lowercase().contains(&needle)
                || row.slug.to_lowercase().contains(&needle)
                || row.sub.to_lowercase().contains(&needle)
        });
    }
    // Who looks for a name wants to see every one that fits.
    let (folded, rows): (Vec<_>, Vec<_>) = rows
        .into_iter()
        .partition(|row| needle.is_empty() && row.shelf != Shelf::Newest);
    let hidden = folded.len();
    let on = |shelf: Shelf| {
        let rows = folded.iter().filter(|row| row.shelf == shelf);
        rows.cloned().collect::<Vec<_>>()
    };
    let shelves = [
        ("Always the newest", on(Shelf::Moving)),
        ("Older", on(Shelf::Older)),
        ("Special", on(Shelf::Special)),
    ];
    rsx! {
        div { class: "kit-page",
            if searchable {
                input {
                    class: "menu-filter",
                    r#type: "search",
                    aria_label: "Search models",
                    placeholder: "Find a model",
                    value: "{query}",
                    oninput: move |event| query.set(event.value()),
                }
            }
            if searchable && rows.is_empty() {
                p { class: "kit-note", role: "status", "No matching models." }
            } else if rows.is_empty() {
                p { class: "kit-note", "No models available for this provider yet." }
            } else {
                div { class: "kit-spacer" }
                Group {
                    for row in rows {
                        {provider_pick_row(app, overlay, page, row, close_on_pick)}
                    }
                }
            }
            if hidden > 0 {
                div { class: "kit-spacer" }
                Group {
                    button {
                        class: if unfolded() { "kit-row fold open" } else { "kit-row fold" },
                        r#type: "button",
                        aria_expanded: "{unfolded}",
                        onclick: move |_| unfolded.toggle(),
                        span { class: "kit-row-text",
                            span { class: "kit-row-label", "Older and special" }
                        }
                        span { class: "kit-row-value", "{hidden}" }
                        Icon { name: IconName::ChevronDown, size: 18 }
                    }
                }
                if unfolded() {
                    for (title, rows) in shelves.into_iter().filter(|(_, rows)| !rows.is_empty()) {
                        FieldLabel { text: title.to_owned() }
                        Group {
                            for row in rows {
                                {provider_pick_row(app, overlay, page, row, close_on_pick)}
                            }
                        }
                    }
                }
            }
        }
    }
}

fn pipeline_sub(pipeline: OrchestratorPipeline) -> &'static str {
    match pipeline {
        OrchestratorPipeline::ExecutorReview => "One agent builds, another reviews",
        OrchestratorPipeline::PlannerExecutor => "A plan first, then the build",
        OrchestratorPipeline::PlannerExecutorReviewer => "Plan, build, then review",
        OrchestratorPipeline::Sectioned => "Independent steps run side by side",
    }
}

/// The four pipelines, one row each; picking one saves and goes back.
#[component]
pub fn PipelinePage(app: Signal<AppModel>, mut page: Signal<Page>) -> Element {
    let settings = app.read().sectioned_settings.clone();
    rsx! {
        div { class: "kit-page",
            div { class: "kit-spacer" }
            Group {
                for pipe in OrchestratorPipeline::ALL {
                    {
                        let key = pipe.as_str();
                        rsx! {
                            Row {
                                key: "{key}",
                                label: pipeline_label(pipe).to_owned(),
                                sub: pipeline_sub(pipe).to_owned(),
                                end: if pipe == settings.pipeline { RowEnd::Check } else { RowEnd::None },
                                on_tap: move |_| {
                                    update(app, |next| next.pipeline = pipe);
                                    page.set(Page::Root);
                                },
                            }
                        }
                    }
                }
            }
        }
    }
}

/// One role's model: "Same as chat" or any usable model.
#[component]
pub fn RolePage(app: Signal<AppModel>, mut page: Signal<Page>, role: Role) -> Element {
    let settings = app.read().sectioned_settings.clone();
    let options = role_options(&app.read());
    let current = slot_value(&app.read(), &settings, role);
    // Effort is shown once, as the badge, not also inside the name.
    let (active_chat, active_effort) = chat_model_parts(&app.read());
    rsx! {
        div { class: "kit-page",
            div { class: "kit-spacer" }
            Group {
                for (value, label) in options {
                    {
                        let picked = value.clone();
                        let (row_label, row_sub, row_effort) = if value.is_empty() {
                            (label, active_chat.clone(), active_effort.clone())
                        } else {
                            split_role_option(&label)
                        };
                        rsx! {
                            Row {
                                key: "{value}",
                                label: row_label,
                                sub: row_sub,
                                value: row_effort,
                                end: if value == current { RowEnd::Check } else { RowEnd::None },
                                on_tap: move |_| {
                                    update(app, |next| set_slot(next, role, picked.clone()));
                                    page.set(Page::Root);
                                },
                            }
                        }
                    }
                }
            }
        }
    }
}

/// Table seats: tap clean model names grouped by connected provider (2 to 5).
#[component]
pub fn SeatsPage(mut app: Signal<AppModel>) -> Element {
    use_effect(move || prune_stale_seats(app));
    let groups = pick_groups(&app.read());
    let selected = app.read().table_seats.clone();
    let note = format!(
        "{} of {TABLE_MIN_SEATS}–{TABLE_MAX_SEATS} seats filled",
        selected.len()
    );
    rsx! {
        div { class: "kit-page",
            if groups.is_empty() {
                p { class: "kit-note", "No usable models yet. Connect a provider or CLI first." }
            }
            for group in groups {
                FieldLabel { text: format!("{} · {}", group.label, model_count_label(group.rows.len())) }
                Group {
                    for row in group.rows {
                        {
                            let seat = mesa_proto::TableSeatRef {
                                provider_id: row.provider.clone(),
                                model_id: row.slug.clone(),
                            };
                            let on = selected.contains(&seat);
                            let key = format!("{}::{}", row.provider, row.slug);
                            rsx! {
                                Row {
                                    key: "{key}",
                                    label: row.label,
                                    sub: row.sub,
                                    end: if on { RowEnd::Check } else { RowEnd::None },
                                    on_tap: move |_| {
                                        app.write().toggle_table_seat(seat.clone());
                                    },
                                }
                            }
                        }
                    }
                }
            }
            GroupNote { text: note }
        }
    }
}

/// The Chair: the model that rules after the rounds.
#[component]
pub fn ChairPage(mut app: Signal<AppModel>, mut page: Signal<Page>) -> Element {
    let groups = pick_groups(&app.read());
    let current = seat_value(&app.read().table_chair_ref());
    rsx! {
        div { class: "kit-page",
            for group in groups {
                FieldLabel { text: format!("{} · {}", group.label, model_count_label(group.rows.len())) }
                Group {
                    for row in group.rows {
                        {
                            let chair = mesa_proto::TableSeatRef {
                                provider_id: row.provider.clone(),
                                model_id: row.slug.clone(),
                            };
                            let key = format!("{}::{}", row.provider, row.slug);
                            let active = key == current;
                            rsx! {
                                Row {
                                    key: "{key}",
                                    label: row.label,
                                    sub: row.sub,
                                    end: if active { RowEnd::Check } else { RowEnd::None },
                                    on_tap: move |_| {
                                        app.write().table_chair = Some(chair.clone());
                                        page.set(Page::Root);
                                    },
                                }
                            }
                        }
                    }
                }
            }
            GroupNote {
                text: "The Chair distills consensus, trade-offs and a recommendation.".to_owned(),
            }
        }
    }
}

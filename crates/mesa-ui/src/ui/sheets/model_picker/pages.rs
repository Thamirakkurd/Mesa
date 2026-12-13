//! Pages pushed inside the model picker: Effort, More models, Pipeline,
//! Role, Seats and Chair.

use dioxus::prelude::*;
use mesa_proto::{
    resolve_grouped_slug, thinking_level_pill, HarnessId, OrchestratorPipeline, ThinkingLevel,
    TABLE_MAX_SEATS, TABLE_MIN_SEATS, THINKING_LEVELS,
};

use super::orchestrator::{
    pipeline_label, role_options, save, set_slot, slot_value, split_role_option,
};
use super::rows::pick_groups;
use super::single::pick_row;
use super::{Page, Role};
use crate::model::{parse_seat_value, seat_value, AppModel};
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
                div { class: "kit-row static",
                    span { class: "kit-row-text",
                        span { class: "kit-row-label", "{name}" }
                    }
                    EffortDots {
                        count,
                        current,
                        on_pick: move |index: usize| {
                            if let Some(action) = actions.get(index) {
                                apply_level(app, &provider, action);
                            }
                        },
                    }
                    span { class: "kit-row-value", "{shown}" }
                }
            }
            GroupNote { text: "Higher effort thinks longer and uses more tokens.".to_owned() }
        }
    }
}

/// Every provider and harness with its models, then a way to add more.
#[component]
pub fn AllModelsPage(app: Signal<AppModel>, mut overlay: Signal<Overlay>) -> Element {
    let nav = use_context::<Nav>();
    let groups = pick_groups(&app.read());
    rsx! {
        div { class: "kit-page",
            for group in groups {
                FieldLabel { text: group.label.clone() }
                Group {
                    for row in group.rows {
                        {pick_row(app, overlay, row)}
                    }
                }
            }
            div { class: "kit-spacer" }
            Group {
                Row {
                    label: "Manage providers".to_owned(),
                    sub: "Add or remove API keys".to_owned(),
                    end: RowEnd::Chevron,
                    on_tap: move |_| {
                        overlay.set(Overlay::None);
                        nav.open_settings(app, SettingsPage::Providers);
                    },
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
                        let base = settings.clone();
                        let key = pipe.as_str();
                        rsx! {
                            Row {
                                key: "{key}",
                                label: pipeline_label(pipe).to_owned(),
                                sub: pipeline_sub(pipe).to_owned(),
                                end: if pipe == settings.pipeline { RowEnd::Check } else { RowEnd::None },
                                on_tap: move |_| {
                                    let mut next = base.clone();
                                    next.pipeline = pipe;
                                    save(next);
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
    let active_chat = if app.read().selection.model_id.trim().is_empty() {
        String::new()
    } else {
        app.read().selection_label()
    };
    let active_effort = effort_label(&app.read()).unwrap_or_default();
    rsx! {
        div { class: "kit-page",
            div { class: "kit-spacer" }
            Group {
                for (value, label) in options {
                    {
                        let base = settings.clone();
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
                                    let mut next = base.clone();
                                    set_slot(&mut next, role, picked.clone());
                                    save(next);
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

/// Table seats: tap models to seat or unseat them (2 to 5).
#[component]
pub fn SeatsPage(mut app: Signal<AppModel>) -> Element {
    let options = app.read().table_seat_options();
    let selected = app.read().table_seats.clone();
    let note = format!(
        "{} of {TABLE_MIN_SEATS}–{TABLE_MAX_SEATS} seats filled",
        selected.len()
    );
    rsx! {
        div { class: "kit-page",
            if options.is_empty() {
                p { class: "kit-note", "No usable models yet. Add a key under More models." }
            }
            div { class: "kit-spacer" }
            Group {
                for (value, label) in options {
                    {
                        let seat = parse_seat_value(&value);
                        let on = seat.as_ref().is_some_and(|seat| selected.contains(seat));
                        rsx! {
                            Row {
                                key: "{value}",
                                label,
                                end: if on { RowEnd::Check } else { RowEnd::None },
                                on_tap: move |_| {
                                    if let Some(seat) = seat.clone() {
                                        app.write().toggle_table_seat(seat);
                                    }
                                },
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
    let mut options = app.read().table_seat_options();
    let current = seat_value(&app.read().table_chair_ref());
    if !current.is_empty() && !options.iter().any(|(value, _)| value == &current) {
        options.push((current.clone(), current.clone()));
    }
    rsx! {
        div { class: "kit-page",
            div { class: "kit-spacer" }
            Group {
                for (value, label) in options {
                    {
                        let picked = value.clone();
                        rsx! {
                            Row {
                                key: "{value}",
                                label,
                                end: if value == current { RowEnd::Check } else { RowEnd::None },
                                on_tap: move |_| {
                                    app.write().table_chair = parse_seat_value(&picked);
                                    page.set(Page::Root);
                                },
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

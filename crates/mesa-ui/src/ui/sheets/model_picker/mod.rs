//! The model picker: one sheet that chooses the model and the run mode.
//!
//! A segmented control at the top switches Single / Orchestrator / Table
//! and the body below follows. Deeper choices push a page inside the same
//! sheet (a back arrow replaces ✕), so the sheet never stacks another one.
//! Every change saves at once; the composer pill and this sheet read the
//! same [`AppModel`] state and cannot disagree.

mod orchestrator;
mod pages;
mod rows;
mod single;
mod table;

use dioxus::prelude::*;

use crate::model::{AppModel, ComposerMode};
use crate::ui::kit::parts::{PageHead, Segmented};
use crate::ui::shell::overlay::Overlay;

/// A role the Orchestrator can route to its own model.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Role {
    Planner,
    Executor,
    Reviewer,
    Fixer,
    Fallback,
}

impl Role {
    pub fn title(self) -> &'static str {
        match self {
            Self::Planner => "Planner",
            Self::Executor => "Executor",
            Self::Reviewer => "Reviewer",
            Self::Fixer => "Fixer",
            Self::Fallback => "Quota fallback",
        }
    }
}

/// Which page of the sheet is showing.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Page {
    Root,
    Effort,
    AllModels,
    Pipeline,
    Role(Role),
    Seats,
    Chair,
}

impl Page {
    fn title(self, mode: ComposerMode) -> &'static str {
        match self {
            Self::Root => match mode {
                ComposerMode::Single => "Select model",
                ComposerMode::Orchestrator => "Orchestrator",
                ComposerMode::Table => "Table",
            },
            Self::Effort => "Effort",
            Self::AllModels => "More models",
            Self::Pipeline => "Pipeline",
            Self::Role(role) => role.title(),
            Self::Seats => "Seats",
            Self::Chair => "Chair",
        }
    }
}

fn mode_labels() -> Vec<String> {
    ComposerMode::ALL
        .iter()
        .map(|mode| mode.segment().to_owned())
        .collect()
}

fn mode_index(mode: ComposerMode) -> usize {
    ComposerMode::ALL
        .iter()
        .position(|candidate| *candidate == mode)
        .unwrap_or(0)
}

#[component]
pub fn ModelPicker(mut overlay: Signal<Overlay>, mut app: Signal<AppModel>) -> Element {
    let mut page = use_signal(|| Page::Root);
    let mode = app.read().composer_mode();
    let current = page();
    let root = current == Page::Root;
    let tall = !(root && mode == ComposerMode::Single);
    let class = if tall {
        "sheet full model-sheet"
    } else {
        "sheet model-sheet"
    };
    rsx! {
        div { class: "scrim", onclick: move |_| overlay.set(Overlay::None) }
        section { class: "{class}",
            span { class: "sheet-edge e1" }
            span { class: "sheet-edge e2" }
            div { class: "sheet-grab", div { class: "sheet-grabber" } }
            PageHead {
                title: current.title(mode).to_owned(),
                back: !root,
                confirm: false,
                on_close: move |_| {
                    if page() == Page::Root {
                        overlay.set(Overlay::None);
                    } else {
                        page.set(Page::Root);
                    }
                },
                on_confirm: move |_| {},
            }
            div { class: "sheet-body",
                if root {
                    div { class: "kit-pad",
                        Segmented {
                            options: mode_labels(),
                            selected: mode_index(mode),
                            label: "Run mode".to_owned(),
                            on_select: move |index: usize| {
                                if let Some(next) = ComposerMode::ALL.get(index) {
                                    app.write().set_composer_mode(*next);
                                }
                            },
                        }
                    }
                }
                {body(app, overlay, page, current, mode)}
            }
        }
    }
}

/// The page content under the header.
fn body(
    app: Signal<AppModel>,
    overlay: Signal<Overlay>,
    page: Signal<Page>,
    current: Page,
    mode: ComposerMode,
) -> Element {
    match current {
        Page::Root => match mode {
            ComposerMode::Single => rsx! { single::SingleBody { app, overlay, page } },
            ComposerMode::Orchestrator => rsx! { orchestrator::OrchestratorBody { app, page } },
            ComposerMode::Table => rsx! { table::TableBody { app, page } },
        },
        Page::Effort => rsx! { pages::EffortPage { app } },
        Page::AllModels => rsx! { pages::AllModelsPage { app, overlay } },
        Page::Pipeline => rsx! { pages::PipelinePage { app, page } },
        Page::Role(role) => rsx! { pages::RolePage { app, page, role } },
        Page::Seats => rsx! { pages::SeatsPage { app } },
        Page::Chair => rsx! { pages::ChairPage { app, page } },
    }
}

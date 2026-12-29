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
use crate::ui::kit::stack::use_page_stack;
use crate::ui::shell::nav::use_back_layer;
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
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Page {
    Root,
    Provider {
        provider_id: String,
        title: String,
    },
    LeadModel,
    LeadProvider {
        provider_id: String,
        title: String,
    },
    Effort,
    #[allow(dead_code)]
    Pipeline,
    #[allow(dead_code)]
    Role(Role),
    Seats,
    Chair,
}

impl Page {
    fn title(&self, mode: ComposerMode) -> String {
        match self {
            Self::Root => match mode {
                ComposerMode::Single => "Select model".to_owned(),
                ComposerMode::Orchestrator => "Orchestrator".to_owned(),
                ComposerMode::Table => "Table".to_owned(),
            },
            Self::Provider { title, .. } | Self::LeadProvider { title, .. } => title.clone(),
            Self::LeadModel => "Lead model".to_owned(),
            Self::Effort => "Effort".to_owned(),
            Self::Pipeline => "Pipeline".to_owned(),
            Self::Role(role) => role.title().to_owned(),
            Self::Seats => "Seats".to_owned(),
            Self::Chair => "Chair".to_owned(),
        }
    }

    fn parent(&self) -> Self {
        match self {
            Self::LeadProvider { .. } => Self::LeadModel,
            _ => Self::Root,
        }
    }

    fn stack(&self) -> Vec<Self> {
        match self {
            Self::Root => vec![Self::Root],
            Self::LeadProvider { .. } => vec![Self::Root, Self::LeadModel, self.clone()],
            other => vec![Self::Root, other.clone()],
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
    // The segmented control only chooses which tab to *browse*: the chat's
    // run mode changes solely through "Use <mode>" below.
    let active = app.read().composer_mode();
    let mut browse = use_signal(|| active);
    let mode = browse();
    let current = page();
    let root = current == Page::Root;
    // Android Back from a sub-page returns to its parent page (LeadProvider
    // pops back to LeadModel; LeadModel pops back to Root).
    let back = use_callback(move |()| {
        let parent = page.read().parent();
        page.set(parent);
    });
    use_back_layer(page() != Page::Root, back);
    let title = current.title(mode);
    let layers = use_page_stack(current.stack());
    rsx! {
        div { class: "scrim", onclick: move |_| overlay.set(Overlay::None) }
        section { class: "sheet model-sheet", role: "dialog", aria_label: "{title}",
            div { class: "sheet-grab", div { class: "sheet-grabber" } }
            PageHead {
                title: title.clone(),
                back: !root,
                confirm: false,
                on_close: move |_| {
                    if page() == Page::Root {
                        overlay.set(Overlay::None);
                    } else {
                        let parent = page.read().parent();
                        page.set(parent);
                    }
                },
                on_dismiss: move |_| overlay.set(Overlay::None),
                on_confirm: move |_| {},
            }
            div { class: "sheet-stack",
                for layer in layers {
                    div {
                        key: "{layer.page:?}",
                        class: "stack-page {layer.class}",
                        aria_hidden: (!layer.active).to_string(),
                        "inert": if !layer.active { "" },
                        if layer.page == Page::Root {
                            div { class: "model-tabs",
                                Segmented {
                                    options: mode_labels(),
                                    selected: mode_index(mode),
                                    label: "Run mode".to_owned(),
                                    on_select: move |index: usize| {
                                        if let Some(next) = ComposerMode::ALL.get(index) {
                                            browse.set(*next);
                                        }
                                    },
                                }
                            }
                        }
                        div { class: "sheet-body model-page",
                            {body(app, overlay, page, layer.page.clone(), mode)}
                        }
                        if layer.page == Page::Root && mode != active {
                            div { class: "model-apply",
                                button {
                                    class: "btn primary",
                                    r#type: "button",
                                    onclick: move |_| app.write().set_composer_mode(mode),
                                    "Use {mode.segment()}"
                                }
                            }
                        }
                    }
                }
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
        Page::Provider { provider_id, .. } => {
            rsx! {
                pages::ProviderModelsPage {
                    app,
                    overlay,
                    page,
                    provider_id,
                    close_on_pick: true,
                }
            }
        }
        Page::LeadModel => rsx! { pages::LeadModelPage { app, overlay, page } },
        Page::LeadProvider { provider_id, .. } => {
            rsx! {
                pages::ProviderModelsPage {
                    app,
                    overlay,
                    page,
                    provider_id,
                    close_on_pick: false,
                }
            }
        }
        Page::Effort => rsx! { pages::EffortPage { app } },
        Page::Pipeline => rsx! { pages::PipelinePage { app, page } },
        Page::Role(role) => rsx! { pages::RolePage { app, page, role } },
        Page::Seats => rsx! { pages::SeatsPage { app } },
        Page::Chair => rsx! { pages::ChairPage { app, page } },
    }
}

#[cfg(test)]
mod tests {
    use super::Page;
    use crate::model::ComposerMode;

    #[test]
    fn lead_model_subpages_stack_and_pop_cleanly() {
        assert_eq!(
            Page::LeadModel.title(ComposerMode::Orchestrator),
            "Lead model"
        );
        assert_eq!(Page::LeadModel.parent(), Page::Root);
        assert_eq!(Page::LeadModel.stack(), vec![Page::Root, Page::LeadModel]);

        let prov = Page::LeadProvider {
            provider_id: "cli-agy".to_owned(),
            title: "Antigravity CLI".to_owned(),
        };
        assert_eq!(prov.title(ComposerMode::Orchestrator), "Antigravity CLI");
        assert_eq!(prov.parent(), Page::LeadModel);
        assert_eq!(prov.stack(), vec![Page::Root, Page::LeadModel, prov]);
    }
}

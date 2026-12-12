//! Summary sheet: the turn's activity on a continuous hairline rail.
//!
//! Tapping an activity line opens this sheet (rendered by
//! [`crate::components::summary_sheet::SummarySheet`] into the shared
//! [`Sheet`]). Tool steps show `>_` + bold title + chevron; thinking
//! steps show a muted dot and secondary prose; the live trailing step
//! pulses sage with a shimmer label. Tapping a tool step slides the
//! Request / Description / Response inspector in from the right inside
//! a `[data-swipe-back]` container (right swipe clicks `[data-back]`).

use dioxus::prelude::*;

use crate::bridge;
use crate::chat::timeline::{Timeline, TimelineStep};
use crate::components::sheet::Sheet;

/// Sheet listing every activity step of one turn.
#[component]
pub fn SummarySheet(timeline: Timeline, on_close: EventHandler<()>) -> Element {
    let mut selected = use_signal(|| None::<usize>);
    let close = move |_| on_close.call(());
    rsx! {
        Sheet { title: "Summary".to_owned(), on_close: close,
            div { class: "summary-sheet", "data-swipe-back": "true",
                div { class: "summary-list",
                    for (index, step) in timeline.steps.iter().enumerate() {
                        SummaryRow {
                            key: "{index}",
                            step: step.clone(),
                            on_tap: move |_| {
                                if matches!(step, TimelineStep::Tool { .. }) {
                                    selected.set(Some(index));
                                }
                            },
                        }
                    }
                    if timeline.steps.is_empty() {
                        div { class: "summary-empty", "Nothing yet" }
                    }
                }
                if let Some(index) = selected() {
                    if let Some(step) = timeline.steps.get(index).cloned() {
                        if let TimelineStep::Tool {
                            title,
                            request,
                            description,
                            response,
                            images,
                        } = step
                        {
                            StepInspector {
                                title,
                                request,
                                description,
                                response,
                                images,
                                on_back: move |_| selected.set(None),
                            }
                        }
                    }
                }
            }
        }
    }
}

/// One rail row: tool (tappable), thinking (static), or live (pulsing).
#[component]
fn SummaryRow(step: TimelineStep, on_tap: EventHandler<()>) -> Element {
    match step {
        TimelineStep::Tool { title, .. } => rsx! {
            button {
                class: "summary-row summary-tool",
                r#type: "button",
                onclick: move |_| on_tap.call(()),
                span { class: "summary-glyph", ">_" }
                span { class: "summary-title", "{title}" }
                span { class: "summary-chevron", "›" }
            }
        },
        TimelineStep::Thinking { summary } => rsx! {
            div { class: "summary-row summary-thinking",
                span { class: "summary-dot", "·" }
                p { class: "summary-prose", "{summary}" }
            }
        },
        TimelineStep::Active { label } => rsx! {
            div { class: "summary-row summary-active",
                span { class: "summary-pulse", "" }
                span { class: "summary-live-label", "{label}" }
            }
        },
    }
}

/// Slide-in detail for one tool step: Request, Description, Response.
#[component]
fn StepInspector(
    title: String,
    request: String,
    description: String,
    response: String,
    images: Vec<String>,
    on_back: EventHandler<()>,
) -> Element {
    let is_burst = images.len() >= 4;
    rsx! {
        div { class: "step-inspector", "data-swipe-back": "true",
            div { class: "step-inspector-head",
                button {
                    class: "step-back",
                    r#type: "button",
                    "data-back": "true",
                    "aria-label": "Back",
                    onclick: move |_| on_back.call(()),
                    "←"
                }
                span { class: "step-inspector-title", "{title}" }
                if !response.is_empty() {
                    button {
                        class: "step-copy",
                        r#type: "button",
                        onclick: {
                            let text = response.clone();
                            move |_| bridge::copy_text(&text)
                        },
                        "Copy"
                    }
                }
            }
            div { class: "step-sections",
                section { class: "step-section",
                    h4 { "Request" }
                    if request.is_empty() {
                        p { class: "step-muted", "—" }
                    } else {
                        pre { class: "step-request hscroll", "data-no-swipe": "true", "{request}" }
                    }
                }
                if !description.is_empty() {
                    section { class: "step-section",
                        h4 { "Description" }
                        p { class: "step-description", "{description}" }
                    }
                }
                section { class: "step-section",
                    h4 { "Response" }
                    if images.len() == 1 {
                        img { class: "step-image", src: "{images[0]}", alt: "Tool screenshot" }
                    } else if is_burst {
                        div { class: "step-burst",
                            for src in &images {
                                img { class: "step-burst-img", src: "{src}", alt: "Burst frame" }
                            }
                        }
                    } else if !images.is_empty() {
                        div { class: "step-images",
                            for src in &images {
                                img { class: "step-image", src: "{src}", alt: "Tool screenshot" }
                            }
                        }
                    }
                    if response.is_empty() {
                        p { class: "step-muted",
                            if images.is_empty() { "Running…" } else { "—" }
                        }
                    } else {
                        pre {
                            class: "step-response hscroll",
                            "data-no-swipe": "true",
                            "{response}"
                        }
                    }
                }
            }
        }
    }
}

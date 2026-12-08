//! Spike 1 stress transcript, relocated into the Diagnostics sheet.
//!
//! This is the only surface that renders the coalesced `ChatModel` runs;
//! the production chat view (Section 10) reads `AppModel` messages instead.

use dioxus::prelude::*;
use mesa_proto::RunStatus;

use crate::bridge;
use crate::chat::{ChatModel, RunView, TailView};

#[component]
pub fn StressView(model: Signal<ChatModel>) -> Element {
    use_effect(move || {
        // Reading the model makes this effect re-run after every coalesced tick.
        let _runs = model.read().runs.len();
        bridge::chat_after_render("stress-scroller");
    });
    let runs = model.read();
    let tail_index = runs.runs.len().saturating_sub(1);
    rsx! {
        div { id: "stress-scroller", class: "stress-scroller",
            for (index, run) in runs.runs.iter().enumerate() {
                {render_run(run, index == tail_index)}
            }
        }
    }
}

fn render_run(run: &RunView, streaming: bool) -> Element {
    let key = format!("run-{}", run.run_id);
    let status = status_name(run.status);
    rsx! {
        div { key: "{key}", class: "run",
            div { class: "run-head", "run {run.run_id} · {status}" }
            for (index, block) in run.doc.completed.iter().enumerate() {
                div {
                    key: "{key}-b{index}",
                    class: "md-block",
                    dangerous_inner_html: "{block.html}",
                }
            }
            if streaming {
                {render_tail(run.doc.tail_view())}
            }
        }
    }
}

fn render_tail(tail: TailView) -> Element {
    let TailView {
        prose_html,
        open_fence,
    } = tail;
    rsx! {
        div { class: "tail-wrap",
            div { class: "md-tail", dangerous_inner_html: "{prose_html}" }
            if let Some((language, code)) = open_fence {
                div { class: "tail-fence",
                    div { class: "fence-lang", "{language}" }
                    pre { code { "{code}" } }
                }
            }
        }
    }
}

fn status_name(status: RunStatus) -> &'static str {
    match status {
        RunStatus::Running => "running",
        RunStatus::Completed => "completed",
        RunStatus::Interrupted => "interrupted",
        RunStatus::Failed => "failed",
    }
}

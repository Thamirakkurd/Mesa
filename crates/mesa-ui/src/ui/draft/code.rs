//! The code behind what is shown: what was changed last, and what draws the page.

use dioxus::prelude::*;

use crate::model::AppModel;
use crate::ui::sheets::diff_sheet::DiffFileView;

#[component]
pub fn DraftCodePanel(app: Signal<AppModel>) -> Element {
    let state = app.read();
    let changed = state
        .turn_diff
        .clone()
        .map_or(Vec::new(), |diff| diff.files);
    let pieces = state.draft_code.clone();
    rsx! {
        div { class: "draft-code",
            if !changed.is_empty() {
                h2 { class: "kit-label", "Changed last" }
                for file in changed {
                    DiffFileView { key: "{file.path}", file }
                }
            }
            h2 { class: "kit-label", "On this page" }
            if pieces.is_empty() {
                p { class: "pages-note", "Mesa found none of its words in the code." }
            }
            for piece in pieces {
                details { key: "{piece.path}:{piece.from}", class: "diff-file",
                    summary {
                        "{piece.name}"
                        span { class: "draft-place", "{piece.path}:{piece.from}" }
                    }
                    pre { class: "diff-pre", "{piece.text}" }
                }
            }
        }
    }
}

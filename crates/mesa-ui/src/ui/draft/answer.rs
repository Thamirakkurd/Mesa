//! The answer to a change, small, above the text box.

use dioxus::prelude::*;
use mesa_proto::{
    ClientBody, DraftWay, LiveStage, MessageRole, MessageStatus, TestAppOp, TestStage,
    TurnCheckpointSummary,
};

use crate::bridge;
use crate::model::{compact_tokens, ActiveStreamState, AppModel, DraftNow};
use crate::ui::chat::composer::send_words;
use crate::ui::chat::message::live_view;
use crate::ui::draft::put_answer_away;
use crate::ui::draft::stage::question;
use crate::ui::shell::overlay::Overlay;

/// More words than this are read in the chat.
const MOST_CHARS: usize = 320;

/// `menu.rs, 1 line` or `2 files, 8 lines`
fn changed_files(change: &TurnCheckpointSummary) -> String {
    let lines = change.insertions.max(change.deletions);
    let lines = if lines == 1 {
        "1 line".to_owned()
    } else {
        format!("{lines} lines")
    };
    match &change.files[..] {
        [path] => {
            let name = path.rsplit('/').next().unwrap_or(path);
            format!("{name}, {lines}")
        }
        _ => format!("{} files, {lines}", change.files_changed),
    }
}

/// The words without the signs of Markdown, cut at a word when they are too long.
fn plain(text: &str) -> String {
    let last = text.trim().rsplit("\n\n").next().unwrap_or("");
    let clean = last.replace(['`', '*', '#'], "");
    if clean.chars().count() <= MOST_CHARS {
        return clean;
    }
    let cut: String = clean.chars().take(MOST_CHARS).collect();
    let end = cut.rfind(' ').unwrap_or(cut.len());
    format!("{}…", &cut[..end])
}

#[component]
pub fn DraftAnswer(
    app: Signal<AppModel>,
    stream: Signal<ActiveStreamState>,
    overlay: Signal<Overlay>,
    /// How many messages there were when Draft UI was opened.
    before: usize,
) -> Element {
    let state = app.read();
    let unclear = match &state.draft_now {
        DraftNow::Shown { unclear } if !state.is_generating() => unclear.first().cloned(),
        _ => None,
    };
    if let Some(unclear) = unclear {
        let ask = format!("Mesa cannot read this line of the code: {unclear}\nPlease repair it.");
        return rsx! {
            div { class: "draft-answer",
                p { "Something in the code is not right." }
                p { class: "draft-facts", "{unclear}" }
                button {
                    class: "text-btn",
                    r#type: "button",
                    onclick: move |_| {
                        send_words(app, overlay, &ask);
                    },
                    "Ask to fix it"
                }
            }
        };
    }
    let live = state.draft_live.as_ref();
    let is_at_app =
        live.is_some_and(|live| live.way == DraftWay::App && live.stage == LiveStage::On);
    // The app on the screen is the one from before the change.
    if let (true, TestStage::Failed(problem)) = (is_at_app, &state.test_app.stage) {
        let ask = question(&problem.what, &problem.lines.join("\n"), true);
        let first = problem.lines.first().cloned().unwrap_or_default();
        let what = problem.what.clone();
        return rsx! {
            div { class: "draft-answer",
                p { "{what}." }
                p { class: "draft-facts", "{first}" }
                if !problem.ours {
                    button {
                        class: "text-btn",
                        r#type: "button",
                        onclick: move |_| {
                            send_words(app, overlay, &ask);
                        },
                        "Ask to fix it"
                    }
                }
            }
        };
    }
    if is_at_app && state.test_app.stage == TestStage::Ready {
        let note = state.test_app.note.clone();
        return rsx! {
            div { class: "draft-answer",
                p { "The new app is ready." }
                p { class: "draft-facts", "{note}" }
                button {
                    class: "text-btn",
                    r#type: "button",
                    onclick: move |_| {
                        bridge::send_body(ClientBody::TestApp(TestAppOp::Install));
                    },
                    "Install it"
                }
            }
        };
    }
    let mut answers = state.messages.iter().skip(before);
    let newest = answers.rfind(|view| view.msg.role == MessageRole::Assistant);
    let Some(view) = newest.cloned() else {
        return rsx! {};
    };
    if state.draft_read.as_ref() == Some(&view.msg.id) {
        return rsx! {};
    }
    let view = live_view(view, stream);
    let message = &view.msg;
    let words = match (&message.status, &message.error_text) {
        (MessageStatus::Error, Some(error)) => error.clone(),
        _ => plain(&message.content),
    };
    let working = message.status == MessageStatus::Streaming;
    let change = state
        .checkpoints
        .iter()
        .find(|one| one.message_id == message.id);
    // What was taken back is not there any more.
    if change.is_some_and(|change| change.reverted) {
        return rsx! {};
    }
    let mut facts = Vec::new();
    if let Some(change) = change.filter(|one| one.files_changed > 0) {
        facts.push(changed_files(change));
    }
    let tokens = message.input_tokens.unwrap_or(0) + message.output_tokens.unwrap_or(0);
    if !working && tokens > 0 {
        facts.push(format!("{} tokens", compact_tokens(u64::from(tokens))));
    }
    let facts = facts.join(" · ");
    rsx! {
        div { class: "draft-answer", onclick: move |_| put_answer_away(app),
            if words.is_empty() && working {
                p { class: "draft-thinks", "Changing it…" }
            } else {
                p { "{words}" }
            }
            if !facts.is_empty() {
                p { class: "draft-facts", "{facts}" }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_the_file_and_the_lines() {
        let change = |files: &[&str], insertions, deletions| TurnCheckpointSummary {
            files_changed: files.len() as u32,
            insertions,
            deletions,
            files: files.iter().map(|&file| file.to_owned()).collect(),
            ..TurnCheckpointSummary::default()
        };
        assert_eq!(
            changed_files(&change(&["src/ui/menu.rs"], 1, 1)),
            "menu.rs, 1 line"
        );
        let two = change(&["a/menu.rs", "b.css"], 3, 8);
        assert_eq!(changed_files(&two), "2 files, 8 lines");
    }

    #[test]
    fn the_last_words_without_signs() {
        assert_eq!(
            plain("I look.\n\nThe `menu` is **round** now."),
            "The menu is round now."
        );
        let long = plain(&"word ".repeat(200));
        assert!(long.ends_with("word…") && long.chars().count() <= MOST_CHARS);
    }
}

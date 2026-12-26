//! Copy exactly one item: a chat message, an orchestrator report or step, a
//! Table prompt, a seat answer or the Chair synthesis.
//!
//! The text is resolved from the model by message id at tap time, never from
//! the visible DOM, so a recycled row, a session switch or a half-selected
//! chat can never change what is copied. "Copied" shows only after the
//! clipboard bridge reports success; a failure opens the isolated Select
//! text sheet with the one item instead of ever copying the whole chat.

use dioxus::prelude::*;
use gloo_timers::future::TimeoutFuture;
use mesa_proto::{copy_failure_note, message_copy_text, non_blank};

use crate::bridge;
use crate::model::{ActiveStreamState, AppModel, SelectTextTarget};
use crate::ui::chat::picture_view::take_picture;
use crate::ui::kit::icons::{Icon, IconName};

/// How long a successful copy shows its check mark.
const COPIED_MS: u32 = 1200;

/// What a copy button copies.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CopySource {
    /// The chat message with this persisted id (live text while streaming).
    Message(String),
    /// Text already scoped to one item by the caller (a run report, a step,
    /// a seat answer).
    Text(String),
}

/// Text to copy for `source`, or `None` when there is nothing to copy.
pub fn resolve_copy(
    app: &AppModel,
    stream: Option<&ActiveStreamState>,
    source: &CopySource,
) -> Option<String> {
    match source {
        CopySource::Text(text) => non_blank(text),
        CopySource::Message(id) => {
            let live = stream
                .and_then(|state| state.by_id.get(id))
                .map(|entry| entry.content.as_str());
            let messages = app.messages.iter().map(|view| &view.msg);
            message_copy_text(messages, id, live)
        }
    }
}

/// Open the isolated Select text sheet for one item.
pub fn open_select_text(
    mut app: Signal<AppModel>,
    label: &str,
    text: String,
    note: Option<String>,
) {
    app.write().select_text = Some(SelectTextTarget {
        label: label.to_owned(),
        text,
        note,
    });
}

/// Open the Select text sheet for one item, resolved like a copy.
pub fn open_source_select(
    app: Signal<AppModel>,
    stream: Signal<ActiveStreamState>,
    source: &CopySource,
    what: &str,
) {
    let live = stream.peek();
    let text = resolve_copy(&app.read(), Some(&*live), source);
    if let Some(text) = text {
        open_select_text(app, what, text, None);
    }
}

/// A single-item copy button. `label` is the accessible name (and the
/// visible text for the `pill` form); `what` names the item in the failure
/// note.
#[component]
pub fn CopyButton(
    app: Signal<AppModel>,
    source: CopySource,
    label: String,
    what: String,
    stream: Signal<ActiveStreamState>,
    #[props(default)] pill: bool,
    /// The id of a picture that belongs to it. Android copies it together with the text.
    #[props(default)]
    picture: Option<String>,
) -> Element {
    // The source that last copied, so a reused row never shows another
    // item's check mark, and a ticket so only the latest tap reports.
    let mut done = use_signal(|| None::<CopySource>);
    let mut ticket = use_signal(|| 0u32);
    let shown = done.read().as_ref() == Some(&source);
    let class = match (pill, shown) {
        (true, true) => "pill-btn small copy-btn no-blur done",
        (true, false) => "pill-btn small copy-btn no-blur",
        (false, true) => "icon-btn small copy-btn no-blur done",
        (false, false) => "icon-btn small copy-btn no-blur",
    };
    let icon = if shown {
        IconName::Check
    } else {
        IconName::Copy
    };
    let text_label = if shown { "Copied" } else { label.as_str() };
    let tap_source = source.clone();
    rsx! {
        button {
            class: "{class}",
            r#type: "button",
            title: "{label}",
            "aria-label": "{label}",
            onclick: move |event| {
                // A tap on the button must never reach the row's own handlers.
                event.stop_propagation();
                let source = tap_source.clone();
                let what = what.clone();
                let live = stream.peek();
                let text = resolve_copy(&app.read(), Some(&*live), &source);
                if text.is_none() && picture.is_none() {
                    return;
                }
                let text = text.unwrap_or_default();
                if let Some(id) = &picture {
                    take_picture(&app.read(), id, &text, false);
                }
                let by_android = picture.is_some();
                let tap = ticket.peek().wrapping_add(1);
                ticket.set(tap);
                spawn(async move {
                    let ok = by_android || bridge::copy_text_checked(&text).await;
                    // A newer tap, or an unmounted row, owns the feedback.
                    if ticket.try_read().ok().map(|t| *t) != Some(tap) {
                        return;
                    }
                    if ok {
                        let _ = done.try_write().map(|mut w| *w = Some(source.clone()));
                        TimeoutFuture::new(COPIED_MS).await;
                        if ticket.try_read().ok().map(|t| *t) == Some(tap) {
                            let _ = done.try_write().map(|mut w| *w = None);
                        }
                    } else {
                        let _ = done.try_write().map(|mut w| *w = None);
                        open_select_text(app, &what, text, Some(copy_failure_note(&what)));
                    }
                });
            },
            if pill {
                Icon { name: icon, size: 18 }
                span { "{text_label}" }
            } else {
                Icon { name: icon, size: 20 }
            }
        }
    }
}

/// A button that opens the isolated Select text sheet for one item.
#[component]
pub fn SelectTextButton(
    app: Signal<AppModel>,
    source: CopySource,
    what: String,
    stream: Signal<ActiveStreamState>,
) -> Element {
    rsx! {
        button {
            class: "icon-btn small copy-btn no-blur",
            r#type: "button",
            title: "Select text",
            "aria-label": "Select text",
            onclick: move |event| {
                event.stop_propagation();
                open_source_select(app, stream, &source, &what);
            },
            Icon { name: IconName::SelectText, size: 20 }
        }
    }
}

#[cfg(test)]
mod tests {
    use mesa_proto::{ChatMessage, MessageRole, MessageStatus};

    use super::{resolve_copy, CopySource};
    use crate::chat::StreamingDoc;
    use crate::model::{ActiveStreamState, AppModel, MessageView, StreamingMessage};

    fn view(id: &str, status: MessageStatus, content: &str) -> MessageView {
        MessageView {
            msg: ChatMessage {
                id: id.to_owned(),
                session_id: "s1".to_owned(),
                role: MessageRole::Assistant,
                content: content.to_owned(),
                thinking: String::new(),
                status,
                error_text: None,
                input_tokens: None,
                output_tokens: None,
                created_at_ms: 0,
                attachment_names: Vec::new(),
                tool_trace: Vec::new(),
                thinking_steps: Vec::new(),
                tool_places: Vec::new(),
                cached_input_tokens: 0,
                thinking_tokens: 0,
                vision_images: 0,
                usage_cost_micro_usd: 0,
                usage_billing: String::new(),
            },
            doc: StreamingDoc::default(),
            tool_capped: false,
            tool_marks: Vec::new(),
        }
    }

    fn model(views: Vec<MessageView>) -> AppModel {
        AppModel {
            messages: views,
            ..AppModel::default()
        }
    }

    #[test]
    fn resolves_the_message_with_the_tapped_id_only() {
        let app = model(vec![
            view("a", MessageStatus::Complete, "first"),
            view("b", MessageStatus::Complete, "second"),
        ]);
        let source = CopySource::Message("b".to_owned());
        assert_eq!(resolve_copy(&app, None, &source), Some("second".to_owned()));
        let missing = CopySource::Message("c".to_owned());
        assert_eq!(resolve_copy(&app, None, &missing), None);
    }

    #[test]
    fn scoped_text_is_copied_verbatim_and_blank_is_refused() {
        let app = AppModel::default();
        let raw = "  keep\n\n    indent\t\n";
        let source = CopySource::Text(raw.to_owned());
        assert_eq!(resolve_copy(&app, None, &source), Some(raw.to_owned()));
        let blank = CopySource::Text(" \n ".to_owned());
        assert_eq!(resolve_copy(&app, None, &blank), None);
    }

    #[test]
    fn a_streaming_message_copies_its_live_snapshot() {
        let app = model(vec![view("a", MessageStatus::Streaming, "stale")]);
        let mut stream = ActiveStreamState::default();
        let entry = StreamingMessage {
            session_id: "s1".to_owned(),
            content: "live so far".to_owned(),
            thinking: String::new(),
            tool_trace: Vec::new(),
            thinking_steps: Vec::new(),
            status: MessageStatus::Streaming,
            doc: StreamingDoc::default(),
            tool_marks: Vec::new(),
        };
        stream.by_id.insert("a".to_owned(), entry);
        let source = CopySource::Message("a".to_owned());
        let text = resolve_copy(&app, Some(&stream), &source);
        assert_eq!(text, Some("live so far".to_owned()));
    }

    #[test]
    fn a_settled_message_ignores_a_leftover_stream_entry() {
        let app = model(vec![view("a", MessageStatus::Complete, "final text")]);
        let mut stream = ActiveStreamState::default();
        let entry = StreamingMessage {
            session_id: "s1".to_owned(),
            content: "old live text".to_owned(),
            thinking: String::new(),
            tool_trace: Vec::new(),
            thinking_steps: Vec::new(),
            status: MessageStatus::Streaming,
            doc: StreamingDoc::default(),
            tool_marks: Vec::new(),
        };
        stream.by_id.insert("a".to_owned(), entry);
        let source = CopySource::Message("a".to_owned());
        let text = resolve_copy(&app, Some(&stream), &source);
        assert_eq!(text, Some("final text".to_owned()));
    }
}

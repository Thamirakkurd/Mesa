//! A live block over the whole screen: change it in words, and go back to how it was.
//!
//! The answer itself shows live blocks through `mesa-live.js`, which also runs the one here.

use dioxus::prelude::*;
use js_sys::Reflect;
use mesa_proto::{live_title, live_versions, ClientBody, MessageRole, MessageStatus};
use wasm_bindgen::{prelude::Closure, JsCast, JsValue};

use crate::bridge;
use crate::model::AppModel;
use crate::ui::chat::composer::send_words;
use crate::ui::kit::icons::{Icon, IconName};
use crate::ui::shell::nav::Nav;
use crate::ui::shell::overlay::Overlay;

/// Where `mesa-live.js` puts the frame.
const STAGE_ID: &str = "live-stage";

/// The live block that is open, as it was when it was opened.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LivePiece {
    pub title: String,
    pub code: String,
}

/// How far a change is that was asked for here.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Asked {
    Nothing,
    /// There were so many versions when it was asked for.
    Waiting(usize),
    /// The answer has no new version.
    OnlyWords,
}

/// `mesa-live.js` tells here what was tapped on a card.
pub fn install_live_handler(app: Signal<AppModel>, overlay: Signal<Overlay>, nav: Nav) {
    use_hook(move || {
        let callback = Closure::wrap(Box::new(move |what: String, title: String, text: String| {
            let mut layer = overlay;
            let mut piece = nav.live;
            match what.as_str() {
                "large" => {
                    piece.set(Some(LivePiece { title, code: text }));
                    layer.set(Overlay::Live);
                }
                "save" => bridge::send_body(ClientBody::SaveLive { title, code: text }),
                "fix" => {
                    send_words(app, overlay, &fix_request(&title, &text));
                }
                _ => {}
            }
        }) as Box<dyn FnMut(String, String, String)>);
        let _ = Reflect::set(
            &js_sys::global(),
            &JsValue::from_str("onMesaLive"),
            callback.as_ref().unchecked_ref(),
        );
        callback.forget();
    });
}

fn fix_request(title: &str, fault: &str) -> String {
    format!("The live block “{title}” has a fault: {fault}\nPlease repair it.")
}

/// All versions of the open block in this chat, the oldest first, and which one was opened.
fn versions(app: &AppModel, piece: &LivePiece) -> (Vec<String>, usize) {
    let answers = app
        .messages
        .iter()
        .filter(|view| view.msg.role == MessageRole::Assistant)
        .filter(|view| view.msg.status != MessageStatus::Streaming)
        .map(|view| view.msg.content.as_str());
    let found = live_versions(answers, &piece.title);
    match found
        .iter()
        .position(|code| code.trim() == piece.code.trim())
    {
        Some(at) => (found, at),
        // It was ordinary HTML that the user has run.
        None => (vec![piece.code.clone()], 0),
    }
}

#[component]
pub fn LiveView(app: Signal<AppModel>, mut overlay: Signal<Overlay>) -> Element {
    let nav = use_context::<Nav>();
    let Some(piece) = (nav.live)() else {
        return rsx! {};
    };
    let (found, opened) = versions(&app.read(), &piece);
    let count = found.len();
    let mut chosen = use_signal(|| opened);
    let mut asked = use_signal(|| Asked::Nothing);
    let mut began = use_signal(|| false);
    let mut words = use_signal(String::new);
    let mut shows_code = use_signal(|| false);
    let generating = app.read().is_generating();

    // An answer has ended: show what it changed.
    use_effect(use_reactive!(|(count, generating)| {
        let Asked::Waiting(before) = *asked.peek() else {
            return;
        };
        if count > before {
            chosen.set(count - 1);
            asked.set(Asked::Nothing);
            began.set(false);
        } else if generating {
            began.set(true);
        } else if *began.peek() {
            asked.set(Asked::OnlyWords);
            began.set(false);
        }
    }));

    let at = chosen().min(count - 1);
    let code = found[at].clone();
    use_effect(use_reactive!(|code| bridge::live_stage(STAGE_ID, &code)));
    use_drop(bridge::live_unstage);

    let title = piece.title.clone();
    let save = ClientBody::SaveLive {
        title: title.clone(),
        code: code.clone(),
    };
    let waiting = matches!(asked(), Asked::Waiting(_));
    let mut ask = move || {
        let text = words.peek().trim().to_owned();
        let live = live_title("live").unwrap_or_default();
        let named = if title == live {
            String::new()
        } else {
            format!(" “{title}”")
        };
        if text.is_empty()
            || !send_words(
                app,
                overlay,
                &format!("Change the live block{named}: {text}"),
            )
        {
            return;
        }
        words.set(String::new());
        began.set(false);
        asked.set(Asked::Waiting(count));
    };
    let mut ask_by_key = ask.clone();
    rsx! {
        section { class: "live-view",
            div { class: "live-stage", id: STAGE_ID }
            if shows_code() {
                pre { class: "live-source", "{code}" }
            }
            header { class: "topbar",
                div { class: "head-title live-title",
                    button {
                        class: "icon-btn",
                        r#type: "button",
                        title: "Close",
                        onclick: move |_| overlay.set(Overlay::None),
                        Icon { name: IconName::Close, size: 24 }
                    }
                    span { class: "head-title-main", "{piece.title}" }
                }
                div { class: "head-actions",
                    button {
                        class: "icon-btn",
                        r#type: "button",
                        title: "Show the code",
                        aria_pressed: shows_code().to_string(),
                        onclick: move |_| shows_code.toggle(),
                        Icon { name: IconName::Code, size: 22 }
                    }
                    button {
                        class: "icon-btn",
                        r#type: "button",
                        title: "Save",
                        onclick: move |_| bridge::send_body(save.clone()),
                        Icon { name: IconName::Download, size: 22 }
                    }
                }
            }
            div { class: "live-dock",
                if count > 1 {
                    div { class: "live-versions",
                        button {
                            class: "icon-btn",
                            r#type: "button",
                            title: "Older version",
                            disabled: at == 0,
                            onclick: move |_| chosen.set(at.saturating_sub(1)),
                            Icon { name: IconName::Back, size: 20 }
                        }
                        span { "Version {at + 1} of {count}" }
                        button {
                            class: "icon-btn",
                            r#type: "button",
                            title: "Newer version",
                            disabled: at + 1 == count,
                            onclick: move |_| chosen.set(at + 1),
                            Icon { name: IconName::ChevronRight, size: 20 }
                        }
                    }
                }
                if asked() == Asked::OnlyWords {
                    button {
                        class: "live-answered",
                        r#type: "button",
                        onclick: move |_| overlay.set(Overlay::None),
                        "The answer is in the chat"
                    }
                }
                div { class: "live-ask glass",
                    input {
                        r#type: "text",
                        value: "{words}",
                        placeholder: if waiting { "Changing it…" } else { "Change it…" },
                        enterkeyhint: "send",
                        oninput: move |event| words.set(event.value()),
                        onkeydown: move |event| {
                            if event.key() == Key::Enter {
                                ask_by_key();
                            }
                        },
                    }
                    button {
                        class: if waiting { "round-btn busy" } else { "round-btn" },
                        r#type: "button",
                        title: "Send",
                        onclick: move |_| ask(),
                        Icon {
                            name: if waiting { IconName::Spinner } else { IconName::ArrowUp },
                            size: 24,
                        }
                    }
                }
            }
        }
    }
}

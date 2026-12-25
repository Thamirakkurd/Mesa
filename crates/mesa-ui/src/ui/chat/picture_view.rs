//! A picture of the chat over the whole screen, which `mesa-motion.js` zooms and moves, or a 3D
//! model, which `mesa-model.js` turns.

use dioxus::prelude::*;
use mesa_proto::{AttachmentSummary, ClientBody, MADE_ID};

use crate::bridge;
use crate::model::AppModel;
use crate::ui::kit::icons::{Icon, IconName};
use crate::ui::shell::nav::Nav;
use crate::ui::shell::overlay::Overlay;

const VIEW_ID: &str = "picture-view";
const MODEL_ID: &str = "model-stage";

/// Whether there is something to show large.
pub fn is_picture(file: &AttachmentSummary) -> bool {
    !file.thumbnail.is_empty() && matches!(file.kind.as_str(), "image" | "screenshot")
}

pub fn open_picture(
    app: Signal<AppModel>,
    nav: Nav,
    mut overlay: Signal<Overlay>,
    file: AttachmentSummary,
) {
    bridge::send_body(ClientBody::OpenPicture {
        session_id: app.peek().active_session_id.clone().unwrap_or_default(),
        id: file.id.clone(),
    });
    let mut picture = nav.picture;
    picture.set(Some(file));
    overlay.set(Overlay::Picture);
}

/// Have Android copy the picture with `words`, or save it to the photos.
pub fn take_picture(app: &AppModel, id: &str, words: &str, save: bool) {
    bridge::send_body(ClientBody::TakePicture {
        session_id: app.active_session_id.clone().unwrap_or_default(),
        id: id.to_owned(),
        words: words.to_owned(),
        save,
    });
}

#[component]
pub fn PictureView(app: Signal<AppModel>, mut overlay: Signal<Overlay>) -> Element {
    let nav = use_context::<Nav>();
    use_effect(move || match nav.picture.peek().as_ref() {
        Some(file) if file.kind == "model" => {
            let path = file.id.strip_prefix(MADE_ID).unwrap_or_default();
            bridge::model_view(MODEL_ID, path);
        }
        _ => bridge::picture_view(VIEW_ID),
    });
    let Some(file) = (nav.picture)() else {
        return rsx! {};
    };
    if file.kind == "model" {
        let path = file.id.strip_prefix(MADE_ID).unwrap_or_default().to_owned();
        return rsx! {
            section { id: VIEW_ID, class: "picture-view model-view", role: "dialog", aria_label: "{file.name}",
                // `mesa-model.js` fills it.
                div { id: MODEL_ID, class: "model-stage" }
                button {
                    class: "picture-btn away",
                    r#type: "button",
                    title: "Close",
                    onclick: move |_| overlay.set(Overlay::None),
                    Icon { name: IconName::Close, size: 24 }
                }
                button {
                    class: "picture-btn save",
                    r#type: "button",
                    title: "Open in another app",
                    onclick: move |_| {
                        bridge::send_body(ClientBody::OpenMade { path: path.clone() });
                    },
                    Icon { name: IconName::Share, size: 22 }
                }
            }
        };
    }
    let state = app.read();
    let large = state.picture.as_ref().filter(|large| large.id == file.id);
    let gone = large.is_some_and(|large| large.data.is_empty());
    // The small one stands there until the large one has come. A file that an answer names is
    // in the page already.
    let src = match (file.id.strip_prefix(MADE_ID), large.filter(|_| !gone)) {
        (Some(path), _) => bridge::made_url(path),
        (None, Some(large)) => format!("data:{};base64,{}", large.mime, large.data),
        (None, None) => format!("data:image/jpeg;base64,{}", file.thumbnail),
    };
    let is_video = file.kind == "video";
    let (copied, saved) = (file.id.clone(), file.id.clone());
    rsx! {
        section { id: VIEW_ID, class: "picture-view", role: "dialog", aria_label: "{file.name}",
            if is_video {
                video {
                    class: "picture",
                    src: "{src}",
                    controls: true,
                    autoplay: true,
                    r#loop: true,
                    "playsinline": "true",
                    "controlslist": "nodownload nofullscreen noremoteplayback noplaybackrate",
                }
            } else {
                img { class: "picture", src: "{src}", alt: "{file.name}", draggable: "false" }
            }
            button {
                class: "picture-btn away",
                r#type: "button",
                title: "Close",
                onclick: move |_| overlay.set(Overlay::None),
                Icon { name: IconName::Close, size: 24 }
            }
            if gone {
                p { class: "picture-note", "Only this small copy is left on the phone" }
            } else {
                if !is_video {
                    button {
                        class: "picture-btn copy",
                        r#type: "button",
                        title: "Copy picture",
                        onclick: move |_| take_picture(&app.read(), &copied, "", false),
                        Icon { name: IconName::Copy, size: 22 }
                    }
                }
                button {
                    class: "picture-btn save",
                    r#type: "button",
                    title: "Save to photos",
                    onclick: move |_| take_picture(&app.read(), &saved, "", true),
                    Icon { name: IconName::Download, size: 22 }
                }
            }
        }
    }
}

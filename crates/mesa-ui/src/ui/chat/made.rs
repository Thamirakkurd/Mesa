//! Files that a model made and names in its answer. `mesa-made.js` shows pictures, videos and 3D
//! models there and tells here what was tapped.

use dioxus::prelude::*;
use js_sys::Reflect;
use mesa_proto::{AttachmentSummary, ClientBody, MADE_ID};
use wasm_bindgen::{prelude::Closure, JsCast, JsValue};

use crate::bridge;
use crate::model::AppModel;
use crate::ui::draft::open_server;
use crate::ui::shell::nav::{Nav, View};
use crate::ui::shell::overlay::Overlay;

/// What another app shows better than a page of text, or alone can show.
const ELSEWHERE: [&str; 34] = [
    "pdf", "zip", "gz", "xz", "tar", "7z", "rar", "apk", "aab", "doc", "docx", "xls", "xlsx",
    "ppt", "pptx", "odt", "ods", "odp", "epub", "mp3", "wav", "ogg", "opus", "m4a", "flac", "mkv",
    "ttf", "otf", "psd", "blend", "glb", "stl", "db", "html",
];

fn opens_elsewhere(path: &str) -> bool {
    let end = path
        .rsplit_once('.')
        .map(|(_, end)| end.to_ascii_lowercase());
    end.is_some_and(|end| ELSEWHERE.contains(&end.as_str()))
}

/// The large view takes it like a picture of a message.
fn as_picture(path: &str, kind: &str) -> AttachmentSummary {
    AttachmentSummary {
        id: format!("{MADE_ID}{path}"),
        name: path.rsplit('/').next().unwrap_or(path).to_owned(),
        kind: match kind {
            "video" | "model" => kind,
            _ => "image",
        }
        .to_owned(),
        ..AttachmentSummary::default()
    }
}

pub fn install_made_handler(app: Signal<AppModel>, overlay: Signal<Overlay>, nav: Nav) {
    use_hook(move || {
        let (mut app, mut overlay) = (app, overlay);
        let callback = Closure::wrap(Box::new(move |what: String, path: String, more: String| {
            match what.as_str() {
                "read" => {
                    let mut numbers = more.split(' ').map(|one| one.parse().unwrap_or(0));
                    bridge::send_body(ClientBody::ReadMade {
                        path,
                        at: numbers.next().unwrap_or(0),
                        known: numbers.next().unwrap_or(0),
                    });
                }
                "large" => {
                    let mut picture = nav.picture;
                    picture.set(Some(as_picture(&path, &more)));
                    overlay.set(Overlay::Picture);
                }
                "save" => bridge::send_body(ClientBody::SaveMade { path }),
                "server" => open_server(app, nav, path),
                // A picture that cannot be shown here goes to another app as well.
                "open"
                    if !more.is_empty()
                        || opens_elsewhere(&path)
                        || app.peek().active_project_id.is_none() =>
                {
                    bridge::send_body(ClientBody::OpenMade { path });
                }
                "open" => {
                    app.write().open_file(&path);
                    nav.select(app, View::Files);
                }
                _ => {}
            }
        }) as Box<dyn FnMut(String, String, String)>);
        let _ = Reflect::set(
            &js_sys::global(),
            &JsValue::from_str("onMesaMade"),
            callback.as_ref().unchecked_ref(),
        );
        callback.forget();
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_opens_where_it_can_be_read() {
        assert!(opens_elsewhere("/root/plan.PDF") && opens_elsewhere("a/song.mp3"));
        assert!(!opens_elsewhere("src/main.rs") && !opens_elsewhere("Makefile"));
        let video = as_picture("/root/out/clip.mp4", "video");
        assert_eq!(
            (video.name.as_str(), video.kind.as_str()),
            ("clip.mp4", "video")
        );
        assert_eq!(video.id, "made:/root/out/clip.mp4");
        assert_eq!(as_picture("models/man.glb", "model").kind, "model");
        assert_eq!(as_picture("a.png", "picture").kind, "image");
    }
}

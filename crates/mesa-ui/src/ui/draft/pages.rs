//! All pages of the app or website, as small pictures.

use dioxus::prelude::*;
use mesa_proto::{ClientBody, DraftWay, LiveOp};

use crate::bridge;
use crate::model::AppModel;
use crate::ui::kit::icons::{Icon, IconName};
use crate::ui::kit::sheet::Sheet;
use crate::ui::shell::nav::use_back_layer;

fn ask(op: LiveOp) {
    bridge::send_body(ClientBody::Live(op));
}

#[component]
pub fn PagesSheet(app: Signal<AppModel>, open: Signal<bool>) -> Element {
    let close = use_callback(move |()| open.set(false));
    use_back_layer(true, close);
    // The first look starts by itself.
    use_hook(|| {
        let state = app.peek();
        let walks = state.draft_live.as_ref().is_some_and(|live| live.walks);
        if state.live_pages.is_empty() && !walks {
            ask(LiveOp::Walk);
        }
    });
    let state = app.read();
    let Some(live) = state.draft_live.as_ref() else {
        return rsx! {};
    };
    let (walks, now) = (live.walks, state.live_page);
    let what = match live.way {
        DraftWay::App => "app",
        _ => "website",
    };
    let pages = state.live_pages.clone();
    rsx! {
        Sheet { title: "All pages", on_close: close,
            p { class: "pages-note",
                if walks {
                    Icon { name: IconName::Spinner, size: 16, class: "icon-spin" }
                    "Mesa is going through the {what} by itself."
                } else if pages.is_empty() {
                    "Mesa has found no page."
                } else {
                    "Mesa has gone through the {what} by itself. Tap a page to open it there."
                }
            }
            div { class: "pages",
                for page in pages {
                    button {
                        key: "{page.number}",
                        class: if page.number == now && !walks { "on" } else { "" },
                        r#type: "button",
                        onclick: move |_| {
                            app.write().live_page = page.number;
                            ask(LiveOp::OpenPage(page.number));
                            open.set(false);
                        },
                        if page.picture.is_empty() {
                            i {}
                        } else {
                            img { src: "data:image/jpeg;base64,{page.picture}", alt: "" }
                        }
                        "{page.name}"
                    }
                }
            }
            button {
                class: "btn",
                r#type: "button",
                onclick: move |_| ask(if walks { LiveOp::StopWalk } else { LiveOp::Walk }),
                if walks {
                    "Stop"
                } else {
                    "Look again"
                }
            }
        }
    }
}

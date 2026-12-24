//! Draft UI: the app of the project itself, its website, or a drawing of the app, with the
//! ordinary text box below it.
//!
//! Android shows an app or a website in a gap of the page (`mesa-stage.js`). A drawing comes
//! from the daemon, and `mesa-draft.js` shows it.

mod answer;
mod code;
mod pages;
mod stage;
mod title;

use dioxus::prelude::*;
use js_sys::Reflect;
use mesa_proto::{
    ClientBody, DraftLive, DraftPhone, DraftView, DraftWay, LiveOp, LiveStage, NoDraft,
};
use wasm_bindgen::{prelude::Closure, JsCast, JsValue};

use self::answer::DraftAnswer;
use self::code::DraftCodePanel;
use self::pages::PagesSheet;
use self::stage::LiveGap;
use self::title::{DraftTitle, WayMenu};
use crate::bridge;
use crate::model::{ActiveStreamState, AppModel, DraftNow};
use crate::ui::chat::composer::Composer;
use crate::ui::kit::icons::{Icon, IconName};
use crate::ui::kit::NoticeToast;
use crate::ui::sheets::permission::PermissionToast;
use crate::ui::shell::nav::{use_back_layer, Nav, Popup};
use crate::ui::shell::overlay::Overlay;

/// Where `mesa-draft.js` puts the frame.
const STAGE_ID: &str = "draft-stage";

/// Show the app or website of the open project.
pub fn open_draft(app: Signal<AppModel>, nav: Nav) {
    begin(app, nav);
    bridge::send_body(ClientBody::OpenDraft(phone()));
}

/// Show the page of a server that runs on this phone already.
pub fn open_server(app: Signal<AppModel>, nav: Nav, url: String) {
    begin(app, nav);
    let phone = phone();
    bridge::send_body(ClientBody::OpenServer { url, phone });
}

fn begin(mut app: Signal<AppModel>, nav: Nav) {
    let mut open = nav.draft;
    let mut state = app.write();
    state.draft_now = DraftNow::Reading;
    state.draft_live = None;
    state.live_pages.clear();
    drop(state);
    open.set(true);
}

/// What the app has to know about the phone.
fn phone() -> DraftPhone {
    // JavaScript counts from the wall clock to UTC.
    let ahead_min = -js_sys::Date::new_0().get_timezone_offset() as i32;
    let size = |name: &str| {
        let size = Reflect::get(&js_sys::global(), &JsValue::from_str(name));
        size.ok().and_then(|size| size.as_f64()).unwrap_or(0.0) as u16
    };
    DraftPhone {
        ahead_min,
        dark: bridge::is_dark(),
        wide: size("innerWidth"),
        high: size("innerHeight"),
    }
}

/// The app or website goes on, or another way was chosen.
pub fn on_live(app: &mut AppModel, live: DraftLive) {
    let before = app.draft_live.as_ref().map(|live| live.way);
    if before != Some(live.way) {
        app.draft_now = DraftNow::Reading;
    }
    // A new walk finds its pages anew.
    let walked = app.draft_live.as_ref().is_some_and(|live| live.walks);
    if before != Some(live.way) || (live.walks && !walked) {
        app.live_pages.clear();
        app.live_page = 0;
    }
    app.draft_live = Some(live);
}

/// The daemon has something new to show.
pub fn on_draft(app: &mut AppModel, view: DraftView) {
    app.draft_now = match view {
        DraftView::Closed => DraftNow::Closed,
        DraftView::Reading => DraftNow::Reading,
        DraftView::Nothing(why) => DraftNow::Nothing(why),
        DraftView::Page(mut page) => {
            let unclear = std::mem::take(&mut page.unclear);
            bridge::draft_show(STAGE_ID, page);
            DraftNow::Shown { unclear }
        }
    };
}

/// `mesa-draft.js` tells here what was touched, and what can be seen.
pub fn install_draft_handler(app: Signal<AppModel>) {
    use_hook(move || {
        let callback = Closure::wrap(
            Box::new(move |what: String, first: String, second: String| {
                if what != "see" {
                    put_answer_away(app);
                }
                if what == "away" {
                    return;
                }
                bridge::send_body(match what.as_str() {
                    "touch" => ClientBody::TouchDraft {
                        numbers: first.split(',').filter_map(|n| n.parse().ok()).collect(),
                        value: second,
                    },
                    _ => ClientBody::SeeDraft(first.lines().map(str::to_owned).collect()),
                });
            }) as Box<dyn FnMut(String, String, String)>,
        );
        let _ = Reflect::set(
            &js_sys::global(),
            &JsValue::from_str("onMesaDraft"),
            callback.as_ref().unchecked_ref(),
        );
        callback.forget();
    });
}

/// The user has read the answer and goes on.
fn put_answer_away(mut app: Signal<AppModel>) {
    let newest = {
        let state = app.peek();
        let last = state.messages.last();
        last.filter(|_| !state.is_generating())
            .map(|view| view.msg.id.clone())
    };
    if newest.is_some() && app.peek().draft_read != newest {
        app.write().draft_read = newest;
    }
}

/// The newest change of this chat that can be taken back.
fn last_change(app: &AppModel) -> Option<String> {
    let open = app.active_session_id.as_deref()?;
    let changes = app.checkpoints.iter().rev();
    changes
        .filter(|one| one.session_id == open && one.files_changed > 0)
        .find(|one| !one.reverted)
        .map(|one| one.message_id.clone())
}

/// There is something to see, and not only a word about it.
fn is_shown(app: &AppModel) -> bool {
    match &app.draft_live {
        Some(live) if live.way != DraftWay::Drawing => live.stage == LiveStage::On,
        _ => matches!(app.draft_now, DraftNow::Shown { .. }),
    }
}

#[component]
pub fn DraftUi(
    app: Signal<AppModel>,
    stream: Signal<ActiveStreamState>,
    overlay: Signal<Overlay>,
) -> Element {
    let nav = use_context::<Nav>();
    let close = use_callback(move |()| {
        let mut open = nav.draft;
        open.set(false);
    });
    // The phone's button to go back belongs to the app that is shown, as long as it has a use
    // for it. The daemon says when it has none.
    let back = use_callback(move |()| {
        if is_shown(&app.peek()) {
            bridge::send_body(ClientBody::BackDraft);
        } else {
            close.call(());
        }
    });
    use_back_layer(true, back);
    use_effect(move || {
        if matches!(app.read().draft_now, DraftNow::Closed) {
            close.call(());
        }
    });
    use_drop(|| {
        bridge::draft_stop();
        bridge::send_body(ClientBody::CloseDraft);
    });
    let mut shows_code = use_signal(|| false);
    let mut shows_pages = use_signal(|| false);
    let menu = use_signal(|| false);
    // Only what is answered here is shown here.
    let before = use_hook(|| app.peek().messages.len());
    let now = app.read().draft_now.clone();
    let is_shown = is_shown(&app.read());
    let way = app.read().draft_live.as_ref().map(|live| live.way);
    let has_app = app
        .read()
        .draft_live
        .as_ref()
        .is_some_and(|live| live.has_app);
    let is_live = way.is_some_and(|way| way != DraftWay::Drawing);
    let busy = app.read().is_generating();
    let change = last_change(&app.read()).filter(|_| !busy);
    let changed = change.clone();
    rsx! {
        section { class: "draft-view",
            header { class: "topbar",
                DraftTitle { app, menu, on_close: close }
                if is_shown {
                    div { class: "head-actions",
                        if is_live {
                            button {
                                class: "icon-btn",
                                r#type: "button",
                                title: "All pages",
                                onclick: move |_| shows_pages.set(true),
                                Icon { name: IconName::Pages, size: 22 }
                            }
                        }
                        if let Some(message_id) = change {
                            button {
                                class: "icon-btn",
                                r#type: "button",
                                title: "Undo the last change",
                                onclick: move |_| bridge::send_body(ClientBody::RevertTurnCheckpoint {
                                    message_id: message_id.clone(),
                                }),
                                Icon { name: IconName::Undo, size: 22 }
                            }
                        }
                        button {
                            class: "icon-btn",
                            r#type: "button",
                            title: "Show the code",
                            aria_pressed: shows_code().to_string(),
                            onclick: move |_| {
                                shows_code.toggle();
                                if shows_code() {
                                    load_code(app, changed.as_deref());
                                }
                            },
                            Icon { name: IconName::Code, size: 22 }
                        }
                    }
                }
            }
            if is_live {
                LiveGap { app }
            } else {
                div { class: if is_shown { "draft-stage" } else { "draft-stage hidden" }, id: STAGE_ID }
                match now {
                    DraftNow::Closed | DraftNow::Reading => rsx! {
                        div { class: "draft-note",
                            span { class: "draft-wait", Icon { name: IconName::Spinner, size: 26 } }
                            "Reading the code…"
                        }
                    },
                    DraftNow::Nothing(why) => rsx! { NothingToDraw { why, has_app } },
                    DraftNow::Shown { .. } => rsx! {},
                }
            }
            if shows_code() {
                DraftCodePanel { app }
            }
            div { class: "dock",
                div { class: "toast-slot",
                    PermissionToast { app }
                    NoticeToast { app, overlay }
                }
                DraftAnswer { app, stream, overlay, before }
                div { class: "dock-bar",
                    Composer { app, stream, overlay, draft: true }
                }
            }
            if menu() {
                WayMenu { app, open: menu }
            }
            if shows_pages() {
                PagesSheet { app, open: shows_pages }
            }
        }
    }
}

/// Ask for the code of the screen, and for what was changed last.
fn load_code(mut app: Signal<AppModel>, changed: Option<&str>) {
    bridge::send_body(ClientBody::LoadDraftCode);
    app.write().turn_diff = None;
    if let Some(message_id) = changed {
        bridge::send_body(ClientBody::LoadTurnDiff {
            message_id: message_id.to_owned(),
        });
    }
}

#[component]
fn NothingToDraw(why: NoDraft, has_app: bool) -> Element {
    let nav = use_context::<Nav>();
    match why {
        NoDraft::NoProject => rsx! {
            div { class: "draft-note",
                strong { "Choose a project first" }
                "Draft UI shows the app or website of a project."
                button {
                    class: "btn primary",
                    r#type: "button",
                    onclick: move |_| {
                        let (mut open, mut popup) = (nav.draft, nav.popup);
                        open.set(false);
                        popup.set(Popup::Projects);
                    },
                    "Choose a project"
                }
            }
        },
        NoDraft::Unknown => rsx! {
            div { class: "draft-note",
                strong { "Mesa cannot draw this app yet" }
                "It can draw Android apps written in Kotlin (Compose or views) and apps written \
                 with Dioxus."
                if has_app {
                    button {
                        class: "btn primary",
                        r#type: "button",
                        onclick: move |_| {
                            bridge::send_body(ClientBody::Live(LiveOp::Way(DraftWay::App)));
                        },
                        "Show the real app"
                    }
                }
            }
        },
    }
}

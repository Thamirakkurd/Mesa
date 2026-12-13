//! Phase 5 Draft UI sheet: framework confirmation, toolchain setup with SDK
//! license consent, engine/viewport preview launch, revision revert, Apply & Discard.

use dioxus::prelude::*;
use mesa_proto::{
    ClientBody, UiDraftEngine, UiDraftRevision, UiDraftStatus, UiDraftViewport, UiFramework,
};

use crate::bridge;
use crate::model::AppModel;
use crate::ui::kit::sheet::Sheet;
use crate::ui::shell::overlay::Overlay;

#[component]
pub fn UiDraftSheet(app: Signal<AppModel>, mut overlay: Signal<Overlay>) -> Element {
    let snap = app.read();
    let project_id = snap.active_project_id.clone();
    let project_name = snap.active_project_name();
    let notice = snap
        .notice
        .clone()
        .filter(|note| note.scope == "ui_draft");
    let info = project_id
        .as_deref()
        .and_then(|pid| snap.ui_draft.by_project.get(pid).cloned());
    let revs = project_id
        .as_deref()
        .and_then(|pid| snap.ui_draft.revisions_by_project.get(pid).cloned())
        .unwrap_or_default();
    let vp = snap.ui_draft.selected_viewport;
    let engine = snap.ui_draft.selected_engine;
    let accepted = snap.ui_draft.sdk_licenses_accepted;
    let progress_line = snap.ui_draft.progress_line.clone();
    let progress_pct = snap.ui_draft.progress_pct;
    drop(snap);

    let Some(project_id) = project_id else {
        return rsx! {
            Sheet {
                title: "Draft UI".to_owned(),
                on_close: move |_| overlay.set(Overlay::None),
                div { class: "preview-sheet",
                    p { class: "menu-note", "Select a project first to open Draft UI mode." }
                }
            }
        };
    };

    let framework = info
        .as_ref()
        .map(|d| d.framework)
        .unwrap_or(UiFramework::Unsupported);
    let is_active = info.as_ref().is_some_and(|d| d.status != UiDraftStatus::Idle);
    let last_error = info
        .as_ref()
        .map(|d| d.last_error.clone())
        .unwrap_or_default();

    rsx! {
        Sheet {
            title: format!("Draft UI · {project_name}"),
            on_close: move |_| overlay.set(Overlay::None),
            div { class: "preview-sheet",
                if let Some(note) = notice {
                    p {
                        class: if note.ok { "status-badge ok" } else { "field-warn" },
                        "{note.text}"
                    }
                }
                if !last_error.is_empty() {
                    p { class: "field-warn", "{last_error}" }
                }
                p { class: "menu-note", "Framework: {framework.label()}" }
                if !progress_line.is_empty() {
                    p { class: "menu-note", "{progress_line} ({progress_pct}%)" }
                }
                UiDraftSetupControls {
                    app,
                    project_id: project_id.clone(),
                    framework,
                    is_active,
                    accepted,
                }
                if is_active {
                    UiDraftActiveControls { app, project_id, engine, vp, revs }
                }
            }
        }
    }
}

#[component]
fn UiDraftSetupControls(
    mut app: Signal<AppModel>,
    project_id: String,
    framework: UiFramework,
    is_active: bool,
    accepted: bool,
) -> Element {
    let needs_license = matches!(
        framework,
        UiFramework::KotlinCompose | UiFramework::KotlinViews
    );
    let pid_detect = project_id.clone();
    let pid_start = project_id.clone();
    let pid_stop = project_id.clone();
    let pid_setup = project_id;
    rsx! {
        div { class: "preview-head-row",
            button {
                class: "btn ghost",
                r#type: "button",
                onclick: move |_| bridge::send_body(ClientBody::DetectUiDraft {
                    project_id: pid_detect.clone(),
                }),
                "Detect"
            }
            if is_active {
                button {
                    class: "btn ghost",
                    r#type: "button",
                    onclick: move |_| bridge::send_body(ClientBody::StopUiDraft {
                        project_id: pid_stop.clone(),
                    }),
                    "Stop"
                }
            } else {
                button {
                    class: "btn",
                    r#type: "button",
                    onclick: move |_| bridge::send_body(ClientBody::StartUiDraft {
                        project_id: pid_start.clone(),
                        framework,
                    }),
                    "Start Draft UI"
                }
            }
            button {
                class: "btn ghost",
                r#type: "button",
                onclick: move |_| bridge::send_body(ClientBody::SetupUiDraftToolchain {
                    project_id: pid_setup.clone(),
                    framework,
                    accept_sdk_licenses: accepted,
                }),
                "Setup toolchain"
            }
        }
        if needs_license {
            label { class: "menu-note",
                input {
                    r#type: "checkbox",
                    checked: accepted,
                    onchange: move |_| {
                        let mut m = app.write();
                        m.ui_draft.sdk_licenses_accepted = !m.ui_draft.sdk_licenses_accepted;
                    }
                }
                " Accept Android SDK licenses"
            }
        }
    }
}

#[component]
fn UiDraftActiveControls(
    mut app: Signal<AppModel>,
    project_id: String,
    engine: UiDraftEngine,
    vp: UiDraftViewport,
    revs: Vec<UiDraftRevision>,
) -> Element {
    let pid_open = project_id.clone();
    let pid_rebuild = project_id.clone();
    let pid_apply = project_id.clone();
    let pid_discard = project_id.clone();
    rsx! {
        div { class: "preview-head-row",
            button {
                class: "btn",
                r#type: "button",
                onclick: move |_| bridge::send_body(ClientBody::OpenUiDraftPreview {
                    project_id: pid_open.clone(),
                    engine,
                    viewport: vp,
                }),
                "Open preview"
            }
            button {
                class: "btn ghost",
                r#type: "button",
                onclick: move |_| bridge::send_body(ClientBody::RebuildUiDraft {
                    project_id: pid_rebuild.clone(),
                }),
                "Rebuild"
            }
        }
        div { class: "composer-chips",
            for v in [
                UiDraftViewport::Phone,
                UiDraftViewport::PhoneLandscape,
                UiDraftViewport::Foldable,
                UiDraftViewport::Tablet,
                UiDraftViewport::Desktop,
                UiDraftViewport::Fill,
            ] {
                button {
                    class: if v == vp { "chip active" } else { "chip" },
                    r#type: "button",
                    onclick: move |_| app.write().ui_draft.selected_viewport = v,
                    "{v.label()}"
                }
            }
        }
        div { class: "composer-chips",
            for e in [
                UiDraftEngine::DioxusLive,
                UiDraftEngine::Translator,
                UiDraftEngine::RealRender,
            ] {
                button {
                    class: if e == engine { "chip active" } else { "chip" },
                    r#type: "button",
                    onclick: move |_| app.write().ui_draft.selected_engine = e,
                    "{e.label()}"
                }
            }
        }
        for rev in revs {
            div { class: "preview-head-row",
                span { class: "menu-note", "rev {rev.rev} · {rev.summary}" }
                button {
                    class: "btn ghost",
                    r#type: "button",
                    onclick: {
                        let pid = project_id.clone();
                        let r = rev.rev;
                        move |_| bridge::send_body(ClientBody::RevertUiDraft {
                            project_id: pid.clone(),
                            rev: r,
                        })
                    },
                    "Revert"
                }
            }
        }
        div { class: "preview-head-row",
            button {
                class: "btn",
                r#type: "button",
                onclick: move |_| bridge::send_body(ClientBody::ApplyUiDraft {
                    project_id: pid_apply.clone(),
                    message: "UI draft updates".to_owned(),
                }),
                "Apply"
            }
            button {
                class: "btn ghost",
                r#type: "button",
                onclick: move |_| bridge::send_body(ClientBody::DiscardUiDraft {
                    project_id: pid_discard.clone(),
                }),
                "Discard"
            }
        }
    }
}

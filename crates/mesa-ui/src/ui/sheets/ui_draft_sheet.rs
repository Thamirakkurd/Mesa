//! Phase 5 Draft UI sheet: framework & toolchain status, live progress bar and
//! log tail, SDK license consent, engine/viewport preview launch, revision
//! history with Revert, Apply, and Discard.

use dioxus::prelude::*;
use mesa_proto::{
    ClientBody, UiDraftEngine, UiDraftInfo, UiDraftRevision, UiDraftStage, UiDraftStatus,
    UiDraftViewport, UiFramework,
};

use crate::bridge;
use crate::model::ui_draft::DraftProgressState;
use crate::model::AppModel;
use crate::ui::kit::sheet::Sheet;
use crate::ui::shell::overlay::Overlay;

#[component]
pub fn UiDraftSheet(app: Signal<AppModel>, mut overlay: Signal<Overlay>) -> Element {
    let snap = app.read();
    let project_id = snap.active_project_id.clone();
    let project_name = snap.active_project_name();
    let notice = snap.notice.clone().filter(|note| note.scope == "ui_draft");
    let info = project_id
        .as_deref()
        .and_then(|pid| snap.ui_draft.by_project.get(pid).cloned());
    let progress = project_id
        .as_deref()
        .and_then(|pid| snap.ui_draft.progress_by_project.get(pid).cloned());
    let revs = project_id
        .as_deref()
        .and_then(|pid| snap.ui_draft.revisions_by_project.get(pid).cloned())
        .unwrap_or_default();
    let vp = snap.ui_draft.selected_viewport;
    let engine = snap.ui_draft.selected_engine;
    let accepted = snap.ui_draft.sdk_licenses_accepted;
    drop(snap);

    let Some(project_id) = project_id else {
        return rsx! {
            Sheet {
                title: "Draft UI".to_owned(),
                on_close: move |_| overlay.set(Overlay::None),
                div { class: "draft-sheet",
                    p { class: "menu-note", "Select a project first to open Draft UI mode." }
                }
            }
        };
    };

    let framework = info
        .as_ref()
        .map(|d| d.framework)
        .unwrap_or(UiFramework::Unsupported);
    let is_active = info
        .as_ref()
        .is_some_and(|d| d.status != UiDraftStatus::Idle);
    let last_error = info
        .as_ref()
        .map(|d| d.last_error.clone())
        .unwrap_or_default();
    // The daemon reports the same failure as a notice and as `last_error`;
    // show it once.
    let notice = notice.filter(|note| note.text != last_error);
    // A finished (Ready) progress card is stale once the draft is stopped;
    // in-flight work (e.g. toolchain setup) and errors stay visible.
    let progress = progress.filter(|p| is_active || p.stage != UiDraftStage::Ready);

    rsx! {
        Sheet {
            title: format!("Draft UI · {project_name}"),
            on_close: move |_| overlay.set(Overlay::None),
            div { class: "draft-sheet",
                if let Some(note) = notice {
                    p {
                        class: if note.ok { "status-badge ok" } else { "field-warn" },
                        "{note.text}"
                    }
                }
                if !last_error.is_empty() {
                    p { class: "field-warn", "{last_error}" }
                }
                UiDraftStatusCard { info: info.clone(), framework }
                if let Some(prog) = progress {
                    UiDraftProgressCard { prog }
                }
                UiDraftSetupControls {
                    app,
                    project_id: project_id.clone(),
                    framework,
                    is_active,
                    accepted,
                }
                if is_active {
                    UiDraftActiveControls { app, project_id, framework, engine, vp, revs }
                }
            }
        }
    }
}

#[component]
fn UiDraftStatusCard(info: Option<UiDraftInfo>, framework: UiFramework) -> Element {
    let status = info.as_ref().map(|d| d.status).unwrap_or_default();
    let version = info
        .as_ref()
        .map(|d| d.version_hint.clone())
        .unwrap_or_default();
    let tc_installed = info.as_ref().and_then(|d| d.toolchain_installed);
    let tc_detail = info
        .as_ref()
        .map(|d| d.toolchain_detail.clone())
        .unwrap_or_default();
    let status_cls = match status {
        UiDraftStatus::Ready => "status-badge ok",
        UiDraftStatus::Error => "status-badge fail",
        UiDraftStatus::Building | UiDraftStatus::SettingUp => "status-badge warn",
        UiDraftStatus::Idle => "status-badge",
    };
    let (tc_cls, tc_label) = match tc_installed {
        Some(true) => ("status-badge ok", "Toolchain installed"),
        Some(false) => ("status-badge warn", "Toolchain not installed"),
        None => ("status-badge", "Checking toolchain…"),
    };
    let fw_title = if version.is_empty() {
        framework.label().to_owned()
    } else {
        format!("{} · {version}", framework.label())
    };
    rsx! {
        div { class: "draft-card",
            div { class: "draft-card-head",
                span { class: "draft-fw", "{fw_title}" }
                span { class: "{status_cls}", "{status.label()}" }
            }
            if framework != UiFramework::Unsupported {
                div { class: "draft-card-head",
                    span { class: "{tc_cls}", "{tc_label}" }
                }
                if !tc_detail.is_empty() {
                    p { class: "menu-note", "{tc_detail}" }
                }
            }
        }
    }
}

#[component]
fn UiDraftProgressCard(prog: DraftProgressState) -> Element {
    let in_flight = !matches!(prog.stage, UiDraftStage::Ready | UiDraftStage::Error);
    let fill_cls = if prog.stage == UiDraftStage::Error {
        "draft-progress-fill error"
    } else {
        "draft-progress-fill"
    };
    let width = format!("width: {}%;", prog.pct.min(100));
    rsx! {
        div { class: "draft-card",
            div { class: "draft-card-head",
                span { class: "draft-stage", "{prog.stage.label()}" }
                span { class: "menu-note", "{prog.pct}%" }
            }
            div { class: "draft-progress",
                div { class: "{fill_cls}", style: "{width}" }
            }
            if !prog.line.is_empty() {
                p { class: "menu-note", "{prog.line}" }
            }
            if !prog.logs.is_empty() && (in_flight || prog.stage == UiDraftStage::Error) {
                pre { class: "draft-log", "{prog.logs.join(\"\\n\")}" }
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
    let supported = framework != UiFramework::Unsupported;
    let needs_license = matches!(
        framework,
        UiFramework::KotlinCompose | UiFramework::KotlinViews
    );
    let pid_detect = project_id.clone();
    let pid_start = project_id.clone();
    let pid_stop = project_id.clone();
    let pid_setup = project_id;
    rsx! {
        if needs_license {
            label { class: "draft-check",
                input {
                    r#type: "checkbox",
                    checked: accepted,
                    onchange: move |_| {
                        let mut m = app.write();
                        m.ui_draft.sdk_licenses_accepted = !m.ui_draft.sdk_licenses_accepted;
                    }
                }
                span { "Accept Android SDK licenses (required for Real render)" }
            }
        }
        div { class: "draft-actions",
            if is_active {
                button {
                    class: "btn ghost",
                    r#type: "button",
                    onclick: move |_| {
                        app.write().ui_draft.clear_progress(&pid_stop);
                        bridge::send_body(ClientBody::StopUiDraft {
                            project_id: pid_stop.clone(),
                        });
                    },
                    "Stop draft"
                }
            } else {
                button {
                    class: "btn",
                    r#type: "button",
                    disabled: !supported,
                    onclick: move |_| {
                        app.write().ui_draft.clear_progress(&pid_start);
                        bridge::send_body(ClientBody::StartUiDraft {
                            project_id: pid_start.clone(),
                            framework,
                        });
                    },
                    "Start Draft UI"
                }
            }
            button {
                class: "btn ghost",
                r#type: "button",
                disabled: !supported,
                onclick: move |_| {
                    app.write().ui_draft.clear_progress(&pid_setup);
                    bridge::send_body(ClientBody::SetupUiDraftToolchain {
                        project_id: pid_setup.clone(),
                        framework,
                        accept_sdk_licenses: accepted,
                    });
                },
                "Setup toolchain"
            }
            button {
                class: "btn ghost",
                r#type: "button",
                onclick: move |_| {
                    app.write().ui_draft.clear_progress(&pid_detect);
                    bridge::send_body(ClientBody::DetectUiDraft {
                        project_id: pid_detect.clone(),
                    });
                },
                "Re-detect"
            }
        }
    }
}

#[component]
fn UiDraftActiveControls(
    mut app: Signal<AppModel>,
    project_id: String,
    framework: UiFramework,
    engine: UiDraftEngine,
    vp: UiDraftViewport,
    revs: Vec<UiDraftRevision>,
) -> Element {
    let pid_open = project_id.clone();
    let pid_rebuild = project_id.clone();
    let pid_apply = project_id.clone();
    let pid_discard = project_id.clone();
    let engines: &[UiDraftEngine] = match framework {
        UiFramework::Dioxus => &[UiDraftEngine::DioxusLive],
        UiFramework::KotlinCompose | UiFramework::KotlinViews | UiFramework::Unsupported => {
            &[UiDraftEngine::Translator, UiDraftEngine::RealRender]
        }
    };
    let effective_engine = if engines.contains(&engine) {
        engine
    } else {
        engines[0]
    };
    rsx! {
        div { class: "draft-actions",
            button {
                class: "btn",
                r#type: "button",
                onclick: move |_| bridge::send_body(ClientBody::OpenUiDraftPreview {
                    project_id: pid_open.clone(),
                    engine: effective_engine,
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
        p { class: "field-label", "Engine" }
        div { class: "draft-chips",
            for e in engines.iter().copied() {
                button {
                    class: if e == effective_engine { "chip on" } else { "chip" },
                    r#type: "button",
                    onclick: {
                        let pid = project_id.clone();
                        move |_| {
                            app.write().ui_draft.selected_engine = e;
                            bridge::send_body(ClientBody::SetUiDraftEngine {
                                project_id: pid.clone(),
                                engine: e,
                            });
                        }
                    },
                    "{e.label()}"
                }
            }
        }
        p { class: "field-label", "Viewport" }
        div { class: "draft-chips",
            for v in [
                UiDraftViewport::Phone,
                UiDraftViewport::PhoneLandscape,
                UiDraftViewport::Foldable,
                UiDraftViewport::Tablet,
                UiDraftViewport::Desktop,
                UiDraftViewport::Fill,
            ] {
                button {
                    class: if v == vp { "chip on" } else { "chip" },
                    r#type: "button",
                    onclick: move |_| app.write().ui_draft.selected_viewport = v,
                    "{v.label()}"
                }
            }
        }
        UiDraftRevisionsList { project_id: project_id.clone(), revs }
        div { class: "draft-actions",
            button {
                class: "btn",
                r#type: "button",
                onclick: move |_| bridge::send_body(ClientBody::ApplyUiDraft {
                    project_id: pid_apply.clone(),
                    message: "UI draft updates".to_owned(),
                }),
                "Apply to project"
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

#[component]
fn UiDraftRevisionsList(project_id: String, revs: Vec<UiDraftRevision>) -> Element {
    if revs.is_empty() {
        return rsx! {};
    }
    rsx! {
        p { class: "field-label", "Revisions" }
        for rev in revs {
            div { class: "draft-rev-row",
                span { class: "menu-note",
                    "rev {rev.rev} · {rev.summary} (+{rev.insertions}/-{rev.deletions})"
                }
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
    }
}

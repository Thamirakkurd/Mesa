//! Full-height xterm.js host. The status line lives in the header; setup
//! progress and errors cover the terminal with a state card.
//!
//! Spike 2 gates live in the Diagnostics sheet.

use dioxus::prelude::*;
use mesa_proto::{ClientBody, ProcHealth, RootfsProgress, RootfsStage, SHELL_STREAM_ID};

use crate::app_model::AppModel;
use crate::bridge;
use crate::components::icons::{Icon, IconName};
use crate::components::nav::{Nav, View};

/// Short lowercase stage name used in the header subtitle.
pub fn stage_label(stage: RootfsStage) -> &'static str {
    match stage {
        RootfsStage::Missing => "not installed",
        RootfsStage::Downloading => "downloading",
        RootfsStage::Verifying => "verifying",
        RootfsStage::Extracting => "extracting",
        RootfsStage::Ready => "ready",
        RootfsStage::Error => "error",
    }
}

/// Respawn the shell at the current terminal size and refocus xterm.
pub fn restart_shell() {
    let (cols, rows) = bridge::term_size();
    bridge::send_body(ClientBody::SpawnShell {
        stream_id: SHELL_STREAM_ID,
        cols,
        rows,
        no_seccomp: false,
    });
    bridge::focus_terminal();
}

#[component]
pub fn TerminalView(health: Signal<Option<ProcHealth>>, app: Signal<AppModel>) -> Element {
    let nav = use_context::<Nav>();
    let mut spawned = use_signal(|| false);

    // Attaching is idempotent; fitting and focusing re-run whenever the
    // Terminal tab becomes visible, including renderer-reattach restores.
    use_effect(move || {
        let show = (nav.view)() == View::Terminal;
        bridge::attach_terminal("term-host");
        if show {
            bridge::fit_terminal();
            bridge::focus_terminal();
        }
    });

    // A shell that once produced a prompt but is no longer alive gets exactly
    // one automatic restart on entering Terminal. Seccomp stays on by default;
    // the explicit PROOT_NO_SECCOMP fallback lives in the Diagnostics sheet.
    use_effect(move || {
        if (nav.view)() != View::Terminal || spawned() {
            return;
        }
        let stale = health
            .read()
            .as_ref()
            .is_some_and(|h| h.shell_ready && !h.shell_alive);
        if !stale {
            return;
        }
        let (cols, rows) = bridge::term_size();
        bridge::send_body(ClientBody::SpawnShell {
            stream_id: SHELL_STREAM_ID,
            cols,
            rows,
            no_seccomp: false,
        });
        spawned.set(true);
    });

    let rootfs = app.read().rootfs.clone();
    let covered = matches!(
        rootfs.stage,
        RootfsStage::Downloading
            | RootfsStage::Verifying
            | RootfsStage::Extracting
            | RootfsStage::Error
    );
    let missing = rootfs.stage == RootfsStage::Missing;
    rsx! {
        div { class: "term-shell",
            div { id: "term-host", class: "term-host" }
            if missing {
                button {
                    class: "term-hint",
                    r#type: "button",
                    onclick: move |_| bridge::send_body(ClientBody::InstallUbuntuRootfs {
                        force: false,
                    }),
                    "Ubuntu is not installed · Install"
                }
            }
            if covered {
                SetupCard { rootfs }
            }
        }
    }
}

/// Centred card over the terminal while Ubuntu downloads, unpacks or fails.
#[component]
fn SetupCard(rootfs: RootfsProgress) -> Element {
    let failed = rootfs.stage == RootfsStage::Error;
    let heading = if failed {
        "Ubuntu setup failed"
    } else {
        "Setting up Ubuntu"
    };
    let percent = rootfs.percent.min(100);
    rsx! {
        div { class: "term-card",
            span { class: "term-card-icon", Icon { name: IconName::Terminal, size: 28 } }
            div { class: "term-card-title", "{heading}" }
            p { class: "term-card-note", "{rootfs.message}" }
            if !failed {
                div { class: "progress",
                    div { class: "progress-fill", style: "width: {percent}%" }
                }
            }
            if failed {
                button {
                    class: "pill-btn primary",
                    r#type: "button",
                    onclick: move |_| bridge::send_body(ClientBody::InstallUbuntuRootfs {
                        force: false,
                    }),
                    "Retry"
                }
            }
        }
    }
}

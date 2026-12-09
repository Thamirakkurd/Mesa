//! Full-height xterm.js host; Spike 2 gates now live in the Diagnostics sheet.

use dioxus::prelude::*;
use mesa_proto::{ClientBody, ProcHealth, RootfsStage, SHELL_STREAM_ID};

use crate::app_model::AppModel;
use crate::bridge;
use crate::components::header::View;

#[component]
pub fn TerminalView(
    view: Signal<View>,
    health: Signal<Option<ProcHealth>>,
    app: Signal<AppModel>,
) -> Element {
    let mut spawned = use_signal(|| false);

    // Attaching is idempotent; fitting and focusing re-run whenever the
    // Terminal tab becomes visible, including renderer-reattach restores.
    use_effect(move || {
        let show = view() == View::Terminal;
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
        if view() != View::Terminal || spawned() {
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
    let stage = match rootfs.stage {
        RootfsStage::Missing => "not installed",
        RootfsStage::Downloading => "downloading",
        RootfsStage::Verifying => "verifying",
        RootfsStage::Extracting => "extracting",
        RootfsStage::Ready => "ready",
        RootfsStage::Error => "error",
    };
    rsx! {
        div { class: "term-shell",
            div { class: "rootfs-strip",
                span { class: "rootfs-badge", "Ubuntu {rootfs.version}" }
                span { class: "rootfs-text", "{stage}: {rootfs.message}" }
                if rootfs.stage != RootfsStage::Ready {
                    span { class: "rootfs-percent", "{rootfs.percent}%" }
                }
                button {
                    class: "btn ghost",
                    r#type: "button",
                    onclick: move |_| bridge::send_body(ClientBody::InstallUbuntuRootfs {
                        force: false,
                    }),
                    "Install / Resume"
                }
                button {
                    class: "btn ghost",
                    r#type: "button",
                    onclick: move |_| bridge::send_body(ClientBody::BootstrapToolchain),
                    "Install tools"
                }
            }
            div { id: "term-host", class: "term-host" }
        }
    }
}

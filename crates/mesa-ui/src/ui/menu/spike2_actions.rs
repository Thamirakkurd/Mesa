//! One-tap Spike 2 gate triggers for on-device verification.

use dioxus::prelude::*;
use gloo_timers::future::TimeoutFuture;
use mesa_proto::{ClientBody, HostAction, SHELL_STREAM_ID};

use crate::bridge;

/// A checked `PROOT_NO_SECCOMP` box maps straight through to
/// `SpawnShell { no_seccomp: true }`, which sets `PROOT_NO_SECCOMP=1` in the
/// PRoot environment. Default is unchecked (`seccomp: on`), which passed on
/// Android 16; the toggle remains available as a fallback.
#[component]
pub fn Spike2Actions() -> Element {
    let mut no_seccomp = use_signal(|| false);
    rsx! {
        div { class: "spike2-actions",
            label {
                input {
                    r#type: "checkbox",
                    checked: no_seccomp(),
                    onchange: move |event| no_seccomp.set(event.checked()),
                }
                "PROOT_NO_SECCOMP=1 (seccomp off)"
            }
            button {
                onclick: move |_| {
                    let (cols, rows) = bridge::term_size();
                    bridge::send_body(ClientBody::SpawnShell {
                        stream_id: SHELL_STREAM_ID,
                        cols,
                        rows,
                        no_seccomp: no_seccomp(),
                    });
                },
                "Spawn / Restart Shell"
            }
            button {
                onclick: move |_| {
                    bridge::send_shell_line("getconf PAGE_SIZE; uname -m; stty size; ls /");
                },
                "Verify Env"
            }
            button {
                onclick: move |_| {
                    bridge::send_shell_line("sleep 300 & (sleep 300 &); echo nested-started");
                    spawn(async {
                        TimeoutFuture::new(1500).await;
                        bridge::send_body(ClientBody::KillShell {
                            stream_id: SHELL_STREAM_ID,
                        });
                    });
                },
                "Nested + Kill Test"
            }
            button {
                onclick: move |_| {
                    bridge::send_shell_line(
                        "for i in $(seq 1 20); do sleep 8 & done; echo spawned-20",
                    );
                },
                "PPK Stress (20)"
            }
            button {
                onclick: move |_| {
                    bridge::send_shell_line("while true; do date +%T; sleep 1; done");
                },
                "BG Tick Job"
            }
            button {
                onclick: move |_| {
                    bridge::send_body(ClientBody::HostAction(
                        HostAction::RequestBatteryExemption,
                    ));
                },
                "Battery Exemption"
            }
        }
    }
}

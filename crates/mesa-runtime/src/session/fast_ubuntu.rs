//! The faster layer below Ubuntu (vroot): a switch, a try-out and the way back.
//!
//! Each phone has its own kernel and its own rules for apps. So Mesa runs a small job with
//! vroot before it uses it: when the switch is turned on, and again at each start of the
//! app, because Android may have been updated since. When something doesn't work, Ubuntu
//! keeps running with PRoot and the page says why.

use std::time::{Duration, Instant};

use mesa_proto::FastUbuntu;
use tokio::sync::oneshot;

use super::tools_ops::{guest_output_full, guest_output_in};
use super::{AuxEvent, Session};
use crate::conv_writer::ConvCmd;
use crate::shell::launch::prepare_launch;
use crate::shell::ShellLauncher;

/// Things that differ between the layers and that programs in Ubuntu need: links, open files
/// by name, who one is, threads and children, the list of network cards. The last line starts
/// a program that must not outlive the script: it holds the output open, so if it stayed,
/// the script would never end here.
const TRY: &str = r#"set -e
d=$(mktemp -d /tmp/mesa-try.XXXXXX); trap 'rm -rf "$d"' EXIT; cd "$d"
fail() { echo "$1" >&2; exit 1; }
echo one > a; ln a b; ln b c; [ "$(stat -c %h c)" = 3 ] || fail "Hard links don't work"
rm a; [ "$(cat b)" = one ] || fail "Hard links lose their content"
[ "$(cat <(echo two))" = two ] || fail "Pipes with a name don't work"
[ "$(id -u)" = 0 ] || fail "Ubuntu has no root user"
[ "$(readlink -f /proc/self/cwd)" = "$d" ] || fail "Folders have wrong names"
[ "$(seq 500 | xargs -P 4 -n 5 echo | wc -w)" = 500 ] || fail "Many programs at once don't work"
if command -v git >/dev/null; then
    git init -q r && git -C r -c user.name=m -c user.email=m@m commit -q --allow-empty -m x || fail "Git doesn't work"
fi
if command -v node >/dev/null; then
    node -e 'require("os").networkInterfaces()' || fail "Node.js doesn't work"
fi
(setsid sleep 60 &)
echo MESA_TRY_OK"#;
const TRY_TIMEOUT: Duration = Duration::from_secs(20);

/// Starts programs and looks at files, as a CLI does while it works.
const JOB: &str = r#"for i in $(seq 40); do /bin/true; done
find /usr/bin /usr/share -type f -size +1 2>/dev/null | wc -l"#;
const JOB_TIMEOUT: Duration = Duration::from_secs(60);

impl Session {
    pub(super) async fn load_fast_ubuntu(&mut self) {
        let (reply, receiver) = oneshot::channel();
        self.conv(ConvCmd::GetMeta {
            key: FastUbuntu::KEY.to_owned(),
            reply,
        });
        if let Ok(Ok(value)) = receiver.await {
            self.fast_ubuntu.wanted = value.as_deref() == Some("1");
        }
        // A restored backup can bring another choice.
        if !self.fast_ubuntu.wanted {
            self.fast_ubuntu = FastUbuntu::default();
            self.use_fast_layer(false);
        }
    }

    pub(super) async fn set_fast_ubuntu(&mut self, wanted: bool) {
        self.conv(ConvCmd::SetMeta {
            key: FastUbuntu::KEY.to_owned(),
            value: Some(if wanted { "1" } else { "0" }.to_owned()),
        });
        self.fast_ubuntu = FastUbuntu {
            wanted,
            ..FastUbuntu::default()
        };
        self.use_fast_layer(false);
        self.try_fast_ubuntu(true).await;
    }

    /// Try the layer in the background if it is switched on. `measure` also compares its
    /// speed with PRoot's.
    pub(super) async fn try_fast_ubuntu(&mut self, measure: bool) {
        let launcher = self.shared.launcher();
        if self.fast_ubuntu.wanted && !self.fast_ubuntu.trying {
            match launcher.filter(|_| crate::ubuntu::ubuntu_ready(self.shared.data_dir())) {
                Some(launcher) => {
                    self.fast_ubuntu.trying = true;
                    let tx = self.aux_tx.clone();
                    let mut outcome = self.fast_ubuntu.clone();
                    tokio::spawn(async move {
                        outcome.trying = false;
                        match try_layer(&launcher, measure).await {
                            Ok(times) => {
                                outcome.active = true;
                                outcome.problem.clear();
                                if let Some((proot_ms, fast_ms)) = times {
                                    (outcome.proot_ms, outcome.fast_ms) = (proot_ms, fast_ms);
                                }
                            }
                            Err(problem) => outcome.problem = problem,
                        }
                        let _ = tx.send(AuxEvent::FastUbuntuTried(outcome));
                    });
                }
                None => self.fast_ubuntu.problem = "Ubuntu isn't installed yet".to_owned(),
            }
        }
        self.emit_fast_ubuntu().await;
    }

    pub(super) async fn on_fast_ubuntu_tried(&mut self, outcome: FastUbuntu) {
        // Switched off, or off and on again, in the meantime.
        if !(self.fast_ubuntu.wanted && self.fast_ubuntu.trying) {
            return;
        }
        if !outcome.problem.is_empty() {
            log::warn!("Ubuntu stays with PRoot: {}", outcome.problem);
        }
        self.use_fast_layer(outcome.active);
        self.fast_ubuntu = outcome;
        self.emit_fast_ubuntu().await;
    }

    fn use_fast_layer(&mut self, fast: bool) {
        self.shared.set_fast_layer(fast);
        // It keeps the layer that it was started with.
        self.open_cli = None;
    }

    pub(super) async fn emit_fast_ubuntu(&self) {
        let json = serde_json::to_string(&self.fast_ubuntu).unwrap_or_default();
        self.emit_setting_patch(FastUbuntu::KEY, json).await;
    }
}

/// Run the small jobs. Returns the milliseconds with PRoot and with the faster layer.
async fn try_layer(launcher: &ShellLauncher, measure: bool) -> Result<Option<(u32, u32)>, String> {
    let fast = launcher.clone().with_fast_layer(true);
    prepare_launch(&fast)?;
    let (said, wrong) = guest_output_full(&fast, TRY, TRY_TIMEOUT, None)
        .await
        .ok_or("It didn't answer")?;
    if !String::from_utf8_lossy(&said).contains("MESA_TRY_OK") {
        return Err(reason(&String::from_utf8_lossy(&wrong)));
    }
    start_in_project(&fast).await?;
    if !measure {
        return Ok(None);
    }
    let proot = launcher.clone().with_fast_layer(false);
    // The first round fills the phone's file cache, so both find the same.
    job_ms(&fast).await;
    Ok(Some((job_ms(&proot).await, job_ms(&fast).await)))
}

/// A chat with a project starts in the folder of the project, which is not one of Ubuntu.
async fn start_in_project(layer: &ShellLauncher) -> Result<(), String> {
    let ShellLauncher::Proot { tmp_dir, .. } = layer else {
        return Ok(());
    };
    let projects = tmp_dir.join("try");
    std::fs::create_dir_all(projects.join("mesa-try")).map_err(|err| err.to_string())?;
    let place = "/workspace/mesa-try";
    let script = "echo MESA_TRY_OK";
    let (said, wrong) = guest_output_in(
        layer,
        script,
        TRY_TIMEOUT,
        Some(projects),
        place,
        Vec::new(),
    )
    .await
    .ok_or("A project didn't answer")?;
    if String::from_utf8_lossy(&said).contains("MESA_TRY_OK") {
        return Ok(());
    }
    Err(reason(&String::from_utf8_lossy(&wrong)))
}

/// 0 when the job didn't end.
async fn job_ms(launcher: &ShellLauncher) -> u32 {
    let start = Instant::now();
    let answer = guest_output_full(launcher, JOB, JOB_TIMEOUT, None).await;
    answer.map_or(0, |_| start.elapsed().as_millis() as u32)
}

/// The last line of what went wrong, short enough for the page.
fn reason(wrong: &str) -> String {
    let last = wrong.lines().rev().find(|line| !line.trim().is_empty());
    last.unwrap_or("It ended without an answer")
        .chars()
        .take(160)
        .collect()
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::os::unix::fs::PermissionsExt;
    use std::path::Path;

    use super::{reason, try_layer};
    use crate::shell::ShellLauncher;

    /// A stand-in for a layer: it runs the guest's shell on this computer, as "root".
    const STAND_IN: &str = r#"#!/bin/bash
while [ "$1" != /bin/bash ]; do shift; done
export PATH="$(dirname "$0")/bin:$PATH"
exec "$@""#;

    fn program(path: &Path, text: &str) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
    }

    fn guest(dir: &Path, vroot: &str) -> ShellLauncher {
        program(&dir.join("libproot.so"), STAND_IN);
        program(&dir.join("libproot_loader.so"), "#!/bin/sh");
        program(&dir.join("libvroot.so"), vroot);
        program(&dir.join("bin/id"), "#!/bin/sh\necho 0");
        // What a real layer ends together with the guest.
        program(&dir.join("bin/setsid"), "#!/bin/sh");
        program(&dir.join("rootfs/usr/bin/bash"), "#!/bin/sh");
        ShellLauncher::Proot {
            proot: dir.join("libproot.so"),
            loader: dir.join("libproot_loader.so"),
            vroot: None,
            rootfs: dir.join("rootfs"),
            tmp_dir: dir.join("tmp"),
        }
    }

    #[tokio::test]
    async fn a_layer_that_works_is_used_and_measured() {
        let dir = tempfile::tempdir().unwrap();
        let launcher = guest(dir.path(), STAND_IN);
        assert_eq!(try_layer(&launcher, false).await, Ok(None));
        let (proot_ms, fast_ms) = try_layer(&launcher, true).await.unwrap().unwrap();
        assert!(proot_ms > 0 && fast_ms > 0);
    }

    #[tokio::test]
    async fn a_layer_that_fails_says_why() {
        let dir = tempfile::tempdir().unwrap();
        let broken = "#!/bin/sh\necho 'vroot: the phone forbids it' >&2; exit 126";
        let launcher = guest(dir.path(), broken);
        assert_eq!(
            try_layer(&launcher, true).await,
            Err("vroot: the phone forbids it".to_owned())
        );
        fs::remove_file(dir.path().join("libvroot.so")).unwrap();
        let wrong = try_layer(&launcher, true).await.unwrap_err();
        assert!(wrong.contains("missing libvroot.so"), "{wrong}");
    }

    #[tokio::test]
    async fn a_layer_has_to_start_in_a_project() {
        let dir = tempfile::tempdir().unwrap();
        let picky = STAND_IN.replace(
            "while",
            r#"case "$*" in *"-w /workspace"*) echo "vroot: invalid working directory" >&2; exit 1;; esac
while"#,
        );
        let launcher = guest(dir.path(), &picky);
        assert_eq!(
            try_layer(&launcher, false).await,
            Err("vroot: invalid working directory".to_owned())
        );
    }

    #[test]
    fn the_reason_is_the_last_thing_that_was_said() {
        assert_eq!(
            reason("warning\nHard links don't work\n\n"),
            "Hard links don't work"
        );
        assert_eq!(reason("  \n"), "It ended without an answer");
        assert_eq!(reason(&"x".repeat(500)).len(), 160);
    }
}

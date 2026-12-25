//! Serves the doors: runs a program of Debian for somebody in Ubuntu.
//!
//! The program sees the same projects as the one who calls it, and no others: Mesa looks at how
//! the caller's Linux was started. It shares the home folder and `/tmp`, so that paths mean the
//! same for both.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Weak;
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::tcp::{OwnedReadHalf, OwnedWriteHalf};
use tokio::sync::{mpsc, oneshot};

use super::chip::DRAW;
use super::{debian, doors};
use crate::shape;
use crate::shared::Shared;
use crate::shell::launch::prepare_launch;
use crate::shell::{build_exec_plan, GuestExec, LaunchOptions, ShellLauncher};
use crate::ubuntu::{other_linux, other_linux_with_layer, ubuntu_rootfs_dir};
use crate::util::process::start;

/// In front of the name that `mesa-get` wants, in place of a command.
const GET: &str = "@get";
const CHIP: &str = "mesa-chip";
/// `$1` holds the pipes, `$2` is the folder that the caller is in.
/// `started` lets Mesa tell a layer failure apart from a program's own exit code.
const SCRIPT: &str = ": > \"$1/started\" 2> /dev/null || true
exec < \"$1/in\" > \"$1/out\" 2> \"$1/err\"
cd \"${2:-/root}\" 2> /dev/null || cd /root
shift 2
exec \"$@\"";
/// Self-test for running Debian programs with vroot (mirrors `fast_ubuntu::TRY`).
const TRY: &str = r#"set -e
d=$(mktemp -d /tmp/mesa-deb-try.XXXXXX); trap 'rm -rf "$d"' EXIT; cd "$d"
fail() { echo "$1" >&2; exit 1; }
echo one > a; ln a b; ln b c; [ "$(stat -c %h c)" = 3 ] || fail "Hard links don't work"
rm a; [ "$(cat b)" = one ] || fail "Hard links lose their content"
[ "$(cat <(echo two))" = two ] || fail "Pipes with a name don't work"
[ "$(id -u)" = 0 ] || fail "Debian has no root user"
[ "$(readlink -f /proc/self/cwd)" = "$d" ] || fail "Folders have wrong names"
[ "$(seq 500 | xargs -P 4 -n 5 echo | wc -w)" = 500 ] || fail "Many programs at once don't work"
if command -v godot >/dev/null; then
    godot --version >/dev/null || fail "Godot doesn't start"
fi
if command -v blender >/dev/null; then
    blender --version >/dev/null || fail "Blender doesn't start"
fi
(setsid sleep 60 &)
echo MESA_TRY_OK"#;
const TRY_TIMEOUT: Duration = Duration::from_secs(20);
const STARTED: &str = "started";

/// Somebody needs a program that is not installed. The session asks the user.
pub struct ProgramNeed {
    /// A command such as `soffice`, or the name of a package of Debian.
    pub name: String,
    pub is_package: bool,
    /// Lines for the one who waits.
    pub tell: mpsc::UnboundedSender<String>,
    pub done: oneshot::Sender<Result<(), String>>,
}

/// What the bridge needs to serve the doors.
#[derive(Clone)]
pub struct ProgramsPort {
    pub shared: Weak<Shared>,
    pub needs: mpsc::UnboundedSender<ProgramNeed>,
}

/// One call of `mesa-run`: `call` is the name of its folder in `/tmp`, `from` its process.
pub async fn serve(
    port: ProgramsPort,
    call: &str,
    from: u32,
    mut gone: OwnedReadHalf,
    mut answer: OwnedWriteHalf,
) {
    let end = tokio::select! {
        end = run(&port, call, from, &mut answer) => end,
        // The caller was stopped, and the program goes with it.
        () = has_gone(&mut gone) => return,
    };
    let line = match end {
        Ok(code) => format!("ran {code}\n"),
        Err(why) => format!("no {}\n", why.replace('\n', " ")),
    };
    let _ = answer.write_all(line.as_bytes()).await;
}

async fn has_gone(caller: &mut OwnedReadHalf) {
    let mut rest = [0; 64];
    while matches!(caller.read(&mut rest).await, Ok(1..)) {}
}

async fn run(
    port: &ProgramsPort,
    call: &str,
    from: u32,
    answer: &mut OwnedWriteHalf,
) -> Result<i32, String> {
    let shared = port.shared.upgrade().ok_or("Mesa is closing")?;
    let data = shared.data_dir().to_path_buf();
    let is_call = call
        .strip_prefix("mesa-run.")
        .is_some_and(|end| !end.is_empty() && end.bytes().all(|byte| byte.is_ascii_alphanumeric()));
    let folder = ubuntu_rootfs_dir(&data).join("tmp").join(call);
    if !is_call || !folder.symlink_metadata().is_ok_and(|about| about.is_dir()) {
        return Err("This is not a call of mesa-run".to_owned());
    }
    let args = fs::read(folder.join("args")).map_err(|err| err.to_string())?;
    let args = String::from_utf8(args).map_err(|_| "The arguments are not text")?;
    let mut args: Vec<String> = args.split('\0').map(str::to_owned).collect();
    // Each one ends with a zero. The folder that the caller is in comes first.
    args.pop();
    if args.is_empty() {
        return Err("This call of mesa-run is empty".to_owned());
    }
    let cwd = args.remove(0);
    // `mesa-chip` is a part of each Linux, and here it stands in front of the program.
    let wants_chip = args.len() > 1 && args[0] == CHIP;
    if wants_chip {
        args.remove(0);
    }
    let is_package = args.first().is_some_and(|first| first == GET);
    let name = args.get(usize::from(is_package)).cloned();
    let name = name.ok_or("The name of a program is missing")?;
    if name == shape::COMMAND && !is_package {
        if !shape::is_there(&data) {
            get(port, name, false, answer).await?;
        }
        return make_shape(&shared, from, &cwd, &args[1..], answer).await;
    }
    let draws = wants_chip || DRAW.contains(&name.as_str());
    if is_package || !is_whole(&data, &name) {
        get(port, name, is_package, answer).await?;
        if is_package {
            return Ok(0);
        }
    }

    let _ = doors::furnish(&data);
    let launcher = shared.launcher().ok_or("Linux is not ready yet")?;
    let bind = seen_by(from, &data);
    let mut guest = vec![format!("/tmp/{call}"), cwd];
    if draws {
        guest.push(CHIP.to_owned());
    }
    guest.extend(args);
    let ubuntu = ubuntu_rootfs_dir(&data);
    let shares = ["root", "tmp"].map(|name| format!("{}:/{name}", ubuntu.join(name).display()));
    let debian_dir = debian::folder(&data);
    run_program(
        &shared,
        &launcher,
        &debian_dir,
        &shares,
        bind.as_deref(),
        &folder,
        &guest,
    )
    .await
}

async fn run_program(
    shared: &Shared,
    launcher: &ShellLauncher,
    debian_dir: &Path,
    shares: &[String],
    bind: Option<&str>,
    call_dir: &Path,
    guest: &[String],
) -> Result<i32, String> {
    // Only follow the "Faster Ubuntu" switch once Ubuntu itself is running on vroot.
    let wants_fast = matches!(launcher, ShellLauncher::Proot { vroot: Some(_), .. });
    let use_fast = if wants_fast {
        match shared.fast_debian() {
            Some(ok) => ok,
            None => {
                let fast = other_linux_with_layer(launcher, debian_dir, true);
                let ok = match try_debian(&fast, shares).await {
                    Ok(()) => true,
                    Err(problem) => {
                        log::warn!("Debian stays with PRoot: {problem}");
                        false
                    }
                };
                shared.set_fast_debian(Some(ok));
                ok
            }
        }
    } else {
        false
    };
    if use_fast {
        let fast = other_linux_with_layer(launcher, debian_dir, true);
        let started = call_dir.join(STARTED);
        let _ = fs::remove_file(&started);
        match run_in_layer(&fast, shares, bind, guest, Some(&started)).await {
            Ok(code) => return Ok(code),
            Err(problem) => {
                log::warn!("Debian falls back to PRoot: {problem}");
                shared.set_fast_debian(Some(false));
            }
        }
    }
    let proot = other_linux(launcher, debian_dir);
    run_in_layer(&proot, shares, bind, guest, None).await
}

async fn run_in_layer(
    launcher: &ShellLauncher,
    shares: &[String],
    bind: Option<&str>,
    guest: &[String],
    started_marker: Option<&Path>,
) -> Result<i32, String> {
    let options = LaunchOptions {
        no_seccomp: false,
        cols: 80,
        rows: 24,
        workspace: None,
        guest_cwd: Some("/".to_owned()),
        exec: Some(GuestExec {
            script: SCRIPT.to_owned(),
            args: guest.to_vec(),
        }),
        // There is no screen, and these ask for one when nobody tells them.
        extra_env: vec![("QT_QPA_PLATFORM".to_owned(), "offscreen".to_owned())],
    };
    if started_marker.is_some() {
        prepare_launch(launcher)?;
    }
    let mut plan = build_exec_plan(launcher, &options).map_err(|err| err.to_string())?;
    for share in shares.iter().map(String::as_str).chain(bind) {
        plan.bind(share).map_err(|err| err.to_string())?;
    }
    let mut command = plan.into_tokio_command(&[]);
    let nothing = Stdio::null;
    command.stdin(nothing()).stdout(nothing()).stderr(nothing());
    command.process_group(0);
    let child = start(command).await.map_err(|err| err.to_string())?;
    let mut running = Running(child);
    let status = running.0.wait().await.map_err(|err| err.to_string())?;
    if let Some(marker) = started_marker {
        match status.code() {
            None => return Err("vroot ended by signal".to_owned()),
            Some(code) if code != 0 && !marker.exists() => {
                return Err(format!("vroot exited with {code} before starting"));
            }
            Some(code) => return Ok(code),
        }
    }
    Ok(status.code().unwrap_or(1))
}

async fn try_debian(launcher: &ShellLauncher, shares: &[String]) -> Result<(), String> {
    prepare_launch(launcher)?;
    let options = LaunchOptions {
        no_seccomp: false,
        cols: 80,
        rows: 24,
        workspace: None,
        guest_cwd: Some("/".to_owned()),
        exec: Some(GuestExec {
            script: TRY.to_owned(),
            args: Vec::new(),
        }),
        extra_env: Vec::new(),
    };
    let mut plan = build_exec_plan(launcher, &options).map_err(|err| err.to_string())?;
    for share in shares {
        plan.bind(share).map_err(|err| err.to_string())?;
    }
    let mut command = plan.into_tokio_command(&[]);
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0);
    let mut child = start(command).await.map_err(|err| err.to_string())?;
    let mut stdout = child.stdout.take();
    let mut stderr = child.stderr.take();
    let mut running = Running(child);
    let work = async {
        let read_out = async {
            let mut buf = Vec::new();
            if let Some(out) = stdout.as_mut() {
                let _ = out.read_to_end(&mut buf).await;
            }
            buf
        };
        let read_err = async {
            let mut buf = Vec::new();
            if let Some(err) = stderr.as_mut() {
                let _ = err.read_to_end(&mut buf).await;
            }
            buf
        };
        let (said, wrong) = tokio::join!(read_out, read_err);
        let status = running.0.wait().await.map_err(|err| err.to_string())?;
        Ok::<_, String>((status, said, wrong))
    };
    let (_status, said, wrong) = tokio::time::timeout(TRY_TIMEOUT, work)
        .await
        .map_err(|_| "It didn't answer".to_owned())??;
    if String::from_utf8_lossy(&said).contains("MESA_TRY_OK") {
        return Ok(());
    }
    let text = String::from_utf8_lossy(&wrong);
    let last = text.lines().rev().find(|line| !line.trim().is_empty());
    Err(last
        .unwrap_or("It ended without an answer")
        .chars()
        .take(160)
        .collect())
}

/// Whether the program behind a command can run. `mesa-3d` is there before Blender is.
fn is_whole(data: &Path, command: &str) -> bool {
    let first = super::by_command(command).map_or(command, |entry| entry.commands[0]);
    debian::is_there(data, first) && debian::is_there(data, command)
}

/// Wait until the user has decided, and the program is there.
async fn get(
    port: &ProgramsPort,
    name: String,
    is_package: bool,
    answer: &mut OwnedWriteHalf,
) -> Result<(), String> {
    let (tell, mut told) = mpsc::unbounded_channel();
    let (done, end) = oneshot::channel();
    let need = ProgramNeed {
        name,
        is_package,
        tell,
        done,
    };
    port.needs.send(need).map_err(|_| "Mesa is closing")?;
    tokio::pin!(end);
    loop {
        tokio::select! {
            biased;
            Some(line) = told.recv() => {
                let _ = answer.write_all(format!("say {line}\n").as_bytes()).await;
            }
            end = &mut end => return end.unwrap_or_else(|_| Err("Mesa is closing".to_owned())),
        }
    }
}

const SHAPE_HELP: &str = "mesa-shape PICTURE [NAME] makes NAME.glb from a picture of one thing. \
    It takes about 3 minutes, so allow a long time limit. If the picture is named hero_front.png, \
    then hero_back.png, hero_right_side.png and hero_left_side.png beside it paint the other sides.";

/// `mesa-shape`: Mesa makes the model itself, and tells how far it is.
async fn make_shape(
    shared: &Shared,
    from: u32,
    cwd: &str,
    args: &[String],
    answer: &mut OwnedWriteHalf,
) -> Result<i32, String> {
    let picture = match args {
        [picture, ..] if !picture.starts_with('-') && args.len() <= 2 => picture,
        _ => return Err(SHAPE_HELP.to_owned()),
    };
    let data = shared.data_dir().to_path_buf();
    let bind = seen_by(from, &data);
    let host = |guest: &str| host_path(&data, bind.as_deref(), cwd, guest);
    let front = host(picture)?;
    if !front.is_file() {
        return Err(format!("There is no file {picture}"));
    }
    let name = args.get(1).unwrap_or(picture);
    let name = Path::new(name).with_extension("glb");
    let name = name.to_string_lossy().into_owned();
    let to = host(&name)?;
    let (tell, mut told) = mpsc::unbounded_channel();
    let last = std::sync::atomic::AtomicU8::new(0);
    let tell = move |what: &str, percent: u8| {
        // A line for each tenth is enough.
        if last.swap(percent / 10, std::sync::atomic::Ordering::Relaxed) != percent / 10 {
            let _ = tell.send(format!("say {what} {percent} %\n"));
        }
    };
    let transport = std::sync::Arc::clone(&shared.transport);
    let work = shape::make(&data, transport, shape::Pictures::beside(&front), &to, tell);
    tokio::pin!(work);
    loop {
        tokio::select! {
            biased;
            Some(line) = told.recv() => {
                let _ = answer.write_all(line.as_bytes()).await;
            }
            done = &mut work => {
                done?;
                break;
            }
        }
    }
    let line = format!(
        "say {name} is ready. Its longest side is 1 metre, it stands on the ground and looks \
         to +Z. It has no bones. For fewer triangles use lighter() of mesa-3d: it joins the \
         double points first, or cracks would open. Look at it with: mesa-3d look {name}\n"
    );
    let _ = answer.write_all(line.as_bytes()).await;
    Ok(0)
}

/// Where a file of the caller is on the phone. Only its project, `/root` and `/tmp` count.
pub(super) fn host_path(
    data: &Path,
    bind: Option<&str>,
    cwd: &str,
    guest: &str,
) -> Result<PathBuf, String> {
    let whole = Path::new(cwd).join(guest);
    let ubuntu = ubuntu_rootfs_dir(data);
    let own = ["root", "tmp"].map(|name| (ubuntu.join(name), PathBuf::from(format!("/{name}"))));
    let project = bind.and_then(|bind| bind.rsplit_once(':'));
    let project = project.map(|(host, place)| (PathBuf::from(host), PathBuf::from(place)));
    for (host, place) in project.into_iter().chain(own) {
        if let Ok(rest) = whole.strip_prefix(&place) {
            return crate::files::safe_join(&host, &rest.to_string_lossy());
        }
    }
    Err(format!("{guest} is not in the project"))
}

/// A program with all that it started. They end when nobody waits for them any more.
pub(super) struct Running(pub(super) tokio::process::Child);

impl Drop for Running {
    fn drop(&mut self) {
        // Without an id it has ended already.
        let Some(group) = self.0.id().and_then(|id| i32::try_from(id).ok()) else {
            return;
        };
        // SAFETY: `killpg` takes numbers only, and this group was made for the program.
        unsafe { libc::killpg(group, libc::SIGKILL) };
    }
}

/// What the caller sees of the projects, as an argument for the layer.
fn seen_by(process: u32, data: &Path) -> Option<String> {
    let mut bind = None;
    let mut next = Some(process);
    // The layer itself is among those who started the caller.
    for _ in 0..64 {
        let Some(id) = next.filter(|id| *id > 1) else {
            break;
        };
        let command = fs::read(format!("/proc/{id}/cmdline")).unwrap_or_default();
        bind = workspace_of(&command);
        if bind.is_some() {
            break;
        }
        let about = fs::read_to_string(format!("/proc/{id}/stat")).unwrap_or_default();
        next = parent(&about);
    }
    bind.or_else(|| {
        let cwd = fs::read_link(format!("/proc/{process}/cwd")).ok()?;
        project_of(&cwd, &data.join("workspace"))
    })
}

/// The faster layer takes the place of its first program, and its arguments go with it. Then
/// the folder tells which project it is.
pub(super) fn project_of(folder: &Path, workspace: &Path) -> Option<String> {
    let rest = plain(folder);
    let rest = rest.strip_prefix(plain(workspace)).ok()?;
    let project = rest.components().next()?.as_os_str().to_str()?;
    let host = workspace.join(project);
    Some(format!("{}:/workspace/{project}", host.display()))
}

/// Android has two names for the folder of an app.
fn plain(path: &Path) -> PathBuf {
    match path.strip_prefix("/data/user/0") {
        Ok(rest) => Path::new("/data/data").join(rest),
        Err(_) => path.to_owned(),
    }
}

/// The argument `…/workspace/shop:/workspace/shop` among those of PRoot.
pub(super) fn workspace_of(command: &[u8]) -> Option<String> {
    let text = String::from_utf8_lossy(command);
    let mut words = text.split('\0');
    while let Some(word) = words.next() {
        if word != "-b" {
            continue;
        }
        let bind = words.next()?;
        let place = bind.rsplit_once(':').map_or("", |(_, place)| place);
        if place == "/workspace" || place.starts_with("/workspace/") {
            return Some(bind.to_owned());
        }
    }
    None
}

/// The number of the parent in `/proc/…/stat`. The name before it may hold anything.
pub(super) fn parent(stat: &str) -> Option<u32> {
    let rest = stat.rsplit_once(')')?.1;
    rest.split_whitespace().nth(1)?.parse().ok()
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::os::unix::fs::PermissionsExt;
    use std::path::Path;
    use std::sync::Arc;

    use super::run_program;
    use crate::shared::Shared;
    use crate::shell::ShellLauncher;
    use crate::transport::RecordingTransport;

    fn script(path: &Path, text: &str) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
    }

    /// Stand-in layer that logs its name and executes the guest script on the host.
    fn layer(path: &Path, log: &Path, name: &str, body: &str) {
        let text = format!(
            "#!/bin/bash\necho {name} >> \"{}\"\n{body}\n",
            log.display()
        );
        script(path, &text);
    }

    const EXEC_GUEST: &str = r#"while [ "$1" != /bin/bash ]; do shift; done
export PATH="$(dirname "$0")/bin:$PATH"
exec "$@""#;

    fn setup(
        dir: &Path,
        vroot_body: &str,
        proot_body: &str,
    ) -> (
        Shared,
        ShellLauncher,
        std::path::PathBuf,
        std::path::PathBuf,
    ) {
        let log = dir.join("calls.log");
        let debian = dir.join("programs");
        let call = dir.join("call");
        fs::create_dir_all(&call).unwrap();
        fs::write(call.join("in"), "").unwrap();
        fs::write(call.join("out"), "").unwrap();
        fs::write(call.join("err"), "").unwrap();
        script(&debian.join("usr/bin/bash"), "#!/bin/sh\n");
        script(&dir.join("libproot_loader.so"), "#!/bin/sh\n");
        script(&dir.join("bin/id"), "#!/bin/sh\necho 0\n");
        script(&dir.join("bin/setsid"), "#!/bin/sh\n");
        layer(&dir.join("libproot.so"), &log, "proot", proot_body);
        layer(&dir.join("libvroot.so"), &log, "vroot", vroot_body);
        let shared = Shared::new(Arc::new(RecordingTransport::new()), dir.to_path_buf());
        let launcher = ShellLauncher::Proot {
            proot: dir.join("libproot.so"),
            loader: dir.join("libproot_loader.so"),
            vroot: None,
            rootfs: dir.join("ubuntu"),
            tmp_dir: dir.join("tmp"),
        };
        (shared, launcher, call, log)
    }

    fn guest_args(call: &Path, cmd: &str) -> Vec<String> {
        vec![
            call.display().to_string(),
            "/".to_owned(),
            "sh".to_owned(),
            "-c".to_owned(),
            cmd.to_owned(),
        ]
    }

    fn calls(log: &Path) -> Vec<String> {
        fs::read_to_string(log)
            .unwrap_or_default()
            .lines()
            .map(str::to_owned)
            .collect()
    }

    #[tokio::test]
    async fn follows_switch_and_tries_vroot_once() {
        let dir = tempfile::tempdir().unwrap();
        let (shared, launcher, call, log) = setup(dir.path(), EXEC_GUEST, EXEC_GUEST);
        let debian = dir.path().join("programs");
        let guest = guest_args(&call, "exit 0");

        // Switch off: PRoot only.
        assert_eq!(
            run_program(&shared, &launcher, &debian, &[], None, &call, &guest).await,
            Ok(0)
        );
        assert_eq!(calls(&log), ["proot"]);
        assert_eq!(shared.fast_debian(), None);

        // Switch on: TRY runs once, then the real call uses vroot.
        let fast = launcher.with_fast_layer(true);
        assert_eq!(
            run_program(&shared, &fast, &debian, &[], None, &call, &guest).await,
            Ok(0)
        );
        assert_eq!(shared.fast_debian(), Some(true));
        assert_eq!(calls(&log), ["proot", "vroot", "vroot"]);

        // Next call reuses the cached TRY result without probing again.
        assert_eq!(
            run_program(&shared, &fast, &debian, &[], None, &call, &guest).await,
            Ok(0)
        );
        assert_eq!(calls(&log), ["proot", "vroot", "vroot", "vroot"]);
    }

    #[tokio::test]
    async fn falls_back_to_proot_when_try_fails() {
        let dir = tempfile::tempdir().unwrap();
        let broken = "echo 'vroot: blocked' >&2; exit 126";
        let (shared, launcher, call, log) = setup(dir.path(), broken, EXEC_GUEST);
        let debian = dir.path().join("programs");
        let fast = launcher.with_fast_layer(true);
        let guest = guest_args(&call, "exit 0");

        assert_eq!(
            run_program(&shared, &fast, &debian, &[], None, &call, &guest).await,
            Ok(0)
        );
        assert_eq!(shared.fast_debian(), Some(false));
        assert_eq!(calls(&log), ["vroot", "proot"]);

        // Subsequent calls go straight to PRoot.
        assert_eq!(
            run_program(&shared, &fast, &debian, &[], None, &call, &guest).await,
            Ok(0)
        );
        assert_eq!(calls(&log), ["vroot", "proot", "proot"]);
    }

    #[tokio::test]
    async fn falls_back_when_vroot_fails_before_start_not_on_program_error() {
        let dir = tempfile::tempdir().unwrap();
        let picky = r#"case "$*" in *MESA_TRY_OK*) ;; *) echo "vroot: failed" >&2; exit 126;; esac
while [ "$1" != /bin/bash ]; do shift; done
export PATH="$(dirname "$0")/bin:$PATH"
exec "$@""#;
        let (shared, launcher, call, log) = setup(dir.path(), picky, EXEC_GUEST);
        let debian = dir.path().join("programs");
        let fast = launcher.with_fast_layer(true);
        let guest = guest_args(&call, "exit 0");

        // TRY passes, real call exits 126 before creating `started` -> retry with PRoot.
        assert_eq!(
            run_program(&shared, &fast, &debian, &[], None, &call, &guest).await,
            Ok(0)
        );
        assert_eq!(shared.fast_debian(), Some(false));
        assert_eq!(calls(&log), ["vroot", "vroot", "proot"]);

        // Reset and verify a normal program error after `started` keeps vroot active.
        shared.set_fast_debian(None);
        layer(&dir.path().join("libvroot.so"), &log, "vroot", EXEC_GUEST);
        let fail_guest = guest_args(&call, "exit 7");
        assert_eq!(
            run_program(&shared, &fast, &debian, &[], None, &call, &fail_guest).await,
            Ok(7)
        );
        assert_eq!(shared.fast_debian(), Some(true));
        assert_eq!(calls(&log), ["vroot", "vroot", "proot", "vroot", "vroot"]);
    }
}

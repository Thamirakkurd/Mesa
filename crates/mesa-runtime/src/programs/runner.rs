//! Serves the doors: runs a program of Debian for somebody in Ubuntu.
//!
//! The program sees the same projects as the one who calls it, and no others: Mesa looks at how
//! the caller's Linux was started. It shares the home folder and `/tmp`, so that paths mean the
//! same for both.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Weak;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::tcp::{OwnedReadHalf, OwnedWriteHalf};
use tokio::sync::{mpsc, oneshot};

use super::chip::DRAW;
use super::{debian, doors};
use crate::shape;
use crate::shared::Shared;
use crate::shell::{build_exec_plan, GuestExec, LaunchOptions, ShellLauncher};
use crate::ubuntu::{other_linux, ubuntu_rootfs_dir};
use crate::util::process::start;

/// In front of the name that `mesa-get` wants, in place of a command.
const GET: &str = "@get";
const CHIP: &str = "mesa-chip";
/// `$1` holds the pipes, `$2` is the folder that the caller is in.
const SCRIPT: &str = "exec < \"$1/in\" > \"$1/out\" 2> \"$1/err\"
cd \"${2:-/root}\" 2> /dev/null || cd /root
shift 2
exec \"$@\"";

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
    run_program(&launcher, &debian_dir, &shares, bind.as_deref(), &guest).await
}

async fn run_program(
    launcher: &ShellLauncher,
    debian_dir: &Path,
    shares: &[String],
    bind: Option<&str>,
    guest: &[String],
) -> Result<i32, String> {
    let debian = other_linux(launcher, debian_dir);
    let options = LaunchOptions {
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
    let mut plan = build_exec_plan(&debian, &options).map_err(|err| err.to_string())?;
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
    Ok(status.code().unwrap_or(1))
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

/// vroot takes the place of its first program, and its arguments go with it. Then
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

/// The argument `…/workspace/shop:/workspace/shop` among those of vroot.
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

    use super::run_program;
    use crate::shell::ShellLauncher;

    fn script(path: &Path, text: &str) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
    }

    const EXEC_GUEST: &str = r#"while [ "$1" != /bin/bash ]; do shift; done
exec "$@""#;

    fn setup(dir: &Path) -> (ShellLauncher, std::path::PathBuf, std::path::PathBuf) {
        let log = dir.join("calls.log");
        let debian = dir.join("programs");
        let call = dir.join("call");
        fs::create_dir_all(&call).unwrap();
        fs::write(call.join("in"), "").unwrap();
        fs::write(call.join("out"), "").unwrap();
        fs::write(call.join("err"), "").unwrap();
        script(&debian.join("usr/bin/bash"), "#!/bin/sh\n");
        let vroot_text = format!(
            "#!/bin/bash\necho vroot >> \"{}\"\n{EXEC_GUEST}\n",
            log.display()
        );
        script(&dir.join("libvroot.so"), &vroot_text);
        let launcher = ShellLauncher::Vroot {
            vroot: dir.join("libvroot.so"),
            rootfs: dir.join("ubuntu"),
        };
        (launcher, call, log)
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
    async fn runs_debian_programs_under_vroot_and_returns_exit_code() {
        let dir = tempfile::tempdir().unwrap();
        let (launcher, call, log) = setup(dir.path());
        let debian = dir.path().join("programs");

        assert_eq!(
            run_program(&launcher, &debian, &[], None, &guest_args(&call, "exit 0")).await,
            Ok(0)
        );
        assert_eq!(
            run_program(&launcher, &debian, &[], None, &guest_args(&call, "exit 7")).await,
            Ok(7)
        );
        assert_eq!(calls(&log), ["vroot", "vroot"]);
    }
}

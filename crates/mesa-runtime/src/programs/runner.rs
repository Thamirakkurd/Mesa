//! Serves the doors: runs a program of Debian for somebody in Ubuntu.
//!
//! The program sees the same projects as the one who calls it, and no others: Mesa looks at how
//! the caller's Linux was started. It shares the home folder and `/tmp`, so that paths mean the
//! same for both.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Weak;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::tcp::{OwnedReadHalf, OwnedWriteHalf};
use tokio::sync::{mpsc, oneshot};

use super::{debian, doors};
use crate::shared::Shared;
use crate::shell::{build_exec_plan, GuestExec, LaunchOptions};
use crate::ubuntu::{other_linux, ubuntu_rootfs_dir};
use crate::util::process::{start, stop_group};

/// In front of the name that `mesa-get` wants, in place of a command.
const GET: &str = "@get";
/// `$1` holds the pipes, `$2` is the folder that the caller is in.
const SCRIPT: &str = "exec < \"$1/in\" > \"$1/out\" 2> \"$1/err\"
cd \"$2\" 2> /dev/null || cd /root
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
    // Each argument ends with a zero.
    args.pop();
    let is_package = args.first().is_some_and(|first| first == GET);
    let name = args.get(usize::from(is_package)).cloned();
    let name = name.ok_or("The name of a program is missing")?;
    if is_package || !is_whole(&data, &name) {
        get(port, name, is_package, answer).await?;
        if is_package {
            return Ok(0);
        }
    }

    let _ = doors::furnish(&data);
    let launcher = shared.launcher().ok_or("Linux is not ready yet")?;
    let launcher = other_linux(&launcher, &debian::folder(&data));
    let (bind, cwd) = seen_by(from, &data);
    let mut guest = vec![format!("/tmp/{call}"), cwd];
    guest.extend(args);
    let options = LaunchOptions {
        no_seccomp: false,
        cols: 80,
        rows: 24,
        workspace: None,
        guest_cwd: Some("/".to_owned()),
        exec: Some(GuestExec {
            script: SCRIPT.to_owned(),
            args: guest,
        }),
        // There is no screen, and these ask for one when nobody tells them.
        extra_env: vec![("QT_QPA_PLATFORM".to_owned(), "offscreen".to_owned())],
    };
    let mut plan = build_exec_plan(&launcher, &options).map_err(|err| err.to_string())?;
    let ubuntu = ubuntu_rootfs_dir(&data);
    let shares = ["root", "tmp"].map(|name| format!("{}:/{name}", ubuntu.join(name).display()));
    for bind in shares.into_iter().chain(bind) {
        plan.bind(&bind).map_err(|err| err.to_string())?;
    }
    let mut command = plan.into_tokio_command(&[]);
    let nothing = std::process::Stdio::null;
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

/// What the caller sees of the projects, as an argument for the layer, and the folder it is in.
fn seen_by(process: u32, data: &Path) -> (Option<String>, String) {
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
    let cwd = fs::read_link(format!("/proc/{process}/cwd")).unwrap_or_default();
    let bind = bind.or_else(|| project_of(&cwd, &data.join("workspace")));
    let cwd = in_guest(&cwd, bind.as_deref(), data);
    (bind, cwd)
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

/// Where a folder of the phone is for those in Linux.
pub(super) fn in_guest(folder: &Path, bind: Option<&str>, data: &Path) -> String {
    let folder = plain(folder);
    let shared = bind.and_then(|bind| bind.rsplit_once(':'));
    if let Some((host, place)) = shared {
        if let Ok(rest) = folder.strip_prefix(plain(Path::new(host))) {
            return Path::new(place).join(rest).to_string_lossy().into_owned();
        }
    }
    match folder.strip_prefix(plain(&ubuntu_rootfs_dir(data))) {
        Ok(rest) if rest.starts_with("root") || rest.starts_with("tmp") => {
            format!("/{}", rest.display())
        }
        _ => "/root".to_owned(),
    }
}

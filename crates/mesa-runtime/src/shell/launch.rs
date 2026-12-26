//! Build the fully allocated exec plan consumed by `spawn` after `fork`.

use std::ffi::CString;
use std::fs;
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use crate::ubuntu::links::CHAINS;

/// PATH shared by every guest: the interactive Terminal tab, headless
/// chat runs and install/login probes must resolve CLIs identically.
const GUEST_PATH: &str = concat!(
    "PATH=/root/.local/bin:/root/.cargo/bin:",
    "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin"
);

/// File name of the faster layer, beside `libproot.so`.
pub const VROOT: &str = "libvroot.so";
/// Where Snapdragon phones have their graphics chip.
pub const CHIP: &str = "/dev/kgsl-3d0";
/// Mesa's own files in the guest.
pub const SHARE: &str = "usr/local/share/mesa";

/// Where the shell binary comes from: the bundled guest, or a host shell.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ShellLauncher {
    Proot {
        proot: PathBuf,
        loader: PathBuf,
        /// The faster layer (vroot), used in place of PRoot when it is set. Both work
        /// on the same files and take over each other's hard links.
        vroot: Option<PathBuf>,
        rootfs: PathBuf,
        tmp_dir: PathBuf,
    },
    /// Host tests only; never used by the Android daemon.
    Direct { program: PathBuf, args: Vec<String> },
}

impl ShellLauncher {
    /// The same guest with the faster layer (vroot), or with PRoot. Android keeps both
    /// programs in one folder.
    pub fn with_fast_layer(mut self, fast: bool) -> Self {
        if let Self::Proot { proot, vroot, .. } = &mut self {
            *vroot = fast.then(|| proot.with_file_name(VROOT));
        }
        self
    }
}

/// Validate every filesystem prerequisite before a child is forked.
///
/// A human-readable reason lets the HUD name the exact failing path instead of
/// showing the opaque `launcher not configured` placeholder.
pub fn prepare_launch(l: &ShellLauncher) -> Result<(), String> {
    match l {
        ShellLauncher::Proot {
            proot,
            loader,
            vroot,
            rootfs,
            tmp_dir,
        } => {
            if let Some(vroot) = vroot {
                require_exec(vroot, VROOT)?;
            } else {
                require_exec(proot, "libproot.so")?;
                require_exec(loader, "libproot_loader.so")?;
            }
            if !rootfs.is_dir() {
                return Err(format!("rootfs missing at {}", rootfs.display()));
            }
            let bin = rootfs.join("bin");
            let bash = rootfs.join("usr/bin/bash");
            if !executable(&bin.join("busybox")) && !executable(&bash) {
                return Err(format!("no guest shell in {}", rootfs.display()));
            }
            let sh = bin.join("sh");
            if fs::symlink_metadata(&sh).is_err() && !executable(&bash) {
                return Err(format!("rootfs /bin/sh missing at {}", sh.display()));
            }
            fs::create_dir_all(tmp_dir).map_err(|err| {
                format!("cannot create PROOT_TMP_DIR {}: {err}", tmp_dir.display())
            })?;
            if executable(&bash) {
                // Supplementary Android GIDs have no names in the guest, which
                // otherwise prints a warning on every shell init. Best-effort.
                if let Err(err) = crate::ubuntu::ensure_guest_groups(rootfs) {
                    log::warn!("could not add guest groups: {err}");
                }
            }
            Ok(())
        }
        ShellLauncher::Direct { program, .. } => match fs::metadata(program) {
            Ok(_) => Ok(()),
            Err(err) => Err(format!("missing program at {}: {err}", program.display())),
        },
    }
}

/// A bundled binary must exist and carry at least one POSIX execute bit.
fn executable(path: &Path) -> bool {
    fs::metadata(path).is_ok_and(|meta| meta.is_file() && meta.mode() & 0o111 != 0)
}

/// A bundled binary must exist and carry at least one POSIX execute bit.
fn require_exec(path: &Path, label: &str) -> Result<(), String> {
    let meta = fs::metadata(path).map_err(|err| {
        format!(
            "missing {label} in {}: {err}",
            path.parent().unwrap_or_else(|| Path::new("")).display()
        )
    })?;
    if !meta.is_file() || meta.mode() & 0o111 == 0 {
        return Err(format!("{label} not executable at {}", path.display()));
    }
    Ok(())
}

/// A guest program run directly through the guest shell without shell-parsing
/// its args.
///
/// The argv shape is `<shell> -c <script> mesa <args...>`: `$@` inside the
/// script expands to the user-supplied arguments verbatim. Login-shell `-l`
/// init is omitted because `envp` already carries `PATH`, `HOME` and `XDG_*`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GuestExec {
    pub script: String,
    pub args: Vec<String>,
}

/// Startup knobs shared by both launcher variants.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LaunchOptions {
    pub no_seccomp: bool,
    pub cols: u16,
    pub rows: u16,
    /// Host project workspace bind-mounted at `/workspace`.
    pub workspace: Option<PathBuf>,
    /// Guest working directory (`/workspace/<project>`), default `/`.
    pub guest_cwd: Option<String>,
    /// Run one guest program instead of opening an interactive login shell.
    pub exec: Option<GuestExec>,
    /// Extra guest environment entries appended after the fixed entries.
    /// Keys must match `[A-Z0-9_]+` and values must not contain NUL; the
    /// plan builder rejects anything else before `fork`.
    pub extra_env: Vec<(String, String)>,
}

/// NUL-terminated program, argv and envp, all built before `fork()`.
#[derive(Debug)]
pub struct ExecPlan {
    pub program: CString,
    pub argv: Vec<CString>,
    pub envp: Vec<CString>,
}

impl ExecPlan {
    /// Show one more folder in the guest: `/on/the/phone:/in/the/guest`.
    pub fn bind(&mut self, folders: &str) -> io::Result<()> {
        // What comes after the root folder belongs to the shell.
        let at = self.argv.iter().position(|arg| arg.as_bytes() == b"-r");
        let at = at.ok_or_else(|| io::Error::other("there is no guest to show it in"))?;
        let new = [c_arg("-b")?, c_arg(folders)?];
        self.argv.splice(at..at, new);
        Ok(())
    }

    /// Spawn-ready std command: the plan program, `argv[1..]`, `extra_args`,
    /// then a cleared environment rebuilt from the plan `envp` entries.
    pub fn into_std_command(&self, extra_args: &[&str]) -> std::process::Command {
        let mut command = std::process::Command::new(self.program.to_string_lossy().as_ref());
        command.args(
            self.argv
                .iter()
                .skip(1)
                .map(|arg| arg.to_string_lossy().into_owned()),
        );
        command.args(extra_args);
        command.env_clear();
        for entry in &self.envp {
            let text = entry.to_string_lossy();
            if let Some((key, value)) = text.split_once('=') {
                command.env(key, value);
            }
        }
        command
    }

    /// Spawn-ready tokio command, built exactly like [`Self::into_std_command`]
    /// so async callers can race the child against cancellation/timeouts.
    pub fn into_tokio_command(&self, extra_args: &[&str]) -> tokio::process::Command {
        let mut command = tokio::process::Command::new(self.program.to_string_lossy().as_ref());
        command.args(
            self.argv
                .iter()
                .skip(1)
                .map(|arg| arg.to_string_lossy().into_owned()),
        );
        command.args(extra_args);
        command.env_clear();
        for entry in &self.envp {
            let text = entry.to_string_lossy();
            if let Some((key, value)) = text.split_once('=') {
                command.env(key, value);
            }
        }
        command
    }
}

/// Build the complete pre-fork exec plan, rejecting any interior NUL bytes.
pub fn build_exec_plan(l: &ShellLauncher, o: &LaunchOptions) -> io::Result<ExecPlan> {
    match l {
        ShellLauncher::Proot {
            proot,
            loader,
            vroot,
            rootfs,
            tmp_dir,
        } => {
            let cwd = o.guest_cwd.as_deref().unwrap_or("/");
            let (argv, layer_env) = match vroot {
                Some(vroot) => (vroot_args(vroot, rootfs, cwd)?, Vec::new()),
                None => {
                    // Inside of an app, Android has two names for its folder, and PRoot works
                    // with the real one. Links to the other one would lead nowhere.
                    let real = rootfs.canonicalize().unwrap_or_else(|_| rootfs.clone());
                    let mut env = vec![
                        c_path_env("PROOT_LOADER=", loader)?,
                        c_path_env("PROOT_TMP_DIR=", tmp_dir)?,
                    ];
                    // Files with several names go where vroot keeps them, too. Otherwise PRoot
                    // leaves them beside their first name, and they are lost with its folder:
                    // programs that `cargo install` had just made could not be found.
                    let chains = real.join(CHAINS);
                    if chains.is_dir() || fs::create_dir(&chains).is_ok() {
                        env.push(c_path_env("PROOT_L2S_DIR=", &chains)?);
                    }
                    if o.no_seccomp {
                        env.push(c_arg("PROOT_NO_SECCOMP=1")?);
                    }
                    let mut args = proot_args(proot, &real, cwd)?;
                    if real != *rootfs {
                        // Links that were made with the other name lead there again.
                        let other = rootfs.join(CHAINS);
                        let at = args.len() - 2;
                        args.splice(at..at, [c_arg("-b")?, c_path(&other)?]);
                    }
                    (args, env)
                }
            };
            let mut plan = build_guest_plan(argv, layer_env, rootfs, o)?;
            for bind in chip_binds(proot, rootfs, Path::new(CHIP)) {
                plan.bind(&bind)?;
            }
            for bind in bundled_binds(proot, rootfs) {
                plan.bind(&bind)?;
            }
            Ok(plan)
        }
        ShellLauncher::Direct { program, args } => build_direct_plan(program, args, &o.extra_env),
    }
}

/// Bundled guest tools that live in the app's native library folder and work on every phone.
fn bundled_binds(proot: &Path, rootfs: &Path) -> Vec<String> {
    let share = rootfs.join(SHARE);
    if !share.is_dir() {
        return Vec::new();
    }
    let host = proot.with_file_name("libbob.so");
    let place = share.join("libbob.so");
    // The layers need something in its place.
    let is_there = host.is_file() && (place.exists() || fs::write(&place, "").is_ok());
    is_there
        .then(|| format!("{}:/{SHARE}/libbob.so", host.display()))
        .into_iter()
        .collect()
}

/// The driver of the graphics chip and the program that tries it, for `mesa-chip` in the guest.
/// They stay in the app's own folder, so that they always fit to this Mesa.
fn chip_binds(proot: &Path, rootfs: &Path, chip: &Path) -> Vec<String> {
    let share = rootfs.join(SHARE);
    if !chip.exists() || !share.is_dir() {
        return Vec::new();
    }
    let parts = ["libturnip.so", "libturnip_check.so"].map(|name| {
        let host = proot.with_file_name(name);
        let place = share.join(name);
        // The layers need something in its place.
        let is_there = host.is_file() && (place.exists() || fs::write(&place, "").is_ok());
        is_there.then(|| format!("{}:/{SHARE}/{name}", host.display()))
    });
    parts.into_iter().flatten().collect()
}

/// PRoot reads and changes every system call from the outside. The guest sees the phone's
/// own `/dev`, `/proc` and `/sys`.
fn proot_args(proot: &Path, rootfs: &Path, cwd: &str) -> io::Result<Vec<CString>> {
    let mut argv = vec![c_path(proot)?];
    push_args(
        &mut argv,
        &["--kill-on-exit", "--link2symlink", "-0", "-w", cwd],
    )?;
    push_args(
        &mut argv,
        &["-b", "/dev", "-b", "/proc", "-b", "/sys", "-r"],
    )?;
    argv.push(c_path(rootfs)?);
    Ok(argv)
}

/// vroot does the same work inside of the guest's programs, so they don't have to wait for
/// another one. It brings its own view of `/dev` and `/proc`.
fn vroot_args(vroot: &Path, rootfs: &Path, cwd: &str) -> io::Result<Vec<CString>> {
    let mut argv = vec![c_path(vroot)?];
    push_args(
        &mut argv,
        &[
            "--kill-on-exit",
            "--link2symlink",
            "--strict-id0",
            "-w",
            cwd,
        ],
    )?;
    if let Some(release) = crate::procmon::sys::kernel_release() {
        push_args(&mut argv, &["-k", &release])?;
    }
    push_args(&mut argv, &["-b", "/sys", "-r"])?;
    argv.push(c_path(rootfs)?);
    Ok(argv)
}

fn push_args(argv: &mut Vec<CString>, args: &[&str]) -> io::Result<()> {
    for arg in args {
        argv.push(c_arg(arg)?);
    }
    Ok(())
}

/// What is the same for both layers: the workspace, the shell and the environment.
fn build_guest_plan(
    mut argv: Vec<CString>,
    layer_env: Vec<CString>,
    rootfs: &Path,
    o: &LaunchOptions,
) -> io::Result<ExecPlan> {
    if let Some(host) = &o.workspace {
        let bind = scoped_workspace_bind(host, o.guest_cwd.as_deref());
        if let Some((_, place)) = bind.rsplit_once(':') {
            make_place(rootfs, place);
        }
        push_args(&mut argv, &["-b", &bind])?;
    }
    let ubuntu = executable(&rootfs.join("usr/bin/bash"));
    if ubuntu {
        crate::ubuntu::ensure_guest_network(rootfs);
    }
    push_args(&mut argv, &[if ubuntu { "/bin/bash" } else { "/bin/sh" }])?;
    if let Some(program) = &o.exec {
        push_args(&mut argv, &["-c", &program.script, "mesa"])?;
        for arg in &program.args {
            argv.push(c_arg(arg)?);
        }
    } else {
        push_args(&mut argv, &["-l", "-i"])?;
    }
    let mut envp = Vec::new();
    push_args(
        &mut envp,
        &[
            GUEST_PATH,
            "HOME=/root",
            "XDG_CONFIG_HOME=/root/.config",
            "XDG_DATA_HOME=/root/.local/share",
            "XDG_CACHE_HOME=/root/.cache",
            "TERM=xterm-256color",
            "COLORTERM=truecolor",
            "LANG=C.UTF-8",
        ],
    )?;
    envp.extend(layer_env);
    if ubuntu {
        push_args(
            &mut envp,
            &["TMPDIR=/tmp", "DEBIAN_FRONTEND=noninteractive"],
        )?;
    }
    push_extra_env(&mut envp, &o.extra_env)?;
    let program = argv[0].clone();
    Ok(ExecPlan {
        program,
        argv,
        envp,
    })
}

fn build_direct_plan(
    program: &Path,
    args: &[String],
    extra_env: &[(String, String)],
) -> io::Result<ExecPlan> {
    let mut argv = vec![c_path(program)?];
    for arg in args {
        argv.push(c_arg(arg)?);
    }
    let mut envp = vec![
        c_arg("TERM=xterm-256color")?,
        c_arg("COLORTERM=truecolor")?,
        c_arg("HOME=/tmp")?,
        c_arg("PATH=/usr/bin:/bin")?,
    ];
    push_extra_env(&mut envp, extra_env)?;
    let program = argv[0].clone();
    Ok(ExecPlan {
        program,
        argv,
        envp,
    })
}

/// Append validated `KEY=value` entries after the fixed environment.
///
/// Keys must be non-empty `[A-Z0-9_]+` and values must not contain NUL;
/// anything else is rejected before `fork` so a malformed entry can never
/// smuggle an arg boundary or a second variable through the envp block.
/// Loader-control keys (see [`is_reserved_env_key`], other than the trusted
/// `LD_LIBRARY_PATH` used by the local llama-server) are rejected, and a key
/// the launcher already set is never overridden.
fn push_extra_env(envp: &mut Vec<CString>, extra_env: &[(String, String)]) -> io::Result<()> {
    for (key, value) in extra_env {
        if !valid_env_key(key) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid environment key in launch options",
            ));
        }
        if is_reserved_env_key(key) && key != "LD_LIBRARY_PATH" {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "reserved loader environment key in launch options",
            ));
        }
        if value.contains('\0') {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "environment value contains NUL",
            ));
        }
        let prefix = format!("{key}=");
        let already_set = envp
            .iter()
            .any(|entry| entry.as_bytes().starts_with(prefix.as_bytes()));
        if already_set {
            continue;
        }
        envp.push(c_arg(&format!("{key}={value}"))?);
    }
    Ok(())
}

/// Whether `key` is a non-empty `[A-Z0-9_]+` environment variable name.
fn valid_env_key(key: &str) -> bool {
    !key.is_empty()
        && key
            .bytes()
            .all(|byte| byte.is_ascii_uppercase() || byte.is_ascii_digit() || byte == b'_')
}

/// Whether `key` controls the dynamic loader or the layer below the guest (`LD_*`,
/// `PROOT_*`, `VROOT_*`); such keys must never come from untrusted configuration.
pub fn is_reserved_env_key(key: &str) -> bool {
    ["LD_", "PROOT_", "VROOT_", "__VROOT_"]
        .iter()
        .any(|prefix| key.starts_with(prefix))
}

/// Bind-mount only the active project folder (`/workspace/<project>`) when
/// `guest_cwd` names an existing one, so a chat cannot read or modify
/// sibling projects. Other hidden `.mesa-*` paths (Orchestrator worktrees)
/// keep the full `/workspace` mount so git worktree links resolve.
fn scoped_workspace_bind(host: &Path, guest_cwd: Option<&str>) -> String {
    if let Some(rel) = guest_cwd.and_then(|cwd| cwd.strip_prefix("/workspace/")) {
        let rel = rel.trim_matches('/');
        if !rel.is_empty() && !rel.contains('/') && !rel.starts_with('.') {
            let project_dir = host.join(rel);
            if project_dir.is_dir() {
                return format!("{}:/workspace/{rel}", project_dir.display());
            }
        }
    }
    format!("{}:/workspace", host.display())
}

/// The place where the workspace or a project shows up has to be a folder of Ubuntu, too.
/// PRoot invents a missing one, but vroot looks for every part of a path and does not start.
/// The empty places of other projects go away, so that a chat sees only its own.
fn make_place(rootfs: &Path, place: &str) {
    let here = rootfs.join(place.trim_start_matches('/'));
    if rootfs.is_dir() && !here.is_dir() {
        if let Err(err) = fs::create_dir_all(&here) {
            log::warn!("no place for {place} in Ubuntu: {err}");
        }
    }
    let others = fs::read_dir(rootfs.join("workspace"));
    for other in others.into_iter().flatten().flatten() {
        if other.path() != here {
            // Fails when there is something in it, and that is right.
            let _ = fs::remove_dir(other.path());
        }
    }
}

fn c_arg(value: &str) -> io::Result<CString> {
    c_bytes(value.as_bytes())
}

fn c_path(path: &Path) -> io::Result<CString> {
    c_bytes(path.as_os_str().as_bytes())
}

fn c_path_env(key: &str, path: &Path) -> io::Result<CString> {
    let mut bytes = key.as_bytes().to_vec();
    bytes.extend_from_slice(path.as_os_str().as_bytes());
    c_bytes(&bytes)
}

fn c_bytes(bytes: &[u8]) -> io::Result<CString> {
    CString::new(bytes).map_err(|_| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "interior NUL in shell argument",
        )
    })
}

#[cfg(test)]
mod tests {
    use std::ffi::CString;
    use std::fs;
    use std::io::ErrorKind;
    use std::os::unix::fs::PermissionsExt;
    use std::path::{Path, PathBuf};

    use super::{
        build_exec_plan, bundled_binds, chip_binds, prepare_launch, scoped_workspace_bind,
        GuestExec, LaunchOptions, ShellLauncher, SHARE,
    };

    #[test]
    fn a_chat_sees_only_its_own_project() {
        let root = std::env::temp_dir().join(format!("mesa-bind-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("shop")).unwrap();
        let bind = |cwd| scoped_workspace_bind(&root, cwd);
        let whole = format!("{}:/workspace", root.display());
        assert_eq!(
            bind(Some("/workspace/shop")),
            format!("{}/shop:/workspace/shop", root.display())
        );
        assert_eq!(bind(Some("/workspace/gone")), whole);
        assert_eq!(bind(Some("/workspace/.mesa-worktrees/a")), whole);
        assert_eq!(bind(None), whole);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn a_project_has_its_place_in_ubuntu() {
        let dir = tempfile::tempdir().unwrap();
        let (rootfs, projects) = (dir.path().join("ubuntu"), dir.path().join("workspace"));
        fs::create_dir_all(projects.join("shop")).unwrap();
        fs::create_dir_all(projects.join("game")).unwrap();
        fs::create_dir_all(rootfs.join("workspace/full/of")).unwrap();
        let mut launcher = proot().with_fast_layer(true);
        if let ShellLauncher::Proot { rootfs: here, .. } = &mut launcher {
            here.clone_from(&rootfs);
        }
        let places = || {
            let all = fs::read_dir(rootfs.join("workspace")).unwrap();
            let names = all.map(|one| one.unwrap().file_name().into_string().unwrap());
            let mut names: Vec<String> = names.collect();
            names.sort();
            names
        };
        for project in ["shop", "game"] {
            let opts = LaunchOptions {
                workspace: Some(projects.clone()),
                guest_cwd: Some(format!("/workspace/{project}")),
                ..options(false)
            };
            build_exec_plan(&launcher, &opts).expect("a plan");
            let mut wanted = [project.to_owned(), "full".to_owned()];
            wanted.sort();
            assert_eq!(places(), wanted);
        }
    }

    fn make_exec(path: &Path) {
        fs::write(path, b"#!/bin/sh\n").unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
    }

    fn text(values: &[CString]) -> Vec<String> {
        values
            .iter()
            .map(|v| v.to_string_lossy().into_owned())
            .collect()
    }

    fn proot() -> ShellLauncher {
        ShellLauncher::Proot {
            proot: PathBuf::from("/vendor/lib/libproot.so"),
            loader: PathBuf::from("/vendor/lib/libproot_loader.so"),
            vroot: None,
            rootfs: PathBuf::from("/data/rootfs"),
            tmp_dir: PathBuf::from("/data/proot-tmp"),
        }
    }

    fn options(no_seccomp: bool) -> LaunchOptions {
        LaunchOptions {
            no_seccomp,
            cols: 100,
            rows: 30,
            workspace: None,
            guest_cwd: None,
            exec: None,
            extra_env: Vec::new(),
        }
    }

    #[test]
    fn proot_plan_has_clean_bind_mounts_and_a_login_shell() {
        let plan = build_exec_plan(&proot(), &options(false)).expect("proot plan");
        let expected_argv = vec![
            "/vendor/lib/libproot.so",
            "--kill-on-exit",
            "--link2symlink",
            "-0",
            "-w",
            "/",
            "-b",
            "/dev",
            "-b",
            "/proc",
            "-b",
            "/sys",
            "-r",
            "/data/rootfs",
            "/bin/sh",
            "-l",
            "-i",
        ];
        let expected_env = vec![
            concat!(
                "PATH=/root/.local/bin:/root/.cargo/bin:",
                "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin"
            ),
            "HOME=/root",
            "XDG_CONFIG_HOME=/root/.config",
            "XDG_DATA_HOME=/root/.local/share",
            "XDG_CACHE_HOME=/root/.cache",
            "TERM=xterm-256color",
            "COLORTERM=truecolor",
            "LANG=C.UTF-8",
            "PROOT_LOADER=/vendor/lib/libproot_loader.so",
            "PROOT_TMP_DIR=/data/proot-tmp",
        ];
        assert_eq!(text(&plan.argv), expected_argv);
        assert_eq!(text(&plan.envp), expected_env);
        assert_eq!(plan.program, plan.argv[0]);
    }

    #[test]
    fn files_with_several_names_have_a_place_that_stays() {
        let dir = tempfile::tempdir().unwrap();
        let mut launcher = proot();
        if let ShellLauncher::Proot { rootfs, .. } = &mut launcher {
            *rootfs = dir.path().to_owned();
        }
        let chains = format!("PROOT_L2S_DIR={}/.l2s", dir.path().display());
        for _ in 0..2 {
            let plan = build_exec_plan(&launcher, &options(false)).expect("plan");
            assert!(text(&plan.envp).contains(&chains));
        }
        assert!(dir.path().join(".l2s").is_dir());
    }

    #[test]
    fn the_driver_of_the_chip_is_shown_in_the_guest() {
        let dir = tempfile::tempdir().unwrap();
        let (lib, ubuntu) = (dir.path().join("lib"), dir.path().join("ubuntu"));
        fs::create_dir_all(&lib).unwrap();
        fs::create_dir_all(ubuntu.join(SHARE)).unwrap();
        for name in ["libturnip.so", "libturnip_check.so"] {
            fs::write(lib.join(name), "x").unwrap();
        }
        let chip = dir.path().join("kgsl");
        assert!(chip_binds(&lib.join("libproot.so"), &ubuntu, &chip).is_empty());
        fs::write(&chip, "").unwrap();
        let binds = chip_binds(&lib.join("libproot.so"), &ubuntu, &chip);
        let driver = format!("{}/libturnip.so:/{SHARE}/libturnip.so", lib.display());
        assert_eq!((binds.len(), &binds[0]), (2, &driver));
        // Without the place in the guest there is nothing to show it in.
        assert!(chip_binds(&lib.join("libproot.so"), &lib, &chip).is_empty());
    }

    #[test]
    fn bundled_bob_is_shown_in_the_guest() {
        let dir = tempfile::tempdir().unwrap();
        let (lib, ubuntu) = (dir.path().join("lib"), dir.path().join("ubuntu"));
        fs::create_dir_all(&lib).unwrap();
        fs::create_dir_all(ubuntu.join(SHARE)).unwrap();
        assert!(bundled_binds(&lib.join("libproot.so"), &ubuntu).is_empty());
        fs::write(lib.join("libbob.so"), "x").unwrap();
        let binds = bundled_binds(&lib.join("libproot.so"), &ubuntu);
        let expected = format!("{}/libbob.so:/{SHARE}/libbob.so", lib.display());
        assert_eq!(binds, vec![expected]);
        assert!(ubuntu.join(SHARE).join("libbob.so").is_file());
        // Without the place in the guest there is nothing to show it in.
        assert!(bundled_binds(&lib.join("libproot.so"), &lib).is_empty());
    }

    #[test]
    fn a_folder_with_two_names_is_given_by_its_real_one() {
        let dir = tempfile::tempdir().unwrap();
        let real = dir.path().canonicalize().unwrap().join("data");
        fs::create_dir_all(real.join("ubuntu")).unwrap();
        let other = dir.path().join("user");
        std::os::unix::fs::symlink(&real, &other).unwrap();
        let mut launcher = proot();
        if let ShellLauncher::Proot { rootfs, .. } = &mut launcher {
            *rootfs = other.join("ubuntu");
        }
        let plan = build_exec_plan(&launcher, &options(false)).expect("plan");
        let (args, real) = (text(&plan.argv), real.join("ubuntu").display().to_string());
        let old_links = format!("{}/ubuntu/.l2s", other.display());
        let at = args.iter().position(|arg| *arg == real).unwrap();
        assert_eq!(args[at - 3..at], ["-b", &old_links, "-r"]);
        assert!(text(&plan.envp).contains(&format!("PROOT_L2S_DIR={real}/.l2s")));
    }

    #[test]
    fn the_faster_layer_gets_the_same_guest() {
        let mut opts = options(true);
        opts.workspace = Some(PathBuf::from("/data/workspace"));
        opts.exec = Some(GuestExec {
            script: "exec \"$@\"".to_owned(),
            args: vec!["claude".to_owned()],
        });
        let slow = build_exec_plan(&proot(), &opts).expect("proot plan");
        let fast = build_exec_plan(&proot().with_fast_layer(true), &opts).expect("vroot plan");
        assert_eq!(fast.program.to_str().unwrap(), "/vendor/lib/libvroot.so");
        // It has its own /dev and /proc, and what follows the rootfs is the same.
        let (slow_args, fast_args) = (text(&slow.argv), text(&fast.argv));
        assert!(!fast_args.iter().any(|arg| arg == "/dev" || arg == "/proc"));
        assert!(fast_args.iter().any(|arg| arg == "--strict-id0"));
        let guest = |args: &[String]| {
            let at = args.iter().position(|arg| arg == "/data/rootfs").unwrap();
            args[at..].to_vec()
        };
        assert_eq!(guest(&fast_args), guest(&slow_args));
        assert!(guest(&fast_args).contains(&"/data/workspace:/workspace".to_owned()));
        let env: Vec<_> = text(&slow.envp)
            .into_iter()
            .filter(|entry| !entry.starts_with("PROOT_"))
            .collect();
        assert_eq!(text(&fast.envp), env);
        assert_eq!(
            proot().with_fast_layer(true).with_fast_layer(false),
            proot()
        );
    }

    #[test]
    fn ubuntu_terminal_is_bash_login_shell_with_xdg_env() {
        let dir = tempfile::tempdir().unwrap();
        let bash = dir.path().join("usr/bin/bash");
        fs::create_dir_all(bash.parent().unwrap()).unwrap();
        make_exec(&bash);
        let launcher = ShellLauncher::Proot {
            proot: PathBuf::from("/vendor/lib/libproot.so"),
            loader: PathBuf::from("/vendor/lib/libproot_loader.so"),
            vroot: None,
            rootfs: dir.path().to_path_buf(),
            tmp_dir: PathBuf::from("/data/proot-tmp"),
        };
        let plan = build_exec_plan(&launcher, &options(false)).expect("plan");
        let argv = text(&plan.argv);
        assert_eq!(&argv[argv.len() - 3..], ["/bin/bash", "-l", "-i"]);
        let env = text(&plan.envp);
        assert!(env.iter().any(|v| v == "HOME=/root"));
        assert!(env.iter().any(|v| v == "XDG_CONFIG_HOME=/root/.config"));
        assert!(env.iter().any(|v| v == "XDG_DATA_HOME=/root/.local/share"));
        assert!(env.iter().any(|v| v == "XDG_CACHE_HOME=/root/.cache"));
    }

    #[test]
    fn exec_plan_passes_args_verbatim_and_prepends_local_bin() {
        let dir = tempfile::tempdir().unwrap();
        let bash = dir.path().join("usr/bin/bash");
        fs::create_dir_all(bash.parent().unwrap()).unwrap();
        make_exec(&bash);
        let launcher = ShellLauncher::Proot {
            proot: PathBuf::from("/vendor/lib/libproot.so"),
            loader: PathBuf::from("/vendor/lib/libproot_loader.so"),
            vroot: None,
            rootfs: dir.path().to_path_buf(),
            tmp_dir: PathBuf::from("/data/proot-tmp"),
        };
        let mut opts = options(false);
        opts.exec = Some(GuestExec {
            script: "exec \"$@\"".to_owned(),
            args: vec![
                "claude".to_owned(),
                "-p".to_owned(),
                "say $(hi) \"x\"".to_owned(),
            ],
        });
        let plan = build_exec_plan(&launcher, &opts).expect("plan");
        let argv = text(&plan.argv);
        assert!(!argv.iter().any(|arg| arg == "-l"));
        assert!(argv
            .windows(2)
            .any(|pair| pair[0] == "-c" && pair[1] == "exec \"$@\""));
        let mesa = argv.iter().position(|arg| arg == "mesa").expect("argv0");
        assert_eq!(&argv[mesa + 1..], ["claude", "-p", "say $(hi) \"x\""]);
        let env = text(&plan.envp);
        assert_eq!(
            env[0],
            concat!(
                "PATH=/root/.local/bin:/root/.cargo/bin:",
                "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin"
            )
        );
    }

    #[test]
    fn workspace_bind_and_guest_cwd_are_applied() {
        let mut opts = options(false);
        opts.workspace = Some(PathBuf::from("/data/workspace"));
        opts.guest_cwd = Some("/workspace/my-app".to_owned());
        let plan = build_exec_plan(&proot(), &opts).expect("plan");
        let argv = text(&plan.argv);
        assert!(argv.iter().any(|arg| arg == "/data/workspace:/workspace"));
        assert!(argv
            .windows(2)
            .any(|pair| pair[0] == "-w" && pair[1] == "/workspace/my-app"));
    }

    #[test]
    fn existing_project_dir_is_scoped_so_sibling_projects_stay_hidden() {
        let dir = tempfile::tempdir().unwrap();
        let proj = dir.path().join("my-app");
        fs::create_dir_all(&proj).unwrap();
        let mut opts = options(false);
        opts.workspace = Some(dir.path().to_path_buf());
        opts.guest_cwd = Some("/workspace/my-app".to_owned());
        let plan = build_exec_plan(&proot(), &opts).expect("scoped plan");
        let argv = text(&plan.argv);
        let expected = format!("{}:/workspace/my-app", proj.display());
        let whole = format!("{}:/workspace", dir.path().display());
        assert!(argv.iter().any(|arg| arg == &expected), "{argv:?}");
        assert!(!argv.iter().any(|arg| arg == &whole));
    }

    #[test]
    fn extra_env_is_appended_after_the_fixed_entries() {
        let mut opts = options(false);
        opts.extra_env = vec![
            ("GH_TOKEN".to_owned(), "test-token".to_owned()),
            ("GIT_TERMINAL_PROMPT".to_owned(), "0".to_owned()),
        ];
        let plan = build_exec_plan(&proot(), &opts).expect("plan");
        let env = text(&plan.envp);
        assert_eq!(env[env.len() - 2], "GH_TOKEN=test-token");
        assert_eq!(env[env.len() - 1], "GIT_TERMINAL_PROMPT=0");
        // The fixed entries keep their order ahead of the extras.
        assert!(env[0].starts_with("PATH="));
        assert!(env.iter().any(|v| v == "HOME=/root"));
    }

    #[test]
    fn extra_env_rejects_bad_keys_and_nul_values() {
        for extra in [
            vec![("lower_case".to_owned(), "x".to_owned())],
            vec![("HAS-DASH".to_owned(), "x".to_owned())],
            vec![("HAS SPACE".to_owned(), "x".to_owned())],
            vec![("".to_owned(), "x".to_owned())],
            vec![("GOOD_KEY".to_owned(), "bad\0value".to_owned())],
        ] {
            let mut opts = options(false);
            opts.extra_env = extra;
            let err = build_exec_plan(&proot(), &opts).expect_err("must reject");
            assert_eq!(err.kind(), ErrorKind::InvalidInput);
        }
    }

    #[test]
    fn extra_env_rejects_loader_keys_and_never_overrides_launcher_keys() {
        for key in [
            "LD_PRELOAD",
            "LD_AUDIT",
            "PROOT_LOADER",
            "PROOT_TMP_DIR",
            "PROOT_FOO",
        ] {
            let mut opts = options(false);
            opts.extra_env = vec![(key.to_owned(), "/tmp/evil.so".to_owned())];
            let err = build_exec_plan(&proot(), &opts).expect_err("must reject");
            assert_eq!(err.kind(), ErrorKind::InvalidInput, "{key}");
        }
        let mut opts = options(false);
        opts.extra_env = vec![
            ("HOME".to_owned(), "/evil".to_owned()),
            ("PATH".to_owned(), "/evil".to_owned()),
        ];
        let plan = build_exec_plan(&proot(), &opts).expect("plan");
        let env = text(&plan.envp);
        assert!(env.iter().any(|v| v == "HOME=/root"));
        assert!(!env.iter().any(|v| v.contains("/evil")));
    }

    #[test]
    fn reserved_env_keys_are_detected() {
        assert!(super::is_reserved_env_key("LD_PRELOAD"));
        assert!(super::is_reserved_env_key("PROOT_LOADER"));
        assert!(!super::is_reserved_env_key("API_TOKEN"));
    }

    #[test]
    fn no_seccomp_is_opt_in() {
        let plain = build_exec_plan(&proot(), &options(false)).expect("plain plan");
        let plain_env = text(&plain.envp);
        assert!(!plain_env.iter().any(|v| v.starts_with("PROOT_NO_SECCOMP")));

        let safe = build_exec_plan(&proot(), &options(true)).expect("no-seccomp plan");
        let safe_env = text(&safe.envp);
        assert!(safe_env.iter().any(|v| v == "PROOT_NO_SECCOMP=1"));
    }

    #[test]
    fn direct_plan_carries_program_args_and_terminal_env() {
        let launcher = ShellLauncher::Direct {
            program: PathBuf::from("/bin/sh"),
            args: vec!["-c".into(), "echo hi".into()],
        };
        let plan = build_exec_plan(&launcher, &options(false)).expect("direct plan");
        let expected_env = vec![
            "TERM=xterm-256color",
            "COLORTERM=truecolor",
            "HOME=/tmp",
            "PATH=/usr/bin:/bin",
        ];
        assert_eq!(text(&plan.argv), vec!["/bin/sh", "-c", "echo hi"]);
        assert_eq!(text(&plan.envp), expected_env);
    }

    #[test]
    fn interior_nul_is_rejected() {
        let launcher = ShellLauncher::Direct {
            program: PathBuf::from("/bin/sh"),
            args: vec!["bad\0arg".into()],
        };
        let err = build_exec_plan(&launcher, &options(false)).expect_err("NUL must fail");
        assert_eq!(err.kind(), ErrorKind::InvalidInput);

        let mut launcher = proot();
        if let ShellLauncher::Proot { rootfs, .. } = &mut launcher {
            *rootfs = PathBuf::from("/bad\0rootfs");
        }
        let err = build_exec_plan(&launcher, &options(false)).expect_err("NUL path must fail");
        assert_eq!(err.kind(), ErrorKind::InvalidInput);
    }

    #[test]
    fn preflight_names_a_missing_proot_binary() {
        let dir = tempfile::tempdir().unwrap();
        let launcher = ShellLauncher::Proot {
            proot: dir.path().join("libproot.so"),
            loader: dir.path().join("libproot_loader.so"),
            vroot: None,
            rootfs: dir.path().join("rootfs"),
            tmp_dir: dir.path().join("proot-tmp"),
        };
        let err = prepare_launch(&launcher).expect_err("proot must be present");
        assert!(err.starts_with("missing libproot.so"), "{err}");
    }

    #[test]
    fn preflight_rejects_a_non_executable_loader() {
        let dir = tempfile::tempdir().unwrap();
        let proot = dir.path().join("libproot.so");
        make_exec(&proot);
        let loader = dir.path().join("libproot_loader.so");
        fs::write(&loader, b"not executable").unwrap();
        let launcher = ShellLauncher::Proot {
            proot,
            loader,
            vroot: None,
            rootfs: dir.path().join("rootfs"),
            tmp_dir: dir.path().join("proot-tmp"),
        };
        let err = prepare_launch(&launcher).expect_err("loader must be executable");
        assert!(err.contains("not executable"), "{err}");
    }

    #[test]
    fn preflight_accepts_a_complete_fake_rootfs_and_creates_tmp_dir() {
        let dir = tempfile::tempdir().unwrap();
        let proot = dir.path().join("libproot.so");
        make_exec(&proot);
        let loader = dir.path().join("libproot_loader.so");
        make_exec(&loader);
        let rootfs = dir.path().join("rootfs");
        let bin = rootfs.join("bin");
        fs::create_dir_all(&bin).unwrap();
        make_exec(&bin.join("busybox"));
        std::os::unix::fs::symlink("/bin/busybox", bin.join("sh")).unwrap();
        let tmp_dir = dir.path().join("proot-tmp");
        let launcher = ShellLauncher::Proot {
            proot,
            loader,
            vroot: None,
            rootfs,
            tmp_dir: tmp_dir.clone(),
        };
        prepare_launch(&launcher).expect("complete fake tree");
        assert!(tmp_dir.is_dir());
    }

    fn direct_plan_with_env() -> super::ExecPlan {
        let launcher = ShellLauncher::Direct {
            program: PathBuf::from("/bin/sh"),
            args: Vec::new(),
        };
        let mut opts = options(false);
        opts.extra_env = vec![("MESA_TEST".to_owned(), "from-plan".to_owned())];
        build_exec_plan(&launcher, &opts).expect("direct plan")
    }

    #[test]
    fn into_std_command_applies_program_argv_envp_and_extra_args() {
        let plan = direct_plan_with_env();
        let mut command = plan.into_std_command(&["-c", "printf %s \"$MESA_TEST\""]);
        assert_eq!(command.get_program(), "/bin/sh");
        let args: Vec<String> = command
            .get_args()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect();
        assert_eq!(args, ["-c", "printf %s \"$MESA_TEST\""]);
        let env: std::collections::BTreeMap<String, String> = command
            .get_envs()
            .map(|(key, value)| {
                (
                    key.to_string_lossy().into_owned(),
                    value
                        .map(|value| value.to_string_lossy().into_owned())
                        .unwrap_or_default(),
                )
            })
            .collect();
        assert_eq!(env.get("MESA_TEST").map(String::as_str), Some("from-plan"));
        assert_eq!(env.get("PATH").map(String::as_str), Some("/usr/bin:/bin"));
        let output = command.output().expect("run");
        assert_eq!(String::from_utf8_lossy(&output.stdout), "from-plan");
    }

    #[tokio::test]
    async fn into_tokio_command_applies_program_argv_envp_and_extra_args() {
        let plan = direct_plan_with_env();
        let mut command = plan.into_tokio_command(&["-c", "printf %s \"$MESA_TEST\""]);
        assert_eq!(command.as_std().get_program(), "/bin/sh");
        let args: Vec<String> = command
            .as_std()
            .get_args()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect();
        assert_eq!(args, ["-c", "printf %s \"$MESA_TEST\""]);
        let env: std::collections::BTreeMap<String, String> = command
            .as_std()
            .get_envs()
            .map(|(key, value)| {
                (
                    key.to_string_lossy().into_owned(),
                    value
                        .map(|value| value.to_string_lossy().into_owned())
                        .unwrap_or_default(),
                )
            })
            .collect();
        assert_eq!(env.get("MESA_TEST").map(String::as_str), Some("from-plan"));
        let output = command.output().await.expect("run");
        assert_eq!(String::from_utf8_lossy(&output.stdout), "from-plan");
    }
}

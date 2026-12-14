//! Build the fully allocated exec plan consumed by `spawn` after `fork`.

use std::ffi::CString;
use std::fs;
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

/// PATH shared by every PRoot guest: the interactive Terminal tab, headless
/// chat runs and install/login probes must resolve CLIs identically.
const GUEST_PATH: &str = concat!(
    "PATH=/root/.local/bin:/root/.cargo/bin:",
    "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin"
);

/// Where the shell binary comes from: bundled PRoot guest, or a host shell.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ShellLauncher {
    Proot {
        proot: PathBuf,
        loader: PathBuf,
        rootfs: PathBuf,
        tmp_dir: PathBuf,
    },
    /// Host tests only; never used by the Android daemon.
    Direct { program: PathBuf, args: Vec<String> },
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
            rootfs,
            tmp_dir,
        } => {
            require_exec(proot, "libproot.so")?;
            require_exec(loader, "libproot_loader.so")?;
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
            rootfs,
            tmp_dir,
        } => build_proot_plan(
            proot,
            loader,
            rootfs,
            tmp_dir,
            o.no_seccomp,
            o.workspace.as_deref(),
            o.guest_cwd.as_deref(),
            o.exec.as_ref(),
            &o.extra_env,
        ),
        ShellLauncher::Direct { program, args } => build_direct_plan(program, args, &o.extra_env),
    }
}

#[allow(clippy::too_many_arguments)]
fn build_proot_plan(
    proot: &Path,
    loader: &Path,
    rootfs: &Path,
    tmp_dir: &Path,
    no_seccomp: bool,
    workspace: Option<&Path>,
    guest_cwd: Option<&str>,
    exec: Option<&GuestExec>,
    extra_env: &[(String, String)],
) -> io::Result<ExecPlan> {
    let mut argv = vec![
        c_path(proot)?,
        c_arg("--kill-on-exit")?,
        c_arg("--link2symlink")?,
        c_arg("-0")?,
        c_arg("-r")?,
        c_path(rootfs)?,
        c_arg("-w")?,
        c_arg(guest_cwd.unwrap_or("/"))?,
        c_arg("-b")?,
        c_arg("/dev")?,
        c_arg("-b")?,
        c_arg("/proc")?,
        c_arg("-b")?,
        c_arg("/sys")?,
    ];
    if let Some(host) = workspace {
        let bind = scoped_workspace_bind(host, guest_cwd);
        argv.push(c_arg("-b")?);
        argv.push(c_arg(&bind)?);
    }
    let ubuntu = executable(&rootfs.join("usr/bin/bash"));
    if ubuntu {
        crate::ubuntu::ensure_guest_network(rootfs);
    }
    argv.push(c_arg(if ubuntu { "/bin/bash" } else { "/bin/sh" })?);
    if let Some(program) = exec {
        argv.push(c_arg("-c")?);
        argv.push(c_arg(&program.script)?);
        argv.push(c_arg("mesa")?);
        for arg in &program.args {
            argv.push(c_arg(arg)?);
        }
    } else {
        argv.push(c_arg("-l")?);
    }
    let mut envp = vec![
        c_arg(GUEST_PATH)?,
        c_arg("HOME=/root")?,
        c_arg("XDG_CONFIG_HOME=/root/.config")?,
        c_arg("XDG_DATA_HOME=/root/.local/share")?,
        c_arg("XDG_CACHE_HOME=/root/.cache")?,
        c_arg("TERM=xterm-256color")?,
        c_arg("COLORTERM=truecolor")?,
        c_arg("LANG=C.UTF-8")?,
        c_path_env("PROOT_LOADER=", loader)?,
        c_path_env("PROOT_TMP_DIR=", tmp_dir)?,
    ];
    if ubuntu {
        envp.push(c_arg("TMPDIR=/tmp")?);
        envp.push(c_arg("DEBIAN_FRONTEND=noninteractive")?);
    }
    if no_seccomp {
        envp.push(c_arg("PROOT_NO_SECCOMP=1")?);
    }
    push_extra_env(&mut envp, extra_env)?;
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
/// Loader-control keys (`PROOT_*`, `LD_*` other than the trusted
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

/// Whether `key` controls the dynamic loader or PRoot itself (`LD_*`,
/// `PROOT_*`); such keys must never come from untrusted configuration.
pub fn is_reserved_env_key(key: &str) -> bool {
    key.starts_with("LD_") || key.starts_with("PROOT_")
}

/// Bind-mount only the active project folder (`/workspace/<project>`) or
/// isolated Draft UI folder (`/workspace/.mesa-drafts/<project>`) when
/// `guest_cwd` names one existing directory, so a chat cannot read or modify
/// sibling projects. Other hidden `.mesa-*` paths (Orchestrator worktrees)
/// keep the full `/workspace` mount so git worktree links resolve.
fn scoped_workspace_bind(host: &Path, guest_cwd: Option<&str>) -> String {
    if let Some(rel) = guest_cwd.and_then(|cwd| cwd.strip_prefix("/workspace/")) {
        let rel = rel.trim_matches('/');
        if let Some(draft) = rel.strip_prefix(".mesa-drafts/") {
            if !draft.is_empty() && !draft.contains('/') && !draft.starts_with('.') {
                let draft_dir = host.join(".mesa-drafts").join(draft);
                if draft_dir.is_dir() {
                    return format!("{}:/workspace/.mesa-drafts/{draft}", draft_dir.display());
                }
            }
        } else if !rel.is_empty() && !rel.contains('/') && !rel.starts_with('.') {
            let project_dir = host.join(rel);
            if project_dir.is_dir() {
                return format!("{}:/workspace/{rel}", project_dir.display());
            }
        }
    }
    format!("{}:/workspace", host.display())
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
        build_exec_plan, prepare_launch, scoped_workspace_bind, GuestExec, LaunchOptions,
        ShellLauncher,
    };

    #[test]
    fn scoped_workspace_bind_isolates_mesa_drafts() {
        let root = std::env::temp_dir().join(format!("mesa-draft-bind-{}", std::process::id()));
        let draft = root.join(".mesa-drafts").join("demo");
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&draft).unwrap();
        let bind = scoped_workspace_bind(&root, Some("/workspace/.mesa-drafts/demo"));
        assert_eq!(
            bind,
            format!("{}:/workspace/.mesa-drafts/demo", draft.display())
        );
        let _ = fs::remove_dir_all(&root);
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
            "-r",
            "/data/rootfs",
            "-w",
            "/",
            "-b",
            "/dev",
            "-b",
            "/proc",
            "-b",
            "/sys",
            "/bin/sh",
            "-l",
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
    fn ubuntu_terminal_is_bash_login_shell_with_xdg_env() {
        let dir = tempfile::tempdir().unwrap();
        let bash = dir.path().join("usr/bin/bash");
        fs::create_dir_all(bash.parent().unwrap()).unwrap();
        make_exec(&bash);
        let launcher = ShellLauncher::Proot {
            proot: PathBuf::from("/vendor/lib/libproot.so"),
            loader: PathBuf::from("/vendor/lib/libproot_loader.so"),
            rootfs: dir.path().to_path_buf(),
            tmp_dir: PathBuf::from("/data/proot-tmp"),
        };
        let plan = build_exec_plan(&launcher, &options(false)).expect("plan");
        let argv = text(&plan.argv);
        assert_eq!(&argv[argv.len() - 2..], ["/bin/bash", "-l"]);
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

//! Build the fully allocated exec plan consumed by `spawn` after `fork`.

use std::ffi::CString;
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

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

/// Startup knobs shared by both launcher variants.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LaunchOptions {
    pub no_seccomp: bool,
    pub cols: u16,
    pub rows: u16,
}

/// NUL-terminated program, argv and envp, all built before `fork()`.
#[derive(Debug)]
pub struct ExecPlan {
    pub program: CString,
    pub argv: Vec<CString>,
    pub envp: Vec<CString>,
}

/// Build the complete pre-fork exec plan, rejecting any interior NUL bytes.
pub fn build_exec_plan(l: &ShellLauncher, o: &LaunchOptions) -> io::Result<ExecPlan> {
    match l {
        ShellLauncher::Proot {
            proot,
            loader,
            rootfs,
            tmp_dir,
        } => build_proot_plan(proot, loader, rootfs, tmp_dir, o.no_seccomp),
        ShellLauncher::Direct { program, args } => build_direct_plan(program, args),
    }
}

fn build_proot_plan(
    proot: &Path,
    loader: &Path,
    rootfs: &Path,
    tmp_dir: &Path,
    no_seccomp: bool,
) -> io::Result<ExecPlan> {
    let argv = vec![
        c_path(proot)?,
        c_arg("--kill-on-exit")?,
        c_arg("--link2symlink")?,
        c_arg("-0")?,
        c_arg("-r")?,
        c_path(rootfs)?,
        c_arg("-w")?,
        c_arg("/")?,
        c_arg("-b")?,
        c_arg("/dev")?,
        c_arg("-b")?,
        c_arg("/proc")?,
        c_arg("-b")?,
        c_arg("/sys")?,
        c_arg("/bin/sh")?,
        c_arg("-l")?,
    ];
    let mut envp = vec![
        c_arg("PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin")?,
        c_arg("HOME=/root")?,
        c_arg("TERM=xterm-256color")?,
        c_arg("COLORTERM=truecolor")?,
        c_arg("LANG=C.UTF-8")?,
        c_path_env("PROOT_LOADER=", loader)?,
        c_path_env("PROOT_TMP_DIR=", tmp_dir)?,
    ];
    if no_seccomp {
        envp.push(c_arg("PROOT_NO_SECCOMP=1")?);
    }
    let program = argv[0].clone();
    Ok(ExecPlan {
        program,
        argv,
        envp,
    })
}

fn build_direct_plan(program: &Path, args: &[String]) -> io::Result<ExecPlan> {
    let mut argv = vec![c_path(program)?];
    for arg in args {
        argv.push(c_arg(arg)?);
    }
    let envp = vec![
        c_arg("TERM=xterm-256color")?,
        c_arg("COLORTERM=truecolor")?,
        c_arg("HOME=/tmp")?,
        c_arg("PATH=/usr/bin:/bin")?,
    ];
    let program = argv[0].clone();
    Ok(ExecPlan {
        program,
        argv,
        envp,
    })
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
    use std::io::ErrorKind;
    use std::path::PathBuf;

    use super::{build_exec_plan, LaunchOptions, ShellLauncher};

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
            "PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin",
            "HOME=/root",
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
}

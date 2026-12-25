# fastroot

[![Release](https://img.shields.io/github/v/release/spizganed/fastroot)](https://github.com/spizganed/fastroot/releases/latest)
[![License: Apache-2.0](https://img.shields.io/badge/license-Apache--2.0-blue)](LICENSE)
![Android arm64, no root](https://img.shields.io/badge/Android-arm64%2C%20no%20root-3ddc84)

**A fast proot for Android phones. Run Ubuntu, Debian, Arch or Fedora with no root.**

On Android, a Linux system lives in a normal app folder. Its programs look for `/usr`, `/etc` and `/bin`, not for that folder.
proot fixes this: it stops every system call with `ptrace` and changes the paths. That is slow when a program touches many files.
fastroot does the same job with no `ptrace`. It patches the system calls inside each program, so a call costs almost nothing.

| On a Nothing Phone (3a) | proot | fastroot | |
| --- | ---: | ---: | ---: |
| `find` over a big tree | 91.8 s | 1.1 s | **86x** |
| `rg` (search in code) | 3.0 s | 0.21 s | **15x** |
| `git checkout` | 1.5 s | 0.19 s | **8x** |
| `dpkg` (install packages) | 37.5 s | 6.5 s | **6x** |
| `npm ci` | 8.9 s | 3.4 s | **2.6x** |
| Compile C++ or Rust | 173 s, 83 s | 176 s, 79 s | 1x |

File work is where it wins. A compiler spends its time in the CPU, so it gains almost nothing. [All 28 tasks](bench/README.md)

**Three ways to use it:** [in Termux](#use-it-in-termux) with one command, [in your own Android app](docs/EMBED.md), or in [mtty](#use-it-in-mtty).

## Use it in Termux

fastroot works with [proot-distro](https://github.com/termux/proot-distro): your systems and their data stay as they are.

**Install**:

```sh
curl -fsSL https://raw.githubusercontent.com/spizganed/fastroot/main/termux/install.sh | sh
```

Then open a new shell and log in as before:

```sh
proot-distro login ubuntu
```

The script puts `libfastroot.so` and `fastroot-launch` in `$PREFIX/lib/fastroot` and `fastroot-proot` in `$PREFIX/bin`.
It sets `PD_PROOT_BIN` in `.bashrc`, `.zshrc` and fish, so proot-distro runs fastroot in place of proot. proot stays installed.

**Try it once, with no change to your shell:**

```sh
PD_PROOT_BIN=$PREFIX/bin/fastroot-proot proot-distro login ubuntu
```

**Remove it:** `sh install.sh --remove`. proot-distro then uses proot again.

**Limits:**
- An arm64 phone (aarch64) and a glibc system: Ubuntu, Debian, Arch or Fedora.
- Alpine (musl) has no glibc loader: it does not run. Log it in with `PD_PROOT_BIN=$PREFIX/bin/proot`.
- At most 48 binds. proot-distro passes about 30.

## Use it in your own app

Two files and one command line give your app a full Linux system: a code editor with real compilers, a terminal, a local server, a home for coding agents.
[docs/EMBED.md](docs/EMBED.md) explains each step and the traps, and [`example/`](example) is a small app that runs.

## Use it in mtty

The [mtty](https://github.com/spizganed/mtty) app uses fastroot as its only engine for the Linux system.
The app keeps fastroot in `packages/fastroot`.

## How it works

1. **The launcher** (`fastroot-launch`) maps the program and the loader of the Linux system (`ld.so`) into memory, as the kernel
   does, and jumps to the loader. Android does not let an app run a file from its data folder.
2. **The patch**: the launcher finds each system call in the loader and the program, and puts a jump to its own code there.
   Each library that the loader maps later gets the same patch. With `FR_KEXEC=0` (the old path) the launcher starts only the
   loader, and the shim (`libfastroot.so`) loads into each program and patches it.
3. **The hook** (`fr_hook`) changes the paths: `/usr/bin/git` becomes `<folder>/usr/bin/git`. It resolves links inside the folder
   and keeps `..` from leaving it.
4. **`execve`** of a new program goes through the launcher again, so the child is patched too.
5. It also fakes what an app cannot do: the root user, file owners (`chown`), hard links, `/proc` files, a network list, SysV shared memory.

The parts, the main flow and the reasons for each choice are in [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md).
What differs from real Linux, and how to find a gap, is in [docs/GAPS.md](docs/GAPS.md).

## Run it by hand

Set `FR_ROOT` (the folder of the system), `FR_SHIM` (the path of `libfastroot.so`) and `FR_LIBPATH` (the library folders of the system,
as real paths). Then run the loader of the system:

```sh
$FR_ROOT/usr/lib/aarch64-linux-gnu/ld-linux-aarch64.so.1 --library-path $FR_LIBPATH --preload $FR_SHIM $FR_ROOT/usr/bin/bash
```

Log variable (always cheap, mtty sets it):
- `FR_LOG=<file>`: one line for each call that the app filter blocked (ENOSYS) and each failed launch, at most 20 for each process: `<UTC time> E fastroot: <program> <pid> <text>`.

Debug variables:
- `FR_DEBUG=1`: patch counts and blocked calls.
- `FR_TRACE=<file>`: each hooked call and its result.
- `FR_ERRS=<file>`: each ENOSYS, EPERM and EACCES.
- `FR_TIME=1`: the patch time of each program.

## Build and test

- `make` builds `libfastroot.so` and `fastroot-launch` (on a PC it needs `aarch64-linux-gnu-gcc`; on an arm64 machine run `make CC=gcc`). `make debug` builds the probes in `debug/`. `make install-app` puts the libraries into the mtty app.
- `sh compat.sh` runs the checks inside a system under fastroot: files, links, sockets, git, compilers, agents, sudo.
  Each line says PASS, FAIL or SKIP. Run it after each change of the hook.
- `bench/` compares fastroot with proot ([bench/README.md](bench/README.md)).

## Not a sandbox

fastroot is not a security boundary. A program can make raw system calls that the shim does not see, and it runs as your app user with all its rights.
Use it to run your own tools, not to isolate code that you do not trust.
`FR_GUARD` keeps a program from changing your other folders by accident (`docs/ARCHITECTURE.md`). It is no protection against a program that wants to get out.
Report a security problem privately: see `SECURITY.md`.

## Help and bugs

Development happens in [github.com/spizganed/mtty](https://github.com/spizganed/mtty) under `packages/fastroot/`. The repo `fastroot` is a read-only mirror: open issues and pull requests at [mtty](https://github.com/spizganed/mtty/issues).
Tell me the phone, the Android version, the Linux system and the command, and if it works with proot. More: `CONTRIBUTING.md`.

## Contributing

Read `CONTRIBUTING.md` and `TESTING.md` first. The rules are strict, because one wrong line can break every program:
each pull request and issue names the AI model that wrote any part of it, and a risky change needs real tests on a real arm64 phone.
AI agents also read `AGENTS.md`.

## License

Apache-2.0 (`LICENSE`). A copy keeps the `NOTICE` file and the credit. A fork has its own name.
# Gaps

Differences between fastroot and real Linux. The goal is that fastroot covers every case, so proot can go. Write a new finding here, with the program that showed it.

## How to find gaps

- `FR_ERRS=<file>` (or `FR_ERRS=1` for stderr): one line for each call that gets ENOSYS, EPERM or EACCES: `E <program> <pid> <nr> <errno> <a0> <path>`. For `ioctl`, `a0` is the request. The hook then runs every call itself (not `clone`, `clone3`, `rt_sigreturn`, `exit`); a program with small stacks (Go, Bun) logs only the calls that fastroot hooks anyway. A call that the app filter kills (SIGSYS) is logged too.
- `python3 bench/errs.py <file>...`: counts the lines by call and error.
- `bench/suspects.py`: 72 probes of known suspects (`name: answer`). Run it under fastroot and under proot (`bench/run-in.sh`) and compare. Real Linux is the reference.
- `compat.sh`: 212 checks (`user-rights` only with `FR_DAC=1`). Add a check for each fixed gap.
- `bench/run-in.sh` takes `SHIM=` and `LAUNCH=`: test a new build with `adb run-as` and no app build.

Noise in a log: `set_robust_list` ENOSYS, `ioctl` 0x5413 and 0x802c542a EACCES on the stdin of `adb` (SELinux; ENOTTY in the app), `/proc/sys/vm/overcommit_memory` and the cgroup files (programs fall back).

## Open, in order

0. **16 KB pages** (not tested on such a phone): the page size comes from the kernel (`fr_pg`: AT_PAGESZ in the launcher, `sysconf` in the shim) and the libraries are linked with `max-page-size=16384`. A kernel with 16 KB pages also needs 16 KB aligned programs. Test on a 16 KB phone.
0b. **Orphans in `/.l2s`**: a sweep must find files that no link names. `ls /` does not list the store. Under fastroot `lstat` hides the links, so `find -type l` finds none: the scan needs a raw view of the file system.
1. **Old systems** (files 0600 from the old unpack): Settings, Linux systems, "Fix file modes" downloads the tarball again and gives each unchanged file its mode and owner (`Userland.fixModes`). A file that the tarball lacks gets a mode from its content (ELF library 0644, program 0755).
2. **Borrowed test suites**: the Python tests (`libpython3.14-testsuite`, 20 modules of the OS part) run in the Dev app (2026-11-16). 15 modules pass. `test_pathlib`, `test_shutil`, `test_tempfile`, `test_glob` and `test_stat` pass on both paths (2026-11-17). The rest: the gaps of item 4, `test_fileio` (it reads the calls with `strace`, which sees the calls of the hook), `test_socket` (interface names: Android refuses the netlink link dump; `sethostname` is a fake). Run a test with stdin from `/dev/null`: `timeout` puts it in a background group, and `stty` then stops it (SIGTTOU, as on Linux). LTP (2026-11-17, 198 tests of 43 path calls: open, stat, link, rename, chmod, chown, access, utime, truncate, mknod and others) runs in the Dev app; see `bench/ltp-paths.sh`. The fixed old bugs are in the list below (checks `ltp-owner-modes`, `ltp-chown-chmod`). After the fixes of 2026-11-17: 19 of 198 tests have a TFAIL on both paths, all limits of Android (see that list): a read-only mount, a device node, ETXTBSY. Run on 2026-11-17 (kexec path, Dev app): GNU coreutils 9.7 (built from source, `make check` as root; 658 tests): 470 pass, 179 skip, 9 fail. git 2.53 (the full suite, 1027 scripts, 32279 tests): 841 tests failed in 77 scripts; all 77 scripts pass after the fixes. Node 22.22.1 (the node of apt; `test/parallel` of fs, child-process, process, os, net, dgram, pipe, worker, cluster: 999 tests): 1 fails (`test-process-versions`: the dfsg build of Ubuntu has other library versions). The coreutils tests that still fail: `env-null`, `env-S`, `printenv` (the `FR_` variables, see Limits), `cp/sparse` and `du/threshold` (f2fs), `du/bind-mount-dir-cycle` (a mount), `ls/stat-free-symlinks` (it counts calls with `strace`), `chroot-credentials` and `df/skip-rootfs` (fixed after that run; the single tests pass or skip as on Linux).
3. **Other systems**: Arch next (glibc), then musl (Alpine): its loader must be patched at each `mmap` of a text.
3b. **The loader in the launcher** (audit step 4, kexec, the default; `FR_KEXEC=0` gives the old path): tested in the Dev app with `FR_VIA` (`compat.sh` and the real work pass on both paths; a program start is as fast). It takes effect when the app ships the new launcher. Not tested: the first process of the app through the new launcher (the Dev app has the old one), and a soak test of days. gdb (fixed 2026-11-17, checks `gdb-break`, `gdb-crash`, `proc-auxv-other`): `break`, `run`, `bt`, `next`, `step`, `finish`, `continue` and a crash backtrace work on both paths, as on Linux; `/proc/<pid>/auxv` of another process shows the auxv of its program (`gdb -p`). The backtrace of a thread that waits in a system call or in the hook reaches `main` (`gdb -p`, `catch syscall`; checks `gdb-attach`, `gdb-attach-hook`, `gdb-catch-syscall`). Frame 0 is then the code of fastroot (`?? ()`), one frame more than on Linux. In the hook on the kexec path, x19 to x28 of the frames above are those of the hook (gdb shows a wrong value for a variable that the program keeps there). A traced exec (`PTRACE_O_TRACEEXEC`: gdb follow-exec, `strace -f`; fixed 2026-11-17, checks `gdb-follow-exec`, `strace-exec`) gives its exec event after the launcher mapped the program (`trace_exec`). What stays different from Linux: strace shows the `execve` of the launcher with its arguments (the kernel runs that call; the tracer reads its registers), and every call of the hook with its phone path. On the old path strace also does not show the calls of the loader (they run before the shim marks the map). `waitid` gives the exec event at once (only `wait4` is hooked; gdb and strace use `wait4`). A tracer that does not run under fastroot gets the exec event at once. On the old path, gdb shows the libraries with their phone paths (the loader opens them through `--library-path`).
4. **Small**: a new `chroot` lists the top folders of the binds (Termux: `/apex`, `/odm`), which Linux does not (check `chroot-store-hidden` in Termux, 2026-12-25); `ld.so /usr/bin/prog` gives AT_EXECFN as the launcher path (Linux: the loader path; uutils refuses on both, only the name differs); `status` of another process shows the real ids; `stat` in a folder of another process sees a change of rights only at the next folder (the walk cache); the root override reaches a name in a folder with mode 0 only when that folder holds the name (not deeper); `/proc/self/root` works in an absolute path only (`cd /proc/self; ls root/` is the root of the phone: EACCES), and not for another process; an `lstat` or an `open` with O_NOFOLLOW in the moment of the first `ln` of a file can see the link on disk.
6. (Fixed by the store `/.l2s`: `ls -la NAME` after the first name of a hard link is gone works; check `hardlink-first-gone`.)
7. **A folder that moves to another depth** keeps the old text in the links inside it. A link to the store works at any depth (`l2s_store`), also for `execve` (check `hardlink-exec-moved`). A hidden file next to its first name (a bind, as proot) is still found only by the text: a move of a second name to another depth breaks it.
8. **Two signals on a `sigaltstack`**: the handler of the first signal is in a hooked call (on the hook stack) when the second signal comes. The kernel sees an `sp` outside the sigaltstack and starts the second handler at its top, over the frames of the first. A program with nested SA_ONSTACK handlers that make path calls can crash.
9. **`siglongjmp` with `_FORTIFY_SOURCE` from a handler with no SA_ONSTACK**: when the signal interrupts a hooked call of a thread, the handler runs on the hook stack. If that lies above the stack of the thread, `____longjmp_chk` ends the program ("longjmp causes uninitialized stack frame").
10. **`pthread_cancel` in the short time between the cancel check of glibc and the `svc`**: the signal comes before the call waits, so it does not end the call. Linux has no such window (the pc range of `__syscall_cancel_arch`).

## Limits of Android (no fix possible, or a fake only)

- The app seccomp filter kills `chroot` (fastroot emulates it), `set_robust_list`, `rseq`, `vhangup`, `lookup_dcookie` and `nfsservctl` (`debug/seccomp.c` finds them). fastroot answers ENOSYS. Robust mutexes are not cleaned up when a thread dies. `accept` gets ENOSYS: fastroot uses `accept4`.
- SELinux: no `io_uring` (Node falls back), `perf_event_open`, `bpf`, `userfaultfd`, raw and packet sockets, NETLINK other than the fake route socket, other uids in `/proc/<pid>`, `security.*` xattr writes.
- A memfd cannot be opened again through `/proc/self/fd`, so the exec of a memfd fails (EACCES). Firefox needs `MOZ_SHM_NO_SEALS=1`.
- No user namespaces (`unshare` EINVAL), no mounts. `ptrace` works.
- Fake root: `/proc/self/status` shows the real uid.
- No device nodes: the app has no `CAP_MKNOD`, so `mknod` of a device by the fake root gives an empty file with `st_rdev` 0 (LTP `statx01`: 2 checks).
- No mounts, so no read-only file system (LTP: the EROFS, EXDEV and EBUSY cases need a mount of a read-only file system or a loop device: `creat06`, `link08`, `unlink10`, `mkdir03`, `mkdirat02`, `rmdir02`, `chmod06`, `fchmod06`, `chown04`, `fchown04`, `fchownat03`, `lchown02`, `access04`, `utime06`, `utimes01`, `mknod07`, and the TBROK of `tst_device`). The app has no `CAP_SYS_ADMIN`: `unshare -m` gives EPERM, and fastroot answers `mount` of the fake root with 0 and no change (the test then finds no read-only file system).
- f2fs (the data partition of this phone): a folder has the size 3452, not 4096 (coreutils `du/threshold`), and `fallocate` PUNCH_HOLE of a whole file keeps 8 blocks (coreutils `cp/sparse`; cp makes the calls with no change by the hook).
- **The guard (`FR_GUARD`) stops accidents, not a program that wants to get out.** What still changes a protected file:
  - a system call that the scan does not patch (a call number from a register, code made at run time);
  - an fd that was open to write before, also one that another process sends over a socket, and a shared mapping of it;
  - a file with a hard link, through an fd (`/proc/self/fd/N`, `fchmod` of an fd that is open to read): the fd shows the store `/.l2s`, not the name. By its names it is protected. The same for a direct path into `/.l2s`;
  - `ptrace` or a write to the memory of a process with no guard;
  - a program that someone else starts: a service, mttyd, `mtty-run`, `adb`, a daemon that was there before (`tmux`, a language server). It has no guard.
- The `FR_` variables are in the environment of each program (`env`, `printenv`; `env -i` gets them again from `do_execve`). They carry the state of fastroot through `execve`. To hide them, the launcher and the shim must take them out of the stack before `main`, and a script that reads `FR_DAC` (compat.sh) would lose it: not done (coreutils `env-null`, `env-S`, `printenv`).
- ETXTBSY for a running program: fastroot runs the program through the launcher, so the kernel does not know which file runs (LTP `creat07`). Linux gives ETXTBSY only for the file of an `execve`.

## Behaviors that close a gap

Each line is how fastroot works now. Do not undo it.
- **Process name**: `execve` passes `FR_COMM`; the launcher sets it with `PR_SET_NAME` (else every process is `libfastroot-lau`). `/proc/<pid>/cmdline` opens as a memfd with `argv0 args` (check `proc-cmdline`).
- **Unix socket paths** over 108 bytes: bind and connect name the folder by an `O_PATH` fd (`/proc/self/fd/N/name`). `getsockname` and `getpeername` show the path without the root (table of 32 sockets). `sendto` and `sendmsg` translate like `connect`.
- `execveat`, `fexecve` and `fchmodat2` (kernel 6.6+; this phone has 6.1) are translated like `execve` and `fchmodat`. The path calls of newer kernels (`fanotify_mark`, `name_to_handle_at`, `open_tree`, `getxattrat`, `file_getattr`) are translated.
- `mknod` of a device node gives an empty file (as proot `-0`). `FICLONE` gives EOPNOTSUPP. Netlink audit gives EPROTONOSUPPORT (else libaudit stops `useradd` and `su`).
- **SysV IPC** (`sysv.c`): shared memory, semaphores and queues in files of `/dev/shm/.fr-sysv`; `SEM_UNDO` is undone at `exit_group` (not after a kill or exec), and SETVAL and SETALL drop it for all processes, as on Linux; a removed segment that a killed process left behind goes when the next object is made; `/proc/sysvipc/*` lists the objects. Test: `bench/sysv-test.py` (34 tests). The header lock holds the pid of its owner: a waiter takes the lock of a dead owner after 1 s. `IPC_STAT`, `IPC_RMID`, the last detach of a removed segment and `/proc/sysvipc/shm` count `nattch` from the mappings of the segment file in `/proc/<pid>/maps` (offset one page, the same inode): a fork child counts, exec and a kill drop the attach, as on Linux (checks `sysv-killed`, `sysv-fork-exec`). Without it: the pids in the header only. The pids stay the fallback when `/proc` cannot be read. `stat` and `access` of `/proc/sysvipc/*` work (check `sysvipc-cat`). Not done: `MSG_COPY`.
- **`link` of a symbolic link** with no follow (checks `hardlink-symlink`, `hardlink-symlink-rel`): a second name of the same inode, as on Linux. The symbolic link moves to the store; its count is in `<hidden>.n`; a walk follows its text from the folder of the name. Python `test_posix` `test_link_follow_symlinks` passes. Without it: a second symbolic link with the same text.
- **The first `ln` of a file** (check `hardlink-first-reader`; `l2s_swap`): the link is made at the name in the store, then RENAME_EXCHANGE swaps it with the file. The name always exists. Without it: 1 open of 5 to 20 gets ENOENT in a loop, and a kill leaves the file only in the store.
- **Hard link count**: `st_nlink` comes from the xattr `user.fr.nlink` (shadow-utils needs 2). `getdents64` shows a link as `DT_REG`, `fstat` and `statx` on an fd show the count (also on an `O_PATH` fd of a hard-linked symbolic link: its real path names the hidden link; check `hardlink-symlink-fstat`), a rename lowers the count of the name it replaces, a rename of one name over another name of the same file does nothing (check `hardlink-rename-same`), a copy of the xattr by `cp -a` does not count (check `hardlink-copy-count`), `linkat` asks again under the store lock when another process moves the file to the store, and `ls /` hides `/.l2s`.
- **Ids and root belong to a process** (checks `vfork-ids`, `ids-root-processes`): a vfork child that calls `setuid` or `chroot` gets a record of its own (`idrec`, `rootrec`), so the parent and its threads keep theirs. A fork child takes the globals (`owns`), so its own children keep its ids. `shares` tells the two apart: it reads one word through `process_vm_readv`. Without it: a grandchild of a process that dropped root is root again, and Go `SysProcAttr.Chroot` changes the root of the parent. At most 4 vfork children of one process can be between `chroot` and `execve` (the next one gets ENOMEM). The id calls follow the kernel rules (EPERM without the fake capability, saved id). `mount`, `umount2`, `sethostname` answer 0 for root; `setfsuid` returns the old id.
- **Bind folders and the way back**: `strip_root` also maps a bind folder to its virtual name (`getcwd`, `readlink`, socket names of `accept` and `recvfrom`). The app gives canonical host paths (`/data/data/...`) in `FR_BINDS`: fastroot compares strings.
- **`/proc` and `/dev`**: `/proc/self/exe` opens the program file, `readlink /proc/<pid>/exe` of another process reads its `FR_EXE`, `mounts` and `mountinfo` are a small virtual table (also through `/etc/mtab` and by a relative path such as `self/status`; check `proc-relative`), `ls /dev` lists the device nodes that work.
- **`execve` tests**: ENOEXEC for a file that is no script and no aarch64 ELF. `LD_LIBRARY_PATH` and `LD_PRELOAD` are translated into `--library-path` and `--preload`; the program keeps its variables (they travel as `FR_LD_*`, the shim moves the pointers back in the environment array).
- **Path rules**: a trailing slash needs a folder (`open` of `name/` checks the name first: O_CREAT of a missing name gives EISDIR and makes no file, O_TRUNC of `file/` gives ENOTDIR and keeps the data; check `trailing-slash-open`), a `..` needs an existing folder, `openat2` is translated unless BENEATH or IN_ROOT, and on a kernel before 5.6 (ENOSYS, no fallback in GNU tar) fastroot opens the name itself and checks that it stays inside (`open_beneath`, check `openat2-beneath`; a `..` in the middle that goes out and back in is allowed there), a name that is a hard link opens under BENEATH and IN_ROOT too (`open2_l2s`), and NO_XDEV starts from the folder of the root (check `openat2-hardlink`). The rules of `openat` hold for `openat2` (check `openat2-rules`): the made files of `/proc`, the root override, the rights of a fake user, the owner of a new file. "link/" in `rmdir`, `rename` and `mkdir` is the link (check `link-slash`); AT_FDCWD as a 32-bit value is made a long in one place.
- **Resources**: the `execve` work area and the hook stacks of a finished spawn are reused (no growth per spawn).
- **Fake ids** pass through `execve` in `FR_IDS`, with the supplementary groups (`setgroups` is kept; PostgreSQL needs `ssl-cert`).
- **Stored owners**: the xattr `user.fr.owner`, set by `chown` and by a new file of a fake user other than root. A file with a stored owner has the shared app group as real group, so `stat` reads the xattr only for those files (a `getxattr` on every `stat` costs +20 to +50 % on `find` and `du`). A file with mode 0 gets the owner bits for a moment: a user xattr needs read and write rights.
- **Root override**: `openat`, `mkdirat`, `mknodat`, `unlinkat`, `symlinkat` and `renameat` run again with the owner bits they need (fake root writes where mode 0444 or 0555 says no). `access` of root says yes for W_OK on mode 0444. The same for `truncate`, `chdir`, `readlink`, `statfs`, the xattr calls by path or fd, and for a folder of mode 0555 that moves to another folder (check `root-more-calls`; the Go module cache).
- **Rights of fake users** (`dac` in `translate.c`, `FR_DAC=1`): fastroot checks the mode bits as Linux does (x on each folder, r and w at open, w and x on the folder for a new or removed name, sticky bit, owner for chmod, chown and utimes, `access` with the real ids, x at `execve`, x on the folders of a `stat` path with a one-entry cache for the uid; check `user-walk-cache`). Root never comes there. A bind to a phone folder and a socket, FIFO or device go to the kernel. Cost: `find` +45 %, `du` +12 to +26 % as `nobody`.
  Set `FR_DAC=1` only for a system whose unpack kept the modes (the old unpack made each file without x 0600, so a fake user read nothing). The app sets it when `/var/lib/fastroot/modes-kept` exists.
- **The root override for `opendir`**: `openat` of the fake root of a name in a folder with mode 0 runs again with x on the folder and the bits on the file; the file goes back first (check `root-mode0-opendir`). Without it: EACCES; the cleanup of Python regrtest stops `test_pathlib` before its first test.
- **The owner of a symbolic link, a FIFO or a socket** (checks `symlink-owner`, `symlink-owner-user`, `symlink-owner-opath`, `fifo-owner`): `lchown` keeps it in `/.l2s/own.<inode>`, and the name gets the mark group. A link of a fake user belongs to that user; a fake user may not `lchown` a link of root (check `user-chown-foreign`). Without it: each one belongs to root (Python `test_pathlib`: 6 tests; LTP `lchown02`).
- **A new name in a setgid folder** gets the group of the folder (check `setgid-dir-group`; `new_owner`). Without it: root, or the group of the fake user (LTP: 8 tests).
- **`execve` of a bare name** (a relative path: the file in the working folder) works on the old path (check `exec-bare-name`): the loader gets "./name". Without it: the loader searches the name as a library (LTP `creat07`).
- **A new hard link after a name is gone** (check `hardlink-relink`): the count goes from 1 to 2. Without it: it stays 1, and `rm` of the new name deletes the file (data loss: `ln a b; rm b; ln a c; rm c` loses `a`; LTP `linkat01`).
- **A hard link of a name that is a hard link already** (check `hardlink-move-rmdir`): the new name gets a plain relative path to the hidden file. Without it: the text runs through the folder of the old name (`../../q/d/../../../../.l2s/x`), so `rmdir` of that folder cuts the new name from its file (data loss: git `receive-pack` moves the objects out of its quarantine folder this way; git tests t5516, t5547 and about 800 more).
- **The link count of a read-only file** (check `hardlink-ro`): the count xattr needs w on the file, so the hook lends u+w for the write. Without it: a file of mode 0444 (git objects) keeps no count, `st_nlink` stays 1, and the hidden file stays in `/.l2s` after the last name.
- **A move of a folder with hard links to another depth** (check `hardlink-move-deeper`): a text that ends in `.l2s/.l2s.i<inode>` names a file of the store, so the hook goes to `/.l2s/<name>` at any depth. Without it: the relative text only; `mv .git sub/` cuts each hard link in it from its file (git t2050).
- **The lock of the hard link count and signals** (checks `hardlink-lock-signal`, `hardlink-handler`, `hardlink-flock`): each count changes under the store lock with the signals blocked, and never goes down with no lock. A handler that calls `link` or `unlink` does not wait for its own thread, and a `flock` of the program on the file does not matter. Without it: the count is too low, and the file goes while names are left (data loss).
- **`rename` over a hard link** (check `hardlink-rename-reader`): the name always exists for a reader. Without it: about 1 open of 4 gets ENOENT in a loop.
- **The hook stacks and signals** (checks `hook-stack-spin`, `hook-stack-jump`, `hook-stack-dead`): the stub leaves the hook stack before it gives it back; levels lost by `siglongjmp`, by `pthread_exit` in a handler or by the `execve` of a vfork child come back. Without it: SIGSEGV in a program with two timer signals, a hang after 3 jumps, and hung threads after some thousand spawns.
- **`pthread_cancel` of a thread that waits in `read`, `recv` or `recvmsg`** (check `cancel-blocked`) wakes it. Without it: `pthread_join` waits for ever.
- **`execve` of a file with no x bit, or of a folder** (check `exec-no-x`): EACCES, also for root, as the kernel does. Without it: the launcher runs a file of mode 0644 (git t0061).
- **`open` with O_CREAT|O_EXCL of a symbolic link** (check `open-excl-link`): EEXIST, and the target stays missing, as on Linux. Without it: the walk follows the link and makes the target (git `apply --reject` writes through a `.rej` link: t4115).
- **Fake capabilities** (checks `setpriv-ids`, `setres-order`, `setres-keepcaps`): the right to call `setuid`, `setgid`, `setgroups` and their kin is CAP_SETUID or CAP_SETGID in a fake effective set, not the effective uid 0. A program that starts as root has all of them, any other starts with none. The setuid family changes the sets as the kernel does (`cap_emulate_setxuid`: KEEPCAPS keeps the permitted set; the effective set goes when the euid leaves 0), and `capset` accepts only a subset of the permitted set. Without it: euid 0 means both rights, so `setpriv --reuid U --regid G --clear-groups` (uid first, with KEEPCAPS, then `capset`) gets EPERM from `setresgid`, and `setgroups` after a drop of root succeeds. Only the two rights use the sets; other root checks (DAC, mount) still use the uid 0.
- **The supplementary groups of root** (check `groups-root`): [0] at the start, as initgroups gives a root login; `setgid` keeps them, and an empty list goes through `execve`. Without it: no group (coreutils `chroot-credentials`: `chroot --userspec=:G` loses group 0).
- **The uname files of `/proc/sys/kernel`** (check `proc-sys-uname`): `hostname`, `domainname`, `osrelease`, `ostype` and `version` give the field of `uname` and a new line. SELinux refuses them to an app. Without it: EACCES (Node `test-fs-read-file-sync-hostname`, 3 tests). Other files of `/proc/sys/kernel` (`pid_max`, `threads-max`) still give EACCES.
- **The root line of `/proc/mounts`** (check `mounts-root-type`): `/dev/root` with the type of the file system of the root (`statfs`: f2fs on this phone), as on Linux. Without it: `rootfs rootfs`; `df` leaves such a line out (coreutils `df/skip-rootfs`).
- **`faccessat2` of an fd with AT_EMPTY_PATH** (check `access-empty-path`): the file of the fd, as on Linux. Without it: ENOENT (`systemd-analyze verify`: "Command ... is not executable"; git t7900).
- **A last slash** (check `stat-slash`): `stat link/` of a link to a file gives ENOTDIR. Without it: the walk follows the link and drops the slash (`statx` only; coreutils `stat-slash`, and the gnulib probe "chown honors trailing slash").
- **`chown` with the same ids changes `st_ctime`** (check `chown-ctime`). Without it: no change. The gnulib `configure` then set CHOWN_CHANGE_TIME_BUG, and its `lchown` called `lchmod`: `cp -p` of a symbolic link failed with EOPNOTSUPP (coreutils `preserve-slink-time`, `attr-existing`).
- **A relative path of a fake user** (check `user-cwd-relative`): x on the working folder and the folders after it, not above it; also for a new name (`open` with O_CREAT). Without it: each folder from the root (`cd /root/x; runuser -u nobody -- cat f` gives EACCES; coreutils tests that run `chroot --user`).
- **The rules of Linux for a fake user** (checks `user-chmod-sgid`, `user-chown-foreign`): `chmod` by a user not in the group of the file drops S_ISGID; `chown` of a file of the phone (`/dev/null`) gives EPERM. Without it: S_ISGID stays, and the chown gives 0 (LTP `chmod05`, `fchmod05`, `fchownat03`).
- **A fake user may not make a device** (`mknod`: EPERM; only the fake root gets an empty file) and may not open a file of another user with `O_NOATIME` (EPERM; check `user-mknod-noatime`). Without it: an empty file, and 0 (LTP `mknod07`, `open02`).
- **The root line of `/proc/self/mountinfo`** has the real mount id and device of the root (check `mountinfo-root`). `findmnt -T /tmp` finds `/`. Without it: id 1 and `0:1`, which no file has (LTP `statx01`).
- **Bad arguments** give the error of the kernel (check `errno-args`): a bad mode or flag of `faccessat2` and `fchownat` is EINVAL; `rmdir` of `d/.` is EINVAL; a file fd as the folder of a relative path is ENOTDIR; a bad `readlink` buffer is EFAULT; a path with no NUL in 4096 bytes is ENAMETOOLONG. Without it: EACCES or 0, ENOTEMPTY, SIGSEGV in the hook (LTP `access04`, `faccessat202`, `rmdir02`, `readlink03`, `mknod06`).
- **The root override for `stat`**: `stat` and `statx` of the fake root that get EACCES run again with x on the folder of the name, then the mode goes back (check `root-mode0-dir`). Without it: EACCES in a folder with mode 0 (Python `test_pathlib` `test_glob_inaccessible`).
- **Owner rules from LTP**: `stat` of a file with no read for the owner lends read for the `getxattr` (a 0222 file showed root); a new file or folder of a fake user with no read or write for the owner gets its owner (a folder 0400 of nobody stayed root's); `chown` of a fake user checks x on the folders of the path first (EACCES before EPERM); `chown` clears S_ISUID, and S_ISGID when the group has x, also for root; a file in the middle of a path gives ENOTDIR to a fake user (was EACCES); root `chmod`, `utimensat` and `access` of a name in a folder with no x work, and `unlinkat(dirfd, name)` in a folder with no x (the override names the folder by `/proc/self/fd/N`: a lookup of "." needs x) (not for `dir/.` and `dir/..`).
- **O_DIRECTORY is 040000 on aarch64.** Without it: 0x10000 in three places, which is O_DIRECT (`/proc` refuses it with EINVAL).
- **Fake root capabilities**: `capget` shows all; `capset` and `prctl` (KEEPCAPS, CAPBSET_DROP, SECUREBITS, CAP_AMBIENT) succeed.
- **gdb** (checks `gdb-break`, `gdb-crash`, `proc-auxv-other`): `do_execve` blocks SIGTRAP for the exec (`FR_TRAP=1`), and the launcher (or the shim on the old path) unblocks it after the program is mapped: gdb gets the exec stop then. `/proc/<pid>/auxv` of another process is the auxv of its program (`fr_auxv`, read with `/proc/<pid>/mem`). Without it: a breakpoint in the program never hits. A missing gdb auto-load script opens as `gdb/fastroot-gdb.py`, an unwinder for the frames of `stub.S`. Without it: `gdb -p` shows no frames above the stub.
- **`/proc`**: `maps` without the root prefix, `environ` without the `FR_` variables, `status` with the fake ids and groups, `auxv` with `AT_EXECFN` as the path in the root (set by the launcher and again by the shim after glibc's loader; uutils coreutils 0.7 of Ubuntu 26.04 needs it). A fake `/proc` file can be fd 0 (check `proc-fake-fd0`). Without it: 0 means "no fake file", so the memfd stays open on fd 0 when stdin is closed and the real file opens too.
- **`chroot`**: a new root for the process and its programs (`FR_ROOT`, `FR_LIBPATH` from the new root). The listing of the new root hides its store (check `chroot-store-hidden`).
- **`/proc/self/root`** is the root of the Linux system (check `proc-self-root`). Without it: the root of the phone.
- **Program headers at any place of the file** (checks `phdr-far`, `phdr-far-static`): the launcher and `execve` read the table from its offset, up to 64 KB of it.
- **A closed netlink socket** (check `netlink-threads`): `write` leaves the hook again (0.3 us for each write). The hook works with a copy of the table entry. Without it: a thread of 8 that call `getifaddrs` waits for ever.
- **`..` and links at pass-through folders and binds**: `resolve` walks the path part by part. At `/proc`, `/dev`, `/sys` or a bind (also through a link or `..`), it folds the rest of the path and goes to the real folder or back into the root. A relative path with `..` there starts from the virtual folder.
- **The SIGSYS handler of the program** (check `sigsys-chain`): `rt_sigaction(SIGSYS)` keeps the action of the program in `prog_sys`, and the handler of fastroot stays installed. A trap with filter data 0 (the app filter) gets ENOSYS. A trap with other data (the filter of the program: Chromium and Firefox sandboxes) goes to the handler of the program, with the registers of the program. When the hook made the trapped call itself, the stub makes the call again with the registers of the program. Limit: a path call that the hook answers with no kernel call of the same number (a missing path, `access` of root, a fake `/proc` file) does not reach the filter of the program. After `execve` the new image does not know the old filter (only a trap shows it).
- **The hook stack**: each thread runs the hook on a stack of its own (`fr_switch`; check `altstack-hook`). The hook needs about 17 KB; a path call in a handler on a 16 KB `sigaltstack` died with SIGSEGV. Cost: one `gettid` for each hooked call (a loop of 50000 `stat` +5 %; program starts the same). Off with `FR_ERRS` (`FR_SWITCH=1` keeps it). More than 2048 threads: the hook runs on the stack of the caller (check `threads-2100`). Without it: `exit_group(127)`.
- **`fchownat(fd, "", AT_EMPTY_PATH)` on an O_PATH fd** works through `/proc/self/fd/N` (check `chown-opath`). Without it: EBADF.
- **A tty `ioctl` on a file, a pipe or a socket** gives ENOTTY (check `tty-ioctl-file`). Without it: EACCES of SELinux; Python `get_terminal_size` raises PermissionError.
- **`chown` of a device, a FIFO or a socket** (check `chown-special`) succeeds and stores nothing: the kernel gives no user xattr on such a file (EPERM). `stat` then shows root as the owner. Without it: EPERM; `sudo` with `use_pty` says "unable to allocate pty: Operation not permitted" in every terminal (it chowns the new pty to root:tty).
- **`chmod` of a pty slave** (devpts, majors 136 to 143; checks `pty-pair`, `sshd-pty`) gives 0 to the fake root, and the mode stays 0600. The kernel refuses it: SELinux gives the app no setattr on its pty. `fchmod` and `fchmodat` fail with EACCES on the slave and on the master, by path and through `/proc/self/fd`, also to the same mode; `utimensat` with set times fails too; `fchmodat2` is not in kernel 6.1. Without it: `sshd` stops at `chmod(/dev/pts/N, 0620)`, so `ssh -t` to an sshd in the system closes at once. A fake user other than root still gets EACCES (`mesg y` fails), and `mesg` reads the old mode.
- **`sudo`, `su -`, `script`, `tmux` and `ssh -t` in a terminal** work (checks `sudo`, `sudo-pty`, `script-c`, `sshd-pty`). `sudo` keeps `use_pty`: no `Defaults !use_pty` is needed.
- **`SCM_CREDENTIALS` over a unix socket** (checks `scm-credentials`, `so-peercred`): on `sendmsg` the fake uid 0 is not the real uid of the app, so the kernel refuses the message (EPERM); the hook sends the real pid, uid and gid (`cred_fix`). On `recvmsg` and `getsockopt SO_PEERCRED` the hook shows the fake ids of the peer (`fake_owner`). Without it: GDBus gets EPERM ("Error sending credentials"); `xfconf` fails, so `xfwm4` and `xfce4-panel` end and the XFCE desktop stays black (audit T-35). Verified: `xfconf-query -l` lists the channels under both paths; before, it said "Operation not permitted".
- **The store `/.l2s` is not a folder of the path** for the rights of a fake user (check `fake-user-hardlink`). It has mode 0700. Without it: a fake user can not run or read a file with a hard link (EACCES); on a fresh install `su nobody -c id` fails, because uutils `id` is a hard link.
- **`getdents64` of a hard link** gives the inode of the hidden file as `d_ino`, the same as `lstat` (check `hardlink-dino`).
- **Parallel `ln` of one file**: the move to the store and the count run under a flock of `/.l2s` (check `hardlink-parallel`, 10 rounds). Without it: about 1 `ln` of 40 gets ENOENT, and the count can miss a link.
- **The gaps between the segments of a program** (kexec, check `agy-sites`): the launcher unmaps them, as the kernel does, so a stub area can go right after the text. Without it: they stay reserved, and 133 sites at the top of the 182 MB text of `agy` keep native path calls (agy 1.5.22 cannot start: `mkdir /root: read-only file system`).
- **Stub areas of the shim** (old path, check `agy-sites`): the sites that the first area does not reach get a second area near them (`alloc_near` of their range). Without it: one area, and 90 raw `svc` sites of `agy` keep native path calls.
- **A text over 256 MB** (kexec, check `far-sites`): a site that no stub area reaches goes over a hop in the padding between functions. Without it: its path calls go to the phone (Codex 0.180: "failed to open state DB").
- **x28 during a hooked call** (check `svc-x28`): the hook never uses the register (`-ffixed-x28`), so a signal in the middle of it finds the value of the program. Go keeps its goroutine there. Without it: a static Go program (TypeScript 7) dies with SIGSEGV in 1 of 7 runs.
- **A bad pointer** to a path, a `msghdr`, a socket address, an `open_how`, an id or a group list gives EFAULT, as on Linux (checks `efault-path`, `efault-struct`, `errno-args`; LTP: 14 tests with `tst_get_bad_addr`). The hook reads the path as the kernel does: up to the NUL, at most 4096 bytes. Without it: the hook reads the path, and the program dies with SIGSEGV.
- **The condition flags** stay the same over a hooked call (check `svc-regs`), as after a real `svc`: Rust `asm!` with `preserves_flags` needs it.
- **The number of a call site** (`scan.h`, check `svc-shapes`): a site that a branch reaches with another number (within 1 KB), or whose x8 comes from `ldrsw` or `ldp`, gets a stub. Without it: a path call there goes to the phone path.
- **The patch cache** (`/var/cache/fastroot`): once a day a start that makes a new file deletes the files that nobody used for 7 days (`cache_sweep`, check `cache-sweep`). `FR_CACHE=<phone path>` gives a test its own folder; `compat.sh` sets it. The old path (`FR_KEXEC=0`) does not sweep.
- **Hooks**: the hook stack of a thread has a level for each nested call. `exit_group` detaches the attaches of the process (SysV `nattch`); a fork child has the attaches of its parent (the `/proc/<pid>/maps` count). The header cache keeps dropped mappings and has a lock. `MAXSITES` is 16384. A library that is unloaded and loaded again is patched again. `getcwd` and `readlink` with a small buffer see the whole real path. `execve(NULL)` gives EFAULT. `link` of a folder gives EPERM. The `--link2symlink` count changes under the store lock.

## Lessons from hard problems

- **A race in the fake netlink table**: Go (syncthing) crashed in the first path call. `fake[]` and `nfake` had no lock, so two threads dropped the same entry and a write landed on `fr_rootlen`. The fix: `fake_lock` (bounded spin) and clamps on `nfake`. `compat.sh` exports `W`, so `syncthing-gui` does not use the Syncthing of the app.
- **A loader path far from the start (`agy`)**: `translate.c` read only the first 4096 bytes of a file to find `PT_INTERP`. In `agy` (Go with cgo, 235 MB) the string is near the end, so the program counted as static and crashed. The fix: `pread` when the header points past the first block (`ibuf`, 255 bytes).
- **Hard links and the rename of a folder (uv, Hermes)**: `link()` is emulated (`--link2symlink`): the file moves to `.l2s.NAME.0001` and the names become symlinks. The old name links to the hidden file by its bare name, a new name by a relative path (`relpath`): with absolute paths a renamed folder leaves every link in the old folder.
- **Hard links across folders (esbuild, uv, Hermes)**: The hidden file goes to the store `/.l2s` (a file on a bind stays next to its first name), and a rename of a link writes the new relative path (`l2s_moved`): next to the first name, a move or an `rm -rf` of the first folder breaks the links. Checks: `hardlink-rename`, `hardlink-rmdir`.
- **A library loaded with `dlopen` (rolldown, Hermes web UI)**: The shim exports `dlopen` and patches each new object (`cb_new` in `patch.c`; a big library scans its text at each `dlopen`): a patch of libc, ld.so and the main program at start only leaves a Node addon with raw calls. `alloc_near` tried only 1 MB steps, so half of the runs failed: stubs must lie within 128 MB of the text. The fix: `alloc_gap` takes the closest free gap from `/proc/self/maps`. Bisect a missing call with `FR_ADD=a-b`; `FR_TRACE` prints the thread id.
# Benchmarks

fastroot against proot, on the same Linux system of the mtty Dev app, through `adb run-as`. 28 tasks: file work (tree, find,
du, unpack, rm, rg), packages (dpkg, npm ci), program starts (true, python3, node, agent CLIs), git, Firefox, ffmpeg (control),
and builds in C, C++, Rust, Go, Java, TypeScript, Python, C# and Kotlin/Android. No task uses the network.

1. `bash bench/bench.sh setup` once (network; tools and sources at fixed versions). Only the Gradle step is heavy.
2. `bash bench/bench.sh [-n 3] [-m proot,fastroot] [task...]`: a Markdown table, the median of each task. Raw times go to `bench/results/`.
3. `-s libfastroot.so` tests a new build of the shim without an app build.

Run it only when the phone is free: the builds use all cores, and Gradle uses up to 1 GB.
`python3 bench/merge.py 'bench/results/*.tsv'` joins several runs into one table.

## Results (clean run, 2026-11-07)

Nothing Phone 3a, mtty Dev app, Ubuntu 26.04, fastroot at the commit `e3e0f0b`. The median of 5 runs for each task, run in 2 hours with the
screen off and no other work on the phone. Raw runs and conditions: `bench/data/2026-11-07-clean.tsv`.
The Gradle build (`kotlin-android`) did not finish: the phone got hot and the run stopped after 2 proot runs (419 s and 470 s).
The earlier preliminary run (2026-11-06, a video played) had it at 487 s for proot and 471 s for fastroot, about 1.0x.

| Task | proot | fastroot | Speed-up |
|---|---:|---:|---:|
| tree | 136.4 s | 6.4 s | 21.3x |
| find | 91.8 s | 1.1 s | 85.9x |
| du | 73.2 s | 1.1 s | 66.9x |
| untar | 126 ms | 49 ms | 2.6x |
| rm | 108 ms | 59 ms | 1.8x |
| rg | 3.0 s | 210 ms | 14.5x |
| dpkg | 37.5 s | 6.5 s | 5.8x |
| npm-ci | 8.9 s | 3.4 s | 2.6x |
| true-200 | 2.4 s | 2.0 s | 1.2x |
| python-20 | 2.5 s | 1.1 s | 2.4x |
| node-20 | 4.7 s | 3.3 s | 1.4x |
| agent-cli | 2.2 s | 2.0 s | 1.1x |
| git-clone | 3.1 s | 734 ms | 4.3x |
| git-status | 1.2 s | 240 ms | 4.9x |
| git-checkout | 1.5 s | 185 ms | 8.2x |
| git-log | 2.8 s | 719 ms | 3.9x |
| firefox | 3.7 s | 1.6 s | 2.3x |
| ffmpeg | 2.1 s | 1.5 s | 1.3x |
| c-lua | 5.9 s | 3.9 s | 1.5x |
| c-sqlite | 178.6 s | 154.6 s | 1.2x |
| cpp-fmt | 173.1 s | 175.7 s | 1.0x |
| rust-ripgrep | 83.1 s | 79.4 s | 1.0x |
| go-fzf | 27.6 s | 13.3 s | 2.1x |
| java-commons-lang | 11.3 s | 8.8 s | 1.3x |
| ts-vite | 9.3 s | 6.2 s | 1.5x |
| python-pyyaml | 9.5 s | 4.7 s | 2.0x |
| csharp-dotnet | 11.9 s | 3.1 s | 3.9x |
| kotlin-android | not finished | not run |  |

How to read it:
- **File work is where fastroot wins** (find 86x, du 67x, tree 21x, rg 15x, git 4 to 8x, dpkg 6x): proot stops at each file call.
- **Compilers hide the gain** (C, C++, Rust, the Gradle build, about 1.0x to 1.4x): their time is the CPU, not the file calls.
- **Starting programs is the weak point**: `/bin/true` 200 times 1.2x, an agent CLI start 1.1x, `node` 1.4x. The launcher and
  the patch of each new program cost time on every `exec`. This is the first speed target.
- **Firefox needs two settings.** Android's SELinux denies reopening a memfd through `/proc/self/fd`, so Firefox 157 and later crash their
  content processes with "Shared memory PlatformHandle is not safe to map" (proot and fastroot alike). With `MOZ_SHM_NO_SEALS=1` and the
  `MOZ_DISABLE_*_SANDBOX` variables, the headless screenshot works: proot 3.6 s, fastroot 1.6 s. The benchmark sets them; the desktop does too.

### Program starts with the shared images (2026-12-22)

Nothing Phone 3a, the test launcher (`FR_VIA`, `setarch -R`), one fast core, old and new in turns, the median of 5 batches. The table above is older than this change.

| Program | before | after |
|---|---:|---:|
| /bin/true | 2.9 ms | 1.15 ms |
| git --version | 4.0 ms | 2.8 ms |
| python3 -c pass | 23.3 ms | 22.4 ms |
| node -e 0 | 32.9 ms | 31.2 ms |

A static program with no libc takes 0.3 ms: that is the floor of `execve` and the launcher.

## Borrowed tests

- `ltp-paths.sh`: builds the LTP tests of 43 path calls in the Linux system and runs them (about 200 tests, 20 min on the phone). Run it with the shim under test (`FR_SHIM`, `FR_VIA`). docs/GAPS.md item 2 lists the results that stay.

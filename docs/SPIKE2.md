# Spike 2 — On-Device Verification Runbook

All gates are driven from the Terminal tab HUD; no ADB or shell typing is needed
beyond the buttons. Open the app, wait for `Spike 2: ...` to turn into the status
strip, then tap **Spawn / Restart Shell** first (keep `PROOT_NO_SECCOMP` checked).

## Gates

1. **Env verify** — tap **Verify Env**. The terminal must show `16384` from
   `getconf PAGE_SIZE`, `aarch64` from `uname -m`, an `stty size` matching the
   xterm grid (e.g. `120 32`), and a normal `/` listing. This proves the
   16 KB-aligned PRoot/loader and bundled Alpine minirootfs are live.

2. **Nested + kill** — tap **Spawn Nested + Kill Test**. After the automatic
   teardown the strip must show `desc 0`, `zombies 0`, `SIGKILL 0`, and a
   `teardown: kill: ... 0 survivors` line. This proves `killpg(SIGHUP →
   SIGTERM → SIGKILL)` plus `waitpid` left no descendants or zombies.

3. **PPK stress** — tap **PPK Stress (20)**. The descendant counter must reach
   `peak >= 20` and the `desc` span must gain the warn badge at `>= 20`.
   Wait for the short-lived `sleep` jobs to exit before the next gate.

4. **BG tick / FGS** — tap **BG Tick Job**, then lock the screen for 10 minutes.
   On return `bg cpu` must be non-zero and `FGS on`; the notification shows the
   active session count. Tap the notification **Stop** action: teardown runs off
   the main thread, the count drops to 0, and `dumpsys power` must no longer list
   the `mesa:pty` partial WakeLock. `START_NOT_STICKY` keeps the service from
   being recreated after a swipe.

5. **Renderer-crash recovery** — while a shell is live, trigger a renderer crash
   (`TriggerSyntheticCrash` / `chrome://crash`). The shell must survive via PTY
   ring replay and `client_epoch` must advance by **exactly 1** per crash
   (e.g. `2 → 3`, never `2 → 4 → 6`). `onPageFinished` is guarded so one load
   cannot attach twice.

Battery exemption is a sixth one-tap control: **Battery Exemption** opens the
per-package ignore-optimizations intent; the strip flips `battery optimized` →
`battery exempt`.

## Recorded decisions

- **Upstream page-size audit, no loader patches.** The pinned termux/proot
  already calls `sysconf(_SC_PAGE_SIZE)` in `src/execve/{enter,exit}.c` and reads
  `AT_PAGESZ` from the initial stack in the freestanding loader.
  `scripts/audit-proot-pagesize.sh` only guards against drift and checks that
  arm64 `LOADER_ADDRESS` stays 16 KB-aligned and below the 39-bit user VA.
- **`PROOT_NO_SECCOMP` defaults on** in the HUD. If it is off and a guest
  syscall (e.g. `faccessat2`) raises `SIGSYS` within 3 s, the session respawns
  once with `PROOT_NO_SECCOMP=1`.
- **Android subreaper.** `PR_SET_CHILD_SUBREAPER` reparents orphaned PRoot
  tracees to the daemon so `waitpid(-1, WNOHANG)` can reap them; host tests use
  `TrackedOnly` and stay isolated.
- **`.tgz` rootfs asset.** The minirootfs ships as
  `rootfs/alpine-minirootfs.tgz`, not `.tar.gz`: the Android Gradle Plugin
  unzips `*.gz` assets while merging them and drops the `.gz` from the name, so
  `RootfsInstaller` could not find the archive and Spike 2 v2.0.0 reported
  `shell: launcher not configured`. `scripts/check-apk-contents.sh` now gates
  the final APK against this exact path.
- **Alpine pin** `v3.21` / `3.21.3` aarch64 minirootfs; SHA256 pinned in
  `scripts/proot-pins.env`, extracted once into `filesDir/rootfs`.
- **Static talloc 2.5.0.** Built with Python/RPath disabled and installed only
  as `libtalloc.a`, so `libproot.so` cannot resolve talloc dynamically.
- **`--kill-on-exit`** makes PRoot terminate all tracees when its tracer dies
  (no orphans after a renderer/daemon failure); **`--link2symlink`** avoids
  hardlinks across the FUSE-backed `/data` bind mounts used by Android.

CI verifies compilation, clippy/tests, the PRoot/talloc cross-build and both
alignment gates; `SIGSYS` behaviour and the epoch double-bump root cause need
the device.

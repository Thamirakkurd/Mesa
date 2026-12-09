# Phase 2 on-device runbook

Phase 2 extends the Phase 1 shell with projects, an optional Ubuntu ARM64
rootfs and project-scoped git. All Phase 1 and Spike 1/2 gates stay reachable
from Diagnostics. The Phase 2 Google sign-in experiment was removed in Phase 3A;
Gemini is now a key-only provider backed by AndroidKeyStore.

## Build and install

CI is the only compiler. Use the two-stage workflow and install the signed
`mesa-phase2-arm64-v8a` APK artifact on an ARM64 device with 16 KB pages.

Build-time Gemini OAuth secrets were removed in Phase 3A. Gemini now uses an
API key entered in Providers & Models and stored only in AndroidKeyStore.

## Projects

- Open the drawer and use the project switcher above the session list.
- **Create** makes an empty folder under the app-private workspace and selects
  it. New sessions inherit the active project id.
- **General** clears the selection; sessions there have no project id.
- Removing a project keeps its files; **Delete files** removes the folder with
  a canonicalized prefix guard. Deleting a project nulls its session links.
- Starting the Terminal bind-mounts the workspace at `/workspace` and sets the
  guest cwd to `/workspace/<project>` (or `/workspace` for General).

## Ubuntu rootfs

- The Terminal view has an Ubuntu status strip: **Install / Resume** starts a
  resumable download; **Install tools** runs the guest toolchain script.
- On device the daemon also starts the install in the background after the
  launcher is configured. It reads the latest arm64 entry from the official
  `SHA256SUMS`, streaming the tarball to `<filesDir>/ubuntu-base-arm64.tar.gz`
  with a `.part`/`.meta` checkpoint.
- Progress is replayed as `DaemonBody::RootfsProgress` frames and summarized in
  `AppSnapshot.rootfs`. Stages: missing → downloading → verifying → extracting
  → ready (or error). Downloads resume only when the checkpoint checksum
  matches and the server honors `Range`.
- Extraction is staged into a `.partial` tree and promoted only after
  `validate_ubuntu_rootfs` passes (`os-release`, `/bin/sh`, bash, apt-get).
- `Install tools` installs `git`, `curl`, `ripgrep` and `nodejs` through the
  same PRoot launcher. Seccomp stays on by default.

## Gemini (removed Google sign-in)

Google sign-in for Gemini was removed in Phase 3A. The Gemini card is now a
clean AndroidKeyStore API-key provider; no OAuth client settings or token vault
slots are provisioned. The former `gemini_oauth` vault entry is deleted on
startup if present.

## Git

- Open the Git sheet from a project row in the drawer or from Diagnostics.
- Save a GitHub PAT once; the field is write-only. The UI only sees
  `has_git_pat: bool`. The token is never stored in SQLite, `.git/config`, logs,
  frames or shell history — it is injected into the guest child via
  `GIT_CONFIG_*` environment variables.
- Status, Log, Fetch, Pull, Push, Commit and Clone run inside the project's
  guest cwd. Because the Android daemon reaps with `waitpid(-1)`, each script
  reports its real exit code in-band as `@@MESA_EXIT <code>`; the marker is
  stripped before results reach the UI.

## Verification checklist

- Dark theme from frame 0, transparent status bars, WebView crash recovery.
- PRoot `seccomp: on` for every shell and guest git command.
- xterm.js rotation, accessory bar and IME flush unchanged.
- All Spike 1/2 and Phase 1 Diagnostics controls still present.
- No plaintext secret appears in SQLite, logs, frames or WebView storage.

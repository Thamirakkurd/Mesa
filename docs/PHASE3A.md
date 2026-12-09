# Phase 3A on-device verification runbook

Baseline: Phase 2 `af186d5`. This checklist assumes a release build produced by
`.github/workflows/ci.yml` from a `v*` tag (or a `workflow_dispatch` with
`publish_release=true`).

## Before installing

1. The shipped v4.0.0 APK was debug-signed. The first release-signed build
   **cannot** be installed over it: uninstall Mesa once (this loses local app
   data), then install `mesa-arm64.apk` from the GitHub Release. Every later
   update installs in place.
2. Confirm the install prompt is allowed once under
   *Settings → Install unknown apps → Mesa*. The updater opens that screen
   automatically if `canRequestPackageInstalls()` is false.

## Updater

1. Open **Diagnostics → Updates**. The row shows
   `versionName (versionCode) · sha`.
2. Tap **Check for updates**. A cold start also runs one silent check and shows
   a small dot on the drawer button when a newer release exists.
3. Tap **Download**, watch the percentage/bytes progress, then **Install
   update**. Android 16 should complete without losing sessions, keys or
   projects.
4. Reopen Mesa and verify the drawer version row advanced and chat history is
   intact.

## CLI harnesses (Providers & Models → CLI Harnesses (In-App))

1. Install Ubuntu 24.04 first in Diagnostics if the rootfs is not staged.
2. **Install / Update** on `agy` and `claude`; the collapsible setup log must
   end cleanly with no `groups: cannot find name for group ID` warnings.
3. **Sign in with Google** / **Sign in with Claude** → **Open sign-in page**
   opens a dark Custom Tab; paste the confirmation code into the inline field
   and tap **Send code**. The first-run wizard auto-advances each step once:
   color scheme, `Terms of Service & Data Use`, login method, project trust
   (`Yes, I trust this folder`) and telemetry. Enter is never sent while
   `> Previous` is highlighted — the advancer moves to `Done`/`Confirm` first.
   Status reaches `Ready · Signed in` once the CLI's own credential file is
   detected on disk. Until then the row may read `unverified`, and it **still
   appears** in the top header model picker. If sign-in was completed in the
   **Terminal tab** instead, tap **Refresh** in *Providers & Models*: the same
   on-disk scan and CLI status probe detect it and promote the row to
   `Ready · Signed in` without a second in-app login. A headless turn that
   fails with an auth error demotes the row and shows **Re-authenticate**.
4. The compact login key bar offers **Enter**, **◀**, **▲**, **▼**, **▶**,
   **Tab** and **Esc**. Enter always sends a carriage return (`\r`); use
   `▶`/`Tab` (or `▼`) to move focus onto `Done`/`Confirm` before pressing it,
   and `▲`/`▼` to choose `Yes, I trust this folder`. Full-screen CLI redraws
   replace the **Setup log** frame rather than stacking duplicate screens.
5. **Sign out** returns the row to `signed out` while leaving it selectable in
   the model picker (with the subtle `unverified` tag): an installed harness is
   never locked out of the picker.

## Chat with a harness

1. Open the top model picker: both ready harnesses appear after the API
   providers. For `claude`, pick `sonnet`/`opus`/`haiku`; for `agy` use
   `default` or the saved override. A permission-mode select is shown.
2. Send a turn in a project. Deltas stream into the assistant bubble; `▸ tool`
   activity appears in the Thinking pill.
3. **Stop** sends SIGINT to the CLI's process group and the turn ends as
   `Stopped`.
4. Follow-up turns in the same session resume the CLI session. After an auth
   expiry, the error banner offers **Re-authenticate**, returning to the
   guided sign-in card.

## Hotfix 4568b6d on-device re-check

Run these after the `4568b6d` regression fixes, before the general regression
pass:

1. **CLI sign-in, one tap.** Open *Providers & Models → CLI Harnesses (In-App)*
   and tap **Sign in with Google** (`agy`) or **Sign in with Claude**. The status
   stays `Starting login…` only briefly; as soon as the OAuth link is captured
   the card shows **Open Sign-In in Browser** and **Copy link** above the
   **Confirmation code** field and **Send code** button — both appear without
   any manual scrolling. **Open** launches the dark Custom Tab; **Copy** puts
   the exact, unbroken URL on the clipboard. **Setup log** is collapsed by
   default, and selecting text inside it never escapes the box. The initial
   `Select login method` / theme prompts auto-advance, and the compact Enter key
   sends a carriage return.
2. **Guest DNS and apt.** Inside the Ubuntu guest, `cat /etc/resolv.conf` prints
   a regular file containing the `8.8.8.8` and `1.1.1.1` nameservers — never a
   dangling symlink to systemd's stub. `apt-get update` resolves
   `ports.ubuntu.com` with no `Temporary failure resolving` error. The
   `99mesa-proot` apt config is present, and install/setup logs no longer spam
   `exec: agy: not found`; **Sign in** stays disabled until the binary is
   installed.
   - Also inside the guest, `getent hosts localhost` prints `127.0.0.1` (or
     `::1`), and `agy` no longer reports "could not reach Google".
3. **Concurrent installs.** Tap **Install / Update** twice in quick succession
   (or on both harnesses at once). The jobs serialize behind the single guest
   mutex: the second waits for the first, and neither fails on
   `/var/lib/apt/lists/lock`.
4. **Updater with no releases.** Point a build at a repo that has no published
   non-prerelease release (or a private repo without a PAT). *Diagnostics →
   Updates → Check for updates* reports **No published releases yet** instead
   of `HTTP 404`. A published non-draft release still downloads, verifies against
   `SHA256SUMS.txt` and installs in place.

## Regressions to re-check

- Markdown code blocks swipe horizontally under a finger; drawer edge swipes
  don't steal the gesture.
- Drawer shows **+ New project**; **Clone** works while General is active and
  creates/selects a project.
- Every Spike 1/2 control is still reachable from the Diagnostics sheet;
  status-bar stays dark with no scrim; 16 KB alignment and `seccomp: on`
  unchanged.
- Keys and PATs remain AndroidKeyStore-only; no key value appears in chat,
  logs or snapshots.

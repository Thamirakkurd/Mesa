# Mesa (مێزە) — Architecture Specification

Package ID: `com.thamir.mesa`
Target: Android 16 (`arm64-v8a`, 16 KB ELF page alignment mandatory)
Build model: Phone-first development; all Rust/Android compilation and APK signing run on GitHub Actions.

---

## 1. Cargo Workspace & Crate Boundaries

```text
mesa/
├── ARCHITECTURE.md
├── Cargo.toml                  # Workspace + [workspace.lints.clippy] too_many_lines = "deny"
├── clippy.toml                 # too-many-lines-threshold
├── deny.toml                   # Bans leaf wrappers (jni/nix -> mesa-runtime, dioxus -> mesa-ui)
│                               # plus openssl/openssl-sys/native-tls (pure-Rust TLS only)
├── crates/
│   ├── mesa-core/              # Pure sync domain: SQLite WAL migrations + session/message CRUD,
│   │                           # PPK kill events, replay; no tokio/jni/nix/reqwest/dioxus
│   ├── mesa-proto/             # 3-lane binary frames (Control/postcard, PTY, ACK), seq + client_epoch
│   ├── mesa-runtime/           # Tokio daemon, writer thread, JNI bridge (libmesa_daemon.so),
│   │                           # provider adapters + cancellable generation engine, PTY/PRoot/PPK
│   └── mesa-ui/                # Dioxus 0.7 WASM: Phase 1 Chat/Terminal + Diagnostics, xterm.js
├── android/                    # Minimal Kotlin shell: WebView, WebMessagePort, AndroidKeyStore, FGS,
│                               # asset staging, Custom Tab, PackageInstaller
└── .github/workflows/ci.yml    # 2-stage CI: Linux gates -> 16 KB-aligned signed arm64-v8a APK,
                                # published in the build job from staged dist/ (artifacts best-effort)
```

Transport is `WebMessagePort` `TYPE_ARRAY_BUFFER` only — no WebSocket fallback.
`reqwest` uses `rustls-tls-webpki-roots` in `mesa-runtime` only; raw API keys live
solely in the AndroidKeyStore file and daemon memory, never in SQLite, logs or
WebView storage. See [`docs/PHASE1.md`](docs/PHASE1.md) for the on-device runbook.

---

## 2. Phase 3A additions

`mesa-runtime` adds two self-contained module families:

- `update/` — pure GitHub Release parsing (`ReleaseInfo`, `parse_release`,
  `is_newer`, `parse_sha256sums`) plus a streaming downloader that verifies
  SHA-256 before any install. Release assets are `mesa-arm64.apk` and
  `SHA256SUMS.txt`; the body carries a `mesa-version-code:` marker. The updater
  compares version codes only, never prereleases.
- `harness/` — managed native CLI harnesses (`agy`, `claude`) running inside the
  Ubuntu 24.04 PRoot rootfs. `spec.rs` now holds install/login scripts, binary
  names and the version sentinel only; credential probes moved to `auth.rs`,
  which does name/size-only discovery and a bounded `oauthAccount` presence
  check (never token extraction). `guest_path.rs` resolves guest-absolute binary
  symlinks and maintains `/usr/local/bin/{agy,claude}`. `ansi.rs` sanitises PTY
  output; `install.rs` and `login.rs` own setup and guided sign-in;
  `login_driver.rs` drives one login PTY with `screen.rs` frames and the
  `wizard.rs` first-run state machine; `stream.rs` parses each harness's NDJSON
  `stream-json`; `run.rs` executes headless turns with `process_group(0)` and an
  SIGINT → SIGTERM → SIGKILL stop ladder. Mesa never extracts or stores a CLI
  OAuth token; it only surfaces the authorization URL for the one-tap browser
  handoff and Copy-link flow, and never proxies tokens or codes. The NDJSON
  `result` event is authoritative because the daemon's `waitpid(-1)` reaper may
  collect a child's status first. A verified `agy` 1.5.27 turn is
  `agy -p <prompt> --output-format stream-json`, with `--model` only for a
  non-empty, non-`default` override and one of `--mode=plan`,
  `--mode=accept-edits` or `--dangerously-skip-permissions` (Mesa `auto`; plain
  `--mode=auto` falls back to the default inside PRoot). Follow-up turns pass
  `--conversation <id>` from the NDJSON `conversation_id`. `stream.rs`
  discriminates on `event` and reads nested `step_update.text_delta`,
  `result.status` and `result.response`; Claude-only flags (`--verbose`,
  `--permission-mode`, `--include-partial-messages`) are never passed to `agy`.
  A turn without a valid `result` surfaces the exit code plus the last 2 KB of
  stderr/stdout instead of a bare "CLI exited without a result", while a
  SUCCESS result wins over a non-zero teardown exit.

`Transport::host_request` carries non-secret host actions (`install_update`,
`open_url`, `set_theme`) through `onHostRequest` on `MesaService` into
`PortBridge`; the Kotlin side opens only allow-listed HTTPS sign-in URLs in a
dark Custom Tab and flips the transparent system bar icons for the selected
palette. No tokens or codes travel over this path.

`mesa-core` stays synchronous. Schema V5 adds
`harness_sessions(session_id, harness, cli_session_id, updated_at_ms)`, keyed to
sessions with `ON DELETE CASCADE`, so a harness CLI id survives a WebView restart
and agy's `conversation_id` is resumed with `--conversation`. Schema V6 adds
`harness_prefs(harness, permission_mode, model_override, updated_at_ms)`, the
SQLite source of truth for the Providers & Models permission-mode and model
overrides (imported once from legacy JSON). Schema V7 adds
`harness_models(harness, slug, display_name, sort_order, updated_at_ms)`, the
cached `agy models` listing in the CLI's own order, so the picker is populated
before the first quiet probe returns; the Dark/Light/System palette is one
`app_meta` key. No secret value is persisted.

CI builds versioned, signed APKs from `MESA_KEYSTORE_B64` /
`MESA_KEYSTORE_PASS` / `MESA_KEY_ALIAS` / `MESA_KEY_PASS`, verifies the signature
with `apksigner verify --print-certs`, re-runs the 16 KB alignment gates and
publishes `v*` releases with `mesa-arm64.apk` plus `SHA256SUMS.txt`.

---

## 3. Hotfix 4568b6d

This hotfix tightens the strict Rust boundary: every byte of application logic
(rootfs bootstrap, guest networking, OAuth URL parsing, prompt handling, update
checking and APK verification) lives in `mesa-core`, `mesa-proto` or
`mesa-runtime`. Kotlin remains a set of thin OS boundary shims.

### Rootfs bootstrap in Rust

- `bootstrap.rs` owns the rootfs marker/version check, native-library presence
  checks, staged-archive extraction and PRoot launcher configuration; it is a
  pure synchronous module. `jni_bootstrap.rs` is the only JNI surface: it maps
  the Android-supplied native-library/files/cache directory strings onto those
  Rust calls and returns a status string (`""` = ready).
- Kotlin's `RootfsInstaller.kt` only stages the bundled rootfs APK asset into
  `cacheDir` when Rust reports it needed (`nativeBundledRootfsNeeded`) and then
  calls `nativeBootstrapShell`. No check, download, checksum, extraction or
  launcher configuration remains on the Android side.

### Guest networking and serialized jobs

- `ubuntu/guest_net.rs` unlinks and rewrites `<rootfs>/etc/resolv.conf` as a real
  file (`nameserver 8.8.8.8\nnameserver 1.1.1.1\n`) whenever it is missing,
  a symlink (systemd's stub) or empty, and writes
  `etc/apt/apt.conf.d/99mesa-proot` with
  `APT::Sandbox::User "root";` and `Acquire::Retries "3";`. Every managed
  `apt-get` call passes `-o DPkg::Lock::Timeout=60`.
- A shared `tokio::sync::Mutex` (`GuestJobs`) serializes CLI install/update
  jobs behind a single queue, so concurrent taps cannot collide on the apt
  lists lock. Quiet `which` / `--version` probes never emit lines into Setup log.

### OAuth URL extraction and prompt auto-advance

- `harness/oauth_url.rs` parses OSC-8 hyperlinks out of raw PTY bytes *before*
  ANSI stripping, yielding the exact unbroken URL. As a fallback it strips
  SGR/CSI codes and `\r`, then stitches a wrapped
  `https://accounts.google.com/` or `https://claude.ai/` URL across immediately
  following continuation lines of valid URL characters and validates the
  result. Box-drawing, whitespace and blank lines terminate a candidate.
- `harness/wizard.rs` auto-advances the full first-run prompt sequence exactly
  once per step, including Terms/telemetry `> Previous  Confirm` screens (it
  never confirms `Previous`) and workspace trust. The manual Enter key also
  sends `\r` (`0x0d`), never `\n`.
- Policy: `HarnessInfo.login_url` carries only the OAuth authorization URL while
  signing in, for the one-tap browser handoff and Copy-link flow. Tokens and
  confirmation codes are still never extracted, stored or echoed by Mesa.

### Updater release fallback and PAT scoping

- The updater first requests `GET /repos/Thamirakkurd/Mesa/releases/latest` and,
  on HTTP 404 or an empty result, falls back to
  `GET /repos/Thamirakkurd/Mesa/releases?per_page=1`. With no published release
  it reports `No published releases yet` (or a message advising a PAT for a
  private repo). The stored GitHub PAT is attached as
  `Authorization: Bearer <pat>` only to `api.github.com` requests — never to the
  asset-download host. Download, SHA-256 verification against `SHA256SUMS.txt`
  and the verified local APK path stay in Rust; the Android shim receives only
  an allow-listed path under `filesDir/updates` and hands it to PackageInstaller.
- CI publishes a non-draft release (`--draft=false`, `--latest`) for `v*` tags
  and manual dispatches, then verifies the release is not a draft and carries
  both `mesa-arm64.apk` and `SHA256SUMS.txt`. Publishing runs in the build job
  against its staged `dist/` and is independent of Actions artifact storage,
  which can be exhausted account-wide by unrelated repos; artifact uploads are
  best-effort diagnostics only.

See [`HOTFIX_4568b6d_REPORT.md`](HOTFIX_4568b6d_REPORT.md) for the shell audit,
root-cause list and test inventory.

---

## 4. Hotfix 948b4e7

This hotfix fixes CLI auth detection, the first-run wizard and the guest PATH.
All probing, auth state, PTY state machines and environment setup stay in Rust;
no Kotlin/Java logic was added. The on-device runbook is in
[`docs/PHASE3A.md`](docs/PHASE3A.md) and the implementation report in
[`HOTFIX_948b4e7_REPORT.md`](HOTFIX_948b4e7_REPORT.md).

### Unified guest environment

`shell/launch.rs` builds one `ExecPlan` for every PRoot invocation — the
interactive Terminal tab, install/version/login probes and headless chat runs.
Its `GUEST_PATH` puts `/root/.local/bin` first
(`PATH=/root/.local/bin:/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin`),
with `HOME=/root`, `XDG_CONFIG_HOME=/root/.config`, `XDG_DATA_HOME=/root/.local/share`
and `XDG_CACHE_HOME=/root/.cache` alongside it. The Terminal tab spawns
`/bin/bash -l` when bash exists in the guest, falling back to `/bin/sh` with the
same `-l` flag otherwise.

`harness/guest_path.rs` resolves guest-absolute symlinks inside the rootfs
(normalising each hop, bounded to 16) so a versioned launcher linked from
`~/.local/bin` still counts as installed. `ensure_cli_symlink` creates or
repairs `/usr/local/bin/agy -> /root/.local/bin/agy` and
`/usr/local/bin/claude -> /root/.local/bin/claude` without clobbering regular
files; `install_script` writes the same links during install/update and
`Session::refresh_harness` repairs them on cold start and Refresh.

### Auth detection and picker policy

`harness/auth.rs` owns all credential checks. `credential_files` scans
`/root/.antigravity`, `/root/.config/antigravity`, `/root/.config/agy`,
`/root/.local/share/antigravity` and `/root/.gemini` to depth two under a shared
512-entry budget, plus `/root/.claude/.credentials.json` and
`/root/.config/claude`. Detection is by file name and size only — contents are
never read, logged or framed. The sole exception is one bounded (1 MiB)
`serde_json` parse of `/root/.claude.json` for an `oauthAccount` object; the
parsed value is discarded. `<id>.verified` records a confirmed sign-in,
`agy.signed_in` is still honoured from the old flow, and `<id>.signed_out`
suppresses Claude state-file revival after sign-out. `probe_auth_status` runs a
tri-state `<bin> auth status` probe under `timeout -k 2 8` with a sentinel:
`None` is inconclusive, never authenticated, and its output never reaches Setup
log.

`session/harness_status.rs` resolves state with a fixed precedence: positive
probe → fresh auth failure → on-disk credentials → negative probe →
`HarnessState::Unverified`. Installation is an explicit boolean: an installed
harness is **always** in the top header model picker, tagged `unverified` until
auth is confirmed. A successful headless turn calls `mark_harness_verified` and
promotes the row to `Ready · Signed in`; an auth-required error demotes it and
the UI shows **Re-authenticate**. Signing in either in-app or from the Terminal
is detected on Refresh through the same disk scan and status probe; no SQLite
"login finished" flag is authoritative.

### Virtual screen, wizard and login driver

`harness/screen.rs` (`VirtualScreen`) renders raw PTY bytes into a bounded
character grid, applying `\x1b[2J`, `\x1b[H`, `\x1b[?1049h/l`, ink erase,
carriage-return overwrite and split escapes, so full-screen clear/redraw frames
replace one another instead of stacking. `harness/wizard.rs`
(`WizardAdvancer`) recognises theme, Terms, telemetry, login-method, trust and
continue prompts and answers each once with harmless keys. For
`> Previous  Confirm` screens it moves focus with `▶`/`Tab`/`▼` and **never**
sends Enter while `Previous` is highlighted; trust is only confirmed when
`Yes, I trust this folder` is highlighted. Completion is detected from the chat
footer or credential creation. `harness/login_driver.rs` (`LoginDriver`) feeds
each 250 ms tick through the screen and wizard with a two-tick stability gate,
a six-tick action gap and a 1 s on-disk check needing two consecutive hits
before closing the login PTY cleanly.

`mesa-proto` carries `HarnessKey::{Left,Right,Tab}` (`◀`/`▶`/`Tab`, Enter still
`\r`) and `HarnessLog.screen`, so `mesa-ui` keeps only the newest replacement
frame per harness in **Setup log** and shows a subtle `unverified` tag beside
picker rows.

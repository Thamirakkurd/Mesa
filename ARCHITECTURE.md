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

`mesa-runtime` adds two self-contained modules:

- `update/` — pure GitHub Release parsing (`ReleaseInfo`, `parse_release`,
  `is_newer`, `parse_sha256sums`) plus a streaming downloader that verifies
  SHA-256 before any install. Release assets are `mesa-arm64.apk` and
  `SHA256SUMS.txt`; the body carries a `mesa-version-code:` marker. The updater
  compares version codes only, never prereleases.
- `harness/` — managed native CLI harnesses (`agy`, `claude`) running inside the
  Ubuntu 24.04 PRoot rootfs. `spec.rs` holds install/login scripts and credential
  probes (existence only); `ansi.rs` sanitises PTY output; `install.rs` and
  `login.rs` own setup and guided sign-in; `stream.rs` parses each harness's
  NDJSON `stream-json`; `run.rs` executes headless turns with `process_group(0)`
  and an SIGINT → SIGTERM → SIGKILL stop ladder. Mesa never extracts or stores
  a CLI OAuth token; it only surfaces the authorization URL for the one-tap
  browser handoff and Copy-link flow, and never proxies tokens or codes. The
  NDJSON `result` event is authoritative because the daemon's `waitpid(-1)`
  reaper may collect a child's status first.

`Transport::host_request` carries non-secret host actions (`install_update`,
`open_url`) through `onHostRequest` on `MesaService` into `PortBridge`; the Kotlin
side opens only allow-listed HTTPS sign-in URLs in a dark Custom Tab. No tokens
or codes travel over this path.

`mesa-core` stays synchronous. Schema V5 adds
`harness_sessions(session_id, harness, cli_session_id, updated_at_ms)`, keyed to
sessions with `ON DELETE CASCADE`, so a Claude `--resume` id survives a WebView
restart. No secret value is persisted.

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
- `harness/prompts.rs` fires a single `\r` on `Select login method` /
  `Google OAuth` and on Claude's initial theme/subscription prompts. The
  manual Enter key also sends `\r` (`0x0d`), never `\n`.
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

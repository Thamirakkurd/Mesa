# AGENTS.md

## Source of truth

[`ARCHITECTURE.md`](ARCHITECTURE.md) is the source of truth for the `Mesa`
(`com.thamir.mesa`) repository. When this file and any other document disagree,
`ARCHITECTURE.md` wins. Read it before changing crate boundaries, the transport
layout, or the build pipeline.

## Phone-first rule: no local builds

This is a **phone-first** project. The only compiler is GitHub Actions. Never
run any of these locally, on this device or any host:

- `cargo` (including `cargo build`, `cargo check`, `cargo fmt`, `cargo test`,
  `cargo clippy`, `cargo tree`, `cargo deny`, and `cargo-ndk`)
- `rustc`
- `rustfmt`
- `cargo-ndk`
- `dx`
- `./gradlew` or `gradle`
- `cmake`

Never run `git commit` or `git push` from inside a work section; the harness
creates the checkpoint commit.

All compilation, lints, tests, NDK cross-compilation, WASM bundling, APK
packaging and signing happen in the two-stage `.github/workflows/ci.yml`
pipeline. Format Rust by hand to rustfmt defaults (4-space indent, max width
100, trailing commas in multi-line lists, `use` groups sorted
std → external → crate), because CI runs `cargo fmt --all -- --check` and
`cargo clippy --workspace --all-targets -- -D warnings`. Unused imports, unused
variables and long functions fail the build.

### Allowed local checks

Static inspection only:

- `git diff --check` (and reading `git diff`)
- grep / symbol audits (e.g. checking imports, JNI names, byte offsets)
- `node --check` for JavaScript
- `bash -n` for shell scripts
- `python -c "import yaml; yaml.safe_load(...)"` if PyYAML is available

If a change cannot be verified statically, say so explicitly rather than
attempting a local build.

## Crate purity invariants

- `mesa-core` is **synchronous only**. It must never depend on `tokio`,
  `tokio-util`, `jni`, `nix`, `dioxus`, `reqwest`, `hyper` or `mesa-runtime`. CI
  enforces this with a hard `cargo tree -p mesa-core -e normal --prefix none`
  gate inside `scripts/check-core-purity.sh`.
- `jni` and `nix` appear **only** in `mesa-runtime`, which wraps them.
- `reqwest` appears **only** in `mesa-runtime`, with
  `default-features = false, features = ["rustls-tls-webpki-roots", "stream", "json"]`
  so NDK cross-compiles use pure-Rust TLS. `deny.toml` bans `openssl`,
  `openssl-sys` and `native-tls` to keep libssl/libcrypto out of the APK.
- Raw API keys live **only** in the AndroidKeyStore-backed
  `filesDir/provider_keys.enc` file and the daemon's in-memory map. They are
  never written to SQLite, logs or JS/WebView storage and are never echoed back
  to the UI (`has_api_key: bool` is the only signal sent to the client).
- Raw `libc` FFI (fork/exec/ioctl/waitpid/prctl) appears only in `mesa-runtime`;
  `mesa-core` stays sync and FFI-free.
- `dioxus` appears **only** in `mesa-ui`, which wraps it.
- `mesa-ui` must never depend on `mesa-core`: `rusqlite` (bundled SQLite)
  cannot build for `wasm32-unknown-unknown`.
- `deny.toml` bans the leaf wrappers listed above plus the OpenSSL/native-TLS
  stack. It deliberately does **not** ban `tokio` globally, to avoid transitive
  false positives across the workspace.

Every crate's `Cargo.toml` contains `[lints] workspace = true`. The workspace
denies `clippy::too_many_lines`; the threshold is 120 lines (`clippy.toml`).
Keep functions small and split them early — do not approach the limit.

## Build artifacts and generated files

- `Cargo.lock` is produced by CI and uploaded as a workflow artifact; it is not
  maintained by hand.
- The Gradle wrapper is **not** committed. CI provides Gradle 8.14.3.
- `android/app/src/main/assets/` (the Dioxus/WASM bundle including xterm.js)
  and `android/app/src/main/jniLibs/` (`libmesa_daemon.so`) are generated in
  CI and are gitignored.

## Scope: Phase 1 + Phase 2

Both spikes are signed off on-device. Spike 1 proved `WebMessagePort`
(`TYPE_ARRAY_BUFFER`) at 7.82 MB/s @ 120 FPS with 0 dropped chunks, 128 KiB
credit backpressure, `onRenderProcessGone` recovery and xterm.js ANSI/rotation/
IME flush. Spike 2 proved the 16 KB-aligned PRoot + loader on Alpine, a real
POSIX PTY with deterministic `killpg` teardown, FGS/WakeLock survival, the
`/proc` PPK monitor with SQLite kill telemetry, and a phone-driven verification
HUD. Do not regress any of it; every Spike 1/2 control stays reachable from the
in-app Diagnostics sheet.

Phase 1 builds the production app shell:

1. Versioned SQLite WAL schema in `mesa-core` (`sessions`, `messages`,
   `provider_configs`) with synchronous CRUD, pagination and cold-start replay;
   only non-secret provider metadata is stored.
2. `mesa-proto` Control-lane frames for sessions, messages, streaming and
   provider config, with `AppSnapshot` replay under a fresh `client_epoch`.
3. Multi-provider streaming in `mesa-runtime`: Anthropic, OpenAI-compatible and
   Gemini adapters with cancellable, coalesced deltas and immediate WAL
   persistence; generations survive a WebView crash inside the FGS daemon.
4. Minimal Android shell: AndroidKeyStore (AES-GCM) key vault, JNI key bridge,
   and dark edge-to-edge bars with no dimmed/scrimmed status bar.
5. Production minimal UI: dark Chat + Terminal views, strictly clipped IME-safe
   viewport, Markdown with horizontally scrollable code blocks + Copy, model
   picker, single Thinking pill, drawer with sessions, and Providers & Models
   plus Diagnostics sheets.

See [`docs/PHASE1.md`](docs/PHASE1.md) for the on-device runbook and
[`docs/SPIKE2.md`](docs/SPIKE2.md) for the original spike gates.

Phase 2 builds on top of that shell without regressing it:

1. Project workspaces with a schema migration, a drawer switcher and a
   bind-mounted guest cwd.
2. An optional Ubuntu Base ARM64 rootfs with SHA256SUMS-verified resumable
   download, staged extraction, progress frames and a guest toolchain script.
3. Google sign-in for Gemini via Custom Tabs + PKCE and a loopback receiver.
4. Guest git operations scoped to a project, with GitHub PATs stored only in
   the AndroidKeyStore-backed vault.

See [`docs/PHASE2.md`](docs/PHASE2.md) for the Phase 2 runbook and
[`PHASE2_REPORT.md`](PHASE2_REPORT.md) for the implementation report.

### Phase 3A

Phase 3A adds persistent release signing (`MESA_KEYSTORE_B64`,
`MESA_KEYSTORE_PASS`, `MESA_KEY_ALIAS`, `MESA_KEY_PASS` repository secrets), an
in-app APK updater, and in-app management of the official `agy` and `claude`
Linux ARM64 binaries inside Mesa's Ubuntu PRoot rootfs. Mesa hosts and drives
those binaries but implements no tool loop, orchestrator or skills registry of
its own; the "no autonomous tool-calling loop" exclusion below applies to Mesa
code. Google sign-in for Gemini was removed: Gemini is an AndroidKeyStore
API-key provider only. See [`docs/PHASE3A.md`](docs/PHASE3A.md) and
[`PHASE3A_REPORT.md`](PHASE3A_REPORT.md).

### Still excluded

- No sectioned orchestrator, autonomous tool-calling loop, or skills registry.
- No full Table, Files or Skills product screens.
- No WebSocket or `127.0.0.1` fallback and no cleartext
  `network_security_config`. Keep the `Transport` trait abstract enough that a
  fallback could plug in later, but `WebMessagePort` still ships first.

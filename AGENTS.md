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
  to the UI (`has_api_key: bool` is the only signal sent to the client). The
  sole Phase 3B derivative is the DeepSeek `dsh` guest credentials file
  (`/root/.dsh/.credentials.yaml`, mode `0600`, inside the PRoot rootfs),
  materialised by Rust from the vault — the vault entry stays the source of
  truth and the value still never reaches SQLite, logs or the UI.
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
Linux ARM64 binaries inside Mesa's Ubuntu PRoot rootfs. Google sign-in for
Gemini was removed: Gemini is an AndroidKeyStore API-key provider only. See
[`docs/PHASE3A.md`](docs/PHASE3A.md) and [`PHASE3A_REPORT.md`](PHASE3A_REPORT.md).

At Phase 3A ship time Mesa implemented no tool loop or orchestrator of its own.
That exclusion was **superseded by the user-authorized Phase 3B scope change
below**; do not treat the Phase 3A wording as current scope.

### Phase 3B — user-authorized scope change (Orchestrator Mode, API tool loop, Table Mode)

Phase 3B (baseline `3d72109`; see [`docs/PHASE3B.md`](docs/PHASE3B.md) and
`ARCHITECTURE.md` §5) explicitly brings three previously excluded capabilities
into scope. All logic stays in Rust (`mesa-core` / `mesa-proto` /
`mesa-runtime` / `mesa-ui`); Kotlin gains no business logic, HTTP client or
parser — only thin OS primitives (e.g. the `PackageInstaller` install intent).

1. **Workspace context + API agentic tool loop** (`mesa-runtime`): for every
   direct-API turn in a non-`General` project, a bounded system workspace
   block (project name, `/workspace/<project>`, git remote/branch,
   `git status --short`, top-level listing) plus scoped PRoot tools
   (`list_dir`, `read_file`, `grep_search`; `write_file`, `edit_file`,
   `run_command` when not read-only; enabled MCP tools such as `mesa-pilot`
   when Shizuku is connected). Capped at 15 iterations; a tools-rejecting
   HTTP 400 retries once without `tools`, keeping the workspace block.
2. **Live `agy` models + draft preservation**: `COLUMNS=200 agy models`
   discovery (startup when the SQLite cache is empty, on Refresh, after
   sign-in), grouped base models with `XHigh` only where a `-xhigh` slug
   exists, cached in `harness_models`; unsent composer text is never cleared
   by a finished stream (only explicit Send / Queue / Steer clears it).
3. **Orchestrator Mode** (promoted from Sectioned Mode; internal
   `SectionedSettings` / `sectioned_settings` names are retained): four
   selectable pipelines (Executor + Review; Planner + Executor;
   Planner + Executor + Reviewer; Sectioned parallel blind worktrees),
   an **Auto-fix** toggle (default 2, `1..=5` review/fix cycles), a global
   **Read-only** safety switch, and populated Planner / Executor(s) /
   Reviewer / Fixer / Quota-Fallback pickers persisted in SQLite with
   automatic failover on `429` / quota exhaustion. Single Agent keeps zero
   orchestrator clutter and its toggle stays in sync with the Orchestrator
   screen. Schema **V13** carries these controls (current
   `SCHEMA_VERSION = 14`).
4. **Table Mode** (`مێزە`): 2–5 seats from any mix of ready CLI harnesses
   (`AGY` / `CLAUDE` / `DEEPSEEK`) and configured API providers, a designated
   Chair, optional read-only workspace context, blind parallel Round 1,
   optional Round 2 cross-critique, and Chair synthesis with
   **Send to Orchestrator** / **Send to Chat** handoffs. Schema **V14**
   (`table_runs` / `table_seats`) persists runs; only non-secret
   provider/model ids are stored.
5. **In-app updater hardening** (`mesa-runtime` + minimal Android
   `PackageInstaller` shim): authenticated GitHub Releases queries with the
   `/releases/latest` → `/releases?per_page=10` fallback, flavor-matched APK
   selection (`mesa-arm64.apk` / `mesa-dev-arm64.apk`), private-repo asset
   download via the API `asset.url` with cross-origin `Authorization`
   stripping on redirect, SHA-256 verification against `SHA256SUMS.txt`,
   and staged progress / exact-error reporting.
6. **One-tap CLI updates + DeepSeek `dsh` harness**: **Update** actions for
   `agy` (`agy update`, clean-reinstall fallback), `claude` (`claude update`
   or npm) and `dsh` (`npm install -g @deepseek-ai/dsh@latest`), each with
   post-update version/model refresh. `dsh` is a first-class third harness
   (`DEEPSEEK`, `cli-deepseek`): Node `>=22.19` via NodeSource,
   `DSH_HOME=/root/.dsh`, telemetry disabled by default,
   `dsh --profile headless` execution with the canonical permission mapping,
   model discovery from `~/.dsh/settings.yaml` (defaults
   `deepseek-v4-pro` / `deepseek-v4-flash`) and MCP sync. Its API key and
   optional base URL live only in the AndroidKeyStore vault slots
   `deepseek` / `deepseek_base_url` (plus the `0600` guest credentials
   derivative noted under Crate purity invariants).

CI must pass the full Phase 3B verification matrix in
[`docs/PHASE3B.md`](docs/PHASE3B.md) (workspace `cargo test` coverage for the
tool loop, AGY parser, pipelines/Auto-fix/Read-only, Table Mode, updater and
CLI-update/`dsh` builders; fmt/clippy `-D warnings`; the `mesa-core` purity
gate; `cargo deny`; 16 KB alignment; signed `mesa-arm64.apk` /
`mesa-dev-arm64.apk` + `SHA256SUMS.txt` publication).

### Still excluded

- No skills registry, and no full Files or Skills product screens. No
  *additional* autonomous loop beyond the bounded, user-initiated Phase 3B
  API tool loop (15-iteration cap) and Orchestrator Mode pipelines
  (settings-gated, persisted, capped): any new autonomous capability needs a
  fresh user-authorized scope change recorded here and in `ARCHITECTURE.md`.
- No WebSocket or `127.0.0.1` fallback and no cleartext
  `network_security_config`. Keep the `Transport` trait abstract enough that a
  fallback could plug in later, but `WebMessagePort` still ships first.
- Google sign-in for Gemini stays removed: Gemini is an AndroidKeyStore
  API-key provider only.

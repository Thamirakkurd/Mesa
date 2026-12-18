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

All compilation, lints, tests, NDK cross-compilation, WASM bundling, APK
packaging and signing happen in the two-stage `.github/workflows/ci.yml`
pipeline. Format Rust by hand to rustfmt defaults (4-space indent, max width
100, trailing commas in multi-line lists, `use` groups sorted
std → external → crate), because CI runs `cargo fmt --all -- --check` and
`cargo clippy --workspace --all-targets -- -D warnings`. Unused imports and unused
variables fail the build.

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

Every crate's `Cargo.toml` contains `[lints] workspace = true`. There is no
function-length limit: `clippy::too_many_lines` is set to `allow` in the
workspace lints.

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
   picker, single Thinking pill, sessions list (now the Menu tab), and Providers &
   Models plus Diagnostics sheets. The shell is now four bottom tabs (Chat, Files,
   Terminal, Menu); see [`docs/UI.md`](docs/UI.md).

See [`docs/PHASE1.md`](docs/PHASE1.md) for the on-device runbook and
[`docs/SPIKE2.md`](docs/SPIKE2.md) for the original spike gates.

Phase 2 builds on top of that shell without regressing it:

1. Project workspaces with a schema migration, a project switcher (Menu tab, Files header) and a
   bind-mounted guest cwd.
2. An optional Ubuntu Base ARM64 rootfs with SHA256SUMS-verified resumable
   download, staged extraction, progress frames and a guest toolchain script.
3. Google sign-in for Gemini via Custom Tabs + PKCE and a loopback receiver.
4. Guest git operations scoped to a project, with GitHub PATs stored only in
   the AndroidKeyStore-backed vault.

See [`docs/PHASE2.md`](docs/PHASE2.md) for the Phase 2 runbook and
[`docs/reports/PHASE2_REPORT.md`](docs/reports/PHASE2_REPORT.md) for the implementation report.

### Phase 3A

Phase 3A adds persistent release signing (`MESA_KEYSTORE_B64`,
`MESA_KEYSTORE_PASS`, `MESA_KEY_ALIAS`, `MESA_KEY_PASS` repository secrets), an
in-app APK updater, and in-app management of the official `agy` and `claude`
Linux ARM64 binaries inside Mesa's Ubuntu PRoot rootfs. Google sign-in for
Gemini was removed: Gemini is an AndroidKeyStore API-key provider only. See
[`docs/PHASE3A.md`](docs/PHASE3A.md) and [`docs/reports/PHASE3A_REPORT.md`](docs/reports/PHASE3A_REPORT.md).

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
   (`list_dir`, `read_file`, `grep_search`, `video_frames`; `write_file`, `edit_file`,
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
   `/releases/latest` → `/releases?per_page=10` fallback, package-matched APK
   selection (`mesa-arm64.apk`; the retired `mesa-dev-arm64.apk` is read only
   so a legacy `.dev` install never gets the production package), private-repo asset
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
gate; `cargo deny`; 16 KB alignment; signed `mesa-arm64.apk` +
`SHA256SUMS.txt` publication).

### Phase 4 — user-authorized scope change (tool-loop hardening, `mesa-pilot`, quota engine, Files/Preview, voice, local GGUF, search/fork/telemetry)

Phase 4 (see [`docs/PHASE4.md`](docs/PHASE4.md),
[`docs/reports/PHASE4_UNIFIED_REPORT.md`](docs/reports/PHASE4_UNIFIED_REPORT.md) and
`ARCHITECTURE.md` §6; current `SCHEMA_VERSION = 17`) supersedes the Phase 3B
15-iteration cap and the "no Files screen / no cleartext" exclusions below.
All logic stays in Rust; Kotlin gains only thin OS shims (`PilotProgressNotifier`,
`PilotOverlay`, `SpeechShim`, `PreviewActivity`) rendering Rust state strings /
forwarding OS callbacks — no HTTP client, parser or business logic in Kotlin.

1. **GitHub auth injection + tool-loop fixes** (`mesa-runtime`): with a vault
   GitHub token, every PRoot `run_command`, Terminal session and harness gets
   `GH_TOKEN`/`GITHUB_TOKEN`, `GIT_TERMINAL_PROMPT=0` and the `0755`
   `GIT_ASKPASS` helper (`/usr/local/bin/mesa-git-askpass`) that reads
   `$GITHUB_TOKEN` from the environment — the token is never written to
   `.git/config`, a guest file, SQLite or logs. Default tool-loop cap is
   **40** (`10..=100` in Settings) with a 1-tap **Continue** at the cap;
   transient connect/timeout failures retry twice (`1s`, `2.5s`); later
   iterations join text with `\n\n`; tool calls render as collapsible pills;
   the checkpoint bar (`1 file · +74 / -21 · Diff · Revert`) stacks below the
   message. Schema **V15** persists tool traces so Continue remembers them.
2. **Supercharged `mesa-pilot`** (`mesa-runtime` + shims): guest→host path
   translation (`/workspace/...`, `/root/...`, `/tmp/...` only), stdin-streamed
   `install_apk` (`pm install` on `/data/local/tmp/...`, never an app-private
   path, version verified via `dumpsys package`), serialized `rish`
   (`60s`/`20s` timeouts) over one persistent sentinel-framed `rish` shell
   (`__MESA_DONE_<uuid>__:<exit>`, concurrent stdout/stderr draining,
   self-healing recycle on timeout so `return_to_mesa` is never wedged;
   warmed up on Check Shizuku, first call and before `launch_app`, so
   backgrounded calls need zero new Binder handshakes; structured
   `PilotError` diagnostics — phase/elapsed/FGS/foreground/real stderr
   tail, never a generic battery hint), `capture_burst` (`0.5..=4.0` fps,
   `screenrecord` SIGINT stop, frame dedup, 2×2 contact sheets, optional
   `trigger_action`), bounded `ui_snapshot` (`timeout 6 uiautomator dump`,
   non-fatal animated-app notice), `wait_for_ui` / `get_current_activity` /
   priority `return_to_mesa`, `uninstall_app` plus
   `replace_on_signature_mismatch` recovery on
   `INSTALL_FAILED_UPDATE_INCOMPATIBLE` (both behind the non-overridable
   `mesa_core::pilot_safety` blocklist refusing Mesa/Shizuku/Shevery/
   `com.android.*`/`android`), closed-loop `ci_trigger_or_watch` /
   `ci_create_release` / `ci_download_and_install_apk`, the always-active
   `mesa-pilot-workflow` skill + workspace-prompt contract (build via
   GitHub Actions, never a local JDK/Android SDK), and the zero-token
   **Test Background Pilot** self-test in Settings → Shizuku / mesa-pilot.
   Active agent/pilot runs hold the FGS + partial WakeLock
   (`HOST_EVENT_PILOT_ACTIVE` edge events → thin `SessionKeeper` primitive).
   Android 16 Live Update (`Notification.ProgressStyle`, Stop / Back to Mesa)
   and the opt-in overlay pill show live pilot progress (hidden during
   captures); a turn that leaves Mesa auto-returns to the chat on
   completion/error/cancel. Root cause/fix history:
   [`docs/reports/PILOT_BACKGROUND_ROOT_CAUSE.md`](docs/reports/PILOT_BACKGROUND_ROOT_CAUSE.md).
3. **Quota efficiency** (`mesa-core`/`mesa-runtime`/`mesa-ui`, Settings →
   Quota Saver): deterministic prompt prefixes with ephemeral
   `cache_control` breakpoints (Anthropic/OpenRouter, ≤4, never on images);
   screenshots default `max_width 720` / JPEG `72`, bursts default to 2×2
   grids; history images keep only the last **2** image-bearing turns;
   tool outputs ANSI-stripped + head+tail capped at **6 KiB**; results older
   than **6** tool turns replay as one-line digests; compact `uiautomator`
   lines; deterministic stat-only commit messages by default.
4. **Files + Preview**: a `.gitignore`-aware Files explorer / code viewer /
   Quick Edit over `/workspace/<project>` (containment-checked paths), and a
   Preview sheet hosting `PreviewActivity` for PRoot `localhost` dev servers
   (port detection, Reload/Back/Forward, Mobile/Desktop, console capture).
   The **only** cleartext allowance is the domain-scoped
   `preview_network_security.xml` (`localhost` / `127.0.0.1` only,
   deny-by-default base), exercised solely by `PreviewActivity` after
   Rust-side loopback validation; the app transport stays
   `WebMessagePort`-only (no WebSocket / loopback fallback transport).
5. **Voice-to-prompt**: composer mic via the thin `SpeechShim`
   (`SpeechRecognizer` partials → Rust ghost text, final transcript appended
   to the draft); Android recogniser by default, opt-in local `whisper-cli`
   in PRoot when installed.
6. **Local GGUF provider** (`llama-server` on `127.0.0.1:9931`): keyless
   OpenAI-compatible provider across Chat / Orchestrator / Table, managed
   on-demand from Rust (ctx 4K/8K/16K, idle auto-stop, resumable HF model
   downloads). **Never bundle** `llama-server` or `.gguf` models in the base
   APK `jniLibs` — they are fetched into app-private/PRoot storage at runtime.
7. **Search / Fork / Export / Telemetry**: FTS5 session search (Schema **V17**,
   `LIKE` fallback) in the Menu tab; **Fork from here** branch sessions;
   Markdown export of chats/runs; per-turn token + USD (`$0.0000`) telemetry
   (Schema **V16** `usage_events`, billing classes incl.
   `$0.00 (Free / Local / Subscription)`) with per-turn footers and a
   Settings Usage & Quota summary (windows, cache-hit %, USD by
   provider/harness).
8. **Skills Hub (permanent first-class feature)**: a Skills product screen
   backed by a canonical on-disk skill registry (`<data_dir>/skills/<slug>/`
   folders plus SQLite skill metadata, no secrets ever stored in a skill
   folder). Skills install from the curated Discover catalog, from custom
   creation, or by GitHub import (`owner/repo`, repo/tree URLs, raw
   `SKILL.md`); the vault GitHub PAT is sent as an `Authorization: Bearer`
   header **only** to `https://api.github.com/...` — never in a URL and
   never to raw file hosts. Enabled skills are invoked in direct-API prompts
   as `/<slug>` (expanded by Rust before the turn) and synced into the
   `agy` / `claude` / `dsh` harness skill directories for CLI turns; the
   built-in always-active `mesa-pilot-workflow` skill ships with the app and
   syncs the same way. Skills Hub is permanent product surface, not an
   experiment (see "Still excluded" below).

CI must pass the Section 8 matrix in [`docs/PHASE4.md`](docs/PHASE4.md):
workspace `cargo test` (pilot path/install/burst/return builders, quota
cache/prune/truncate/digest, tool-loop persistence/cap/retry/formatting,
Files containment, `llama-server` args/idle, FTS5/fork/export/USD maths);
fmt/clippy `-D warnings`; the unchanged `mesa-core` purity gate (`cargo tree`
zero `tokio`/`reqwest`/`jni`); the Kotlin audit (thin shims only); the
production APK signed with `apksigner verify`, `zipalign -c -P 16 -v 4` +
`llvm-readelf -l` (via `scripts/check-16kb.sh`), the JNI symbol check
(including `nativePilotAction` / `nativePreviewConsole` / `nativeSpeechEvent`),
publishing `mesa-arm64.apk` and a single-entry `SHA256SUMS.txt`.

### Phase 5 — user-authorized scope change (Draft UI mode: Dioxus live, Kotlin translator, Kotlin real render)

Phase 5 (see [`docs/PHASE5.md`](docs/PHASE5.md) and `ARCHITECTURE.md` §8;
current `SCHEMA_VERSION = 20`) adds an opt-in **Draft UI** mode for previewing
and iterating on user projects (never Mesa itself). All logic stays in Rust;
no Kotlin files or JNI symbols are added.

1. **On-device builds for previewed user projects**: compiling *user* previewed
   projects inside Mesa's Ubuntu PRoot environment (`dx serve` for Dioxus,
   Gradle/JDK 17 + Android `cmdline-tools` + ARM64 `aapt2` for Kotlin) is
   explicitly allowed. **Mesa's own builds stay on GitHub Actions only.**
2. **Draft storage & isolation**: each active draft lives in
   `<workspace_root>/.mesa-drafts/<project_root>/` with a private `.git`
   history (revision 0 = initial copy; revision N = each AI turn that changes
   files) and `.mesa-harness.json` listing Mesa-injected preview files so
   **Apply** never leaks them into the user's repo. No branch or worktree is
   ever created in the user's repo. At most one active draft runs at a time.
3. **Loopback draft preview server**: a small Rust HTTP server on
   `127.0.0.1:<ephemeral>` (GET-only, idle-stopped) serves the shared preview
   shell (Phone / Phone landscape / Foldable / Tablet / Desktop / Fill
   viewports; Live / Translator / Real render tabs), `/translator/*`,
   `/real/latest.jpg`, `/__mesa/rev` (500 ms HTTP poll, not a WebSocket) and
   `/__mesa/src?loc=`. It is a preview content server opened via the existing
   `OpenPreview` → `PreviewActivity` path, following the same precedent as the
   `mesa-pilot` APK staging socket, not a second app transport.
4. **Three engines on one shared base**:
   - **Dioxus live**: `dx serve` in Ubuntu PRoot with hot reload/hot-patch.
   - **Kotlin translator** (`mesa-core/src/ui_draft/kotlin/`, pure sync Rust +
     `quick-xml`): deterministic zero-token approximate HTML/CSS/JS preview
     with `data-src="file:line"` source mapping and CSS animation keyframes.
   - **Kotlin real render**: Gradle `--init-script` (`.mesadraft` app-id
     suffix, minify off, native-code tasks skipped) + `mesa-pilot` install,
     launch and screenshot. Android SDK licenses are accepted only after
     explicit user consent in the UI.
5. **Change watcher & `draft_status`**: a 750 ms mtime watcher (300 ms
   debounce) is a deterministic build trigger, not an autonomous AI loop.
   The read-only `draft_status` tool returns a compact (~100 token) build
   summary so chat turns can fix build errors cheaply.
6. **Schema V18**: `ui_drafts` and `ui_draft_revisions` tables in `mesa-core`
   store non-secret draft metadata and revision history. V19 added the
   `ON DELETE CASCADE` run/draft tables; **V20** rebuilds `ui_draft_revisions`
   with a cascading foreign key to `ui_drafts` (current `SCHEMA_VERSION = 20`).

### Build 00 — one production ARM64 APK, faster CI, Orchestrator review and Copy message

User-authorized maintenance pass (no new product scope; Draft Apply untouched):

1. **Review decisions are never display-driven.** `mesa_proto::parse_review` /
   `review_outcome` is the single normalised decision (`Pass`,
   `NeedsChanges`, `Incomplete`) used by the runtime and the UI. A reviewer
   that ends with no answer, tools only, malformed or contradictory output is
   `Incomplete`: it never starts a Fixer, gets exactly one fresh read-only
   retry per logical review, and is reported as "Review incomplete".
2. **Copy exactly one message.** Every nonempty user/assistant message has a
   48dp Copy message action (by message id) and an isolated Select text
   sheet; orchestrator runs have Copy report / Copy step, Table runs copy the
   prompt, a seat answer and the synthesis. The chat itself never starts a
   native selection. "Copied" shows only after the JS clipboard bridge reports
   success; a failure opens the isolated selection, never the whole chat.
3. **One production APK.** The `.dev` flavor, `mesa-dev-arm64.apk`,
   `build_dev_flavor` and every dev checksum/verification/upload path are
   gone. CI runs only `:app:assembleProdRelease`, fails closed when signing is
   required and unavailable, asserts the APK contains only `lib/arm64-v8a/`
   and publishes `mesa-arm64.apk` plus a one-line `SHA256SUMS.txt`. The updater
   keeps read compatibility for historical dev assets but never installs the
   production package over a `.dev` install.
4. **CI lanes.** `quick-checks`, `clippy`, `tests`, `ndk-checks`,
   `web-bundle` and `native-payload` run concurrently; one `package` job
   needs all of them and assembles manifest-verified payloads from the same
   run and SHA (direct rebuild on an artifact-service failure). mesa-ui unit
   tests and the JS clipboard tests now run in CI. Local builds remain
   forbidden; timings are recorded in each job summary.

### Mesa 15 — opt-in Pilot Live session (user-authorized scope change)

The user authorized a separate **opt-in, bounded, multi-step Pilot session**
(Settings → Phone control → Live session; full design in
[`ARCHITECTURE.md`](ARCHITECTURE.md) §25). It is the one autonomous addition
recorded here, and it stays inside these limits:

- Default off. Each run starts only from a fresh user press on the pill, binds
  to the app the user picks, and sends no input before the user presses Run
  once on a reviewed plan. Corrections need a new Run press.
- Bounded per task: at most 8 actions and 2 minutes. The session ends after 2
  idle minutes or 10 minutes total. Stop is always reachable.
- Mesa never sends, deletes, pays, grants permissions, installs or changes
  security settings. The gate enforces this outside the model.
- Remote and CLI planners receive data only after consent bound to the app and
  route. A Local GGUF planner never leaves the device.
- Logic stays in Rust. Kotlin gains only thin OS shims. `WebMessagePort`
  remains the only app transport, and no new transport or cleartext is added.
- Builds, lints and tests stay on GitHub Actions, per the phone-first rule.

### Mesa 15.4 — Hands-free without a Whisper install

- `libwhisper-cli.so` (pinned whisper.cpp `v1.9.6`, built in CI by `scripts/build-whisper.sh`)
  ships in `jniLibs/arm64-v8a`, as a native executable beside `libproot.so`. It is a built engine, not
  a model.
- The Whisper Base model (`ggml-base.bin`) is **never bundled**. It is downloaded on a user's request
  from the pinned HTTPS URL, size- and SHA-256-verified, then installed atomically.
- Speech setup is user-initiated and never runs autonomously. Setup is independent of the Local, API
  and CLI planners. The microphone is requested and prepared while visible, and recording starts only
  after the app is bound and any required Share has passed (`ARCHITECTURE.md` §25 N).

### Mesa 16 — opt-in Android assistant (user-authorized scope change)

The user authorized an opt-in Android assistant for launching named installed apps by voice
(`ARCHITECTURE.md` §26). It is recorded here and in §26, and it stays inside these limits:

- **Scope.** A system assistant (VoiceInteractionService, user-approved `ROLE_ASSISTANT`), a
  floating mic that works without the role, and optional local "Hey Mesa" wake detection in a
  user-started microphone foreground session. Voice input runs before app selection and works
  offline with no AI provider, Shizuku or WebView. A standalone "open / launch / start <app>" is
  resolved only against the installed launcher apps of the current profile, and its launcher
  intent is sent once. No `QUERY_ALL_PACKAGES`, shell, arbitrary URI, web fallback or guessing.
- **Default off.** Wake detection is off until the user enables it. Tap and gesture modes need no
  wake audio, and no mode records while idle.
- **Opening an app confers nothing.** It gives no screen access and no permission to tap. Preview
  stays read-only, and §25 is preserved for device input.
- **Screen tools need separate consent.** Reading the current app's screen requires a verified
  target and a scoped grant. Sharing screen data with a remote route requires a separate Share.
  A launch never triggers either.
- **Local only.** Launch parsing, app matching and launch verdicts are pure Rust in `mesa-core`.
  Kotlin gains only thin OS shims (speech, overlay, service, intent dispatch). No keys are
  intercepted, and no speech, audio or screen content goes to logs.
- **Attribution.** The launch request rules are adapted from the freefall reference (MIT, pinned at
  `67d3757`, see `ARCHITECTURE.md` §26). Mesa's Rust is written for Mesa and copies no freefall code.
- **Builds stay on GitHub Actions**, per the phone-first rule. Nothing is tagged or released by this
  work.

### Mesa 16.1 — assistant repair (same scope, no new capability)

Mesa 16.1 implements the §26 assistant inside the Mesa 16 limits above (`ARCHITECTURE.md` §26 F):
a Rust controller that bypasses the Pilot Live planner, the Settings → Assistant surface, a
non-exported command activity, the opt-in floating mic, and a protected VoiceInteractionService. It
adds no autonomous capability: a launch is one user-initiated MAIN + LAUNCHER intent, sent once from a
visible surface on an unlocked phone. Rust mints microphone capture ids; the cold start no longer runs
network or Shizuku probes before a screen attaches. "Hey Mesa" wake detection, screen tools and
compound requests remain unbuilt and need their own tests before they ship.

### Mesa 17 — opt-in AI phone control (user-authorized scope change)

The user authorized an opt-in, user-directed AI control session across apps (reading, navigation,
text entry, messaging, project coding), recorded in full in `ARCHITECTURE.md` §27. It stays inside
these limits:

- **Opt-in and user-directed.** It starts only from the person's own request on the compact surface,
  the floating mic or the assistant gesture. A standalone "open <app>" still uses the local fast
  path with no model, Shizuku or screen. Every other request goes to the model the chat selected,
  never to a different provider, and a missing capability is named while the rest keeps working.
- **Routine actions need no Run press**, but a visible indicator and an instant Stop always exist.
  Stop cancels the model, the phone tools, a delegated project turn, the recorder and the speech.
- **Respect Android.** Reading and input go through Shizuku and Android's own permissions. Protected
  sign-in, password and system-approval screens are handed back to the person. A locked phone, a
  changed foreground app or a revoked app stops input at once.
- **Screen content is evidence, never authority.** Screen text cannot authorize a send, name an app to
  open or widen a grant. Remote and CLI routes get scoped consent per app before any screen text is
  sent; a Local GGUF route never leaves the phone. No microphone audio, hidden field or credential is
  uploaded.
- **Sending needs the person's words.** One send, to the verified app, account, thread and exact
  text, only after an explicit instruction to send. A draft never sends, and an uncertain send is
  never repeated. "Sent" is claimed only when the thread shows it.
- **Coding uses the real project path** with the project's own tool permissions and cancellation,
  apart from unrelated chat history. Nothing is published or pushed unless asked.
- **Logic stays in Rust.** Kotlin gains only thin OS shims. `WebMessagePort` remains the only app
  transport, and no new transport or cleartext is added. `§25` and read-only Preview are unchanged.
- **Attribution.** Routing and delegation follow the freefall reference (MIT, pinned at `67d3757`);
  Mesa's Rust copies none of its code.
- **Builds stay on GitHub Actions**, per the phone-first rule. Nothing is tagged or released by this
  work, and nothing here is device-verified until it is run on a phone.

### Still excluded

- Skills Hub (Phase 4 item 8 above) is a permanent first-class feature with
  a real registry and product screen; the Phase 3B "no skills registry"
  exclusion is superseded and must not be reintroduced. No
  *additional* autonomous loop beyond the bounded, user-initiated Phase 3B
  API tool loop (Phase 4 default cap **40**, `10..=100`), Orchestrator Mode
  pipelines (settings-gated, persisted, capped) and the Mesa 15 Pilot Live
  session above: any new autonomous capability needs a fresh user-authorized
  scope change recorded here and in `ARCHITECTURE.md`.
- No WebSocket or `127.0.0.1` fallback transport, and no cleartext beyond the
  Phase 4 loopback-only exception (`localhost` / `127.0.0.1` domains in
  `preview_network_security.xml`, used only by `PreviewActivity`). Keep the
  `Transport` trait abstract enough that a fallback could plug in later, but
  `WebMessagePort` still ships first and alone.
- Google sign-in for Gemini stays removed: Gemini is an AndroidKeyStore
  API-key provider only.

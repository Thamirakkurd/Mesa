# Mesa (مێزە) — Architecture Specification

Package ID: `com.thamir.mesa`
Target: Android 16 (`arm64-v8a`, 16 KB ELF page alignment mandatory)
Build model: Phone-first development; all Rust/Android compilation and APK signing run on GitHub Actions.

---

## 1. Cargo Workspace & Crate Boundaries

```text
mesa/
├── ARCHITECTURE.md
├── Cargo.toml                  # Workspace + [workspace.lints.clippy] (too_many_lines = "allow")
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
└── .github/                    # workflows/ci.yml: parallel lanes -> one `package` job (see "Build 00");
                                # actions/{android-sdk,web-bundle,native-payload}: shared composite steps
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
- `harness/` — managed native CLI harnesses (`agy`, `claude`; `dsh` joins in
  §5) running inside the Ubuntu 24.04 PRoot rootfs. `spec.rs` now holds install/login scripts, binary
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
publishes `v*` releases with `mesa-arm64.apk` plus a single-entry
`SHA256SUMS.txt` (the former `mesa-dev-arm64.apk` is retired; see "Build 00").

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

See [`docs/reports/HOTFIX_4568b6d_REPORT.md`](docs/reports/HOTFIX_4568b6d_REPORT.md) for the shell audit,
root-cause list and test inventory.

---

## 4. Hotfix 948b4e7

This hotfix fixes CLI auth detection, the first-run wizard and the guest PATH.
All probing, auth state, PTY state machines and environment setup stay in Rust;
no Kotlin/Java logic was added. The on-device runbook is in
[`docs/PHASE3A.md`](docs/PHASE3A.md) and the implementation report in
[`docs/reports/HOTFIX_948b4e7_REPORT.md`](docs/reports/HOTFIX_948b4e7_REPORT.md).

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

---

## 5. Phase 3B additions (user-authorized scope change)

Baseline `3d72109`. The user explicitly authorized bringing **Orchestrator
Mode**, the **API agentic tool loop** and **Table Mode** into scope; this
supersedes the Phase 3A "no tool loop / no orchestrator of its own" statement
in §2 and the older exclusions in `AGENTS.md`. Everything below stays in Rust
(`mesa-core` / `mesa-proto` / `mesa-runtime` / `mesa-ui`): zero new business
logic, HTTP clients or parsers in Kotlin/Java, crate boundaries and the
`WebMessagePort`-only transport are unchanged, and `mesa-core` stays
synchronous and FFI-free. The full runbook and CI verification matrix live in
[`docs/PHASE3B.md`](docs/PHASE3B.md).

### Workspace context + API agentic tool loop (`mesa-runtime`)

- Whenever the active project is not `General`, every direct-API turn
  (OpenAI-compatible/OpenRouter, Anthropic, Gemini, OpenCode Go) is preceded
  by a concise system workspace block: project name, guest cwd
  `/workspace/<project>`, git remote URL, current branch, bounded
  `git status --short`, and a bounded top-level directory listing
  (`generation/workspace_ctx.rs`: `collect_workspace_context` /
  `render_workspace_block`). Credentials embedded in remote URLs are stripped
  before rendering; collection failures degrade to a partial block, never a
  failed turn.
- The generation engine runs a bounded tool loop (`MAX_TOOL_ITERATIONS = 15`,
  `provider/tool_loop.rs` + `provider/tools.rs`) over PRoot-confined tools:
  `list_dir`, `read_file`, `grep_search`, `video_frames` always (the last
  samples a workspace video into timestamped JPEG contact sheets via guest
  `ffmpeg` so image-only models can see motion and UI changes; scratch
  frames live in git-excluded `.mesa/tmp/` and are deleted before the result
  returns); `write_file`, `edit_file`,
  `run_command` only when the turn is not read-only; plus enabled MCP tools
  (including `mesa-pilot` when Shizuku is connected). Every path is confined
  to `/workspace/<project>` and every tool output is truncated to 32 KiB on a
  char boundary. Tool calls stream live; the loop stops cleanly at the cap
  with an explicit stopped note. If a provider rejects `tools` with HTTP 400,
  the turn retries exactly once without `tools` (keeping the workspace system
  block) — the 400 fallback spends no iteration and fires at most once.

### Live `agy` models, `XHigh`, draft preservation

- `COLUMNS=200 agy models` runs with the full guest `PATH`
  (`/root/.local/bin` first) and ANSI stripping, under a bounded timeout, on
  startup when the `harness_models` cache is empty, on **Refresh**, and after
  sign-in. `parse_agy_models_output` folds `<base>-low|medium|high|xhigh`
  slugs into one picker entry per base model — the verified bases are
  `Gemini 4 Neon`, `Gemini 4 Carbon`, `Gemini 4 Hydrogen`, `Claude Opus 5.5`,
  `Claude Sonnet 5.5` and `Orchestrator` — and `XHigh` is offered only for
  bases with a real `-xhigh` slug (e.g. `gemini-4-neon-xhigh`,
  `gemini-4-hydrogen-xhigh`). Results persist to SQLite `harness_models` in
  CLI order and broadcast to `mesa-ui` immediately.
- A finished assistant stream never wipes unsent composer text; the draft is
  cleared only by explicit **Send**, **Queue** or **Steer**.

### Orchestrator Mode (4 pipelines, Auto-fix, Read-only, role pickers)

Sectioned Mode is renamed/promoted to **Orchestrator Mode** in the UI; the
internal `SectionedSettings` / `sectioned_settings` / `sectioned_*` names are
retained to limit churn. Single Agent remains clean (zero orchestrator
clutter) and the composer mode toggle is synced strictly with the
Orchestrator screen state. The four selectable pipelines
(`OrchestratorPipeline`, persisted labels in parentheses) are:

1. **Executor + Review** (`executor_review`): Executor implements → Reviewer
   audits the actual diff/output in a fresh context.
2. **Planner + Executor** (`planner_executor`): Planner inspects and plans →
   Plan Approval pause (unless `Auto-run` is ON) → Executor executes.
3. **Planner + Executor + Reviewer** (`planner_executor_reviewer`): plan →
   (optional approval) → execute → review in a fresh context.
4. **Sectioned / Parallel Blind Worktrees** (`sectioned`, the persisted
   default): Planner splits independent JSON sections → (optional approval)
   → up to `parallel_concurrency` (default 3, clamped `1..=6`) isolated
   blind subagents in dedicated `git worktree` branches
   (`mesa/<run-id>/sec-<n>`, zero shared chat history) → optional per-section
   / post-merge Reviewer → deterministic `git merge --no-ff` (0 LLM tokens on
   a clean merge; `git merge --abort` + pause-and-notify on conflict, with a
   1-shot hunk-only AI resolver option).

- **Auto-fix** (applies whenever a Reviewer runs): when ON and the Reviewer
  flags blocking issues, Mesa launches the Executor (or the dedicated Fixer
  role model when Role Routing is enabled) with only the structured issue
  list + relevant diff hunks, applies fixes, re-runs verification and returns
  to the Reviewer until approval or `max_fix_cycles` (default 2, clamped
  `1..=5`) is exhausted.
- **Read-only** (global Orchestrator safety switch; also the per-turn API
  tool gate): every agent in the pipeline runs read-only — zero file writes,
  zero worktree writes/merges. Enforcement is per harness/tool surface through
  the single translation table in `harness/permissions.rs` (canonical Mesa
  modes `plan` / `accept-edits` / `auto`): `agy` → `--mode=plan`; `claude` →
  `--permission-mode plan`; `dsh` → `--permission-mode read-only`; direct-API
  providers receive only `list_dir` / `read_file` / `grep_search` /
  `video_frames` (mutating
  tools are omitted from the schema entirely). Read-only overrides any
  selected permission mode.
- **Role Routing & Quota Fallback pickers** are populated for Planner,
  Executor / Parallel Executors, Reviewer, Fixer (Auto-fix / conflict) and
  Quota Fallback: `Default (active chat model)` plus every usable model from
  configured API providers and every ready CLI harness (`AGY` grouped models,
  `CLAUDE`, `DEEPSEEK`). Selections persist in SQLite (schema V13, below) and
  are enforced during runs, including automatic failover to the Quota
  Fallback model on `429` / quota exhaustion.

### Table Mode (`مێزە`) — multi-model roundtable

Table Mode sits alongside Single Agent and Orchestrator Mode (Menu tab +
model picker's run-mode control and the composer mode pill):

- **Seat picker:** 2–5 seats (`TABLE_MIN_SEATS`/`TABLE_MAX_SEATS`) from any
  mix of ready CLI harnesses (`AGY`, `CLAUDE`, `DEEPSEEK`) and configured API
  providers, plus a designated **Chair** (`TableSeatRef`; blank/invalid chairs
  are rejected at validation).
- **Read-only workspace context:** optional toggle, ON by default inside a
  project, giving every seat read-only repo context without file modification.
- **Round 1 (blind parallel):** the prompt is dispatched to all seats
  simultaneously in isolated sessions; each seat's card streams live.
- **Round 2 (cross-critique, optional toggle):** every seat receives the
  labelled Round 1 responses of the other seats to surface flaws, edge cases
  and disagreements.
- **Chair synthesis & handoff:** the Chair distils consensus, unresolved
  trade-offs and a recommended spec/decision, with 1-tap **Send to
  Orchestrator** and **Send to Chat** handoffs (`TableHandoff`).

### Schema V13 / V14 (`SCHEMA_VERSION = 14`)

`mesa-core` migrations replay in order, each in its own transaction stamping
its `user_version` (see `sqlite/migrate.rs`); no secret value is persisted by
either new version.

- **V13 — Orchestrator Mode controls.** Ten columns are added to the singleton
  `sectioned_settings` row, each only when missing (`pragma_table_info`), so a
  replay against a newer file cannot fail on a duplicate column (the V10/V12
  pattern; `MIGRATION_V13` itself is a comment-only no-op):
  `pipeline TEXT NOT NULL DEFAULT 'sectioned'`,
  `auto_fix INTEGER NOT NULL DEFAULT 0`,
  `max_fix_cycles INTEGER NOT NULL DEFAULT 2`,
  `read_only INTEGER NOT NULL DEFAULT 0`,
  `parallel_concurrency INTEGER NOT NULL DEFAULT 3`, and five nullable role
  columns `role_planner` / `role_executor` / `role_reviewer` / `role_fixer` /
  `role_quota_fallback` (`NULL` = "Default (active chat model)"). Freshly
  added columns are backfilled in the same transaction from the legacy V12
  columns: `parallel_concurrency ← concurrency`, and each role ← its legacy
  `*_model` string via `NULLIF(..., '')`. Proto-side `normalized()` clamps
  `parallel_concurrency` to `1..=6` and `max_fix_cycles` to `1..=5` and keeps
  the legacy mirror fields in sync; new code mutates only the canonical
  fields.
- **V14 — Table Mode runs and seats.**
  `table_runs(id TEXT PK, session_id, prompt, chair_provider_id,
  chair_model_id, read_only_ctx INTEGER DEFAULT 1, cross_critique INTEGER
  DEFAULT 0, status TEXT DEFAULT 'running', synthesis, created_at_ms)` with
  index `table_runs_session(session_id, created_at_ms)`;
  `table_seats(id TEXT PK, run_id FK → table_runs ON DELETE CASCADE,
  session_id, seat_index, label, provider_id, model_id, round DEFAULT 1,
  content, error, status DEFAULT 'pending', created_at_ms,
  UNIQUE(run_id, seat_index))` with index
  `table_seats_run(run_id, seat_index)`. Runs replay into `AppSnapshot` and
  onto cold-start conversation state; seat content is the settled Round 1 /
  Round 2 text, with live deltas carried separately over the Control lane.

### DeepSeek `dsh` harness (third CLI harness) + one-tap CLI updates

`DEEPSEEK` (`cli-deepseek`, slugs `deepseek` / `dsh` / `cli-dsh`) joins `AGY`
and `CLAUDE` as a first-class harness in Providers & Models, the top model
dropdown, Orchestrator Mode and Table Mode (`HarnessId::Deepseek`,
`HARNESS_PROVIDER_IDS`).

- **Install:** Node `>=22.19` (NodeSource `setup_24.x`, behind the serialized
  guest-jobs mutex) if missing, then
  `npm install -g @deepseek-ai/dsh@latest`, symlink
  `/usr/local/bin/dsh → /root/.local/bin/dsh`, verify `dsh --version`.
- **Auth/config:** the key and optional base URL live only in the
  AndroidKeyStore vault slots `deepseek` / `deepseek_base_url`
  (`SECRET_IDS`; default base `https://api.deepseek.com`). Rust materialises
  `<rootfs>/root/.dsh/.credentials.yaml` at mode `0600` from the vault and
  clears it on sign-out; the value is never in SQLite, logs or JS/WebView
  storage and is never echoed to the UI. Runs pin
  `DSH_HOME=/root/.dsh` and `DSH_TELEMETRY_DISABLED=1` (telemetry off by
  default). Presence of the credentials file is the signed-in signal — Mesa
  never reads a harness OAuth token (none exists for `dsh`; auth is the
  API-key file above).
- **Headless execution:** `dsh --profile headless "<prompt>"` in the active
  `/workspace/<project>`, model passed only for a non-empty/non-`default`
  override, permission policy via `--permission-mode` (`plan` → `read-only`,
  `accept-edits` → `workspace-write`, `auto` → `danger-full-access`; the
  Orchestrator Read-only switch forces `read-only`). There is no known `dsh`
  resume flag, so stored CLI session ids are ignored for `dsh`; a clean exit
  counts as done (the headless profile may never emit a `result` event), and
  real exit codes + stderr tail surface on failure.
- **Models & MCP:** models are discovered from `~/.dsh/settings.yaml`
  (`model:` scalar / `models:` list, tolerant of YAML and JSON) falling back
  to the shipped defaults `deepseek-v4-pro` and `deepseek-v4-flash` (thinking
  / effort via the canonical tiers). Enabled MCP servers (including
  `mesa-pilot`) sync into `root/.dsh/settings.yaml` as JSON (a YAML superset);
  a pre-existing non-JSON YAML settings document is preserved untouched.
- **One-tap updates** (Providers & Models, next to **Refresh**, with a live
  log and automatic post-update `--version` + model-list refresh; version
  status on Refresh is non-blocking): `agy update` (clean-reinstall fallback
  via `curl -fsSL https://antigravity.google/cli/install.sh | bash` + symlink
  refresh if the update fails on a stale lock/broken binary); `claude update`
  for native installs or `npm install -g @anthropic-ai/claude-code@latest`
  for npm installs (+ symlink refresh); `npm install -g
  @deepseek-ai/dsh@latest` for `dsh` (+ symlink refresh). All stay behind the
  serialized `GuestJobs` mutex with the unified guest `PATH`/`HOME` (§4).

### In-app updater hardening (supersedes §3 fallback details)

- Every GitHub Releases API request (`mesa-runtime/src/update/`) carries
  `Authorization: Bearer <github_token>` (the token saved in AndroidKeyStore
  from GitHub Device Login / PAT), `Accept: application/vnd.github+json` and
  `User-Agent: Mesa-Android`. Version comparison is by version code only.
- Discovery queries `GET /repos/Thamirakkurd/Mesa/releases/latest`; on `404`
  (prerelease-only / private-repo edge cases) it falls back to
  `GET /repos/Thamirakkurd/Mesa/releases?per_page=10` and selects the newest
  non-draft release carrying an ARM64 APK matching the running package
  (`mesa-arm64.apk` for `com.thamir.mesa`; `mesa-dev-arm64.apk` is a legacy
  asset read only so a retired `com.thamir.mesa.dev` install never gets the
  production package, and current releases do not publish it). (The §3 hotfix text recording `per_page=1` is
  historical; `per_page=10` + flavor selection is current.)
- **Private-repo asset download:** the APK is fetched from the GitHub API
  asset URL (`asset.url`, never `browser_download_url`) with
  `Accept: application/octet-stream`; the custom `reqwest` redirect policy
  strips `Authorization` on cross-origin redirects (GitHub redirects to
  `objects.githubusercontent.com` / S3, which rejects a forwarded Bearer with
  `400`/`403`), so the token only ever reaches `api.github.com`. The
  downloaded bytes are verified against `SHA256SUMS.txt` when present in the
  release, saved to app-private cache, and handed to the minimal Kotlin
  `PackageInstaller` / `FileProvider` shim — the only Android-side logic. If
  `canRequestPackageInstalls()` is false the shim opens
  `ACTION_MANAGE_UNKNOWN_APP_SOURCES` for Mesa with a clear prompt. Progress
  is staged (`Checking…` → `Downloading X / Y MB` → `Verifying SHA-256` →
  `Installing`) with exact HTTP/OS error details surfaced on failure.

### Invariants carried forward

- `mesa-core` remains synchronous-only (zero `tokio` / `reqwest` / `jni` /
  `mesa-runtime`; CI purity gate unchanged); `reqwest` appears only in
  `mesa-runtime` with pure-Rust TLS; `mesa-ui` still never depends on
  `mesa-core`. Orchestrator/Table settings and run rows persist only
  non-secret ids, labels and content — never keys, tokens or codes.
- No WebSocket / `127.0.0.1` fallback and no cleartext
  `network_security_config` were added; `Transport` stays `WebMessagePort`.
  (Phase 4, §6 below, superseded the Phase 3B "no skills registry / no
  Files-Skills screens" exclusion: both the Files screen and Skills Hub are
  permanent product surface.) Google
  sign-in for Gemini remains removed (API-key provider only).
- CI must pass the Phase 3B verification matrix in
  [`docs/PHASE3B.md`](docs/PHASE3B.md): workspace tests for the workspace
  block + tool schemas + 400 fallback, the `COLUMNS=200 agy models` parser,
  all four pipelines + Auto-fix termination + Read-only enforcement, Table
  Mode rounds/handoff, updater fallback/redirect/SHA-256, and CLI-update /
  `dsh` argv builders — plus fmt/clippy `-D warnings`, the core-purity gate,
  `cargo deny`, 16 KB alignment and signed flavor APK publication.

---

## 6. Phase 4 additions (user-authorized scope change)

Phase 4 (Sections 1–12; see [`docs/PHASE4.md`](docs/PHASE4.md) and
[`docs/reports/PHASE4_UNIFIED_REPORT.md`](docs/reports/PHASE4_UNIFIED_REPORT.md)) is a second
user-authorized scope change on top of §5. All logic stays in Rust
(`mesa-core` / `mesa-proto` / `mesa-runtime` / `mesa-ui`); Kotlin gains only
the four thin OS shims listed below, and the crate boundaries are unchanged:
`mesa-core` is still synchronous-only (zero `tokio` / `reqwest` / `jni`, CI
purity gate in `scripts/check-core-purity.sh` unchanged), `reqwest` and all
raw `libc` FFI still appear only in `mesa-runtime`, and `mesa-ui` still never
depends on `mesa-core`. Where §5 numbers are superseded (tool-loop cap,
schema version, Files screen, cleartext), this section is current and §5
text is historical.

### Tool-loop hardening (supersedes the §5 cap of 15)

- **Repeated successful reads (Task 08).** `provider/read_loop.rs` pauses a
  generation that keeps getting identical information from built-in
  `read_file` / `grep_search` / `list_dir`. One completed provider tool batch
  is one step; each step is a SHA-256 digest of its ordered calls (canonical
  key-sorted arguments, defaults normalised, IDs/signatures/narration
  excluded) plus the exact redacted, bounded results shown to the model. Only
  the last nine digests are kept per generation and nothing is logged. It
  trips on the fourth identical step or the third complete repeat of an exact
  two- or three-step cycle (newest suffix). Errors, cancellations, mixed
  batches, `run_command`, `draft_status`, writes/edits, Pilot and any MCP
  tool (including name collisions) clear the history. Chat turns record every
  call/result pair, honour Stop first, then emit one capped notice and the
  existing Continue chip with no further provider request; unattended runs
  fail with a specific error and no replay. The failure streak and ceiling are
  unchanged. It measures identical information shown, not file changes
  outside the returned range.

- API tool iterations are **unlimited** (superseding the earlier 15/40 caps
  and their Settings stepper): a turn stops only on Stop, a fatal error, a
  tool-free finish, or the runaway guard (the identical failing call three
  times consecutively). A reply truncated at `max_tokens`/`length`/
  `MAX_TOKENS` auto-continues seamlessly up to 3 stitches
  (`DEFAULT_AUTO_CONTINUE_LIMIT`), then pauses; paused, stopped and
  recoverably-errored turns all show a 1-tap **Continue**
  (`ClientBody::ContinueTurn`). HTTP 400 recovery never silently strips
  tools from an attached workspace: a thinking+tools rejection retries
  with tools intact (thinking dropped and noted), and a genuine
  tool-schema rejection retries only behind a visible
  `Tools disabled: provider rejected tool schema (HTTP 400: …)` banner
  carrying the exact provider body. Transient connect/timeout provider
  failures retry up to 2 times with `1s` / `2.5s` backoff. New tool-loop
  iterations that emit text are joined with `\n\n`; each tool invocation
  renders as a compact collapsible pill between text chunks; the
  turn-checkpoint bar (`1 file · +74 / -21 · Diff · Revert`, singular/plural
  aware) stacks vertically below the assistant message at full width.
- **Schema V15** persists compact tool-call/result traces on messages
  (`messages.tool_trace`, mirrors in SQLite and replay), so Continue and
  follow-up turns remember prior tool outputs. **Schema V16** adds per-turn
  usage telemetry (message columns plus an append-only `usage_events`
  ledger). **Schema V17** adds the FTS5 `messages_fts` index. Current
  `SCHEMA_VERSION = 17` (`crates/mesa-core/src/sqlite/migrate.rs`).

### GitHub credential injection into PRoot (env-only contract)

- Whenever a GitHub token exists in the AndroidKeyStore vault, every PRoot
  `run_command`, interactive Terminal session and CLI harness (`agy`,
  `claude`, `dsh`) receives `GH_TOKEN` / `GITHUB_TOKEN`,
  `GIT_TERMINAL_PROMPT=0`, and `GIT_ASKPASS` pointing at
  `/usr/local/bin/mesa-git-askpass` (mode `0755`, materialised by Rust,
  rewritten only when stale). **The token travels only as an environment
  variable**: the askpass script reads `$GITHUB_TOKEN` at prompt time and
  contains no credential material, and the token is never written to
  `.git/config`, a guest file, SQLite or a log line. Without a token only
  `GIT_TERMINAL_PROMPT=0` is set, so git fails fast instead of hanging.

### `mesa-pilot` (Shizuku) expansion — all in `mesa-runtime`

- Guest paths translate to host paths before any `rish` call
  (`pilot/paths.rs`): `/workspace/...` → `<files>/workspace/...`,
  `/root/...` and `/tmp/...` → the Ubuntu rootfs equivalents; `..` escapes,
  unknown prefixes and NUL bytes are rejected. `install_apk` streams APK
  bytes from Mesa's host UID into
  `/data/local/tmp/mesa-pilot-install.apk` (a single-shot pull from the
  single-use loopback staging socket described just below, falling back
  to 512 KiB base64 chunks over the persistent shell, or streamed over
  `rish` stdin on the per-call fallback) and runs `pm install` on that
  staging path (app-private
  paths are never handed to `pm install`), then verifies the installed
  version via `dumpsys package`. On `INSTALL_FAILED_UPDATE_INCOMPATIBLE`
  the agent can retry with `replace_on_signature_mismatch=true` (the
  conflicting package is uninstalled and the install retried once) or
  call `uninstall_app`; both are refused for protected packages
  (`com.thamir.mesa*`, `moe.shizuku.privileged.api`, anything containing
  `shizuku`/`shevery`, `com.android.*`, `android`) by the
  non-overridable `mesa_core::pilot_safety` blocklist.
- **Fast APK staging socket (`pilot/stage_server.rs`, not a UI
  transport):** for a persistent-shell install the daemon first binds a
  `tokio::net::TcpListener` on the loopback address with an ephemeral
  port (never a wildcard address), generates a one-time 32-hex token
  from the OS CSPRNG (`/dev/urandom`; the workspace has no `rand`/`uuid`
  crate), and the device-side `uid=2000` toybox client runs one command —
  `printf '%s\n' TOKEN | nc 127.0.0.1 PORT >
  /data/local/tmp/mesa-pilot-install.apk && stat -c %s FILE && sha256sum
  FILE` — against it. The server accepts exactly one connection within
  30 s, drops wrong-token peers and keeps waiting, streams the raw APK
  bytes with no HTTP framing on a token match, then closes the listener;
  Rust compares the reported size and the `sha2` digest against the
  host-computed values before the unchanged `pm install -r -t` flow, and
  publishes 0% / mid-transfer / 100% ticks through the existing
  `PilotStatusUpdate` progress hook. On any miss (`nc` absent, accept
  timeout, size/hash mismatch) staging falls back to the 512 KiB chunk
  upload with its `stat` size check. This socket lives only for the
  duration of one on-device pilot install: the app UI transport remains
  `WebMessagePort`-only and no fallback UI transport is introduced.
- Tool list (23): `install_apk`, `launch_app`, `force_stop`, `uninstall_app`,
  `list_packages`, `watch_logs`, `ui_snapshot`, `screenshot`, `capture_burst`,
  `wait_for_stable`, `tap`, `long_press`, `swipe`, `type_text`, `press_key`,
  `draw_path`, `run_actions`, `get_current_activity`, `wait_for_ui`,
  `return_to_mesa`, `ci_trigger_or_watch`, `ci_create_release`,
  `ci_download_and_install_apk`. Input actions stop at the first failed
  command (non-zero exit or `Error:`/exception output) instead of reporting
  success. `type_text` types printable ASCII (spaces as `%s`, newlines as
  ENTER) through `input text`; only non-ASCII text uses the clipboard, and
  a clipboard write that does not stick exits 3 before `PASTE`, so stale
  clipboard contents are never pasted (`clear_first` empties the field
  first). `run_actions` validates a batch of up to 60 input actions /
  waits up front and runs it in order under one overlay hide, stopping at
  the first failure; `draw_path` sends each stroke as one continuous
  `input motionevent` DOWN/MOVE/UP gesture (Android 11+); `tap` /
  `long_press` accept `text` (fresh dump, first label / resource-id
  match); every input tool also takes `snapshot_after`; `screenshot
  grid=true` overlays device-pixel grid lines with labels; `wait_for_stable`
  polls 32×32 screen thumbnails until two consecutive frames match;
  `launch_app` resolves the launcher activity and starts it with
  `am start -W` (honouring `display_id`), falling back to `monkey`;
  `verify_after: "diff"` takes the before-capture while the overlay is
  hidden and the after-capture once the launch settles, so the verdict
  reflects the launched app rather than the overlay disappearing; the
  verdict is the mean difference of the 32×32 grayscale samples out of
  255 (identical samples say the thumbnails match, a one-byte difference
  still reads as positive), reported as text and combinable with
  `screenshot_after`.
  `ui_snapshot` / `wait_for_ui` keep on-screen
  labelled non-clickable nodes (rendered with a trailing `text` flag; a
  child that only repeats its parent's label is skipped) so WebView and
  Compose UIs — Mesa's own Dioxus shell included — expose real refs instead
  of a single `WebView` line. `screenshot` reports the device screen size
  and image→tap scale and remembers it, so `tap` / `long_press` / `swipe`
  accept `from_screenshot=true` image coordinates; every input tool takes
  an optional `screenshot_after` (+ `settle_ms`, default 1500 for
  `launch_app`, 800 for input tools and no extra delay for stability
  waits) act+verify
  capture. `ci_trigger_or_watch` filters runs by commit (`sha`, defaulting
  to the active project's `HEAD` when no ref/run is given) and waits up to
  3 minutes for that run to appear instead of reporting an older run; the
  failed-job log fetch uses the API media type (an `Accept: text/plain`
  request is rejected with HTTP 415). `capture_burst` records via `screenrecord`
  (SIGINT stop, never SIGKILL; timed-`screencap` fallback) at
  `0.5..=4.0` fps for `0.5..=6.0`s, optionally firing a `trigger_action`
  ~150 ms in, deduplicates near-identical frames in Rust, and stitches
  2×2 timestamped JPEG contact sheets (or individual frames). A compact
  auto-knowledge contract is injected into both the API workspace system
  prompt and an always-active built-in `mesa-pilot-workflow` skill synced
  to `agy` / `claude` / `dsh`: never install a JDK/Android SDK in PRoot —
  commit, push/tag and build via GitHub Actions; use the CI tools.
- **Persistent `rish` shell (background-safe execution)** — one long-lived
  `sh <rish>` child (`kill_on_drop(true)`, `pilot/persistent.rs`) behind a
  `tokio::sync::Mutex`, warmed up while Mesa is foregrounded (Check
  Shizuku, first pilot call, and explicitly before `launch_app`), so
  commands issued while Mesa is backgrounded reuse the connected
  `uid=2000` shell with zero new `app_process` spawns or Binder
  handshakes. Each command is sentinel-framed
  (`__MESA_DONE_<uuid>__:<exit>`, `pilot/framing.rs`: base64-wrapped,
  device-side `timeout -s KILL`, stdin detached) with stdout/stderr
  drained concurrently on dedicated reader tasks — never `wait()` before
  draining. Binary captures stage to `/data/local/tmp/mesa_pilot_<uuid>`
  and return base64-framed by the sentinel, always cleaned up. Every
  tool-path host call serialises on the one `rish_lock` (`60s` install /
  `20s` capture timeouts); there are no direct-runner bypasses for
  vision, burst, attach or status paths. On timeout/cancel/EOF the shell
  is killed and respawned cleanly (the `tokio` mutex cannot poison, so
  the next call — including `return_to_mesa` — is never wedged); warm
  failures (`spawn` / `binder_handshake`) retry once through the
  per-call `HostRishRunner` fallback. Failures render structured
  `PilotError` diagnostics (phase `spawn` / `binder_handshake` /
  `command_timeout` / `read_eof` / `mcp_transport` / `cancelled`, elapsed
  ms, FGS + Mesa foreground state, capped real `rish` stderr tail) —
  never a generic battery-optimization hint. `ui_snapshot` runs
  `timeout 6 uiautomator dump` against a fresh temp file (`&& cat` only
  on success, so no stale XML); an animation-blocked dump returns a
  non-fatal "ui_snapshot unavailable" notice and leaves the shell healthy
  for `screenshot` / `watch_logs` / `return_to_mesa`. Active
  agent/pilot runs hold the foreground service + partial WakeLock via
  the Rust keepalive counter → `HOST_EVENT_PILOT_ACTIVE` edge events →
  thin `SessionKeeper.setPilotActive` (Kotlin gains no logic), and
  Settings → Shizuku / mesa-pilot carries a zero-token **Test Background
  Pilot** self-test (warm `uid=2000` → FGS check → launch Settings →
  background screenshot → resumed activity → priority return, timed
  per step). Full root-cause history: [`docs/reports/PILOT_BACKGROUND_ROOT_CAUSE.md`](docs/reports/PILOT_BACKGROUND_ROOT_CAUSE.md).
- Live progress is two thin Android shims driven by Rust `PilotStatusUpdate`
  strings via the `nativePilotAction` JNI callback: `PilotProgressNotifier`
  (Android 16 `Notification.ProgressStyle` Live Update chip with **Stop** /
  **Back to Mesa** actions; `POST_PROMOTED_NOTIFICATIONS`) and the opt-in
  `PilotOverlay` (`TYPE_APPLICATION_OVERLAY` pill, hidden during
  `screenshot` / `capture_burst` so captures stay clean). `return_to_mesa`
  runs `am start -n <package>/.MainActivity --activity-reorder-to-front`
  via `rish` on a priority path (brief lock wait, then it cancels a stuck
  holder so the shell respawns, then one fresh per-call fallback attempt)
  and returns structured `Result<String, String>` diagnostics instead of a
  bare `bool`; `mesa-runtime` tracks `pilot_left_mesa` per turn and
  auto-invokes it (clearing the live notification/overlay) whenever a turn
  that controlled another package completes, errors or is cancelled.
- **User Stop is per request, not per call** (`pilot/stop.rs`; root cause:
  the service rotated one cancel token on Stop, every MCP call took a fresh
  token, and the API loop checked a separate generation token, so a stopped
  request could start its next action — between calls, from a queued call
  once the shell slot freed, or after a late model reply). One Rust policy,
  `PilotService::user_stop`, serves the foreground **Stop** frame and the
  notification / overlay `nativePilotAction("stop")` (both reach
  `Session::apply_user_stop`); the separate Android stop-all-sessions action
  (`SessionCmd::StopSessions`) is unchanged. API tool-loop calls carry a
  `PilotOwner` (message id + generation id + the generation's own token,
  bound in `generation::stream`); every call is admitted
  (`PilotService::admit`) under the Stop lock before anything is marked,
  announced or sent, as a child of the owner token, so a user Stop cancels
  the owning generation for good and no fresh call token, model reply, retry
  or auto-continuation can re-authorize it. A request becomes stoppable at
  its first admitted call; an idle chat is not automation and keeps running.
  Replaced generations are keyed by generation id (stale admits, releases and
  events are ignored). Dispatch rechecks cancellation while waiting for the
  shell lock and warm-up, between `run_actions` steps and before retries;
  the persistent and fallback runners refuse an already-cancelled call before
  writing a frame or spawning (a refused call does not recycle a healthy
  shell). Cleanup of what a call created (`rm -f` of a burst recording)
  still runs on its own token (`run_cleanup`) and holds the slot as a
  **non-cancellable** holder with its own capped deadline, so shell recovery
  waits for it instead of interrupting the removal; a pilot call in the API loop
  is cancelled by its runner with a short grace, never dropped with a child
  alive. The CLI loopback bridge has no per-request identity: each
  connection holds a lease, a Stop after bridge use latches the bridge and
  cancels **every** registered CLI harness run (`register_harness` /
  `release_harness`), so parallel CLI sessions share one limit: Stop reaches
  even a second registered CLI chat that never used Pilot, and unrelated CLI
  work running beside Pilot can be interrupted by it. Every lease minted
  before the Stop is dead, and blanket message-receipt re-arming is removed.
  **Launch authorization** is split from registration:
  `register_harness` only tracks cancellation and records `launch_pending`
  (permission, granted solely to an explicitly requested, user-initiated
  Pilot-capable run, never a queue drain, retry, blank/rejected send,
  unrelated API chat or reconnect); it never opens the bridge, because
  command construction, `spawn` or the guest program can still fail after
  registration. `GenEventKind::Started` means **the CLI itself is running**,
  not merely that a launcher process exists or that the program was found. A
  direct launch (host tests, where the spawned program is the intended child)
  sends it once `spawn` succeeded. A guest (PRoot) launch spawns only the
  outer launcher, so `Started` needs **evidence only the running CLI can
  produce**, tied to the spawn attempt (`harness::run::StartGate`):
  (1) the CLI's own structured initialization record on stdout (Claude
  Code's `system`/`init`, `agy`'s `init`, each with the id the CLI assigned;
  `harness::stream::is_init_line`, never a plain-text guess), or (2) the
  acknowledgement of a child the running CLI started. For (2) each attempt
  asks `PilotService::begin_launch_attempt` for an unguessable launch token;
  the guest script exports it (`MESA_PILOT_LAUNCH`) immediately before
  `exec`ing the CLI, and the generated `/usr/local/bin/mesa-pilot` shim, an
  MCP child the CLI starts, presents it as the first line of its bridge
  connection. The bridge consumes that line without answering it and
  `PilotService::acknowledge_launch` wakes only the run that owns the
  attempt, which then emits `Started`; plain-text `dsh` therefore needs no
  JSON. A generic connection, `initialize`, `tools/list`, tool request, an
  unbound or forged acknowledgement, command lookup (`command -v` only
  produces a readable exit-127 error), a marker printed before `exec`,
  elapsed time, arbitrary output and the absence of errors all prove nothing,
  and nothing is granted provisionally: an `exec` that fails after the
  program resolved (a bad interpreter line) never produces evidence, so it
  reports a launch error ("did not start inside the guest", exit 126/127)
  while the bridge stays blocked. Tokens belong to one attempt: Stop,
  disabling `builtin-mesa-pilot`, cancellation, replacement, the attempt's
  end and an automatic retry invalidate them (an attempt that ends unproven
  also ends its startup window, so its sockets die and the retry starts a
  clean one), and a delayed success signal after Stop changes nothing because
  Stop revoked the permission. Because the token is presented as soon as the
  shim starts and the init record precedes the first model turn, MCP
  `initialize` / `tools/list` and the first tool call need no first-action
  handshake and no second user message; a CLI that neither prints a
  structured init record nor passes its environment to its MCP children stays
  blocked until a later explicit request (the safe direction). The session
  actor passes `Started` (stale or replaced generations are dropped
  at `on_gen_event`) to `PilotService::confirm_harness_started`, the only
  thing that reopens a stopped bridge for a run. Under the Stop lock it
  validates together the message/section id, generation id, `launch_pending`
  (spent by the first signal), cancellation, Stop state and that no stopped
  harness is still unretired; stale, cancelled, superseded, duplicate and
  late signals change nothing. **Every eligible launch owns its own startup
  window**: when it registers on a blocked bridge the epoch rotates (sockets
  older than the request are dead) and the window records that epoch. A
  legitimate client that connects during startup keeps its lease through the
  confirmed start, but only for the request that actually succeeds: when a
  launch ends unconfirmed (spawn or guest failure, cancellation, replacement,
  revoked permission) and the bridge is still blocked, the epoch rotates
  again, so every socket accepted during its window dies and a later request
  never inherits it. When two launches overlap their windows are marked
  ambiguous: sockets accepted meanwhile stay blocked even for the request
  that succeeds (its confirmation rotates the epoch and only a fresh
  connection acts), and once an overlapping launch ends the remaining one
  gets a clean window again. The pause between two spawn attempts is not part
  of the retry's window: ending an unconfirmed attempt refreshes the window
  immediately, so a client accepted before the retry begins would otherwise
  look like the retry's own. `begin_launch_attempt` therefore rotates the
  epoch again, under the Stop lock, whenever the run already began an attempt
  (a per-run `attempted` flag that survives a spent acknowledgement or a
  finished attempt) and the bridge is still blocked: sockets from the failed
  attempt or the pause die, and only connections opened after the retry began
  can survive its confirmation. The first attempt keeps its registration
  window and an open bridge is never rotated. A finalizer of an older attempt
  (or none, when the acknowledgement was spent before the run ended) changes
  nothing. A finalizer that arrives after another request
  already opened the bridge rotates nothing, so it never invalidates a newer
  working connection. A Stop after the request, or disabling
  `builtin-mesa-pilot`, revokes pending permission; the explicit re-enable
  path (`arm_bridge`) is unchanged and still refuses while a stopped run is
  unretired.
  `initialize` and `tools/list` stay available throughout. Nested agent
  operations (`return_to_mesa_for_call`, `warm_up_for`, `capture_rotation_for`,
  `begin_capture_for`) carry the request's cancellation token across lock
  waits, fallback runners and rotation/hide steps, while the manual Back to
  Mesa button (`return_to_mesa`) stays independent and preserves stuck-shell
  `stop_active` recovery (every live call). The agent's own `return_to_mesa`
  recovers differently: the serialized `rish` slot is a `ShellGuard` that
  records its actual holder (call token + never-reused serial) from
  acquisition, warm-up included, until release, and queued calls register as
  shell waiters. When the first wait expires, `recover_shell_holder` cancels
  only the call that held the slot for the whole wait, plus the input still
  queued behind it (stale taps that would otherwise run against whatever
  screen is in front once the slot frees); the waiting return keeps its
  place in the queue through one pinned lock future. An unrelated live call
  (a CI watch polling without the shell) and the waiting agent keep their
  cancellation state, and a late attempt that observed a holder that has
  since changed cancels nothing, so it never hits the call that took over.
  A holder that is **cleanup** (`run_cleanup`, its own token and capped
  deadline) is never cancelled by recovery (the removal it exists to finish
  would be left behind): the return waits for it within its own after-stop
  wait, the queued input is still cancelled, and nothing extends the
  cleanup's deadline. The waiter snapshot alone cannot protect input that
  arrives *after* it while the cancelled holder unwinds, or that a wait or
  overlay hide delays until the screen changed, so every return (agent or
  manual Back, success, timeout, failure or cancellation alike) is one
  `ForegroundChange` guard: while it lives, and for every call admitted
  before it ended, `lock_shell` refuses shell input with `NOT_SENT` both
  before queueing and once the slot is in hand (the change's own rotation
  restore passes); dropping it advances the foreground epoch, so only input
  admitted afterwards runs on the new screen.
  The state lock is never held across an await. So without a user Stop the
  first wait expiry frees the slot and the agent's return is sent once, while
  a real Stop or request cancellation during recovery still prevents the
  primary runner, the
  fallback and the rotation restore. `PilotService::is_active` keeps its internal
  live-call count meaning, while `PilotService::is_stoppable` drives both
  `AppSnapshot.pilot_active` and `DaemonBody::PilotStatus` so Stop stays
  reachable from the first Pilot action across model pauses until Stop,
  cancellation, replacement or finalization (never from idle sockets,
  stale leases or plain chats). Because global Pilot Stop carries no per-chat
  owner id, when multiple chats have used Pilot it stops device activity
  conservatively across every Pilot-using request/harness while preserving
  unrelated plain-text generations; stale finalizers never emit `pilot_clear`
  while another stoppable Pilot run remains live. Progress delivery
  (`emit_call_status`, `StageProgressSink`, `stage_server::stream_apk`) and
  `CaptureGuard` overlay restore are bound to the originating call/epoch and
  ordered with `pilot_clear` under a dedicated `status_gate` mutex (never
  holding `self.stop` across host callbacks or async waits), so late
  callbacks never restore the notification or pill after Stop or overwrite a
  newer run; keep-alive slots still balance through finalize, error,
  cancellation and replacement.

### Quota efficiency defaults (`QuotaSettings`, `mesa-proto` defaults)

- Ephemeral `cache_control` breakpoints (Anthropic + OpenRouter
  Anthropic/Gemini routes, ≤4 per request, never on image parts); history
  image pruning keeps raw payloads only for the most recent **2**
  image-bearing turns (older ones replay as a one-line placeholder);
  tool outputs are ANSI-stripped and head+tail truncated at **6 KiB**
  (`2048..=32768`); tool results older than the last **6** tool turns replay
  as one-line digests (`[read_file index.html -> 312 lines]`); `uiautomator`
  snapshots compact to terse numbered lines (`[e1] Button "Export"
  (540,1820)`); screenshots default to `max_width 720` / JPEG quality `72`.
  Commit messages are deterministic from `git diff --stat` by default
  (zero tokens; optional LLM toggle in Settings).

### Files screen & local Web Preview (new product screens)

- **Files**: a Rust directory tree over `/workspace/<project>`
  (`.gitignore`-aware with a hidden/ignored toggle, filename search, sizes,
  Git badges) plus a code viewer and Quick Edit that writes straight back
  to the project; every path is containment-checked (no `..` or symlink
  escape) and stale writes are rejected.
- **Preview**: an embedded `PreviewActivity` WebView for `http://localhost`
  / `http://127.0.0.1` dev servers inside PRoot (port auto-detection from
  `/proc/net/tcp`, manual URL entry, Reload/Back/Forward, Mobile/Desktop
  viewport, console-log capture forwarded to Rust via `nativePreviewConsole`).
- **Cleartext exception (the only one):** `res/xml/preview_network_security.xml`
  keeps a deny-by-default `<base-config>` and permits cleartext solely for
  the domains `localhost` and `127.0.0.1` (`includeSubdomains="false"`).
  The config is referenced by the application manifest but is only ever
  exercised by `PreviewActivity` after Rust-side loopback-URL validation;
  no other domain may be added. The app's own transport is unchanged:
  `WebMessagePort` `TYPE_ARRAY_BUFFER` only — no WebSocket and no
  `127.0.0.1` fallback transport.

### Voice-to-prompt & local GGUF provider

- **Voice**: a composer mic button backed by the thin `SpeechShim` Kotlin
  shim (`SpeechRecognizer`/`AudioRecord`, `RECORD_AUDIO`); partial results
  stream to Rust (`nativeSpeechEvent`) as a ghost and the final transcript
  appends to the draft without wiping existing text. Default engine is the
  Android recogniser (`speech`); local Whisper (`whisper-cli` in PRoot) is
  an opt-in Settings toggle, detected at runtime.
- **Local GGUF**: `llama-server` is an on-demand, keyless OpenAI-compatible
  provider at `http://127.0.0.1:9931/v1` (ctx ladder 4K/8K/16K, idle
  auto-stop). **On-demand rule:** the ARM64 `llama-server` binary and any
  `.gguf` models are downloaded into app-private/PRoot storage at runtime
  (resumable, HF-URL-validated) — large native binaries are **never**
  bundled into the base APK `jniLibs`, so 16 KB alignment and APK size are
  unaffected. The provider works across Single Agent, Orchestrator Mode
  quota-fallback/helper roles and Table Mode.

### Session search, forking, export & USD telemetry (Schema V16/V17)

- Full-text search (FTS5 `messages_fts` with a `LIKE` fallback) from the
  Menu tab, jumping to the matching message. **Fork from here** clones the
  session up to the chosen message (messages, tool trace and checkpoint
  reference) into a new branch session. Any chat / Orchestrator run /
  Table transcript exports as Markdown (clipboard or save/share).
- Every turn persists token counts (input / cached-input / output /
  thinking / vision images), provider, model, billing class and estimated
  cost in micro-USD (`pricing.rs` rate table, `$0.0000` formatting;
  `$0.00 (Free / Local / Subscription)` for non-metered billing). The UI
  shows a per-turn footer and a Settings **Usage & Quota** summary
  (Today / 7-Day / Total, cache-hit %, USD by provider and harness).

### Skills Hub (permanent first-class feature)

The Skills product screen is backed by a canonical on-disk registry:
skill folders under `<data_dir>/skills/<slug>/` plus non-secret SQLite
skill metadata; no credential is ever written to a skill folder or included
in a snapshot. Skills install from the curated Discover catalog, from
custom creation, or by GitHub import (`owner/repo`, repo/tree URLs, or a
raw `SKILL.md` URL; directory listings are traversed to locate `SKILL.md`
and siblings). The vault GitHub PAT is attached as an
`Authorization: Bearer` header **only** to a strictly validated
`https://api.github.com/...` request — never in a URL and never to a raw
file host. Enabled skills expand inside direct-API prompts when invoked as
`/<slug>` (Rust-side expansion before the turn) and are mirrored into the
`agy` / `claude` / `dsh` harness skill directories for CLI turns
(`sync_skill_configs`). The built-in always-active `mesa-pilot-workflow`
skill ships with the app and syncs the same way. Skills Hub is permanent
product surface; the Phase 3B exclusion in §5 no longer applies.

### New Kotlin shims (complete Phase 4 Android delta)

`PilotProgressNotifier.kt` (Live Update notification), `PilotOverlay.kt`
(floating status pill), `SpeechShim.kt` (speech-recognition bridge) and
`PreviewActivity.kt` (loopback preview WebView). Each only renders state
strings / forwards OS callbacks supplied by Rust over the existing JNI
surface (`nativePilotAction`, `nativePreviewConsole`, `nativeSpeechEvent`,
`nativeOnFilePicked`); none performs HTTP, parsing of model/tool output, or
business logic. Manifest additions are the matching permissions
(`POST_PROMOTED_NOTIFICATIONS`, `SYSTEM_ALERT_WINDOW`, `RECORD_AUDIO`), the
non-exported `PreviewActivity`, and the loopback-only
`networkSecurityConfig` above. Google sign-in for Gemini stays removed
(API-key provider only); Skills Hub (above) is a permanent first-class
feature.

---

## 7. Pre-UI hardening pass (Sections 1–12)

A bug-fix / deduplication / performance pass over the Phase 4 surface
(full record in `docs/reports/PRE_UI_HARDENING_REPORT.md`). Notable structural changes:

- **Fast APK staging for `mesa-pilot` installs** (Section 3): APK bytes
  stream over a short-lived loopback TCP socket served in Rust on
  `127.0.0.1:<ephemeral_port>` and pulled by `uid=2000` into
  `/data/local/tmp/mesa-pilot-install.apk` (byte-size / SHA-256 verified
  before `pm install -r -t`), replacing the double-base64 chunk loop.
- **Host-side file tools** (Section 5): `list_dir` / `read_file` /
  `write_file` / `edit_file` / `grep_search` run directly on host
  `std::fs` confined by `files::safe_join` under `/workspace/<project>`
  instead of spawning PRoot + base64 subprocesses per operation; PRoot
  remains only for `run_command` (now async and immediately cancellable).
- **API-provider Orchestrator roles** (Section 6): every Role Routing
  picker entry — Planner, Executor, Reviewer, Fixer, Quota Fallback — can
  execute via a ready CLI harness **or** any configured API provider /
  `local-gguf` through Mesa's agentic tool loop (respecting Read-only);
  no listed role fails with "Orchestrator needs a CLI harness" anymore.
- **Deduplication** (Section 10): single `util::shell::shell_quote`,
  `ExecPlan::into_std_command` / `into_tokio_command` at every guest
  launch site, one `mesa-proto::format_usd`, one `mesa-ui` `format_size`,
  `Session` state grouped into `VoiceState` / `CiState` / `SectionState` /
  `TableState` / `PilotSessionState` sub-structs, and merged duplicate CSS
  rules. Crate boundaries and purity invariants are unchanged.

## Projects in chats, text-only Orchestrator and repo operations

`mesa-runtime` creates every chat in the active project (`create_session`,
`resolve_session`); the UI never moves a chat between projects
(`AppModel::switch_project` clears the active chat). `run_preflight` in
`session/orchestrator/execute.rs` accepts a missing project: it prepares the
hidden `.mesa-text-only` repository (`GitOp::Init`) and forces the run
read-only. `mesa-proto::GitOp` also carries `CommitAll`, `CommitPush`, `Tag`
(annotated tag plus push of that tag) and `Tags` (latest tags and commits
since the newest one); `session/git_ops.rs` rejects invalid tag names.

**Safe chat Revert** (`git/checkpoint.rs::revert_to_checkpoint`, driven by
`session/checkpoint_ops.rs`): reverting a turn restores only the paths that
differ between the turn's pre and post checkpoints, never the whole repository.
It plans first and writes second: `git diff --raw --no-abbrev -z --no-renames pre post`
is read as raw bytes (stdout is never decoded or line-split; only the in-band
exit marker is split off) and parsed into per-path entries (a rename becomes a
delete plus an add), rejecting any malformed record or non-UTF-8 path before a
write (embedded CRLF, tabs, spaces and leading/trailing whitespace stay part of
the name). Every record must be complete: the output has to end in the NUL that
terminates the last path, so output cut off mid-record (a path with no
terminator, a header with no path, a stray empty record) is an error rather
than a shorter plan; empty output is the valid "nothing changed" answer. Each
path is validated (relative, no `..`, no empty segment, no NUL, and no `.` or
`.git` component at any depth, `.git` compared case-insensitively, so
`sub/.git/hooks/x` and `a/./b` are refused while `.gitignore` and
`.github/` are ordinary names), every existing parent
directory is checked to be a real directory (a symlinked or file parent is
refused; missing parents are legitimate because a revert recreates them), its
mode must be a regular file (`120000` symlinks, `160000` submodules and other
modes are refused), and its current existence, blob id (`git hash-object
--path`, so clean filters match) and executable bit are compared with the
post-checkpoint state. A path the user edited after the turn, a read failure or
an unsupported entry aborts the whole plan before any write. Already-restored
paths (already at the pre state) are no-ops; added files are deleted only while
unchanged. Each mutation revalidates the parent chain and the path immediately
beforehand, restores via
`git restore --source=<pre> --worktree -- <path>` (HEAD and the index are never
touched) and verifies the result. Failure reporting is accurate about disk
state: a restore that may have written before verification failed names the
affected path and what was actually found, the error counts how many paths were
verified as reverted, and the chat only marks the turn reverted when every path
succeeded.

**Safe auto-commit** (`session/gen_ops.rs::finalize_gen` →
`session/checkpoint_ops.rs::finish_checkpoint`): the checkpoint (pre/post refs,
stats, Diff, Revert) is recorded for every finished turn that touched a Git
project, but the optional auto-commit is a separate, stricter decision.
`finalize_gen` captures a `TurnEnding` before the live turn is consumed, and
`TurnEnding::allows_auto_commit` is true only when the `MessageStatus` is
`Complete`, no error text was reported, the generation token was not cancelled,
the user did not Stop the turn (including the pilot-owned request) and the tool
loop did not hit its iteration cap. Only then, with changed files and
auto-commit enabled (project override, else global), does `commit_changes` run
the path-scoped `git add`/`git commit`. An interrupted turn (error, Stop,
cancellation, tool limit) never stages or commits anything: its checkpoint row
is still upserted with an empty `auto_commit_sha`, so Diff and Revert keep
working, and the settings lookup is not even made. A commit attempt has three
outcomes (`CommitOutcome`): `Committed(sha)`, `NoChanges` (the scoped paths were
already clean; silent) and `Failed(reason)`. A failure leaves the sha empty,
keeps the checkpoint, and is reported after the checkpoint update as a failed
`git` notice (`Auto-commit failed: <one-line reason>. Changes stay uncommitted;
Diff and Revert work.`), never folded into the clean no-op. Orchestrator
sections, Table seats, Pilot, the queue and Draft Apply do not go through this
path and are unchanged.

---

## 8. Phase 5: Draft UI mode (user-authorized scope change)

Draft UI mode lets the user opt into an isolated UI-only iteration loop for a
project workspace (never Mesa itself). Starting Draft UI is always an explicit
user button action; adding a repo never starts it.

- **On-device builds for user projects only**: Mesa's own repository remains
  GitHub Actions-only. User projects opened in Draft UI may be compiled inside
  Mesa's Ubuntu PRoot environment (`dx serve` for Dioxus; JDK 17 + Android
  `cmdline-tools` + ARM64 `aapt2` + Gradle for Kotlin).
- **Storage & Git isolation**: `<workspace_root>/.mesa-drafts/<project_root>/`
  holds a filtered copy of the project with pure-Rust revision snapshots under
  `.mesa-revs/rev-N/` (revision 0 = initial copy; each recorded change gets
  the next unused number, see §16; no host `git`, which Android lacks) and
  `.mesa-harness.json` enumerating Mesa-owned preview files. A revision is
  recorded only when user files actually changed. Reverting restores through a
  staged install that rolls back on failure (§17). `Apply` computes the diff from revision 0 excluding
  harness files, writes conflict markers when the user's repo moved, and
  collects confirmed `AppliedChange` records (`path`, `pre`, `post`
  `FileState` hashes distinguishing absent paths from empty files without
  duplicating project bodies) at the execution boundary (`execute_step`),
  never including conflicts, sidecars, failed operations, or unchanged entries.
  `Apply` scans the baseline and draft fallibly (any unreadable entry aborts
  before the first write), keeps digests rather than file bodies, and plans
  before writing (bounded memory: §18): a draft deletion removes
  the project file only while it still equals its baseline (already absent =
  no-op; modified/replaced = kept and reported as a delete conflict), every
  file and symlink/directory check is re-verified right before it is touched,
  I/O failures are reported per file and never counted as applied, repeating
  Apply is a no-op, and an unrelated `.ui-draft` sidecar is never overwritten.
  Conflicts and failures never auto-commit. On a clean non-empty Apply,
  `ui_draft/git_apply.rs` (via `runner.rs::spawn_apply_git_commit`) validates
  literal paths (`GIT_LITERAL_PATHSPECS=1` / `--literal-pathspecs`), verifies
  the project directory is the repository root (supporting linked worktrees
  whose `.git` is a file while refusing enclosing unrelated repos), rejects
  targets with existing staged changes or pre-Apply unstaged edits relative
  to the index, re-verifies post-Apply worktree state after `GuestJobs`,
  hashes verified bytes via `git hash-object -w --stdin --path` (respecting
  `.gitattributes` clean filters) into a temporary `GIT_INDEX_FILE` built
  from `HEAD` (never `git add -A`, never rereading modified worktree bytes),
  rejects ignored additions via `git check-ignore --stdin -z --no-index`,
  refuses active merge/rebase/cherry-pick/revert/am/sequencer operations and
  unmerged index entries, runs `git hook run --ignore-missing pre-commit`
  against the temporary index, verifies the exact expected tree (`write-tree`),
  parent list (`commit-tree` + `rev-list --parents`), and branch identity
  before publishing through one guarded `git update-ref --stdin` transaction
  (Task 02.3, below), reconciles only the applied entries into the real index under `index.lock`
  with atomic rename (leaving unrelated staged, unstaged, and untracked work
  untouched), and reports typed Git outcomes separately from file application. `Discard` deletes the draft
  directory.

  Git publication is bound to the checkout that received Apply (Task 02.2):
  - `session/ui_draft_ops.rs` captures a `CheckoutSnapshot` (per-worktree Git
    directory, symbolic branch or detached state, `HEAD`) in the same blocking
    task that runs Apply, strictly before the first project write, and hands it
    to the queued job. If no reliable snapshot exists (no repository, launcher
    unavailable, branch moved while reading) Git publication is skipped and the
    separate file outcome stands. The baseline is never re-read after the
    `GuestJobs` wait.
  - The snapshot is revalidated after the queue, immediately before hooks and
    publication, after all hooks, immediately before publication, while Git
    holds the reference locks, and again under `index.lock` before the real
    index is read. A checkout that changed is reported, never reset or switched
    back.
  - **Publication is conditional on the checkout identity under Git's reference
    locks (Task 02.3).** Checking the branch and `HEAD` in separate commands and
    then running `update-ref` leaves a window (a detached `HEAD` switched to an
    equal-ID branch would be re-detached by `update-ref --no-deref HEAD <new>
    <old>`, because the old-ID check compares only the resolved commit).
    `git/ref_session.rs` therefore keeps one live `git update-ref --stdin`
    child: `start`, `update HEAD <candidate> <old>` (symbolic `HEAD`:
    dereferenced to the branch; detached: `option no-deref`) and `prepare`,
    then waits (bounded) for `prepare: ok`. Updating *through* `HEAD` makes Git
    take the per-worktree `HEAD.lock` and the branch's lock and hold them until
    `commit`/`abort`; switching a checkout needs `HEAD.lock`, so nothing can
    switch it in that window. While the locks are held Mesa verifies the Git
    directory, symbolic branch (or detached state) and `HEAD`, and that
    `HEAD.lock` (plus `<common dir>/<branch ref>.lock`) really exist. Only then
    is `commit` sent. A mismatch sends `abort` (Git releases only the locks it
    created; a competing lock is never removed) and nothing moves. A Git that
    does not take those locks (another reference backend, an unexpected
    version) yields `PublicationUnsupported`: the automatic commit is skipped
    with a clear notice, the applied files stay available for manual review and
    the unsafe path is never retried. `start` guarantees that Git aborts when
    its input ends without `commit`; the session sends `abort`, closes stdin,
    waits briefly and only then kills the child. If `commit` was requested but
    not acknowledged, the refs are inspected: a checkout naming the candidate
    counts as published, anything else is reported with the candidate ID and
    left untouched. `post-commit` runs exactly once after a verified
    publication and never after a refusal. The Linux unit tests cover the Git
    behaviour; Android PRoot behaviour of the live session needs a device
    check.
  - Administrative paths printed by Git inside PRoot are guest paths:
    `checkpoint::resolve_admin_dir` translates them through the `/workspace`
    bind (rejecting `..` and paths outside it), requires an existing directory
    and fails closed. The same resolved directory is used for operation
    markers, the temporary index, `index.lock` and the index rename.
  - Repository hooks follow normal `git commit` semantics against the temporary
    index: `pre-commit`, `prepare-commit-msg <file> message`, `commit-msg
    <file>` (honouring `core.hooksPath`, edits and refusals), a tree re-check
    after all of them, then the message (cleaned as `--cleanup=whitespace`) is
    given to `commit-tree`. `post-commit` runs once after publication and index
    reconciliation. The message file is a unique scratch file, never
    `COMMIT_EDITMSG`.
  - An incomplete real-index reconciliation (`Committed { index_incomplete:
    true }`) is reported as a warning (`ok = false`) naming the commit and the
    affected paths and suggesting only `git status` / `git diff --cached`.
    Mesa never runs a repository-wide reset and never removes a lock it did not
    create.
- **Turn routing**: while a draft is active for a project, both direct-API
  (`gen_ops.rs`) and CLI harness (`harness_gen_ops.rs`) turns run in
  `/workspace/.mesa-drafts/<project_root>` with a Draft UI rules prompt block,
  and `scoped_workspace_bind` mounts only that draft directory. The read-only
  `draft_status` builtin tool reports the latest build state, first compiler or
  logcat errors, and current revision in ~100 tokens.
- **Preview content server**: `mesa-runtime/src/ui_draft/host.rs` serves the
  shared preview shell, `/translator/*`, `/real/latest.jpg`, `/__mesa/rev` and
  `/__mesa/src?loc=` over `127.0.0.1:<ephemeral>` (GET-only, idle-stopped). It
  is opened via the existing `OpenPreview` → `PreviewActivity` path (no Kotlin
  changes, no new JNI symbols, no WebSocket).
- **Three engines**:
  1. **Dioxus live** (`ui_draft/dioxus.rs`): `rustup` + `wasm32-unknown-unknown`
     + `dx` matching the project's Dioxus version, running `dx serve` with hot
     reload.
  2. **Kotlin translator** (`mesa-core/src/ui_draft/kotlin/`): synchronous,
     FFI-free Rust translator using `quick-xml` for Android resources/layouts
     plus a Compose lexer/parser emitting approximate HTML/CSS/JS with
     `data-src="file:line"` and CSS keyframe animations.
  3. **Kotlin real render** (`ui_draft/gradle.rs`): JDK 17 + pinned
     `cmdline-tools` + explicit user license consent + ARM64 `aapt2` override +
     external `--init-script` (`.mesadraft` suffix, minify off, native tasks
     skipped) + `mesa-pilot` install/launch/screenshot. Builds use the
     project's `./gradlew` when committed, otherwise Mesa's pinned,
     SHA-256-verified Gradle 8.14.3 (`/root/.mesa/gradle-8.14.3`, installed by
     Setup toolchain).
- **Deterministic watcher**: a 750 ms mtime poller with 300 ms debounce feeds
  `mesa_core::ui_draft::classify` to trigger translator/rebuild actions; it is
  not an autonomous AI loop. It shares `ui_draft::DRAFT_SKIP_DIRS` /
  `DRAFT_META_FILES` with the copier and translator, so Mesa's own writes
  (`.mesa-revs/`, `.mesa-draft-status.json`, `.mesa-harness.json`, build
  outputs) can never re-trigger a build. Walk scheduling, incomplete-walk
  handling and stale-event rejection are specified in §15.
- **Schema V18**: `ui_drafts` and `ui_draft_revisions` persist non-secret draft
  state and revision history in `mesa-core`. Current `SCHEMA_VERSION = 20`:
  V19 added the run/draft `ON DELETE CASCADE` rebuilds and **V20** is the
  `ui_draft_revisions` cascade (rebuilt with a foreign key to `ui_drafts`, all
  rows preserved).

---

## 9. Build 00: Orchestrator review reliability, Copy message, one production APK

### A. Review decision (`mesa-proto`, `mesa-runtime`, `mesa-ui`)

`mesa_proto::review` owns one normalised decision, `ReviewOutcome::{Pass,
NeedsChanges(issues), Incomplete(reason)}`, produced by `parse_review(raw)` /
`review_outcome(raw, tools_used)`. The runtime routes on it and the UI renders
it (`format_review_output`, the run tag), so the two can never disagree; display
text (including the `_No final summary was written. Tools used: …_` fallback of
`section_output`) never controls routing.

| Reviewer result | Decision | Routing |
| --- | --- | --- |
| Clear pass, no blocking issues | `Pass` | run completes |
| Valid blocking issues (override a pass flag) | `NeedsChanges` | one Fixer cycle while `cycle < max` and Auto-fix is on and not Read-only |
| Empty, tools only, malformed/contradictory/invalid JSON, `fail` without issues, ambiguous prose | `Incomplete` | one fresh read-only retry, then "Review incomplete"; **never** a Fixer |
| Cancelled | none | stops; never retried |
| Provider error / quota | none | existing quota failover; a failed review is never promoted to a pass |

The retry (`review::retry_review`) is exactly once per logical review
(`SectionState.review_retried`), stamps an attempt number on the live
generation (`LiveGen.section_attempt`, `SectionState.review_attempts`) so a late
completion of a superseded attempt is ignored, is bounded across quota
fallback and renderer reattach, and applies identically to the sequential
(`finish_review_stage`) and post-merge (`finish_post_merge_review`) pipelines.
Diagnostics log only the reason, route, model, tool count, text length and
attempt, never prompts or tool arguments. Limitation: `GenEvent` carries no
attempt id, so attempt identity lives on the live generation rather than the
event.

### B. Copy exactly one message (`mesa-proto::copy`, `mesa-ui`)

`message_copy_text` selects by message id (live text only while streaming) and
`run_report_text` builds the Orchestrator report (`merged_output` once, else a
step-by-step fallback). `CopyButton` (`ui/chat/copy.rs`) resolves the source at
tap time, calls the JS bridge `copyText`, which returns a `Promise<boolean>`
(Clipboard API, then a `execCommand` fallback), and shows "Copied" only on
`true`. A failure opens `SelectTextSheet` (`select_text.rs`) with that one item
and a hint — it never copies the conversation. The chat column is
`user-select: none`; free selection exists only in the isolated sheet. A
per-button ticket makes only the latest tap report, a per-source marker stops a
reused row showing another item's check, and writes tolerate an unmounted row.
Export (`ExportSession`) is unchanged and distinct. Tests: `mesa-proto` copy
tests, `mesa-ui` `copy::tests`, and `crates/mesa-ui/tests/js/clipboard.test.js`
(mocked clipboard, run with `node --test`).

### C. One production ARM64 APK and CI lanes

- Gradle keeps one flavor, `prod` (`com.thamir.mesa`, `arm64-v8a` only), so the
  sole task is `:app:assembleProdRelease`. `MESA_REQUIRE_SIGNING` makes a build
  without the release keystore fail; `MESA_ALLOW_DEBUG_SIGNING` is the explicit
  opt-in for keystore-less verification builds that publish nothing.
- `check-apk-contents.sh` also asserts there is no native code outside
  `lib/arm64-v8a/`. CI additionally checks `aapt2 dump badging` (package name,
  version code), `apksigner`, 16 KB alignment, and a one-entry
  `SHA256SUMS.txt`.
- Lanes: `quick-checks` (fmt, per-script `bash -n`, `node --check`, JS tests,
  purity) → concurrently `clippy`, `tests` (including `cargo test -p mesa-ui
  --bins`), `ndk-checks`, `web-bundle`, `native-payload` → `package`.
  Payloads travel as `mesa-web-payload` / `mesa-native-payload` with a
  `PAYLOAD.manifest` (kind, commit SHA, run id, per-file SHA-256) that
  `scripts/payload-manifest.sh verify` checks; if the artifact service fails
  the package job runs the same composite action directly.
- Caches: Rust (`Swatinem/rust-cache`, keyed per lane and toolchain/flags),
  Gradle (`setup-gradle`), PRoot (keyed by scripts and NDK) and the SDK/NDK
  components. Signing material is never cached. `scripts/ci-timing.sh` writes
  per-job timing tables to the job summary; no target time has been measured.

## 10. Task 06B: project isolation for chat turns

Every chat turn (direct send, queued turn, steer) is bound to the workspace it
was composed for. Nothing runs in "whatever project is active when the queue
drains".

- **`session/turn_target.rs`** (pure, no I/O). `TurnTarget` = session id,
  project id, project root and optional `DraftBinding` (guest root +
  `activation`). `kind()` separates `General` (no project), `Project` (real
  project) and `Draft`. `UiDraftSessionState::activation` increments on every
  draft start, so a replaced or restarted draft is a different binding and an
  idle/stopped draft is closed. `capture` binds a new turn to the live
  `TargetWorld` (a snapshot read once: session exists, active project, project
  roots, live draft); `validate` returns a `Mismatch` (`SessionDeleted`,
  `ProjectDeleted`, `ProjectSwitched`, `ProjectMoved`, `DraftClosed`,
  `DraftReplaced`, `DraftStarted`). `capture` refuses a missing active project
  instead of falling back to General.
- **`QueueBook`** (`queue_ops.rs`, pure) replaces the old `queued` /
  `pending_steer` maps and owns the pause state. Edit changes text only;
  reorder swaps rows whole; each `QueuedTurn` keeps its id, target,
  attachments and model settings. `next` validates the head turn *before*
  popping it. On a mismatch nothing is removed or dispatched and the session
  is paused; a pending steer moves to the queue head, so order is kept. A
  paused queue never resumes by itself, even if the workspace matches again.
  Steers merge only when their targets are equal; otherwise the older
  instruction stays queued with its own target.
- **Frames.** `QueuedItemSummary.paused_reason` (serde default) carries the
  reason; `ClientBody::ResumeQueue` revalidates and dispatches the head once
  (a duplicate Resume finds the turn gone or a live generation and does
  nothing); `ClientBody::CancelPausedQueue` discards every held turn. The
  queue strip shows the reason with 48 dp Resume / Cancel buttons.
- **Validate before consuming.** Send, Queue and Steer capture the target
  before chips are claimed. A steer from a queued row validates that row's
  target before anything is consumed or cancelled, and a steer never cancels a
  generation running for a different target (`LiveGen::target`); it queues
  instead. Cancelling a queued turn returns its attachments to the chip strip
  only when its target is live; otherwise the staged copies are deleted so one
  project's files never show up in another's composer.
- **One target, everywhere.** `send_with_target` passes the bound target to
  the workspace block and API tool root (`workspace_turn_context_for`), the CLI
  `guest_cwd`, attachment guest paths (`attachment_footer`) and
  `begin_checkpoint`. Only `TargetKind::Project` checkpoints or auto-commits:
  General turns have no project, and Draft turns edit the isolated
  `.mesa-drafts/` copy whose history is its own, so the real project is never
  snapshotted or committed from them (this fixes drafts previously
  checkpointing the real project directory).
- **Unchanged.** Pilot Stop epoch arming (`pilot_arm_stop_epoch` still decides
  re-arm on dispatch), Task 06A, Orchestrator, Table and Draft Apply.
  Table seats still call `workspace_turn_context()`, which captures from the
  live world.
- **Chat ownership (Task 06B.1).** A named chat is verified against the
  database, not just "exists". `TargetWorld.session` is a `SessionState`
  (`New` = intentional new chat with an empty id, `Exists { project_id }`,
  `Missing`) and `lookup_failed` marks a failed session / active-project /
  project-list read (`lookup_session` and `active_project_lookup` return
  `Failed` / `Err` instead of looking like "deleted" or "General").
  `capture` and `validate` return `LookupFailed` first, then `SessionDeleted`,
  then the workspace mismatches, then `SessionOtherProject` when the stored
  `project_id` differs from the bound / active project (a General chat is only
  valid while General is active). Nothing falls back to another workspace.
  `resolve_session_in` creates a chat only for an empty id (stored with the
  target's project); a non-empty id that is missing, owned by another project
  or unreadable returns `None` with a notice, never a replacement chat. On
  that failure the claimed chips return to the composer
  (`restore_pending_attachments`).
- **Dispatch keeps the turn until accepted (Task 06B.2).** `QueueBook::next`
  still pops the head, but `dispatch_turn` now resolves the chat
  (`lookup_existing` + `apply_session`, split out of `resolve_session_in`,
  which only adds the notice) *before* consuming the turn. A failed or
  changed lookup (read failure, deleted chat, new owner project) calls
  `QueueBook::hold`, which reinserts the untouched turn (text, attachments,
  model, thinking, target, id, `pilot_arm_stop_epoch`) at the queue head and
  pauses with the reason, so order is kept and nothing is lost. Otherwise the
  already-resolved session continues through `send_resolved` with no second
  lookup. Resume revalidates, clears the Pilot re-arm epoch and dispatches
  each turn exactly once; a duplicate Resume finds nothing paused.
  `target_world` uses one successful `load_app_data` snapshot for both the
  active project and the project roots (a failed snapshot is
  `lookup_failed`), so the two can never disagree. Regression tests are in
  `isolation_tests.rs` (scripted `GetSession` drift in the fake writer).
- **Stale queue ids.** Edit, Reorder, Cancel and Steer-from-row reject an id
  that is no longer waiting: nothing is changed, consumed, cancelled or
  dispatched, the strip is re-published and a notice is shown.
- **Resume never re-arms Pilot.** A successful `revalidate` clears
  `pilot_arm_stop_epoch` on the pending steer and every queued row, so neither
  the immediate dispatch nor one deferred behind a live generation can re-arm
  a stopped Pilot bridge. A Resume that is still blocked (or hits a lookup
  failure) dispatches nothing and keeps the pause.
- **Tests.** Pure (`queue_ops.rs`, `turn_target.rs`): queue an edit with an
  attachment in A, switch to B, finish the generation, zero dispatches and one
  intact item in A; no auto-resume; Resume revalidation and duplicate Resume;
  General / project / draft closed / replaced / started; deleted project and
  session; chat stored in another project; failed lookups; steer merge vs
  different targets; cancel ordering. Session-level
  (`session/isolation_tests.rs`, the real `Session` actor with a fake in-memory
  writer thread and `RecordingTransport`, the `checkpoint_ops` pattern):
  project A's chat while B is active (send / queue / steer), General vs project
  chats, deleted sessions (no replacement chat), injected session and
  active-project lookup failures, General / project new chats, API and CLI
  dispatch (observed through the writer, no network or guest process), blocked
  queues keeping text / attachments / order / model settings, Resume and
  duplicate Resume, stale queue ids, a steer from a blocked row, an interrupted
  steer that survives a switch and is not re-armed on Resume, and cancelling a
  paused queue without leaking chips. `mesa-proto` round-trips for the new
  frames.

## 11. Task 07: accurate live activity and inactivity warnings

- **Shared live state.** `ActiveStreamState.clocks` (`mesa-ui/src/model/live.rs`)
  holds one `LiveClock` per live chat message id, kept apart from `by_id` so a
  chat switch never drops a background turn's timing. Every reading is a
  caller-supplied monotonic millisecond value (`monotonic_ms()` =
  `performance.now()`), so tests use a fake clock. The chat row and the
  Summary timeline both render `LiveActivityLine`, which composes
  `live_readout` (`ui/chat/steps.rs`).
- **Activity is current, not remembered.** `live_activity` shows only calls
  with `result == None` (all overlapping outstanding ids) and a trailing `▸`
  CLI line only while the last progress was thinking and fresh (≤15 s). A
  finished tool is never repeated; its result stays in history once. After a
  result with no output the line says "Waiting for response · <time>".
  Unknown timing renders the neutral "Working". Hidden reasoning is never
  shown. A pending permission shows "Waiting for your permission".
- **Quiet time.** A turn's clock starts at zero when the streaming assistant
  `MessageCreated` arrives (before the first response too). It resets only on
  non-empty text/thinking, the first start or first completion of a tool call
  id, or a phase change (permission request/answer). Keepalives, duplicate
  tool events, renders and replays are ignored. At 90 s (`QUIET_WARN_MS`) the
  line adds "No new activity for 1m 30s", suppressed while a permission prompt
  waits for the user. The composer Stop is untouched; silence never cancels,
  retries or reruns anything.
- **Runtime + reattach.** `LiveGen.last_progress` (tokio `Instant`) mirrors the
  same rules in `on_gen_event` (`note_tool_progress`); stale generations are
  dropped before they can touch it. After each `AppSnapshot`, `emit_live_status`
  sends one `DaemonBody::LiveStatus { quiet_ms }` per live chat turn (appended
  last in the enum for postcard compatibility) so a reattached WebView resumes
  the measured quiet time; the snapshot clears clocks and these frames
  re-anchor them. Finish, Stop, error and replacement all arrive as
  `StreamFinished`, which removes the clock. Cost: no per-token app rerender,
  no polling or per-second daemon traffic; the only timer is one 1 s
  foreground `use_future` inside the visible live line.
- **Reattach anchoring and per-turn permissions (07.1).** `LiveClock` stores
  the runtime-supplied quiet duration plus local monotonic time since the
  anchor, so a fresh WebView whose `performance.now()` restarted still reads
  the daemon's silence (`anchored(2_000, 120_000)` is 120 s immediately);
  progress and touches clear the carried part, each `LiveStatus` replaces the
  anchor (no double counting) and sums saturate. Permission waiting is scoped
  to the owning live message: `PermissionPrompt.session_id` is the assistant
  message id (see `permission_ops.rs`), `AppModel::is_waiting_on` /
  `waiting_owners` derive it, and `ActiveStreamState::sync_permission_waiting`
  touches only clocks whose own state changed (first prompt, last prompt
  resolved), never resurrecting finished turns. The runtime mirrors those two
  transitions into the owner's `LiveGen.last_progress`. The `Thought` step is
  historical only; the shared `live_readout` owns "Thinking" (fresh within
  15 s), tool, waiting and warning text for chat and Summary. The chat line
  skips its 1 s tick while Summary covers it or the page is hidden.
- **Tests.** `mesa-ui`: `live.rs` fake-clock tests, `steps.rs`
  `live_activity_*` tests. `mesa-runtime`:
  `tool_progress_counts_each_start_and_completion_once`.

## 12. Task 09A: automatic context compaction (interactive Single API chat)

Source: `mesa-runtime/src/provider/compact.rs` (pure, no I/O, no model calls),
wired only into `generation::stream` for interactive chat turns
(`unattended == false`). Orchestrator stages, Table seats, CLI harnesses,
queues and Pilot are unchanged.

- **Order per request.** Quota Saver (`compact_history`: digests and image
  pruning) → `compact_outgoing` → `stream_turn`. It runs before every request
  of the turn, so tool iterations, output continuations and network recovery
  are all covered. Defaults stay 32k trigger / 24k target.
- **Budget.** `CompactBudget` counts turns, plus `fixed_tokens()`: the live
  tool schemas for `dialect_for(request)` and `attachment_tokens` (image or
  screenshot 800, video 8 keyframe chips, other file its name). Attachment
  bytes are never read, encoded or cloned during estimation or shrinking.
- **Eligible.** Complete unsigned tool batches (every call id answered by
  exactly one result, no duplicate ids, no unmatched result) and plain
  exchanges, folded as whole units, oldest first.
- **Protected.** System and workspace turns, signed thinking and signed
  calls, failed (`is_error`) groups, incomplete, duplicate-id or mismatched
  groups, orphan results, the newest 8 turns, and two single turns kept
  verbatim: the latest real request (the latest real user turn that is not a
  bare "continue") and the latest real user turn. Nothing else is pinned, so
  one long request no longer protects every batch after it.
- **Shrinking only.** A round's replacement is projected before anything is
  committed; a replacement that is not smaller is refused and the history is
  returned unchanged. The working history is moved, not cloned.
- **Recap.** One generated `[Mesa recap]` turn in the place of the dropped
  turns, bounded (excerpt budget, detail lowered per round), labelled as data,
  never a system turn, never nested, never carrying reasoning text, and never
  quoting Mesa's own synthetic nudges.
- **Prompt identity.** `ChatTurn.generated_recap` and `ChatTurn.synthetic`
  (set only by `ChatTurn::synthetic_prompt`, used for "Continue." and the
  network-recovery nudge). `provider::is_prompt_turn` is the single rule for
  where attachments and the note go in OpenAI, Anthropic and Gemini. Anthropic
  keeps its signed-thinking boundary (the last user-role turn without tool
  results, nudges included) unchanged; only attachment placement moved.
- **Confirmed overflow.** `is_context_overflow(400 | 413, body)` is checked
  before the HTTP 400 ladder. `overflow_step` decides: Stop → cancelled;
  retry budget (2 per generation) spent or nothing shrank → surface the
  provider error; otherwise the ceiling becomes half the estimate (floor
  1,000 tokens), the context shrinks, and the same request is repeated. Tools
  only run after a streamed response, so a retry never re-executes a tool.
  Rate limits, schema errors and every other 400 keep the existing ladder.
- **Notice.** `GenEventKind::Compacted(text)`, sent at most once per
  generation. `on_gen_event` handles it after the generation check and calls
  `emit_notice("composer", true, …)`, so it shows as a status toast and never
  enters assistant text or the transcript.
- **Tests.** `compact.rs`: the 21 original tests (unchanged) plus one-long-request, bare-Continue and
  network-recovery variants, duplicate ids, mismatched and orphan results,
  failed groups, attachment estimates, the overflow classifier and the
  ceiling. `generation/compaction_tests.rs`: mocked OpenAI, Anthropic and
  Gemini bodies (old payload gone, request verbatim, newest results intact,
  one recap, paired tool ids, short chats unchanged, attachments on the real
  request), one notice per generation, Stop, overflow retry budget, and the
  OpenCode OpenAI route with `digest_after_tool_turns = 6` (newest two-line
  result verbatim below and after compaction).
- **Stored replay (Task 09B, interactive Single API only).**
  `conv_writer::load_generation` in `ReplayMode::Stored` reads
  `ConversationStore::latest_replay_messages` over `HISTORY_LIMIT` (64). Each
  stored batch that issued calls replays as one assistant call group followed
  by its matching results, in stored order, with ids, arguments and redacted
  results as stored. A call without a recorded result gets the flat replay's
  `[tool result unavailable]` error; a result without a call is dropped.
  Thinking-only batches are skipped, the final reply is emitted once, and
  narration the reply content already holds is not repeated. Rows without a
  call batch (legacy, damaged or flat-only traces) use the unchanged flat
  expansion. `ReplayMode::Flat` (`load_generation_context`) still serves CLI
  handoff, Table and Orchestrator.
- **Opening turn.** `normalize_turns` always opens on the first real user
  turn. Leading assistant and tool-result turns are dropped as one unit, so a
  result is never sent without its call. A generated recap is never folded
  into a neighbouring turn.
- **Older excerpts.** When `has_more`, `older_context` is anchored to the
  oldest fetched row, with `OLDER_EXCERPT_LIMITS` (6 recent users, 400 bytes
  per field, 2,000 in total). A failed read keeps the recent page. The store
  reports `first_user_in_recent` when the goal row is also the oldest recent
  entry, so it is listed once. No full-history scan, cache or extra model
  call; stored transcripts are unchanged.
- **Recap from excerpts.** `compact::older_history_recap` writes one
  `[Mesa recap]` turn: the original goal, then the recent earlier
  instructions oldest first, then the older count. It is inserted at the head
  of the window even below the 32k trigger, and only when excerpt text exists.
  The count alone never creates a recap.
- **Folding an earlier recap.** A later compaction reads the recap section by
  section: the goal comes only from the top-level `original goal:` line, and
  indented items keep their own label (corrections, outcomes, tool results,
  errors). Tool text is flattened to one line and stays under the tool label,
  so it can never become the goal or a user note. The carried older count is
  kept, a recap is never dropped whole by the budget, and the goal suffix is
  not repeated on each fold.
- **Skills and attachments.** Skill expansion and attachments use
  `is_prompt_turn`, so a recap or synthetic nudge never receives them.
- **Tests.** `session/gen_ops.rs`: seven stored batches (one call group each,
  oldest digested with `digest_after_tool_turns = 6`), thinking-only and
  unanswered batches, the 64/65-row leading trace, below-trigger recap,
  bare count, and a file-backed close, reopen and cold read, including a
  second chat. `generation/compaction_tests.rs`: a second compaction keeps one
  recap with its labels and does not promote tool text, and the recap and a
  normalized window reach both Anthropic and OpenAI bodies. `mesa-core`
  `store_tests.rs`: `first_user_in_recent` tracks rows, not text. The
  `normalize_turns` expectation that kept a leading tool result was replaced
  by the one-unit drop above.
- **Single window, shared steps (Task 09B.1).** `GenerationContext` fills one
  window only: `stored.rows` for `ReplayMode::Stored` (with `history` left
  empty, so the stored path holds no second flat copy), or `history` for
  `ReplayMode::Flat`. `session::gen_ops::window_turns` runs the stored or flat
  window, the run handoff, `/<slug>` expansion of the last prompt turn and
  Quota Saver. `generation::prepare_outgoing` runs Quota Saver and then Step 3
  compaction (interactive only) before each provider call. `Session::context`
  and `stream` call these, and the replay test calls the same functions.
  The flat fallback, provider configuration, skills, CLI handoff, Table and
  Orchestrator are unchanged.
- **Replay pipeline test (Task 09B.1).**
  `generation/replay_pipeline_tests.rs` writes a file-backed SQLite chat
  through `conv_writer::handle_conv`, closes and reopens it, then appends a
  real Continue and the live placeholder. Both `sixty_four_rows_…` and
  `sixty_five_rows_…` count those two rows. The window goes through
  `window_turns`, `prepare_outgoing` and the OpenAI-compatible builder with
  no network. The serialized body must show: the goal once (as the oldest
  row at 64, or in the recap at 65), the correction and the Continue, no
  orphan result, the oldest of seven recent results digested and the other
  six verbatim in order, and no placeholder, private thinking, repeated
  narration or foreign-chat marker. Stored rows are unchanged afterwards.
  `a_fork_at_the_reply_…` checks that a fork excludes a later parent message.
  `an_unreadable_older_excerpt_…` stores the goal row as a blob, a
  dev-dependency write, so the older read fails and the recent window stays.
  `each_mode_fills_exactly_one_window` checks both modes. At these sizes Step
  3 does not trigger; its trigger is covered by `compaction_tests.rs`.
- **Not in this task.** The local GGUF context size is not plumbed to the
  stream, so a small local window is handled by the confirmed-overflow path
  rather than a verified smaller budget. A native video payload is estimated
  as eight keyframes.

## 13. Task 10A: idle PTY timer and empty generation flush

Idle work is removed from the session actor without changing stream bytes,
cadence or the wire protocol. Only the 4 ms PTY timer and the generation flush
sweep were gated; the 33 ms chat tick, stats, process scans, CI polling,
provider timeouts, UI timers and `mesa-proto` are unchanged.

- **PTY timer gate.** `pty::PtyState::needs_tick` is the single condition for
  arming `PTY_TICK` in `Session::run`. It is true while a synthetic flood has
  ring room (`running && unsent < PTY_RING_CAPACITY`), or while unsent bytes
  can go out on granted credits (`unsent > 0 && credits.available() > 0`). The
  select branch is `if pty_armed`. On each idle-to-live edge the interval is
  `reset()`, so the first tick comes one period after the edge and never as a
  stale catch-up tick.
- **Re-evaluation.** Shell output (`on_shell_output`), ACKs (`on_inbound`),
  flood start and stop, shell replacement (`reset_for_shell`) and reattachment
  (`on_reattach`) all run inside the actor loop, so the gate is recomputed at
  the top of the next iteration. No state changes outside the loop.
- **Unchanged.** The 4 ms active cadence, the four-chunk drain bound,
  `MissedTickBehavior::Skip`, the ring backpressure guard on the shell reader,
  pause accounting, the replay tail (sent history only) and stream identity.
  Every credit or ring mutation is followed by `drain_pty`, so pause transitions
  are recorded where they happen.
- **Backlogs.** A backlog larger than one drain stays armed until it is empty,
  with no further input needed. A zero-credit backlog is not armed and waits
  for an ACK. A full flood ring parks the timer until an ACK frees credits.
- **Flush gate.** `session/gen_ops.rs::flush_generations` returns before the
  seat map and the generation sweep unless a turn has queued stream chunks
  (`gen_needs_flush`) or a chat turn is dirty with its one-second checkpoint
  due. A dirty chat turn therefore still gets its checkpoint after its last
  delta. The table seat map (`table_seat_meta`) is built only when a table seat
  or Chair has queued output (`seat_output_pending`). Final flush on completion,
  error, Stop and reattach is unchanged because `finalize_gen` still flushes
  `pending_stream` itself: chat turns through `flush_pending_stream`, and table
  seats through `table_seat_frame` before settlement (see 10A.1 below).
- **Loop under test (10A.1).** `Session::run` runs the cold-start probes and
  then `Session::drive`, the post-initialization loop with every timer, guard,
  reset and select arm. The loop tests call `drive` on a paused
  current-thread clock, so they exercise the production scheduler. Timers are
  created when the loop starts, not before cold start; the periods are
  unchanged.
- **Predicate tests (kept).** `pty/mod.rs` covers the `needs_tick` cases: a
  first burst beyond one drain, a zero-credit stall with ACK recovery, a flood
  that parks on a full ring and wakes on ACKs, a flood stop that drains with
  ACKs, reattach with unsent bytes and shell replacement. The old
  "sixty seconds" test polled an unchanged predicate 15,000 times and could
  not fail if the `select!` guard was removed; it is now a single predicate
  check (`quiet_shell_is_not_armed`). `gen_ops.rs` covers the idle, queued,
  dirty-checkpoint and table-seat flush predicates.
- **Handler counters (test builds only).** `LoopProbe` counts calls to
  `on_chat_tick`, `on_pty_tick` and `table_seat_meta`. Production behaviour
  does not read it.
- **Sleep and recovery (`session/loop_tests.rs`).**
  `no_shell_sleeps_through_a_simulated_minute` advances 1 819 chat steps (about
  60 s), checkpointing every second: chat ticks progress while PTY handler calls
  and seat-map builds stay at zero.
  `synthetic_flood_wakes_the_pty_timer_and_stop_returns_it_to_sleep` is the
  positive control: four ticks fill the credit window, and after stop and ACK
  the timer stays silent for a simulated minute.
  `stalled_backlog_parks_and_resumes_on_ack_without_a_catch_up_tick` covers
  the full-ring park, zero-credit silence, an ACK that drains four chunks
  before any tick, no tick until one period after the ACK, and a second ACK
  that drains the ring.
  `reattach_replays_the_sent_tail_then_resumes_pending_output` checks that the
  replay is the last 64 KiB of sent history and that pending bytes follow as
  new output on the next tick.
- **Interleave.** `chat_and_seat_output_interleave_with_labels_and_one_final_progress`
  checks seat and Chair labels, rounds and indices, text order around a tool
  line, zero map builds for chat alone, one build for the flush that carries
  seat output, and exactly one `MessageProgress` after the last chat delta
  with no further input.
- **Finish before the next flush.** `finalize_gen` used to return from the
  Table branch with the seat's queued tail still in `pending_stream`, so a
  final delta that arrived before the next 33 ms tick was dropped. Finalization
  now emits that tail through `table_seat_frame`, the builder the flush sweep
  also uses, before `finish_table_seat` settles the seat. Chat finalization
  already flushed its tail. `seat_tail_is_delivered_before_settlement_for_every_ending`
  (with a tool line, sanitized to its label),
  `chair_tail_precedes_the_run_update_for_every_ending` and
  `chat_tail_precedes_stream_finished_for_every_ending` cover completed, failed
  and cancelled endings. The saved seat answer is the output text alone: no
  thinking, no duplicate.
- **Scope limits.** No real shell is spawned in the 10A tests, because a shell
  needs the device or PRoot. Section 14 adds one Linux-only quiet-shell test
  that runs `/bin/sh` directly. The "quiet open shell" in 10A is a flooded PTY stream that
  was stopped and fully ACKed. The proc and reap ticks still read the host
  `/proc` and call `waitpid`. Sections return early in `finalize_gen` and drop
  their queued stream tail the same way; that is outside this task and is not
  changed here.
- **Verification status.** Nothing in this section has been compiled, run,
  formatted or linted locally (AGENTS.md allows only static checks here). The
  CI result: the branch's `Mesa CI` run for `e4fcf4a`, which contains this
  section's code, concluded success (run 50008965730). The earlier runs for
  `7f2de03` (run 50003540010) and `dc55efe` (run 50004009760) concluded failure.
  Counts from the loop tests are simulated handler counts, not device
  performance.
- **Not measured here.** Battery, frame-rate and device idle gains need
  on-device measurements and are not claimed.

## 14. Task 10B: automatic return to Mesa off the actor

- **The stall.** `finalize_gen` used to await the automatic return to Mesa
  on the actor. That return can wait for the serialized shell lock and
  runs a bounded `rish` command (`AUTO_RETURN_TIMEOUT`, 5 s), so no command,
  chat delta, Table seat frame or credit ACK was handled until it finished.
  The 10A.1 rig only proved record consumption and host clearing; it could
  not see this.
- **Decision on the actor, run off it.** `Session::begin_auto_return`
  consumes the same left-Mesa record as before, synchronously: the turn's own
  record, its generation-tagged record, or the untagged slot as
  `should_take_untagged` allows. A user-stopped turn never returns. When a
  return is owed and Shizuku is connected, `start_pilot_return` first
  registers a call with `PilotService::begin_call()` and only then spawns a
  worker that runs
  `return_to_mesa_for_call`. User Stop cancels that registered call, so it
  reaches the return while it waits for the shell lock. The worker reports
  `AuxEvent::PilotReturned { hold, result }`; a panicked or aborted worker
  reports from `ReturnReporter::drop`, so exactly one completion arrives per
  hold.
- **Hold until completion.** While a hold lives its session is busy:
  `Session::session_busy` covers a live turn or a hold and gates
  `send_resolved`, `queue_ops::{steer, drain_session}`, the Table start and
  the Orchestrator start. The turn's keep-alive slot stays held
  (`release_turn(held = true)` only syncs status). Queued and fresh sends
  therefore wait and never overtake the return. A detached hold (its chat was
  deleted) keeps no session busy.
- **Completion.** `on_pilot_returned` removes the hold. A hold still attached
  to a session drains that session's queue once, then the host state is synced
  and the hold's own slot is released. A queued turn therefore takes its slot
  before this one drops it, so the host sees no gap. A detached hold (its chat
  was deleted) drains nothing but still releases its slot here, exactly once.
  A completion whose hold is not pending (duplicate, late, or forgotten by
  teardown) is ignored entirely: it changes no queue, no slot and no status, so
  it cannot disturb a newer run.
- **Fast path.** When no return is owed, `release_turn(held = false)` runs
  the same drain, sync and release as before. Table seats and sections keep
  their "only the last finisher returns" rule.
- **Teardown (one path).** `Session::teardown` runs for `SessionCmd::Shutdown`
  and when either the command channel or the inbound channel closes. It sets
  `tearing_down`, then `cancel_pilot_returns` cancels every tracked return's
  token, all before anything awaits. Only then does
  `finalize_all_generations_cancelled` finalize live turns as cancelled, so
  their tails, checkpoints and records persist as before. `end_pilot_returns`
  comes after that: it releases each hold's slot once and forgets the hold, so
  the worker's late completion finds nothing. While `tearing_down` is set,
  `begin_auto_return` starts no return (a turn that left Mesa during shutdown
  is finalized without one) and `drain_session` dispatches nothing. Teardown
  never awaits a return worker or a slow shell.
- **Deleting a chat.** `orphan_pilot_returns` detaches that chat's holds by
  clearing `session_id`. Each hold keeps its token and its keep-alive slot until
  it completes, so Mesa stays foreground-alive while the return runs. A detached
  hold no longer keeps any session busy and drains nothing. It stays
  cancellable by Stop and by teardown, and it keeps `pilot_returns` non-empty,
  so `restore_backup` still refuses until the completion is applied.
- **Unchanged.** The foreground guard, timeout, fallback and rotation restore
  in `return_to_mesa_inner`. Manual Back (`return_to_mesa`) keeps its
  `stop_active` recovery on a busy shell. Agent `return_to_mesa` keeps
  `recover_shell_holder`, and the automatic return now uses that same
  holder-only recovery. Before 10B a finalize return called `stop_active`
  when the shell lock stayed busy, which also cancelled unrelated live calls,
  such as a CI watch. That no longer happens.
- **Named tests (10B.1, lifecycle and ordering).**
  - `session/loop_tests.rs` (`Rig` drives `Session::drive`; `GateRunner` is
    cancellation-aware and counts commands):
    `a_held_return_to_mesa_leaves_the_actor_answering_other_work` (a health
    probe, another chat's delta and terminal frame, another session's Table
    seat delta, and an inbound ACK that releases PTY bytes all land before the
    gate opens),
    `deleting_a_chat_with_a_held_return_then_shutdown_cancels_it_once`,
    `closing_inbound_while_the_control_sender_is_live_runs_the_same_teardown`
    (awaited exit, no `Rig::stop`),
    `a_live_turn_that_left_mesa_during_shutdown_starts_no_return`,
    `user_stop_still_reaches_a_detached_return_and_releases_its_slot_once`,
    `a_return_that_times_out_completes_once_and_releases_its_slot` (paused clock,
    `AUTO_RETURN_TIMEOUT`),
    `a_quiet_open_shell_sleeps_once_acked_and_wakes_on_new_output` (real
    `/bin/sh` through the Linux Direct launcher on real time: after the ACK the
    PTY tick counter stays flat, new output reaches the shell stream, and
    `StopSessions` reports no survivors).
  - `session/isolation_tests.rs` (the fake writer, through `fixture_with_pilot`):
    `queued_and_fresh_turns_wait_for_a_held_return_then_start_once_in_order`
    (neither starts early, the queued turn keeps its chip, each starts once in
    order, the host edge stays up until the last one, and a duplicate
    completion starts nothing),
    `a_project_switch_during_a_held_return_pauses_the_queue`,
    `a_worker_error_still_releases_the_held_queue_exactly_once`,
    `teardown_cancels_a_held_return_and_never_starts_the_queued_turn` (calls
    `Session::teardown` directly, so the queued start is observed through the
    fake writer, which the loop rig cannot do),
    `an_unknown_completion_never_disturbs_a_newer_run`.
  - `session/pilot_ops.rs`:
    `a_held_return_keeps_its_session_busy_until_its_completion_applies`,
    `overlapping_returns_each_release_only_their_own_slot`,
    `a_stop_before_the_return_runs_refuses_it_and_releases_the_slot`,
    `teardown_cancels_held_returns_and_never_drains_or_double_releases`,
    `deleting_a_chat_detaches_its_return_and_releases_its_slot_once_at_completion`,
    `a_turn_that_left_mesa_during_teardown_starts_no_return`.
  - `pilot/mod.rs`: `user_stop_reaches_an_automatic_return_still_waiting_for_the_shell`
    (a holder keeps the shell lock, so Stop must reach the queued return).
- **Gaps that remain.** No test runs a Table run held alongside a return; the
  seat delta test covers a seat in another session only. The fake writer
  records each turn's start but not the attachments it carries, so the chip is
  asserted on the queued row before release, not at dispatch. A restore refused
  while a detached hold is pending has no direct test. The timeout completes in
  the loop rig, where queued starts are not observable, so it is not paired
  with a queue assertion.
- **Verification status.** Committed as `18b1690` and fixed in `82f4c94` on
  `task-06b-project-isolation`. Nothing was compiled, formatted by rustfmt,
  linted or run locally, because AGENTS.md allows only static checks. CI for
  `82f4c94` (`Mesa CI` run 50014142880) concluded success in every job: quick
  checks, clippy, unit tests, ARM64 payload, web bundle, NDK checks and package
  APK. That run includes the named tests above. The earlier run for `18b1690`
  failed on `cargo fmt --check` and one PTY backlog assertion, both fixed in
  `82f4c94`. The rig's 20 000-check settle limit bounds every wait, and no test
  uses a real device or network. The quiet-shell test runs a local `/bin/sh` on
  the real clock. Device timing is not claimed.

## 15. Task 10C: bounded Draft UI watcher and stale-event rejection

- **Walks run off the poll loop and the actor.** `ui_draft::watcher` runs
  every directory walk, and the snapshot diff, on `spawn_blocking`. The async
  poll loop only awaits. The 750 ms poll and 300 ms settling window are
  unchanged, and walks are strictly sequential: there is never more than one
  walk in flight and never a backlog of scheduled walks.
- **One scan permit, held by the worker.** A `ScanGate` (a one-permit
  semaphore) is owned by `UiDraftSessionState` and cloned into every watcher,
  so a restarted watcher for the same draft waits for an abandoned walk. The
  permit moves into the blocking closure and is released only when the walk
  returns, not when the async side gives up on it.
- **Stopping is prompt and cooperative.** Dropping the `WatcherHandle`
  (`stop_runtime`, a stop for its project, discard, project deletion,
  shutdown) signals the poll loop, which exits at its next await. It does not
  wait for a walk that is already running. The walk checks its cancel flag
  before each directory and each entry. A closed event receiver stops the
  loop the same way, even when nothing has changed. However the loop ends,
  its `Watch` drop sets the worker's cancel flag, so a worker still walking
  stops at its next check even when the handle is still held. The worker
  keeps the shared permit until it returns, so a replacement waits for it.
- **Unusable walks keep the baseline.** A read error on a directory, entry,
  metadata or timestamp makes the walk `Incomplete`, and so does a panicked
  or failed blocking task. An incomplete walk is never compared, so it cannot
  look like mass deletions. The baseline is kept, the next poll retries, and
  the degraded state is logged once per streak, not once per poll. A settle
  walk that is incomplete leaves the pending edit to a later complete walk.
- **Unchanged rules.** Symlinks are skipped (`DirEntry::metadata` does not
  follow them). `DRAFT_SKIP_DIRS` and `DRAFT_META_FILES` still apply. Paths are
  slash-normalised and sorted. `classify_changes` and the action priority are
  untouched. (The revert suppression window that was untouched here was later
  replaced by a file comparison, §17.) The settled state becomes the next baseline
  even when its action is a no-op.
- **Stale events are rejected on the actor.** Every watcher start calls
  `UiDraftSessionState::begin_watch`, which mints a fresh id (never reused).
  The forwarder sends it in `AuxEvent::UiDraftWatch { project_id, instance,
  action }`. `on_draft_watch_event` returns before any effect unless
  `watch_is_live(project_id, instance)`. Every stop clears `watch_live`:
  `stop_runtime`, `stop_ui_draft`, `discard_ui_draft`, `delete_project` and
  teardown. A replacement start calls `stop_runtime` first, so an old watcher
  is invalidated even when the replacement later fails. Events queued before a
  stop, or before a restart of the same project, are dropped when drained.
- **Preview results are bound to their job.** Each `dx serve` and Kotlin
  real-render spawn mints a `PreviewJob` (`ui_draft/runner.rs`) through
  `UiDraftSessionState::mint_job`. The mint happens after the launcher check
  and after the job it replaces has been aborted, so a rebuild within one
  activation gets a fresh identity too. Every preview progress, readiness and
  build-done event carries that identity, and `on_ui_draft_aux` checks it with
  `job_is_live` before any host, UI, disk or database effect. A live identity
  is cleared by `stop_runtime` (replacement, stop, discard, project deletion,
  teardown), by an abort of the Dioxus task on restart, and by an abort of the
  build slot. Toolchain setup shares that slot with the real render. Setup and
  probe progress carries no job and is always delivered. Each identity is
  unique across both engines, so an id names one job.
- **Stop scope.** `stop_ui_draft` acts only when the active draft belongs to the
  named project. Before this change it called `stop_runtime` for any project,
  so a stop for project B killed project A's watcher, host and engines.
- **Not changed.** The wire format (`AuxEvent` is internal), TurnTarget
  activation semantics (`activation` still increments only after a successful
  start), Draft Apply, Git commits, revision storage, and full-project byte
  comparisons. Revision snapshots are still taken from the actor's
  `record_draft_revision`, through `spawn_blocking`.
- **Tests.** `ui_draft/watcher_tests.rs` (paused time, a gated walk, injected
  failures and panics, counters): `walk_skips_ignored_paths_symlinks_and_mesa_metadata`,
  `walk_reports_cancellation_and_unreadable_roots_as_such`,
  `add_edit_and_delete_each_settle_into_one_event`,
  `a_burst_of_edits_settles_into_one_sorted_event`,
  `ignored_paths_and_noop_changes_never_emit`,
  `dioxus_manifest_restarts_and_source_edits_do_not`,
  `mixed_gradle_and_kotlin_changes_take_the_full_build`,
  `a_failed_poll_and_a_failed_settle_never_look_like_deletions`,
  `a_panicking_walk_is_an_incomplete_walk_not_an_empty_tree`,
  `closing_the_event_receiver_stops_an_idle_watcher`,
  `dropping_the_handle_stops_an_idle_watcher_without_edits`,
  `a_held_walk_never_blocks_the_single_thread_runtime`,
  `a_restart_waits_for_the_abandoned_walk_and_never_overlaps_it`,
  `repeated_edits_adds_and_deletes_each_emit_one_ordered_event` (pinned
  mtimes), `a_delayed_worker_reports_nothing_until_it_is_released`, and
  `closing_the_receiver_during_a_gated_scan_cancels_the_worker_and_keeps_its_permit`.
  The helpers wait on the loop's milestones (baseline accepted, poll armed,
  debounce armed, walk incomplete, settled handled, exited) rather than on
  counters. They advance paused time only while the watcher is parked on the
  timer they fire, and every wait is bounded in real time.
  `session/ui_draft_watch_tests.rs` (the real `Session`, sink writer):
  `a_stale_watch_event_records_nothing_and_the_live_one_records_a_revision`,
  `a_stop_for_another_project_leaves_the_live_watch_running`,
  `a_stop_invalidates_events_already_queued_for_its_watcher`,
  `a_restarted_watcher_rejects_the_old_watchers_events`.
  `session/ui_draft_preview_tests.rs` (the real `Session`, detached host, dummy
  bytes, fake channels): `a_ready_from_the_previous_project_never_sets_the_new_drafts_port`,
  `a_real_render_result_from_the_previous_project_never_installs_its_screenshot`,
  `a_rebuild_in_one_activation_drops_the_replaced_builds_results`,
  `a_stop_drops_progress_ready_and_build_results_still_queued_for_the_job`,
  `a_same_project_restart_drops_the_previous_jobs_results`,
  `a_discard_drops_the_discarded_jobs_results`,
  `toolchain_progress_is_not_bound_to_a_preview_job`, and
  `a_job_identity_is_fresh_for_every_spawn_and_never_reused`. Each stale case
  has a current-job control beside it.
- **Verification status.** Nothing was compiled, formatted by rustfmt, linted or
  run locally, because AGENTS.md allows only static checks. CI on
  `task-06b-project-isolation` is the only evidence. Run #520 and #521 were
  cancelled, #522 failed
  `ui_draft::watcher::tests::add_edit_and_delete_each_settle_into_one_event`
  (no watch event within 1000 poll intervals), #523 passed after diagnostics
  alone (the cause of that single failure is not established), #524 failed
  `cargo fmt --check`, and #525 (`e95b7f2`) passed every job: quick checks,
  clippy and dependency bans, unit tests, NDK checks, both payloads and the
  package. Device performance is not claimed. An earlier note here said no CI run
  covered the change; that was true only before the first push and is stale.

## 16. Task 10D: draft revision numbering, publication and history

- **Two numbers.** A draft has a *selected* revision (`current_rev`, the
  snapshot the live tree was last reverted to or recorded as) and a *next*
  number. Edits are compared with the selected snapshot, passed explicitly to
  `commit_draft_revision(draft, parent, rev, label)`. The next number is never
  inferred from `current_rev + 1`. After a revert to 1 and an edit, the new
  revision is 3, not 2 again. An unchanged draft allocates nothing and
  records nothing.
- **Allocation.** `next_revision_number` returns one above
  `max(highest rev-N on disk, highest saved history row)`, using checked
  arithmetic. Names outside `rev-<digits>` are ignored. A listing that cannot
  be read, a symlinked or non-directory store, and an out-of-range name are
  errors, never zero. Gaps are kept.
- **Publication.** The draft's user files are copied into a unique
  `.mesa-revs/.staging-<pid>-<nanos>-<seq>` directory. The copy is checked
  against the walk (same files and lengths) and compared with the selected
  snapshot one file pair at a time, with reads of at most 64 KiB per side. The
  stats therefore describe the exact bytes that are published. The staged
  directory is renamed to `rev-N` only if `rev-N` does not exist. A published
  snapshot is never removed or replaced. Staging is removed on any failure,
  and only that one directory is removed. Symlinks are skipped, as before, and
  never followed as snapshot or store paths. A file name that is not UTF-8 is
  rejected rather than made lossy. `DRAFT_SKIP_DIRS`, `DRAFT_META_FILES` and
  harness files are excluded exactly as before. The line-count convention is
  unchanged. Revision work runs on `spawn_blocking`.
- **Baseline.** `prepare_draft` reuses a draft whose `rev-0` is a real
  directory. A folder with no usable baseline is copied fresh only when it is
  empty, or when its only entry is an empty `.mesa-revs`. Any other folder is
  left untouched and reported as a recovery error. Discard is the only way to
  remove it, and `copy_to_draft` no longer deletes existing files.
- **Database.** `ConvCmd::RecordUiDraftRevision` carries a reply. The
  selected revision (`current_rev`), the in-memory history and the UI advance
  only after the writer confirms the row. `record_ui_draft_revision` uses
  `INSERT … ON CONFLICT(project_id, rev) DO NOTHING` rather than `INSERT OR
  REPLACE`. A retry of the identical row succeeds, and a different row at a
  taken number is an error. The primary key `(project_id, rev)` and the wire
  format are unchanged, and no migration is needed. The saved-history read
  returns `Result`, and a failed read blocks recording rather than being
  treated as empty.
- **Recovery on reopen.** `open_revision_history` saves the baseline for a
  fresh draft. For a resumed draft it adds a row for every snapshot on disk
  that has none, with stats against the nearest lower snapshot. The row's
  summary is "Recovered revision (rev N)", or "Initial draft copy" for rev-0.
  A save that failed after its snapshot was published is therefore recovered
  on the next open. The selected revision is not changed by recovery.
- **Unchanged.** The wire format (`DaemonBody::UiDraftRevisions`,
  `UiDraftRevision`), the schema (`SCHEMA_VERSION = 20`), Draft Apply and its
  Git transaction, and the watcher walk. The revert suppression window was left
  as it was here and is replaced in §17.
- **Tests.** `ui_draft/workspace.rs`: `revert_then_edit_allocates_above_every_existing_snapshot`,
  `an_unchanged_draft_after_a_revert_records_nothing`,
  `stats_compare_with_the_selected_parent_not_the_previous_number`,
  `the_next_number_is_above_disk_and_saved_history_with_checked_arithmetic`,
  `gaps_are_kept_and_an_unreadable_store_is_an_error_not_zero`,
  `an_existing_destination_is_never_replaced`,
  `a_failed_copy_publishes_nothing_and_removes_only_its_own_staging`,
  `a_failed_read_during_the_comparison_publishes_nothing`,
  `comparison_reads_never_request_more_than_one_chunk`,
  `many_files_publish_whole_and_ignored_paths_never_count`,
  `a_draft_with_edits_but_no_baseline_is_preserved_and_reported`,
  `symlinked_snapshots_are_rejected_not_followed` and
  `only_snapshots_without_a_history_row_are_recovered`. Failures are injected
  with `inject_failure` (test-only, per thread). `session/ui_draft_revision_tests.rs`
  runs the real `Session` on a file-backed SQLite writer. A trigger refuses a
  row, and the test checks that the selected revision holds, that the retry
  numbers above the unsaved snapshot, and that reopening recovers it. Every
  revision then restores byte for byte. `mesa-core/tests/ui_draft_tests.rs`:
  `revision_rows_survive_reopen_and_are_never_replaced`.
- **Verification status.** Nothing was compiled, formatted by rustfmt, linted
  or run locally, because AGENTS.md allows only static checks. CI is the only
  evidence. #526 (`08bac5c`) failed `cargo fmt --check` and
  `revision_rows_survive_reopen_and_are_never_replaced`, #527 (`051f0b4`) failed
  clippy and the unit tests to compile (`create_project` needs the
  `ConversationStore` import), and #528 (`3d3d2e8`) passed every job, including
  the package. No device memory or performance is claimed. An earlier note here
  said no CI run covered the change; that is stale.

## 17. Task 10D.1: safe Draft revert and the first edit after it

- **Plan, then stage, then move.** `revert_draft_revision` is
  `ui_draft/workspace/restore.rs`. It inventories the snapshot and the live tree
  (symlinks, `DRAFT_SKIP_DIRS` and `DRAFT_META_FILES` are in neither, so ignored
  content is never touched), compares each live file with its snapshot file
  (length, permissions and bounded 64 KiB reads) and plans only the files that
  differ: live files to move aside (replaced or absent from the snapshot), snapshot
  files to install, snapshot directories to ensure. Planning changes nothing.
- **Unsafe transitions are refused before the first change.** Every component of
  every destination is checked with `symlink_metadata`. A symlink anywhere on the
  path, a directory where the snapshot has a file, a file Mesa does not manage in
  the way, and any special file are errors. A regular file where the snapshot needs
  a directory is accepted only when the plan moves that file aside first. History
  is never followed: a snapshot file that became a link or changed length is
  rejected when it is staged.
- **Private work directory.** The files to install are copied into
  `.mesa-revs/.restore-<pid>-<nanos>-<seq>/new/`. That is outside the watched
  tree (`.mesa-revs` is a skip directory), outside the copy inventory, and not a
  `rev-<digits>` name, so revision discovery and numbering ignore it. A copy that
  fails, here or later, removes only that directory. `old/` receives the live files
  that move aside.
- **Install with rollback.** Live files that are replaced or removed are renamed
  into `old/`, never deleted, and each is checked against what the plan saw
  (length and modification time) once it has moved; a file the user changed
  meanwhile is put back, not overwritten. Directories are created one component at a
  time, each existing one rechecked as a real directory. Each snapshot file is
  renamed into place only if its path is still free. Any failure rolls back newest
  first: installed files return to `new/`, directories this restore made are removed
  when empty, and originals return to their paths. Only then is the work directory
  removed. If rollback itself fails, the work directory is kept and the error names
  it (`... rollback failed (...); originals are kept in <path>`). A successful
  restore removes the work directory, which is the first point where the originals
  are deleted. The draft is never cleared recursively and no directory is removed
  except one this restore created.
- **Echo recognition replaces the three-second window.** `revert_ui_draft` records
  a `RestoreEcho { project_id, watch_id, rev }` only when a watcher is live for the
  project. `on_draft_watch_event` still rejects stale watchers first. When a marker
  exists it applies only if the event's project and watcher match it and the
  selected revision is still `rev`; otherwise it is dropped. The live files are then
  compared with that snapshot (`draft_matches_revision`, harness files excluded as
  in revision stats, bounded reads, `spawn_blocking`). Equal means a pure echo: no
  history, no translator refresh, no Kotlin build; a Dioxus restart still happens
  as before. Different means a real edit, including one in the same event as the
  restore: it takes the normal path and `record_draft_revision` numbers it above
  disk and history with stats against the selected revision. A comparison that
  fails is reported (`Draft change check failed: ...`) and is treated as an edit,
  so no change is discarded for lack of a check. `stop_runtime` clears the marker.
- **Not changed.** Draft Apply and its Git transaction, the wire format, the schema
  (`SCHEMA_VERSION = 20`), the watcher walk and its baseline, revision publication
  and numbering (§16), and stale-job and stale-watcher rejection (§15).
- **Tests.** `ui_draft/workspace/restore_tests.rs`:
  `a_failed_stage_copy_leaves_every_original_and_published_file_untouched` (a
  live-only file, two files to restore, the second staged copy fails through the
  existing `Stage::Copy` fault; live files, ignored output, selected and published
  snapshots and the real project file are unchanged, then a retry succeeds),
  `a_late_install_failure_is_rolled_back_and_the_retry_succeeds`,
  `a_failed_rollback_keeps_the_originals_and_reports_where_they_are`,
  `a_directory_where_a_file_belongs_blocks_the_restore_before_any_change`,
  `a_linked_directory_in_the_way_is_never_followed`,
  `a_linked_file_in_the_way_is_never_followed`,
  `a_snapshot_file_swapped_for_a_link_is_never_copied`,
  `a_file_replaced_by_a_directory_in_the_snapshot_is_restored`,
  `a_failed_directory_swap_puts_the_users_file_back`,
  `a_file_that_changes_after_planning_is_put_back_not_overwritten`,
  `a_restore_keeps_ignored_content_and_leaves_matching_files_alone` and
  `empty_snapshot_directories_are_recreated`. `Stage::Install` and
  `Stage::Rollback` join `Copy` and `Read`; several can be armed at once.
  `session/ui_draft_revision_tests.rs` (real `Session`, file-backed SQLite,
  detached host, no sleeps; revisions 0, 1 and 2, then the real revert to 1):
  `a_pure_restore_echo_records_nothing_and_refreshes_nothing`,
  `a_kotlin_edit_in_the_same_event_as_the_restore_is_recorded_once`,
  `a_kotlin_edit_right_after_the_echo_is_recorded_once`,
  `a_gradle_edit_right_after_a_restore_is_not_discarded`,
  `a_dioxus_echo_restarts_the_preview_and_records_nothing`,
  `a_dioxus_edit_in_the_same_event_as_the_restore_is_recorded_once`,
  `a_dioxus_edit_right_after_the_echo_is_recorded_once`,
  `a_restore_echo_never_crosses_to_another_project_or_watcher`,
  `stopping_the_runtime_drops_a_pending_restore_echo`,
  `a_failed_comparison_is_reported_and_never_discards_the_event` and
  `a_failed_revert_changes_nothing_in_the_draft_or_its_history`. Each edit case
  requires exactly one new revision 3 with stats against 1 (1 file, +1, -0), an
  intact rev-2, no rev-4, and the same history after a SQLite reopen.
- **Remaining limits.**
  - *Crash recovery is manual.* If the process dies mid-restore, a
    `.restore-*` directory remains with `old/` (originals moved aside) and `new/`
    (staged files). Nothing finds, reports or replays it on the next start, and
    the draft may be missing the files in `old/`. The directory is ignored by the
    watcher, the copier and revision discovery, and is never removed
    automatically. The same applies after a failed rollback and, as a logged
    warning only, after a successful restore whose cleanup failed.
  - *Moves are renames, not a transaction.* A replaced file is absent from its
    path between the move aside and the install, so the watcher can observe the
    gap. A file created at a free path between the final check and the rename would
    be replaced. A displaced file edited without changing length or modification
    time is not detected. Permissions are compared through `std::fs::Permissions`
    only. Case-insensitive filesystems and hard links are not specially handled.
  - *Live edits are not blocked.* A turn that writes during a restore is caught only
    by the rechecks above, not locked out.
  - *The echo marker lives in memory.* It is lost on restart, and a watcher started
    later has no echo to ignore. While it is pending, each watch event compares the
    whole draft (bounded reads, off the actor), so the cost grows with the draft
    until a real edit clears it. An event that changes no content is skipped as an
    echo while the files equal the selected revision.
  - *Device behaviour is unverified.* Rename and `fsync` semantics on Android
    storage and in PRoot are not exercised by the Linux tests. Nothing here calls
    `fsync`.
- **Verification status.** Nothing was compiled, formatted by rustfmt, linted or run
  locally, because AGENTS.md allows only static checks; the Rust was formatted by
  hand. The changes are uncommitted and unpushed, so no CI run covers them yet.
  The latest observed CI on the branch is #528 (`3d3d2e8`, success), which does not
  include this work.

## 18. Task 10E: bounded memory during Draft Apply

Apply's memory no longer grows with the number of changed files. Its code moved
to `ui_draft/workspace/apply.rs` (tests: `workspace/apply_tests.rs`); the
user-visible contract of §8 is unchanged.

- **Planning reads only, from digests.** `scan_tree` walks the baseline
  (`rev-0`) and the draft into sorted path records: `BTreeMap<path, Content>`
  where `Content` is SHA-256, byte length and the first-8-KiB NUL flag, read in
  `STATS_CHUNK_BYTES` (64 KiB) chunks. No file body is stored by a scan. The
  draft's skipped symbolic links are recorded as a set. Each changed path is
  then probed in the project (digest only). Every required read completes before
  the first write, so an unreadable file anywhere aborts with zero writes,
  sidecars or deletions.
- **Path records.** A step is a path, an action (`Write`, `Delete`, `Merge`,
  `Sidecar`), the expected project state (`None` = absent, else digest plus
  executable bit) and the planned draft digest. It holds no bytes. Names that are
  not UTF-8, names containing `\`, and duplicate keys are rejected before any
  write, so two different paths never share one key.
- **Execution, one path at a time.** For each step: the target and its ancestors
  are inspected again; the executable bit must match the plan; the project
  content is re-read and must match the planned digest; the draft source must
  still be a regular file with the planned digest (for a deletion: still absent).
  Only then are the verified bytes written. A failure at any check leaves that
  target untouched and is reported per path (`failed_files`, or
  `delete_conflicts` / `conflict_files` for project changes), so no auto-commit
  follows. A written file is re-read and must hold exactly the verified bytes
  before it is reported in `applied_changes` (`pre` and `post` `FileState`).
- **Symbolic links.** A draft link where a tracked file used to be (or above
  one) is never a deletion: the project file is kept and the path is reported in
  `failed_files`. Links are still never followed or applied elsewhere.
- **Bodies are held only for the active path.** `Held` is the one type that owns
  file content, and it counts its capacity in test builds. Writes take their
  parts as slices (`write_staged(writer, &[&[u8]])`), so a text merge writes the
  two markers, the project bytes and the draft bytes without building a merged
  buffer. Peak retained body bytes are therefore at most two bodies (a merge's
  project file and draft file) plus one 64 KiB hashing chunk.
- **Unchanged.** The wire format, `ApplyReport` and `AppliedChange` shapes,
  `SCHEMA_VERSION = 20`, the FNV-1a harness fingerprint (streamed, same
  algorithm), the first-8-KiB binary check, text marker bytes, sidecar naming
  and idempotence, injected-file exclusions, path-scoped Git publication (§8),
  revision storage, Revert (§17), the watcher (§15) and the `ApplyFs` fault seam.
- **Tests.** `workspace/apply_tests.rs`, using disposable folders and per-path
  `FaultFs` hooks counted by open (open 1 is planning, open 2 the execution
  recheck): `unreadable_last_file_aborts_with_zero_writes_sidecars_or_deletions`,
  `late_read_failure_during_execution_leaves_only_that_file_untouched`,
  `draft_file_recreated_before_deletion_keeps_the_project_file`,
  `same_length_draft_edit_after_planning_is_never_written`,
  `changed_executable_bit_leaves_that_target_untouched`,
  `ignored_project_directories_are_never_read_or_touched`,
  `empty_project_file_is_removed_as_a_file_not_as_absent`,
  `draft_link_replacing_a_tracked_file_is_never_a_project_deletion`,
  `ambiguous_draft_names_are_rejected_before_any_write`, and
  `peak_file_body_bytes_do_not_grow_with_the_number_of_changed_files`, which
  compares 4 and 240 changed files at 32 KiB each and asserts the peak is at most
  `2 × 32 KiB + 64 KiB` in both. The existing Apply regressions (conflicts,
  sidecars, repeated Apply, partial failure and retry with Git commit scope,
  symlink conflicts) are kept.
- **Costs and limits.**
  - *Largest-file cost:* about two times the largest changed file for a text
    merge, one time for a write or sidecar, plus a fixed 64 KiB chunk. It does
    not depend on the number of changed files. Path records (about one per
    changed or baseline file: path string, digest, options) are the only cost
    that grows with the file count. No device memory is claimed; the numbers are
    the bounds the test instruments.
  - *Check-then-write window (superseded by Task 10E.1 below).* The recheck was
    immediately before a `File::create` on the path, so a concurrent edit could be
    overwritten. Task 10E.1 replaces that write (see below).
- **Task 10E.1: publication without lost edits.** Each replacement or merge is
  staged in a new sibling file (`.<name>.mesa-apply-<pid>-<n>.tmp`) that is
  created exclusively, so no existing name or link is followed. The staged
  bytes are flushed and synced. The destination is then rechecked (ancestors,
  executable bit, full mode, presence and digest; a text merge compares the
  bytes it holds), and only then is the file published. An existing regular file
  is replaced with `rename`, keeping its exact mode. A name that must be absent is
  published with `hard_link`, which never replaces a name, so a competing creator
  is reported as a conflict. A read-only project file is refused, never made
  writable. Any failure removes the staged file and leaves the destination as it
  was. Post-write verification is unchanged: the file must hold exactly the
  verified bytes before it is reported in `applied_changes`.
- **Lost-edit guard.** The project is checked after the draft is read and again
  after staging. An edit made in either window is kept and reported in
  `conflict_files` or `delete_conflicts`; nothing is overwritten and no auto-commit
  follows.
- **Sidecars.** Each `.ui-draft` name is inspected without following it. A dangling
  or special entry, or a directory, is skipped. An identical regular file is reused.
  A competing creator's file is never replaced; the next numbered name is tried.
  Names (`.ui-draft`, `.ui-draft.<n>`) are unchanged.
- **Baseline.** `rev-0` is validated through `snapshot_dir`, the same plain
  directory check used for every revision.
- **Remaining limits.** A final check followed by `rename` or `hard_link` cannot
  exclude every concurrent change. A writer that changes the destination after the
  last check, but before the rename, is still overwritten. A link swapped into the
  project path in that window is replaced, never written through, because `rename`
  and `hard_link` act on the name itself. A replaced file is owned by the Apply
  process, not by its previous owner. New-file publication needs hard links, so a
  filesystem without them reports a failure. If removing the staged name fails
  after a successful `hard_link`, the path is reported as failed while the
  destination already holds the new bytes. A crash mid-publication can leave a
  `.mesa-apply-*.tmp` sibling behind.
- **Tests (Task 10E.1).** `workspace/apply_tests.rs` adds
  `project_edit_after_recheck_is_kept_and_reported_for_a_write`,
  `target_that_appears_after_planning_is_kept_for_a_new_file`,
  `project_edit_during_a_pending_text_merge_is_kept`,
  `short_write_then_error_keeps_the_original_and_leaves_no_staged_file`,
  `failed_publication_keeps_the_original_and_a_retry_applies`,
  `project_edit_after_staging_is_caught_before_replacement`,
  `new_file_created_before_publication_is_never_replaced`,
  `replacement_keeps_the_exact_mode_of_an_executable`,
  `read_only_project_file_is_refused_and_untouched`,
  `dangling_sidecar_link_is_skipped_and_never_followed`,
  `directory_at_sidecar_name_is_skipped`,
  `competing_sidecar_creator_is_never_overwritten`,
  `identical_competing_sidecar_is_reused` and
  `failed_sidecar_publication_is_reported_and_retry_recovers`. The 4-versus-240
  peak test is unchanged. Its bound still holds: a merge's recheck compares the
  file with the held bytes one chunk at a time, so a merge holds two bodies plus
  one 64 KiB chunk, the same as the contract in the module header.
- **Verification status (Task 10E.1).** Static checks only, as AGENTS.md requires:
  no local `cargo`, `rustfmt` or `clippy` run. The changes are uncommitted and
  unpushed, so CI is the only evidence. Named tests above have not run yet.

## 19. Mesa 11A: stale transport frames stay out of a reconnected WebView

A new `client_epoch` starts a new connection. Before this change, frames from
the old connection could still reach the new one in three places, and each is
now guarded:

- **JS control replay (`static/mesa-bridge.js`).** Control frames buffered before
  `registerControl` carried no epoch. An advance cleared the PTY backlog but kept
  the control backlog, so a replay after registration delivered old controls,
  including an old `ShellSpawned`. Now every buffered control is stored as
  `{epoch, payload}`, and **any** epoch advance (a control or a PTY frame arriving
  first) clears both backlogs. `registerControl` replays one entry at a time from
  the live queue: each entry is checked against the epoch held at that moment,
  and the replay stops if a callback advances the epoch or registers another
  callback, so an obsolete tail is never delivered and nothing is delivered twice.
- **Replaced ports.** The `onmessage` of a port that a newer `mesa-port` hand-off
  replaced returns at once. Its frames belong to a closed connection and never
  advance the epoch or reach a buffer.
- **Rust inbox (`src/bridge.rs`, `src/ui/shell/app.rs`).** Every control frame goes
  through `route_control_frame` first. A frame whose `client_epoch` is not the
  epoch the bridge holds is dropped **before** any `ShellSpawned` effect
  (terminal reset, `PtyResize`) and before `Inbox` insertion. A current
  `ShellSpawned` is still handled synchronously, before the shell's first prompt
  arrives: reset, then one `PtyResize` only when the grid is non-empty. The
  coalescing loop filters its batch with `take_current_batch` before
  `apply_frame`, so frames queued before an advance are never applied. The bridge
  epoch is read only when something is queued, so an idle animation frame makes
  no JS call.

Unchanged on purpose: the 17-byte wire header and the daemon; ACK stamping (an
ACK still carries the epoch of its write and is posted only while that epoch is
current); PTY credits and hidden-page acknowledgements; snapshot recovery,
streaming and terminal reset; the `droppedStale` diagnostic, which still counts
only frames older than the epoch the bridge holds.

- **Tests (JS, `crates/mesa-ui/tests/js/transport.test.js`, `node --test`).** The
  whole production bridge runs in a `vm` context with a fake window, document,
  port pair and xterm stand-in. The named tests are
  `only the current epoch replays after registration, once and in order`,
  `a PTY-first epoch advance discards buffered controls; stale frames stay dropped`,
  `frames from a replaced port are ignored`,
  `a PTY acknowledgement delayed past an epoch advance is never posted`,
  `same-epoch replay keeps FIFO order and never redelivers` and
  `an epoch advance during replay stops delivery of the obsolete tail`.
- **Tests (native, `cargo test -p mesa-ui --bins`).** `bridge.rs` records page
  effects through the `ControlEffects` trait, with no browser call. The named
  tests are `stale_shell_spawned_resets_and_resizes_nothing`,
  `current_shell_spawned_resets_and_resizes_once_and_skips_the_inbox`,
  `shell_spawned_without_a_terminal_size_resets_but_never_resizes`,
  `stale_control_frames_never_enter_the_inbox`,
  `stale_queued_update_is_discarded_before_drain` and
  `current_snapshot_then_delta_drain_in_arrival_order`.
- **Remaining limits.** The controls backlog before registration is still
  unbounded within one epoch, as before; the daemon's send rate bounds it. A
  frame that the batch has already taken is applied in the same synchronous turn,
  so no epoch advance can interleave with it. An xterm write callback that fires
  after a replacement still posts its ACK to the current port, but only when its
  epoch is still current, which is the same rule as before.
- **Verification status (Mesa 11A).** Static checks only: `node --check` on
  `mesa-bridge.js`, `transport.test.js` and `clipboard.test.js`, and
  `git diff --check`. The reproduction was by reading the code paths above, not by
  a run. No `cargo`, `rustfmt`, `clippy` or `node --test` run was done locally. The
  named tests, `cargo fmt --check`, `clippy -D warnings` (host and wasm) and the
  WASM build have not run yet; CI is the first evidence. Device-only checks left:
  a renderer-crash or reattach on a phone, confirming the shell's first prompt
  appears after exactly one `PtyResize` and that no output from the old shell
  reappears.

## 20. Mesa 11B/11C: chat performance (history index, shared rows, streaming summaries)

This pass changes how the UI indexes and shares chat data. It changes no
visible behaviour, no stored data and no wire format. The chat sections it
extends are §9 (Copy exactly one message) and §11 (live activity and quiet
warnings); both keep their rules.

### A. History and scrolling (`ui/chat/chat_pane.rs`, `ui/chat/message.rs`, `model/chat.rs`)

- **One checkpoint index.** `chat_items` maps checkpoints by message id in one
  pass; the first row for an id wins (a duplicate never replaces it). Each
  message costs one probe, not a scan of every checkpoint.
- **Ordering without copies.** Messages, Orchestrator runs and Table runs are
  first reduced to `(created_at_ms, rank, source index)` entries. Rank 0 is a
  message, 1 an Orchestrator run, 2 a Table run, so equal timestamps keep
  messages, then runs, then tables, and a stable sort keeps source order inside
  each kind. The entries are sorted only when they are not already ordered.
  Only then are rows cloned, so inputs may arrive unsorted.
- **Shared, reused rows.** A row is an `Arc<MessageView>`. The pane keeps a
  `RowCache` of the rows it built last time and reuses one when its message is
  equal (a full compare, so a same-id edit with unchanged length or timestamp
  still differs). The cache is rebuilt from the rows actually shown each render,
  so a replaced message or a switched session releases its old rows.
- **Narrow row subscriptions.** `MessageRow` reads `usage_footer_enabled` and
  the row's `sent_thumbs` through `use_memo`. A memo notifies the row only when
  its own value changes, so an unrelated app write leaves a settled row alone.
  The memo's attachment names are captured once; a message id keeps its
  attachments for life. `ChatPane` still reads the whole `AppModel`, so it
  runs on each app write and rebuilds the (pointer-cheap) item list. Props
  compare the shared `Arc` by pointer first, so rows do not re-render.
- **Trailing flag and paging.** `is_last` is set only on a trailing message.
  The `has_more` floor and the stable order are unchanged. `model/chat.rs`
  `apply_page` builds one set of loaded ids and keeps the loaded copy of any
  overlapping row, so it is linear in page plus loaded rows.
- **Effect.** The scroll effect still re-pins on every stream delta and app
  write, and still drives search jumps and older-page loading. It drops the
  unused collected lengths and totals; reading the signals is what subscribes.

### B. Streaming, tools and Summary (`model/mod.rs`, `chat/blocks.rs`, `ui/chat/*`)

- **Shared completed blocks.** `StreamingDoc.completed` holds `Arc<Block>`.
  A delta clones the doc by copying pointers, so settled block HTML is never
  copied and a completed block's props stay equal across ticks.
- **Shared live trace.** `StreamingMessage.tool_trace` is an `Arc<Vec<_>>`,
  copied on write only when a tool event changes it. A live row carries it as
  `MessageView.live_trace`; `MessageView::tool_calls()` reads it (or the
  persisted trace) and `shared_calls()` hands it to `LiveActivityLine`. A text
  delta therefore copies no tool arguments or results. `apply_finished` clears
  `live_trace` when the turn settles.
- **Buckets and summaries.** `tool_pill_buckets` indexes the marks once: the
  first mark per call id wins, a mark past the end is clamped, and a call with
  no mark (a replay) lands in the final bucket. Calls are borrowed, and
  `group_summaries` computes one small `GroupSummary` per bucket (text, glyph,
  failed) that a completed block takes as a prop.
- **Summary sheet.** `timeline_entries` groups thinking steps by the tool they
  precede in one pass, keeping source order, legacy reasoning filtering and
  the existing `thought-<tool>-<n>` keys. Tool entries name their call by
  index; the sheet reads a call's request and response only when its detail
  is open. Live text, the open detail, Back, the quiet line and activity are
  unchanged.
- **Unchanged.** Incremental Markdown, stable block ids, open fences, sanitized
  HTML and code Copy (`chat/blocks.rs`); session matching, reattach prefixes and
  exactly-once finalization (`model/chat.rs`, `ui/shell/app.rs`).

### C. Verification (native `mesa-ui` tests, `cargo test -p mesa-ui --bins`)

Each production helper is checked against a test-only reference at 10, 100 and
500 messages (and at 0, 1, 100 and 500 tools for the buckets and the Summary):

- `chat_pane`: `index_matches_the_reference_scan_at_every_size` (ties across
  kinds, unsorted input, mixed sessions, a paging floor, missing, reverted and
  duplicate checkpoints), `ordered_input_is_not_resorted_and_unordered_input_sorts_once`,
  `unrelated_setting_change_copies_no_message`, `same_id_edit_with_equal_length_still_appears`,
  `session_switch_releases_the_old_rows` and
  `changed_checkpoint_updates_its_pill_without_copying_the_message`.
- `message`: `buckets_match_the_reference_at_every_size` (missing, duplicate and
  past-the-end marks, a ghost mark, replayed calls), `live_trace_buckets_like_the_settled_trace`,
  and `summaries_cover_only_non_empty_buckets_and_count_failures`.
- `steps_sheet`: `timeline_matches_the_reference_at_every_size` (blank steps,
  steps past the last tool, forward and reversed input) and
  `legacy_reasoning_leads_and_thinking_only_turns_have_no_calls`.
- `model`: `apply_page_prepends_only_unloaded_rows_at_every_size` and
  `a_reply_streams_while_history_changes_and_settles_once`, which covers
  thinking-only updates, an unfinished fence, out-of-order results by id,
  shared block and trace handles, a history page mid-stream and a duplicate
  finish.

The counters (`lookups`, `sorts`, `heavy_copies`) count work, not renders or
phone frame rate. A render or FPS claim needs a device run, which this pass
did not do.

### D. Known limits

- The Summary sheet still copies the open message once per sheet render
  (`found.cloned()`); the copy is bounded to that one row and only while the
  sheet is open.
- A streaming row copies its own `MessageView` each delta (the content and
  thinking text change), but not its tool trace or completed blocks.
- Dioxus `use_memo` is assumed to notify subscribers only when the memoized
  value changes. The crate sources are not vendored, so this is confirmed by
  CI and a device run, not by reading them here.
- Not compiled here. Formatting was done by hand to rustfmt defaults; CI's
  `cargo fmt --check` and `clippy -D warnings` are the first evidence.

## 21. Mesa 11D + 12: chat ordering and streaming rows, progress indexing, OpenCode Go models

This pass changes no screen layout, no wire frame and no migration. Schema
stays `SCHEMA_VERSION = 20`. Each part can be tested on its own. Sections 20
(chat performance) and 9 (Copy exactly one message) keep their rules.

### A. Chat ordering and live rows (`ui/chat/chat_pane.rs`, `ui/chat/message.rs`, `ui/chat/steps_sheet.rs`)

- **Retained order.** `RowCache` keeps the lightweight keys `(created_at_ms,
  rank, source index)` of the last build and their sorted result. When the keys
  are unchanged the sorted order is reused and nothing is sorted. A change to a
  timestamp, a reorder, the paging floor, a kind filter or the active session
  changes the keys and sorts once. Unsorted input whose keys match the previous
  build is never sorted again.
- **Live display copy.** `live_display` builds a streaming row's display copy
  field by field with an empty `tool_trace`. It shares the stream's live trace by
  `Arc` and never clones the persisted trace. It applies only when the stream
  entry belongs to the same session. `live_view` (message rows) and the Summary
  sheet both use it. The Summary sheet borrows the stored row, so a streaming row
  is never cloned first.
- **Known limit.** A settled row in the Summary sheet is still copied once per
  sheet render, as before. It is bounded to one row while the sheet is open.
- **Tests.** `chat_pane`: `warm_cache_keeps_the_order_across_unrelated_updates`,
  `moved_inputs_resort_once_and_match_the_reference` (and the §20 tests).
  `message`: `replayed_deltas_never_copy_the_persisted_payloads` (a seeded replay
  of 200 deltas over a resumed turn with 40 persisted calls of 4 KiB arguments
  and results, through `live_display`), and
  `settled_rows_and_other_sessions_get_no_display_copy`.

### B. Progress writes and full-text indexing (`mesa-core/src/sqlite/messages.rs`, `schema.rs`)

- `messages_fts_au` is `AFTER UPDATE OF content`, so it fires for any statement
  that names `content`, changed or not. `update_message_progress_impl` reads the
  persisted `content` and `thinking` of the streaming row inside its transaction,
  then writes:
  - nothing, when both match (identical progress changes no row);
  - both fields, when `content` differs (search is re-indexed);
  - `thinking` only, through `UPDATE_MESSAGE_THINKING_PROGRESS`, when only
    thinking differs. `content` is absent from its SET clause, so no re-index.
  - nothing for a finalized or missing row (the `status='streaming'` guard is
    unchanged).
- Comparing with persisted values, not with the last value sent, means a write
  that failed earlier is repeated. Checkpoint cadence (`gen_ops.rs`
  `flush_generations`), tool events, finalization, crash recovery and search are
  unchanged. No migration is needed for V20 databases.
- **Tests** (`mesa-core/tests/store_tests.rs`, file-backed SQLite, a probe trigger
  counting `UPDATE OF content` and every row update): `progress_indexes_changed_text_with_fts5`
  (mid-stream search, identical repeats, thinking-only, an equal-length correction
  that replaces the old hit, reopen, late progress after finalize),
  `progress_indexes_changed_text_with_the_like_fallback` (the same steps with
  `fts_available=0`), and `progress_repairs_persisted_content_that_drifted_from_the_stream`.

### C. OpenCode Go model refresh and selection (`session/models_ops.rs`, `session/app_ops.rs`, `provider/gateway.rs`, `mesa-ui/src/model/selection.rs`, `mesa-core/src/pricing.rs`)

- **Four lists, kept apart.** The bundled defaults (`provider/catalog.rs`) are the
  fallback. The remote catalog is the last successful refresh of one provider.
  Manual ids stay in `provider_configs.custom_models`, which a refresh never
  writes. Saved selections (default and session models) are never rewritten.
- **Remote catalog storage.** One `app_meta` value, key `remote_model_catalogs`,
  holds a JSON object keyed by provider id: `{ endpoint, models }`. `endpoint` is
  a 16-hex-character SHA-256 prefix of the models URL, so neither the base URL
  nor a credential in it is stored or logged. A catalog is used only while the
  provider's current endpoint has the same fingerprint, else the bundled defaults
  apply (a base-URL change falls back). Reads use the existing `GetMeta` command,
  so a restart and a snapshot see the same list without a new schema.
- **Refresh rules.** `fold_refresh` replaces a provider's remote list only for a
  successful, non-empty response. Errors (`HTTP 429 (rate limited)`, other HTTP
  codes, network errors), empty responses and responses with no recognisable ids
  keep the last good list, and the notice says so. Other providers' entries are
  never touched. Ids are trimmed, deduplicated, sorted and bounded to 200.
- **Obsolete responses.** `RefreshGuard` numbers requests per provider. A
  response is applied only when its request is still current, and only when the
  provider's endpoint is unchanged. A newer refresh or a provider configuration
  save makes older in-flight requests obsolete, and they are dropped silently.
- **Legacy upgrade.** Earlier builds merged remote ids into `custom_models`. Those
  entries are ambiguous, so they are kept as manual choices. No migration
  removes them, and a refresh never removes them either.
- **Picker.** `is_non_chat_model` (embedding, rerank and moderation names) keeps
  non-chat ids out of the chat choices. Saved ids are not deleted, and the saved
  default always stays in the list. A manual id that overlaps the catalog is shown once.
- **Gateway.** `provider/gateway.rs` is unchanged in behaviour. The test
  `every_listed_and_unknown_id_has_one_consistent_route_and_dialect` checks that
  each listed id and an unknown id has one route, that the tool-schema dialect and
  the request URL both follow it, and that unknown ids keep the OpenAI fallback.
  `x-opencode-session` stays derived from the Mesa session id.
- **Pricing.** `Billing::Unpriced` (persisted as `unpriced`) marks metered usage
  with no known price. A price is known only from an explicit override, or from a
  built-in vendor prefix for a non-OpenCode provider (`price_is_known`). OpenCode
  model names are never price evidence, and `:free` / `-free` names are not
  treated as free. An unpriced turn records `$0` cost, shown as `price unknown`
  in the footer and `Unpriced` in `billing_label`, never as `$0.0000` or free.
  The USD rollups add no value for unpriced turns.
- **Tests.** `models_ops`: `two_refreshes_replace_the_remote_list_and_drop_removed_ids`,
  `duplicates_and_blank_ids_are_dropped_before_storing`,
  `errors_rate_limits_and_empty_responses_keep_the_last_good_list`,
  `an_invalid_response_shape_reads_as_empty_and_keeps_the_list`,
  `obsolete_requests_are_superseded_by_newer_ones_and_config_changes`,
  `restart_keeps_the_catalog_without_the_url_and_a_new_endpoint_falls_back`,
  `a_catalog_never_leaks_into_another_provider`. `selection`:
  `non_chat_ids_leave_the_chat_choices_but_stay_saved` (manual overlap, a legacy
  manual id and a saved non-chat default) and `classifies_non_chat_models_by_their_name`.
  `pricing`: `unknown_prices_are_unpriced_not_free_or_zero`. `gateway`:
  `every_listed_and_unknown_id_has_one_consistent_route_and_dialect`.
- **Sample ids.** The user-observed list is used only as offline fixtures in
  these tests. It is not the catalog. The bundled catalog is unchanged.

### D. Verification status

- Not compiled or run here (AGENTS.md: CI only). Formatting was done by hand to
  rustfmt defaults; `git diff --check` is clean and no added line exceeds 100
  columns. CI's `cargo fmt --check`, `clippy -D warnings` and `cargo test` are the
  first evidence.
- Not covered: unsupported thinking-effort handling per OpenCode model (the
  gateway's effort mapping was not changed or tested), capability labels
  (vision, tools) for unverified models, and a device check of the OpenCode
  picker and the offline restart. No FPS or battery claims are made.

## 22. Mesa 12.1–13: chat subscriptions, durable model refresh, model/request alignment, browser smoke test

### A. Chat subscriptions (`ui/chat/message.rs`, `ui/chat/steps_sheet.rs`)

- **Settled rows read nothing.** `live_display_with` takes a lazy stream accessor
  and calls it only for a `Streaming` row. `live_view` and the Summary (`summary_view`)
  both use that boundary, so a settled row returns its stored form before any
  `Signal` read and never subscribes.
- **Measured by reads, not renders.** The tests count accessor calls:
  `settled_rows_never_read_the_stream`, `a_settled_summary_reads_nothing_and_shows_the_stored_row`
  and `finishing_a_turn_stops_the_stream_reads`. Positive controls:
  `a_streaming_row_reads_the_stream_once_and_shows_its_live_text` and
  `a_streaming_summary_reads_once_and_shows_its_live_text`.

### B. Durable model refresh (`session/models_ops.rs`, `conv_writer.rs`, `session/app_ops.rs`)

- **Absent is not broken.** No stored catalog means an empty map with the bundled
  fallback and no notice. A read error or an undecodable value is logged and shown
  as the bundled fallback. The display path never writes.
- **Acknowledged saves.** A successful refresh is sent to the writer as
  `ConvCmd::CommitModelRefresh`, which returns a `RefreshOutcome`. Only `Saved`
  shows "saved" and emits the provider patch. `Kept` means the response was a
  failure and nothing was read or written. `Unsaved` means the database rejected the
  write, or the stored value could not be read, and the last list is kept.
- **Other providers are protected.** An unreadable stored value is never folded or
  overwritten. A stored value that never decodes blocks refresh writes for every
  provider until that value is cleared. No automatic repair exists. This is a known
  limit.
- **Key changes invalidate refreshes.** `set_provider_key` supersedes the provider's
  in-flight refresh through `RefreshGuard::supersede`. A result that arrives after a
  key clear or removal is dropped and saves nothing.
- **Logging.** Keys, base URLs and raw payloads are not logged. The endpoint stays
  the 16-hex fingerprint.
- **Tests.** `models_ops` uses file-backed SQLite, a rejected write (a `BEFORE
  UPDATE`/`INSERT` trigger on `app_meta` that calls `RAISE(ABORT)`), a fault store for a
  read failure, two providers and a reopen. `model_refresh_tests` covers the actor
  path: `a_result_delayed_past_a_key_clear_is_dropped_and_saves_nothing`,
  `saved_refreshes_are_announced_for_both_providers_and_survive_a_restart`,
  `a_rejected_save_is_announced_as_unsaved_and_a_retry_saves`,
  `an_unreadable_catalog_is_announced_as_unsaved_and_left_in_place` and
  `a_base_url_change_drops_a_result_for_the_old_endpoint`. The read-failure path is
  exercised only through the fault store, not a real SQLite read error.

### C. Model choices and requests (`mesa-proto/src/effort.rs`, `mesa-ui/src/model/selection.rs`, `ui/sheets/model_picker/pages.rs`, `mesa-runtime/src/provider/{openai,anthropic,gateway}.rs`, `generation/mod.rs`)

- **One effort rule.** `effort_support(provider, model)` decides both the picker and
  the wire. `NotSent` covers local GGUF, Anthropic ids without thinking, and known
  non-reasoning OpenAI-style ids. For those the effort row is hidden and no
  `reasoning_effort` or `thinking` field is sent. `Unverified` covers Gemini and
  unknown ids. The level is sent as chosen, and the picker labels it "Effort support
  for this model is unverified". `effort_on_the_wire_matches_what_the_picker_offers`
  checks the agreement.
- **Clamping.** `XHigh` is sent as `high` on OpenAI-compatible adapters. `Off` sends no
  effort field.
- **HTTP 400 recovery.** The thinking rung is decided from the request body actually
  built (`request_sends_thinking`), not from the requested level. Dropping thinking
  keeps tools (`dropping_thinking_after_a_rejection_keeps_the_tools`). HTTP 429 maps to
  `GiveUp` (`a_rate_limit_never_drops_thinking_or_tools`), so it is not retried with
  the same request.
- **Non-chat ids.** Embedding, whisper, dall-e, rerank and moderation names are kept
  out of chat choices, role choices and automatic fallback. A saved non-chat
  selection is kept as stored, not rerouted or deleted, and is not offered as a new
  choice. The user changes it by picking a chat model.
- **Offline sample.** The 37 user-listed ids are fixtures only (`SAMPLE` in
  `selection.rs` and `gateway.rs`). Nothing in the sample is marked available or
  verified. There are 34 chat ids and 3 non-chat ids (`gemini-embedding-2`,
  `qwen3-embedding-8b`, `text-embedding-3-small`). Each adapter's tool call, tool
  result and next request is simulated offline
  (`the_offline_sample_round_trips_a_tool_call_through_its_adapter`).
- **Billing.** `final_billing` applies the unpriced guard in one place. OpenCode
  `:free` and `-free` names are metered, and priced only by an explicit override.
  Other providers' `:free` remains free. `opencode_free_suffixes_are_metered_and_unpriced_unless_overridden`
  and `unpriced_turns_read_price_unknown_and_a_priced_turn_shows_its_cost` cover both
  suffixes, the override and the footer.
- **Not done.** Tool and vision labels. The picker has no surface for them, and
  adding one is UI scope outside this pass.

### D. Browser smoke test (`crates/mesa-ui/tests/browser/web_smoke.mjs`, `.github/actions/web-bundle/action.yml`)

- **Where it runs.** The web-bundle composite action runs it right after
  `scripts/stage-web-assets.sh` and before the rootfs download, so a broken bundle
  fails before the large download. It adds no lane, no second bundle build and no
  APK test hook. The package job's direct-rebuild path uses the same action and runs
  the same check.
- **What it checks.** It serves `android/app/src/main/assets` under `/assets/`, the
  prefix the WebView loader uses. It waits for `#composer-input`, opens
  "Choose model and run mode", waits for "Manage providers", closes the sheet through
  `.sheet-close`, and confirms the composer and chooser return.
- **Failure stages.** Each failure names its stage: `missing-assets`, `wasm-startup`
  (uncaught page errors and WASM-related console errors), `missing-asset` (any 404
  under `/assets/`), `network-isolation`, `composer`, `picker-open`, `sheet-close`,
  `composer-return`, and timeouts (90 s for startup, 20 s for each step).
- **No provider traffic.** Every request that leaves the smoke server is aborted, and
  that fails the run.
- **Tooling.** The runner's preinstalled Chrome or Chromium drives the page through
  `playwright-core@1.52.0`, installed with `--no-save` under `$RUNNER_TEMP`. It is not
  added to the repository's dependencies. If no browser is found, the step fails
  clearly.

### E. Verification status

- **Static only.** Nothing was compiled or run here, per AGENTS.md. `node --check`
  passed on `web_smoke.mjs`. Added Rust lines were checked for width, and one line
  over 100 columns was wrapped. The YAML edits were not parsed, because no YAML parser
  is available on this device. `git diff --check` and the grep and symbol audits are
  the remaining static checks.
- **CI is the first evidence.** `cargo fmt --check`, `clippy -D warnings`, the
  workspace and `mesa-ui` tests, the `mesa-core` purity gate and the new browser
  smoke step have not run.
- **Phone checks remaining.** A picker check on a real OpenCode model for effort rows
  and the unverified label; a restart with a stored catalog; a stream on a
  long chat to confirm settled rows stay quiet; and one WebView run of the composer
  and picker flow.

## 23. Mesa 12.1–13 follow-up: keep the user's picker choice, guard the send, label capabilities

### A. Explicit choices survive refresh, restore and reopen (`mesa-ui/src/model/selection.rs`)

- **Only a fresh chat gets the fallback.** `ensure_selection` keeps an explicit API
  selection, meaning a non-empty provider and model on an API provider or on an open
  chat. This holds when the model has left the catalog, the key is removed or the
  provider is disabled. The automatic fallback runs only for an empty selection or an
  unknown route on a fresh chat. CLI harness selections keep their earlier rule.
- **Nothing silently moves.** `ProviderUpdated`, `ActiveSession` and `apply_snapshot` all
  reach the same rule, so a catalog-only model on provider A is not replaced by the
  first eligible group on provider B on refresh, restore or reopen.
- **Tests.** `a_dropped_catalog_model_keeps_its_route_on_refresh_and_reopen`,
  `a_removed_key_keeps_the_route_and_never_moves_to_provider_b`,
  `a_fresh_chat_still_takes_the_first_eligible_group` and
  `a_fresh_chat_falls_back_to_the_keyless_local_provider`. Each reproduces provider B
  listed first. Snapshot restore is covered through the same `ensure_selection` call,
  not through a snapshot fixture.

### B. The send is guarded (`AppModel::send_block_notice`, `ui/chat/composer.rs` `turn_fields`)

- **One rule for every send.** `send_block_notice` refuses a saved non-chat id
  (embedding, rerank, moderation, whisper, dall-e), using the same
  `is_non_chat_model` as the picker, and refuses an API route whose provider has no
  usable model. A model that only left the catalog is still sent, which keeps
  unknown-model routing. CLI harness selections are never blocked by this guard.
- **Every path goes through `turn_fields`.** Submit, queue, steer, Orchestrator start
  and attachment-only turns all call it. A refused send keeps the draft, the attachment
  chips and the queued items, sets a composer notice and opens the model picker when a
  sheet can open.
- **Automatic fallbacks cannot bypass it.** An unset Orchestrator role resolves to the
  active chat ref (`sectioned::pipeline::resolve_role`), so a non-chat top selection
  would reach a role. The guard runs before `StartSectionedTurn`, which closes that path.
  Table seats come from `pick_groups`, which excludes non-chat ids. The Chair falls back
  to the chat selection only when there are no seats, and `validate` rejects that case.
- **Daemon boundary.** The daemon does not enforce this rule for other clients. That is a
  known gap, and a follow-up should add a check at `SendTurn` if another client appears.
- **Tests.** `a_saved_embedding_id_is_blocked_until_an_explicit_chat_choice` runs the
  saved ID, then an explicit chat selection. `a_cli_harness_selection_is_never_blocked_by_the_guard`
  is the harness control.

### C. Tool and image labels in the picker (`model_picker/single.rs`, `selection.rs`)

- **Shown beside the selected model.** `selection_notes` returns the lines shown under the
  connected list. They are the send block, the unlisted notice, and
  `Tools unverified · Images unverified` for an API selection. They do not depend on the
  effort row, so they still show when effort controls are hidden.
- **Only verified support is claimed.** `model_capabilities` reads `VERIFIED_CAPABILITIES`,
  which is empty. Every model is therefore unknown, and no `supported` wording appears
  until a source is added. The 37 offline ids stay fixtures in `SAMPLE`, and
  `an_unknown_model_reads_tools_and_images_unverified` checks that none of them is marked
  verified.
- **Not done.** CLI harness selections show no capability line, because the brief covers
  the OpenCode and API picker. The browser smoke test only checks that the picker opens
  and closes, so it does not check these labels.

### D. Verification status

- **Static only.** Nothing was compiled or run here, per AGENTS.md. `git diff --check` is
  clean, and no added line is wider than 100 columns. Rust was formatted by hand to rustfmt
  defaults, including the 60-column chain and call-argument widths, so `cargo fmt --check`
  is the first formatter evidence.
- **CI is the first evidence.** `cargo fmt --check`, `clippy -D warnings`, the `mesa-ui`
  tests (the new cases above) and the browser smoke test have not run.
- **Phone checks remaining.** On a device: remove a catalog-only model from a provider that
  is not first and confirm the chat stays on it after a restart; remove a key and confirm the
  composer notice and the picker line; send with a saved embedding id and confirm the draft
  and chips survive; and confirm the Tools and Images line on an OpenCode model with effort
  hidden.

## 24. Mesa 14: Pilot Live (Preview) with Shizuku

Settings → Phone control gains **Pilot Live (Preview)**: find one control on the current
app's screen and outline it for about two seconds. Nothing is tapped, typed or scrolled.
The feature adds no permission, no input injection and no screenshot. Rust owns the run
and the one screen read; Kotlin only draws the pill and the outline and forwards presses.

### A. Shared matcher (`mesa-proto/src/pilot_live.rs`)

- `interpret_live_target` trims and collapses whitespace, drops format characters, and
  removes a leading ASCII-case-insensitive `Find` or `Tap` only when a label follows. Any
  other text is literal, in any language. Empty input and input over 64 characters are
  refused with an inline reason.
- `match_live_label` compares normalized labels exactly (Unicode lowercase, no substring or
  prefix matching). Several labels on one control count once. A label found only on disabled
  controls is reported as `Disabled` and never chosen.
- `describe_live_outcome` gives one distinct sentence per outcome. The Settings "Try demo"
  (`mesa-ui/src/ui/menu/settings.rs`, `DEMO_CONTROLS`) uses the same matcher, so a demo and
  a real preview agree on what a target means.
- Wire types are append-only: `PilotLiveEdit*`, `PilotLiveStart`, `PilotLiveStop`,
  `PilotLiveVoice` (ClientBody) and `PilotLive(PilotLiveView)` (DaemonBody).

### B. Run flow (`mesa-runtime/src/pilot/live.rs`, `session/pilot_live_ops.rs`)

1. **Start** refuses, with a reason and no device work, when the label is empty or over 64
   characters, Shizuku is not connected, Pill On is off, or a preview is already running. The
   microphone is released first. The run is then **admitted synchronously** (`admit_live_run`):
   the busy check and the owner registration happen under one lock, so there is no gap between
   "is Pilot busy?" and "Pilot is now busy". A refused admission says so and nothing runs.
2. **Coordinated admission** (`pilot/stop.rs`, `PilotService::admit`). A Pilot Live owner
   (`pilot-live:<run id>`) is admitted only when no other Pilot call or owner is live. Agent
   `Request` and `Bridge` admissions are refused while a Pilot Live owner is live. Neither side
   cancels the other. `Direct` calls (Stop, return to Mesa, the self-test) are not gated. The
   owner is released on every exit, including a panicking task, and only by its own generation.
3. **Keep-alive** is taken at admission (`keepalive_begin`) and released by the run's single
   `PilotLiveFinished` (`on_pilot_live_finished`). The reporter always sends exactly one finish.
4. **Shell warm-up** runs in the foreground (`warm_up_for`). It is timed separately from the
   press-to-outline timing (both in `log::debug!`).
5. **Pill.** `pilot_live_show` carries "Switch apps, then press Point here". The pill sends
   `live_shown` **once per run**; its later text changes (the Reading hint) do not repeat it. A
   repeated acknowledgement is ignored, so it never re-enables Point here or moves Inspecting
   back to Waiting. No acknowledgement within 3 s ends the run as `PillMissing` without a read.
6. **Point here** is accepted for 30 s. **No screen read happens before the press.** The pill
   disables Point here after its press; a repeated press is ignored in Rust too.
7. **One read.** The fingerprint is the foreground package (from the `mResumedActivity` or
   `topResumedActivity` lines: exactly one package, otherwise refused), the effective size
   (`wm size`, where an override wins), and the default display's `mCurrentOrientation`
   (`dumpsys display`, or `unknown`). `user_rotation` is not read. The run takes one fingerprint,
   one `timeout 6 uiautomator dump`, then a second fingerprint. A difference in any field ends the
   run as `ContextChanged`.
8. **Parsing and candidates** (`parse_live_tree`, `live_candidates`). Oversized input, a missing
   or cut-off `<hierarchy>`, more than 5000 nodes and an empty hierarchy are refused as
   `ScreenIncomplete`. A label is a candidate only when its node and its control are both of the
   **foreground package**, shown (`visible-to-user` is not `false`), outside password fields and
   their subtrees, on screen, and not Mesa, Shizuku or Android/system UI. The control is the node
   itself when clickable, else its nearest clickable ancestor within three levels. **Plain text
   with no clickable parent is not a target.** Labels match Unicode-exactly, and one control counts
   once. A disabled control is reported as `Disabled` and never chosen.
9. **Outline.** One clear match sends `pilot_live_outline`. The run waits for `live_drawn`, which
   the overlay sends only after the outline's **first draw pass** (a pre-draw listener), not when
   the view is added. No acknowledgement within 1 s ends the run as `OutlineUnavailable`, and the
   overlay is removed. A drawn outline holds for 2 s, then the run ends as `Found`.
10. **Every exit** hides the pill and outline, removes the run's dump file, drops the call,
    releases the owner and sends one `PilotLiveFinished`. Stop, screen-off and rotation cancel only
    this run's token.

Every host callback and request carries the run id. Kotlin and Rust both refuse a request for any
other run, so a late acknowledgement cannot draw or clear the current run.

### C. Voice, Stop and host wiring

- **Pilot Live microphone** is `PilotLiveSpeech.kt`, separate from the chat `SpeechShim`: its own
  recognizer, its own permission request code (8; chat uses 7) and its own capture id. It uses the
  on-device recognizer only. API 31 and later are required (`createOnDeviceSpeechRecognizer`); from
  API 33 the device must also report `isOnDeviceRecognitionAvailable`. Anything else reports an
  error. The default (network) service is never used as a fallback. Missing language data, denial,
  recognizer error and a 12-second listen limit each report one error. The recognizer is created
  and destroyed on the main thread.
- Callbacks use the kind `pilot_live:<capture>:<event>`. Rust accepts only the current capture.
  Start, Stop, backgrounding (`onStop`) and teardown (`onDestroy`) cancel the owned recognizer, and
  a capture still listening is reported once as an error so Rust clears Listening.
- **Overlap is refused both ways.** A chat voice start is refused while a Pilot Live capture holds
  the microphone, including its permission wait. A Pilot Live start is refused while a chat
  recording or listen is active. A preview that is waiting for Point here holds no microphone and
  does not block chat voice.
- **Edits win.** A final transcript fills the target only if the target and label were not edited
  since that capture began; otherwise it is dropped. A transcript never starts a run.
- **Labels are used as they stand.** The target is interpreted once (a leading `Find` or `Tap` is
  removed, once). A label edited by hand is literal (`validate_live_label`), so "Find Me" looks
  for "Find Me" and "Find Find My Device" looks for "Find My Device".
- **Stop is bound to its run.** The pill's Stop sends `live_cancel:<run id>` and hides the pill
  at once. It never sends the global `stop`. The global Pilot Stop still cancels every Pilot owner
  through the existing policy.
- **Pill Off** hides a live pill and outline (`PilotOverlay.setEnabled(false)`) and cancels the run
  (`set_pilot_overlay(false)`).
- Kotlin adds no JNI symbol. Acknowledgements and presses go through the existing
  `nativePilotAction`; speech goes through `nativeSpeechEvent`.
- Host requests: `pilot_live_show`, `pilot_live_hide`, `pilot_live_outline` (`MesaService` →
  `PilotOverlay`), `pilot_live_voice_start` and `pilot_live_voice_stop` (`MainActivity` →
  `PilotLiveSpeech`).

### C2. Safety rules

- No command in a run contains `input`, `am start`, `monkey`, `pm uninstall`, a tap or a
  swipe. `live_tests.rs` checks every command a run sends.
- Labels, XML and speech text are never logged. Rust logs carry timing lines only, in
  `log::debug!`. The Kotlin shims log exception class names only.
- The dump path is built from a validated 16–64 character hex run id, never from user text.

### D. Verification status

- **Static only.** Nothing was compiled, linted, formatted or run locally, per AGENTS.md. The
  checks done are `git diff --check`, a grep audit of symbols and host names on both sides, and
  a line-length check of the changed Rust.
- **Unit coverage written, not run.** `pilot_live.rs` (`validate_live_label`, matcher); `pilot/live_tests.rs`
  (no read before Point here, one dump after duplicate presses, zero input commands, exact and
  Unicode matching, ambiguity, the `topResumedActivity` form and the two-package refusal, an empty
  hierarchy, plain text and a hidden or password subtree, a foreign package, a missing draw
  acknowledgement as `OutlineUnavailable`, a switched app, a Mesa-front screen, an unreadable
  screen, a missing pill, the 30-second expiry, and Stop during the dump and during the hold);
  `session/pilot_live_ops.rs` (refusals, competing starts in both orders, a repeated `live_shown`
  after Point, stale and repeated presses, a late result from another run, a stale or edited voice
  result, chat voice overlap, a hand-edited label, and the keep-alive slot released once).
- **Android-only checks not done** (no device here): the on-device recognizer on API 31–33 and its
  language-data errors; `dumpsys display` reporting `mCurrentOrientation` in this format on real
  devices (a missing line falls back to `unknown`, which is then compared by size only); the
  first-draw acknowledgement timing; the pill at narrow widths and in landscape with insets and RTL;
  Pill Off, lock and rotation on device; press-to-first-draw timing.
- **CI evidence:** none yet. The remaining CI checks are `cargo fmt --all -- --check`,
  `clippy --workspace --all-targets -- -D warnings`, the workspace tests, the browser smoke step,
  and the APK build.

### E. Known limits

- No Android Live Update notification for a preview run. Only the floating pill shows its state.
- `PilotLive` is pushed on every change and on reattach. It is not part of `AppSnapshot` replay.
- The outline is drawn on the default display only.
- An overlay permission revoked during a run is noticed at the next show or outline draw, not at
  once.
- On API 31–32 the recognizer is created without the `isOnDeviceRecognitionAvailable` check, so a
  missing on-device language pack surfaces as a recognizer error instead.

## 25. Mesa 15: Pilot Live session (opt-in, bounded, user-authorized)

**Authorization.** The user authorized a separate, opt-in, bounded multi-step Pilot session.
It is recorded in `AGENTS.md` (Mesa 15). Pilot Live (Preview) in §24 stays read-only and is
unchanged. This section covers only the session.

### A. Scope and invariants

- **Opt-in, default off.** Settings → Phone control gains a **Live session** row beside Preview.
  It shows the model, destination, voice readiness, Shizuku, Pill On and overlay access, and each
  missing item has a setup fix.
- **Bound to one app.** The user presses **Use this app** on the pill. No screen or audio is read
  before that press.
- **Reviewed plan, then one Run.** A planner proposes a short plan. The user reviews it and presses
  Run once. Corrections replace the plan and need a fresh Run.
- **One decision per turn.** A planner answers with exactly one JSON object. Batches, prose, code
  fences, unknown fields, raw coordinates and shell text are refused (§25 B).
- **Every check is in Rust, for every model.** The gate (§25 C) runs outside the model.
- **Limits.** A task stops at 8 actions or 2 minutes. A session ends after 2 idle minutes or 10
  minutes total, and Stop is always reachable.
- **No forbidden actions.** Sending, deletion, payments, credentials, permissions, installs and
  security changes are left to the user, and the gate refuses them whatever the plan says.
- **Consent.** Remote and CLI routes need consent bound to the app and route. A local route never
  leaves the device and needs none. A route or app change revokes consent and clears context.
- **Transport.** Kotlin stays a thin OS shim. Logic stays in Rust. `WebMessagePort` is the only app
  transport, and no cleartext or fallback transport is added.

### B. Planner decision parser (`mesa-proto/src/pilot_decision.rs`)

- `parse_pilot_decision` accepts exactly one top-level JSON object with one `action`:
  `tap` (`id`, a whole number from 0 to `u32::MAX`), `scroll` (`direction`: `up` or `down`),
  `ask` (`question`), `answer` (`text`) or `done` (`text`).
- Text fields are trimmed, non-empty, at most 512 characters, and free of control characters
  other than newline and tab. The whole reply is at most 4 KiB.
- The refusal is a typed `DecisionError` and never echoes the model's text.
- Fenced or prefixed JSON is refused, not repaired. This is deliberate: a reply that only
  parses after repair is not a complete decision.

### C. Session gate (`mesa-core/src/pilot_live_session.rs`)

- `LiveSession` is synchronous. The caller passes `now_ms`, so tests run on a fake clock. No
  tokio, reqwest, jni or platform code is involved.
- **Plan review.** `replace_plan` stores normalized labels. A tap or scroll outside the next
  approved step returns `Verdict::NeedsApproval` and pauses. The user must approve that exact
  step with a fresh pill tap (`approve`). Approvals cover one step and are revoked by any task
  end.
- **Observation-scoped ids.** A decision names the observation the planner saw (`based_on`). A
  mismatch is `StaleObservation`. Tap ids resolve only inside that observation. The input carries
  its run, request and observation ids, and results are matched on the same ids.
- **Target checks before input.** A tap must name an enabled, labelled control, unique by
  normalized label. A label with a forbidden word (`is_forbidden_label`, whole-word) is refused.
  The app and display (size and orientation) must match the task's start, and an unreadable
  screen is refused.
- **Results.** `record` takes `Performed`, `NotPerformed` or `Uncertain`. `Uncertain` and
  `NotPerformed` end the task, and nothing is retried. A result for another run or request is
  stale and changes nothing. After a performed input, the gate checks the app and display again.
  Two unchanged screens in a row stall the task. The same action on the same screen is a cycle.
- **Input suspended.** Speech onset suspends input (`SpeechActive`). Pause stops new input until
  an explicit resume on a fresh read. An input already in flight still gets its result.
- **Task versus session.** A task ends with a refusal or a completed answer. Either way the plan
  and approvals are cleared and the session returns to review. Stop, the 2-minute idle limit and
  the 10-minute total end the session.

### D. Choices made without the user (review these)

- A refused tap that names an unknown or ambiguous control ends the task rather than asking the
  planner again. A wrong id is treated as a sign of a confused planner.
- The forbidden-word list is a floor. It is small on purpose, and it can only be widened in code.
  The word list in `FORBIDDEN_WORDS` is the single place to change it.
- `complete_task` keeps the session open for a follow-up. A follow-up needs a new plan and a
  new Run press, and it reuses consent for the same app and route.

### E. Runtime wiring (Mesa 15.1, one production path)

The typed session is connected end to end in code. It has not been compiled, linted, formatted or run.

- **Frames** (`mesa-proto/src/frames.rs`, appended last): `ClientBody::PilotSessionStart { task,
  provider_id, model_id }`, `PilotSessionAction { run_id, verb }`, `PilotSessionRefresh`, and
  `DaemonBody::PilotSession(PilotSessionView)`. `PilotSessionView` carries no task text, screen text
  or model output.
- **Actor** (`session/pilot_session_ops.rs`): readiness (Shizuku connected, Pill On), then route
  binding, then admission through `admit_live_run` under the `pilot-live:` owner (so Preview and
  session work refuse to overlap). The route is bound to one exact provider and model:
  - Local: the model must be an installed GGUF file, and the managed loopback server is ensured
    before each turn.
  - API provider: must be enabled, must have its key when it needs one, and must use an `https`
    endpoint. The consent text names the provider, model, host and billing.
  - CLI harnesses (`agy`, `claude`, `dsh`): listed in the picker but refused with the reason.
  The worker's events come back as `AuxEvent::PilotSessionView` and `AuxEvent::PilotSessionEnded`.
  Only the current run is applied. Stop cancels the run's token. A panicking worker still reports
  one failed end, and the keep-alive slot is released once.
- **Worker** (`pilot/session_run.rs`, off the actor): one bound app per **Use this app**, then the
  consent step (remote routes only), then one plan from one read, then review, then the step loop.
  Each step does a fresh read and one planner decision, and the gate judges it. An input is outlined,
  rechecked against the same target, sent once, and read again. The check text is matched on the
  fresh screen.
- **Planner** (`pilot/session_planner.rs`): one text-only adapter for every route. Each turn is an
  isolated generation with a system and a user message only. There is no chat history, tool set,
  attachment or Pilot handle. Only text deltas are kept. The client uses no proxy and follows no
  redirect, and the Local route pins the loopback endpoint.
- **Kotlin** (`PilotOverlay.kt`, `MesaService.kt`): `pilot_session_show/hide/outline/outline_clear`
  draw the pill, its steps and buttons, and the outline. Presses go back as
  `session_<verb>:<run>` through the existing `nativePilotAction`. No new JNI symbol is added.
- **Settings** (`mesa-ui/src/ui/menu/settings.rs`): a Live session panel under the Preview panel,
  with its own task draft, a model picker, Start, the phase's presses, Stop, and the status, route,
  consent and steps lines. It sends `PilotSessionRefresh` on mount.
- **Web smoke** (`crates/mesa-ui/tests/browser/web_smoke.mjs`): the panel is visible, and Start stays
  disabled for an empty task. The step makes no provider call.

### F. Tests (statically written, not run)

- Worker, with a scripted screen (`session_run_tests.rs`): two exact taps then a verified answer;
  no read and no send before Use this app; a remote route sends nothing before Share; Decline sends
  nothing; a repeated planner key is refused; an unknown control id stops the step; an out-of-plan
  step waits for its own approval; Stop during planning cancels it; Pause sends nothing; Scroll down
  and check again reuses the check and needs a fresh Run; two idle minutes end the session; each
  phase's presses; a tap keeps its target only when label, bounds and uniqueness still hold.
- Gate (`mesa-core`): stale done or answer judged by stage first; `finish_task` on the fresh
  observation only; a check-only plan runs without input.
- Parser and review (`mesa-proto`): duplicate keys refused at every depth; review format limits.
- View and prompt (`mesa-runtime`): control ids, unreadable screens, the check rule, hostile labels
  escaped in the prompt.
- Actor helpers (`pilot_session_ops.rs`): endpoint host shown in consent without path, query or
  credentials; the verb map; fixed end lines. Planner (`session_planner.rs`): the client builds
  without proxy or redirect, and a remote planner pins its endpoint and model.
- Frames: postcard round-trips for the three client bodies and `DaemonBody::PilotSession`.

### G. Gaps (open)

- No fake-host test drives a real frame through the actor to the worker, and no fake provider stream
  checks the planner's HTTP behaviour. Exact routing is tested at the adapter's accessors only.
- The Settings panel shows the refusal text but has no inline setup buttons (Check Shizuku, Pill On,
  model setup). The spec asks for them; they are not built.
- Voice to fill the session task is not built. Only typing is.
- The Local airplane-mode check is not built.
- Remote endpoints must be https. A plain-http custom endpoint is refused, so a LAN endpoint cannot
  be used for a session.
- The session has no restore beyond `PilotSessionRefresh` on mount. A run that is still live when the
  WebView reattaches shows the last state the actor holds.
- The follow-up plan is deterministic (Scroll down, then the same check). The planner does not
  choose it.
- Pause during an outline ends that task rather than resuming it.

### H. Verification

- **Static checks only, per AGENTS.md.** `git diff --check`, a 100-column check on the new and
  changed Rust, `node --check` on `web_smoke.mjs`, and a read-through of each test against the code.
- **Not compiled or run.** `cargo fmt --check`, clippy with `-D warnings`, the test suite, the
  `mesa-core` purity gate and the APK build have not run. These are the first evidence and have
  not been run.
- **CI evidence:** none. Nothing is committed or pushed by this work, so no pipeline has run.
- **Device:** not tested. A phone check is needed for overlay placement, the outline position,
  `Use this app` after an app switch, and the Stop path on a narrow screen.

### I. Mesa 15.2: app binding, review facts and prompt fixes (static only, uncommitted)

Base: `3e5833f` (CI run 50173808953 succeeded on that SHA). Nothing in this section is committed,
pushed or compiled. It has been checked by reading and `git diff --check` only.

**Changed**

- **App switch (`pilot/session_run.rs`).** The bind captures the foreground package, screen size
  and rotation once, on Use this app. This is the immutable binding. Before, `read_screen` checked
  only that the foreground was stable across a dump, so a switch to another app still passed, and
  the plan could be sent to the planner before any gate check.
  - `read_screen` refuses a foreign read before taking the dump, and again after it. A read that
    changed during the dump is discarded. Both return `Unread::Foreign` or `Unread::Unreadable`.
  - A foreign read calls `leave()`, which cancels the call and the interrupt. `run()` then ends the
    session as `Failed(APP_CHANGED)`, clears the outline and hides the pill. The gate's stop clears
    approval and consent.
  - `confirm_binding()` reads foreground metadata only, with no dump. It runs before every provider
    request in a step, and immediately before every input, tap or scroll.
- **Early done.** A planner `done` or `answer` cannot finish reviewed steps that have not run. The
  decision is refused, nothing is sent, and the task stops.
- **Pill facts (`pill_payload`, `PilotOverlay.kt`).** The payload carries `app`, `route`, `consent`
  and `check` lines, and each value is sanitized to one line of at most 600 characters, with
  control characters (including line breaks and tabs) turned into spaces. A value can therefore
  never add an `action` or `step` line. Kotlin shows these lines in a scrollable area (150dp,
  hidden when empty) with locale text direction. Values are set with `setText` only.
- **Consent host (`session/pilot_session_ops.rs::endpoint_host`).** The host is shown, bracketed
  for IPv6. The port is shown only when it is not 443. Path, query and credentials never are.
- **Planner prompt (`pilot/session_prompt.rs::PLAN_SYSTEM`).** A label the person named can be
  planned even when it is not on the first screen. The check is the text the person wrote. The
  planner invents no label, and the gate still resolves every label on a fresh screen.
- **Unattended continuation (`generation/mod.rs::continue_budget`).** An unattended turn gets its
  own budget only when it asked for one. A zero request (the Pilot planner: one bounded, complete
  reply) stays zero. Table and Orchestrator turns, which pass the default, are unchanged.

**Regression tests (written, not run)**

- `session_run_tests.rs`: a switch before Share (zero foreign dumps, zero provider requests, zero
  input, a closed session); a switch during the dump (discarded, no provider request); a switch
  after the plan, at Run (no input); a switch before Plan again (no new request). Each asserts that
  no marker from the other app appears in a provider request or a pill payload. Also an early done
  that cannot finish reviewed steps, and the pill payload with injected line breaks and tabs.
- `session/pilot_session_ops.rs`: host and nondefault port cases, including bracketed IPv6.
- `generation/mod.rs`: a zero continuation budget stays zero when unattended.

**Not covered (open, in this order of risk)**

1. **Not compiled.** `cargo fmt`, clippy with `-D warnings`, the tests, the purity gate and the APK
   build have not run. The first CI run is the first evidence for every item in this section.
2. **Review IDs.** The single-use, run-task-phase-step review id is not built. Presses still carry
   only the run id and verb. Stale or duplicate presses are handled only by the phase checks.
3. **Session view.** Grouping text and descendants by the clickable control, and checking the
   ancestors' visibility, ownership and sensitivity, is not built. The hostile-label tests are
   not written.
4. **Outline and input timing.** The blind 700 ms outline hold is kept. There is no draw
   acknowledgement, no bounded visible hold and no stale-acknowledgement check. The binding check
   runs before the rish slot is taken, not after it.
5. **Focus watching.** Checks happen at boundaries (before and after dumps, before a request, before
   an input). There is no background watch for lock, Pill Off or permission loss while a command
   is pending.
6. **Ambiguous windows** are not rejected at bind. Unknown geometry and excluded packages are
   rejected, as before.
7. **Stop visibility.** On a narrow screen the buttons sit in a sideways strip, so Pause or Stop can
   be off-screen. RTL and narrow-screen checks have not been done.
8. **Pilot picker and endpoint.** Binding the picker by stable provider, model and effort, the
   exact-endpoint and no-fallback checks in `GenerationPlanner`, and the exact-GGUF Local rule are
   not changed or verified in this pass.
9. **End-to-end fake host.** No test drives a start frame through the actor, the worker and
   `GenerationPlanner` with a fake transport and a fake clock. `web_smoke.mjs` is not extended for
   review, Stop or reattach.
10. **Phone check.** Not run.

### J. Mesa 15.3 (partial): press ids, stable model choice, Stop on every pill (static only, uncommitted)

Base: `09a4b7b`. This pass delivers the input-binding and picker items below. It does **not** deliver
the rest of the 15.3 brief; see K. Nothing is compiled, linted, formatted or run here.

**Changed**

- **Single-use press ids** (`mesa-proto/src/pilot_session.rs`, `frames.rs`, `pilot/session_run.rs`,
  `session/pilot_session_ops.rs`, `PilotOverlay.kt`, `settings.rs`). Every view the worker shows
  mints a new `PilotSessionView.press_id` (a counter per run) and a `press\t<id>` line in the pill
  payload. Every verb except `stop` and `pill_failed` must carry the id of the view it was pressed
  from: Settings sends `PilotSessionAction { run_id, verb, press_id }`, the pill sends
  `session_<verb>:<run>:<press>`. `stop` and `pill_failed` need no id and always reach the run.
- **The actor's `PressGate`** opens on the worker's latest view and closes on the first accepted
  press. A duplicate, an id from an earlier view and a press without an id are all dropped before
  the worker sees them. Each phase, step and shown set of buttons therefore has its own id. A
  composite run/task/phase/step id is **not** built; the per-view counter is what exists.
- **Worker drops mid-call presses** (`guarded`). Previously a press that arrived during a device or
  planner call was queued and replayed at the next wait. It is now dropped, except Pause and Stop,
  which were already handled. This is the brief's "drop stale approvals instead of queuing them".
- **Stop is on every pill.** WaitingForApp and WaitingForConsent gained a Stop button. The test
  `the_pill_actions_match_the_phase` now expects it.
- **A refused Start keeps the live run.** While a run is live, a refused Start only changes the
  message. Before, it replaced the view with an empty one, which hid the live run's buttons until a
  refresh.
- **Stable model choice** (`mesa-ui/src/model/pilot.rs` `SessionModelOption::key`,
  `ui/menu/settings.rs`). The Live session model select keys each option by provider id and model
  id, not by list position. It starts on the chat's model when that model is selectable, else on the
  first selectable option. A picker refresh keeps the choice on the same model. The daemon still
  validates the provider, the key, the endpoint and the local file at bind (§25 E).

**Tests (written, not run)**

- `session/pilot_session_ops.rs`: the gate accepts an open id once, refuses stale and empty ids,
  lets a newer view replace the open id, and closes on an empty view. The host action splits into
  verb, run and optional press id.
- `pilot/session_run_tests.rs`: the pill payload carries `press\t3`; the WaitingForApp pill lists
  Stop.
- `mesa-proto/tests/phase1.rs`: round-trips for the new `press_id` fields.

**Static checks only.** `git diff --check`, a 100-column check on the changed Rust, and a symbol
audit of the press format on both sides (`press_id` in Rust, `press\t` and `pressSuffix` in Kotlin,
the JNI path unchanged and uncapped).

**Risks to check on the phone and in CI**

1. A button can go dead if an accepted press produces no new view. Every accepted press is expected
   to end in a `show()`. That is checked by reading the worker, not by running it.
2. The `guarded` change drops presses instead of replaying them. Test `Pause`, `Stop` and a double
   `Run` in CI.
3. The chained `options…find…or_else` in `PilotSessionPanel` was written by hand for rustfmt. It
   needs `cargo fmt --check`.

**K. Mesa 15.3 items still open after the first pass (superseded by M; L and M list what was added since)**

- **Typed and Hands-free modes, with readiness rows** (§1). No mode frame, no readiness list, no
  fix buttons. The existing refusal messages still name each missing item.
- **Live speech** (§2 and §25 A "voice"). No `MesaService` microphone foreground type, no
  `RECORD_AUDIO` request, no pre-roll or silence detection, no Whisper path, no `speech_onset`.
  `PilotLiveSpeech.kt` remains Preview-only.
- **Model routes** (§3). Effort is not passed through `GenerationPlanner`. The Local exact-GGUF hold
  and the no-fallback rule are not changed. The agy, Claude Code and dsh isolated single-turn
  adapters are not built, and those harnesses are refused with a reason.
- **Input gaps** (§4). The session view is not grouped by clickable control, the ancestor and
  sensitivity rules are not built, and the blind 700 ms outline hold stays. There is no draw
  acknowledgement, no bounded hold and no rish-slot recheck. Focus is checked only at boundaries.
- **Verification** (§5). No fake host drives a start frame through the actor, the worker and
  `GenerationPlanner`. `web_smoke.mjs` is not extended for mode, readiness, Stop or reattach.
- **Phone check.** Not run.

### L. Mesa 15.3 continued: draw confirmation, readiness, truncation, speech core (static only, uncommitted)

Built on top of J. Nothing here is compiled, linted, formatted or run.

**Added**

- **First-draw confirmation for the outline** (`PilotOverlay.kt` `awaitSessionDraw`,
  `session_run.rs` `act`, `await_draw`, `rect_signature`, `pilot_session_ops.rs` `drawn`).
  After it adds the outline, the pill sends `session_drawn:<run>:<left top right bottom>` from a
  pre-draw listener, as Preview does for `live_drawn`. The worker drains stale confirmations,
  posts the outline, and waits up to `DRAW_WAIT` (1 s) for the same rectangle. Only then does the
  700 ms hold start. No confirmation in time ends the step with "The outline was not drawn.
  Nothing was sent." Test: `an_outline_the_pill_never_draws_sends_no_tap`. The test pill confirms
  by default.
- **Readiness rows** (`pilot_session.rs` `PilotReadiness`, `PilotSessionView.readiness`;
  `pilot_session_ops.rs` `readiness_rows`, `emit_pilot_session`). Rows: Shizuku, Pill On, Speech
  model, Microphone. Each non-ready row has one fix line. The Microphone row is always not ready in
  this build. Refresh re-probes Whisper, and the probe's answer refreshes the rows
  (`voice_ops.rs` `on_whisper_probed`). The model row is shown in Settings from the picker choice.
- **Speech setup check** (`devtools/mod.rs` `whisper_detect_script`). Detection now needs
  `whisper-cli` and the model file at `WHISPER_MODEL_PATH`, since transcription needs both.
- **Hands-free status** (`settings.rs`). Typed is on. Hands-free is off, with the reason from the
  Microphone row. Start from a voice needs no typed task only once the microphone service exists.
- **CLI route refusals** (`pilot_session_ops.rs` `cli_route_refusal`). Each harness (agy, Claude
  Code, dsh) has its own reason. Its isolated single-turn adapter cannot be verified in this build,
  so the route stays off. No coding harness is run.
- **Truncation** (`pilot/session_view.rs`, `SessionRead.truncated`). If a control limit dropped
  controls, the read is unreadable and no tap is decided from it. If a text limit dropped text,
  visible text still proves presence, but absence is `Unreadable`, never `NotVisible`. Tests:
  `a_read_that_dropped_text_proves_presence_but_never_absence` and
  `a_read_that_dropped_controls_is_unreadable_for_taps`.
- **Speech core** (`mesa-core/src/pilot_speech.rs`). A pure, synchronous utterance detector on
  16 kHz mono PCM16. Pre-roll 300 ms, silence end 700 ms, minimum speech 250 ms, hard cap 10 s,
  chunk limit 200 ms, per-detector utterance ids, and `reset` on Stop. Also a canonical WAV encoder.
  Tests cover silence, pre-roll, a short burst, the cap, a refused oversized chunk, reset, ids and
  the WAV header. It is not wired to a capture, a worker or a transcriber yet.
- **Browser smoke** (`web_smoke.mjs`, `pilot-session-readiness`). The readiness block shows,
  Hands-free reads "off", and Recheck is present.

**Still open at the end of L (superseded by M, which records what was built and what remains)**

1. **Hands-free end to end.** Needed: a Kotlin capture service (RECORD_AUDIO, the microphone
   foreground type, AudioRecord 16 kHz) and a new JNI chunk symbol with `MesaNative.kt` and
   `jni_host.rs` kept aligned. Also needed: the worker consuming audio in every wait, `speech_onset`
   and `speech_end` gating input, transcription through the existing `transcribe_recording` with
   the WAV written and deleted, and a start that takes no typed task. None of this is built.
2. **Effort** is not passed through `GenerationPlanner`, and the exact-endpoint, no-fallback and
   exact-GGUF hold rules are not re-verified in this pass.
3. **Fake-host end-to-end test** through the actor, the worker and `GenerationPlanner`, with fake
   provider streams, is not written.
4. **Session view grouping.** Each control's label already comes from its nearest clickable
   parent, and hidden, password, disabled and foreign subtrees are excluded. The composite run,
   task, phase and step press id is not built; the per-view counter is what exists.
5. **Focus watching** during lock, Pill Off and permission loss is not built.
6. **Phone check.** Not run.

### M. Mesa 15.3 final pass: Hands-free, route checks, composite press ids, focus (simulated; CI and phone pending)

> **Superseded by N:** the permission and start text in A (`ACTION_SESSION_MIC_START`, mic start at
> run start) is replaced by the prepare / start / release split in N.B.

Supersedes the open lists in K and L. Nothing here has run on a phone. Every result is
**simulated** (host tests and CI) until the phone check in M.6 is done.

**A. Hands-free voice pipeline** (`mesa-core/src/pilot_speech.rs`, `session/pilot_session_ops.rs`,
`pilot/session_run.rs`, Kotlin shims)

- **Capture (Kotlin, thin).** `PilotSessionMic.kt` reads 16 kHz mono PCM16 in 3 200-sample chunks
  from `AudioRecord` (`VOICE_RECOGNITION`) on one thread and calls
  `MesaNative.nativePilotAudio(run, bytes)`. It decides nothing. `MesaService` starts it only
  after promoting the foreground with `FOREGROUND_SERVICE_TYPE_MICROPHONE` added (`micRunId`).
  The manifest declares `FOREGROUND_SERVICE_MICROPHONE` and `specialUse|microphone`.
- **Permission.** Rust sends `pilot_session_mic_start`. The service asks the activity
  (`pilot_session_mic_prompt`), which requests `RECORD_AUDIO` with request code 9. A grant starts
  the service with `ACTION_SESSION_MIC_START`. A denial sends `session_mic_denied:<run>`, and the run
  ends with a reason. `pilot_session_mic_stop` releases the microphone on every run end.
- **Rust listener.** `on_pilot_audio` decodes the chunk (`pcm_samples`: whole samples, at most
  6 400 bytes) and pushes it through `UtteranceDetector`. Onset sends `SpeechOnset`. The worker maps
  it to `Pause`, so the run pauses before any tap, and Resume is refused while speech continues
  (`Hearing.speaking`). End and discard send `SpeechEnd`, which the worker ignores.
- **Transcription.** Each utterance is written to `voice/pilot-<run>-<id>.wav`, transcribed with the
  existing `transcribe_recording`, and the file is removed. Transcriptions are serialized
  (`whisper_gate`). Only the newest utterance id counts (`Hearing.latest`).
- **Spoken text.** The transcript goes into a shared latest-wins slot, and `Heard` tells the worker
  to take it. The actor accepts it only in Listening, Review or Finished (`phase_hears`). A spoken
  `stop` ends the run as Stop. The worker uses a spoken task (Listening, or a new plan from Review
  or follow-up) or a correction (Review). The exact phrase `Scroll down and check again` asks for
  another read after a check.
- **Start.** `ClientBody::PilotSessionStartHandsFree{provider_id, model_id}` (appended last) starts
  with no typed task. It needs the speech model. Typed Start still needs a task.
- **Lock.** Screen-off (`ACTION_SCREEN_OFF`, a screen-off receiver registered only during a
  Hands-free run) sends `session_locked:<run>`. That ends the run with a reason, as does a microphone
  failure (`session_mic_failed`).

**B. Composite press ids and focus**

- **Press id.** `PilotSessionView.press_id` is now `<plan>.<performed>.<phase>.<view>`, from the
  worker's `plan_no`, `performed`, the phase name and `press_seq`. The actor still accepts only the
  open id, so an id from an older plan or view is dropped.
- **Focus.** Once an app is bound, `next_command` checks its metadata every `WATCH_EVERY` (2 s)
  while the worker waits in Listening, Review, Paused or Finished. A different app or display ends
  the run with the existing `APP_CHANGED` text. Reads and taps still check the binding as before.

**C. Route checks (`pilot/session_route_tests.rs`)**

- Each API route is checked on the adapter's wire request, with no device: Anthropic
  (`x-api-key`), OpenAI-compatible (`authorization: Bearer`), custom (the same adapter) and Gemini
  (`x-goog-api-key`). Each request must stay on its bound endpoint, carry the model, carry the key,
  and send no `tools`.
- Two loopback tests run a real `GenerationPlanner` turn. The first checks the pinned path, the bound
  key and the returned text. The second checks that a 302 ends the turn and that the redirect target
  is never contacted.
- **Not verified in this pass:** the Local GGUF route (bind checks the exact installed file name, but
  no test starts `llama-server`), the Gemini and Anthropic planner turns over a fake server (wire
  shape only), and the agy, Claude Code and dsh routes (refused with a reason, unchanged).
- **Effort is not passed through.** Live planner turns use each provider's default thinking level
  (`ThinkingLevel::default()`). The effort picker does not reach a Live session yet.

**D. Simulated tests added** (CI runs them; none has run yet)

- Worker (`session_run_tests.rs`): a Hands-free run listens, then plans the spoken task; a spoken
  correction in Review plans again; a lock ends the run with no tap; speech onset pauses a running
  step before its tap; a change of app while reviewing ends the run with no tap; the press id has
  four parts naming plan 1 and the review phase; spoken-text acceptance.
- Actor (`pilot_session_ops.rs`, `hands_free_tests`): verb mapping and reasons, the spoken stop and
  the phases that take speech, PCM decoding bounds.
- Readiness: the Microphone row never blocks a start.
- Protocol round-trip for `PilotSessionStartHandsFree`.
- Browser smoke: the disabled Start Hands-free button is shown with the readiness block.

**E. Gaps that remain**

1. **Microphone readiness** is not checked up front. Android asks at start, and a denial ends the
   run with a reason.
2. **Shizuku loss while watching** is noticed only at the next read, as before.
3. **Chat and Hands-free share one guest WAV path.** `transcribe_recording` uses the same guest
   file, so a chat recording made at the same moment can conflict. Hands-free transcriptions are
   serialized with each other only.
4. **Effort** is not passed to the planner (see C).
5. **Local GGUF hold** and **agy / Claude Code / dsh** routes: see C.

**F. Verification status**

- Static only in this environment: `git diff --check`, grep audits, `node --check` for
  `web_smoke.mjs`, and a manual review of each changed Rust, Kotlin and manifest file. No local
  cargo, rustc, rustfmt, Gradle or cmake run (AGENTS.md).
- CI: the run for this pass is recorded in the commit message and the final report, not here.

**M.6 Phone check (to run after CI is green)**

1. Settings → Pilot Live: Typed shows readiness; Start Hands-free is disabled until Shizuku, Pill On
   and the speech model are ready.
2. Hands-free start: Android asks for the microphone once. Deny it: the pill shows the denial, and
   no tap happens.
3. Allow it. Say a task; the pill moves to Listening, then Review. Say "stop": the run ends.
4. Start again. Speak during a Run: the step pauses before any tap. Resume only after you stop
   talking.
5. Turn the screen off during a Hands-free run: the run ends with the locked-phone reason.
6. Switch to another app during Review: the run ends with the app-changed text and sends no tap.

### N. Mesa 15.4: Hands-free works with no Whisper installed; early capture fixed (CI green on 9fd4d84; phone pending)

Scope: a user-initiated Whisper setup for Hands-free, and a capture gate so no microphone audio
exists before the user has approved the run. CI run 50194137293 (commit `9fd4d84`) passed every job:
fmt, clippy `-D warnings`, the workspace tests (1379 passed, 0 failed), the browser smoke, the
NDK checks, the native payload with `libwhisper-cli.so`, and the signed APK with its ELF and content
checks. **No phone run has happened.** The Local, API and CLI planners do not depend on speech. No new
autonomous loop, transport or cleartext is added.

**N.A Speech setup states (`mesa-proto/src/speech_setup.rs`, `mesa-runtime/src/speech/`)**

- One view, `SpeechSetupView`, sent as `DaemonBody::SpeechSetup` after every change. Decisions use
  the stable stage ids: `checking`, `missing_engine`, `missing_guest`, `missing_model`,
  `invalid_model`, `downloading` (with `done` / `total`), `failed` and `ready`. Engine ids are
  `native` and `guest`; microphone ids are `allowed`, `ask_on_start` and `unknown`. The view carries
  plain status only: no audio, no transcript, no path and no URL.
- **Engine choice (`speech/probe.rs`, `speech/mod.rs` `plan`).** A complete existing Ubuntu install
  (`whisper-cli` on the guest PATH and `/root/.local/share/whisper/ggml-base.bin`) is used first, so
  existing installs keep working. Otherwise the native engine, `libwhisper-cli.so` in the app's native
  library directory, is used. It needs no Ubuntu. If only the model is missing, only the model is
  downloaded, into whichever engine is present. The native model store is `<data_dir>/speech/`.
- **Probe.** `SpeechRecheck`, the startup probe and every `PilotSessionRefresh` run a fresh probe.
  Each probe has an id, and a result for an older probe is ignored. A probe smoke-tests the selected
  backend: it loads the model and transcribes the bundled 1-second fixture
  (`speech/fixtures/smoke-16k-mono.wav`, synthetic, no speech in it). `ready` is set only after that
  passes.
- **Install (`SpeechInstall`, `SpeechCancel`).** One user action. It shows the size first
  (`WHISPER_MODEL_DOWNLOAD_BYTES`, about 148 MB), then runs the restricted download in
  `speech/download.rs`:
  - HTTPS only; the host must be `huggingface.co` or `hf.co`; at most 5 redirects; no auth header
    and no proxy; the pinned URL only, with a loopback allowance under `cfg!(test)`.
  - Resumable through `.part`; a `206` continues a range, a `200` restarts, a `416` re-checks.
  - Retries transient errors twice (1 s, 2.5 s); a `404` is not retried. Cancel keeps the partial file.
  - A free-space check runs first, with a 64 MiB margin; it fails closed when space cannot be read.
  - The size and SHA-256 are checked before the atomic rename. A corrupt or partial file is set aside
    as `.invalid` and never run. A valid existing file is kept, not downloaded again.
  - The model pin is `ggml-base.bin` at `ggerganov/whisper.cpp` commit
    `0b364b566045a405be7225ee1e415a073e04da77`, SHA-256
    `60ed5bc3dd14eea856493d334349b405782ddcaf0028d4b5df4088345fba2efe`, 147 951 465 bytes. The magic
    bytes are checked too (`lmgg`).
- **Native engine build (`scripts/build-whisper.sh`, `scripts/whisper-pins.env`).** whisper.cpp
  `v1.9.6` at peeled commit `96ec4d9823e9d0211944172da35f9f29134af990`, cross-built with the NDK
  for `android-29` arm64, static C++ runtime, no OpenMP, 16 KB `PT_LOAD` alignment. The target
  `whisper-cli` ships as `jniLibs/arm64-v8a/libwhisper-cli.so`, which Android extracts because
  `useLegacyPackaging` is on, as it is for `libproot.so`. The native-payload action builds it,
  `check-elf-align.sh` gates it, and `check-apk-contents.sh` and `check-16kb.sh` require it in the APK.
  A prebuilt guest CLI was not used as the default, because no build of it is pinned or trusted.
- **Readiness (`pilot_session_ops.rs`).** The Hands-free readiness rows are Shizuku, Pill On,
  Speech model and Microphone. Only the first three gate a start. The Microphone row reports the
  permission (`allowed`, or `Ask on start`) and never blocks.
- **Settings (`mesa-ui/src/ui/menu/settings.rs`).** `SpeechSetupCard` sits above the Start buttons. It
  says what Whisper does, shows Install Whisper (Retry install after a failure) with the download size,
  shows progress and Cancel, and has Recheck speech. Each Start button names why it is off
  (`live_start_reason`, `hands_free_start_reason`). Typed Start still needs a task; Hands-free never
  asks for one. The voice panel names the same install place.

**N.B Early capture fix (`session/pilot_session_ops.rs`, `pilot/session_run.rs`, Kotlin shims)**

- **Three host steps, in this order.** `pilot_session_mic_prepare` (requested when Hands-free
  starts): the permission is checked, or the activity prompts for it (request code 9). The service
  promotes its foreground type with the microphone and registers the screen-off receiver. It
  reports `session_mic_ready:<run>`. No `AudioRecord` exists yet. `pilot_session_mic_start`
  (requested by the worker only after the app is bound and any remote Share has passed): the
  recorder starts, and `session_mic_started:<run>` is sent before the reader thread runs.
  `pilot_session_mic_release` (Pause): only the recorder stops; the service stays prepared.
  `pilot_session_mic_stop` (every run end): everything stops and the foreground type is dropped.
- **Late grants.** The service keeps `sessionMicRun`. A grant for any run other than the current
  one changes nothing (`prepareSessionMic`), and `beginSessionMic` also refuses a run that was not
  prepared. Rust still checks the run id on every answer.
- **Rust gate.** `SessionRun.capture` is an `AtomicBool` shared with the actor. The actor drops
  every PCM chunk while it is false. The worker opens it only after `MicStarted` for its own run. It
  is closed on Pause, Stop, a lost binding, a permission failure, a lock, Pill Off, and at the end of
  every run. Late `MicReady` and `MicStarted` answers for another run are dropped.
- **Worker order.** Hands-free: `Preparing` (Stop only) until the phone reports ready. Then the
  worker confirms the bound app, posts `start`, and waits up to 5 s for `MicStarted`. Only then does
  `Listening` show. A typed task never reaches this path.
- **Physical approval is unchanged.** Run still needs one press on the reviewed plan. No audio is
  sent to any planner; only the transcript text goes to the planner, as before.
- **Supersedes the start text in M.A.** `ACTION_SESSION_MIC_START` is replaced by
  `ACTION_SESSION_MIC_PREPARE`, and `PilotSessionMic.start` is split into `prepare` and `begin`.
  The JNI symbols are unchanged; `speech_mic_status` reuses the existing `nativeSpeechEvent`.

**N.C Tests (all passed in CI run 50194137293)**

- Proto (`mesa-proto/tests/phase1.rs`): round trips for `SpeechRecheck`, `SpeechInstall`,
  `SpeechCancel`, `DaemonBody::SpeechSetup` and the `Preparing` phase; readiness and install
  follow the stage ids.
- Speech (`mesa-runtime/src/speech/`): the engine plan precedence; model inspection (size, magic,
  `.invalid` set-aside); space check; download tests against a loopback server (fresh install,
  resume, a server that ignores the range, a corrupt partial, 503 retry, 404 without retry, cancel
  keeping the partial, an out-of-pin URL refused); the native engine run with `#!/bin/sh` stand-ins.
- Worker (`pilot/session_run_tests.rs`): a Hands-free run listens after MicReady, Use, Preparing and
  MicStarted; no `AudioRecord` start before Use or Share, including a late grant and a stop before
  Use; a remote route opens the microphone only after Share; a Stop during the start leaves the gate
  closed; Pause releases the recorder and Resume asks again; the earlier spoken-task, correction,
  lock, speech-onset and app-change tests use the new flow.
- Browser (`mesa-ui/tests/browser/web_smoke.mjs`): a clean phone shows the speech card as checking,
  with no install action and the microphone as checking. **Not covered:** the install button,
  progress, retry and ready states. The smoke harness has no daemon and the bundle has no test hooks,
  so those stages are covered only by the Rust tests above.

**N.D Gaps that remain**

1. **Device validation is not done.** No phone run has happened. CI evidence is not device evidence.
2. **Model-only repair on a guest install** is planned but not exercised on a device.
3. **Frame-fed browser states** (install progress, retry, ready, Typed with an empty and a nonempty
   task beside a chosen model) need a fake daemon in the browser harness. It is not built.
4. **Restart mid-download** is covered by the resume unit tests only.
5. **Chat voice** still shares the guest WAV path (see M.E.3). The native engine writes its own WAV
   under `voice/` and removes it after each transcript.

**N.E Clean-phone checklist (run after CI is green and an ARM64 APK is installed)**

1. Fresh install, no Whisper: Settings → Live session shows the speech card as checking, then
   "Install Whisper" with "Download about 148 MB". Start Hands-free is disabled with a reason.
2. Tap Install Whisper: progress moves; Cancel stops it; the file is not used until it passes SHA-256.
3. Retry after cancel: the download resumes from the partial file.
4. Ready: Start Hands-free enables once Shizuku and Pill On are ready. Typed Start stays disabled
   until a task is typed.
5. Hands-free start: Android asks for the microphone only if it is not granted. Deny it: the run ends
   with the denial reason, and no tap happens. Allow it: the pill shows Preparing, then Listening.
6. Before Use is pressed, no microphone indicator shows. Lock the phone or switch apps during
   Preparing: the run ends and the indicator clears.
7. Pause during a run: the microphone indicator clears until Resume.
8. Stop at any point: the indicator clears and the foreground service stops.

### O. Mesa 15.5 (static only): speech, the last moment before a tap, Heard line, effort and installer repair

Scope: the Mesa 15.5 batch, implemented in one pass but **only partly**. Sections 1 to 4 have code
in this tree; section 5 has unit tests only. Nothing was compiled, linted or run here: AGENTS.md
forbids local builds, and CI has not run on this change. **No phone run has happened.** Every
result below is simulated and says so; nothing here has been seen on a device or with a microphone.

**O.A Speech interruption (section 1).** Root cause: speech onset was turned into `Pause`. The
worker released the recorder, but the final chunk that clears `Hearing.speaking` only comes from
that recorder. With no chunk, `speaking` stayed true and every `Resume` was refused.

- **Onset** (`SpeechOnset`): the actor marks `speaking` and closes the press gate for the view on
  screen. The worker blocks input, cancels stale planning or the outline (`Guard::Interrupted`) and
  shows **Listening to correction**. Nothing is sent to a planner.
- **End of speech**: `SpeechEnd` shows **Transcribing**. A burst too short to be speech is `Unheard`.
  Every transcript ends in exactly one of `Heard` or `Unheard`. An utterance cut at the 10-second cap
  is `Unheard`: a truncated transcript is never acted on.
- **Stop** (typed or spoken) is handled before any planner request.
- **Correction** (`Heard` with an accepted task) replaces the task. A running task ends as
  `TaskEnd::Corrected`, the driver plans again with a fresh read, and the new plan needs a new **Run**.
- **Unheard** leaves input suspended in **Paused** with **Resume**, **Try again** and **Stop**.
  Nothing resumes on its own; Resume takes a fresh read through the gate.
- **Explicit Pause** is urgent (it only removes input). It clears the detector, `speaking` and the
  in-flight transcript id, and the worker releases the recorder at once.
- **Presses during speech**: only Stop, Pause, `pill_failed`, `locked` and `mic_*` get through.

**O.B Bounded microphone path (section 2, partly).** `Hands-free PCM` no longer travels on the
daemon's unbounded command queue.

- The JNI entry point calls `MesaDaemon::pilot_audio`, which stamps each chunk with the current
  `MicLink` generation and `try_send`s it on a bounded queue (`PILOT_AUDIO_CAPACITY = 64`, about
  13 s of 200 ms chunks). Stop and Pause travel on the command queue, which the actor polls first, so
  a backlog of audio never delays them.
- A full queue drops the chunk, advances the generation (so the chunks around the gap go stale) and
  sends `SessionCmd::PilotAudioDropped` once. The actor then forgets the detector and sends `Unheard`.
- Generations advance on every capture-closing press (Pause, Stop, PillFailed, Locked, MicFailed),
  on Resume and Retry, when a run ends, and on every lost chunk. The actor drops any chunk whose
  generation is stale. A transcript carries the generation of its capture and is dropped if the
  generation has moved, so audio from before a pause never reaches a resumed task.
- Each utterance is written to a new file, `pilot-<pid>-<nanos>-<count>.wav`, created exclusively
  with mode `0600`. The name carries no run id or caller text. A partial write is removed. The host
  file is removed on every path.
- Transcription is serialized in one gate inside `transcribe_with`, shared by chat voice and
  Hands-free. The guest copy takes the host file's name (`/tmp/<unique>.wav`) instead of the fixed
  `/tmp/mesa-voice.wav`, and it is removed after each run.

**Not done in section 2:** dispatched-input recording (a record that a tap was sent, so a result is
never replayed), the shell-slot and cancellation check after `PilotService` warm-up, and serialization
of the microphone itself across chat, Preview and Hands-free (only transcription is serialized). An
in-flight `whisper-cli` is still not killed on Pause: it finishes or times out while holding the
gate, so the next transcription can wait behind it. Guest processes are spawned with `kill_on_drop`.

**O.C Pill conversation (section 3, partly).**

- **Heard line**: `PilotSessionView.heard` (appended last on the wire) carries the last accepted
  transcript for the run. It is plain text, control characters are removed, and it is capped at 200
  characters. Settings shows it as `Heard: …`. The actor clears it when the run ends.
- Transcription and setup errors already reach Settings as a notice (`Did not hear that: …`).

**Not done in section 3:** the Heard line is not on the Kotlin pill. "Speak results" (an offline
voice through a thin Kotlin shim, off by default) is not implemented. Stop has no separate small or
RTL layout check. Exact steps before Run already exist in the reviewed plan view.

**O.D Model and installer (section 4, partly).**

- **Effort**: `PilotSessionStart` and `PilotSessionStartHandsFree` carry `effort`. The Settings
  buttons send the selected reasoning level. The actor parses it with `ThinkingLevel::parse`,
  defaulting to `Off` only for an unknown value, and `GenerationPlanner::with_effort` sets
  `request.thinking` for both the local and the remote route.
- **Local GGUF hold**: a live Pilot run takes a `LocalHold`. While any hold exists, idle shutdown is
  skipped and a different model is refused with "A live session holds a different local model.
  Nothing was changed." The hold releases on drop.
- **Installer repair**: after a failed smoke test, `speech::probe::repair` checks the model against
  the full pinned SHA-256. An intact model is kept (no download). A damaged one is set aside and
  downloaded again. A missing or invalid one is downloaded. The failure text no longer says the model
  "may be damaged" before it has been checked.

**Not done in section 4:** a formal check of exact custom provider IDs and endpoints across a
refresh, and a provider-by-provider verification of Anthropic, OpenAI-compatible, custom HTTPS,
OpenCode Go and Gemini. The bind path reads the provider config by id on each start, which reads as
correct, but that has not been verified by a test. Unverified CLI harnesses still refuse with
`cli_route_refusal`.

**O.E Draw acknowledgements.** Each outline draw has a request number. Rust posts
`run\nl t r b\nrequest`, the overlay acks `session_drawn:<run>:<request rect>`, and the actor accepts
only the ack whose request and rectangle match. A stale or repeated ack is ignored.

**O.F Tests (simulated, not run).**

- `session/pilot_session_ops.rs`: presses during speech; an explicit Pause forgetting speech;
  `phase_hears` per phase; a stale and a lost chunk; the Heard-line filter; WAV names unique, plain
  and in the voice folder.
- `session/pilot_session_ops.rs` and `local_llm/server.rs`: a live run holds one model, and the hold
  releases on drop.
- `speech/probe.rs`: a healthy model is kept and a damaged one is replaced.
- `pilot/session_run_tests.rs`: onset blocks the tap and listens; a spoken correction replans and
  needs Run; Unheard suspends until Resume or Try again; a spoken Stop sends no planner request; an
  explicit Pause releases the microphone with no final chunk; a draw ack names its request and
  rectangle.

**Not done in section 5:** the production-path test through the real `Session` actor, the real
JNI-to-daemon queue and a recording provider endpoint (the worker tests send `SessionCommand`s
directly); the test-only daemon frames in `crates/mesa-ui/tests/browser/web_smoke.mjs`; and the opt-in
offline speech fixture with an expected transcript. Those are the next work.

**O.G Verification status.** Static checks only: `git diff --check`, reading every changed match and
borrow, and a hand audit of the 100-column limit. CI (`fmt`, `clippy -D warnings`, workspace tests,
the browser smoke and the APK) has not run on this change. Phone checklist: N.E still applies, plus
say "Wait, open Favorites instead" during the outline and confirm that no tap happens before a new Run.

### P. Mesa 15.6 (static only): the first tap is checked before Run, and the speech edges

Scope: a partial pass on the Mesa 15.6 brief, written in one session and **not compiled, linted, tested
or run on a phone**. AGENTS.md forbids local builds, and CI has not run on this change. Every result
below is static reading or a unit test that has not executed. **No real microphone, Shizuku or pill
result exists for this pass.** The recording in the brief is reproduced here only by its logic (an
absent first label), not by a device run.

**P.A What the recording showed, and the fix (section 4, the core).** The planner named a label that
was not on the first screen. The old prompt told it to plan that label "anyway", and the worker
accepted the plan without checking it against the screen it was made from. Run was then offered with
no target, and the gate refused the first tap only after Run.

- **Prompt** (`pilot/session_prompt.rs`): the first step must be a scroll, or a tap on a control
  listed in the first view, copied exactly. A label that is not listed is never the first tap; it is
  reached by a scroll or by a step that leads to it. Later labels may be missing from the first screen.
- **Gate check** (`mesa-core/src/pilot_live_session.rs`, `first_tap_target`): a pure function over one
  `ScreenRead`. It returns `Target` only for exactly one enabled control with the same normalized label.
  Otherwise it returns `Missing` (a complete read, no such control), `Duplicate`, `Forbidden` (the
  forbidden-word floor, checked first), or `Unreadable` (no complete read, so absence is not proven).
  Readable text that is not a control never counts. Disabled controls are dropped before the read, so
  a disabled button also reads as `Missing`.
- **Worker** (`pilot/session_run.rs`): `plan_once` returns the review together with the read it was
  made from. `plan_steps` calls `first_tap_settled`, which holds the plan only when the *first* step is
  a tap and the check fails. A scroll-first plan is not held. A held plan never reaches Review, so Run is
  not offered. The phase is `Blocked`, its message is one line, and its pill buttons are **Check again**
  (read once more and check the same tap), **Plan again** (a new planner request) and **Stop**. Run and
  taps are ignored in this phase. A spoken correction replaces the task and plans again.
- **Message**: "I can’t find a button called ‘X’ on this screen. Nothing was tapped." appears for
  `Missing` only. `Duplicate`, `Forbidden` and `Unreadable` each have their own sentence. The label is
  the planner's text, so it is cleaned, quoted and never acted on as an instruction.
- **Wire**: `PilotSessionPhase::Blocked` (appended last, phase name `blocked`), `SessionCommand::Check`
  (press verb `check`), and `phase_hears` accepts speech in `Blocked`. The Kotlin pill takes its buttons
  from the payload, so it needs no change for the new phase.

**P.B Start buttons and wording (section 1, partial).** Settings → Phone control now shows **Start typed
task** directly under the Task field and **Start Hands-free** directly under the speech setup card, and
both are hidden while a session runs. The typed start still needs no Whisper. Hands-free still sends no
typed draft. The wait-for-app line now reads "Open another app, then tap Use this app here." Refusals
keep Use this app on the pill. `web_smoke.mjs` looks for the new name.

**P.C Speech edges (section 2, partial).** `UtteranceDetector` (`mesa-core/src/pilot_speech.rs`):
the pre-roll no longer counts toward the minimum speech length. Only audio after the onset frame, minus
trailing silence, counts. A burst preceded by a full pre-roll of quiet audio is `Discarded`, not an
utterance. The loudness threshold is exactly 400 mean absolute amplitude: 399 never opens an utterance,
400 does. Silence still never creates a task, and an onset still interrupts at once.

**P.D Pill panel height (section 1, Kotlin).** `PilotOverlay.kt`: the detail area was a fixed 150 dp, so
a short detail still took the full height. It now wraps its content and is capped at 150 dp by a small
`CappedScrollView`, and it scrolls past the cap. Nothing else in the panel changed.

**P.E Tests added (not run).**
- `mesa-core`: `first_tap_target` for exact match, absent-but-readable text, duplicates, forbidden labels
  and unreadable screens; the 400 threshold; pre-roll never counting as speech.
- `mesa-runtime` worker (`session_run_tests.rs`): a missing first tap is held, Run and Check press leave
  the device with no input, and Stop ends the session as `Stopped`; a duplicate first tap is held; a
  scroll-first plan reaches Review with no input.
- `session_prompt.rs`: the first-tap rule is stated in the planner instruction.
- `pilot_session_ops.rs`: `check` maps to `SessionCommand::Check`.

**P.F Not done (open).** These parts of the brief have no code in this pass:
- **Section 1**: the Use-this-app refusal wording is done, but "Show mode on the pill" is not. The pill
  does not yet show whether a run is typed or Hands-free. The pill also has no drag handle, no pinned Stop,
  no capped steps list, and no RTL, large-font, small-window or rotation test. The "move the pill if it
  covers a target" prompt is not implemented.
- **Section 2**: "Test voice only" (the isolated, opt-in microphone test with its meter and phrase) is not
  built. The Rust failure taxonomy (no PCM within 2 s, zeros, low signal, dropped or capped audio, empty
  transcript, engine failure), the 5-second quiet hint, bounded reads and transcription, the coarse meter,
  and manual finish of active speech are not built. The Android side was not audited against
  `isClientSilenced`, so no silencing claim is made, and none should be.
- **Section 3**: the Heard line is not on the Kotlin pill. The states Reading screen, Waiting for model,
  Verifying and the elapsed-time display are not added. The microphone is not yet shared exclusively across
  chat, Preview and Live. "Speak results" (15.5 item) is not finished.
- **Section 4**: the later-target check after a reviewed tap or scroll, the recheck at dispatch, the
  shell-slot cancellation check after warm-up, and the dispatched-input record are not changed beyond
  what the existing gate already does. Check again on an unchanged screen stays held; the test device
  moves only on input, so the "Check finds the target after manual navigation" path is not tested.
- **Section 5**: no production-path test through `Session`, the bounded audio queue, or a recording
  endpoint. No offline Whisper fixture. `web_smoke.mjs` is only renamed. No provider-by-provider test of
  the planner choice after refresh.
- **Section 25 limits**: unchanged. A task still stops at 8 actions or 2 minutes, and a session ends after
  2 idle minutes or 10 minutes total.

**P.G Verification status.** Static checks only: `git diff --check` clean; `node --check` on the
browser smoke file; a width scan of every added line (none over 100 columns); a hand check of rustfmt
chain and call widths on the new lines. CI (`fmt`, `clippy -D warnings`, workspace tests, the browser
smoke and the APK) has not run. The changes are **not committed and not pushed**. Expect rustfmt
differences to show up in CI first and to be fixed from its diff.

**P.H Phone checklist for this pass.** (1) Settings shows Start typed task under Task and Start
Hands-free under the speech card. (2) Typed run with a label that is not on screen: the pill says
"I can’t find a button called ‘…’ on this screen", with Check again, Plan again and Stop, and no Run.
(3) Open that label's screen by hand, press Check again: Review appears only if the label is now there.
(4) A scroll-first plan still reaches Review. (5) The detail area on the pill is as tall as its text,
and long text scrolls inside 150 dp. Results from these steps are simulated until a phone run is done.

### Q. Mesa 15.6 follow-up (static only): the open items from P.F

Scope: the open items from P.F, in the same static-only pass. Nothing was compiled, linted, tested or run on
a device, and CI has not run. The Android callback, the pill layout and the microphone were not exercised.

**Built here.**
- **Mode.** The worker sets `mode` (`Typed task` or `Hands-free`). The pill shows it as a detail line, and
  Settings shows it.
- **One text-only note to the pill.** The actor posts `pilot_session_note` with `capture` and `heard` lines.
  Kotlin updates the detail text only. It never rebuilds the buttons, mints a press id or resets the idle timer.
  The Heard line therefore appears on the pill as well as in Settings.
- **Level meter.** `UtteranceDetector::level` is a coarse 0 to 5 level from accepted samples. The actor keeps it
  and sends it to Settings only, on a 250 ms timer. The pill never gets it.
- **Capture taxonomy** (`mesa-core/src/pilot_speech.rs`). `capture_fault` reports no PCM after 2 s, and zeros
  or low signal after 5 quiet seconds. `utterance_fault` reports dropped or capped audio, an empty transcript,
  and an engine failure. Each has one fixed sentence (`fault_text`) and never creates a task. The 5-second
  mark and the 2-second mark are checked on the timer, so silence that sends no chunks is still reported.
- **Finish speech.** The Listening pill has a Finish speech button. It closes the speech in progress through the
  same length and cap checks, and does nothing when no speech is in progress. It bypasses the press-id gate only
  while speech is in progress, and it grants nothing else.
- **Android silencing** (`PilotSessionMic.kt`). The recorder registers an `AudioRecordingCallback` before it
  starts. It queries the active configuration after it starts. It reports `session_mic_silenced` and
  `session_mic_unsilenced` only on changes of `isClientSilenced` for its own recorder. Unknown is never reported.
  `stop()` unregisters the callback. Rust shows "Android has silenced Mesa’s microphone" only on that report.
- **One microphone.** Chat voice refuses to start while a Hands-free run holds the microphone, and a Hands-free
  start refuses while chat voice is listening or recording.
- **Bounded transcription.** A Hands-free utterance is transcribed under a 45 s limit (`UTTERANCE_TRANSCRIBE_LIMIT`),
  instead of the 180 s used for chat. A stall is an engine failure, and the wait is dropped.
- **Recheck at Run.** When Run is pressed, the first tap is checked against a fresh read before any input. If the
  tap is held, the worker shows Blocked. A tap found again after Check returns to Review and needs a new Run press.
  It never starts on its own.
- **Planner wait.** The Planning phase says "Waiting for the model to plan the steps."
- **Pill layout** (`PilotOverlay.kt`). Stop sits in its own row outside the scrolling strip. The reviewed steps
  are capped at 120 dp and scroll past it. A drag-handle bar sits at the top. The notes are cleared when the run
  changes or the pill hides.
- **Settings.** A level meter shows during Hands-free, with the capture line and the mode.

**Still open after this pass.** These are not built, and the reasons are given.
- **"Test voice only"** (section 2). It needs a run that binds no route and runs no planner. That means a new
  client body, a new actor path and a bind-free worker mode. I did not add it across the route code without a
  compiler. Nothing is recorded or transcribed by this path.
- **Try again in the Listening hint.** The hint says to say it again. It does not offer a Try again button,
  because a Retry press is only handled in the suspended state, and Listening has no suspended state.
- **Speak results.** No offline voice, no playback, no focus handling.
- **Move the pill.** The prompt to move the pill off a target is not built. Overlap is not detected.
- **Layout checks.** RTL, large font, small window and rotation are not tested. No device or Robolectric run exists.
- **Elapsed time** on slow waits, and the Verifying state, are not added.
- **Shell slot.** The rish slot's cancellation, deadline and binding recheck after warm-up is not changed. I did
  not read that path closely enough to change it.
- **Whisper on Pause.** An in-flight `whisper-cli` is still not killed on Pause (the 15.5 gap). The transcription
  bound above stops the wait, but not the process when Pause comes first.
- **Production-path tests, offline Whisper fixture, web_smoke extension, provider matrix.** Not built, as in P.F.

**Phone checklist for Q.** (1) In Hands-free, the pill shows `Mode: Hands-free`, and the Listening pill offers
Finish speech. (2) Speak, then press Finish speech: the utterance is closed at once and transcribed. (3) Stay
silent for 2 seconds after Start: "No sound reached Mesa…" appears. (4) Cover the microphone, or have another app
silence it: "Android has silenced Mesa’s microphone…" appears only when Android reports it. (5) Start chat voice
during Hands-free: it refuses. (6) Pill: Stop stays visible while the steps scroll, and the drag bar moves the pill.
Each result is simulated until it has run on a phone with a real microphone.

### R. Mesa 15.6 follow-up 2 (static only): Try again, Whisper on Pause, the rish slot

Scope: three open items from Q, built in the same static-only pass. Nothing was compiled, linted, tested or run on
a device, and CI has not run. Items not listed here remain open, as Q lists them.

**Built here.**
- **Try again in Listening.** The Listening pill and Settings offer Try again beside Finish speech. The worker
  handles `Retry` in the listen step and shows the listen again. The actor restarts the hearing state on Retry
  (`Hearing::restart_listen`): the detector, the signal flags and the standing hint clear, and the quiet clock starts
  again, so a dead microphone is reported again after its own 2 s or 5 s. Retry still waits for the end of speech,
  as the press gate already required.
- **Whisper on Pause and Stop** (`session/pilot_session_ops.rs`). Each Hands-free transcription's abort handle is
  kept on the run's `Hearing`. Pause (`reset_for_pause`) aborts them, and dropping `Hearing` at the end of the run
  aborts them too. Aborting drops the engine future, and the native child is spawned with `kill_on_drop(true)`
  (`speech/engine.rs`), so the child is killed. A private recording is removed by a `RemoveOnDrop` guard, so an
  aborted job leaves no audio behind. A stale result is still dropped by the utterance id.
- **Rish slot recheck** (`pilot/mod.rs`). `lock_shell` already checks cancellation and the foreground after the lock
  is won. Warm-up runs under the same guard, without relocking (`warm_locked`). The three run paths (`run`,
  `run_with_timeout`, `run_stdin`) now also recheck the foreground after the warm-up, because the warm-up can take
  long enough for a foreground change to happen. The whole-call deadline is still the caller's budget.

**Still open after this pass.**
- **"Test voice only"** (section 2). Not built. It needs a bind-free, planner-free run, or a separate actor path, and
  a fake host for its tests. Nothing is recorded or transcribed by a test path yet.
- **Speak results** (15.5 option). Not built. No Android TextToSpeech shim, no offline-voice check, no focus handling.
- **Move the pill** prompt and overlap detection. Not built.
- **Layout checks** (RTL, large font, small window, rotation). Not run: no device and no Robolectric.
- **Elapsed time** on slow waits, and the Verifying state. Not built.
- **Production-path tests** with a fake clock, scripted runner, recording endpoint and fake Android host; the
  offline Whisper fixture test; the web_smoke extension for ready, both starts and recovery; the provider matrix.
  Not built.
- **Dispatch-time recheck and the uncertain-input rule.** The existing gate `decide()` checks the label; the
  `InputOutcome::Uncertain` path already stops a replay. Not re-verified in this pass.

**Phone checklist for R.** (1) Listening pill: Try again sits beside Finish speech. Stay silent after Start until
"No sound reached Mesa…" appears, then press Try again: the note clears, and the listen starts again. (2) Start
Hands-free, speak a task, and press Pause while the transcription is still running: the Whisper process stops, and
no task starts when the result arrives. (3) Repeat a few times and check that no audio file remains in the app's
voice folder. Each result is simulated until it has run on a phone with a real microphone.

### S. Mesa 15.6 final pass (static only): the open items from Q and R

Scope: every open item from Q and R that could be built without a compiler, a phone or CI. This section supersedes
the open lists in Q and R. Nothing was compiled, linted, tested or run on a device; CI has not run. The Kotlin shims
and the pill were checked by reading only. Simulated results are marked as simulated.

**Built here.**
- **Test voice only** (Settings → Phone control). A microphone-only check: no planner, screen read, network or
  input. It needs speech set up and no other session or voice path holding the microphone. It asks for the phrase
  "Scroll down once", shows a coarse level meter, and ends after one phrase, on Stop, or after 15 s of listening. It
  reports the transcript or a plain reason. Stop erases the transcript, and a live session start erases it too.
  The test reuses the Hands-free microphone host requests under its own id (`voicetest-…`), so Kotlin needs no change.
  `"Requires Use this app"` in the brief was read as: no app is bound, because the test controls nothing.
  (`session/pilot_session_ops.rs`: `voice_test_*`; `mesa-proto` `PilotVoiceTestView`; `ClientBody::PilotVoiceTestStart/Stop`.)
- **Exclusive microphone.** Hands-free, chat voice, Preview voice and the voice test refuse each other. A permission
  wait counts as holding the microphone, because the test is active from its start.
- **Speak results** (15.5 option, off by default, persisted in the conversation meta store). Only a task's verified
  finish is spoken: the worker marks `speak_outcome` only in `TaskEnd::Finished`, which follows the fresh check. A
  stop or refusal never speaks. While the outcome is spoken the run's audio is not heard, so Mesa never hears its own
  voice. Pause, Stop and the end of the run stop speech. The Kotlin shim (`PilotSpeaker.kt`) picks an installed voice
  that needs no network, requests audio focus, and reports done or failed. Focus loss cancels the speech.
- **Pill covers a target.** The pill reports its rectangle after each show and each drag (`session_pill_rect`). The
  worker holds the first tap when the pill covers it, with "Move the pill, then press Check again". Run is not offered
  for a covered first tap. A tap under the pill is never sent (`act()` checks the rectangle before the outline). An
  unmeasured pill covers nothing.
- **Elapsed time** on the planner wait. A clock rewrites only the wait line each second, with the seconds waited. It
  keeps the view's buttons and press id, and its gate closes before the next view is shown, so a late tick cannot
  overwrite a newer one.
- **Verifying state.** A new phase, shown before each step's fresh read. It offers Pause and Stop.
- **Whisper on Pause and Stop.** Transcriptions are aborted on Pause and at the end of the run. The engine child is
  killed by `kill_on_drop`, and the private WAV is removed by a drop guard.
- **Try again** in the Listening state restarts the quiet clock and the hint.
- **Rish slot.** The worker's shell calls recheck the foreground after warm-up.
- **Dispatch-time recheck and the uncertain-input rule** were verified by reading, not changed. `confirm_binding`
  runs right before the input is sent, and the fresh read before each tap decides the target. The gate records a
  sent input once. An uncertain result stops the task with "Nothing is retried"
  (`pilot/session_run.rs`, the input dispatch block; `mesa-core` `InputOutcome::Uncertain`).
- **Provider matrix (partly).** Tests cover the empty-model refusal, the CLI refusals with their names, and the key
  rule. Each remote route binds from its saved provider config, which a test session cannot reach without a store.
- **Tests added.** Pure: the test phrase, the voice view stages, the overlap rule, the Verifying and wait texts.
  Actor: refusals, the test's own answers, a phrase that ends it, failures with no transcript, a stale result
  dropped, speech once and held, a stop never speaking, Pause stopping only its own speech. Worker: a covered first
  tap held until the pill moves. Opt-in: a Whisper fixture test (`#[ignore]`, needs environment variables).
  Proto roundtrips for the new frames.

**Not done, and why.**
- **Layout checks** (RTL, large font, small window, rotation). These need a device or Robolectric. Nothing was
  changed for them, and nothing was verified.
- **Web smoke extension** for ready, both starts and recovery. The browser bridge has no hook for injecting daemon
  frames, and CI's web bundle would need a test-only build feature for one. That is a production-bundle change, so it
  was not made. The smoke still covers the disabled starts, Recheck and the speech card.
- **End-to-end production tests.** A fake clock through a full run, the bounded audio queue, a recording endpoint,
  "Scroll down once" as a successful swipe, and two taps across screens. The actor and worker tests above are the
  parts that could be written without a run harness.
- **Full provider matrix** through a session: remote disclosure bound to the app and route, managed loopback for
  the local model, and provider changes after a refresh. These need stored provider configs in the test harness.
- **Kotlin** (`PilotSpeaker.kt`, the pill rectangle report, `enableDrag`'s `onMoved`) was read, not compiled.

**Static checks run on this pass.** `git diff --check` clean. Added lines over 100 characters: none. `node --check` is
not needed (the web smoke was not changed). rustfmt and clippy were not run (AGENTS.md); the hand-formatting follows
the rules in the project memory, and CI's `fmt --check` and `clippy -D warnings` are the real test.

**Phone checklist for S.** (1) Settings → Phone control → Test voice only: with speech set up, the level moves while
you speak, "Scroll down once" appears as the transcript, and Stop erases it. (2) Start Hands-free while the test runs:
it refuses. (3) Turn Speak results on, run a task to its verified finish: the result is spoken once, the next
correction is heard, and Pause stops speech. (4) Move the pill over the next button before Run: the pill says it
covers the button, and Run is withheld until the pill moves and Check again. (5) Wait on a slow planner: the seconds
count up on the wait line. Each result is simulated until it has run on a phone with a real microphone and speaker.

### T. Mesa 15.7 (partial): reviewed taps resolved in Rust, microphone gaps, conversation, speech output

Scope: the parts of the 15.7 brief that could be written and read without a compiler on a phone. Base:
`4461916`. Nothing is run on a phone. CI is the only compiler (AGENTS.md); its result for this pass is
recorded in the final report, not here. Items not listed in T.A to T.D are open (T.E).

**T.A Microphone gaps (voice test, `session/pilot_session_ops.rs`)**
- **Lock and screen off** end the voice test. `locked` is routed to the test by the voice-test branch of
  `pilot_session_press` and sets its failure, so the timer ends the test and the recorder is released.
  Before, the test branch ignored `locked`.
- **Ready and Started count once.** A second Ready never starts a second recorder. Started before Ready
  is refused. Any answer after a failure or after the phrase has closed changes nothing.
- **Bounded waits.** Preparation (no Ready) fails after 20 s. A Ready with no Started fails after 5 s.
  A started recorder that sends no valid chunk for 3 s fails the test as a gap (`last_chunk`).
- **Recorder released at the phrase.** When the first phrase closes, `pilot_session_mic_release` stops
  the recorder before transcription. Transcription is still cancellable, and a late transcript is
  dropped by test id.
- **Teardown** (`cancel_pilot_session`) sends `pilot_session_mic_stop` for an open test.
- **Clear** (Settings → Test voice only) appears after a result and sends the existing stop, which
  clears the view when no test runs.

**T.B Reviewed steps resolved in Rust (`pilot/session_run.rs`, `pilot/session_prompt.rs`)**
- Each reviewed tap or scroll is resolved from a fresh read of the bound app. A tap is
  `first_tap_target` on that read: one exact, enabled, uncovered control. A scroll is
  `PilotDecision::Scroll`. Control ids are never kept across reads. The gate and `act` are unchanged,
  so each input still passes the gate, the outline, the draw check and the post-action read.
- **One planning request per plan.** No planner request is made for a reviewed step. The two-tap test
  asserts one request, two taps on different observations and a fresh final check.
- **Held step.** A missing, ambiguous, covered or unreadable target shows Blocked before any input.
  Check again returns to the step, which reads and decides again. Stop ends the task. Speech goes
  through the same interruption as any wait.
- **Pause or speech before a sent input.** During the outline hold or the draw wait, a Pause or speech
  withdraws the decided input (`gate.withdraw`). That removes it from the cycle record, so Resume
  decides the same step again. Before, it was recorded as not performed, which ended the task and made
  Resume refuse. Aborts that end the task still record it as not performed.
- **Blocked speech.** `blocked()` and `held_step` handle speech onset. A usable correction becomes a
  new plan through the usual review. Resume shows the held controls again with a fresh press id.
- **Prompt.** The instruction to scroll to look for a missing label is removed. A scroll appears only
  when the person asked for it.
- **Removed:** the per-step planner call and `step_turn`. `parse_pilot_decision` stays in `mesa-proto`
  with its tests, for any future planner decision.

**T.C Conversation (`pilot/session_run.rs`, `session/pilot_session_ops.rs`)**
- **Scroll again.** Six spoken phrases are accepted (`check`/`look`, with or without `it`, and `once`).
  Each reuses the check of the finished task. With no check, Mesa says there is nothing to look for and
  asks for a new task that names what to find (`NO_CHECK_MESSAGE`).
- **Speak results** are keyed per task. A counter (`finished_seq`) rises on each entry into Finished, so
  two tasks in one run speak once each, even when their text matches.
- **Echo.** When speech ends (done or failed), the mic generation advances, so audio queued while Mesa
  spoke never reaches the next task.

**T.D Speech output shim (`PilotSpeaker.kt`, `AndroidManifest.xml`, `MesaService.kt`)**
- The manifest queries `android.intent.action.TTS_SERVICE`.
- `setVoice` and `speak` return codes are checked. A failure reports `session_speak_failed` and the
  text is kept on the pill.
- Each utterance has its own id (`run#n`). A callback names the utterance it settles, and any other is
  ignored.
- Init and each utterance have a 15 s bound. A timeout stops playback and reports failure. An engine
  that never started is shut down, so the next speak starts a new one.
- `PilotSpeaker.shutdown()` runs on service destroy.

**T.E Open (not built in this pass)**
1. **Capture ids through JNI.** `MesaDaemon::pilot_audio` still stamps the generation on arrival, so an
   old reader can inherit the new generation after Resume. The fix needs a capture id minted by Rust,
   echoed by Kotlin with each chunk, and carried through the bounded queue. That changes
   `nativePilotAudio`, `MesaNative.kt`, `jni_host.rs`, `PilotSessionMic.kt` and `daemon.rs` together.
2. **Mid-run revised review.** A held step offers Check again and Stop only. A revised plan (Plan again,
   excluding completed actions) is not offered mid-run.
3. **Typed-session focus.** The epoch check in `ensure_foreground_current`, the package, display,
   rotation and deadline recheck under the shell slot after warm-up, and the pill geometry recheck
   before dispatch are not changed. Lock, Stop, app change, Pill Off and Shizuku loss are not given
   priority during slow planning beyond what §25 N to S already do.
4. **Timer updates.** `WaitClock` still posts the full pill payload every second. A text-only update
   needs a Kotlin detail-layout change, which is not made.
5. **Voice test on Mesa backgrounding** has no host event, so only lock, permission loss, teardown and the
   gap check end it.
6. **Production-path tests.** No fake-clock run through `Rig::start_with_pilot`, bounded audio queue,
   recording provider endpoint or fake Whisper boundary. No opt-in CI Whisper job. No `web_smoke`
   MessageChannel handoff or binary daemon frames.
7. **Provider matrix** (Local GGUF, OpenAI-compatible, custom HTTPS, OpenCode Go, Anthropic, Gemini)
   through a session, and CLI route checks, are not extended in this pass.
8. **§25 phone checklist for this pass:** lock, mic indicator, two taps, follow-up, small screen, RTL
   and rotation. Not run. Only the lock and follow-up items have code behind them.

**T.F Tests changed (written, not run).** `session_run_tests.rs`: the two-tap test asserts one planner
request; a held step after a scroll sends one swipe and no tap; `scroll_down_and_check_again` and the
outline test script only the plan. Removed: the out-of-plan approval test and the early-done test, which
tested per-step planner decisions that no longer exist. `session_prompt.rs`: the scroll-search rule is
gone from the plan instruction. `session_run_tests.rs`: `is_scroll_again` accepts the new phrases.
`pilot_session_ops.rs`: a repeated Ready or Started is ignored, and a lock fails the voice test.

**T.G Verification.** Local: `git diff --check` and a 100-column check on the changed Rust (none over).
No local cargo, rustc, rustfmt, Gradle or cmake (AGENTS.md). CI is the compiler. Run `50260491822`
(`952b978`) failed on fmt, a dead fixture, three tests and clippy. Run `50261327493` (`0232b5a`) failed on
one test, the pause cycle. Run `50261914049` (`845a3b6`) passed every job: quick checks, clippy and
dependency bans, unit tests (1910 passed, 0 failed, 1 ignored, summed from the log), NDK checks, native
payload, web bundle and the signed APK. No phone run has happened.

## 26. Mesa 16: Use Mesa from anywhere on the phone (opt-in assistant, user-authorized)

**Authorization.** The user authorized an opt-in Android assistant with local voice input before
app selection, optional local wake detection, and direct launch of named installed apps. It is
recorded in `AGENTS.md` (Mesa 16). §25 stays the device-input path, and §24 Preview stays read-only.
Opening an app gives no screen access and no permission to tap.

**Status.** §26 A (the pure request core) landed in Mesa 16. **Mesa 16.1** (§26 F) adds the Rust
controller, the host-request protocol, the command surface, the floating mic, the protected
VoiceInteractionService and the CI evidence. "Hey Mesa" wake detection, screen tools and
compound requests are **not** built (§26 F "Still missing"). Nothing is compiled or run locally; CI is
the only compiler (AGENTS.md), and nothing here has been run on a phone.

### A. Launch request core (`mesa-core/src/assistant_launch.rs`, built)

Pure and synchronous. The shim supplies `InstalledApp` records from one MAIN + LAUNCHER query for the
current user. No `QUERY_ALL_PACKAGES`, shell or URI path exists.

- **`parse_launch`** accepts a request only when the first word is `open`, `launch` or `start`.
  Lead-ins (`please`, `hey Mesa,`, `Mesa,`, `can you`, `could you`, `will you`) and trailing courtesy
  (`please`, `thanks`, `thank you`, punctuation) are removed.
  - Refused, with nothing opened: a negation anywhere (`not`, `no`, `never`, `don't`, …), a `?`,
    quoted text (`"` or `'` at a word edge; `Lowe's` is a name), and a name that is an article
    phrase, a task (`to`, `on`, `and`, `how`, …), too long (60 characters or 6 words) or contains a
    character a name does not use.
  - Not a launch, so it goes to chat: a first word that is not a verb (`how do I open…`), or an
    empty name.
  - Compound: the first separator (` and `, ` then `, `, `, …) splits the launch from the rest,
    and the rest is kept intact.
- **`plan`** tries the exact whole phrase first (so `Tom and Jerry` or `The Guardian` resolve), then
  the article-free name. An explicit alias is checked first.
- **`resolve`** follows the freefall rule, rewritten here. An identity match (package or label,
  compared case-insensitively with whitespace collapsed) beats a localized label. Only one usable
  app at the deciding level counts. Two usable matches give `Ambiguous` and the user is asked which.
  A disabled or non-launchable only match gives `Disabled`. There is no substring or fuzzy matching.
- **Aliases.** `twitter` and `x` map to the exact package `com.twitter.android`. Missing or disabled
  alias targets are explained, not guessed.
- **`still_launchable`** is the revalidation to call on a fresh query right before the intent is
  sent.
- **`verdict`** separates dispatch from success. Only `Sent` plus a foreground read of the same
  package is `Verified`. A `Blocked` start offers one user action, "Open X". A failure is reported
  and never retried. `verdict_text` never says "opened" unless the foreground matched.
- **`explain`** gives the user sentence for a refusal, a choice, a missing app or a disabled app.

### B. Freefall reference (MIT, pinned at `67d3757`)

- Studied: `src/freefall/server/session.py`, `instant.py`, `live/agent.py`, `live/resolve.py` and
  `app/Sources/FreefallClient/{ApplicationNames,Executor,UI/Overlay,UI/BuddyModel}.swift`.
- Adapted in §26 A: the identity-before-localized rule, the exact-or-nothing match, the "app" and
  "the" trimming, the task-word refusal, the open-verb-first rule and the polite-prefix and
  trailing-please handling.
- **No freefall code is copied.** The Rust is written for Mesa. If a later pass copies any
  freefall text or code, keep this notice with it: `MIT License, Copyright (c) 2026 Freefall
  contributors`. The full licence is in the upstream `LICENSE` at `67d3757`.
- Not adapted: freefall's Executor (macOS input and AppleScript), its Overlay and BuddyModel
  (Swift UI), and its planner and session plumbing. Mesa's own §25 gate and §24 Preview cover those.

### C. Tests (written, not run)

`assistant_launch.rs` tests cover: standalone verbs; courtesy and punctuation; article and `app`
trimming; multiword names (`Google Play Store`); compound requests keeping the rest; non-launches
going to chat (`How do I open…`, `Don't open…`); refusals for negation, quotes, question marks and
task phrases; alias `X` and `Twitter` to `com.twitter.android`; disabled and missing aliases;
localized label only without an identity match; duplicate apps asking which one (with the package
shown when labels clash); disabled copies not counting; no substring or partial matching; exact
phrase before the compound split; missing, disabled and duplicate messages; revalidation after
uninstall; and verdicts that never count dispatch alone as success.

### D. Verification

- **Static only, per AGENTS.md.** `git diff --check`, a 100-column check on the new Rust, and a
  read-through of each test against the code. No local cargo, rustc, rustfmt, Gradle or cmake.
- **CI, first run** `50266628335` (`bf3f81c`): failed on rustfmt (seven hunks, all in the new file)
  and clippy `manual_pattern_char_comparison` (two closures, which also failed the NDK clippy lane).
  All 16 `assistant_launch` unit tests passed in the workspace test lane.
- **CI, second run** `50267296995` (`2a81669`, the fix): every job passed: quick checks (fmt and
  purity), clippy and dependency bans, unit tests, NDK checks, native payload, web bundle and the
  signed `Package APK` job.
- **No tag and no release.** Nothing is published by this pass.
- **Device:** none. Nothing about the assistant has been run on a phone.

### E. Built and open

**Built (this pass):** §26 A. Nothing else in the request is implemented.

**Open (not built, not stubbed):**
1. **System assistant.** `VoiceInteractionService`, session service, `ROLE_ASSISTANT` check and
   request, the assist metadata, and the OS-routed button or gesture. Not built.
2. **Floating mic in tap mode.** Overlay permission, the compact visible surface, and no idle
   recording. Not built.
3. **"Hey Mesa" wake detection.** A supported enrolled phrase or a licensed pinned offline spotter,
   the user-started microphone foreground session with a persistent Stop, the bounded volatile wake
   audio, and the positive and negative speech tests. Not built.
4. **Rust assistant controller.** Joining the three entrances to `MesaService`, `PilotSessionMic`,
   `nativePilotAudio` and the speech engine, cold start without WebView, lazy provider init, and
   exactly one recorder. Not built.
5. **Entrance in `session/pilot_session_ops.rs`** (before the planner, Shizuku and Pill checks), and
   the `pilot/session_run.rs` bind before capture. Not built.
6. **Launch dispatch.** The shim's MAIN + LAUNCHER query, the standard launcher intent sent once,
   and the foreground verification. Not built.
7. **Answers and screen tools.** The conversation route, the "open Twitter and show me Search"
   screen grant, "Where is Search?" highlighting, and the single shared Share consent. Not built.
8. **Pill redesign** (`PilotOverlay.kt`): the 36 to 40 dp mic, drag and snap, smoothed level,
   interruption, and capture IDs through JNI. Not built. The §25 T.E gaps remain open, including the
   JNI capture ids (T.E.1) and the provider tests.
9. **Tests.** `Rig::start_with_pilot` with a fake host, the cold and warm starts, the speech and lock
   cases, and the zero-screen-read, zero-planner, zero-network assertion for "Open Twitter". Not built.

**Phone checklist (not run):** from Home, summon Mesa and say "Open Twitter": X opens once, with no
Mesa chat, Phone control, model picker, Use this app, Share or Run; after local speech setup it works
offline with no AI provider, Shizuku or WebView; other installed apps work too.

### F. Mesa 16.1: "Open Twitter" from anywhere (built; CI-tested; not run on a phone)

**Production call chain, tap to `startActivity`.**
1. Entrance: the floating mic (`FloatingMic.kt`), the assistant surface (`AssistantCommandActivity`,
   opened by the VoiceInteractionSession or the Settings "Try assistant" button), or typed text.
   Each reports `nativeAssistantEvent(kind, invocation, payload)`; events raised before the daemon
   exists are queued in order by `AssistantEvents` and flushed when `MesaService` is running.
2. `jni_host.rs` → `Daemon::assistant_event` → `SessionCmd::Assistant`. The actor's controller
   (`session/assistant_ops.rs`) is separate from `pilot_session_start`, `GenerationPlanner` and
   `SessionWorker::bind`; it never plans with a model.
3. Voice: Rust mints a capture id (`MicLink::mint`) before recording, sends
   `session_mic_prepare` then `session_mic_start` with `"{invocation}\t{capture}"`, and carries the
   id through `PilotSessionMic`, `nativePilotAudio(run, capture, pcm)` and the bounded mic queue
   (`enqueue_mic_chunk`). A chunk whose capture is not the live one is dropped, so late audio never
   inherits a newer capture. The `UtteranceDetector` ends the phrase, the recorder is released, and
   the local Whisper backend transcribes it. Speech readiness is awaited from `on_speech_probed`
   under an 8 s deadline; there is no idle recording and no idle wake lock.
4. Text: `mesa_core::assistant_launch::parse_launch` first. A non-launch, refused or how-to request
   asks for no inventory and is answered with "ask in Mesa chat". For a launch the controller sends
   `assistant_inventory`; Kotlin runs the MAIN + LAUNCHER `PackageManager` query on a worker thread
   (grouped by package, bounded to 2000 apps) and replies through `assistant_event("inventory")`
   keyed to the query. `plan` returns `Launch`, `Choose`, `Missing`, `Disabled`, `Refused` or
   `NotLaunch`; each has a visible line. Duplicates become buttons and nothing opens until one is picked.
5. Right before dispatch the controller queries again and requires `still_launchable` plus the same
   component, then sends `assistant_launch` with a single-use request id.
6. `AssistantCommandActivity.launch()` re-checks the invocation, consumes the request id, refuses on a
   locked keyguard ("locked") or when the surface is not resumed ("blocked"), and otherwise calls
   `startActivity(Intent.makeMainActivity(component).addFlags(FLAG_ACTIVITY_NEW_TASK))` on the main
   thread. No auto-retry: a definite block offers one explicit "Open X" button, and a second block
   is an error.
7. The verdict never claims the app is in front. Foreground cannot be verified without a permission
   outside this scope, so a sent launch says "Sent the open request to X, but I can't confirm it is in
   front." Opening an app confers no screen access, no tap permission and no Share.

**Surfaces.** Settings → Assistant (`mesa-ui`, independent of Shizuku and Pilot readiness) has Try
assistant, a Floating mic switch, overlay / microphone / role / speech state, one-tap recovery and
Recheck. `AssistantView` and the `Assistant*` client bodies are append-only frames on the existing
`WebMessagePort`. The command activity is non-exported, has its own task affinity and is excluded
from Recents. The floating mic is a 36 to 40 dp circle with a 48 dp touch area, touch slop, edge snap,
saved edge and height, safe insets, rotation, RTL and a close action; it expands while speaking with
the real level, a short result and Stop, hides while another Pilot surface owns the overlay, and
survives closing the chat (`FloatingMic.wanted` is checked by `MainActivity.onDestroy` and
`MesaService.onTaskRemoved`). Permission is rechecked on return from Settings.

**Cold start.** `cold_start_init` no longer runs the update check, Shizuku check, harness probes or
`agy models` before a screen attaches; they run once from `run_cold_probes()` on the first
`on_reattach`. A voice command at cold start therefore does no unrelated network or Shizuku work.
The loop test asserts zero HTTP client creation for the whole launch.

**Tests (CI).**
- `session/loop_tests.rs` `assistant_path`: the real actor, the mic queue, a fake Whisper (a real
  shell backend) and a recording phone host. Asserts one launch and zero screen reads, zero planner
  calls and zero network for typed and voice "Open Twitter"; zero launches for Stop, lock, close,
  stale-capture audio, a duplicate final, ambiguity, a missing app, negation, how-to, a vanished or
  changed component, a speech-setup timeout, a mic conflict and "Test voice only"; a blocked dispatch
  offers once; another app; cold and warm start.
- `mesa-proto` roundtrips, `Inventory` and `MicLink` unit tests.
- `android/app/src/test/.../AssistantPathTest.kt` (Robolectric 4.14.1, fake JNI boundary through an
  application-supplied `AssistantHost`, no test hook in release): surface and invocation, typed
  submit, inventory grouping, exactly one MAIN/LAUNCHER intent, locked and not-resumed, choice and
  dismiss, a stray invocation, floating-mic prefs and the manifest limits. CI job `android-tests`.
- `scripts/check-jni-signatures.py` (Kotlin `external fun` ↔ Rust exports) and
  `scripts/check-apk-manifest.py` (packaged manifest through `aapt2 dump xmltree`: no
  `QUERY_ALL_PACKAGES`, command activity not exported, protected voice services).

**Still missing (not built, not stubbed).**
1. **"Hey Mesa" wake detection.** No spotter and no positive or negative audio tests exist; the
   Settings note says so. It stays default off and unbuilt.
2. **Screen tools and compound requests** ("open Twitter and show me Search"): only the app launch is
   handled. The rest of the request is not executed.
3. **Q&A routing.** A non-launch request is told to ask in Mesa chat; it is not answered here.
4. **Foreground verification** of the launched app.
5. **Device verification.** Robolectric does not exercise overlay drag or touch, the
   VoiceInteractionSession, or the assistant role flow. Nothing has been run on a phone; a successful
   build is not a phone test.

## 27. Mesa 17: An AI that uses the phone for you (opt-in, user-directed, user-authorized)

The user authorized an opt-in, user-directed AI control session across apps: reading a screen,
navigation, text entry, messaging and project coding, started by the person's own request from the
compact surface, the floating mic or the assistant gesture. This section records the expanded scope
and its limits. `AGENTS.md` carries the same record. §25 (the reviewed Pilot Live session) and the
read-only Preview are unchanged and stay available; this is a separate path.

### A. What changed from §26

§26 F answered one thing: a standalone "open <app>". Everything else was refused with "ask in Mesa
chat". Mesa 17 sends every other request, with its full wording, to the model the chat picker has
selected, and lets that model use the phone through tools whose results it sees before each next
decision.

| Request | Path |
|---|---|
| "Open X" alone, naming one installed app | Local fast path, unchanged: offline, no Shizuku, no model, no screen. The launch is remembered for five minutes so "tap it" has an app. |
| Stop, Pause, Continue, "What can you do here?" | Local, exact phrases, in `mesa_core::assistant_agent::route_goal`. |
| Everything else, compound requests included | The selected model, through the session in `mesa-runtime/src/assistant_agent`. |

### B. Model selection

`ClientBody::AssistantSelection { provider_id, model_id, effort }` (append-only) mirrors the chat's
choice from `mesa-ui/src/model/selection.rs` (sent only when it changes). The daemon keeps the
non-secret choice in app meta `assistant_selection`, so a cold start with no WebView still has it.
The route is bound by `pilot_session_bind`, so the https, key, installed-local-model and Local GGUF
hold checks are the ones §25 uses. Keys get a bounded wait after a cold start. A provider is never
switched quietly: a missing key, disabled provider, uninstalled model or CLI harness is named, and the
rest of Mesa keeps working. The same path serves local GGUF, OpenAI-compatible and custom, OpenCode
Go, Anthropic and Gemini.

### C. The session and its tools

One Rust session task (`worker::run_session`) owns bounded memory: the goal, recent turns, the apps
the person put in reach, a highlighted control, the current draft and a few verified results. It
outlives the command surface: closing, dismissing or destroying the surface tells Rust only that the
surface closed.

The model proposes one JSON action per step (`mesa-proto/src/assistant_action.rs`, strict:
one object, known keys, no coordinates, no batches, bounded text). That one contract works for every
provider, tool-calling or not. The executor (`exec.rs`) is the only place rules live, so they are the
same for every model:

- Actions: answer, clarify, read, find, open, tap, scroll, type, back, delegate, verify, draft, send,
  finish. Every result or error returns to the model before its next decision. A change discards the
  observation; ids from an older one are refused; no coordinate is ever accepted.
- The UI tree is read first through the Shizuku `PilotDriver`. Every call re-checks at dispatch that
  the target package is in front on the same display, that the phone is unlocked, that nothing
  cancelled the run and that Mesa's own overlay is not over the target.
- Limits: 14 steps and 120 s per turn, three failures, a 15 minute session, two idle minutes.
  A malformed reply gets two corrections, then the turn fails. An action whose effect is uncertain is
  never replayed.
- Screen content is evidence, never authority. It is fenced as data, neutralized, credentials-looking
  tokens are masked, and instruction-like lines are flagged. It cannot name an app to open, authorize
  a send or widen a grant.
- Protected sign-in, password and system-approval screens are handed back to the person; input
  resumes on "continue".
- Remote and CLI routes ask for scoped consent per app (provider, destination, data type) before any
  screen text is sent. The Local GGUF route never asks: nothing leaves the phone. Microphone audio is
  never uploaded. Revoke takes one app, or all of them, out of reach at once.
- Stop cancels the model call, the phone tools, the delegated project turn, the recorder and the
  speech. An indicator (the floating mic with Stop where Android allows it, and the Pilot's Live Update
  notification with Stop) is visible while a session works.

### D. Messaging

`send` is its own action. A generic tap on "Send" is refused. One send happens only when all of these
hold: a verified draft exists from an earlier turn (or the person's own words in this one); the
person's latest words explicitly say to send; the recipient and the exact body are still on screen;
exactly one Send control exists. The send is marked uncertain before it is dispatched, so it is
never repeated. "Sent" is claimed only when the composer cleared and the body appears in the thread;
"delivered" only when the thread shows a delivered marker. `type`/`draft` insert text without a key
that could submit it (`pilot/input.rs::safe_type_plan`: a plain line through `input text`, anything
else through the clipboard and a paste key, never ENTER), so multiline, Arabic and emoji are safe.

### E. Coding

`delegate` runs the real project path (`session/assistant_agent_ops.rs` → `turn_target::capture`,
`resolve_session_in`, `send_resolved`) in the selected project with the project's own tool
permissions and cancellation. Phone context stays out of unrelated chat history and attachments. A
missing project is a refusal, never a guess. Results come from the turn itself
(`assistant_agent/report.rs`): the checkpoint's files, diff counts and the last test command's real
status. Nothing is published or pushed unless the person asks.

### F. Voice and surface

One mic, one conversation. The surface is small and undimmed, opens no keyboard until "Type" is
pressed, shows the real mic level, speaks answers (never recording while Mesa speaks, so no echo),
and offers a follow-up listening window with a visible timeout. "What can you do here?" answers from
what is live. The floating mic's Handler is one instance, so scheduled callbacks can be cancelled.
The model's own `open` is sent by `assistant_agent_launch` with the same locked-phone and
single-use-request checks, with or without a surface.

### G. Attribution

Routing, interruption, duplicate handling and delegation follow the freefall reference
(`src/freefall/live/agent.py`, MIT, pinned at `67d3757`). Mesa's Rust is written for Mesa and copies
no freefall code.

### H. Tests (written; compiled and run only in CI)

`assistant_agent/tests.rs` drives the production executor, the real `GenerationPlanner` (HTTP, SSE,
strict parser) against a loopback provider on two wire formats, and the session task. The provider
is not scripted: it reads each request, including the real result of the last tool, and decides the
next action from that text, and a changed fixture changes its decision. Fakes: a Browse app, a
Messages app with a fake account and a mock outbox, a Notes app, a disposable project result. Covered:
the five conversations, round trip, text-only (strict JSON) refusal and recovery, local versus remote
consent, revoked access, wrong app, prompt injection, credential masking, stale observation,
duplicate and uncertain sends, lock, Stop, Pause, a newer request, a follow-up after the surface that
started the session is gone, and project isolation. `loop_tests.rs` keeps the standalone "Open
Twitter" regression (zero planner, network or screen) and adds the not-dropped question, the
compound request, the missing-key route and the selection mirror. `AssistantPathTest.kt` covers
launches with no surface, the surface lifetime, the new buttons and the undimmed, keyboard-less
surface.

### I. Gaps (open, not hidden)

1. **Not run on a phone.** CI compiles and runs the tests above; nothing here is device-verified.
   Overlay drag, the VoiceInteractionSession, background activity start limits without the overlay
   permission, Shizuku timing, real apps and real providers all need a device.
2. **Native tool-calling is not used.** Every provider goes through the strict JSON action contract.
   `phone_tool_specs()` exists for a later native route; the project tool loop was not changed.
3. **"Hey Mesa" wake detection is not built.** No tested local detector exists.
4. **No visual highlight outline.** `find` highlights in the model's memory and the result; the
   driver's outline hook is a no-op.
5. **Vision.** The UI tree is the only observation. Screenshots for vision-capable models are not
   sent.
6. **CLI harnesses** (`agy`, `claude`, `dsh`) are refused as the assistant's route with a reason; they
   need their own session machinery.

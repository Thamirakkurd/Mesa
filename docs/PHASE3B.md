# Phase 3B — Unified Fix & Feature Pass

Baseline: `3d72109` ("Fix V12 migration on minimal DBs lacking messages table").
Implemented in Sections 1–12 of the Phase 3B pass; this document is Section 12
(docs and invariant updates). Companion text: `ARCHITECTURE.md` §5 and the
Phase 3B subsection of `AGENTS.md`. The CI gates below run in
`.github/workflows/ci.yml` — this project is phone-first, so no gate is run
locally.

## User-authorized scope change

The user explicitly authorized bringing three previously excluded capabilities
into scope. This supersedes the Phase 3A ship-time statement that Mesa
implemented no tool loop or orchestrator of its own, and the corresponding
pre-3B `AGENTS.md` exclusion entries for sectioned orchestration, autonomous
tool-calling loops and Table screens:

1. **Orchestrator Mode** — bounded, user-initiated, settings-gated pipelines
   (Section 3 of the pass), promoted from Sectioned Mode.
2. **API agentic tool loop** — a capped (15-iteration), project-confined
   PRoot tool loop for direct API providers (Sections 1–2).
3. **Table Mode** (`مێزە`) — a 2–5 seat multi-model roundtable (Section 4).

Still excluded (unchanged): no skills registry, no full Files or Skills
product screens, no WebSocket / `127.0.0.1` fallback, no cleartext
`network_security_config`, and Google sign-in for Gemini stays removed
(API-key provider only). Any *new* autonomous capability beyond the bounded
Phase 3B loops needs a fresh recorded scope authorization.

Strict invariant preserved throughout: 100% of logic stays in Rust
(`mesa-core`, `mesa-proto`, `mesa-runtime`, `mesa-ui`). Zero new business
logic, HTTP clients or parsers in Kotlin/Java — the Android side gains only
thin OS primitives (the `PackageInstaller` / `FileProvider` install intent
and the `canRequestPackageInstalls()` settings handoff). `mesa-core` remains
pure sync Rust (zero `tokio`, `reqwest`, `jni`).

## What shipped (Sections 1–11)

| Pass section | Shipped surface |
|---|---|
| 1 | Workspace system context block for every non-`General` API turn: project name, `/workspace/<project>`, git remote (userinfo stripped), branch, bounded `git status --short`, bounded top-level listing (`mesa-runtime/src/generation/workspace_ctx.rs`). |
| 2 | API agentic tool loop for OpenAI-compatible/OpenRouter, Anthropic, Gemini and OpenCode Go: `list_dir` / `read_file` / `grep_search`, plus `write_file` / `edit_file` / `run_command` when not read-only, plus enabled MCP tools (`mesa-pilot` under Shizuku). 15-iteration cap; one-shot HTTP 400 no-tools retry keeping the workspace block. |
| 3 | Live `agy` models via `COLUMNS=200 agy models` (startup on empty cache, Refresh, post-sign-in), grouped bases with `XHigh` only on `-xhigh` slugs, SQLite `harness_models` cache; composer draft preserved across finished streams. |
| 4 | Orchestrator settings model + schema V13 (`SectionedSettings` canonical fields, clamps, legacy mirrors) and proto wiring. |
| 5 | Read-only enforcement everywhere: `harness/permissions.rs` translation table + read-only API tool schemas + `dsh` policy mapping. |
| 6 | Orchestrator pipelines engine: the four pipelines, Auto-fix loop, quota fallback failover. |
| 7 | Orchestrator UI: rename, pipeline picker, Auto-fix/Read-only toggles, populated role pickers. |
| 8 | Table Mode backend (`mesa-core` V14, `mesa-proto` frames, `mesa-runtime` rounds/chair/handoffs). |
| 9 | Table Mode UI (`مێزە`): seat picker, chair designation, live seat cards, synthesis card. |
| 10 | In-app updater hardening in Rust + minimal installer shim (see below). |
| 11 | One-tap CLI updates for `agy` / `claude` / `dsh` and the first-class DeepSeek `dsh` harness (see below). |

### API tool loop details

Tools execute inside PRoot confined to `/workspace/<project>`; absolute paths
outside the project and `..` escapes are rejected. Outputs truncate at
32 KiB on a char boundary. Read-only mode omits the mutating tools from the
schema entirely (a read-only model cannot call what it was never offered).
Provider adapters (OpenAI, Anthropic, Gemini) translate the same canonical
tool set into each wire dialect; the 400-fallback decision is
`should_retry_without_tools`: HTTP 400 only, body mentioning tools/functions,
at most once, spending no iteration.

### Orchestrator Mode details

Four selectable pipelines (`OrchestratorPipeline`): **Executor + Review**,
**Planner + Executor**, **Planner + Executor + Reviewer**, and
**Sectioned (Parallel Blind Worktrees)** — the persisted default, so pre-3B
rows and payloads keep their previous behaviour. Planner pipelines pause at
Plan Approval unless `Auto-run` is ON; Executor + Review never pauses.
Sectioned runs spawn up to `parallel_concurrency` (default 3, `1..=6`) blind
subagents in `mesa/<run-id>/sec-<n>` worktrees and merge with
`git merge --no-ff` (clean merges cost 0 LLM tokens; conflicts abort the
merge, pause and notify, with a 1-shot hunk-only AI resolver).

**Auto-fix** (default OFF, `max_fix_cycles` default 2, clamped `1..=5`):
blocking Reviewer findings loop to the Executor — or the Fixer role model
when Role Routing is on — with only the structured issue list + relevant diff
hunks; fixes re-verify and return to the Reviewer until approval or the cycle
cap. **Read-only** overrides the selected permission mode for every agent:

| Surface | Read-only spelling |
|---|---|
| `agy` | `--mode=plan` |
| `claude` | `--permission-mode plan` |
| `dsh` | `--permission-mode read-only` |
| Direct API | read-only tools only (`list_dir`, `read_file`, `grep_search`) |

Role pickers (Planner, Executor / Parallel Executors, Reviewer, Fixer,
Quota Fallback) list `Default (active chat model)` plus every usable model
from configured API providers and ready CLI harnesses (`AGY` grouped models,
`CLAUDE`, `DEEPSEEK`); selections persist in SQLite and a `429` / quota
exhaustion fails over to the Quota Fallback automatically.

### Table Mode details

2–5 seats (`TABLE_MIN_SEATS`/`TABLE_MAX_SEATS` = 2/5), any mix of ready CLI
harnesses and configured API providers, plus a designated Chair. Read-only
workspace context is ON by default inside a project. Round 1 dispatches
blind and in parallel (isolated sessions, live cards); optional Round 2
cross-critique feeds each seat the labelled Round 1 answers of the others;
the Chair then synthesises consensus, unresolved trade-offs and a
recommended spec, with **Send to Orchestrator** / **Send to Chat** handoffs.
Settled runs persist (V14) and replay in `AppSnapshot`; live seat/chair
deltas stream on the Control lane.

## Schema V13 / V14 (current `SCHEMA_VERSION = 14`)

Migrations replay in order, each in its own transaction stamping its
`user_version`, so an interrupted upgrade resumes at the next step
(`crates/mesa-core/src/sqlite/migrate.rs`). Neither version persists secrets.

### V13 — Orchestrator Mode controls on `sectioned_settings`

Ten columns added to the singleton settings row, each only when missing via
`pragma_table_info('sectioned_settings')` (the `MIGRATION_V13` SQL string is a
comment-only no-op; the migrator performs the idempotent `ALTER TABLE`s, so
replaying a V12 file can never fail on a duplicate column):

| Column | Type / default | Meaning |
|---|---|---|
| `pipeline` | `TEXT NOT NULL DEFAULT 'sectioned'` | `executor_review` / `planner_executor` / `planner_executor_reviewer` / `sectioned` |
| `auto_fix` | `INTEGER NOT NULL DEFAULT 0` | Auto-fix loop on/off |
| `max_fix_cycles` | `INTEGER NOT NULL DEFAULT 2` | Clamped `1..=5` in proto `normalized()` |
| `read_only` | `INTEGER NOT NULL DEFAULT 0` | Global Orchestrator safety switch |
| `parallel_concurrency` | `INTEGER NOT NULL DEFAULT 3` | Clamped `1..=6`; canonical wave size |
| `role_planner` | `TEXT` (nullable) | `NULL` = Default (active chat model) |
| `role_executor` | `TEXT` (nullable) | Executor / Parallel Executors role |
| `role_reviewer` | `TEXT` (nullable) | Reviewer role |
| `role_fixer` | `TEXT` (nullable) | Fixer (Auto-fix / merge-conflict resolver) |
| `role_quota_fallback` | `TEXT` (nullable) | Automatic `429` failover model |

Backfill on freshly migrated rows (same transaction): `parallel_concurrency`
← legacy `concurrency`; each role ← its legacy `*_model` string via
`NULLIF(..., '')`. Unknown persisted pipeline labels parse to `Sectioned`.
Legacy `concurrency` / `*_model` columns are kept as mirrors for existing
consumers; new code mutates only the canonical fields.

### V14 — Table Mode runs and seats

```sql
CREATE TABLE table_runs (
  id TEXT PRIMARY KEY, session_id TEXT NOT NULL, prompt TEXT NOT NULL,
  chair_provider_id TEXT NOT NULL DEFAULT '',
  chair_model_id TEXT NOT NULL DEFAULT '',
  read_only_ctx INTEGER NOT NULL DEFAULT 1,
  cross_critique INTEGER NOT NULL DEFAULT 0,
  status TEXT NOT NULL DEFAULT 'running',
  synthesis TEXT NOT NULL DEFAULT '', created_at_ms INTEGER NOT NULL);
CREATE INDEX table_runs_session ON table_runs(session_id, created_at_ms);

CREATE TABLE table_seats (
  id TEXT PRIMARY KEY,
  run_id TEXT NOT NULL REFERENCES table_runs(id) ON DELETE CASCADE,
  session_id TEXT NOT NULL, seat_index INTEGER NOT NULL,
  label TEXT NOT NULL DEFAULT '', provider_id TEXT NOT NULL,
  model_id TEXT NOT NULL DEFAULT '', round INTEGER NOT NULL DEFAULT 1,
  content TEXT NOT NULL DEFAULT '', error TEXT NOT NULL DEFAULT '',
  status TEXT NOT NULL DEFAULT 'pending', created_at_ms INTEGER NOT NULL,
  UNIQUE(run_id, seat_index));
CREATE INDEX table_seats_run ON table_seats(run_id, seat_index);
```

Only non-secret provider/model ids, labels and settled seat content are
stored. `list_table_runs` returns the newest 20 runs per session for replay.

## DeepSeek `dsh` harness

`DEEPSEEK` is a first-class third CLI harness alongside `AGY` and `CLAUDE`
(provider id `cli-deepseek`; slugs `deepseek` / `dsh` / `cli-dsh`) in
Providers & Models, the top model dropdown, Orchestrator Mode and Table Mode.

- **Install:** ensure Node.js `>=22.19` / `24.x` in PRoot (NodeSource
  `setup_24.x`, serialized behind the guest-jobs mutex), then
  `npm install -g @deepseek-ai/dsh@latest`, symlink
  `/usr/local/bin/dsh → /root/.local/bin/dsh`, verify `dsh --version`.
- **Auth/config:** `DEEPSEEK_API_KEY` and optional `DEEPSEEK_BASE_URL`
  (default `https://api.deepseek.com`) live only in the AndroidKeyStore vault
  slots `deepseek` / `deepseek_base_url`. Rust writes them to
  `/root/.dsh/.credentials.yaml` at mode `0600` (`DSH_HOME=/root/.dsh`) and
  clears the file on sign-out. The vault stays the source of truth; the key
  never enters SQLite, logs or JS/WebView storage and is never echoed to the
  UI. Telemetry is disabled by default (`DSH_TELEMETRY_DISABLED=1`).
- **Headless execution:** `dsh --profile headless "<prompt>"` in the active
  `/workspace/<project>`; `--permission-mode` maps Mesa modes
  (`plan` → `read-only`, `accept-edits` → `workspace-write`,
  `auto` → `danger-full-access`; Read-only forces `read-only`); a model flag
  is passed only for a non-empty, non-`default` override. `dsh` has no known
  resume flag (stored CLI session ids are ignored); a clean exit counts as
  done, while failures surface the real exit code and stderr tail.
- **Models & MCP sync:** models parse from `~/.dsh/settings.yaml` (`model:`
  scalar / `models:` list; YAML and JSON tolerated), falling back to
  `deepseek-v4-pro` and `deepseek-v4-flash`
  (`default_dsh_models()`), with canonical thinking/effort tiers. Enabled MCP
  servers (including `mesa-pilot`) sync into `root/.dsh/settings.yaml` as
  JSON (a YAML superset); a pre-existing non-JSON YAML document is preserved.
- **One-tap updates** (every installed harness card, next to **Refresh**,
  live log, automatic post-update `--version` + model refresh; Refresh-time
  version checks are non-blocking): `agy` → `agy update` with clean-reinstall
  fallback (`curl -fsSL https://antigravity.google/cli/install.sh | bash` +
  `/usr/local/bin/agy` symlink refresh); `claude` → `claude update` (native)
  or `npm install -g @anthropic-ai/claude-code@latest` (npm) + symlink
  refresh; `dsh` → `npm install -g @deepseek-ai/dsh@latest` + symlink refresh.

## In-app updater hardening

All in `mesa-runtime` (`update/`); Kotlin contributes only the
`PackageInstaller` shim. API requests carry
`Authorization: Bearer <github_token>`, `Accept: application/vnd.github+json`
and `User-Agent: Mesa-Android`. Discovery tries
`GET /repos/Thamirakkurd/Mesa/releases/latest` and, on `404`, falls back to
`GET /repos/Thamirakkurd/Mesa/releases?per_page=10`, selecting the newest
non-draft release with the running package's APK (`mesa-arm64.apk` for
`com.thamir.mesa`; the retired `mesa-dev-arm64.apk` is only read for legacy
`.dev` installs and is no longer published).
Private-repo downloads use the API asset URL (`asset.url`, never
`browser_download_url`) with `Accept: application/octet-stream` and a custom
redirect policy that strips `Authorization` on cross-origin redirects.
Downloads verify SHA-256 against `SHA256SUMS.txt` when present, land in
app-private cache, and install via `PackageInstaller`/`FileProvider` (opening
`ACTION_MANAGE_UNKNOWN_APP_SOURCES` when `canRequestPackageInstalls()` is
false). Progress is staged — `Checking…` → `Downloading X / Y MB` →
`Verifying SHA-256` → `Installing` — with exact HTTP/OS errors on failure.

## Verification matrix — what CI must pass

`.github/workflows/ci.yml` (two stages: Linux gates → 16 KB-aligned signed
APK build/publish) must be green on every Phase 3B change. Nothing here is
run locally (phone-first rule); Section 12 verifies docs statically only.

| # | Gate (CI step) | Command / check | Phase 3B coverage it protects |
|---|---|---|---|
| 1 | Format | `cargo fmt --all -- --check` | Hand formatting to rustfmt defaults |
| 2 | Clippy (native) | `cargo clippy --workspace --exclude mesa-ui --all-targets -- -D warnings` | `too_many_lines` (120) + all lints in new engine/harness/updater code |
| 3 | Clippy (WASM UI) | `cargo clippy -p mesa-ui --target wasm32-unknown-unknown -- -D warnings` | Orchestrator/Table UI compiles for `wasm32` |
| 4 | NDK check/clippy | `cargo ndk --target arm64-v8a … check/clippy -p mesa-runtime` | Daemon cross-compiles for Android |
| 5 | Unit tests | `cargo test --workspace --exclude mesa-ui` | Areas 6a–6f below |
| 6 | Supply chain | `cargo deny check bans` | No `openssl`/`native-tls`; leaf-wrapper bans intact |
| 7 | Core purity | `bash scripts/check-core-purity.sh` (`cargo tree -p mesa-core`) | Zero `tokio` / `reqwest` / `jni` / `mesa-runtime` in `mesa-core` |
| 8 | ELF alignment | `scripts/check-elf-align.sh` + `scripts/check-16kb.sh` | 16 KB page alignment (daemon, PRoot, the APK) |
| 9 | Signing | `apksigner verify --print-certs` (production APK) | Persistent release signing secrets |
| 10 | Publish | Release assets `mesa-arm64.apk`, `SHA256SUMS.txt` (single entry); non-draft/`--latest` verification | The production APK the updater fallback selects |

Unit-test coverage CI must keep green (`cargo test`, gate 5):

- **6a — Workspace + tool loop:** workspace system-block rendering/injection;
  read-only vs full tool schemas per dialect (OpenAI, Anthropic, Gemini);
  path confinement; 15-iteration cap; HTTP 400 retry-once-without-tools
  (and its negatives: 401/429/non-tool 400/already-retried).
- **6b — Live AGY models:** `COLUMNS=200 agy models` parser returning all six
  grouped bases (`Gemini 4 Neon`, `Gemini 4 Carbon`, `Gemini 4 Hydrogen`,
  `Claude Opus 5.5`, `Claude Sonnet 5.5`, `Orchestrator`), `XHigh` offered
  only where an `-xhigh` slug exists, suffix-folding edge cases (`-xhigh`
  never read as `-high`), ANSI-tolerant parsing.
- **6c — Orchestrator engine:** all four pipelines' stage lists and
  Plan-Approval pauses; Auto-fix termination (pass on retry, max-cycle stop,
  Fixer routing); Read-only enforcement for `agy` (`--mode=plan`), `claude`
  (`--permission-mode plan`), `dsh` (`read-only`) and API tool schemas;
  V13 defaults/clamps/backfill and V12→V13→V14 replay idempotence
  (`SCHEMA_VERSION == 14`).
- **6d — Table Mode:** seat-count/chair validation, blind Round 1 fan-out
  planning, optional Round 2 cross-critique prompts, Chair synthesis prompt
  sections, V14 run/seat round-trip + cascade.
- **6e — Updater:** `/releases/latest` 404 → `/releases?per_page=10`
  fallback selection of the newest non-draft flavor APK; API `asset.url`
  preference over `browser_download_url`; cross-origin redirect strips
  `Authorization` (token never leaves `api.github.com`); SHA-256 mismatch
  rejection; version-code comparison.
- **6f — CLI updates + `dsh`:** update-command selection (`agy update` +
  reinstall fallback, `claude update` vs npm by install kind,
  `npm install -g @deepseek-ai/dsh@latest`); `dsh --profile headless` argv
  builder (model/permission mapping, Read-only override, no resume flag);
  `dsh` install script gates (Node `>=22.19`, NodeSource, symlink);
  credentials YAML quoting + `0600` write/clear; `settings.yaml` model
  parsing (scalar/list/JSON) + shipped defaults; MCP sync preserving
  non-JSON YAML.

Docs-only static verification (Section 12, local): `git diff --check` clean,
and the `AGENTS.md` / `ARCHITECTURE.md` exclusions no longer contradict the
shipped Orchestrator Mode, API tool loop or Table Mode.

### After CI is green — on-device smoke (not a CI gate)

1. Clone/open a project, send an API-model turn: the reply uses real repo
   context; a read-only turn offers no mutating tools.
2. Providers & Models: `agy` models repopulate on Refresh with `XHigh` on
   Neon/Hydrogen; composer draft survives a finished stream.
3. Orchestrator: each pipeline runs end-to-end (approval pause with
   `Auto-run` OFF); Auto-fix cycles on a review failure; Read-only leaves
   `git status` clean; role pickers list API + `AGY`/`CLAUDE`/`DEEPSEEK`
   models beyond `Default`.
4. Table Mode (`مێزە`): 2–5 seats stream blind Round 1 cards, Round 2 (when
   enabled) cross-critiques, Chair synthesis offers both handoffs.
5. Diagnostics → Updates on a prerelease-only/private repo: no bare `404`;
   download → SHA-256 → install completes in place.
6. CLI cards: **Update** each harness (log ends clean, version/models
   refresh); install `dsh`, set its vault key, run a headless turn in a
   project, and confirm `~/.dsh/settings.yaml` MCP sync landed.

### Regressions to re-check

Every Spike 1/2 control reachable from Diagnostics; Phase 1/2/3A flows
(sessions, projects, PTY, harness sign-in, updater) unregressed; keys/PATs
AndroidKeyStore-only (plus the documented `dsh` `0600` guest derivative);
dark edge-to-edge bars with no scrimmed status bar; 16 KB alignment and
`seccomp: on` unchanged.

# Phase 4 Unified Report — Stress-Test Fixes, Supercharged `mesa-pilot`, Quota Efficiency, Files/Preview, Voice, Local GGUF, Search/Fork/Telemetry

Baseline: `d5e43d2` (Release v5.0.10). Companion docs:
[`docs/PHASE4.md`](docs/PHASE4.md), [`ARCHITECTURE.md`](ARCHITECTURE.md) §6,
[`AGENTS.md`](AGENTS.md) Phase 4 subsection. Schema: **V15** (tool traces),
**V16** (usage telemetry), **V17** (FTS5 search) — `SCHEMA_VERSION = 17`.
Tool-loop default cap: **40** (`10..=100`).

Verification note: this project is phone-first. No local `cargo`/`gradle`
builds were run; everything below was verified statically (`git diff`,
grep/symbol audits, `bash -n`, YAML parse) and is compiled/tested only by
GitHub Actions (`.github/workflows/ci.yml`).

## Commits per section

| Section | Commit | Headline |
|---|---|---|
| 1 | `79a897b` | GitHub auth env injection; cap 40 + Continue; retry; `\n\n`; checkpoint layout |
| 2 | `e57f217` | Schema V15 tool traces; history replay; collapsible tool pills |
| 3 | `57a5a94` | Pilot path translation; stdin `install_apk`; serialized `rish`; nav tools |
| 4 | `9fe6b66` | `capture_burst` ≤4 FPS; dedup; 2×2 contact sheets; image tool results |
| 5 | `e365fd8` | Closed-loop CI/release/install tools; pilot contract + built-in skill |
| 6 | `981232f` | Live Update notification + overlay pill; auto-return to Mesa |
| 7 | `fee43bc` | Quota engine: cache breakpoints, pruning, compaction, digests |
| 8 | `3b24675` | Files explorer + code viewer/Quick Edit; localhost Preview |
| 9 | `9c8cd48` | Voice-to-prompt (SpeechRecognizer / opt-in Whisper) |
| 10 | `1fa0c85` | Local GGUF provider (`llama-server` 127.0.0.1:9931) |
| 11 | `3048ae6` | FTS5 search, Fork from here, Markdown export, USD telemetry |
| 12 | this commit | Scope record (`ARCHITECTURE.md` §6, `AGENTS.md`, `docs/PHASE4.md`), test-matrix audit, this report |

The Section 12 commit also carries the post-review hardening pass over
Sections 1–11: capped-iteration tool execution, per-iteration usage
accumulation, generation-tagged auto-return attribution, tool-result token
redaction, Android 16 `ProgressStyle` API corrections, the Whisper
`recorded` handshake, and function-length splits keeping every function
under the 120-line clippy limit.

## Section notes (files + tests)

1. **GitHub auth + tool-loop fixes** — `git/auth_env.rs`,
   `shell/launch.rs` (`extra_env`), all `LaunchOptions` sites,
   `provider/tool_loop.rs`, `generation/http.rs` (retry), proto
   `SetToolLoopCap`/`ContinueTurn`, Settings stepper, checkpoint CSS.
   Tests: `github_env_*`, `askpass_script_*`, `extra_env` envp, `clamp_cap`,
   cap verdict at 40, `is_transient`/backoff, `separator_*`, `files_label_*`.
2. **Persisted tool turns** — `mesa-core` V15 migration + `tool_trace`,
   `LiveGen` trace collection, history expansion, `ToolPill` UI. Tests:
   V14→V15 migration, `trace_round_trips_through_finalize_and_load`,
   history-expansion alternation, pill status/window.
3. **Pilot core** — `pilot/paths.rs`, stdin/timeout/interrupt `rish` runner,
   `rish_lock` serialization, `install_apk` + `dumpsys` verify,
   `wait_for_ui`/`get_current_activity`/`return_to_mesa`. Tests: path
   translation/rejection, exact stdin command, version/activity parsing,
   dev-flavor component, mutex non-overlap (14 tools).
4. **Burst capture** — `pilot/burst.rs` (clamps, timestamps, dedup,
   contact sheets, trigger parser, `screenrecord` SIGINT, ffmpeg +
   screencap fallback), screenshot quality/high-res params,
   `ToolResultData.images` in Anthropic/OpenAI/Gemini dialects. Tests:
   clamp bounds, `0.00/0.25/0.50/0.75` timestamps, dedup keep/drop,
   3→1 / 5→2 sheets decode as 2×2 JPEG, dialect image parts (15 tools).
5. **CI loop + contract** — `pilot/ci_tools.rs`
   (`ci_trigger_or_watch`, `ci_create_release`,
   `ci_download_and_install_apk`), token push on set/clear/startup,
   `PILOT_CONTRACT` in `render_workspace_block`, built-in
   `mesa-pilot-workflow` skill synced to agy/claude/dsh. Tests:
   `glob_match`, `pick_asset`, `is_run_id`, log-tail bounding, release
   upsert decision, contract presence, watch-loop cancellation (18 tools).
6. **Live progress + auto-return** — `pilot/status.rs`
   (`PilotStatusUpdate`, `step_label`, `leaves_mesa`), status/host sinks,
   capture hide/show, finalize auto-return (chat/harness), `PilotAction`
   JNI, overlay toggle. Tests: labels, encode (no newlines), exactly-once
   return with/without Shizuku, `pilot_clear` host request.
7. **Quota engine** — `provider/quota.rs` (`apply_cache_breakpoints` ≤4,
   `prune_history_images`, `head_tail_truncate`, `digest`,
   `commit_message_from_stat`), `QuotaSettings` (meta-persisted, snapshot),
   `read_file` line ranges, deterministic MCP sort, compact snapshots.
   Tests: breakpoints per dialect (none for plain OpenAI / cached-off),
   image-breakpoint skip, prune-last-2 and keep-0, ANSI+head/tail, digest
   format/idempotence, commit-message parsing.
8. **Files + Preview** — `files/{tree,ignore,ports}.rs`, `session/files_ops.rs`,
   proto frames, `FilesView`/`CodeView`/`PreviewSheet`, `PreviewActivity`,
   loopback-only `preview_network_security.xml`. Tests: `safe_join`
   escapes/absolute/symlink, gitignore rules, porcelain badges, read/write
   + stale-mtime rejection, proc-net tcp/tcp6, preview-URL normalisation,
   tokenizer smoke tests.
9. **Voice** — `SpeechShim.kt`, `session/voice_ops.rs`,
   `devtools` whisper builders, composer mic + ghost line, Settings engine
   toggle (hidden without `whisper-cli`). Tests: `append_transcript_*`
   (empty/trailing-space/Kurdish/Arabic), whisper args, detection parser.
10. **Local GGUF** — `local_llm/{server,models}.rs` (pinned SHA-verified
    b5200 install, `server_args`, health poll, idle stop, resumable HF
    download), `local-gguf` provider routing (loopback base, no key),
    Providers & Models card. Tests: exact server args, `should_idle_stop*`,
    HF URL validation, range-resume, routing drops key.
11. **Search/Fork/Export/Telemetry** — `mesa-core` `search.rs`/`usage.rs`/
    `pricing.rs`/`export.rs`, V16/V17 migrations with `LIKE` fallback,
    provider cached/thinking token parsing, finalize ledger writes,
    `history_ops.rs`, drawer search + jump-to-message, message `⋯` menu,
    usage footers + Settings panel. Tests: V14→V17 replay, FTS trigger
    update/delete tracking, `fts_query_*`, fork fidelity, export golden,
    `cost_micro_*`, `format_usd_*`, `rollup_*`, `billing_*`, LIKE snippet.
12. **Audit + docs** — this report, `docs/PHASE4.md`, `ARCHITECTURE.md` §6,
    `AGENTS.md` Phase 4 subsection; three gap tests added (image-part
    cache-breakpoint skip, prune `keep=0`, `like_snippet`); CI/Kotlin/
    purity audits below.

## Android shell audit (thin shims only)

All logic stays in Rust. Kotlin files and their single responsibility:

| File | Role |
|---|---|
| `MainActivity.kt` | WebView host, host-request dispatch, overlay-settings intent |
| `MesaService.kt` | FGS host, `pilot_status`/`pilot_clear`/overlay-hide/show kinds |
| `MesaNative.kt` | JNI facade (`external fun`s only) |
| `PilotProgressNotifier.kt` | Android 16 `Notification.ProgressStyle` Live Update + fallback |
| `PilotOverlay.kt` | Opt-in `TYPE_APPLICATION_OVERLAY` draggable pill |
| `SpeechShim.kt` | `SpeechRecognizer` partials / WAV recorder forwarding |
| `PreviewActivity.kt` | Second WebView for localhost preview + console relay |
| `ProviderKeyStore.kt` | AndroidKeyStore vault record (pre-Phase-4; only `org.json` user) |
| `FrameMonitor.kt`, `HostStatusProbe.kt`, `InsetsBridge.kt`, `PortBridge.kt`, `SessionKeeper.kt`, `RootfsInstaller.kt`, `UpdateInstaller.kt`, `UpdateStatusReceiver.kt` | Pre-existing spike/OS shims, unchanged in scope |

New JNI entry points (all covered by `scripts/check-jni-symbols.sh`):
`nativePilotAction`, `nativePreviewConsole`, `nativeSpeechEvent`.
`grep` audit: no `HttpURLConnection`/`OkHttp` anywhere under `android/`;
`org.json` appears only in the pre-existing `ProviderKeyStore.kt` vault
record — the four new Phase 4 shims carry strings only (tab-split), no
HTTP client, JSON parser or business logic. API-36 notification calls sit
behind `Build.VERSION.SDK_INT >= 36`.

## Invariant audit (static)

- `crates/mesa-core/Cargo.toml`: zero `tokio`/`reqwest`/`jni` (CI also runs
  `scripts/check-core-purity.sh` via `cargo tree`).
- `reqwest` only in `mesa-runtime`; `jni`/`nix` only in `mesa-runtime`;
  `dioxus` only in `mesa-ui`; `mesa-ui` does not depend on `mesa-core`.
- No `.so`/`.gguf` added under `android/` for local GGUF (runtime-fetched).
- `SCHEMA_VERSION = 17`; backup gate derives `1..=SCHEMA_VERSION`.
- CI publishes signed `mesa-arm64.apk` + `mesa-dev-arm64.apk` +
  `SHA256SUMS.txt` with `apksigner verify`, `zipalign -P 16` /
  `llvm-readelf -l` (via `check-16kb.sh`) and the JNI symbol check.

## On-device verification checklist

- [ ] Terminal/`run_command`: `git push` works with no login after setting
      a GitHub PAT; `gh run list` authenticated.
- [ ] `install_apk` with a `/workspace/...` path succeeds via stdin;
      returned `versionName`/`versionCode` match the installed build.
- [ ] `capture_burst(fps=4, duration_sec=1)`: one 2×2 sheet
      (`0.00s`–`0.75s`), overlay pill absent from frames, skipped
      timestamps reported on a static screen.
- [ ] Live Update chip shows step + progress during install/burst;
      Stop cancels; Back to Mesa returns; turn cancel auto-returns.
- [ ] Tool loop pauses at the cap with **Continue**; continued turn
      recalls earlier tool outputs (persisted trace).
- [ ] Cache-hit % rises across a multi-iteration loop (Usage & Quota).
- [ ] Files: Quick Edit a 2-line change and Save; Preview a PRoot
      `python3 -m http.server` page; console lines appear in the drawer.
- [ ] Voice: partials show as ghost text; final transcript appends to a
      non-empty draft without wiping it.
- [ ] Local GGUF: install `llama-server`, download a preset model, chat
      offline; server idle-stops after the configured window.
- [ ] Search a distinctive word → jump lands on the message; Fork from
      here branches at that turn; Export .md opens/saves.
- [ ] Per-turn footer shows tokens + `$` (metered) or
      `$0.00 (Free / Local / Subscription)`; Usage & Quota totals agree.

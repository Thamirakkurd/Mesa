# Mesa Pre-UI Hardening Pass — Report

## Summary

A staged hardening pass over the current Mesa codebase: fix every listed bug
in Checkpoints 1–3, remove bloat and deduplicate shared helpers
(Checkpoint 3), add a deterministic CI stress suite (Checkpoint 4) and a
zero-token on-device Full Device Self-Test (Checkpoint 5) — without ever
moving business logic out of Rust. `mesa-core` stays synchronous and pure
(no `tokio` / `reqwest` / `jni`); Android Kotlin stays a thin OS shim.

Work proceeds section by section; this report is appended to as each
section lands. All changes are verified statically on the phone (no local
`cargo` / Gradle builds — CI is the only compiler).

## Checkpoint 1 — Android OS Shims, `mesa-pilot` & CI/Release Fixes

### 1A. Android shell & OS shims

- **Android 16 Live Update permission** (`AndroidManifest.xml`): added
  `<uses-permission android:name="android.permission.POST_PROMOTED_NOTIFICATIONS" />`
  so `PilotProgressNotifier.kt` can actually promote ongoing pilot chips on
  Android 16 (previously `canPostPromotedNotifications()` could never be
  true, silently degrading Live Updates to plain notifications).
- **Back-exit no longer kills live runs** (`MainActivity.kt` `onDestroy`,
  `MesaService.kt`): `MainActivity` now stops `MesaService` only when
  `isFinishing && MesaService.activeSessions == 0 && !MesaService.liveRunActive`.
  `MesaService.liveRunActive` is a new `@Volatile` companion flag kept in
  sync with `keeper.pilotActive` on every `HOST_EVENT_PILOT_ACTIVE` edge,
  which covers agent generations, Orchestrator runs, Table runs and pilot
  runs alike. A finishing Activity during a live run now leaves the
  service (and its WakeLock) alive; `onTaskRemoved`'s pending-stop logic
  still stops it once the last run ends.
- **`.dev` flavor `rish` startup race** (`MesaService.kt`,
  `jni_host.rs`, `global.rs`): `MesaService.onCreate` now calls
  `MesaNative.nativeSetAppId(BuildConfig.APPLICATION_ID)` **before**
  `nativeStart(...)` (and keeps the post-start call). The JNI layer
  previously dropped a pre-daemon `nativeSetAppId` (`global::current()`
  was `None`); it now buffers the id in `global::PENDING_APP_ID`
  (`Mutex<Option<String>>`, validated) and `global::start` applies it via
  `daemon.set_app_id` immediately after daemon creation, so the
  generated `rish` script carries the correct flavor id from first boot.
- **Edge-to-edge toolbar insets** (`PreviewActivity.kt`): the activity now
  calls `enableEdgeToEdge()` and applies a
  `ViewCompat.setOnApplyWindowInsetsListener` on its root layout using
  `systemBars() or displayCutout()` insets (left/top/right/bottom padding,
  `WindowInsetsCompat.CONSUMED`), so the Back/Forward/Reload/Close bar
  never sits underneath the status bar or camera cutout on Android 16.
- **Separate SAF export MIME types** (`MainActivity.kt`): Markdown `.md`
  exports now use a dedicated `CreateDocument("text/markdown")` launcher
  (`saveMarkdown`) with `"Export saved"` / `"Could not save export"`
  feedback, while `.tar.gz` backups keep `application/gzip` with
  `"Backup copy saved"` / `"Could not save backup copy"`.
  `copyOutBackup` takes the success/failure message pair from its caller.
  Routing is by file extension in `requestBackupCopy`; the existing
  `canonicalBackupPath` allow-list already covers Rust's export directory
  (`files/cache/exports`) alongside `files/backups`, so no widening was
  needed.
- **Whisper `AudioRecord` stop/start race** (`SpeechShim.kt`): the shared
  `@Volatile recording` flag is replaced by a per-recording
  `AtomicBoolean` (`currentStop`) owned by each record thread.
  `stopRecording()` only signals the flag and parks the stopped thread in
  `lastThread` (never joins on the main thread); `beginRecording` now
  runs on a short-lived background thread that joins the previous thread
  (bounded 750 ms, serialized by a start lock) before creating the new
  `AudioRecord`, reporting `"Microphone still busy"` if the old thread
  survives the wait.

### 1B. `mesa-pilot` & CI artifacts

- **1B.3 cached status on warm-up** (`crates/mesa-runtime/src/pilot/mod.rs`):
  `warm_locked`, once `uid` is verified and `warmed` is set, now also
  updates the cached `ShizukuStatus` to `Connected` (uid + `uid=<uid>`
  message) when it is not already connected, so `return_to_mesa` never
  skips itself due to a stale pre-probe `Unknown` status.
- **App-id change recycles the pilot shell** (`pilot/mod.rs`,
  `pilot/rish.rs`, `pilot/persistent.rs`): `PilotService::set_app_id`
  compares against the previous id; on a change it clears `warmed` and
  `warmed_uid` and calls the new `RishRunner::reset()` (default no-op).
  `PersistentRishRunner::reset` kills and drops an idle persistent shell
  immediately (process-group SIGKILL + reader-task aborts, the sync part
  of the existing `clear_slot` recycle) and otherwise queues
  `recycle_pending`, which the next warm/exec honours through
  `clear_slot` before any reuse. It also clears the cached warm-up
  failure so the new id never replays an old handshake error.
- Regression tests (`pilot/mod.rs` tests):
  `set_app_id_change_clears_warm_state` (same id keeps warm state; changed
  id clears it, resets the runner, and re-warms cleanly) and
  `warm_up_marks_status_connected` (warm-up flips the cached status to
  `Connected` with uid 2000, and the auto-return path then runs).

- **`watch_logs` multi-PID / 0-PID handling (1B.2)**
  (`crates/mesa-runtime/src/pilot/apps.rs:307`, `:332`;
  caller `pilot/mcp.rs:636`): the brittle
  `logcat --pid=$(pidof …) … 2>/dev/null` command is gone. `watch_logs`
  now runs in two phases — `pidof '<pkg>'` (`pidof_command`,
  `apps.rs:315`) whose output is parsed in Rust by the pure
  `parse_pids` (`apps.rs:307`), then `watch_logs_command(pkg, pids, lines)`
  (`apps.rs:332`) builds the read: one PID → `logcat -d -t N --pid=P`;
  several PIDs (main + WebView renderer) → one `--pid` read per PID,
  each under an `echo '--- pid P ---'` header; zero PIDs (already
  crashed/exited) → a `--- <pkg> is not running (no pid found) ---`
  header, the crash buffer, and `logcat -d -t N | grep -F '<pkg>'`. The
  crash buffer is always appended and stderr is never suppressed.
  `crash_only` keeps its exact behaviour via `crash_only_command`
  (`apps.rs:321`). Test `watch_logs_resolves_pids_in_rust_then_reads_each_pid`
  (`apps.rs:578`) covers `pidof` quoting, pid parsing, and the exact
  1/2/0-PID commands.
- **Burst fallback fires `trigger_action` (1B.4)**
  (`crates/mesa-runtime/src/pilot/burst.rs:111`, `:635`, `:673`, `:771`):
  the timed `screencap` fallback in `screencap_frames` now receives the
  already-parsed trigger commands (the same slice `capture_burst` feeds
  the `screenrecord` script) and, after the first frame
  (`fallback_trigger_index`, `burst.rs:111`), waits `TRIGGER_DELAY`
  (150 ms, cancellation-aware) and runs `trigger.join("; ")` once via
  `run_with_timeout(..., CAPTURE_TIMEOUT)`. The trigger is built by the
  caller from `args` + the cached snapshot, so the fallback also fires
  it over the loopback MCP bridge where `workspace` is `None`. Tests:
  `fallback_trigger_fires_once_after_the_first_frame` (`burst.rs:953`),
  `trigger_ref_id_resolves_from_the_cached_snapshot_without_a_display`
  (`burst.rs:960`, `ref_id` with display `None`), and
  `burst_fallback_fires_the_trigger_after_the_first_frame`
  (`burst.rs:1148`, command-recording mock asserting the trigger lands
  exactly once between the two screencap frames).
- **Per-turn `auto_return_pilot` scoping (1B.5)**
  (`crates/mesa-runtime/src/session/pilot_ops.rs:118`, `:383`;
  `session/gen_ops.rs:782`): `auto_return_pilot` gained an
  `other_untagged_live: bool` parameter and takes the shared untagged
  left-Mesa slot only when it is itself untagged or no other harness
  turn is live (`should_take_untagged`, `pilot_ops.rs:383`). The finalize
  path computes `other_untagged_live` in `finalize_gen`
  (`gen_ops.rs:782`) as "some other live generation's provider id parses
  with `HarnessId::parse`", and all three call sites pass it
  (`gen_ops.rs:797`, `:815`, `:902`), so a finishing API turn can no
  longer steal the untagged slot from a concurrently running CLI
  harness turn. Tests `untagged_slot_is_taken_only_by_its_owner_or_when_no_harness_is_live`
  (`pilot_ops.rs:514`) and
  `api_turn_finishing_leaves_the_untagged_slot_for_a_live_harness_turn`
  (`pilot_ops.rs:522`: API turn finalizes while a `cli-agy` gen is live
  and `pilot_left_mesa_for(None)` stays set; the harness finalize then
  consumes it).
- **Multi-artifact CI APK selection (1B.6)**
  (`crates/mesa-runtime/src/pilot/ci_tools.rs:217`, `:240`, `:1053`,
  `:1084`): new `rank_artifact_ids(artifacts_json, asset_pattern)` skips
  expired artifacts and non-APK names matching
  `cargo-lock|proot|rootfs|lock|sbom|logs`, scores glob-match = 3,
  contains `apk` = 2, contains `arm64` = 1, and sorts by score
  descending then API order. `pick_artifact_id` (`ci_tools.rs:240`) is
  now a thin wrapper returning the first ranked id, so existing callers
  are unchanged. The downloader (`download_run_artifact`,
  `ci_tools.rs:1084`, via `download_one_run_artifact` at `:1053`) walks
  the ranked ids and moves to the next artifact when a zip contains no
  matching `.apk`. Tests
  `artifact_ranking_picks_the_apk_zip_over_non_apk_artifacts`
  (`ci_tools.rs:1335`, `[cargo-lock, proot-arm64-v8a, mesa-apks]` picks
  `mesa-apks`) and `artifact_ranking_returns_empty_when_every_artifact_expired`
  (`ci_tools.rs:1374`).

- **Fast APK staging (1B.1)** (`crates/mesa-runtime/src/pilot/stage_server.rs`
  (new), `pilot/persistent.rs:122`, `:200`, `:749`, `:776`, `:838`,
  `pilot/framing.rs:22`, `pilot/mod.rs:21`, `:134`, `:433`):
  the old fallback uploaded a 13 MB APK as 48 KiB raw chunks — ~265–278
  chunk commands plus truncate/install (~280 persistent-shell
  round-trips), each payload base64-encoded by `chunk_b64` inside a
  command that `wrap_command` then base64-wrapped again as the framed
  line (two encodes on the host, two decodes on device; the inner
  `base64 -d` now happens once per chunk and the outer wrap remains
  pure shell-safety framing, not a removable second payload encoding).
  `staged_install` (`persistent.rs:749`) now first tries
  `try_fast_stage` (`persistent.rs:776`): it binds the single-use
  loopback staging socket (`stage_server.rs:192`, loopback only, port
  picked by the kernel), spawns `serve_once` (`stage_server.rs:223`,
  30 s accept deadline, wrong-token peers dropped, listener consumed
  and dropped on every path) with a 32-hex one-time token from
  `/dev/urandom` (`stage_server.rs:58`; no `rand`/`uuid` crate exists in
  this workspace — SHA-256/time/pid/counter fallback only if the OS
  CSPRNG is unreadable), and runs one device command as `uid=2000`
  (`stage_server.rs:107`): `printf '%s\n' TOKEN | nc 127.0.0.1 PORT >
  /data/local/tmp/mesa-pilot-install.apk && stat -c %s FILE &&
  sha256sum FILE`. Size and hash are parsed by `parse_stage_verify`
  (`stage_server.rs:79`) and compared against host values
  (`sha256_hex`, `stage_server.rs:69`, `sha2` is already a
  `mesa-runtime` dependency) **before** the unchanged
  `pm install -r -t` + cleanup +
  `INSTALL_FAILED_UPDATE_INCOMPATIBLE` flow. Progress ticks at 0%,
  mid-transfer and 100% go through the existing `PilotStatusUpdate`
  hook (`emit_stage_tick`, `persistent.rs:122`, mirroring
  `burst_progress`): `PilotService::set_status_sink` mirrors the sink
  into the runner's shared cell (`pilot/mod.rs:134`, `:433`,
  `persistent.rs:444`). Any fast-path miss (`nc` absent/exit ≠ 0, accept
  timeout, size/hash mismatch, bind failure) aborts the staging task and
  falls back to `chunked_stage` (`persistent.rs:838`) with the chunk
  size raised to 512 KiB raw (`DEFAULT_CHUNK_BYTES`,
  `framing.rs:22`; ~26 chunks for 13 MB) plus a `stat -c %s` byte-size
  verification before install. Net round-trips for a 13 MB APK: **2**
  (one pull + one install) on the fast path, 29 on the fallback.
  Tests: `stage_server` token/sha256/parse/download-command units plus
  `correct_token_receives_the_bytes_with_progress` and
  `wrong_token_is_dropped_and_the_right_peer_still_connects`
  (`stage_server.rs:271`); `staged_install_chunking_writes_exactly_the_input_bytes`
  (`persistent.rs:1243`) now uses 600_000 bytes to span two 512 KiB
  chunks, and the framing chunk test asserts the 512 KiB default
  (`framing.rs:464`). Documented in `ARCHITECTURE.md` §mesa-pilot as a
  single-use staging socket, explicitly **not** a UI transport (the
  `WebMessagePort`-only rule is unchanged).

## Checkpoint 2 — Providers, Tool Loop, Orchestrator, Skills Hub, Local GGUF, Backup & UI Dead-Ends

### 2A. Providers & tool loop message correctness

- **2A.1 OpenAI/OpenRouter multi-tool image ordering**
  (`crates/mesa-runtime/src/provider/openai.rs:37`, caller `:74`):
  `tool_result_messages` now takes the whole `&[ToolResultData]` batch for
  one iteration. It emits every `role: "tool"` message first, in order,
  then — only if some result carries images — a single trailing
  `role: "user"` message with one `"<name> image(s):"` text part per
  image-bearing tool followed by its `image_url` parts. The old
  per-result shape wedged a `user` message between two `tool` messages
  whenever 2+ tools ran in one iteration and an earlier one returned an
  image, which strict endpoints reject with HTTP 400. The existing
  single-tool test (`openai.rs:437`) is unchanged in behaviour; new test
  `multi_tool_iteration_emits_all_tool_messages_before_the_image_user_message`
  (`openai.rs:503`) covers 2 tools where only the 2nd has an image and
  asserts message roles `[user, assistant, tool, tool, user]`.
- **2A.2 Anthropic alternating-role 400 on cancelled tool-only turns**
  (`crates/mesa-runtime/src/session/gen_ops.rs:1039`, placeholder `:1046`;
  regression test `gen_ops.rs:1326`): when a traced assistant message has
  empty final text (cancelled/interrupted before its final reply),
  `expand_history_message` now pushes
  `ChatTurn::new(Assistant, "[Turn stopped before final reply]")` instead
  of the blank string. **Independent root cause:** the blank assistant
  turn was silently dropped by `normalize_turns`
  (`provider/mod.rs:319` — blank content with no tool data is
  skipped), leaving the tool-result `User` turn immediately followed by
  the next `User` turn, which Anthropic rejects. The new test shows
  `normalize_turns(expand(...) + [User("next")])` yields
  `[Assistant(tool_calls), User(tool_results), Assistant(placeholder),
  User(next)]` with no adjacent `User` pair.
- **2A.3 Anthropic extended thinking alongside tools**
  (`crates/mesa-runtime/src/provider/mod.rs:81`, `:99`):
  `ChatTurn` gained `thinking_blocks: Vec<ThinkingBlock { thinking,
  signature }>` (initialised in `ChatTurn::new`; `ChatTurn` is never
  serialised, so no `#[serde(default)]` applies). The Anthropic SSE
  parser captures them (`anthropic.rs:313` `block_start`,
  `:353` `thinking_stop`, `:415` `signature_delta` accumulation; the old
  `tool_start` is now `block_start` handling both block kinds) and
  surfaces each completed block as `StreamEvent::ThinkingBlocks`
  (`mod.rs:63`). `generation/mod.rs:369` collects them per iteration and
  passes them to `append_tool_turns` (`provider/tool_loop.rs:97`, which
  stores them on the assistant turn; the SQLite-replay caller in
  `gen_ops.rs:1044` passes `&[]`). The body builder
  (`anthropic.rs:236`) now enables `thinking` whenever a budget is set —
  including with `tool_set` — gated by the new pure
  `anthropic_model_supports_thinking` (`anthropic.rs:71`: true for
  `claude-3-7` and all `claude-*-4*` and later families, false for
  `claude-3-5`/`claude-3-haiku`/`claude-3-opus`-era ids; unrecognised
  ids keep the historical offer-thinking behaviour). When serialising an
  assistant tool-use turn, signed blocks are emitted first in `content`
  (`anthropic.rs:164`). If tools are on and a historical tool-use turn
  lacks a fully signed block set (`tool_turn_lacks_signed_thinking`,
  `anthropic.rs:96` — e.g. replayed from SQLite, which never persisted
  signatures), `thinking` is omitted for that request with one
  `log::info!` (`anthropic.rs:250`); unsupported models likewise omit it
  with an info log (`anthropic.rs:258`). The stale "thinking cannot
  round-trip with tools" comment is deleted. Tests:
  `builds_tool_request_and_renders_tool_results` (`anthropic.rs:669`,
  now High thinking + unsigned history asserts omission),
  `thinking_and_tools_round_trip_signed_blocks_first` (`anthropic.rs:731`,
  thinking enabled with tools, block order
  `[thinking, text, tool_use]`), `parses_signed_thinking_blocks_before_tool_calls`
  (`anthropic.rs:775`), and `thinking_model_gate_matches_anthropic_families`
  (`anthropic.rs:830`).

- **2A.4 Async, immediately cancellable `run_command`**
  (`crates/mesa-runtime/src/shell/launch.rs:133`, `:149`;
  `provider/tools.rs:1164`, `:1179`, `:1261`, `:1360`;
  `provider/tool_loop.rs:124`, `:176`, `:198`; caller
  `generation/mod.rs:281`): `ExecPlan` gained
  `into_std_command(&self, extra_args)` / `into_tokio_command(&self,
  extra_args)`, each applying the plan program, `argv[1..]`, `extra_args`,
  `env_clear()` and the `envp` split — `tools.rs::run_guest` (`:643`, kept
  for the pilot-burst `ffmpeg` caller) now builds its command through
  `into_std_command` (other copies are deduplicated in Section 10). The
  new `run_command_async(call, set, workspace, token)` builds the confined
  guest script via `into_tokio_command(&["-c", script])` with stdin null,
  stdout/stderr piped, `kill_on_drop(true)` and a `pre_exec`
  `libc::setpgid(0, 0)` (`// SAFETY:`-commented; `mesa-runtime` owns libc
  FFI) so the child leads its own process group. Stdout/stderr drain
  concurrently into bounded buffers (256 KiB per stream, beyond which
  bytes are discarded while still draining), and a biased
  `tokio::select!` races child exit against `token.cancelled()` and a
  60 s deadline. On cancel/timeout — and, to sweep backgrounded
  grandchildren, after a normal exit — the group gets
  `killpg(SIGKILL)` (plus `start_kill` + `wait` when the leader has not
  exited), and pipe readers are awaited for at most 200 ms before being
  aborted with their partial captures kept: the code never waits for
  pipe EOF, which a detached grandchild can hold open forever. Results
  carry `[cancelled]` / `[timed out after 60s]` markers over any partial
  output, normal exits keep the `@@MESA_EXIT` marker semantics, and the
  set's output cap is applied exactly like `execute_builtin` does.
  `execute_tool_calls` gained the turn's `&CancellationToken` (the
  generation driver already held it for HTTP cancellation) and
  `execute_one` routes builtin `run_command` to the async path after the
  MCP-precedence check; other builtins stay on `spawn_blocking`, now
  cheap host I/O. Tests: `into_std_command_applies_program_argv_envp_and_extra_args`
  (`launch.rs:640`) and the tokio twin (`launch.rs:667`),
  `async_run_command_returns_output_and_exit_codes` (`tools.rs:1989`),
  `run_command_cancel_kills_the_whole_process_group` (`tools.rs:2020`:
  `sleep 30 & sleep 30` records its pgid from `/proc/self/stat`, token
  cancels, the call returns within 500 ms with `[cancelled]`, and a
  `kill(-pgid, 0)` group probe fails afterwards), and
  `cancelled_token_aborts_run_command_promptly` (`tool_loop.rs:619`).

### 2B. Orchestrator: API-provider roles, startup recovery, Cancel / Resolve-with-AI UI

- **2B.1 Every Role Routing picker model executes**
  (`crates/mesa-runtime/src/session/section_ops.rs:996`, `:1035`;
  `crates/mesa-runtime/src/sectioned/pipeline.rs:161`, `:171`): the pure
  `ModelRef::dispatch()` now classifies a resolved ref as
  `Dispatch::Harness(id)` or `Dispatch::Api`. `spawn_section` dispatches
  on it: harness refs keep spawning the CLI process, API refs (any
  configured provider, including keyless `local-gguf`) go to the new
  `spawn_section_api`, which builds a `GenerationRequest` exactly like
  Table Mode's `spawn_table_api` (provider config + vault key lookup via
  `load_generation_context`; a missing key finishes the section through
  the ordinary `GenEvent::Finished(Error)` path via
  `fail_section_event`, so quota-fallback and sequential advancement see
  a normal terminal event). The tool workspace is scoped to the section
  worktree (`section_root_path` derives the workspace-relative root so
  the executor's guest cwd equals `git.guest_path(worktree_dir)` and
  host file tools stay confined to the worktree); the tool set is
  read-only when the run is read-only or the sequential stage is
  Plan/Review (`is_inspect_stage`, mirroring the harness `plan`
  permission), writable otherwise, and `max_iterations` respects the
  persisted tool-loop cap. Local-GGUF pinning (loopback base, resolved
  model file, idle touch, auto-start handle) was factored out of
  `spawn_generation` into `prepare_local_llm`
  (`gen_ops.rs:419`), now shared by chat, Table seats and section API
  runs. `start_run` no longer rejects non-harness frames or API Executor
  refs, `SectionContext.harness` is now `Option<HarnessId>` (plus the
  captured Executor `provider_id`, which `finish_review_stage`'s
  active-ref fallback now uses instead of `harness.provider_id()`), and
  `try_section_fallback` no longer refuses API quota fallbacks. Every
  stage path — `stage_prompt`/`spawn_next_stage`, the auto-fix loop,
  `try_section_fallback`, and `spawn_conflict_resolver` — flows through
  `spawn_section`, so Planner/Reviewer/Fixer/Quota-Fallback API roles
  all dispatch the same way (verified by grep: `run_harness` appears
  only in `spawn_section`, `run_generation` only in `spawn_section_api`).
  Regression test `api_role_ref_dispatches_to_api_tool_loop_not_a_block`
  (`pipeline.rs:396`) pins API/local-GGUF refs to `Dispatch::Api`.
  Note: the core recovery fns follow the existing trait convention
  (`&mut self -> Result<_, StoreError>`) rather than a bare
  `rusqlite::Result`, matching every other mutating store method.
- **2B.3 Cancel + Resolve-with-AI buttons**
  (`crates/mesa-ui/src/components/section_sheet.rs:422`, `:453`, `:539`):
  a `Cancel run` danger button now renders on run cards in `Running` or
  `AwaitingApproval` state, sending `ClientBody::CancelSectionedRun`;
  merge-conflict rows gained a `Resolve with AI` primary button beside
  Retry merge / Drop step, sending `ResolveSectionConflict` with
  `strategy: "ai"` (the runtime's one-shot Fixer resolver already
  handled it — only the button was missing).
- **2B.4 Interrupted runs fail on startup**
  (`crates/mesa-core/src/sqlite/sectioned.rs:103`,
  `crates/mesa-core/src/sqlite/table.rs:118`,
  `crates/mesa-core/src/sqlite/schema.rs:541`;
  `crates/mesa-runtime/src/conv_writer.rs:192`, `:420`;
  `crates/mesa-runtime/src/session/mod.rs:657`, `:688`): new
  `fail_interrupted_sectioned_runs` / `fail_interrupted_table_runs`
  store methods fail runs left in `running` / `awaiting_approval` /
  `merging` (table: `running` / `cross_critique` / `synthesizing`) and
  their pending/running sections/seats with `"Interrupted by restart"`
  in one transaction each, returning the failed-run count.
  `cold_start_init` runs them through the FIFO writer
  (`ConvCmd::FailInterrupted*Runs` with oneshot replies) before
  `load_sectioned_settings`, so no later snapshot can resurrect a
  zombie run. Table runs previously got equivalent treatment only for
  the active session inside `load_table_runs`; the core sweep now
  covers every session (the runtime-level marking remains as a harmless
  no-op fallback). Tests
  `interrupted_sectioned_runs_fail_on_recovery` and
  `interrupted_table_runs_fail_on_recovery`
  (`crates/mesa-core/tests/store_tests.rs:275`, `:356`) assert the
  transition, section/seat error text, untouched completed rows, and
  idempotence.

- **2B.2 Planner-driven Sectioned pipeline + post-merge Review/Auto-fix**
  (`crates/mesa-runtime/src/sectioned/mod.rs:145`,
  `:159`, `:295`, `:411`;
  `crates/mesa-runtime/src/sectioned/autofix.rs:269`;
  `crates/mesa-runtime/src/session/section_ops.rs:239`, `:288`, `:1592`,
  `:1656`, `:1141`, `:1840`, `:1864`, `:1737`, `:719`, `:750`): new pure
  `PlannedSection { id, title, scope_files, depends_on,
  standalone_prompt, verify_cmd }`, `planner_prompt(user_prompt,
  max_sections, workspace_summary)` asking for exactly that JSON schema,
  `parse_planner_sections` (first fenced block or first bare balanced
  JSON array/`{"sections":[...]}`; validates non-empty prompts, unique
  ids, known non-self `depends_on`, acyclicity; caps at `max` clamped
  `1..=6` and prunes dependencies on capped-out sections), and
  `dependency_waves` (ready-set layers in input order, cyclic sections
  omitted). Key aliases (`prompt`, `files`, `verify`, …) are tolerated.
  `start_parallel_run` now first spawns a Planner stage through
  `spawn_section` (CLI harness or API tool loop per Section 6) as one
  read-only `Plan` row in the main checkout — an explicit
  `SectionJob.inspect_only` flag forces harness `plan` permission /
  read-only API tools even in the Sectioned pipeline, where the old
  title-prefix stage check did not apply. The planner prompt carries a
  bounded workspace snapshot from the same collector direct API turns
  use (`collect_workspace_context` + `render_workspace_block`). On
  completion the parsed plan replaces the planner row (rows ordered by
  dependency wave, planner ids translated to row ids, scope files
  appended to each standalone prompt); `max`-cap/approval semantics are
  unchanged (`auto_run` off still pauses at `AwaitingApproval` with
  edit/drop working on the pending queue). Parse failure, a planner
  error, or an empty resolved planner ref falls back to the existing
  deterministic `sectioned::split_sections` (still referenced from
  `start_run` and kept in `SectionContext.fallback_specs`) with an
  explicit notice; quota fallback still respawns the planner first.
  Execution runs in `depends_on` waves through the existing
  `spawn_wave` concurrency limit: a job spawns only when every
  prerequisite completed (its bounded output is appended to the
  dependent prompt, since worktrees branch from pre-run HEAD), and a
  job whose prerequisite failed/cancelled is failed without spawning
  instead of deadlocking. `verify_cmd` replaces the generic
  `verify_hint` in `spawn_section` when present. After a successful
  merge (including conflict-resolved merges, now routed through the
  same `complete_after_merge` gate), the post-merge Reviewer runs on
  the merged target branch when enabled — there is no `review` toggle
  in `SectionedSettings`, so the actual fields gate it:
  `post_merge_review_enabled` is `auto_fix` on, or a routed Reviewer
  slug (review-only). The reviewer audits the working tree against
  `refs/mesa/pre-merge/<run_id>` (falling back to the plain diff) plus
  all section outputs, and the shared `review_inputs` /
  `append_fix_review_rows` helpers (factored out of
  `finish_review_stage`, sequential behaviour unchanged) drive the
  Fix → Review loop up to the snapshotted `max_fix_cycles` (`1..=5`
  via `effective_max_cycles`). Read-only runs skip merge and auto-fix
  (cap forced to zero) but keep the review. No `mesa-proto` change was
  needed: `depends_on`/`verify_cmd` live only in in-memory
  `PendingSection`/`SectionJob` state (an interrupted run is failed on
  restart per 2B.4, so they never need wire/SQLite persistence), and
  existing `SectionSummary` literals/tests are untouched. Tests:
  `planner_prompt_asks_for_the_exact_json_schema` (`mod.rs:516`),
  `parses_fenced_planner_json_object` (`mod.rs:527`),
  `parses_bare_planner_json_array_in_prose`, `bad_planner_json_yields_none`
  (`mod.rs:552`), `planner_validation_rejects_bad_plans`,
  `planner_dependency_cycle_yields_none` (`mod.rs:575`),
  `planner_plan_is_capped_at_max` (`mod.rs:586`),
  `dependency_waves_group_by_ready_dependencies` (`mod.rs:597`) and
  `post_merge_review_gate_follows_auto_fix_or_routed_reviewer`
  (`autofix.rs:480`). Note: the sequential pipelines' one-argument
  `pipeline::planner_prompt(task)` is unchanged; the three-argument
  Sectioned planner prompt is `sectioned::planner_prompt` (the old
  re-export of the pipeline prompt was dropped to avoid the clash).

### 2C. Skills Hub import, Local GGUF, backup restore + snapshot trace, UI dead-ends

- **2C.1 GitHub repo/tree skill imports follow directory listings**
  (`crates/mesa-runtime/src/skills/import.rs:70`, `:89`, `:127`, `:133`;
  `crates/mesa-runtime/src/session/skill_ops.rs:243`, `:307`;
  `crates/mesa-runtime/src/skills/mod.rs:21`): `api_skill_bytes` now returns
  `enum ApiSkillBody { File(Vec<u8>), Listing(Vec<ListingEntry { name, kind,
  url }>) }`. A contents-API JSON array (repo root or any `contents/…`
  directory) parses into `Listing` entries instead of failing on
  `.get("content")` (the old code made `owner/repo` and tree imports fail
  outright). The pure `pick_listing_entry` prefers a case-insensitive
  `SKILL.md` entry, else a single `dir` entry, and rejects any picked URL
  that is not a strict `https://api.github.com/…` URL (`is_api_github_url`,
  reusing the existing authority check) so the PAT rule is unchanged.
  `import_url` follows the picked URL through the shared
  `fetch_import_bytes` helper (PAT attached only via `import_request`'s
  strict-host rule), descending into at most two single-subdirectory
  listings (four fetches total) before giving up with a notice; the
  recorded `source_url` stays the user's original URL so Update re-runs
  the same descent. Sibling files were never imported by this path (only
  the parsed `SKILL.md` is installed), so no sibling fetching was added.
  Tests: `api_skill_bytes_parses_a_directory_listing_array`,
  `listing_pick_prefers_skill_md_then_a_single_dir` and
  `listing_pick_rejects_non_api_urls` (`import.rs:478`, `:508`, `:537`).
- **2C.2 Local GGUF fixes**
  (`crates/mesa-runtime/src/local_llm/server.rs:354`, `:372`, `:396`,
  `:153`, `:441`; `crates/mesa-runtime/src/local_llm/models.rs:94`, `:184`;
  `crates/mesa-runtime/src/session/tools_ops.rs:121`;
  `crates/mesa-runtime/src/session/local_llm_ops.rs:240`, `:458`):
  (a) the stderr drain keeps a `Vec<u8>` carry of an incomplete UTF-8 tail
  across reads (`take_utf8_text` decodes the `valid_up_to` prefix and keeps
  the remainder; genuinely invalid bytes fall back to lossy) and trims via
  the pure `trim_tail(&mut String, max)`, which advances to
  `is_char_boundary` — the old `drain(..excess)` panicked whenever the cut
  landed mid-character. Tests `trim_tail_never_panics_on_multibyte_text`
  (`"é".repeat(2000)`, even/odd caps, zero cap) and
  `utf8_carry_keeps_an_incomplete_tail_across_reads` (`server.rs:595`,
  `:617`). (b) `download_model` writes through `tokio::fs::OpenOptions` +
  `AsyncWriteExt::write_all` (plus async create_dir/metadata/remove/rename
  and `AsyncSeekExt` resume positioning) so multi-GB downloads no longer
  run blocking `std::fs` writes on the two Tokio workers; Range resume and
  the 416 restart are unchanged. (c) `hf_model_file` strips `?query`/`#frag`
  before validating and accepts
  `owner/repo/resolve/<rev>[/<subdir>…]/<file>.gguf` with ≥5 segments,
  every segment valid, returning the last segment as the file name;
  `..` segments, other hosts, ports and userinfo stay rejected. Tests
  cover nested subdirs, `?download=true`, fragments and traversal in
  `hf_url_validation_accepts_only_resolve_gguf_urls` (`models.rs:289`).
  (d) the pinned install script now copies versioned libraries with
  `cp -P /tmp/mesa-llama/build/bin/*.so* /root/.local/lib/` (directory
  created) instead of `*.so` into `bin/`, and `spawn_server` passes
  `LD_LIBRARY_PATH=/root/.local/lib:/root/.local/bin` through the exec
  plan's `extra_env`. (e) install capture uses the new
  `guest_output_full` (stdout+stderr; `guest_output` delegates to it) and
  failures report `llama-server install failed: {tail}` from the bounded
  (512-byte, char-boundary trimmed) stderr-or-stdout tail
  (`install_tail`) — the old
  send-them-to-a-Terminal dead-end is gone (zero grep hits repo-wide).
- **2C.3 Backup restore reloads every persisted setting**
  (`crates/mesa-runtime/src/session/backup_ops.rs:125`, `:132`, `:151`;
  `crates/mesa-runtime/src/session/mod.rs:688`): a shared
  `reload_persisted_settings` now owns the exact cold-start loader
  sequence (harness prefs, appearance, auto-commit, interrupted-run
  sweep, sectioned settings, table runs, GitHub username, tool-loop cap,
  pilot overlay, usage footer, pricing overrides, quota settings, voice
  engine, local-LLM settings, harness models). `cold_start_init` and
  `finish_restore` both call it, so restore can no longer leave the
  pre-restore `pilot_overlay` / `usage_footer` / `pricing_overrides` /
  `voice_engine` / `local_llm_settings` / `table_runs` in memory until
  restart.
- **2C.4 Snapshot replay carries the live tool trace**
  (`crates/mesa-runtime/src/session/app_ops.rs:31`, `:726`): the
  in-snapshot overlay moved into the pure
  `overlay_live_gen(&mut ChatMessage, &LiveGen)`, which also sets
  `message.tool_trace` from the live generation's trace iterations
  (closed `trace_iterations` plus the open `trace_current`, accumulated by
  `record_trace_tool_call`) flattened with
  `mesa_proto::flatten_tool_trace` — the same projection as persisted
  traces. A WebView crash mid-tool-loop therefore reattaches with its
  tool pills intact; a generation with no trace yet leaves the persisted
  trace untouched. Tests
  `overlay_replays_flushed_prefix_and_the_live_tool_trace` and
  `overlay_without_a_trace_keeps_the_persisted_one` (`app_ops.rs:858`,
  `:889`).
- **2C.5 UI dead-ends closed** (`crates/mesa-ui/src/components/`):
  drawer session rows gained a ✎ rename action with an inline input
  (Save button or Enter) sending `ClientBody::RenameSession { session_id,
  title }` (`drawer.rs:389`, `:406`; input clicks stop propagation so
  editing never selects/closes the row); composer queue pills are now
  tap-to-edit (text tap or ✎ opens an inline editor; Save/Enter sends
  `ClientBody::EditQueuedMessage { session_id, queue_id, text }`,
  `composer.rs:402`, `:419`); `DrawerSearch` submits on Enter
  (`drawer.rs:110`); the message `⋯` menu renders a full-screen
  transparent `.menu-scrim` behind it that dismisses on outside tap
  (`message.rs:119`, `mesa.css:2856`); and `LocalLlmCard` syncs its `ctx`
  selector from the latest `LocalLlmStatus` via a `use_effect` reading
  the app signal (`local_llm_card.rs:43`). All handlers capture only
  `Copy` signals or per-closure cloned ids/text, matching the frame
  field names in `mesa-proto/src/frames.rs` exactly.

## Checkpoint 3 — Bloat Removal, Deduplication & Performance Refactor

- **3.1 Direct host file tools** (`crates/mesa-runtime/src/provider/tools.rs:162`,
  `:705`, `:710`, `:787`, `:849`, `:972`, `:1004`, `:1051`, `:1078`):
  `list_dir`, `read_file`, `write_file`, `edit_file` and `grep_search` no
  longer spawn PRoot + base64 subprocesses per operation. `ToolWorkspace`
  gained `host_project_dir()` (derived from `guest_cwd()` for the Direct
  launcher, mirroring the `/workspace` bind mount otherwise), and every
  host path goes through `confine_path` (argument validation, unchanged)
  then `files::tree::safe_join`, which canonicalises the final path (or
  the nearest existing ancestor for write targets) and rejects anything
  resolving outside the canonical project root — covering `../`,
  absolute paths and symlink escapes for reads and writes alike.
  `list_dir` reads one host directory (sorted, `/` suffix for dirs,
  capped at `tree::MAX_LISTING_ENTRIES`); `read_file` keeps the 1 MiB cap
  and the existing `slice_line_range` windowing, with binary/non-UTF-8
  content now a readable tool error instead of a lossy decode;
  `write_file` creates parents inside the root, re-confines, then writes
  atomically (exclusive temp file in the target directory + fsync +
  previous-permission copy + rename); `edit_file` keeps its exact-match
  semantics (first occurrence, or all with `replace_all`); `grep_search`
  is a pure-Rust walk (no `regex` crate exists in the workspace, so the
  fixed-substring contract is unchanged) skipping `.git`, `node_modules`,
  `target`, symlinks and binary/oversized files, emitting `path:line:
  text` up to a 500-match cap. Deleted as dead code: `read_guest_bytes`,
  `write_guest_file` (+ `WRITE_CHUNK_BYTES`, `parent_of`) and
  `check_resolved_inside` — zero callers remain. `run_command` alone
  keeps PRoot (see 2A.4); its synchronous fallback in `execute_builtin`
  is retained only for non-async callers. Tests:
  `host_tools_reject_traversal_and_absolute_paths` (`tools.rs:1777`),
  `host_tools_reject_symlinks_escaping_the_root_for_read_and_write`
  (`tools.rs:1818`), `grep_search_finds_matches_and_skips_vcs_and_vendor_dirs`
  (`tools.rs:1874`) and
  `edit_file_replaces_first_occurrence_only_unless_replace_all`
  (`tools.rs:1935`), alongside the pre-existing direct-launcher executor
  tests, which now exercise the host paths. Remaining Checkpoint 3
  items (targeted SQLite getters/delta frames, `AppModel` signal split,
  idle writer wake-up, helper dedup, CSS/state tidy, docs alignment)
  land in later sections.

### 3.2 Targeted SQLite getters + `AppPatch` delta frames (snapshot storm)

- **Single-row getters** (`mesa-core`, sync, no new deps): `get_project`
  and `get_provider_config` already existed in `ConversationStore` and
  are reused; `get_skill(slug)` (`sqlite/skills.rs`, new `SELECT_SKILL`)
  and `get_setting(key)` (alias of the `app_meta` read, spelled like the
  other `get_*` getters) are new. Matching writer-thread commands
  (`ConvCmd::GetProject`, `GetProviderConfig`, `GetSkill`, `GetSetting`,
  `GetActiveSession`, `LoadSessionReplay`, `LoadProjectSessions` in
  `conv_writer.rs`) keep every read FIFO-after its mutation.
- **Wire type** (`mesa-proto/src/frames.rs`): one append-only
  `DaemonBody::AppPatch(AppPatch)` (last variant, control lane like its
  siblings) with variants `ActiveSession`, `ProjectSwitched`,
  `SettingChanged { key, value_json }`, `ProviderUpdated`,
  `SessionUpdated`, `SessionRemoved`, `ProjectUpdated`, `SkillUpdated`,
  `SkillRemoved`. Round-trip coverage for every variant (populated and
  empty forms) in `mesa-proto/tests/roundtrip.rs`
  (`app_patch_variants_round_trip`). `AppModel::apply_patch`
  (`mesa-ui/src/app_model.rs`) mirrors the corresponding snapshot
  semantics (session-change queue/attachment clearing and selection
  adoption, project-switch Files reset, `ensure_selection` after an
  active-session/provider change); unknown setting keys are ignored.
- **25 call sites converted** from `send_app_snapshot()` to targeted
  patches (full snapshots kept for client attach/reattach, backup
  restore, project creation/deletion and other multi-field changes);
  each helper falls back to a full snapshot if its targeted read fails:
  provider config save + API-key set/clear (`ProviderUpdated`, local
  GGUF synthesized exactly as snapshots build it), session
  create/select/delete/fork (`ActiveSession` via get-session + replay
  page with live-generation overlay, plus queue/attachment replay),
  session rename/model switch (`SessionUpdated`), project switch
  (`ProjectSwitched`, known-check now single-row; active session and
  messages deliberately untouched, matching prior snapshot semantics),
  appearance/tool-loop-cap/quota/sectioned-settings/auto-commit/
  voice-engine/whisper-available/pilot-overlay/usage-footer/
  GitHub-username/Git-PAT toggles (`SettingChanged`, JSON-encoded
  values), per-project auto-commit (`ProjectUpdated`), skill
  install/toggle/uninstall (`SkillUpdated`/`SkillRemoved`, failures now
  emit only the notice), and background model-refresh completion
  (`ProviderUpdated`; the trailing fall-through snapshot in
  `models_ops.rs` is gone). Existing host tests that waited for
  snapshots after these commands (`app_flow.rs`, `gen_flow.rs`) now
  wait for the patch frames with the same assertions on the changed
  rows.
- The common case is now O(changed row): a model-picker tap, settings
  toggle or session switch no longer re-queries all 11 app tables on
  the writer thread nor re-renders settled Markdown HTML in the UI.

### 3.3 Stream signal split (`ActiveStreamState`)

- Deltas no longer mutate `AppModel`. A new signal
  `Signal<ActiveStreamState { by_id: HashMap<String, StreamingMessage> }>`
  (`mesa-ui/src/app_model.rs`) owns each in-flight turn's
  `content`/`thinking`/`tool_trace`/`status` plus its incremental
  `StreamingDoc` and tool marks (the doc is what makes streaming
  rendering incremental). `DaemonBody::StreamDelta` routes only there
  (`components/app.rs`); the first delta for a turn seeds the entry
  from the placeholder/replayed static row (snapshot/reattach
  mid-stream keeps its flushed prefix and block state).
  `StreamFinished` takes the entry out of the map and
  `AppModel::apply_finished` folds it into the static `MessageView`
  exactly once (status/usage/cap unchanged; the composer draft is
  still never touched). Wholesale message replacement (snapshot,
  `ActiveSession` patch) clears the map; entries reseed from the new
  static rows on their next delta.
- Rendering: only a row whose static status is `Streaming` reads the
  stream signal (`components/message.rs`, conditional read), so
  settled rows, `Header`, `Drawer` and `Composer` never re-render per
  delta. `ChatPane` passes the signal down unread and reads live tail
  lengths only inside its scroll-pin `use_effect`, preserving
  auto-stick during a stream without re-rendering the pane.
- **Existing signal map** (no further split done in this section):
  `chat` (`ChatModel`, Spike-1 flood state) + `stats` (`Telemetry`) +
  `health` (`ProcHealth`) are already the separate
  DiagnosticsStatsState inputs; `view` + `overlay` are already the
  separate NavigationAndSheetsState, each own `use_signal`. `AppModel`
  remains the combined ConversationState + SettingsAndProvidersState;
  splitting the settings half out is a mechanical follow-up (the new
  `SettingChanged` patch keys already enumerate those fields) and was
  left undone here to keep this section's diff reviewable. The
  streaming half — the only 33 ms-rate writer — is now fully
  decoupled, which is the part that mattered for 120 FPS.

### 3.4 Writer idle wake-up + diagnostics polling

- `SqliteStore::has_pending_deltas()` (`mesa-core`, inherent + trait
  default over `pending_len`) backs the writer loop branch
  (`mesa-runtime/src/writer.rs`): with nothing buffered the dedicated
  SQLite thread blocks on `rx.recv()` with no timeout — zero wake-ups
  at idle instead of one per 300 ms `FLUSH_INTERVAL`. The timed
  `recv_timeout` path (and flush cadence) exists only while deltas are
  pending; entering the pending state arms a fresh flush window.
  Covered by `has_pending_deltas_tracks_push_flush_and_commit`
  (`mesa-core/tests/store_tests.rs`: empty → push → true → flush →
  false → terminal commit → false).
- The 30 Hz coalescing loop in `components/app.rs` samples bridge
  metrics (`refresh_js`) only while `Overlay::Diagnostics` is open,
  reading the overlay with `peek()` so the loop itself never subscribes
  to it. With Diagnostics closed the loop writes no `stats` signal at
  all, so nothing downstream re-renders for telemetry that is not on
  screen; opening the sheet shows fresh values within one 33 ms tick.

### 3.5 Shared-helper deduplication (`shell_quote`, `strip_ansi`, `ExecPlan`, formats)

- **`shell_quote` ×7 → 1** (`mesa-runtime/src/util/shell.rs`, new `util`
  module wired in `lib.rs`): all seven bodies were diffed first — six were
  the identical `format!("'{}'", value.replace('\'', "'\\''"))` one-liner
  (`attachments/video.rs`, `devtools/mod.rs`,
  `generation/workspace_ctx.rs`, `git/checkpoint.rs`, `git/command.rs`,
  `provider/tools.rs`) and the seventh (`pilot/input.rs`, the only `pub`
  copy) was the equivalent char-loop form. Kept the loop form (single-quote
  wrap, `'\''` per embedded quote — byte-identical output, covered by a new
  unit test). Deleted copies: ~33 lines; `pilot/apps.rs` importers and the
  `git/command.rs` / `pilot/input.rs` tests now reference
  `crate::util::shell::shell_quote`.
- **`strip_ansi` → `harness::ansi::strip_ansi`** (`devtools/mod.rs` −25
  lines): the devtools copy handled only CSI; the harness original also
  handles OSC sequences, CR-overwrite normalization and NUL dropping. Safe
  superset for its callers (`clean_version`, per-line probe/whisper parsing
  — lines carry no CR/LF except already-filtered cases). Imported via the
  existing `pub(crate) use` in `harness/mod.rs` (`mod ansi` is private, so
  the path is `crate::harness::strip_ansi`).
- **`env_clear()` hand-rolls → `ExecPlan::into_*_command`** (helpers added
  in Section 5, adopted here at all 9 remaining guest-launch sites):
  `generation/workspace_ctx.rs`, `git/checkpoint.rs`, `git/command.rs`
  (std, `&["-c", script]`), `harness/install.rs::command`,
  `harness/models.rs::command` (std), `harness/run.rs`,
  `local_llm/server.rs`, `mcp/probe.rs`, `session/tools_ops.rs::
  guest_command` (tokio). ~80 lines of copy-pasted `env_clear` + `envp`
  loops removed; per-caller `env()` additions, stdio and `process_group`
  setup unchanged. Now-unused `cstrings_to_args` / `Command` imports were
  dropped per file (`cstrings_to_args` itself stays for
  `ubuntu_ops`/`run_guest_script` argv building). **Justified exception:**
  `ubuntu/fixups.rs::run_guest_script` keeps its `env_clear()` — it takes
  raw `program`/`args`/`envp` slices, not an `ExecPlan`, and synthesizing
  CStrings there would add error paths for zero gain.
- **`format_size` ×3 → `mesa-ui/src/format.rs`** (new `mod format`): the
  three bodies differed (code-view B→TiB ladder at 1 decimal; backup-sheet
  floor-divided MB/KB; GGUF card GB/MB). Kept the code-view ladder as the
  single canonical form (only one with sub-MiB precision); backup rows now
  read e.g. `5.0 MiB` instead of `5 MB` and GGUF sizes `1.9 GiB` / `512.0
  MiB` instead of `GB`/`MB` labels (−39 lines deleted, +35-line shared
  module incl. test; `files_view` import updated).
- **`format_usd` ×2 → `mesa_proto::format_usd`** (`mesa-proto/src/
  conversation.rs`, always `$`-prefixed, 4 decimals): `mesa-core` already
  depends on `mesa-proto`, so `mesa-core/src/pricing.rs` and
  `mesa-ui/src/app_model.rs` now re-export it (`pub use
  mesa_proto::format_usd;`), keeping `mesa_core::format_usd` /
  `crate::app_model::format_usd` paths and the existing 4-decimal tests
  green; a matching test now also lives in `mesa-proto`.

### 3.6 `Session` sub-structs, CSS, `SectionedSettings` mirrors, docs

- **`Session` grouped into sub-structs** (`session/mod.rs`): clear-owner
  fields only — `VoiceState` (`voice_engine`/`voice_whisper_available`/
  `voice_listening`/`voice_recording`), `CiState` (`ci`→`status`,
  `ci_repository`, `ci_inflight`), `SectionState` (`section_runs`/`_git`/
  `_contexts`/`_pending`/`_ready`/`_jobs`/`_fallback_used` +
  `sectioned_settings`→`settings`), `TableState`
  (`table_runs`/`table_contexts`), `PilotSessionState` (`shizuku`,
  `pilot_active`→`active`, `keepalive_count`, `pilot_selftest_running`,
  `pilot_overlay`→`overlay`). Each has a `Default` impl and a `reset()`
  (voice: end capture, returns whether a recording was abandoned; ci:
  clear inflight/watching; section/table: clear transient run maps,
  settings retained; pilot: clear active/keep-alive/self-test) wired into
  the `SessionCmd::Shutdown` arm after generation finalization, plus
  genuine cleanup sites: `SectionState::forget_run` (was the 15-line
  `Session::forget_run` body), `TableState::forget_context` (3 finish
  sites), `VoiceState::reset` (speech-event abandon path). Ambiguous
  fields (queue, attachments, harness login maps, shell/PTY, health)
  deliberately stayed flat. Renames were mechanical (`self.voice_x` →
  `self.voice.x`, 214 same-line accesses across 9 `session/` files plus
  36 split-line chains (`self\n.section_runs…`) an initial same-line pass
  missed — both caught by grep audit, which also caught a
  double-transform (`self.ci.repository` → `self.ci.status.repository`)
  and a hit inside `PilotSessionState::reset` itself) and the
  `pilot_ops` tests were updated to `session.pilot.*`.
- **CSS duplicates merged** (`mesa-ui/static/mesa.css`, later/effective
  declarations kept): `.drawer-foot` ×3 → 1 (base padding/border +
  safe-area longhands + scroll bounds); `.section-run` ×3 → 1 (dropped
  from the flex-column group rule; merged gap 6 / padding `8px 0` /
  border+radius win over the earlier `7px`); `.section-row` ×3 → 1
  (explicit `flex-direction: row` formerly implied by override);
  `.section-title` ×2 → 1 (gained the group rule's `color: var(--text)`;
  `.section-prompt` keeps the group rule alone). **Deviation note:**
  for `.section-run` the later rule's `border-bottom` collapses into the
  earlier `border` shorthand — same 1px `--line` on every side, so the
  effective rendering is unchanged. `TEXTAREA_STYLE` (settings.rs) →
  `.settings-textarea` class with identical declarations; inline `style:`
  attribute removed.
- **`SectionedSettings` legacy mirrors** (`concurrency`, `*_model`):
  fields kept but serde-skipped in **both** directions
  (`#[serde(default, skip_serializing, skip_deserializing)]`).
  *Deviation from the literal spec (`skip_serializing` only), required
  for correctness:* the control lane is length-free postcard, and an
  asymmetric skip on a struct inside `AppSnapshot` misaligns every
  following field — symmetric skip is the only wire-safe form. Migration
  is preserved where it matters: the `mesa-core` SQLite loader still
  populates the mirrors from pre-V13 columns and `normalized()` still
  promotes them into the canonical fields (and re-derives mirrors for
  column write-back; the persister now derives legacy columns from the
  canonical fields instead of reading mirrors). Reads outside
  `normalized()`/the loader were removed: `section_sheet.rs` mirror
  writes (×4, `save()` already normalizes) and the
  `sectioned/autofix.rs` legacy-reviewer gate (now canonical-only; its
  legacy test case normalizes first). Tests updated for the new wire
  semantics: `mesa-proto/tests/phase1.rs` sample carries canonical roles
  + wire-default mirrors; `mesa-core` old-JSON-payload test now asserts
  legacy JSON keys are ignored on the wire (SQLite-column migration is
  covered unchanged by the V12→V13 store tests).
- **Docs**: `AGENTS.md` — new Phase 4 item 8 documents Skills Hub as a
  permanent first-class feature and the "Still excluded" bullet no
  longer claims "no skills registry"; `ARCHITECTURE.md` — §5 invariant
  and §6 closing line corrected, new §6 Skills Hub subsection (registry
  layout, GitHub import with API-only PAT, `/<slug>` invocation,
  harness sync, built-in `mesa-pilot-workflow`), and new §7 "Pre-UI
  hardening pass" listing the Section 3 loopback APK staging socket,
  Section 5 host-side file tools and Section 6 API-provider
  Orchestrator roles.

Section 10 diff totals (`git diff --stat`, tracked files incl. this
report): 42 files, 796 insertions / 637 deletions, plus 3 new files
(`util/mod.rs`, `util/shell.rs`, `mesa-ui/src/format.rs`, 66 lines incl.
tests). Bulk is the `Session` rename/sub-struct lift (near line-neutral;
the `mod.rs` +126 is the five sub-struct definitions) and the
`ExecPlan`/helper deletions above (~150 lines of copies removed).

## Checkpoint 4 — Layer 1 Automated CI Full-Daemon Torture Suite

New files (this section only; no production code changed):

- `crates/mesa-runtime/tests/support/mod.rs` (730 lines) — shared harness:
  `MockHttp` loopback HTTP/1.1 server (scripted queue, exact-path routes,
  handler closure, recorded requests/headers/bodies, gated + segmented SSE),
  `Gate` latch, and `MockRish` implementing `RishRunner` (scripted,
  responder-closure, and delayed outcomes; stdin + call recording).
- `crates/mesa-runtime/tests/stress_suite.rs` (2,909 lines, 47 tests) —
  six torture groups against a real `MesaDaemon` over a tempdir SQLite DB
  with `RecordingTransport` frame capture plus pure-function contracts.
  Harness helpers attach/send frames with epoch tracking, wait on
  snapshots/bodies with bounded polls (no long sleeps; synchronization via
  `Gate`/`wait_for`), and never `#[ignore]`.
- `crates/mesa-core/tests/store_tests.rs` (+103 lines, 1 test) — genuine
  V1 → `SCHEMA_VERSION` migration replay.

Every test function is ≤120 lines (workspace `clippy::too_many_lines`);
all servers bind `127.0.0.1` only. All `https://…` strings in the tests
are parser inputs (HF URL validator, GitHub listing guard, `normalize_url`)
and are never dialed. Shell-dependent tests are `#[cfg(unix)]`.

| Test | Requirement covered |
|---|---|
| `chat_flood_10k_tokens_zero_dropped` | Group 1: 10,000-token flood streams with contiguous `[first_token, first_token+count)` coverage — zero dropped/duplicated tokens |
| `client_frames_10k_stale_epoch_fencing` | Group 1: 10k mixed stale/current-epoch client frames; stale frames never mutate state, current frames still accepted, daemon stays live |
| `reattach_mid_stream_preserves_deltas_and_bumps_epoch` | Group 1: WebView crash + reattach mid-stream; new snapshot carries prior deltas, epoch bumps, remaining stream completes |
| `reattach_mid_tool_loop_preserves_tool_trace` | Group 1/3: reattach mid tool-loop; tool trace survives in snapshot and loop finishes |
| `sqlite_50_sessions_40_messages_fts_like_fork_export` | Group 2: 50 sessions × 40 messages seeded; FTS5 search with LIKE fallback forced off via `fts_available=0`; fork-from-here lineage; Markdown export |
| `backup_round_trip_preserves_all_settings_and_corrupt_rollback` | Group 2: backup export → mutate all six setting groups (overlay, usage footer, voice, pricing overrides, local-LLM settings, table runs) → restore returns every value; corrupt `.tar.gz` rejected with error notice, live DB intact, no `BackupRestored` |
| `migration_v1_replays_to_latest_and_preserves_history` (mesa-core) | Group 2: hand-built V1-only DB (`user_version=1`, one run + transition/delta events + one proc event) replays V2…V17 to `SCHEMA_VERSION`; V1 history preserved verbatim; store usable and reopen idempotent |
| `tool_loop_40_iteration_cap_then_continue_turn` | Group 3: loop stops at the 40-iteration cap with a `Continue` note (`Capped`); a follow-up user turn resumes and completes |
| `openai_multi_tool_image_ordering` | Group 3: OpenAI request shape — all `role:"tool"` messages contiguous (in call order) before the trailing image-bearing user turn |
| `anthropic_thinking_with_tools_and_unsigned_omission` | Group 3: signed thinking replays before `tool_use`; unsigned historical thinking omitted only for tool turns lacking signed blocks |
| `anthropic_cancelled_tool_history_placeholder_via_daemon` | Group 3: cancelled empty assistant tool turn expands to `[Turn stopped before final reply]` placeholder (seeded history through a real daemon Anthropic request) |
| `provider_retry_and_cap_decisions` | Group 3: pure `loop_verdict` (Continue/End/Capped at cap) and `should_retry_without_tools` (400 tools-rejection only) |
| `daemon_retries_503_once_then_streams` | Group 3: production 503 retry (1s backoff) then streams; exactly 2 provider requests |
| `run_command_cancel_latency_no_survivors` (`#[cfg(unix)]`) | Group 3: cancel during `sleep 60 &` + foreground sleep returns <500ms with `[cancelled]`; leader and background PIDs dead (`/proc` check) |
| `gh_token_never_reaches_tool_output` (`#[cfg(unix)]`) | Group 3: vault GitHub token injected as `GH_TOKEN`/`GITHUB_TOKEN` env offenders echoed by the guest command are redacted from tool output |
| `cache_breakpoints_budget_and_image_exclusion` | Group 3: `apply_cache_breakpoints` ≤4 marks, never on image parts (Anthropic, OpenAI-passthrough, and non-cache model gates) |
| `quota_prune_truncate_digest_and_commit_message` | Group 3: `prune_history_images` keeps last 2 image turns with path placeholder; `head_tail_truncate` ANSI-strip + 6KiB head/tail; `apply_tool_digest` one-line digests beyond last 6, idempotent; deterministic stat-only commit messages |
| `queue_edit_reorder_cancel_then_drain` | Group 4: queue 4 messages behind a gated generation; edit text, reorder, cancel one; gate opens → exactly the intended turns run in order |
| `steer_interrupts_active_generation` | Group 4: `SteerGeneration` cancels the gated generation (Cancelled event) and runs the steer text to completion |
| `orchestrator_pure_pipelines_roles_and_autofix` | Group 4: all four pipelines' stage lists (incl. read-only variants), approval pauses, role slug resolution + harness dispatch, planner section parsing + dependency waves, verdict parsing/next-cycle, auto-fix cycle clamp 1..=5 |
| `read_only_toolset_refuses_mutation_with_zero_diff` | Group 4: read-only toolset refuses `write_file`/`run_command` with `is_error`; workspace byte-identical afterwards; `read_file` still works |
| `orchestrator_executor_review_daemon_api_roles` | Group 4: real daemon `ExecutorReview` run with distinct executor/reviewer models; reviewer sees independent-review prompt; run completes |
| `orchestrator_autofix_cycle_daemon` | Group 4: reviewer `fail` verdict triggers fixer stage with `Fix exactly the blocking…` prompt; second review passes → completes |
| `orchestrator_429_quota_fallback_daemon` | Group 4: primary model HTTP 429 → quota fallback model answers; run completes on the fallback |
| `orchestrator_sectioned_pipeline_daemon_blind_worktrees` | Group 4: Sectioned pipeline (deterministic 2-section split) runs in blind worktrees, merges (`section-work-done` in merged output) and completes |
| `orchestrator_cancel_daemon` | Group 4: cancel mid-run (gated mock) → `Cancelled` run status |
| `worktree_merge_conflict_and_ai_resolver_prompt` | Group 4: conflicting section branches → `MergeOutcome::Conflict{files,hunks}`; resolver prompt carries `[mesa-resolver]` prefix and conflict hunks |
| `table_five_seat_rounds_chair_and_handoff` | Group 4: 5 seats, blind Round 1, Round 2 cross-critique (`roundtable debating` prompt), chair synthesis (`Chair of a roundtable`), `completed`; `TableHandoff::Chat` lands synthesis as an assistant message |
| `table_mid_run_cancel` | Group 4: cancel mid-run → `Cancelled`, no synthesis |
| `startup_recovers_interrupted_sectioned_and_table_runs` | Group 4: seeded `running` sectioned + table runs are recovered as `Failed` on cold start; seeded completed run stays `Completed` |
| `pilot_100_sentinel_commands_in_order` | Group 5: 100 sequential commands through `PilotService::with_runner` return in order; 100 fresh `__MESA_DONE_…__` markers unique and split stdout/stderr framing both ways |
| `pilot_1mib_binary_stdout_and_stderr` | Group 5: 1 MiB patterned stdout + 64 KiB stderr round-trip byte-exact through the runner and the framing splitter (binary-safe) |
| `pilot_fast_stage_server_transfers_and_verifies` | Group 5: `StageServer` fast APK staging over loopback — wrong-token peer dropped, real peer receives byte-exact payload, progress reaches total, `parse_stage_verify` SHA-256 matches |
| `pilot_install_apk_signature_replace_flow` | Group 5: `install_apk` signature-mismatch failure surfaces the `replace_on_signature_mismatch=true` hint with no uninstall; with the flag it uninstalls the conflicting package, re-stages bytes via stdin (2nd stdin call = exact APK bytes) and reports the new `versionName` |
| `pilot_warm_status_timeout_recycle_and_priority_return` | Group 5/Section 1: warm-up publishes `Connected` status (`uid=2000`); `set_app_id` recycles the shell; timed-out call errors; priority `return_to_mesa` command still issued afterwards |
| `pilot_ui_snapshot_timeout_then_recovers` | Group 5: hung `uiautomator dump` times out; after the bridge recovers the same command succeeds (self-healing recycle) |
| `pilot_watch_logs_single_multi_and_zero_pid` | Group 5/Section 2: `watch_logs_command` builders for 1 PID (plain + crash buffer), many PIDs (`--- pid N ---` headers), 0 PIDs (`not running` + crash buffer, no `2>/dev/null` anywhere); end-to-end `watch_logs` tool for multi-PID and zero-PID (crashed app) shapes |
| `pilot_burst_fallback_fires_trigger` | Group 5: with no guest workspace, `capture_burst` falls back to `screencap` frames and fires `input tap 10 20` exactly once between frame 1 and 2; `fallback_trigger_index` contract |
| `pilot_ci_multi_artifact_ranking` | Group 5: `rank_artifact_ids` skips expired + `cargo-lock`/`proot` artifacts, APK names rank first in API order; `pick_artifact_id`, `pick_asset` glob selection |
| `pilot_protected_package_blocklist` | Group 5: Mesa (incl. sub-packages), Shizuku, Shevery, `com.android.*`, `android` all refused by `pilot_safety` and `uninstall_command`; the `uninstall_app` MCP tool refuses with zero host calls |
| `files_safe_join_fuzz_and_stale_mtime_write` (`symlink` part `#[cfg(unix)]`) | Group 6: `safe_join` accepts nested uncreated paths, refuses `..`, absolute, backslash, NUL, symlink-escape (unix) while allowing in-tree symlinks; `write_file` optimistic-concurrency: stale mtime refused leaving external edit intact, fresh mtime writes, new-file-with-expectation refused, nested create works |
| `hf_url_subdir_query_resume_and_416_helpers` | Group 6: `hf_model_file` accepts subdir/query/fragment HF `.gguf` URLs, rejects http/other-host/`..`/non-gguf/credentials/whitespace; `resume_offset` partial-resume vs complete/oversized-restart (416) arithmetic; `range_header` |
| `local_llm_stderr_tail_utf8_boundaries` | Group 6: `tail_on_char_boundary` never splits multibyte chars (emoji/mixed scripts), respects cap and suffix property; `sanitize_model_name` rules |
| `skills_github_listing_import_via_mock` | Group 6: GitHub import end-to-end against the mock — `normalize_url` (repo, tree+subdir), PAT only on `api.github.com` targets (never raw hosts/URLs), listing → `SKILL.md` pick (dir skipped) → base64 file body → `parse_skill_md` → `SkillStore::install`/`detail` round-trip |
| `mcp_http_probe_against_mock` | Group 6: HTTP MCP `probe()` initialize + `tools/list` by JSON-RPC id; `ok`, `tool_count=2` |
| `mcp_stdio_probe_against_fake_server` (`#[cfg(unix)]`) | Group 6: stdio MCP `probe()` against a scripted fake server process (Direct launcher); `tool_count=3` |
| `updater_latest_404_list_fallback_download_and_tamper` | Group 6: `/releases/latest` 404 falls back to `/releases?per_page=10` list (version 999 + flavor APK parsed); `SHA256SUMS.txt` parse; `download_apk` byte-exact; `verify` keeps good file and deletes tampered file; empty list → `NoReleases` |
| `updater_cross_origin_redirect_strips_authorization` | Group 6: reqwest redirect from API host to a different-origin (port) signer strips `Authorization: Bearer` (first hop still carries it); same-origin redirect keeps it |

Not reachable from integration tests (covered by existing crate unit
tests; listed so the gap is explicit, nothing is `#[ignore]`d):

- `local_llm::server::trim_tail` and `generation::http::{HttpFailure,
  is_transient, RETRY_BACKOFF}` are `pub(crate)`/private — the same
  contracts are exercised here through `tail_on_char_boundary` and the
  daemon-level 503-retry test above.
- `download_model` requires an `https://huggingface.co` URL, so the full
  Range/416 download cannot run against a plain-HTTP mock; the pure
  helpers it delegates to (`hf_model_file`, `resume_offset`,
  `range_header`) are covered above.
- The on-device `PersistentRishRunner` shell itself (`/system/bin/sh`
  sentinel loop, real `nc` staging exec) needs Android; Group 5 covers
  the framing layer, `StageServer` wire protocol, and every `PilotServer`
  tool flow through `MockRish` instead.

Static verification performed (no local builds per AGENTS.md): every
`mesa_daemon::`/`mesa_core::`/`mesa_proto::` path referenced by the tests
grepped back to a `pub` definition; unused-import audit; delimiter-balance
scan; >100-char line audit (remaining long lines are string-literal
contents only, which rustfmt does not rewrap); function-length audit vs
the 120-line clippy limit; `git diff --check` clean.

## Checkpoint 5 — Layer 2 Built-In Zero-Token Full Device Self-Test

One tap in Diagnostics → **Run Full Device Self-Test** ($0 / 0 LLM
tokens) exercising the real Android 16 / MagicOS / PRoot / Keystore /
WebView stack CI cannot emulate, with live step rows and a copyable
timed Markdown report. Every Spike 1/2 Diagnostic control stays
reachable below it.

- **Wire protocol** (`crates/mesa-proto/src/frames.rs`): append-only
  `ClientBody::RunDeviceSelfTest` (:552) and
  `DaemonBody::DeviceSelfTestStep(DeviceSelfTestStep)` /
  `DaemonBody::DeviceSelfTestReport(DeviceSelfTestReport)` (:706, :710),
  with `DeviceSelfTestStatus::{Running,Pass,Fail,Skip}` (:806),
  `DeviceSelfTestStep { step, status, ms, detail }` (:838) and
  `DeviceSelfTestReport { markdown }` (:859). Round-trip coverage in
  `crates/mesa-proto/tests/phase1.rs` (command, all four statuses,
  report). Steps are emitted twice — `Running`, then the verdict —
  upserted by name in both the actor and the UI.
- **Runner** (`crates/mesa-runtime/src/session/selftest_ops.rs`, new):
  `DeviceSelfTestState` (:62) is the single-flight state machine
  (`begin` rejects a second start with a `selftest` notice;
  `finish` releases the slot, turns a still-`Running` row left by a
  lost task into a failure, and is a no-op when duplicated).
  `start_device_self_test` (:216) holds the host keep-alive
  (`keepalive_begin/end`, same slot discipline as the pilot self-test)
  and spawns one detached probe task; `StepReporter` speaks over
  `AuxEvent::DeviceSelfTestStep/Complete` (dispatch in
  `session/app_ops.rs:324`, aux handling in `session/models_ops.rs`),
  and its `Drop` guard still reports a failure step + completion if
  the task is lost, so the slot and keep-alive can never leak.
  `format_report` (:299) renders device info (app id, flavor, daemon
  SHA, host page size, FGS/foreground/battery state, Shizuku badge,
  launcher kind) plus per-step verdicts/timings and pass/fail/skip
  counts. Every probe runs under a per-step timeout
  (`run_step`); all functions stay well under the 120-line clippy cap.
- **(a) Keystore** (`keystore_probe`, :426): host request
  `selftest_keystore` → the Kotlin shim builds a temporary AES-GCM
  `AndroidKeyStore` key aliased `__mesa_selftest__`, encrypts a
  sentinel, decrypts and compares, then deletes the alias
  (`ProviderKeyStore.selfTest()`, `ProviderKeyStore.kt:94`; run on a
  background thread in `MesaService.kt` so it survives a destroyed
  Activity). Only pass/fail + the failure class name relay back —
  the sentinel/value is never logged or returned, and the provider
  vault file is never touched. No Android host answering (host
  builds) → `Skip`, never a fabricated pass.
- **(b) PRoot** (`proot_steps`, :439): one guest script parses
  `getconf PAGESIZE` (expect `16384`), DNS resolution
  (`getent` → `nslookup` → `/etc/hosts`), and `GIT_ASKPASS` readiness
  (helper executable or env pointer; booleans only). `proot_killpg`
  spawns a guest `sleep 60` in its own process group, `killpg(SIGKILL)`s
  it via the `run_command` `pre_exec` pattern, and verifies the host
  `/proc` shows 0 survivors/0 zombies. `proot_parallel` runs 20
  parallel guest `true` processes sampled by the PPK `ProcScanner`
  (peak descendants reported; verdict rides the 20/20 exit codes).
  No launcher → a single `Skip` row ("Ubuntu guest not ready").
- **(c) Frame pacing** (`frame_pacing_probe`, :711): resets the
  Choreographer counters, floods 5 s × 1000 tok/s of chat batches
  (the Spike 1 `ChatFlood` path) straight through the transport while
  timing every send (p50/p99 over the sorted samples), then collects
  `frames`/`janky` and passes only on `frames > 0`, `janky == 0` and
  zero send errors. The round trip to Kotlin is the shared waiter map
  in `Shared` (`register/complete_selftest_waiter`, `shared.rs`),
  completed from `MesaDaemon::device_selftest_result` (`daemon.rs`)
  so no actor hop is needed; a missing reply skips with the daemon
  timings still recorded in the detail.
- **(d) Background pilot** (`pilot_steps`, :779): one `Skip` row
  ("Shizuku not connected") when disconnected. When connected:
  FGS state, `warm_up` → `uid=2000`, launch Settings, 1.5 s settle,
  background `screenshot` (non-zero staged JPEG bytes + dimensions),
  bounded `ui_snapshot`, 2 s `capture_burst` @ 2 fps, two-phase
  `watch_logs` for Mesa's own package, the protected-package refusal
  (`uninstall_command("com.thamir.mesa")` must refuse locally via
  `mesa_core::pilot_safety` before any host call), and
  `return_to_mesa` always last.
- **(e) Files/Preview** (`files_steps`, :1018): scratch file through
  the Quick-Edit `files::tree` path (create → save with fresh mtime →
  external edit → stale-mtime save refused), then a guest `python3`
  ephemeral loopback listener (falling back to a host `std` listener
  in the same network namespace) verified via
  `files::list_local_ports()` against `/proc/net/tcp`. The scratch
  file and listener are always cleaned up.
- **(f) Backup dry run** (`backup_probe`, :1163): exports into a temp
  dir on `spawn_blocking` (the export's data-dir slot is the temp
  root, so the live `backups/` folder is untouched), verifies the
  gzip/tar entries (`manifest.json` + `mesa.db`) and
  `PRAGMA integrity_check` on the extracted DB
  (`mesa_core::verify_sqlite_file`), then deletes the temp dir on
  every path.
- **Thin Android shims only** (no parsing/business logic in Kotlin):
  `MesaNative.nativeDeviceSelfTestResult`
  (`MesaNative.kt:104` ↔ `jni_host.rs:346`, registered in
  `scripts/check-jni-symbols.sh`), `ProviderKeyStore.selfTest()`,
  `FrameMonitor.resetCounters()/snapshot()` main-thread-confined
  (`FrameMonitor.kt:33,40`), `selftest_keystore` handled in
  `MesaService` (survives Activity death), `selftest_frames*` in
  `MainActivity` via `runOnUiThread`. The `run_command` async
  process-group pattern is reused for guest spawns; host file work
  reuses `files::tree` unchanged (`project_root` gained `pub(super)`
  visibility for the scratch probe).
- **UI** (`crates/mesa-ui/src/components/diagnostics.rs:93`):
  `DeviceSelfTestCard` at the top of Diagnostics — Run button
  (disabled while running, daemon also single-flight-rejects), live
  step timeline reusing the pilot-selftest CSS classes, and
  **Copy report** (`bridge::copy_text`) once the Markdown lands.
  `AppModel` carries `device_selftest_steps/_running/_markdown` with
  upsert/store appliers (`app_model.rs`, handled in
  `components/app.rs`); Spike 1 flood/crash, Spike 2 HUD/actions and
  the Terminal shortcut are untouched.
- **Tests** (`selftest_ops.rs` unit tests): state machine
  (begin/double-begin rejection, Running→verdict upsert, finish
  converting a stranded Running row to Fail, duplicate-finish no-op,
  slot reuse), report formatter (device lines, per-status rows,
  summary counts, "No LLM calls were made"), outcome→status mapping,
  env-marker parsers (page size/DNS/ASKPass), percentile + frame-count
  parsers, protected-uninstall refusal, elapsed clock; plus the
  `mesa-ui` applier test and the `mesa-proto` round-trips above.
  No `provider_key(` call exists in `selftest_ops.rs` (grep-audited):
  no step detail can carry a key/token value.
- **Verification (static only, phone-first rule):** no local
  `cargo test` was run (no toolchain on this device, and AGENTS.md
  forbids local cargo/Gradle builds) — CI is the gate. Locally
  verified: `git diff --check`, `bash -n scripts/*.sh`, JNI/host-request
  name equality across Rust ↔ Kotlin, `check-jni-symbols.sh` coverage
  of the new export, >100-char line audit, function-length audit vs
  the 120-line cap. CI matrix to watch on this commit: shell-syntax,
  `cargo fmt --all -- --check`, clippy (native workspace and WASM
  `mesa-ui`, both `-D warnings`), `cargo test --workspace --exclude
  mesa-ui`, `cargo deny check bans`, `scripts/check-core-purity.sh`
  (zero `tokio`/`reqwest`/`jni` in `mesa-core`), `cargo ndk check` +
  `cargo ndk clippy -D warnings` (arm64-v8a, platform 29), ELF/JNI
  gates (`check-elf-align.sh`, `check-jni-symbols.sh`), both flavor
  APKs assembled + `apksigner verify` + `SHA256SUMS.txt` publication.
- **Commits per checkpoint** (baseline `e5f1643`): Checkpoint 1 —
  §1 `16871f2`, §2 `a281357`, §3 `a0735dc`; Checkpoint 2 — §4
  `9e33ae2`, §5 `7bd130b`, §6 `919218d`, §7 `9147bbc`, §8 `7abe061`;
  Checkpoint 3 — §9 `0c69104`, §10 `cb570c7`; Checkpoint 4 — §11
  `3414dad`; Checkpoint 5 — §12 (this commit). Every bug fixed is
  itemised in Checkpoint 1–3 above with file references; the
  consolidated independent-findings list follows below.

## Additional Bugs & Bloat Found Independently

- **SpeechShim shared recording flag (root cause)** (`SpeechShim.kt:42–107`,
  pre-fix): one shared `@Volatile recording` boolean served every
  `AudioRecord` thread. `stopRecording()` set it `false` and nulled
  `recordThread` without ever joining, so a fast stop→start flipped it
  back to `true` while the old thread was still blocked in
  `AudioRecord.read()` / header patching / `release()`. The old thread
  could then resurrect its loop and keep writing to its (already handed
  off) WAV file while the new thread reopened the microphone — corrupted
  recordings and "microphone unavailable" failures. Fixed by a
  per-recording `AtomicBoolean` plus a bounded background join of the
  stopped thread before reopening (Checkpoint 1A above); the detached
  thread now clears the shared slots only if it still owns them.
- **`MainActivity` keeper gap** (`MainActivity.kt:565`, pre-fix):
  `onDestroy` stopped `MesaService` whenever `isFinishing` and no PTY
  sessions were active, ignoring `SessionKeeper.pilotActive`. Backing out
  of the app during an API generation, an Orchestrator run or a pilot run
  therefore tore down the foreground service (and its WakeLock) mid-run
  even though Rust was still working. Fixed via the
  `MesaService.liveRunActive` mirror described in Checkpoint 1A.
- **Pre-daemon `nativeSetAppId` silently dropped** (`jni_host.rs`, pre-fix):
  reporting the flavor id before `nativeStart` logged
  "daemon not started" and discarded the value, forcing the `.dev`
  flavor to boot with the release id in its generated `rish` script until
  the post-start call landed. Fixed by buffering in `global.rs` and
  applying at daemon creation (Checkpoint 1A).
- **Stale `Unknown` pilot status after warm-up** (`pilot/mod.rs`
  `warm_locked`, pre-fix): a successful warm-up set `warmed = true` but
  left the cached `ShizukuStatus` untouched, so `return_to_mesa`'s
  `connected()` gate could skip the return command after a turn that had
  left Mesa. Fixed in Checkpoint 1B.3.
- **App-id change kept a shell spawned under the old id**
  (`pilot/mod.rs` `set_app_id`, pre-fix): rewriting the `rish` script did
  not recycle the already-running persistent shell, which keeps the old
  `RISH_APPLICATION_ID` for its whole lifetime. Fixed via
  `RishRunner::reset` (Checkpoint 1B).
- **`git status` flag slicing panicked on non-ASCII lines**
  (`crates/mesa-runtime/src/git/parse.rs:51`): `status_counts` sliced the
  two XY status columns with `&line[..2]`, which panics when byte 2 is
  not a char boundary (e.g. a Kurdish/Arabic first character in status
  output). Fixed with `line.get(..2).unwrap_or("")`, covered by a
  multi-byte case in the existing `status_and_log_are_parsed` test.
- **Blocking `Command::output()` hung on backgrounded children**
  (`crates/mesa-runtime/src/provider/tools.rs:606`, pre-fix): the old
  `run_guest` used `std::process::Command::output()`, which waits not
  only for the leader to exit but for pipe EOF. A guest command that
  backgrounds a grandchild holding stdout/stderr (e.g. `sleep 30 & echo
  done`, or any daemonising helper) therefore blocked the tool call
  forever — the `timeout 60` wrapper covered only the `run_command`
  tool's own script, not other `run_guest` callers, and tapping Stop
  could not help because execution sat in a blocking `spawn_blocking`
  call with no cancellation token. Fixed by the async `run_command`
  path (2A.4): process-group kill plus a bounded 200 ms drain instead
  of an EOF wait.
- **Cancelled tool-only assistant turns vanished from history**
  (`session/gen_ops.rs` `normalize_turns`, pre-fix): a cancelled turn
  that had run tools but produced no final text was silently dropped,
  so the next replay fed Anthropic `User(tool_results)` immediately
  followed by another `User` — an alternating-role HTTP 400. Found and
  fixed in Checkpoint 2A.2 (minimal placeholder turn,
  `gen_ops.rs:1053`), documented in place above.
- **`llama-server` stderr tail truncation panicked on multibyte text**
  (`local_llm/server.rs` `trim_tail`, pre-fix): the byte-index drain
  could land mid-character and panic whenever the drain buffer held
  UTF-8 (model banners with box-drawing/emoji). Fixed by advancing to
  a char boundary (Checkpoint 2C.2; `trim_tail` now at
  `server.rs:353`, regression test `trim_tail_never_panics_on_multibyte_text`).
- Sections 2–4 documented their remaining independent root causes in
  place (alternating-role history drop, 3B startup-recovery zombie
  rows, snapshot/DB drift on restore, chatty-background-child waits);
  the grep/line audits used to find them are recorded in the
  Checkpoint 4 static-verification note above. No further independent
  bugs were found during the Checkpoint 5 pass: the new self-test code
  was audited for the same classes (bounded waits on every probe,
  single-flight slot + keep-alive pairing, char-boundary truncation,
  temp-artifact cleanup on every path, zero secret values in any
  detail string).

### Post-implementation review pass (found after Section 12, fixed in place)

A final cross-checkpoint review (static only, no compiler available)
found four defect groups introduced during Checkpoints 3 and 5. All are fixed:

- **Self-test frame-pacing false PASS** — `FrameMonitor.kt`:
  `maybeLog()` zeroed `frames`/`janky` every 2 s, so the 5 s flood's
  snapshot only covered the last 0–2 s and jank in earlier windows was
  discarded. The self-test now reads dedicated cumulative
  `testFrames`/`testJanky` counters that only `resetCounters()` clears;
  the existing 2 s log window is unchanged.
- **`unreachable_code` under `-D warnings`** —
  `session/models_ops.rs` `on_aux_event`: Section 3.2 added `return;` to
  the `ModelsRefreshed` arm, making every arm diverge and leaving the
  trailing `send_app_snapshot()` unreachable (a clippy/rustc warning,
  i.e. a CI failure). All `return;` statements and the dead snapshot
  were removed; the arm moved to `on_models_refreshed`.
- **`clippy::too_many_lines` (120) regressions** — measured as
  non-blank, non-comment lines against the baseline: `finalize_gen`
  118→121, `apply_frame` 93→127, `MessageRow` 109→124,
  `on_aux_event` 113→125. Now 108 / 110 / 67 / 88 via
  `flush_pending_stream`, `apply_stream_delta`, `live_view` +
  `MessageMenu`, and `on_models_refreshed`.
- **Misplaced doc comment** — `daemon.rs`: the `pilot_action` doc was
  split by the newly inserted `device_selftest_result`; each function
  now carries its own doc.

### Follow-up review: three remaining areas (static only)

The three areas left open by that pass were re-audited against the
current code; the first two were clean but yielded one defensive fix and
direct regression coverage:

- **`set_app_id` stale-status regression (fixed)** — `pilot/mod.rs:390`:
  the host re-reports the same application id after `nativeStart` and on
  reattach, and the unconditional `set_status(initial_status(...))`
  reverted a verified `Connected` bridge to `Unknown` — exactly the stale
  status the warm-up fix was meant to eliminate (it makes
  `return_to_mesa` skip itself). Status re-initialisation now happens
  only when the id actually changes, alongside the existing warm-state
  clear and shell recycle. `set_app_id_change_clears_warm_state`
  (`pilot/mod.rs:1621`) now asserts the status survives a same-id report
  and is reset on a real change.
- **`Session` sub-struct initialisation** — every `Session` construction
  (`daemon.rs:107`, `shell_ops.rs`, `pilot_ops.rs` tests) goes through
  `Session::new` (`session/mod.rs:585`), which seeds `voice`, `ci`,
  `section`, `table`, `pilot` and the other groups from their `Default`
  impls (with only the initial Shizuku status/activity overridden).
  A field-by-field comparison against the pre-refactor flat struct
  confirms all 18 regrouped fields map to a live sub-struct field, with
  none dropped or duplicated.
- **`PersistentRishRunner::reset` recycle-pending** — `reset()`
  (`pilot/persistent.rs:998`) uses non-blocking `try_lock`: it cannot
  deadlock against an in-flight `exec`/`warm` holding the async mutex,
  and cannot steal a busy shell (the guard is held across the whole
  command). The deferred flag is consumed by `recycle_if_stale` on
  **both** `warm_locked` (`:591`) and `exec_locked` (`:704`), so no shell
  can be reused before the recycle, and the flag is cleared on a no-op
  `clear_slot`. Added `reset_recycles_an_idle_shell_before_reuse` and
  `reset_while_busy_queues_recycle_for_the_next_warm` to pin both paths.
- **Anthropic thinking-block replay** — `collect_turns`
  (`provider/anthropic.rs:164`) replays only fully signed blocks, first
  in the assistant content, ahead of text/`tool_use`; `build_request`
  (`:244`) enables `thinking` whenever a budget exists and the model
  supports it, and omits it (with one info log) when a tool-use turn in
  history carries no signatures, which is the API-compliant behaviour
  for SQLite-replayed history. Signed and unsigned tool turns cannot
  mix in one request: a fresh turn's SQLite tool turns are all unsigned
  (thinking stays off for that turn), while live tool-loop turns are
  all signed from the SSE `signature_delta` accumulator (`:415`);
  `ContinueTurn` re-enters from SQLite, so it stays in the unsigned
  regime. `max_tokens = budget + 8 KiB` always leaves headroom above
  the budget, and `ChatTurn` is only ever built by `ChatTurn::new`
  (grep: no struct literals), so the added field cannot break decode.
  No change needed.


## Performance/Dedup diffs

Checkpoint 3 landed in Sections 9–10 (see §3.2–§3.6 above for per-item
diffs): targeted getters/`AppPatch` deltas instead of full snapshots,
the `ActiveStreamState` signal split, event-driven writer idle, gated
Diagnostics polling, and the Section 10 helper/`Session`/CSS
deduplication (42 tracked files, 796 insertions / 637 deletions, plus
3 new shared-helper files). Section 1 adds no new polling loops,
snapshots or allocations on hot paths: the pre-start app-id is a single
buffered string applied once at daemon creation, and the SpeechShim
change trades a racy flag for one bounded join on an existing
background thread.

Whole pass vs baseline `e5f1643` (`git diff --stat e5f1643`, Sections
1–11 committed plus Section 12 in the working tree): 110 files,
≈14,832 insertions / 1,536 deletions — the bulk is additive
(`stress_suite.rs` + its harness ≈3,600 lines, the new
`selftest_ops.rs` ≈1,360 lines) while Checkpoint 3's deduplication
removed the duplicated helpers, snapshot-storm call sites and CSS
selectors itemised in §3.2–§3.6 (Section 10 alone: 42 tracked files,
796+/637−, with ~150 copied helper lines consolidated into single
shared implementations). Section 12 itself: 21 files, ≈+2,056/−14
(20 tracked files +695/−14 plus the new 1,361-line `selftest_ops.rs`);
the self-test spends its runtime in bounded guest/host probes with
no new polling loops, snapshots or hot-path allocations (one waiter
map entry per live probe, released on answer or timeout).

## On-device checklist

Run after the CI matrix above is green on the final commit. First
install the dev build, run the Full Device Self-Test, copy its report;
then do the Layer 3 `Mesa -> Mesa Dev` smoke pass; Section 1 items to
spot-check on device:

- [ ] Android 16: pilot Live Update chip promotes (Stop / Back to Mesa
      actions visible) while a pilot run is active.
- [ ] Press Back / finish the Activity mid-generation: the run completes
      in the background service; returning to Mesa shows the finished turn.
- [ ] `Mesa Dev` flavor: Shizuku status and the generated `rish` script
      show `com.thamir.mesa.dev` from the very first Check Shizuku.
- [ ] Preview sheet on a cutout device: toolbar clears the status bar and
      camera cutout; Back/Forward/Reload/Close stay tappable.
- [ ] Export a session as Markdown via SAF: the picker offers a `.md`
      document and reports "Export saved"; backup export still offers
      gzip and reports "Backup copy saved".
- [ ] Whisper record → stop → record again quickly: no "Microphone is
      unavailable" errors and both WAVs transcribe.

Full Device Self-Test (Checkpoint 5), on `mesa-dev-arm64.apk`:

- [ ] Install `mesa-dev-arm64.apk` (dev flavor), open Diagnostics →
      **Run Full Device Self-Test**. Watch every step flip
      Running → pass/fail/skip live; the Run button stays disabled
      for the whole run (and a second start is rejected by the daemon).
- [ ] `keystore` pass (sentinel encrypt/read/delete). With no Android
      shim it must say Skip — never a silent pass.
- [ ] `proot_env`: `PAGESIZE=16384`, DNS ok, `GIT_ASKPASS` ready.
      `proot_killpg`: 0 survivors/0 zombies. `proot_parallel`: 20/20
      with a PPK peak-descendants reading ≥ 1.
- [ ] `frame_pacing` pass: janky = 0 in the Choreographer counts and
      send p50/p99 in the detail; then press **Copy report** and paste
      the Markdown somewhere durable before continuing.
- [ ] Pilot group: with Shizuku disconnected the whole group is one
      `pilot` Skip ("Shizuku not connected"). Connected: warm-up →
      Settings launch → background screenshot (non-zero JPEG) →
      ui_snapshot → 2 s burst → watch_logs →
      `pilot_protected_uninstall` refused → `pilot_return` brings Mesa
      back to the front on every run, pass or fail.
- [ ] `files_scratch` pass (Quick-Edit save + stale-mtime refusal) and
      `files_preview_port` pass (`/proc/net/tcp` finds the listener);
      `backup_dry_run` pass with SQLite integrity ok. Confirm no
      `.mesa-selftest-scratch.txt` or temp backup dir remains
      afterwards.
- [ ] Re-run the self-test a second time back-to-back: it must start
      cleanly again (single-flight slot released).

Layer 3 smoke pass (`Mesa -> Mesa Dev`, both flavors):

- [ ] Pilot install: install a test APK through mesa-pilot on Mesa,
      `return_to_mesa`, and confirm the installed version; repeat on
      Mesa Dev (flavor id `com.thamir.mesa.dev` throughout).
- [ ] Orchestrator API role run: configure an API provider in a
      Planner/Executor role picker and complete a run end-to-end
      (no "Orchestrator needs a CLI harness" failure); Cancel and
      Resolve-with-AI on a conflicted run also work.
- [ ] Table Mode: 5-seat Round 1 + Round 2 + Chair synthesis, mid-run
      cancel clean.
- [ ] Skills import: import a skill from a GitHub repo/tree URL and a
      raw `SKILL.md`; invoke it as `/<slug>` in a direct-API turn.
- [ ] Local GGUF: download/start a small model, one chat turn, idle
      auto-stop.
- [ ] Backup/restore: export `.tar.gz`, change settings (overlay,
      usage footer, voice engine, pricing overrides), restore, and
      confirm every value survives without an app restart.
- [ ] Preview: start a loopback dev server in the guest, open Preview,
      confirm rendering + console lines; toolbar clear of the status
      bar/cutout on Android 16.

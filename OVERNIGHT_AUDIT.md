# Overnight Audit Ledger

Branch: `feat/mesa-assistant-skydive`

## Phase 0 — Audit & gap-closing for Prompts 1–3

Status: **PASS**

Commit SHA: filled in by the phase commit (`chore(audit): verify and harden prompts 1-3 gaps`).

### 0A. Security & loopback
- ALREADY_DONE: `stage_server.rs` `new_random_hex_32` (32 bytes `/dev/urandom`, SHA-256 fallback) and `constant_time_eq`.
- ALREADY_DONE: per-boot bridge token (`Mutex<String>` in `PilotService`, minted at startup), 10s first-line timeout, HTTP-verb drop, `mesa_bridge_auth` + optional `mesa_launch_ack` with constant-time compare.
- ALREADY_DONE: bridge script written `0o700`, rejects port 0 / empty token, emits auth line before relaying stdio.
- FIXED: `PATCH` was missing from the bridge HTTP-verb drop list (`bridge.rs`); added plus a regression case.
- ALREADY_DONE: `PreviewActivity` pins host+port (incl. `live_port`) for `shouldOverrideUrlLoading` and `shouldInterceptRequest`.
- FIXED: `MainActivity.openPreview()` ignored the optional third `live_port` field and only rejected `port == -1`; now parses it and validates `uri.port in 1..65535`.
- ALREADY_DONE: draft host token, `?t=`/cookie check, 403, `HttpOnly; SameSite=Strict`, 5s timeouts, percent-decoded `/__mesa/src`, mutex dropped before `spawn_blocking`, `is_char_boundary` truncation.
- FIXED: request head is now read until `\r\n\r\n` with an explicit 8192-byte cap (`MAX_HEAD_BYTES`) instead of a single 4096-byte read.
- FIXED: added `X-Content-Type-Options: nosniff` to preview responses.
- FIXED: `pilot/paths.rs` blanket `is_absolute() && starts_with(data_dir)` pass-through removed; added `verify_confined()` (symlink rejection on leaf + intermediate components, canonical containment in `workspace/` or `ubuntu/{root,tmp}`) and unit tests including a `#[cfg(unix)]` symlink-escape test.
- ALREADY_DONE: per-install random staging APK under `umask 077` with size/SHA-256 verification and `rm -f` on both paths.
- ALREADY_DONE: mcp sync `0o600` tmp + git exclude + narrowed pilot rule; probe `take(N+1)`, https-only/loopback-except-9931, `redirect::Policy::none()`; approval deny-lists; schema read-only filtering and dispatch order; git PAT env only on network ops and `core.hooksPath=/dev/null` on clone.

### 0B. Runtime, git, orchestrator, harness
- ALREADY_DONE: `strip_exit_marker` only inspects the last line; ref-session `closed` guard, `ECHILD` handling, `process_group(0)` + `killpg`; checkpoint `-z` handling with `safe_join` + `symlink_metadata`; harness `"--"` separator and `@@MESA_EXIT` marker/`marker_exit_code`.
- ALREADY_DONE: shell stdout/stderr 16 MiB cap; `type_text` leaves Mesa; `high_res` in the MCP server; runaway guard window + hard ceiling; `confined_script` emits `@@MESA_EXIT 1` on `cd` failure; `slice_line_range` validation; `file_type()` in list-dir; gemini schema stripping; orchestrator dropped-section handling, approval ordering, cycle clearing, `stage_of_title`, resolver dir, double-tap guard, failover ids, canonicalized strip_prefix, background notification.
- ALREADY_DONE: watcher/translator symlink skipping, runner process groups, local LLM `try_wait`, async download verify, UTF-8-safe sqlite snippet slicing.

### 0C. Android/Kotlin host & JNI
- ALREADY_DONE: local frames + exception taking in the JNI transport, 16 MiB frame cap, bootstrap `catch_unwind`, `LIFECYCLE` mutex serializing start/stop.
- ALREADY_DONE: speech `recordGen`/`ActiveRecording` + cancelled reset; `PutResult`/`fd.sync()`/`resetVault` and host-notice surfacing; `STOP_JOIN_MS`, `onKeysLoadedListener`, `pickSeq`; overlay `active` flag gating.

### Verification
| Command | Exit |
|---|---|
| `cargo fmt --check` | 0 |
| `cargo clippy --workspace --all-targets -- -D warnings` | 0 |
| `bash scripts/check-core-purity.sh` | 0 |
| `cargo test --workspace` | 101 (1 failure) |
| `bash scripts/check-jni-symbols.sh` | not runnable in sandbox (needs an Android-built `.so` + `llvm-nm`) |

`teardown_kills_nested_jobs_and_reaps_the_leader` fails in this sandbox for an
environmental reason: there is no PID-1 init to reap zombies, so a killed group
leader stays `<defunct>` and the group probe never observes ESRCH, even though
the teardown assertions (0 survivors, >= 1 signalled, < 1500 ms) hold.
Reproduced in isolation; unrelated to this phase's changes.

JNI symbol parity was verified at source level instead: all 18 `external fun`
names in `MesaNative.kt` have matching `Java_com_thamir_mesa_MesaNative_*`
exports in Rust, with none left over.

## Phase 1 — Skydive core & wire protocol (mesa-core + mesa-proto)

Status: **PASS**

### 1A. `mesa-core/src/assistant/`
- `mod.rs`: `ElementNode` (+ `labels()`, `is_text_input()`) and re-exports of every submodule.
- `commands.rs`: `CoordSpace`, `AssistantCmd` (all 18 variants), `parse_command_line` (comments,
  quoted strings with `\"`/`\\`/`\n`/`\t`, `Norm1000` scaling, bounds checks, duration clamps,
  key allow-list + aliases, `tap @"target"` / `tap #N` / `long_press #N` / `type #N` / `say` /
  `done` caps, draw delegation), `is_acting()`, `to_canonical()`.
- `instant.rs`: `InstantMatch`, `match_instant` (polite-prefix stripping, multi-clause guard
  outside quotes, EN/AR/KU key + scroll phrases, `open` and `type "..."`), `plan_instant`.
- `draw.rs`: `DrawAnchor`, `DrawKind`, `DrawCmd`, colour validation, Markdown-link stripping,
  `asks_for_secret`, `DrawBudget` (`new_turn`/`clear`/`check`).
- `safety.rs`: `SafetyAction`, `SafetyVerdict`, `SafetyState`, `normalize_for_match`
  (invisible-char stripping before lowercasing), the multilingual term lists,
  `fast_name_ok`, `assess_command` (hard deny → fast path → deterministic floor, credentials
  never downgraded), `assess_pilot_tool`, `is_spoken_stop`.
- `stream_guard.rs`: `DeltaChunk`, `StreamGuard` (`feed_plain`, `feed_delta`, duplicate drop,
  256-chunk reorder buffer, `diverged` on conflicting or stale retries).
- `lib.rs`: `pub mod assistant;`. 44 assistant unit tests.

### 1B. Wire protocol
- `conversation/assistant.rs`: `AssistantMode`, `AssistantBackendKind`, `AssistantCaptureSource`,
  `AssistantSettings` (`confirmations` defaults to `true`), `AssistantStatus`,
  `AssistantConfirmPrompt`, `AssistantDrawItem` (+ `to_wire_line`).
- `frames.rs`: appended `StartAssistant`, `StopAssistant`, `AssistantSendText`,
  `AssistantConfirmReply`, `SetAssistantSettings`, `AcceptAssistantDisclosure` to the end of
  `ClientBody`; appended `AssistantStatus`, `AssistantTranscript`, `AssistantConfirmRequest`,
  `AssistantDraw` to the end of `DaemonBody`. No existing variant moved.
- `conversation/system.rs`: `AppSnapshot` gained `#[serde(default)] assistant` and
  `#[serde(default)] assistant_settings` (struct + `Default` impl).
- `tests/phase1.rs`: `sample_snapshot` fills the new fields; round-trip tests for every new
  variant; an append-only index test; a snapshot decode test.
- `session/app_ops.rs`: the snapshot literal fills the new fields.

### Verification
| Command | Exit |
|---|---|
| `cargo fmt --check` | 0 |
| `cargo clippy --workspace --all-targets -- -D warnings` | 0 |
| `bash scripts/check-core-purity.sh` | 0 |
| `cargo test --workspace` | 1202 passed, 1 failed (same sandbox-only `shell_host` zombie case as Phase 0) |

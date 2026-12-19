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

## Phase 2 — Assistant actor, capture, grounder & streaming planner

Status: **PASS**

### Implemented
- `pilot/ui_tree.rs`: `UiElement.password` parsed from `password="true"` (default false) + test.
- `assistant/frame_ring.rs`: `ScreenFrame`, `FrameRing` (cap 8, `Mutex` + `Notify`),
  `compute_thumb_96x60` (pure CPU, called from `spawn_blocking`), `push_with_thumb`
  (change / heartbeat / activity-change keep rules), privacy hold with generation bump,
  `newest`, `newest_if_fresh`, `wait_first`, `wait_after`. 10 tests.
- `assistant/capture.rs`: authenticated loopback `screencap -p | nc` pull
  (one-shot hex token, constant-time compare, 8 MiB cap, 10s timeouts), PNG→JPEG
  downscale to 1280px/q75, capture guard for overlay hiding, Shizuku screenshot
  fallback, `push_external_frame` for MediaProjection, and the 1.0s/500ms-burst loop
  that stands down while external frames are fresh. 5 tests.
- `assistant/grounder.rs`: `ui_element_to_node`, `Grounder` that drops every ref on an
  activity change, fuzzy matching with stopwords/role hints/ordinals, and
  `verify_element_unchanged` (±16px, same role and label). 7 tests.
- `assistant/planner.rs`: 3/6/10 turn caps by mode with a 120s wall clock, streaming
  line dispatch while the model is still talking, Guide-mode refusal of acting lines,
  Dry-Run planning, safety assessment with confirm pause, denial latch, `done`
  rejection when the screen did not change, repeat-action streak stop, and cancel
  support. 10 tests with a mock device and a mock streaming model.
- `session/assistant_ops.rs`: `AssistantActor` (settings, status, cancel handle,
  pending confirmation, denial latch), disclosure gate, JSON persistence under
  `app_meta["assistant_settings"]`, and fail-closed stop/answer semantics. 5 tests.
- `session/assistant_handlers.rs`: all six client commands wired into the session
  dispatch; settings load on cold start; `apply_user_stop` now also stops the
  assistant, so every Stop button ends the run.

### Notes
- The session keeps only the cancel handle; the planner task is spawned separately
  and the live device/model adapters land in Phase 3.
- Clippy here is stricter than upstream (it flags `impl Default` that could be
  derived and `assert_eq!` on bools), so both were fixed rather than suppressed.

### Verification
| Command | Exit |
|---|---|
| `cargo fmt --check` | 0 |
| `cargo clippy --workspace --all-targets -- -D warnings` | 0 |
| `bash scripts/check-core-purity.sh` | 0 (passed) |
| `cargo test -p mesa-runtime --lib` | 0 (1001 passed) |
| `cargo test -p mesa-proto` | 0 (82 passed) |
| `cargo test -p mesa-core --lib` | 0 |

## Phase 3 - Live duplex voice/vision & service audio

Status: **PASS**

### Dependencies
- Added to `crates/mesa-runtime`: `tokio-tungstenite` (`connect`, `rustls-tls-webpki-roots`),
  `futures-util` (`sink`, `std`), `rustls` (`ring`, `std`, `tls12`).
- Version note: the prompt asked for `tokio-tungstenite 0.26`; the registry in this
  environment resolves `0.30`, so 0.30 is used. Only webpki roots are enabled -
  `cargo tree` shows no `native-tls` or `openssl` in the tree, and `deny.toml` bans
  multiple versions, so no duplicate TLS stack was introduced.
- `rustls` has no compiled-in provider, so `MesaDaemon::start` installs `ring` once.

### 3A. `assistant/live/`
- `traits.rs`: `LiveEvent` (all 11 variants), the `LiveBackend` trait, `resample_pcm16_mono`,
  `is_voiced_pcm16`, `silence_16k`, `base64_encode`/`base64_decode` and a bounded `Outbox`.
- `tools.rs`: the six tool schemas (`act`, `find`, `check`, `say`, `draw`, `task`) and
  `LIVE_SYSTEM_PROMPT`, which states the secret, confirmation and stop rules.
- `socket.rs`: supervised WebSocket reader/writer tasks plus the `ready` gate.
  Non-`wss://` endpoints are refused before any connection is attempted.
- `gemini_duplex.rs`: `store: false`, `thinking_level: "low"` (never `"minimal"`),
  16 kHz input stream, 100 ms silence keepalive, 1 FPS video budget, and reconnect
  handling that clears `ready` BEFORE touching the socket and only re-sets it on
  `interaction.created`/`connected`.
- `gemini_live.rs`: `BidiGenerateContent` with the key redacted from every loggable
  string, `interrupted` dropping trailing text from the same message, tool-call
  cancellation, and resumption/goAway tracking.
- `openai_realtime.rs`: `server_vad`, 16k->24k resampling, 0.5 FPS, crop preference,
  and an image tracker that retires crops before the base frame they came from.
- `agent.rs`: audio/frame/event pumps, `spawn_blocking` reserved for CPU work, one
  monotonic clock, spoken-stop enforcement on every backend, barge-in flushing,
  bounded `call_id` de-duplication and a denial latch.

### 3B. Service-owned audio
- `AndroidManifest.xml`: `FOREGROUND_SERVICE_MICROPHONE` and
  `FOREGROUND_SERVICE_MEDIA_PROJECTION`; service type `specialUse|microphone|mediaProjection`.
- `AssistantAudioShim.kt` (owned by `MesaService`): `VOICE_COMMUNICATION` 16 kHz capture with
  AEC when available, a bounded 24 kHz playback queue, `flushPlayback()` and `stopAll()`.
- `MesaNative.kt` + `jni_host.rs`: `nativeAssistantAudioIn` (64 KiB cap),
  `nativeAssistantFrame` (4 MiB cap) and `nativeAssistantConfirm`, all with
  `catch_unwind` and pending exceptions cleared.
- `MesaService`: `assistant_audio_start` only promotes the FGS to MICROPHONE when
  RECORD_AUDIO is granted, `assistant_audio_stop` demotes it, and `onDestroy` stops audio.

### Verification
| Command | Exit |
|---|---|
| `cargo fmt --check` | 0 |
| `cargo clippy --workspace --all-targets -- -D warnings` | 0 |
| `bash scripts/check-core-purity.sh` | 0 |
| `cargo test -p mesa-runtime --lib` | 0 (1044 passed) |
| `bash scripts/check-jni-symbols.sh` | not runnable (no `llvm-nm`; host `.so` is aarch64) |

JNI parity verified at source level: 21 `external fun` declarations in `MesaNative.kt`
and 21 `Java_com_thamir_mesa_MesaNative_*` exports in Rust, with none left over on
either side.

## Phase 4 - Two-layer overlay, MediaProjection, QS tile & mesa-ui

Status: **PASS**

### 4A. Overlays (thin Kotlin renderers)
- `AssistantDrawOverlay.kt`: non-touchable full-screen layer, parses the flat
  `id kind x y w h x2 y2 r step color keep text` lines, draws box/circle/arrow
  (quadratic curve + arrowhead)/step badge/label/card/answer/erase/clear, fades after
  5 s (15 s for answers) unless `keep=1`, and hides during capture.
- `AssistantDockOverlay.kt`: draggable pill with a pulsing dot, status line, mode badge,
  mic toggle, Stop, and an inline confirmation card with Deny/Approve and a countdown
  bar. It suppresses `PilotOverlay` while up, and `pilot_clear` clears it.

### 4B. MediaProjection
- `ScreenCaptureShim.kt` follows the required order: fresh consent Intent per session,
  FGS promotion before `getMediaProjection`, `registerCallback` before
  `createVirtualDisplay`, `rowStride`-aware scaling to 1280 px at q75 and <= 2 FPS on
  a `HandlerThread`, with `Image.close()` in `finally`. A declined dialog reports to
  Rust and falls back to Shizuku capture.
- `MainActivity` launches the consent dialog through `StartActivityForResult` and
  promotes the service only on `RESULT_OK`.

### 4C. Quick Settings tile
- `AssistantTileService.kt` (registered with `BIND_QUICK_SETTINGS_TILE`): toggles the
  assistant when Mesa is running, otherwise opens `MainActivity` with
  `EXTRA_OPEN_ASSISTANT`.

### 4D. mesa-ui
- `model/assistant.rs`: `AssistantUiState` with a 50-entry transcript cap, status/settings
  from snapshots, confirm clearing on stop, the disclosure gate and the control cycles.
- `ui/sheets/assistant_sheet.rs`: the disclosure gate naming every provider that can
  receive frames or audio, the mode/backend/capture/spoken/confirm controls, Start/Stop,
  the live status badge, the confirmation card and recent transcript; mounted as
  `Overlay::Assistant` with one row in the Menu home.

### Final gate matrix
| Command | Exit |
|---|---|
| `cargo fmt --check` | 0 |
| `cargo clippy --workspace --all-targets -- -D warnings` | 0 |
| `bash scripts/check-core-purity.sh` | 0 |
| `cargo test --workspace` | 1286 passed, 1 failed (sandbox-only `shell_host`) |
| `cargo test -p mesa-ui --bins` | 0 (113 passed) |
| `node --test crates/mesa-ui/tests/js/clipboard.test.js` | 0 |
| `bash scripts/check-jni-symbols.sh` | not runnable (no `llvm-nm`) |
| `bash scripts/check-16kb.sh` | not runnable (needs a built APK) |
| `:app:assembleProdRelease` | skipped: no JDK or Android SDK in this environment |

The single failure is `teardown_kills_nested_jobs_and_reaps_the_leader`, which fails
in this sandbox because there is no init process to reap zombies, so a killed group
leader stays `<defunct>` and the group probe never sees ESRCH. Its own assertions
(0 survivors, >= 1 signalled, < 1500 ms) hold, and it is unrelated to the assistant.

## Phase 5 - Handoff close-out (capture lifecycle, grounding fallback, LiveAgent)

### Item 1 - Shizuku capture loop owned by the assistant run
- `assistant/capture.rs`: `spawn_shizuku_capture_loop` now takes a `CancellationToken`
  and exits the moment it fires, so no `screencap` can outlive a Stop. The
  MediaProjection freshness stamp and the post-action burst are process-wide
  atomics (`LAST_EXTERNAL_MS` / `LAST_ACTION_MS`, `note_external_frame`,
  `external_frame_age`, `note_assistant_action`) instead of a per-call `Instant`,
  so any caller can feed them; idle poll 1.0 s, burst poll 500 ms for 2 s.
- `assistant/mod.rs`: `push_projection_frame` stamps `note_external_frame`.
- `session/assistant_ops.rs`: `AssistantActor.capture_cancel`; `stop()` cancels and
  drops it on every Stop path (Stop button, spoken stop, user stop, completion/error).
- `session/assistant_handlers.rs`: `Session::start_capture_loop` cancels any stale
  loop, then spawns a fresh one when `capture_source` polls Shizuku and Shizuku is
  connected; called from `start_assistant` after the disclosure gate.
- `mesa-proto`: `AssistantCaptureSource::captures_shizuku`.
- Tests: `capture_loop_fills_the_ring_and_stops_on_cancel` (ring fills from a fake
  runner, and no further runner calls after cancel),
  `fresh_external_frames_suppress_shizuku_polling`, and
  `stopping_the_run_cancels_the_capture_loop`.

Gates: `cargo fmt --check` 0, `cargo clippy --workspace --all-targets -- -D warnings` 0,
`bash scripts/check-core-purity.sh` 0, `cargo test --workspace` green except the two
pre-existing sandbox flakes (see below).

Known sandbox failures (reproduce on a clean tree, unrelated to the assistant):
`shell_host::teardown_kills_nested_jobs_and_reaps_the_leader` (no init to reap zombies)
and `stress_suite::run_command_cancel_latency_no_survivors` (cancel-latency timing).

### Item 2 - GroundingClient vision/text fallback
- New `assistant/grounding.rs`: `GroundingClient` trait with
  `choose_element` (tier 2, text only) and `locate_in_frame` (tier 3, one frame),
  plus `ProviderGroundingClient`, built from an already routed
  `GenerationRequest` via `from_request` (reuses the planner's adapter +
  `pump_sse`, no new HTTP stack). Calls share the run's `CancellationToken`,
  are bounded by a 15 s timeout, strip code fences, and answer `"none"` /
  `"not found"` / off-grid points as `Ok(None)` instead of an error.
- `assistant/grounder.rs`: `Grounder` holds `Option<Arc<dyn GroundingClient>>`
  (`set_grounding` / `has_grounding`) and gains
  `resolve_target(target, frame, cancel)`: tier 1 fuzzy, tier 2 choice, tier 3
  vision (Norm1000 -> pixels, snapped to the nearest element center). Provider
  errors and cancellation degrade to a miss, never fail a run.
- `session/assistant_ops.rs`: `AssistantActor.grounder`; the session attaches
  the client in `planner_model()` when a provider key is configured.
- Tests: tier-1 hit makes 0 model calls; tier-2 hit returns the element center
  with no image; tier-3 runs after two misses and maps Norm1000 to the nearest
  element; `"not found"` is a clean miss; a cancelled token returns in < 1 s;
  no client means fuzzy-only. Parser unit tests cover `#N`/`none`/out-of-range
  and fenced `tap X Y`/`not found`/off-grid answers.

Gates: `cargo fmt --check` 0, `cargo clippy --workspace --all-targets -- -D warnings` 0,
`bash scripts/check-core-purity.sh` 0 (passed), `cargo test -p mesa-runtime --lib assistant::`
94 passed / 0 failed.

### Item 3 - LiveAgent constructed and wired by the session
- `assistant/live/factory.rs`: `requirement(kind)` (key name + vendor),
  `check(kind, settings, has_key)` refusing with `MissingKey` /
  `Undisclosed` *before* any mic or capture work, and `backend(kind, key)`
  building `GeminiLive` / `GeminiDuplex` / `OpenAiRealtime`. Refusal text is
  non-secret: "No key for Gemini. Add it in Providers & Models.".
- `assistant/live/traits.rs`: `impl LiveBackend for Box<dyn LiveBackend>` so a
  factory-built backend can be handed to the generic `LiveSession::spawn`.
- `assistant/live/runner.rs`: `SessionLiveTools` (the `LiveTools` surface).
  `act` grounds, runs `assess_command`, asks for a Confirmation when the gate
  says so, then injects inside `pilot.begin_call()` raced against stop;
  `find` runs `Grounder::resolve_target` (tiers 1-3); `check` lists the screen.
  `LiveSinkEvent` maps backend events onto session actions.
- `assistant/live/session.rs`: `LiveSession` owns the agent plus bounded
  audio (8) / frame (2) / action (32) channels; `feed_audio` drops instead of
  blocking, and `close()` cancels both tokens.
- `session/assistant_ops.rs`: `AssistantActor.live`; `stop()` closes it.
- `session/assistant_handlers.rs`: `start_live` connects the backend first and
  only then emits `assistant_audio_start`, starts capture and spawns the agent;
  `on_assistant_audio` feeds the live session (dropping when inactive) or the
  planner queue; `on_assistant_frame` feeds it frames too; `pump_live_actions`
  (session tick) routes audio out / flush / transcripts to the host and treats
  a spoken stop or a closed backend as a Stop; `stop_assistant` emits
  `assistant_audio_stop`, clears the overlay and dismisses the confirm card.
- Tests: live start without a key is refused (no `assistant_audio_start`, no
  capture, no session, error names the vendor); live start without disclosure
  is refused; Stop cancels capture and clears the overlay; factory unit tests
  for planner/no-key/undisclosed/backend construction.

Final gate matrix (all from this branch, at HEAD):
- `cargo fmt --check` - pass
- `cargo clippy --workspace --all-targets -- -D warnings` - pass
- `bash scripts/check-core-purity.sh` - pass
- `cargo test --workspace` - `mesa-runtime` lib 1072 passed / 0 failed;
  `mesa-core`/`mesa-proto`/`mesa-ui` all pass; integration suites pass except
  the two known sandbox flakes below
- `cargo test -p mesa-ui --bins` - 113 passed / 0 failed
- `node --test crates/mesa-ui/tests/js/clipboard.test.js` - 8 passed / 0 failed
- `bash scripts/check-jni-symbols.sh` - cannot run here (needs the built
  `libmesa_core.so`; no NDK build in this sandbox)
- `bash scripts/check-16kb.sh` - cannot run here (inspects a built APK)

All three handoff items are closed. Commits: `803257c` (capture lifecycle),
`81c127c` (capture starts only after provider validation), `6b57c9a`
(GroundingClient), `7dab197` (LiveAgent wiring).

### Close-out of the remaining handoff sub-items
- Capture loop also ends on a pilot user stop: it watches `pilot.stop_epoch()`
  in addition to its own token, with `a_user_stop_also_ends_the_capture_loop`
  proving no further `screencap` reaches the runner.
- Burst polling is live: `note_assistant_action()` is called after every
  injected live action, so capture polls at 500 ms for 2 s afterwards.
- Live grounding: `start_live` attaches the same tier 2/3 `GroundingClient`
  the planner uses (extracted into `grounding_client()`), so a spoken request
  gets the fallback too.
- Mock-HTTP tests for the real request/SSE path: a loopback server answers an
  OpenAI-style stream and `choose_element` parses `#2`; a silent server proves
  a cancelled call returns instead of hanging.
- `draw` is real: `parse_draw_line` -> secret guard -> per-run `DrawBudget`
  -> overlay item on the session channel, painted by `pump_live_actions`.
- `task` delegates to the real planner (`run_planner`) with the session's
  model, device and stop token, and returns what it said.
- Spoken replies honour `spoken_replies` (a duplex voice backend always
  speaks).
- Integration tests at the live-session level with a mock `LiveBackend` and
  recording tools: mic audio reaches the backend, `AudioOut`/`TranscriptIn`
  come back as actions, a `ToolCall` runs through the tools and answers the
  model, and `close()` refuses further audio and cancels the shared token.

Final gates after the close-out: fmt, clippy (`-D warnings`) and core purity
clean; `mesa-runtime` lib 1078 passed; core/proto/ui 68+2+25+6+30+8+31+27
passed; `daemon_flow` 5, `app_flow` 8, `gen_flow`/`fake_claude_permissions` 3+3,
`shell_flow` 7, `mesa-ui --bins` 113, node clipboard 8 passed. The only
failures remain the two sandbox flakes noted above.

# Mesa Skydive & Local Engine Overhaul — Master Plan

> **Purpose:** Single, coherent source of truth for any AI or engineer executing Mesa's performance and Assistant redesign. Covers all 12 agreed upgrades across **6 independent, CI-shippable milestones**.

## Milestone Status

| Milestone | Scope | Status |
| --- | --- | --- |
| **M1** | Supercharged local LLM engine (`libmesa_compute.so`, OpenCL binary cache, KleidiAI, preemption, KV cache cap, `posix_fadvise`, optional speculative draft model) | Complete (7/7 CI green) |
| **M2** | Delete `instant.rs`, pre-warmed Nemotron CPU voice, early-start while speaking, live barge-in, Claude CLI Act-mode fix & warm `stream-json` session | Complete (7/7 CI green) |
| **M3** | Persistent Shizuku `app_process` helper (`mesa-driver`): ~13 ms UI tree, <5 ms input, Unicode text, live change-gated frames, zero fixed sleeps, Intents/Shortcuts/`AppFunctions` | Complete (7/7 CI green) |
| **M4** | Remove cold SmolVLM sidecar, ~512px Set-of-Mark + zoom crop, Show Numbers overlay, pipelined multi-actions, 13 ms UI-diff done check | Complete |
| **M5** | Invisible background `VirtualDisplay` ("AI Phone" mode) with driver lifecycle & display-targeted routing | Complete |
| **M6** | Self-learning action memory (`DeltaReplay` / `MOBIMEM` transition graph, Schema V22) | Complete |

---

## Core Invariants (Non-Negotiable for Every Milestone)

Every AI implementing any milestone **must** respect [`AGENTS.md`](../AGENTS.md) and [`ARCHITECTURE.md`](../ARCHITECTURE.md):

1. **Phone-first CI only:** Never run `cargo`, `rustc`, `rustfmt`, `dx`, `gradle`, or `cmake` locally. All compilation, lints, tests, NDK builds, and APK packaging run in GitHub Actions (`.github/workflows/ci.yml`).
2. **Crate boundaries:**
   - `mesa-core`: **pure sync Rust** (zero `tokio`, `reqwest`, `jni`, `nix`, `dioxus`, `mesa-runtime`). Put state machines, spatial tree logic, UI-diff checks, intent builders, SoM box math, and SQLite schemas here.
   - `mesa-proto`: typed control frames & settings only.
   - `mesa-runtime`: async orchestration, `LocalLlmService`, `PilotService`, Shizuku `app_process` bridge, speech pre-warm/barge-in, JPEG annotation, planner, and replay runtime.
   - `mesa-ui`: WASM UI only (never depends on `mesa-core`).
   - **Android / Kotlin / DEX:** thin OS primitives only—no HTTP clients, no parsers, no AI/business logic.
3. **Safety & privacy:** Every tap, intent, `VirtualDisplay` action, and replayed trajectory **must** pass through `mesa_core::pilot_safety` and Mesa's confirmation gate for risky actions. Never store raw secrets in SQLite/logs/UI.
4. **APK constraints:** Single production `arm64-v8a` APK (`mesa-arm64.apk`), 16 KB ELF page alignment (`scripts/check-16kb.sh`), zero bundled `.gguf` or speech packs. Current SQLite `SCHEMA_VERSION = 22`.

---

## Architecture Overview (Before → After)

```mermaid
flowchart LR
    V["Pre-warmed Nemotron CPU<br/>(0 ms start + early partial trigger<br/>+ live barge-in)"] --> P
    D["Persistent Shizuku app_process DEX<br/>(13 ms UI tree, <5 ms tap, 5 ms Unicode text,<br/>live change-gated frames, Intents, VirtualDisplay)"] --> G
    G["Grounding Layer<br/>(13 ms spatial tree + 512px Set-of-Mark<br/>+ zoom crop + Show Numbers overlay)"] --> M
    M["DeltaReplay Memory<br/>(zero-LLM verified step replay<br/>with parameter swap)"] --> P
    P["Planner<br/>(Direct Vision API / Supercharged llama.cpp /<br/>Warm stream-json CLI — NO instant.rs, NO SmolVLM)"] --> E["Line-by-Line Pipelined Executor<br/>+ 13 ms UI-diff Done Check"]
    E --> D
```

---

## Milestone Roadmap (All 12 Features Mapped)

### Milestone 1 — Supercharged Local LLM Engine (`libmesa_compute.so`)
**Goal:** Turn 5–25s cold loads and 70s generations into ~1–2s loads and full Snapdragon 8 Elite hardware speed, with zero cross-chat blocking.

- **1.1 Build & Kernel Acceleration** (`native/compute/CMakeLists.txt`, `native/compute/opencl.h`, `native/compute/opencl_cache.h`, `scripts/build-compute.sh`):
  - Enable **`GGML_CPU_KLEIDIAI=ON`** and target **`armv8.2-a+fp16+dotprod+i8mm`** instead of baseline `armv8-a`.
  - Keep OpenCL (`GGML_OPENCL=ON`) with an explicit on-disk `.clbin` binary cache keyed by SHA-256 of `(device_signature, compile_opts, kernel_src)` under `MESA_CL_CACHE_DIR` (keeping `.env_clear()` for secret isolation while passing `MESA_CL_CACHE_DIR`, `TMPDIR`, `HOME`, and `XDG_CACHE_HOME` explicitly).
  - Auto-evict stale `.clbin` files on driver/version change; keep `clGetProgramInfo` lookup optional so driver detection never breaks.
  - Pass `--no-warmup` on CPU-only loads (keeping GPU warmup so broken vendor drivers fail during startup and fall back cleanly to CPU); default Flash Attention (`-fa on`) + Q8 KV cache (`-ctk q8_0 -ctv q8_0`).
  - *Future spike:* Evaluate upstream `GGML_HEXAGON=ON` (FastRPC HTP NPU) once SDK licensing/artifacts are verified; keep KleidiAI + cached OpenCL as the guaranteed baseline.
- **1.2 Worker Lifecycle & Preemption** (`crates/mesa-runtime/src/local_llm/native.rs`, `crates/mesa-runtime/src/session/gen_ops.rs`, `crates/mesa-runtime/src/session/local_llm_ops.rs`):
  - Starting a new local chat turn or tapping Start cancels/preempts an active background local generation immediately instead of hanging behind `LocalLlmService::worker`'s mutex.
  - Keep `preempt: false` on `prewarm()` and unattended Orchestrator/Table runs so they never cancel active work or each other.
  - Keep local Chat thinking control explicit (`chat_template_kwargs: {"enable_thinking": false}` when `ThinkingLevel::Off`).
- **1.3 Prompt KV Cache, Anti-Eviction & Speculative Decoding** (`crates/mesa-runtime/src/local_llm/native.rs`, `crates/mesa-runtime/src/local_llm/mod.rs`, `crates/mesa-ui/src/ui/menu/local_llm_card.rs`):
  - **Bounded Prompt KV Cache:** Pass `-cram 512` to bound `server_prompt_cache` RAM to 512 MiB on Android instead of the 8192 MiB default while preserving multi-prompt KV caching.
  - **Anti-Eviction (`mzCache` insight):** Advise active model and draft pages (`posix_fadvise(..., POSIX_FADV_WILLNEED)`) on app foreground resume to reduce Android's silent re-paging stalls.
  - **Optional Speculative Decoding:** Support an optional tiny draft model (`--model-draft`, `-ngld`) in Local Models → Tuning with graceful fallback if the draft fails to load or has an incompatible tokenizer.

**Done criteria (M1):**
- Cold load drops dramatically; switching models cancels any prior turn quickly; `libmesa_compute.so` passes 16 KB alignment & all 7 CI lanes; warm TTFT benefits from prompt KV reuse.

---

### Milestone 2 — Clean Slate, Instant Voice Startup, Early-Start & Barge-In
**Goal:** Zero hardcoded command crutches, ~0 ms Assistant voice startup, thinking starts while you speak, and Claude Act mode actually acts.

- **2.1 Delete Hardcoded Common Commands:**
  - Remove `crates/mesa-core/src/assistant/instant.rs` and all `instant_command` / `youtube_follow_up` call sites and tests.
- **2.2 Pre-Warmed Nemotron CPU Voice (Zero NPU Stall)** (`native/speech/main.cpp`, `crates/mesa-runtime/src/assistant/speech.rs`):
  - Default Nemotron 0.6B to **CPU** unless a device benchmark explicitly beats CPU; tune `num_threads` (auto-scale to performance cores instead of hardcoded `3`).
  - **Silent background pre-warm** of the `:speech` worker when Mesa opens (with idle/memory-pressure awareness) so tapping Assistant has **~0 ms** voice startup.
- **2.3 Start Thinking Before Finishing Speaking & Live Barge-In** (`crates/mesa-runtime/src/assistant/speech.rs`, `crates/mesa-runtime/src/assistant/planner.rs`):
  - On first voiced audio frame, immediately snapshot screen/UI state + warm HTTP/API connection in parallel while the user is still talking.
  - Speculatively start planner streaming once a live partial stabilizes past a short pause (~250–300 ms); cancel and re-stream cleanly if more speech arrives.
  - Keep Nemotron listening during execution: new user speech ("no, the one above it", "wait, stop") immediately cancels in-flight planning/actions and pivots mid-flight without resetting the session.
- **2.4 Fix Claude CLI Act Mode & Keep CLI Warm** (`crates/mesa-runtime/src/assistant/model.rs`, `crates/mesa-runtime/src/harness/run.rs`):
  - Stop passing `--permission-mode plan` / `plan_mode: true` for Assistant Act turns (disable CLI filesystem/bash tools cleanly without activating Claude Code's Plan Mode refusal).
  - Reuse one persistent warm `--input-format stream-json --output-format stream-json` CLI process across turns within an Assistant run (no PRoot+Node+Claude cold boot per turn, no redundant `--version` probe).

**Done criteria (M2):**
- `instant.rs` gone; Assistant opens ready to hear instantly on CPU Nemotron; Claude CLI acts in Act mode; speaking mid-action steers immediately.

---

### Milestone 3 — Persistent Shizuku `app_process` Helper (13 ms UI Tree, <5 ms Input, Live Frames, Intents)
**Goal:** Replace slow `uiautomator dump` (1.5–6s) and shell `input` with a tiny persistent Android framework helper launched once via Shizuku `app_process`.

- **3.1 Persistent DEX Helper (`mesa-driver`)** (new small Java/DEX module built in CI, launched once by `crates/mesa-runtime/src/pilot/` over Shizuku):
  - Keeps one warm `UiAutomation` connection (`FLAG_DONT_SUPPRESS_ACCESSIBILITY_SERVICES`, calling `clearCache()` with Android 12+ reflection fallback before every read) → **~13 ms live UI tree** JSON over length-framed stdio/Unix socket.
  - Direct touch/swipe/key injection via `InputManager.injectInputEvent()` → **<5 ms**.
  - Falls back cleanly to existing `rish` commands if `app_process` is unavailable.
- **3.2 Always-On Change-Gated Frame Stream & Zero Fixed Sleeps** (`crates/mesa-runtime/src/assistant/capture.rs`, `crates/mesa-runtime/src/assistant/frame_ring.rs`, `crates/mesa-runtime/src/assistant/planner.rs`):
  - Continuous downscaled frame stream (`SurfaceControl` / `MediaProjection` / `ImageReader`) gated by visual delta + UI tree hash—dropping redundant animated-banner frames while keeping the latest changed screen hot in RAM (**0 ms capture wait**).
  - Replace blind `800 ms` `SETTLE_TIMEOUT` with real settle detection (frame quiet + `AccessibilityEvent` window-content settle, bounded by a short safety cap).
- **3.3 Instant Full-Unicode Text Injection:**
  - Inside `mesa-driver`, inject text via `AccessibilityNodeInfo.ACTION_SET_TEXT` on the focused node (or silent `ClipboardManager` paste + restore) → **~5 ms** for English, **Kurdish**, **Arabic**, symbols, and code.
- **3.4 Android Intents, Deep Links, Shortcuts & Android 16/17 `AppFunctions`** (`crates/mesa-core/src/assistant/`, `mesa-driver`):
  - Add a first-class `intent` / `shortcut` planner action (settings pages, `ACTION_VIEW` deep links, `ShortcutManager` app shortcuts) gated by `pilot_safety` so 5-tap navigation collapses into **one ~50 ms jump**.
  - Expose discovery/execution hook for **Android 16/17 `AppFunctions`** where supported by installed apps.

**Done criteria (M3):**
- UI tree reads complete in <50 ms (target ~13 ms); taps <10 ms; Kurdish/Arabic text enters cleanly in one shot; animations advance immediately upon settle without 800 ms blind sleeps.

---

### Milestone 4 — Skydive Vision, Set-of-Mark, Pipelined Multi-Actions & Fast Done Check
**Goal:** Eliminate the broken 15s cold SmolVLM sidecar forever, achieve near-100% tap accuracy on icons/tabs, and cut multi-turn LLM round-trips in half.

- **4.1 Remove Mandatory Cold SmolVLM Sidecar** (`crates/mesa-runtime/src/session/assistant_handlers.rs`, `crates/mesa-runtime/src/assistant/screen.rs`):
  - Delete per-run `LocalLlmService::new()` sidecar spawning and the 15s blocking `observe` stall.
  - Surface real errors transparently whenever an explicit local VLM fails instead of silently discarding them.
- **4.2 Rich 13 ms Spatial UI Tree + Adaptive ~512px Set-of-Mark + Zoom Crop** (`crates/mesa-core/src/assistant/grounding.rs`, `crates/mesa-runtime/src/assistant/screen.rs`):
  - Enrich every clickable node with semantic role, state (`selected`, `checked`, `focused`), and spatial tag (`bottom-bar 3/4`, `top-right`, etc.).
  - Render crisp numbered Set-of-Mark boxes (`#1`, `#2`, …) in pure Rust (~10 ms) onto a compact **~512px** JPEG sent directly to Direct API vision models (or an upgraded warm local VLM) so the model sees icons visually *and* taps exact IDs.
  - Support an on-demand `zoom <box_or_region>` crop at full resolution for small text/dense UIs (plus fast lightweight OCR fallback if a custom canvas/game returns an empty UI tree).
- **4.3 Optional Visible "Show Numbers" Overlay** (`android/app/src/main/java/com/thamir/mesa/PilotOverlay.kt`, `crates/mesa-ui/`):
  - Thin Android overlay renderer showing the live `#1, #2, …` tags on screen when toggled on ("Show numbers"), so the user can say *"tap 14"* directly.
- **4.4 Line-by-Line Pipelined Multi-Action Execution & Fast UI-Diff Done Check** (`crates/mesa-runtime/src/assistant/planner.rs`):
  - Stream compact single-line commands (`tap #4`, `type "cats"`, `key ENTER`) and execute each command immediately upon newline while checking the live 13 ms UI tree hash between lines—aborting remaining queued lines immediately if an unexpected screen change happens.
  - After an action completes, evaluate a **13 ms UI-tree diff** (e.g., target package became foreground, expected toggle flipped, dialog closed, or `done` already emitted) to terminate single-step goals immediately instead of burning a second full LLM verification turn.

**Done criteria (M4):**
- Zero 15s vision stalls; unlabeled bottom tabs and icons are tapped accurately via Set-of-Mark `#N`; single-step commands complete in 1 LLM call; multi-step same-screen forms run in 1 pipelined call.

---

### Milestone 5 — Invisible Background `VirtualDisplay` ("AI Phone" Mode)
**Goal:** Let Assistant and `mesa-pilot` run apps completely off-screen while you keep using Mesa (or any other app) undisturbed.

- **5.1 Off-Screen Virtual Display in `mesa-driver`** (Shizuku `app_process`):
  - Create logical background display via `DisplayManager.createVirtualDisplay()`.
  - Launch or migrate target tasks onto `displayId` (`IActivityTaskManager.moveTaskToDisplay()` / `ActivityOptions.setLaunchDisplayId()`).
  - Target `SurfaceControl.screenshot(displayId)` (with `ImageReader` fallback) and `InputManager.injectInputEvent(displayId)` strictly to that virtual display.
- **5.2 Watch / Takeover Mini-Preview & Mode Switch** (`crates/mesa-proto/`, `crates/mesa-ui/`, thin Android `SurfaceView` shim):
  - User-selectable toggle: **Foreground (Display 0)** for live Skydive co-piloting vs. **Background Display** for non-intrusive tasks and `mesa-pilot` app testing (no screen hijacking, no `return_to_mesa`).
  - Optional mini live-preview card inside Mesa with one-tap **Takeover** (forwards touches / moves task to Display 0) and **Stop** (tears down VirtualDisplay cleanly on cancel/crash).

**Done criteria (M5):**
- Agent opens, navigates, and captures another app off-screen while Mesa stays in foreground; teardown always releases the `VirtualDisplay` cleanly.

---

### Milestone 6 — Self-Learning Action Memory (`DeltaReplay` / `MOBIMEM`)
**Goal:** Mesa learns recurring workflows on *your* apps and replays verified navigation steps at zero-LLM speed with dynamic parameter substitution.

- **6.1 Schema V22 Transition Graph in `mesa-core`** (`crates/mesa-core/src/sqlite/migrate.rs`, `crates/mesa-core/src/assistant/memory.rs`):
  - Pure sync Rust SQLite tables (V22) storing anonymized UI transition edges: `(package, screen_signature, goal_template) → (action_template, target_signature, param_slots, success_count, last_used_ms)`. Never store passwords, OTPs, or sensitive screen text.
- **6.2 Step-Level Verified Replay + Parameter Swap** (`crates/mesa-runtime/src/assistant/`):
  - On a new request, match candidate workflow templates by intent + current app/screen.
  - At **every step**, verify the live 13 ms UI tree matches the recorded `target_signature` (role + label/position) before replaying; substitute new parameters (e.g., contact name, search query, message body).
  - **Fail-safe fallback:** Any screen mismatch immediately discards the stale edge and hands control back to the planner seamlessly. All risky/destructive edges still trigger Mesa's normal confirmation card.
  - User control in Settings: view/clear learned workflows or toggle Action Memory on/off.

**Done criteria (M6):**
- Repeating a multi-step task with different parameters skips redundant LLM turns safely, falls back cleanly when an app UI updates, and passes full `mesa-core` unit tests for matching, parameter swapping, and stale-edge discard.

---

## Verification Matrix (CI-Only)

Each milestone lands as its own focused PR/branch and must pass the full GitHub Actions matrix before starting the next milestone:
- `cargo fmt --all -- --check` and `cargo clippy --workspace --all-targets -- -D warnings`
- `cargo test --workspace` (unit tests for each new module in `mesa-core`, `mesa-proto`, `mesa-runtime`, `mesa-ui`)
- `scripts/check-core-purity.sh` (`mesa-core` zero async/FFI/HTTP deps)
- `cargo deny` (zero OpenSSL/native-TLS)
- `scripts/check-16kb.sh` and `scripts/check-apk-contents.sh` (16 KB ELF alignment, single `arm64-v8a` production APK)
- On-device verification checkpoint after each milestone on Snapdragon 8 Elite (measuring: local load time, warm TTFT/tok/s, Assistant voice startup, UI tree latency ms, end-to-end tap latency).

---

## Suggested Execution Order

1. Commit this plan to `docs/SKYDIVE_PLAN.md` and reference it from `AGENTS.md`.
2. **Execute M1** (Local LLM speed & preemption) → test on phone.
3. **Execute M2** (Delete `instant.rs`, Nemotron CPU pre-warm, early-start/barge-in, Claude Act fix) → test on phone.
4. **Execute M3** (Persistent Shizuku `app_process` 13 ms helper, live change-gated stream, Unicode text, Intents) → test on phone.
5. **Execute M4** (Kill SmolVLM sidecar, Set-of-Mark + zoom crop, Show Numbers overlay, pipelined actions + 13 ms Done check) → test on phone.
6. **Execute M5** (Background `VirtualDisplay`) → test on phone.
7. **Execute M6** (`DeltaReplay` learned action memory) → test on phone.

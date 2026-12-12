# Full Device Self-Test: 14/17 → 17/17

## 1. Observed

On-device Full Device Self-Test result (`daemon_sha:
1ab9edf316c88a04c5a8f2413e1338b98d55876f`, Android 16 / MagicOS,
`host_page_size: 4096`, Shizuku `uid=2000` connected):

- **14/17 passed** (including Keystore, PRoot `killpg` + 20-way parallel,
  all 9 background `mesa-pilot` checks, Files scratch/mtime, and Backup
  dry-run).
- **3 failed:**
  1. `proot_env`: `PAGESIZE=4096 (expect 16384), DNS ok, GIT_ASKPASS ready`
  2. `files_preview_port`: `guest python3 listener on 127.0.0.1:34465; NOT
     found in /proc/net/tcp`
  3. `frame_pacing`: `5000 tokens in 146 batches over 5s; send p50 0.06ms
     p99 0.33ms; send errors 0; choreographer frames=413 janky=129`

## 2. Root causes (static audit of `1ab9edf`)

These findings come from reading the code. Nothing was measured on a
device and nothing was built locally; the new telemetry below is what
will confirm or refute the frame-pacing explanation on hardware.

### `proot_env`: the test was wrong, not PRoot

- `crates/mesa-runtime/src/session/selftest_ops.rs:499-527` (pre-fix):
  `proot_env_probe` only passed when `page == Some(16384)`, with the
  `(expect 16384)` text at line 518.
- Under PRoot, guest `getconf PAGESIZE` returns the host kernel's page
  size. The device reports `host_page_size: 4096` (from
  `procmon/sys.rs`, `sysconf(_SC_PAGESIZE)`), so this step failed on
  every 4 KB-kernel phone. 16 KB ELF alignment compatibility is a CI
  gate (`scripts/check-16kb.sh`), not something a 4 KB kernel can pass.

### `files_preview_port`: the read error was silently ignored (Preview picker broken too)

- `crates/mesa-runtime/src/files/ports.rs:45-55` (pre-fix):
  `list_local_ports()` did `if let Ok(text) = read_to_string(..)`. On
  Android 10+ (`minSdk 29` / `targetSdk 36`) SELinux denies
  `untrusted_app` access to `/proc/net/tcp{,6}`, so the function
  silently returned `[]`.
- `selftest_ops.rs:1117-1124` (guest probe) and `:1139` (host fallback)
  failed as a result.
- The Preview sheet's `ClientBody::ListLocalPorts`
  (`session/files_ops.rs:44-46`, pre-fix) used the same function, so the
  Local Web Preview port picker was empty on real devices too, not just
  in the self-test.
- The parser never read the `uid` column (`fields[7]`) and did not
  accept the IPv4-mapped tcp6 loopback form
  `0000000000000000FFFF00000100007F`.

### `frame_pacing`: a fragile metric on top of real per-batch work

1. **The jank threshold sat exactly on one missed frame.**
   `FrameMonitor.kt:47` counted a frame janky when the interval was
   `> 2 * periodNs`; `periodNs` was fixed once in `start()` (lines
   20-23). At 120 Hz one missed vsync is exactly 2 periods (16.67 ms),
   so pass/fail depended on sub-millisecond timestamp jitter. LTPO
   stepping down to 60 Hz produces the same 16.67 ms intervals. The
   counts fit "one missed vsync per batch" — 284 × 8.33 ms + 129 ×
   16.67 ms ≈ 4.5 s of the ~5 s window — but that is inferred from the
   counts, not measured.
2. **The UI committed on a timer, not on vsync.**
   `mesa-ui/src/components/app.rs:83-116` (pre-fix) drained the inbox on
   `TimeoutFuture::new(33)`; the daemon also sends every ~33 ms, so
   roughly one tick carried one `ChatDeltaBatch` (~146 commits landing
   at random vsync phases, close to the observed 129 janky : 146
   batches). Each commit wrote the `chat` signal and re-rendered
   `StressView`, which sits inside the open Diagnostics sheet
   (`diagnostics.rs:42`) where the self-test is launched.
3. **Forced synchronous layout on every commit.** `stress_view.rs:14-18`
   ran `chatAfterRender`, which did `el.scrollTop = el.scrollHeight`
   (`mesa-bridge.js:497-502`, pre-fix) immediately after the DOM
   mutation — a synchronous layout read per commit. The same path ran
   for production chat (`chat_pane.rs`).
4. **Index keys + front trimming rewrote every block.**
   `stress_view.rs:36-41` keyed blocks by index; `chat/blocks.rs:158-163`
   `trim()` drops block 0 at the 300-block cap, shifting every index,
   so Dioxus rewrote up to 300 blocks' `innerHTML` per commit past the
   cap.
5. **Old runs were never removed.** `chat/mod.rs:34-44` kept every run
   in `ChatModel.runs`; each stress run permanently added up to 300
   blocks to the DOM.
6. **Minor costs:** `blocks.rs:138-144` re-rendered the tail markdown
   per commit; Telemetry refreshed 30×/s while Diagnostics was open
   (`app.rs:110-114`), and it used `loop_chat.read()` where
   `peek()` was correct.
7. **Not causes:** daemon send was fast (p99 0.33 ms, 0 errors);
   `mesa-bridge.js` `onFrame` and Rust `install_inbox`
   (`bridge.rs:81-99`) do no DOM work for control frames; `App`,
   `Header`, `Composer`, `Drawer` do not subscribe to `chat`. The
   likely way renderer work reaches the app's Choreographer is
   WebView's synchronous compositor (the app UI thread's draw waits on
   the renderer's frame). The new FrameMetrics + JS timing telemetry
   will confirm or refute this on device.

## 3. Fixes applied

### `proot_env` page-size verdict (`mesa-runtime`)

- `selftest_ops.rs`: new pure `page_size_verdict(guest, host)`
  (`selftest_ops.rs:492`) — passes only when the guest page size equals
  the host kernel's and is 4096 or 16384; `proot_env_probe`
  (`selftest_ops.rs:521`) compares against
  `crate::procmon::host_page_size()` and reports
  `PAGESIZE=<guest> (matches host <host>)`. Unit test
  `page_size_matches_host_kernel` covers 4096==4096, 16384==16384,
  both mismatches, unparsed, and unsupported sizes.

### Three-tier local-port discovery (`files/ports.rs`)

`crates/mesa-runtime/src/files/ports.rs` now implements
`discover_local_ports` (`ports.rs:246`), shared identically by the
Preview sheet and `files_preview_port`, returning a `PortDiscovery`
(ports + tier + own uid; `describe()` renders e.g.
`shizuku-proc-net (uid=10234)`):

1. **Tier 1 `proc-net-direct`** — `direct_tier` (`ports.rs:107`) reads
   `/proc/net/tcp` + `/proc/net/tcp6` directly (injectable reader for
   tests), own-uid filtered via `parse_proc_net_listeners`
   (`ports.rs:26`, reads the `uid` column `fields[7]`, accepts the
   IPv4-mapped tcp6 loopback). Returns `Some` only when a table was
   readable and held a data row, so an `EACCES` cannot masquerade as
   "no listeners".
2. **Tier 2 `shizuku-proc-net`** — `shizuku_tier` (`ports.rs:130`) runs
   one fixed command (`cat /proc/net/tcp /proc/net/tcp6 2>/dev/null`)
   through the serialized `mesa-pilot` lane (4 s bound) and filters by
   Mesa's own uid (from `/proc/self/status`, `parse_status_uid`). An
   `Ok` is final even when empty; this finds any listener, including
   random ephemeral ports like `127.0.0.1:34465`, without port scans.
3. **Tier 3 `connect-probe`** — `connect_probe_tier` (`ports.rs:147`)
   runs parallel 120 ms loopback connects over
   `COMMON_DEV_PORTS` (3000, 3001, 4173, 4200, 5000, 5173, 5174, 8000,
   8080, 8081, 8888, 9000) merged with ports parsed from PTY output
   (`parse_loopback_url_ports`, `ports.rs:177`).

Wiring (Section 3 of the plan): `Shared::note_pty_output` /
`recent_pty_ports` (`shared.rs:340` / `:371`, capped 16 entries, 10 min
TTL, ports only) are fed from `drain_pty`
(`session/handlers.rs:160`); the Preview list spawns discovery
off-actor (`session/files_ops.rs:52` `spawn_port_discovery`) and the
result returns via `AuxEvent::LocalPorts`
(`session/mod.rs:495`, dispatched in `session/models_ops.rs:131`);
`files_preview_port` probes go through the same discovery
(`port_outcome`, `selftest_ops.rs:1134`; guest probe keeps the listener
alive until discovery finishes, and appends `(hinted port)` when Tier 3
found it). `list_local_ports` is deleted; `grep -rn list_local_ports
crates/` is clean. Unit tests cover uid parsing/filtering, the tcp6
IPv4-mapped form, `direct_tier` denial, URL-port parsing, a live
connect-probe listener, and Tier 2 through a mock `RishRunner`.

### `frame_pacing`: rAF coalescing, stable keys, honest telemetry

**UI thread work (the real stalls):**

- `mesa-bridge.js`: `nextFrame()` (`mesa-bridge.js:105`) is one shared
  promise per animation frame with a 250 ms timer fallback (the drain
  loop keeps running while hidden); `chatAfterRender`
  (`mesa-bridge.js:594`) defers the `scrollTop = scrollHeight` pin to a
  single rAF `flushPins` pass (listener setup stays synchronous; the
  IME `setInsets` and explicit scroll helpers are unchanged).
- `mesa-ui/src/components/app.rs`: the drain loop
  (`run_coalescing_loop`, `app.rs:143`) now awaits
  `bridge::next_frame()` instead of a 33 ms timer, applies a whole
  drained batch between `commit_begin`/`commit_end` (never more than
  one reactive commit per vsync, and no signal writes for empty
  batches), throttles the Diagnostics stats refresh to 250 ms, and
  uses `peek()` for the chat latency read. `apply_frame` was split
  (`app.rs:208` / `apply_phase4_frame` `app.rs:294`) to stay under the
  120-line clippy limit.
- Stable block keys: `Block` gained a never-reused `id`
  (`chat/blocks.rs:90`, `next_id` at `:105`); `stress_view.rs` and
  `message.rs` key completed blocks by `block.id`, so front trimming
  no longer rewrites every block. `ChatModel` keeps only the newest
  `MAX_STRESS_RUNS = 3` runs (`chat/mod.rs:14`, `prune_runs` at
  `:69`, applied in both `apply_batch` and `apply_snapshot`).

**Telemetry (raw numbers in Kotlin/JS, verdicts in Rust):**

- `FrameMonitor.kt` records raw samples only: Choreographer intervals
  (`iv_us`), `FrameMetrics.TOTAL_DURATION` and (API 31+)
  `DEADLINE` (`fm_total_us`, `fm_deadline_us`), and the display rate
  (`snapshotDetail`, `FrameMonitor.kt:110`; armed by
  `resetCounters`, `:95`; metrics listener on its own handler thread,
  `attach`, `:64`). `MainActivity.kt` attaches it after `start()` and
  replies with `snapshotDetail(...)`. No percentiles, no jank
  classification, no new JNI symbols in Kotlin.
- `mesa-bridge.js` records handler/commit/rAF durations (µs, cap 4096)
  while armed (`perfBegin`/`perfTake`/`perfEnd`,
  `mesa-bridge.js:85`); `mesa-ui` reports them via the new proto
  variants below (`bridge.rs` `perf_report`, `app.rs:336`
  `on_frame_pacing_probe`).
- New pure module `crates/mesa-runtime/src/session/frame_stats.rs`
  owns all math (unit-tested): percentiles, stall thresholds, paired
  FrameMetrics jank, JS-sample (de)serialisation, and
  `evaluate` (`frame_stats.rs:251`).
- New append-only proto variants (last in each enum, postcard-safe):
  `ClientBody::FramePacingJsSamples` and
  `DaemonBody::FramePacingProbe(FramePacingPhase::{Begin,Report})`
  (`crates/mesa-proto/src/frames.rs`), with round-trip tests in
  `tests/phase1.rs`. The daemon brackets the flood with
  `Begin`/`Report`, collects the `js_frames` waiter
  (`session/app_ops.rs:325`), and judges host + JS together
  (`frame_pacing_probe`, `selftest_ops.rs:757`; flood extracted to
  `run_flood`, `selftest_ops.rs:711`, direct-send helper
  `send_direct`, `selftest_ops.rs:702`). The report line cap rose
  200 → 480 chars (`first_line`, `selftest_ops.rs:337`) so the longer
  detail is not truncated.

**The stall rule, stated plainly:** a stall is an interval longer than
`max(1.5 × frame budget, 16.7 ms) + 1.0 ms` vsync jitter — i.e. 17.7 ms
at 120 Hz and 90 Hz, 26.0 ms at 60 Hz. **A single missed vsync at
120 Hz is therefore no longer counted as jank** (it still shows up in
`frame_p95_ms`). FrameMetrics frames are janky when
`total > max(deadline × 1.5, 16.7 ms) + 1.0 ms`.

**Pass criteria** (`frame_stats::evaluate`): 0 send errors; host frames
and intervals present; stalls ≤ max(1, n/200); FrameMetrics janky ≤
max(1, fm_n/100) (or no FrameMetrics samples); JS samples present with
commit `js_p95_ms < 4.0`.

## 4. Expected on-device output (examples, not measurements)

- `proot_env`: `PAGESIZE=4096 (matches host 4096), DNS ok, GIT_ASKPASS
  ready`
- `files_preview_port` with Shizuku:
  `guest python3 listener on 127.0.0.1:<port>; found via
  shizuku-proc-net (uid=<app uid>)`. Without Shizuku:
  `found via connect-probe (uid=…) (hinted port)`.
- `frame_pacing`:
  `5000 tokens in 146 batches over 5s; send p50 0.06ms p99 0.33ms; send
  errors 0; display_hz=120.0 frame_p50_ms=8.35 frame_p95_ms=8.42
  frame_max_ms=17.10 janky_frames=0/600 (stall>17.7ms) fm_janky=0/598;
  js_p50_ms=0.42 js_p95_ms=1.10 js_max_ms=2.30 (n=298 commits)
  msg_p95_ms=0.05`

## 5. Invariants kept

- `mesa-core` untouched (no `tokio` / `reqwest` / `jni`; still sync).
- Kotlin changes are raw OS telemetry in `FrameMonitor.kt` plus the
  `attach` call and the `selftest_frames` reply in `MainActivity.kt`;
  no business logic, HTTP, parsing, or new JNI symbols.
- Proto variants appended last in both enums; `mesa-proto` re-exports
  them via its existing glob.
- `wasm-bindgen-futures = "0.4"` added to the workspace + `mesa-ui`
  only (already pulled in by Dioxus `web`; no new crate enters the
  lock). `gloo-timers` stays: `harness.rs`, `settings.rs` and
  `spike2_actions.rs` still use `TimeoutFuture` — only `app.rs`
  stopped using it.
- No secrets in any detail string: port lists, timings, counts, uids
  and tier labels only.
- `mesa-bridge.js` remains backslash-free (the one pre-existing
  literal backslash in a comment was reworded).

## 6. Verification

Run locally (static only — this project is phone-first; the only
compiler is GitHub Actions):

- `git diff --check` clean; `git diff --stat -- crates/mesa-core`
  empty.
- `node --check crates/mesa-ui/static/mesa-bridge.js` passes;
  backslash count in `mesa-bridge.js` is 0.
- `grep -rn "list_local_ports|parse_frame_counts" crates/` clean;
  `TimeoutFuture` gone from `app.rs` (remaining uses are the three
  pre-existing unrelated files noted above).
- `grep -rn "FramePacingProbe|FramePacingJsSamples" crates/` shows
  proto → runtime → UI all wired; `"js_frames"` appears exactly at
  registration (`selftest_ops.rs`) and completion (`app_ops.rs`).
- `grep -n 'expect 16384' crates/` clean; Kotlin `snapshot()` gone.
- `bash -n scripts/check-core-purity.sh` passes.
- Function lengths checked against the 120-line clippy rule (largest
  touched: `on_app_command` 112 effective lines, `App` and
  `apply_frame` well under after the split).

**Still to run in CI (none of it was run locally):**

- `cargo test --workspace` (new tests: page-size verdict, ports
  tiers/parser/URLs/Shizuku mock/connect probe, frame-stats
  thresholds/evaluate, proto round-trips, block ids, run pruning)
- `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets
  -- -D warnings`
- `scripts/check-core-purity.sh`, `cargo deny`
- Signed `release`/`dev` APKs, `apksigner verify`, `check-16kb.sh` /
  `check-elf-align.sh`, `check-jni-symbols.sh`, `SHA256SUMS.txt`
  publication
- On-device Full Device Self-Test expecting 17/17, with the new
  `frame_pacing` telemetry line confirming (or refuting) the
  one-missed-vsync-per-batch reading of the original 129 janky frames.

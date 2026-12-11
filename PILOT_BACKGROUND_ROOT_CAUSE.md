# `mesa-pilot` Background Shizuku Timeouts — Root-Cause Report

Root-cause investigation for the on-device failure in which `mesa-pilot`
Shizuku calls worked while Mesa was in the foreground and every subsequent
call timed out the instant `launch_app` pushed Mesa into the background.
Device context (already verified by the user, therefore not a cause):
Android 16 / MagicOS with the Shizuku manager Shevery; both Mesa and
Shevery already had Battery Optimization **Not allowed** and manual App
Launch with Auto-launch / Secondary launch / Run in background all ON.

Method: static audit of `mesa-runtime` (`pilot/`, `session/`,
`provider/tool_loop.rs`), `mesa-ui` wiring, and the minimal `android/`
host (`MainActivity`, `MesaService`, `SessionKeeper`, manifest). Every
finding below cites the exact `file:line` in the tree *before* the fix.
All logic for the fix stays in Rust; Kotlin gains only the thin
`ForegroundService` / `PARTIAL_WAKE_LOCK` primitive noted in the plan.

## Findings (before fix)

### F1 — Main cause: every command cold-starts `app_process` and redoes the Binder handshake

- **Where:** `crates/mesa-runtime/src/pilot/rish.rs:75-85` (the generated
  `rish` script) and `crates/mesa-runtime/src/pilot/rish.rs:265-328`
  (`HostRishRunner::execute`). The manifest
  `android/app/src/main/AndroidManifest.xml:1-57` declares no Shizuku
  provider and no Shizuku receiver (its only receiver is
  `.UpdateStatusReceiver` at `:46`; the only service is `.MesaService`
  at `:48-55`).
- **Mechanism:** `rish_script` (`rish.rs:75-85`) is a one-shot script:
  `exec /system/bin/app_process -Djava.class.path="<dex>" /system/bin
  --nice-name=rish rikka.shizuku.shell.ShizukuShellLoader "$@"`
  (`rish.rs:82-83`). `execute()` (`rish.rs:272-288`) spawns a brand-new
  `/system/bin/sh <rish> -c <cmd>` child for *every* call, and all three
  entry points (`run_shell` / `run_shell_timeout` / `run_shell_stdin`,
  `rish.rs:331-355`) funnel into it. There is no long-lived child, no
  persistent `uid=2000` shell, and no sentinel framing anywhere in
  `crates/mesa-runtime/src/pilot/` (no `__MESA_DONE_<uuid>__` marker).
  `PilotService` holds only `Arc<dyn RishRunner>` plus a `Mutex<()>`
  (`crates/mesa-runtime/src/pilot/mod.rs:50-90`) — no cached process to
  reuse. Because the manifest registers no Shizuku API provider, there
  is also no registered Binder channel to reuse instead of the DEX
  loader; the per-call `app_process` + DEX load + Binder handshake with
  the Shizuku server (Shevery) is the *only* path.
- **Observed effect:** each tool call (`screenshot`, `ui_snapshot`,
  `watch_logs`, `capture_burst`, even `return_to_mesa`) must complete a
  fresh spawn and handshake before its command even starts. While Mesa
  is in the foreground this succeeded on device (`install_apk` returned
  Android's real `INSTALL_FAILED_UPDATE_INCOMPATIBLE`; `launch_app`
  brought the target forward). The instant `launch_app` backgrounded
  Mesa, every subsequent call timed out — including `return_to_mesa`,
  whose `am start` command (`crates/mesa-runtime/src/pilot/apps.rs:182-187`)
  itself needs a fresh spawn. The failure cliff is exactly at
  backgrounding, which is the fingerprint of "new handshake required
  per call", not of a command-specific bug.

### F2 — Bare timeout text; the "disable battery optimization" string does not exist in the repo

- **Where:** `crates/mesa-runtime/src/pilot/rish.rs:310-317` (timeout
  branch of `execute`), specifically the error `format!("rish command
  timed out after {}s", timeout.as_secs())` at `rish.rs:313-316`.
- **Mechanism:** on timeout the code kills the local group, aborts the
  waiter (`handle.abort()`, `rish.rs:311-312`) and returns that single
  bare string. It carries no stall phase (spawn vs Binder handshake vs
  command execution vs pipe EOF), no elapsed milliseconds, no captured
  `stderr` tail, no exit code, and no foreground-service state — even
  though partial `stderr` exists on the success path
  (`wait_with_output`, `rish.rs:302,318-323`) it is discarded here.
  A repo-wide search finds **zero** occurrences of "disable battery
  optimization", "may be blocked", or "connection between Mesa and
  Shizuku" in Rust, Kotlin, or docs. The battery strings that do exist
  are only the exemption *request* shim
  (`android/app/src/main/java/com/thamir/mesa/HostStatusProbe.kt:15-31`)
  and its Rust forwarding
  (`crates/mesa-runtime/src/session/shell_ops.rs:341-347`).
- **Observed effect:** the agent received an information-free
  `timed out after 20s` and invented the battery-optimization advice
  itself. The advice pointed at a setting the user had already
  unlocked, and it replaced every real diagnostic the tool layer could
  have surfaced.

### F3 — The WakeLock is tied only to the PTY session count, never to pilot runs

- **Where:** `android/app/src/main/java/com/thamir/mesa/SessionKeeper.kt:22-32`
  (`update(count)` acquires the `PARTIAL_WAKE_LOCK` iff `count > 0`),
  driven from `crates/mesa-runtime/src/session/shell_ops.rs:175`
  (`HOST_EVENT_SESSIONS, 1` in `on_shell_started`) and
  `crates/mesa-runtime/src/session/shell_ops.rs:291`
  (`HOST_EVENT_SESSIONS, 0` in `note_sessions_stopped`); kind defined at
  `crates/mesa-runtime/src/config.rs:49`, consumed by
  `android/app/src/main/java/com/thamir/mesa/MesaService.kt:145-151,224-234`.
- **Mechanism:** the only two `HOST_EVENT_SESSIONS` posts in
  `mesa-runtime` are the PTY spawn/stop sites above (hard-coded `1`/`0`,
  not a live count). Nothing in the pilot plane posts this event:
  `PilotService::begin_call` / `run` / `run_with_timeout` / `run_stdin`
  (`crates/mesa-runtime/src/pilot/mod.rs:423-485`) never touch the
  transport host-event channel, and the keeper's notification text also
  counts only PTY sessions (`SessionKeeper.kt:56`). An API tool-loop
  turn running `mesa-pilot` with no PTY shell alive therefore runs with
  the WakeLock released (or never acquired), surviving on foreground-
  service priority alone — with CPU-idle gaps between LLM iterations
  exactly when the next background handshake (F1) is pending.
- **Observed effect:** background pilot execution has no held partial
  WakeLock to keep the daemon actively scheduled between tool calls;
  this compounds F1 but is not by itself the handshake stall.

### F4 — `rish_lock` serialization is bypassed on multiple paths

- **Where:** intended invariant at
  `crates/mesa-runtime/src/pilot/mod.rs:54-57` and the serialized
  wrappers `run` (`mod.rs:455-458`), `run_with_timeout`
  (`mod.rs:461-471`), `run_stdin` (`mod.rs:474-485`). Bypasses that call
  `runner.run_shell*` directly: `crates/mesa-runtime/src/pilot/vision.rs:84`
  (`capture_screenshot`); `crates/mesa-runtime/src/pilot/burst.rs:449`
  (`wm size`), `burst.rs:479` (timer SIGINT command), `burst.rs:488`
  (trigger commands), `burst.rs:491` (`run_shell_timeout` record leg,
  joined concurrently at `burst.rs:492-495`), `burst.rs:572-585`
  (`recorded_frames` via `service.runner()`, `cat` at `:582`, cleanup
  `rm` at `:585`), `burst.rs:623` (`screencap_frames`);
  `crates/mesa-runtime/src/session/attach_ops.rs:101`
  (`capture_screen` → `vision::capture_screenshot(pilot.runner(), …)`);
  and `crates/mesa-runtime/src/pilot/rish.rs:493`
  (`check_shizuku_status` runs `id` on the bare runner, reached from
  `refresh_status`/`provision` at `mod.rs:488-541`, whose docs —
  `mod.rs:56,454` — bless the bypass as "on purpose").
- **Mechanism:** the `mcp.rs` screenshot tool also enters through the
  bypass: it takes `service.runner()` (`crates/mesa-runtime/src/pilot/mcp.rs:863`)
  and hands it to `vision::capture_screenshot` (`mcp.rs:868-870`), so
  `vision.rs:84` never acquires `rish_lock`. The burst recorder goes
  further and *requires* concurrency: timer task, trigger task, and
  record leg overlap by construction (`burst.rs:473-495`), each on its
  own fresh `app_process` spawn. The documented invariant "two
  concurrent tool calls never overlap on the Android host"
  (`mod.rs:451-453`) is therefore false for vision/burst/attach/status
  paths.
- **Observed effect:** concurrent host commands (`screencap` vs
  `screenrecord` vs `uiautomator` vs `wm size`) can collide on the
  Shizuku server/display, and their timeouts interleave — a hung
  bypass-path command does not even hold the lock, so failure patterns
  differ per tool and cannot be reasoned about from the lock alone.

### F5 — `UI_DUMP_COMMAND` has no host-side timeout and can return a stale `cat`

- **Where:** `crates/mesa-runtime/src/pilot/ui_tree.rs:66-69`; callers
  `crates/mesa-runtime/src/pilot/mcp.rs:844` (`ui_snapshot` via
  `service.run`, i.e. only the outer 20 s Mesa-side timeout) and
  `mcp.rs:744` (`wait_for_ui` via `run_with_timeout`).
- **Mechanism:** the whole command is
  `uiautomator dump /data/local/tmp/mesa_ui.xml >/dev/null 2>&1; cat /data/local/tmp/mesa_ui.xml`.
  There is no `timeout <n>` wrapper around `uiautomator` (the only
  `timeout` in the pilot host strings is the guest-side ffmpeg call at
  `burst.rs:402`), dump stdout/stderr are discarded, the `;` runs `cat`
  unconditionally, and the fixed path is never removed before the dump.
  A failed or never-idle dump therefore `cat`s the *previous*
  snapshot's XML as if it were current, with the real error thrown
  away. On an app whose infinite CSS/UI animations prevent
  `uiautomator` from reaching idle, the dump hangs host-side until the
  Mesa-side timeout fires — and per F6 the remote `uiautomator` child
  survives that kill.
- **Observed effect:** `ui_snapshot` can hang for the full outer
  timeout, return stale elements, or surface nothing diagnostic; the
  wedge then contaminates later calls (F6), including
  `screenshot`/`watch_logs`/`return_to_mesa`.

### F6 — A local `SIGKILL` does not kill the remote `uid=2000` child

- **Where:** spawn setup `crates/mesa-runtime/src/pilot/rish.rs:284-285`
  (`kill_on_drop(true)`, `process_group(0)`) and the timeout/cancel
  branches `rish.rs:305-317` (`kill_group(pid)` + `handle.abort()`),
  with `kill_group` = `kill(-pgid, SIGKILL)` at `rish.rs:369-372`.
- **Mechanism:** that signal targets only the Mesa-side process group
  of `/system/bin/sh <rish>` (`rish.rs:272-285`). The actual command
  (`screencap`, `uiautomator dump`, `pm install`, …) is executed by the
  Shizuku server process after the Binder request that
  `ShizukuShellLoader` makes (`rish.rs:82-83`) — it is not a member of
  Mesa's local process group. The timeout path issues no remote cleanup
  (no host-side `timeout` wrapper, no `pkill` of the command name), so
  a hung remote child outlives the local kill, keeps its output/file
  effects running, and can wedge the server-side session for the next
  call.
- **Observed effect:** one timed-out call (e.g. an idle-blocked
  `uiautomator dump`, F5) leaves a live remote child behind; every
  following call — competing for the same host/display/server — is
  then liable to time out too, which matches the observed cascade in
  which even `return_to_mesa` failed after the first background hang.

### F7 — `return_to_mesa` returns a bare `bool` and has no priority slot

- **Where:** `crates/mesa-runtime/src/pilot/mod.rs:385-394`
  (`PilotService::return_to_mesa(self, timeout) -> bool`), built on
  `run_with_timeout` (`mod.rs:461-471`); auto-return consumption at
  `mod.rs:400-406`; MCP tool form at
  `crates/mesa-runtime/src/pilot/mcp.rs:727-731`.
- **Mechanism:** `return_to_mesa` checks `connected()`, begins a call,
  and returns `run_with_timeout(...).await.is_ok()` — the error
  (phase/`stderr`) is collapsed to `false`. Worse, `run_with_timeout`
  acquires the same `rish_lock` as every ordinary command
  (`mod.rs:467`): there is no priority lane and no preemption, and the
  caller's timeout bounds only execution *after* the lock is acquired,
  not the lock wait itself. `auto_return_to_mesa` also consumes the
  left-Mesa record *before* attempting the command
  (`mod.rs:401-404`), so a failed rescue forfeits the record too.
- **Observed effect:** precisely when rescue is needed — a prior
  command hung remote-side (F6) and/or Mesa is backgrounded (F1) —
  `return_to_mesa` queues behind the wedge (or behind a fresh
  handshake) and times out with the rest, stranding the user in the
  foreign app. The `AUTO_RETURN_TIMEOUT` of 5 s (`mod.rs:47`) never
  even starts until the lock frees.

### F8 — No `uninstall_app` tool and no signature-conflict recovery in `install_apk`

- **Where:** `crates/mesa-runtime/src/pilot/mcp.rs:621-673`
  (`install_apk_tool`); staging command
  `crates/mesa-runtime/src/pilot/apps.rs:58,85-91`.
- **Mechanism:** `install_apk_tool` validates and reads the APK, streams
  it via `run_stdin` into the shell-owned staging path
  (`/data/local/tmp/mesa-pilot-install.apk`, `pm install -r -t`, always
  `rm -f` afterwards — this part is already correct), and on
  `!output.ok()` simply returns `install_apk failed\n<text>`
  (`mcp.rs:653-657`). There is no detection of
  `INSTALL_FAILED_UPDATE_INCOMPATIBLE`, no `replace_on_signature_mismatch`
  parameter (zero matches repo-wide), and no `uninstall_app` MCP tool
  or `pm uninstall` command anywhere in `crates/mesa-runtime/src/pilot/`.
- **Observed effect:** the observed on-device signature clash
  (already-installed app signed with a different key) is a dead end:
  the agent can neither replace the conflicting package itself nor ask
  for an uninstall through a tool — it must stop and ask the user to
  intervene manually.

### Non-issues (verified with evidence — not causes)

- **`MainActivity` never pauses the WebView or Rust.**
  `android/app/src/main/java/com/thamir/mesa/MainActivity.kt` has no
  `onPause` override, and no `.onPause()` / `pauseTimers` call exists
  anywhere under `android/app/src/main/java/com/thamir/mesa/`.
  `onStart` (`MainActivity.kt:537-540`) and `onResume`
  (`MainActivity.kt:542-545`) only `reportHost(true)`; `onStop`
  (`MainActivity.kt:547-550`) only `reportHost(false)`; `reportHost`
  (`MainActivity.kt:552-556`) merely forwards
  foreground/battery-exempt/service-running flags via
  `nativeReportHostStatus`. Nothing freezes the WebView, the port
  bridge, or Rust tasks on backgrounding. (`onDestroy`,
  `MainActivity.kt:558-569`, stops the service only when finishing
  with zero active PTY sessions.)
- **The foreground service is started in `onCreate`.**
  `MainActivity.kt:158` calls `ContextCompat.startForegroundService`
  inside `onCreate` (`MainActivity.kt:57-178`), and
  `android/app/src/main/java/com/thamir/mesa/MesaService.kt:30-54`
  enters foreground in its own `onCreate` via
  `ServiceCompat.startForeground(…, keeper.buildNotification(0), …)`.
  The manifest declares the `specialUse` service
  (`AndroidManifest.xml:48-55`) and the `WAKE_LOCK` permission
  (`AndroidManifest.xml:7`). FGS *presence* is not the gap; WakeLock
  *holding during pilot runs* is (F3).
- **The MCP TCP bridge idle timeout is 900 s and is Activity-independent.**
  `crates/mesa-runtime/src/pilot/bridge.rs:23-24` defines
  `IDLE_TIMEOUT = 900s`, applied per read at `bridge.rs:62`; the accept
  loop is a spawned daemon task (`bridge.rs:36-51`) and
  `serve_connection` (`bridge.rs:56`) holds no Activity reference.
  Backgrounding Mesa does not shorten or otherwise affect guest→daemon
  MCP connections.
- **The API tool loop calls `PilotServer` in-process.**
  `crates/mesa-runtime/src/provider/tool_loop.rs:250-253` constructs
  `PilotServer::new(Arc::clone(pilot))` and awaits `handle_line`
  directly — no socket hop, no Activity state. The bridge path uses the
  same in-process `PilotServer` (`bridge.rs:35,77`). Transport between
  the agent loop and the pilot tools is therefore not a stall-
  introducing link; stalls originate in the host `rish` execution
  itself (F1/F4/F6).

## Fix plan

Each finding maps to exactly one implementation section (Sections 2–8);
Section 9 records the after-fix state. All new logic stays in Rust
(`mesa-runtime`, plus `mesa-core`/`mesa-ui` where noted); Kotlin changes
are limited to the thin FGS/WakeLock primitive in Section 7. Non-issues
above are regression guards: the fix must not add Activity-lifecycle
coupling, must not shorten the 900 s bridge idle timeout, and must keep
the in-process `PilotServer` path.

| Finding | Section | Fix |
| --- | --- | --- |
| F1 — per-call `app_process` + Binder handshake; no persistent shell | Section 2 — Persistent `rish` shell core | Replace per-call spawning with one long-lived interactive `/system/bin/sh` child behind a `tokio::sync::Mutex` in `mesa-runtime` (`kill_on_drop(true)`), warmed up while Mesa is foreground (Check Shizuku, first pilot call, and guaranteed before `launch_app`). Frame each command with a unique `__MESA_DONE_<uuid>__:$?` sentinel so exit codes are parsed without EOF races; drain stdout/stderr concurrently on dedicated tasks (never `wait()` before draining); move binary captures through `/data/local/tmp/mesa_pilot_<uuid>` (base64-by-sentinel or loopback transfer) with cleanup, and keep `install_apk` streaming into `/data/local/tmp/mesa-pilot-install.apk` (never an app-private path to `pm install`). Zero new `app_process` spawns or Binder handshakes occur while Mesa is backgrounded. |
| F4 — `rish_lock` bypasses; F6 — remote child survives local `SIGKILL` | Section 3 — Single serialization lane + self-healing timeout recovery | Route *every* host command (vision, burst inc. timer/trigger/record legs, attach-time capture, status probes) through the one persistent shell and its mutex — no direct `runner.run_shell*` bypasses remain. On any command timeout, kill and clear the stuck shell (including its remote-side child effects), respawn/reconnect cleanly, and release the mutex unpoisoned so the next command — and `return_to_mesa` — gets a clean slot. |
| F2 — bare timeout text; invented battery advice | Section 4 — Real diagnostics | Remove the bare `rish command timed out after Ns` as the sole signal. Report the exact stall phase (`spawn`, `binder_handshake`, `command_timeout`, `read_eof`, `mcp_transport`), elapsed milliseconds, exit code, captured `rish` `stderr` tail, and FGS active state on every failure. |
| F5 — unbounded `uiautomator dump`; stale `cat` | Section 5 — Bounded `ui_snapshot` | Run `timeout 6 uiautomator dump …` host-side against a fresh per-call temp file (not the reused `mesa_ui.xml`): remove before, require dump success before reading, never `cat` on failure. On animation-blocked idle, return the non-fatal notice `ui_snapshot unavailable: animations prevented uiautomator idle; inspect with screenshot/capture_burst` without poisoning the persistent shell or blocking later tools. |
| F7 — `return_to_mesa` bool-only, no priority | Section 6 — Priority return path | Give `return_to_mesa` a guaranteed unblocked execution slot (priority ahead of ordinary queued commands, recovering the shell first if it is wedged), and preserve structured success/failure diagnostics internally instead of collapsing to `bool`; consume the left-Mesa record only on success or explicit clear. |
| F3 — WakeLock tied only to PTY count | Section 7 — FGS/WakeLock guard for pilot runs | In Rust, post a pilot-active host event for the duration of active agent/pilot runs (and verify FGS active before `launch_app` backgrounds Mesa); in Kotlin, only extend the existing `SessionKeeper` primitive so the partial WakeLock + ongoing notification cover pilot activity as well as PTY sessions. `MainActivity` backgrounding still never pauses Rust tasks. |
| F8 — no `uninstall_app`; no signature-conflict recovery | Section 8 — `uninstall_app`, signature retry, background self-test | Add `uninstall_app(package)` (`pm uninstall` over the persistent shell) and `replace_on_signature_mismatch: bool = false` on `install_apk` (on `INSTALL_FAILED_UPDATE_INCOMPATIBLE`: uninstall the conflicting package, then retry `pm install`), both behind the non-overridable Rust blocklist (`com.thamir.mesa`, `com.thamir.mesa.dev`, `moe.shizuku.privileged.api`, any package containing `shizuku`/`shevery`, `com.android.*`, `android`). Add the zero-token **Test Background Pilot** button beside Check Shizuku: warm shell + verify `uid=2000` + FGS active → launch Settings (Mesa truly backgrounded) → 1.5 s → background `screenshot` (non-zero JPEG) + `mResumedActivity` → `return_to_mesa()` → compact pass/fail timeline with per-step ms and raw phase/`stderr` on failure. |

## After fix

Section numbers below are the as-shipped harness sections (2 = pure
sentinel framing and structured errors, 3 = persistent shell runner,
4 = routing every call through the shell plus warm-up and the priority
return path, 5 = real diagnostics and the bounded `ui_snapshot`,
6 = FGS/WakeLock keep-alive, 7 = `uninstall_app` and signature-mismatch
recovery, 8 = the background self-test); they refine the prospective
numbering in the Fix plan table above. All logic stayed in Rust
(`pilot/framing.rs` and `pilot/persistent.rs` are new in Sections 2–3);
Kotlin still contains only the thin FGS/WakeLock primitive (F3 below).

### F1 — Persistent `rish` shell: zero new handshakes while backgrounded (Sections 2–3)

- **One long-lived shell.** `PilotService::new` now builds a
  `PersistentRishRunner` as the production runner
  (`crates/mesa-runtime/src/pilot/mod.rs:133-136`). It spawns a single
  `sh <rish>` child with `kill_on_drop(true)` in its own process group
  (`persistent.rs:367-376`, `spawn_proc`), keeps it in a
  `tokio::sync::Mutex<Option<ShellProc>>` slot (`persistent.rs:152-161,300-308`),
  and verifies it once via a framed `id` warm-up
  (`persistent.rs:415-488`, `warm` / `warm_locked`; a stalled `id` is
  reported as the `binder_handshake` phase). Warm-up sites, all while
  Mesa is still foregrounded or provisioning: `Check Shizuku` /
  provisioning paths (`mod.rs:746` in `provision`, `mod.rs:791` in
  `refresh_status`), the first tool call through
  `ensure_warmed` (`mod.rs:617-624`, invoked under `rish_lock` by `run`
  / `run_with_timeout` / `run_stdin` at `mod.rs:690-728`), and explicitly
  before `launch_app` backgrounds Mesa (`pilot/mcp.rs:606-613`, best
  effort: a warm failure is logged and the launch still runs). After
  warm-up, background commands reuse the connected `uid=2000` shell —
  no new `app_process` spawn and no new Binder handshake.
- **Sentinel framing.** `framing::new_marker` (`framing.rs:31-41`)
  mints `__MESA_DONE_<32 hex>__` from clock nanos plus an atomic
  counter (no `rand`/`uuid` crate in the workspace).
  `framing::wrap_command` (`framing.rs:50-61`) builds one shell line:
  the command base64-encoded (quotes/newlines cannot break out), run
  under device-side `timeout -s KILL <n>` with stdin detached
  (`</dev/null`), followed by `printf '\n<marker>:%d\n' $?` on stdout
  and a bare marker line on stderr. `framing::split_stdout` /
  `split_stderr` (`framing.rs:77-123`) recover the binary-safe payload
  and the parsed exit code (including negative codes and a missing
  trailing newline) and return `None` while the marker is incomplete,
  so there is no EOF race. `ShellProc::run_command`
  (`persistent.rs:201-278`) writes the framed line and selects over two
  concurrent reader tasks (`spawn_reader`, `persistent.rs:102-123`)
  that drain stdout and stderr into unbounded channels — pipes are
  drained continuously and the child is never `wait()`ed before
  draining (the `wait` happens only when recycling, `persistent.rs:294`).
- **Binary captures.** `vision::screencap_command`
  (`crates/mesa-runtime/src/pilot/vision.rs:79-85`) writes the PNG to
  `/data/local/tmp/mesa_pilot_<marker>.png`, base64-frames it back over
  the sentinel-framed stdout (`… && base64 {tmp}; rc=$?; rm -f {tmp};
  exit $rc` — cleanup runs on success and failure alike), and
  `capture_screenshot` (`vision.rs:91-101`) decodes it with
  `framing::decode_b64_stdout` (`framing.rs:246-255`, whitespace-tolerant).
  `capture_burst` fetches its MP4 the same way (`burst_fetch_command`,
  `burst.rs:426`, consumed at `burst.rs:586`).
- **`install_apk` staging.** `pm install` still only ever sees
  `/data/local/tmp/mesa-pilot-install.apk`
  (`apps.rs:60` `INSTALL_STAGING_PATH`), never an app-private path. On
  the persistent shell the bytes upload in 48 KiB base64 chunks
  (`framing::chunk_b64`, `framing.rs:230-238`;
  `persistent.rs:141-148` `install_chunk_commands`, `:546-566`
  `staged_install`) and the final chunk runs
  `install_staged_command` (`apps.rs:101-107`: `pm install -r -t …
  …; rc=$?; rm -f …; exit $rc`). The per-call fallback keeps the exact
  stdin-streamed form (`apps::install_apk_stdin_command`,
  `apps.rs:87-96`).

### F4 + F6 — One serialization lane; self-healing timeout recovery (Sections 3–4)

- **No bypasses remain on tool paths.** Every host command now goes
  through `PilotService::run` / `run_with_timeout` / `run_stdin`
  (`mod.rs:690-728`), which take `rish_lock` for the command's whole
  lifetime: screenshot (`vision.rs:101`, via `service.run_with_timeout`),
  burst (`burst.rs:480` `wm size` via `service.run`, `:490-499`
  `record_video` via `service.run_with_timeout` — the burst is now one
  device-side script with the trigger fired ~150 ms in and a SIGINT
  stop, instead of three overlapping host spawns — `:586` MP4 fetch
  via `service.run`, `:617-633` screencap fallback via
  `service.run_with_timeout`), attach-time capture
  (`session/attach_ops.rs:98` still calls `vision::capture_screenshot`
  but that now rides the serialized service), and status probes
  (`mod.rs:746,791` warm through the same lock). The only direct-runner
  paths left are `PilotService` internals themselves.
- **Timeouts recycle the shell, never poison the lane.** On host
  timeout, cancellation, or pipe EOF, `exec_locked` calls
  `clear_slot` (`persistent.rs:284-297`): the whole local process group
  is SIGKILLed, reaped (500 ms bound), the reader tasks are aborted and
  the slot is left `None` for a clean respawn. The slot mutex is a
  `tokio::sync::Mutex`, which cannot be poisoned, and its guard drops
  on every return path (`persistent.rs:501-513`), so the next call —
  including `return_to_mesa` — starts unblocked. A sentinel exit 124
  that arrives *before* the wrapper's device deadline is the command's
  own inner `timeout` (e.g. `timeout 6 uiautomator dump` under the 10 s
  host bound) and is returned as ordinary non-zero output with the
  shell left connected (`persistent.rs:219-233`,
  `DEVICE_TIMEOUT_EXIT`); at the deadline it is reported as
  `command_timeout`. Remote-side runaways are bounded by that same
  device-side `timeout -s KILL` wrapper (F1) — a local SIGKILL alone
  never reached the remote child (F6), which is why the bound lives on
  the device. Warm failures only (`spawn` / `binder_handshake`,
  `is_warm_failure`, `persistent.rs:125-129`) retry once through the
  per-call `HostRishRunner` fallback (`persistent.rs:569-663`); see
  Known limits.

### F2 — Real diagnostics instead of bare timeout text (Sections 2, 5)

- **Structured errors.** `framing::PilotPhase` (`framing.rs:138-165`)
  names the stall phase (`spawn`, `binder_handshake`,
  `command_timeout`, `read_eof`, `mcp_transport`, `cancelled`) and
  `framing::PilotError` (`framing.rs:169-223`) carries elapsed
  milliseconds, FGS/foreground state, and the captured `rish` stderr
  tail (capped at 600 chars at render, `framing.rs:21`).
  `PilotError::render` emits one line:
  `mesa-pilot <phase> after <ms>ms (fgs=<on|off|unknown>,
  mesa=<foreground|background|unknown>): <detail>` plus `stderr: <tail>`.
  The persistent runner annotates failures from live host state before
  rendering (`persistent.rs:503-513`, `:420-427`;
  `PilotService::set_host_state_source` at `mod.rs:138-145`), and
  `PilotService::map_runner_error` (`mod.rs:630-638`) passes rendered
  failures through with unknown flags filled from the host mirror
  (`annotate`, `mod.rs:206`). `rish.rs:455-471`
  (`probe_failure_message`) renders plain timeout strings as structured
  `command_timeout` errors and passes everything else through verbatim.
  There is no battery-optimization advice text anywhere in the new
  error paths — the agent and the user see the phase, the elapsed time
  and the real stderr tail instead.

### F5 — Bounded `ui_snapshot` on animated apps (Section 5)

- `ui_tree::UI_DUMP_COMMAND` (`crates/mesa-runtime/src/pilot/ui_tree.rs:71-74`)
  is now `rm -f /data/local/tmp/mesa_ui.xml; timeout 6 uiautomator dump
  … >/dev/null 2>&1 && cat …`: the stale file is removed first, the
  dump is bounded host-side by toybox `timeout 6`, and the `&&` means a
  failed or timed-out dump can never `cat` a previous snapshot.
- The `ui_snapshot` tool (`mcp.rs:965-1010`) runs it under a strict 10 s
  Mesa-side bound (`UI_SNAPSHOT_TIMEOUT`, `mcp.rs:40`). A non-zero exit
  with empty stdout (`ui_dump_unavailable`, `mcp.rs:1212-1214`) or a
  rendered `command_timeout` error (`is_pilot_command_timeout`,
  `mcp.rs:1226-1228`) returns the non-fatal notice
  `ui_snapshot unavailable: animations prevented uiautomator idle;
  inspect with screenshot/capture_burst (exit <code>, <ms>ms)`
  (`ui_dump_unavailable_notice`, `mcp.rs:1217-1222`) — the previously
  cached snapshot is kept, and because an inner-`timeout` 124 leaves
  the persistent shell connected (F4/F6), `screenshot`, `watch_logs`
  and `return_to_mesa` run immediately afterwards. `wait_for_ui` treats
  the same unavailable dump as "not yet visible" rather than an error.

### F7 — Priority `return_to_mesa` (Section 4)

- `PilotService::return_to_mesa`
  (`crates/mesa-runtime/src/pilot/mod.rs:492-552`) returns
  `Result<String, String>` (rendered output, or the structured failure)
  instead of a collapsing `bool`, bounded end to end by the caller's
  whole-call timeout — lock wait included. `return_priority`
  (`mod.rs:508-552`) first tries `rish_lock` for
  `RETURN_LOCK_WAIT` (250 ms); if it stays busy it cancels the stuck
  holder via `stop_active` (the persistent runner kills and respawns
  its shell, releasing the lock), waits again
  (`RETURN_LOCK_WAIT_AFTER_STOP`, 5 s), and only then falls back to one
  fresh per-call `HostRishRunner` attempt that needs no slot at all
  (`return_fallback`, `mod.rs:556-568`). The explicit `return_to_mesa`
  tool surfaces the same rendered text on failure (`mcp.rs:832`), the
  consumed-anyway semantics of `auto_return_to_mesa` (`mod.rs:575-583`)
  are unchanged for the turn-end path, and per-turn records are consumed
  only by their own turn (`clear_left_mesa_for`, `mod.rs:421`).

### F3 — Foreground-service / WakeLock keep-alive during agent runs (Section 6 as shipped)

- **Rust counter.** `Session` now carries `keepalive_count`
  (`crates/mesa-runtime/src/session/mod.rs:208`, initialised at `:509`).
  `insert_live_gen` — the single insertion point shared by API
  generations, harness runs, section jobs and table seats — takes one
  slot per fresh generation (`gen_ops.rs:410`); `finalize_gen` releases
  it on the chat path (`gen_ops.rs:895`), the section path (`:808`) and
  the table path (`:786`), i.e. next to each `auto_return_pilot` call and
  on Complete, Error and Cancelled alike, and
  `drop_session_generations` releases dropped turns (`:501`) so the
  count cannot leak. The background self-test (Section 8) takes/releases
  its slot through the same `keepalive_begin` / `keepalive_end` pair
  (`pilot_ops.rs:134,141`).
- **Edge-only host event.** `keepalive_transition`
  (`pilot_ops.rs:305`) maps only the `0 -> positive` edge to `1` and the
  `positive -> 0` edge to `0`; overlapping runs therefore post exactly
  one `(HOST_EVENT_PILOT_ACTIVE, 1)` when the first run starts and one
  `(…, 0)` when the last ends (`config.rs:57`, id `5`; Kotlin mirror at
  `MesaService.kt:276`).
- **Thin Kotlin.** `SessionKeeper` gained `pilotActive` plus
  `@Synchronized setPilotActive` (`SessionKeeper.kt:31,43`); the partial
  WakeLock is now held when `activeCount > 0 || pilotActive` (`:50`) and
  the notification text reads `Agent running` while a run is live with
  no PTY session (`:84`). `MesaService.onHostEvent` routes the new id to
  `onPilotActive` (`MesaService.kt:153,166`), which only forwards the
  boolean and re-posts the ongoing foreground notification.
  `onTaskRemoved` no longer calls `stopSelf()` while a run is live
  (`:100`). No HTTP, JSON or parsing was added to Kotlin.
- **`MainActivity` lifecycle untouched.** This section changes no
  `MainActivity` lifecycle code: `onStop`
  (`MainActivity.kt:547-550`) still only reports host status
  (`reportHost(false)` → `nativeReportHostStatus`, `:552-556`). It does
  not pause the WebView, the port bridge or any Rust task, so a pilot
  run that backgrounds Mesa keeps executing in the daemon exactly as
  before — now with the foreground service and WakeLock held for the
  whole run.

### F8 — `uninstall_app`, protected-package blocklist, signature-mismatch recovery (Section 7)

- **Tool count is now 19.** `uninstall_app` joins the 18 Phase 4 tools
  (`app_tool_specs`, `mcp.rs:186-195`; tools/list test
  `initialize_and_tools_list_expose_the_nineteen_tools`, `mcp.rs:1367`).
  It runs `pm uninstall <package>` over the persistent shell
  (`apps::uninstall_command`, `crates/mesa-runtime/src/pilot/apps.rs:138-148`;
  MCP arm at `mcp.rs:621-631`).
- **Non-overridable Rust blocklist.** `mesa_core::pilot_safety`
  (`crates/mesa-core/src/pilot_safety.rs:15-28`, pure/synchronous so
  `mesa-core` stays dependency-free) refuses, after trim +
  ASCII-lowercase: `com.thamir.mesa` and anything under
  `com.thamir.mesa.` (covers `com.thamir.mesa.dev`), `moe.shizuku.privileged.api`,
  any package containing `shizuku` or `shevery`, `android`, and anything
  under `com.android.`. The check runs at the MCP layer before any host
  call (`mcp.rs:626-628`) and again inside `uninstall_command`
  (`apps.rs:141-143`) as defence in depth; no tool argument overrides it.
- **Signature-conflict recovery.** `install_apk` accepts
  `replace_on_signature_mismatch: bool = false` (`mcp.rs:154-161`
  schema, `:690` parse). On failure whose output matches
  `INSTALL_FAILED_UPDATE_INCOMPATIBLE` (`apps::is_update_incompatible`,
  `apps.rs:109-111`) with the flag on, `install_apk_tool`
  (`mcp.rs:668-778`) determines the conflicting package (explicit
  `package` argument, else `apps::parse_incompatible_package`,
  `apps.rs:117`), refuses it if protected (`mcp.rs:716-721`),
  uninstalls it, re-streams the same APK bytes to the same staging
  path, and reports the replace. With the flag off the hint
  `retry with replace_on_signature_mismatch=true or call uninstall_app`
  is appended and nothing is uninstalled (`mcp.rs:751-755`).

### Background self-test — zero-token end-to-end check (Section 8)

- **Test Background Pilot** sits beside Check Shizuku in Settings →
  Shizuku / mesa-pilot (`crates/mesa-ui/src/components/settings.rs:390-400`)
  and sends `ClientBody::TestBackgroundPilot`; the report rides
  `DaemonBody::PilotSelfTest` (`crates/mesa-proto/src/frames.rs:692,708-733`)
  and renders as a compact pass/fail timeline
  (`PilotSelfTestView`, `settings.rs:462`).
- `pilot/selftest.rs::run` (`selftest.rs:165-188`) executes, with no LLM
  involved: warm the persistent shell and require `uid=2000`
  (`warm_up_step`, `:86-92`) → FGS-active step (`fgs_step`, `:95-106`;
  the run also takes the F3 keepalive slot via `pilot_ops.rs:200,213`)
  → `am start -a android.settings.SETTINGS` so Mesa genuinely
  backgrounds (`LAUNCH_SETTINGS_COMMAND`, `:25`; `launch_settings_step`,
  `:109-122`) → 1.5 s settle → background `screenshot` over the
  already-connected shell, requiring non-zero JPEG bytes
  (`bg_screenshot_step`, `:126-138`) → `mResumedActivity` read
  (`resumed_activity_step`, `:141-153`) → priority `return_to_mesa`
  (`return_step`, `:156-158`), which always runs last, outside the 20 s
  whole-test budget (`TOTAL_BUDGET`, `:29`), even when an earlier step
  fails. Each step records its own milliseconds and keeps the real
  rendered `PilotError` phase/stderr on failure (`timed`, `:65-83`).

### Known limits

- **Device toybox is required.** Sentinel framing decodes commands with
  device-side `base64 -d` (`framing.rs:57`) and bounds them with
  `timeout -s KILL` (`framing.rs:53`); captures return through device
  `base64` (`vision.rs:84`), APK chunk uploads decode with
  `base64 -d` (`persistent.rs:144`), and `ui_snapshot` relies on
  `timeout 6` (`ui_tree.rs:72`). Stock Android toybox provides all of
  these, but a device whose toybox lacks `base64`/`timeout` will fail
  framed commands with the real exit code/stderr surfaced (F2) rather
  than a generic hint.
- **Per-call fallback reintroduces spawns.** `PersistentRishRunner`
  keeps a `HostRishRunner` fallback (`persistent.rs:304,569-663`) used
  (a) once for warm failures (`spawn` / `binder_handshake`) and
  (b) by the priority return path when the shell slot cannot serve
  `am start` (`mod.rs:556-568`). The first command after a shell
  recycle likewise pays one fresh spawn + handshake wherever Mesa is
  at that moment; the warm-up sites (Check Shizuku, first call,
  `launch_app`, self-test) are what keep that cost out of the
  background path in the normal flow.
- **Diagnostics are capped, not complete.** Rendered stderr tails are
  capped at 600 chars (`framing.rs:21,214`) and tool outputs remain
  head+tail bounded (6 KiB quota default); the phase/elapsed/FGS fields
  are always present even when the tail is clipped.
- **Marker uniqueness** rests on wall-clock nanos plus a process-wide
  counter (`framing.rs:25-41`); there is no `rand`/`uuid` crate in the
  workspace, so a collision with command output, while negligible in
  the 128-bit space, is not cryptographically excluded.

### On-device verification checklist

Still to be exercised on a real device (Android 16 / MagicOS, Shevery
manager) — the unit tests listed in the Section 9 audit cover the logic,
not the device:

1. **Test Background Pilot passes** end to end: all six steps green
   (warm-up `uid=2000`, FGS on, Settings launched, non-zero background
   JPEG, `mResumedActivity` = Settings, automatic return), each with
   its own millisecond timing.
2. **Full background flow:** `launch_app` a target app, then — while
   Mesa stays in the background — `screenshot` succeeds;
   `ui_snapshot` on an animated WebView returns the non-fatal
   "animations prevented uiautomator idle" notice and the following
   `watch_logs` still runs; `return_to_mesa()` brings Mesa forward.
3. **Signature-mismatch replace:** installing an APK whose package is
   already present under a different signing key first fails with
   `INSTALL_FAILED_UPDATE_INCOMPATIBLE`; retrying with
   `replace_on_signature_mismatch=true` (or calling `uninstall_app`
   then installing) replaces it.
4. **Protected-package refusal:** `uninstall_app` on
   `com.thamir.mesa.dev` (and the replace path against Mesa/Shizuku/
   Shevery/`com.android.*`) returns the "refused … is protected" error
   with no shell command issued.

### Static verification note

Compilation, `cargo test --workspace`, clippy (`-D warnings`), the
`cargo tree -p mesa-core` purity gate, `cargo deny`, and the signed
APK + 16 KB page-alignment checks are verified **only by GitHub Actions
CI** after the harness checkpoint push — this is a phone-first project
and none of those commands run locally (see `AGENTS.md`). Local
verification for this section is static only: `git diff --check`,
grep/symbol audits of imports, JNI names, tool lists and test names,
and `bash -n` on `scripts/*.sh`.

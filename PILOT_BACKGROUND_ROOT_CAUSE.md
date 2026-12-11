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

### Section 6 — Foreground-service / WakeLock keep-alive during agent runs (Fixes F3)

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
  (`pilot_ops.rs:133,140`).
- **Edge-only host event.** `keepalive_transition`
  (`pilot_ops.rs:280`) maps only the `0 -> positive` edge to `1` and the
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

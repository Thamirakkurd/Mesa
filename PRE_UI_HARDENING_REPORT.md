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

Pending in this checkpoint: 1B.1 fast APK staging, 1B.2 `watch_logs`
multi-PID/0-PID handling, 1B.4 burst `trigger_action`, 1B.5 per-turn
`auto_return_pilot` scoping, 1B.6 multi-artifact CI APK selection.

## Checkpoint 2 — Providers, Tool Loop, Orchestrator, Skills Hub, Local GGUF, Backup & UI Dead-Ends

Pending.

## Checkpoint 3 — Bloat Removal, Deduplication & Performance Refactor

Pending.

## Checkpoint 4 — Layer 1 Automated CI Full-Daemon Torture Suite

Pending.

## Checkpoint 5 — Layer 2 Built-In Zero-Token Full Device Self-Test

Pending.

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

## Performance/Dedup diffs

Pending Checkpoint 3. Section 1 adds no new polling loops, snapshots or
allocations on hot paths: the pre-start app-id is a single buffered
string applied once at daemon creation, and the SpeechShim change trades
a racy flag for one bounded join on an existing background thread.

## On-device checklist

Pending Checkpoint 5 (Full Device Self-Test) and the final Layer 3
`Mesa -> Mesa Dev` smoke pass. Section 1 items to spot-check on device:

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

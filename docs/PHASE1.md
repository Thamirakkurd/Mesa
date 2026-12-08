# Phase 1 — On-Device Runbook

Phase 1 is the production app shell on top of the signed-off Spike 1/2 transport.
All checks below are driven from the phone; no ADB shell is required. Install the
`mesa-phase1-arm64-v8a` APK from CI, open Mesa, and use the header controls:
**☰** (drawer), the **model pill** (centre), and the **Chat / Terminal** toggle
(right). The header model pill shows **Choose model** before a model is picked
and marks providers with no key as `· no key`.

Compilation, unit tests, dependency bans and the 16 KB alignment gates run only
in GitHub Actions (`.github/workflows/ci.yml`); this document covers what must be
checked on the device.

## 1. Provider key setup

1. Open **☰ → Providers & Models**.
2. For each provider you intend to use, paste the key into the masked
   **API key** field (**Paste API key**) and tap **Save key**. The field clears
   itself immediately after saving.
3. The card badge must flip from **Not set** to **Configured**. It is derived
   from `has_api_key`; the stored value is never sent back to the UI, so the
   input stays empty even after a restart. **Clear** removes the key and flips
   the badge back to **Not set**.
4. Keys are encrypted with AndroidKeyStore (`AES/GCM/NoPadding`) into
   `filesDir/provider_keys.enc` and loaded into the daemon's in-memory map. They
   never appear in SQLite, logs or WebView/JS storage.
5. Optional per card: **Base URL** (required for `custom`, e.g. OpenRouter,
   DeepSeek, Groq or a local OpenAI-compatible server), **Default model**,
   **Custom model IDs** (one per line) and **Enabled**. Tap **Save**.

## 2. Streaming test per provider

For each of **Anthropic**, **OpenAI** and **Gemini** (and one `custom`
OpenAI-compatible endpoint if available):

1. Pick the provider's model from the centre **model pill** — entries are
   grouped by provider; a curated model list plus your custom IDs are shown.
2. In the composer, cycle the **Thinking · Off / Low / Med / High** pill and
   send a short prompt at each level, e.g. *"Explain why the sky is blue in two
   sentences."* For Med/High the assistant message must show a collapsible
   **Thinking** disclosure with content; at Off it must be absent. Repeat the
   same prompt at all four levels for at least one provider.
3. Text must stream incrementally and the chat must stay pinned to the bottom
   while generating. The single **Send / Stop** button shows **↑** while idle
   and **■** while generating.
4. Confirm the transcript survives a cold start: kill and reopen the app. The
   active session's messages replay immediately from the SQLite WAL under a new
   `client_epoch`.

## 3. Stop mid-stream

Start a long answer, then tap **■**. The HTTP stream is cancelled immediately;
the assistant turn is finalized with SQLite status `cancelled` and displays the
**Stopped** label. Partial text and thinking are kept (not discarded), and the
composer returns to **↑**. Reopening the session shows the same partial answer.

## 4. Renderer-crash recovery mid-stream

Start a long answer, then open **☰ → Diagnostics → Simulate Renderer Crash**
(Spike 1 section). The WebView is replaced and reattaches under a fresh
`client_epoch`; **onPageFinished is guarded so one load cannot attach twice**.
Expected result: the partial text reappears from the daemon/`AppSnapshot` replay
and the generation continues inside the foreground-service daemon, with new
deltas arriving in the reattached view. `client_epoch` in Diagnostics must
advance by **exactly 1** per crash (e.g. `2 → 3`, never `2 → 4 → 6`).

## 5. IME open / close and viewport clipping

With a multi-message session in **Chat** and again in **Terminal**:

1. Tap the composer input to open the keyboard and type/scroll through several
   messages (and terminal lines). Nothing may bleed into or behind the opaque
   top header, nothing may peek under the floating composer, and there must be
   no white or blank gap at any point in the animation.
2. Dismiss the keyboard (back / hide IME). The scroller must return to its full
   clipped height with a dark `#0D0F10` / `#111315` background from frame 0 —
   no white flash on the first paint, on rotation or on shell restart.
3. Check both portrait (360–430 px) and landscape: the header's three controls
   remain tappable with no clipping.

## 6. Markdown code blocks

Ask for a fenced code block with one very long line (e.g. a long URL or a
compressed one-liner). The `<pre><code>` block must have `overflow-x: auto` and
`max-width: 100%`: drag the line horizontally inside the block without widening
the chat viewport or clipping the text. Tap the compact **Copy** button in the
block header and confirm the code (without the wrapper) lands on the clipboard.

## 7. Terminal key bar

Switch to **Terminal** and wait for the PRoot shell (seccomp on by default). The
single-row accessory bar above the keyboard offers **Esc**, **Tab**, **Ctrl**,
**↑**, **↓**, **←**, **→**, **Restart**:

1. Tap **Ctrl** (sticky modifier) then `C` to send `Ctrl+C` and interrupt a
   foreground job; the modifier clears after use.
2. Tap **Restart** to respawn the shell. `term.reset()` + `scrollToBottom()` +
   `fitAddon.fit()` and a fresh `TIOCSWINSZ` must leave a clean, correctly sized
   terminal. Repeat after rotating the device.
3. Arrow keys and **Esc** must reach the shell and restore xterm focus after
   each tap.

## 8. Where every Spike 1/2 control lives

All of them are in **☰ → Diagnostics**; none were dropped when the stress
homepage was replaced.

| Section | Controls / readouts |
| --- | --- |
| Build & transport | FPS, msg/s, credits KiB, `epoch`, dropped, MB/s, latency, `sha <BUILD_SHA>`; drawer footer shows `ui <sha> · daemon <sha>` |
| Spike 1 — WebMessagePort | **Chat 1k tok/s**, **PTY flood**, **Stop**, **Simulate Renderer Crash**, plus the stress runner view |
| Spike 2 — PRoot / PTY / PPK | HUD strip (`page`, `seccomp`, shell pid/pgid, `desc`/peak/tracer, `zombies`, `SIGKILL`, `bg cpu`, `FGS`, `battery`, exit/setup/teardown lines); checkbox **PROOT_NO_SECCOMP=1 (seccomp off)**; **Spawn / Restart Shell**, **Verify Env**, **Nested + Kill Test**, **PPK Stress (20)**, **BG Tick Job**, **Battery Exemption**, **Open Terminal** |

The full gate-by-gate Spike 2 procedure (env verify, nested+kill, PPK stress,
BG tick, renderer recovery, Battery Exemption) remains in
[`docs/SPIKE2.md`](SPIKE2.md).

## 9. Known deferral: WakeLock and background generation

A generation running in the background **without a live PTY session does not
hold the `mesa:pty` partial WakeLock**. The FGS daemon keeps the stream and its
SQLite updates alive, but the session-bound WakeLock is deliberately deferred so
Spike 2's deterministic `killpg` teardown and WakeLock release gate stay
unchanged. Do not read a background-only generation as a regression of that
gate — use a live shell session when checking FGS/WakeLock behavior.

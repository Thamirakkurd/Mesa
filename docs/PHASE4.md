# Phase 4 — Unified Build (Stress-Test Fixes, Supercharged `mesa-pilot`, Quota Efficiency, Files/Preview, Voice, Local GGUF, Search/Fork/Telemetry)

Baseline: `d5e43d2` (Release v5.0.10). Implemented in Sections 1–12 of the
Phase 4 pass; this document is Section 12. Companion text:
[`ARCHITECTURE.md`](../ARCHITECTURE.md) §6 and the Phase 4 subsection of
[`AGENTS.md`](../AGENTS.md). The CI gates below run in
`.github/workflows/ci.yml` — this project is phone-first, so no gate is run
locally; compilation, tests and packaging are verified only by CI.

## User-authorized scope change

The user explicitly authorized Phase 4, superseding the Phase 3B statement
that Mesa had no Files screen and no cleartext `network_security_config`,
and raising the API tool-loop default cap from 15 to **40**
(**10..=100** in Settings):

1. **GitHub auth injection** — with a vault GitHub token, PRoot commands,
   Terminal sessions and the `agy`/`claude`/`dsh` harnesses receive
   `GH_TOKEN`/`GITHUB_TOKEN`, `GIT_TERMINAL_PROMPT=0` and a `0755`
   `GIT_ASKPASS` helper that reads the token from the environment. The token
   is never written to `.git/config`, a guest file, SQLite or logs.
2. **Supercharged `mesa-pilot`** — stdin-streamed APK install, ≤4 FPS burst
   capture with contact sheets, closed-loop CI/release/install tools,
   live progress (Android 16 Live Update + opt-in overlay pill) and
   automatic return to Mesa on turn end. A follow-up hardening pass
   (Sections BG 1–9; [`docs/reports/PILOT_BACKGROUND_ROOT_CAUSE.md`](reports/PILOT_BACKGROUND_ROOT_CAUSE.md))
   made background execution reliable: one persistent sentinel-framed
   `rish` shell warmed up while foregrounded (zero new Binder handshakes
   while backgrounded), structured phase/elapsed/FGS/stderr diagnostics,
   a bounded `ui_snapshot` for animated apps, a priority `return_to_mesa`,
   the FGS/WakeLock keep-alive during runs, `uninstall_app` +
   signature-mismatch replace behind the `mesa_core::pilot_safety`
   protected-package blocklist (19 tools total; `long_press` later made it 20), and a zero-token
   **Test Background Pilot** self-test in Settings.
3. **Quota efficiency** — deterministic prompt prefixes with up to 4
   ephemeral `cache_control` breakpoints, 720px/JPEG-72 screenshots,
   image pruning to the last 2 image turns, 6 KiB head+tail tool outputs,
   rolling 6-turn tool digests, deterministic commit messages.
4. **Files + Preview screens** — `.gitignore`-aware explorer, code viewer /
   Quick Edit, and a Preview sheet for PRoot `localhost` dev servers. The
   **only** cleartext allowance is the domain-scoped
   `preview_network_security.xml` (`localhost`/`127.0.0.1` only,
   deny-by-default base), exercised solely by `PreviewActivity` after
   Rust-side loopback validation. The transport stays `WebMessagePort`-only.
5. **Voice-to-prompt** — composer mic via the thin `SpeechShim`; Android
   recogniser by default, opt-in PRoot `whisper-cli` when installed.
6. **Local GGUF provider** — keyless OpenAI-compatible `llama-server` on
   `127.0.0.1:9931`, managed on demand from Rust. The binary and models are
   **never** bundled in the base APK `jniLibs`; they are fetched into
   app-private/PRoot storage at runtime.
7. **Search / Fork / Export / Telemetry** — FTS5 search (Schema **V17**,
   `LIKE` fallback), Fork-from-here branch sessions, Markdown export and
   per-turn USD (`$0.0000`) telemetry (Schema **V16** `usage_events`).

Strict invariant preserved throughout: 100% of logic stays in Rust
(`mesa-core`, `mesa-proto`, `mesa-runtime`, `mesa-ui`). Kotlin gains only
thin OS shims (`PilotProgressNotifier`, `PilotOverlay`, `SpeechShim`,
`PreviewActivity`) rendering Rust state strings and forwarding OS
callbacks — no HTTP client or business logic in Kotlin. `mesa-core`
remains pure synchronous Rust (zero `tokio`/`reqwest`/`jni`).

## What shipped (Sections 1–11)

| Pass section | Shipped surface (commit) |
|---|---|
| 1 | GitHub env injection into every PRoot launch (`LaunchOptions.extra_env`, `git/auth_env.rs`); tool-loop cap 40 (`10..=100`, Settings stepper, inline **Continue**); transient retry ×2 (`1s`, `2.5s`); `\n\n` iteration separator; checkpoint bar stacked below the message with `1 file`/`N files`. (`79a897b`) |
| 2 | Schema **V15** `messages.tool_trace`; persisted compact tool-call/result turns replayed into history so Continue and follow-ups remember them; collapsible inline tool pills; clean `thinking`. (`e57f217`) |
| 3 | `mesa-pilot` core: guest→host path translation, stdin `install_apk` with `dumpsys` version verify, serialized `rish` (`60s` install / `20s` capture), `get_current_activity`, `wait_for_ui`, `return_to_mesa` (fully-qualified activity for the dev flavor). (`57a5a94`) |
| 4 | `capture_burst` (`0.5..=4.0` fps, `screenrecord` SIGINT stop, `trigger_action`, frame dedup, 2×2 timestamped contact sheets, timed-screencap fallback); screenshot defaults `max_width 720` / JPEG `72`; image-bearing tool results in all three provider dialects. (`9fe6b66`) |
| 5 | Closed-loop CI tools `ci_trigger_or_watch`, `ci_create_release`, `ci_download_and_install_apk`; `PILOT_CONTRACT` in the workspace prompt plus the always-active built-in `mesa-pilot-workflow` skill synced to `agy`, `claude`, `dsh`. (`e365fd8`) |
| 6 | Live pilot progress: Android 16 `Notification.ProgressStyle` Live Update (Stop / Back to Mesa), opt-in `TYPE_APPLICATION_OVERLAY` pill hidden during captures; `PilotStatusUpdate` events; automatic return to Mesa on turn complete/error/cancel (`pilot_left_mesa`). (`981232f`) |
| 7 | Quota engine (`provider/quota.rs`): cache breakpoints (≤4, never on images), history image pruning (last 2), ANSI-stripped head+tail truncation (default 6 KiB), rolling tool digests (last 6), compact `[e1] Button "Export" (540,1820)` snapshots, deterministic commit messages; Settings **Quota Saver** panel. (`fee43bc`) |
| 8 | Files explorer (`.gitignore` aware, Git badges, safe `safe_join` containment), code viewer with line numbers/search/highlighting/Quick Edit (mtime-guarded writes), Preview sheet with `/proc/net/tcp` port detection and console capture. (`3b24675`) |
| 9 | Voice-to-prompt: composer mic, `SpeechRecognizer` partials as ghost text, final transcript appended via pure `append_transcript`; opt-in local `whisper-cli` path. (`9c8cd48`) |
| 10 | Local GGUF provider: on-demand `llama-server` install (apt or pinned SHA-verified b5200 archive into `/root/.local/bin`), health check, ctx 4K/8K/16K, idle auto-stop, resumable Hugging Face model downloads, `local-gguf` provider across Chat/Orchestrator/Table. (`1fa0c85`) |
| 11 | Schema **V16** `usage_events` + **V17** FTS5 (`messages_fts`, triggers, `LIKE` fallback); drawer search with jump-to-message; Fork from here; Markdown export; USD pricing (`pricing.rs`, `$0.0000`, billing classes) with per-turn footers and Settings **Usage & Quota**. (`3048ae6`) |
| BG 1–9 | Background-Shizuku hardening pass: root-cause report (`docs/reports/PILOT_BACKGROUND_ROOT_CAUSE.md`); pure sentinel framing + structured `PilotError` (`pilot/framing.rs`); persistent `rish` shell with concurrent draining and self-healing recycle (`pilot/persistent.rs`); every pilot call routed through the one lane, warm-up on Check Shizuku/first call/`launch_app`, priority `return_to_mesa`; real diagnostics + bounded `timeout 6` `ui_snapshot` with non-fatal animated-app notice; FGS/WakeLock pilot-active keep-alive (thin Kotlin); `uninstall_app` (19th tool), signature-mismatch replace and the protected-package blocklist (`mesa-core/pilot_safety.rs`); zero-token **Test Background Pilot** (`pilot/selftest.rs` + Settings button); this documentation/contract/audit section. (`f8811dc`, `8dedd4d`, `5ee74d3`, `2954be0`, `4a79f0c`, `762c142`, `ee4b60f`) |

## Key contracts

- **Tool-loop persistence (V15).** `tool_trace` stores iterations JSON
  (`text`, `calls[]`, capped `results[]`); results never carry base64
  image payloads — images live in the live request only, and replay prunes
  all but the last 2 image-bearing turns to a path placeholder.
- **Prompt caching.** System text and tool order are deterministic (MCP
  tools sorted by name, builtins first); breakpoints are attached to the
  last system block, last tool and newest user turn only (≤4, never on an
  image part) for Anthropic and cacheable OpenRouter/gateway models.
- **Pilot install.** `pm install` only ever targets
  `/data/local/tmp/mesa-pilot-install.apk`; bytes stream over `rish` stdin
  from the host UID (or upload in 48 KiB base64 chunks on the persistent
  shell). All `rish` calls serialize behind one mutex over the single
  persistent shell. On `INSTALL_FAILED_UPDATE_INCOMPATIBLE`, retry with
  `replace_on_signature_mismatch=true` or call `uninstall_app`; protected
  packages (Mesa, Shizuku/Shevery, `com.android.*`, `android`) are refused
  by `mesa_core::pilot_safety` in Rust, non-overridably.
- **Return to Mesa.** The component is `<app_id>/com.thamir.mesa.MainActivity`
  (fully qualified — the dev flavor `com.thamir.mesa.dev` has no
  `.MainActivity` of its own). The priority path waits briefly for the
  lock, cancels a stuck holder (shell recycle), then falls back once to a
  fresh per-call runner; failures carry structured diagnostics, not a
  bare `bool`. Auto-return fires exactly once per turn that left Mesa, on
  completion, error or user cancel.
- **Token hygiene.** The GitHub token travels only as environment and to
  `api.github.com` (redirect-stripped); pilot CI results redact it. Raw API
  keys remain only in the AndroidKeyStore vault and daemon memory.
- **Files containment.** `safe_join` rejects absolute paths, `..` escapes
  and symlinks resolving outside `/workspace/<project>`; Quick Edit writes
  are mtime-guarded.
- **Preview cleartext.** Loopback-only, domain-scoped, `PreviewActivity`
  only, after Rust-side `normalize_preview_url` validation.
- **Telemetry honesty.** Subscribed harnesses and local/free models report
  `$0.00 (Subscription|Free|Local)`; only metered provider tokens are
  priced, via the configurable prefix rate table (`pricing_overrides`).

## CI verification matrix (Section 8 of the pass)

`cargo test --workspace` covers, among 642 `#[test]` functions: pilot path
translation, stdin install command, `dumpsys`/`mResumedActivity` parsing,
fps clamping, dedup + contact-sheet stitching, `return_to_mesa` crafting
and `leaves_mesa` tracking, sentinel framing/exit parsing, concurrent
stdout/stderr draining, timeout respawn without mutex poisoning,
`ui_snapshot` timeout fallback keeping follow-up calls alive, the
protected-package blocklist and signature-mismatch uninstall+retry,
the background self-test timeline, `github_env`/`ASKPASS` injection, cache
breakpoints (incl. never-on-images), image pruning, head+tail truncation,
compact snapshots, rolling digests, tool-loop persistence/cap/retry/
separator and `files_label`, Files containment + `.gitignore` + proc-net
port parsing + preview-URL normalisation + stale-write rejection,
`llama-server` args + idle-stop maths, FTS5 search/triggers, fork fidelity,
Markdown export golden shape, and USD cost/cache-hit/billing maths.

Static gates in CI: `cargo fmt --check`, clippy `-D warnings` (native +
WASM + NDK), `cargo deny check bans`, `scripts/check-core-purity.sh`
(`mesa-core` zero `tokio`/`reqwest`/`jni`), JNI symbol check (including
`nativePilotAction`, `nativePreviewConsole`, `nativeSpeechEvent`), signed
`mesa-arm64.apk` + `mesa-dev-arm64.apk` with `apksigner verify`,
`scripts/check-16kb.sh` (`llvm-readelf`/`zipalign -P 16`) and
`scripts/check-apk-contents.sh`, publishing `SHA256SUMS.txt`.

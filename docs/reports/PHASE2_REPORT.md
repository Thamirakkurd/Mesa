# Phase 2 implementation report

Baseline: Phase 1 build `85a17e0` (Android 16, ARM64, 16 KB page-aligned).

## Sections

1. **Provider/model routing & overflow.** Model pills now reflect the
   authoritative `(provider_id, model_id)` of a message; header selection and
   thinking changes emit `SetSessionModel`, are validated against known
   providers, and persist to the session row. Settings rejects enabled
   providers with no model and custom providers with no base URL. Markdown
   code blocks, tables and assistant bubbles scroll horizontally without
   widening the chat column.
2. **OpenCode Go & error surfacing.** `PROVIDER_IDS` is five; V3 widens the
   provider CHECK constraint and seeds OpenCode Go. Gateway routing resolves
   Anthropic/OpenAI/Gemini adapters by base URL, appends custom headers and
   sets the OpenCode session/User-Agent headers. Model refresh hits the
   provider `/models` endpoint (cap 200) and emits `Notice`. HTTP failures now
   include status, reason and a shortened detail line.
3. **Gemini Google sign-in.** Kotlin Custom Tabs + PKCE loopback flow stores
   `gemini_oauth` in the AndroidKeyStore vault; OAuth client settings live in
   daemon memory only. Rust refreshes tokens with a 60 s skew, injects bearer
   headers, omits `x-goog-api-key` under OAuth and supports sign-out with
   best-effort remote revoke. `ProviderInfo` exposes account email and
   `oauth_available` only.
4. **Projects.** V4 adds `projects`, a nullable `sessions.project_id` and an
   index. Sync CRUD lives in `mesa-core`; the actor handles project commands,
   slugifies names into an app-private workspace and guards deletion with a
   canonicalized prefix check. The drawer switcher scopes sessions, and the
   terminal bind-mounts the workspace with the project as guest cwd.
5. **Ubuntu rootfs.** `sha2`-verified, resumable HTTPS download from the
   official `SHA256SUMS`, staged extraction with an Ubuntu-specific validator,
   progress frames and snapshot state, a toolchain script for git/curl/ripgrep/
   node, and launcher support for bash + `/workspace` binds. Existing Alpine
   preflight and `seccomp: on` are unchanged; host tests never touch the
   network.
6. **Git.** Project-scoped Status/Log/Fetch/Pull/Push/Commit/Clone run through
   the PRoot launcher. PATs are stored only in the AndroidKeyStore-backed
   `git_pat` slot and injected through `GIT_CONFIG_*` environment variables of
   a short-lived child; the UI receives only `has_git_pat`. Guest scripts report
   their exit code via `@@MESA_EXIT <code>` because the daemon reaps with
   `waitpid(-1)`. The Git sheet is reachable from the drawer and Diagnostics.
7. **Docs & gate.** `AGENTS.md` scope updated for Phase 2, `docs/PHASE2.md`
   added, and this report records the static-only verification status.

## Invariants preserved

- `mesa-core` remains synchronous: no `tokio`, `reqwest`, `jni`, `nix`,
  `dioxus` or `mesa-runtime` references; `sha2` is runtime-only.
- `mesa-ui` depends only on `mesa-proto`, never `mesa-core`.
- All raw keys, OAuth tokens and PATs stay in AndroidKeyStore/daemon memory;
  SQLite, logs, frames and WebView storage carry booleans/status only.
- Spike 1/2 and Phase 1 passes (dark frame 0, transparent bars, epoch recovery,
  PTY teardown, FGS survival, PPK telemetry, Diagnostics controls) are intact.
- Wire enum variants are append-only; postcard indices for existing variants
  are unchanged.

## Verification status

No compiler or test runner was invoked locally, per the phone-first rule.
Checks performed were static only: `git diff --check`, symbol/import audits,
crate-purity greps, line-width inspection, base64 expectation cross-check,
`bash -n` over tracked shell scripts, `node --check` over tracked JavaScript and
a manual review of the CI workflow diff (PyYAML is not installed locally, so
the YAML parse check was unavailable). The CI workflow is the gate:
`cargo test --workspace`, clippy/fmt, `cargo tree -p mesa-core` purity, NDK
cross-compilation, WASM bundle, APK assembly and 16 KB page alignment.
Expected APK artifact: `mesa-phase2-arm64-v8a`.

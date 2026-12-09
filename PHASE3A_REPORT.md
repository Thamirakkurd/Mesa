# Phase 3A implementation report

Baseline: `af186d5` (Phase 2). Target: `com.thamir.mesa`, Android 16 ARM64,
16 KB page-aligned, signed release builds with an in-app self-updater and two
in-app CLI harnesses (`agy`, `claude`).

## Signing

`scripts/setup-signing.sh` was created (mode 755, `set -euo pipefail`,
`umask 077`, private `mktemp -d` with an `EXIT` trap) and executed once on
`2026-12-09`. It provisioned all four repository secrets on
`Thamirakkurd/Mesa`:

- `MESA_KEYSTORE_B64`
- `MESA_KEYSTORE_PASS`
- `MESA_KEY_ALIAS`
- `MESA_KEY_PASS`

A second run exited 0 without touching them (idempotence verified). No keystore
bytes, Base64 string or password were written to the repository, stdout, CI
logs or this report.

Public signing certificate SHA-256 fingerprint (safe to record):

```
SHA256: FD:22:EB:C2:31:59:DD:AE:32:60:AA:B1:6C:5C:78:0F:E7:BF:36:AC:2F:63:5D:06:EF:5E:42:73:F0:E1:CE:8E
```

**Risk 1:** the release key exists only inside those GitHub secrets; the temp
directory was deleted on exit. Losing the secrets permanently breaks in-place
upgrades. Back them up out of band.

**Risk 2:** the installed v4.0.0 APK was signed with a throwaway CI debug key.
Moving to the release-signed build therefore requires a one-time uninstall
(which loses app data). Every later update installs in place through the
in-app updater.

## Commits and release

Phase 3A is committed on `main` (`1fed06a` checkpoint plus five CI-fix commits
through `4568b6d`) and released under tag `v5.0.0`, which points at `4568b6d`.
The tag push ran the two-stage pipeline (`48291928686`); all three jobs passed.

Release APK — **live**:
`https://github.com/Thamirakkurd/Mesa/releases/tag/v5.0.0`. It is a stable
(non-prerelease) release with `mesa-arm64.apk` (13.3 MB) and `SHA256SUMS.txt`
attached, version code `1047` and version name `5.0.0` recorded in the notes.
Because the version code is `1000 + run_number`, it sorts above every Phase 2
release and is picked up by the in-app updater. `apksigner verify --print-certs`
confirmed the APK's public certificate SHA-256 matches the fingerprint recorded
above, and the 16 KB ELF/APK alignment gates passed.

## Implementation summary

1. **OpenCode Go** — trailing `/` and `/v1` are stripped before Mesa appends
   `/v1/chat/completions`, `/v1/messages` or `/v1/models`; the catalog uses the
   eight OpenAI-compatible and two Anthropic-compatible lowercase ids;
   `qwen4-max` routes to OpenAI; gateway headers are unchanged.
2. **UI/git/PTY cleanup** — dead Gemini OAuth code and the notice are gone;
   code blocks scroll horizontally under touch; the drawer has **+ New
   project**; Clone in General creates and selects a project; guest group lines
   and `.hushlogin` silence the PRoot GID warnings.
3. **Signing/release** — `.gitignore` guards key files; `setup-signing.sh` is
   idempotent and provisioned the four secrets; Gradle and CI read them from
   the environment, stamp `0.5.<run>-<sha>` / `1000+run`, verify with
   `apksigner`, and publish signed releases.
4. **Updater** — GitHub Release parsing, SHA-256 verification, `host_request`
   to `PackageInstaller`, unknown-sources guidance, dark Updates UI and a
   non-blocking cold-start check with a drawer dot badge.
5. **CLI harnesses** — install/status/sign-in/sign-out inside Providers &
   Models, with the login URL kept in the actor and only `login_url_ready`
   sent to the UI; sign-in URLs open in a dark Custom Tab from an HTTPS
   allow-list.
6. **Harness chat** — V5 `harness_sessions` migration, tolerant NDJSON parsers,
   headless `stream-json` runners in the project workspace, `SIGINT → SIGTERM →
   SIGKILL` stop ladder, `--resume` persistence and the Re-authenticate button.
   The top picker lists ready harnesses after the API providers.

## Known on-device unknowns

- `agy`'s permission flag was first guessed as `--approval-mode`, which exits
  non-zero on 1.5.27; it is now replaced by `--mode=plan`,
  `--mode=accept-edits` and `--dangerously-skip-permissions` (for Mesa `auto`,
  because `--mode=auto` silently falls back inside PRoot). The verified NDJSON
  schema (`event`-discriminated, nested `step_update`/`result`) is captured as a
  byte-for-byte unit fixture in `harness/stream.rs`. Credential-path discovery
  remains in `harness/auth.rs`.
- Claude Code may refuse `bypassPermissions` while PRoot runs as uid 0. Mesa
  surfaces the error in chat and does **not** set `IS_SANDBOX` to bypass it.
- The Android `waitpid(-1)` reaper in `shell/reap.rs` can collect a child's exit
  status before `wait()` sees it. Install success therefore depends on the
  `MESA_HARNESS_OK` sentinel, and headless chat success depends on the NDJSON
  `result` event; a `wait()` error (`ECHILD`) is treated as "exited".
- `UPDATE_PACKAGES_WITHOUT_USER_ACTION` is a `signature|privileged` permission,
  so a sideloaded APK cannot hold it. On device Android normally falls back to
  requiring user action; `UpdateStatusReceiver` launches the returned
  confirmation `Intent`, so the in-place upgrade still completes without data
  loss. The `setRequireUserAction(USER_ACTION_NOT_REQUIRED)` call is therefore a
  best-effort optimisation, not a requirement for the install to succeed.

## CI gates that verify this work

`cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D
warnings`, `cargo test --workspace --exclude mesa-ui`,
`scripts/check-core-purity.sh`, `scripts/check-jni-symbols.sh`, `cargo deny`,
`apksigner verify --print-certs`, `llvm-readelf -l` and
`zipalign -c -P 16 -v 4`. All Rust/Android compilation happens in CI; none was
run locally.

## Final static audit (local, read-only)

| Check | Result |
|---|---|
| `bash -n scripts/*.sh` | PASS |
| `python3 -c "import yaml; yaml.safe_load(open('.github/workflows/ci.yml'))"` | PASS |
| `node --check crates/mesa-ui/static/mesa-bridge.js` | PASS |
| `git diff --check` | PASS |
| `git grep -nE "tokio\|reqwest\|jni" crates/mesa-core/Cargo.toml` | no matches (PASS) |
| Secret scan (private-key headers, base64 key blobs, inline passwords) | no matches (PASS) |
| `git ls-files \| grep -E '\.(p12\|jks\|keystore\|b64)$'` | no matches (PASS) |
| Kotlin `external fun` ↔ `Java_com_thamir_mesa_MesaNative_*` exports | 12/12 present (PASS) |
| `cargo test --workspace` / `cargo tree -p mesa-core` / `cargo fmt --check` | NOT RUN locally (phone-first rule); CI-only |

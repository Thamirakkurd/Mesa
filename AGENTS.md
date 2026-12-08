# AGENTS.md

## Source of truth

[`ARCHITECTURE.md`](ARCHITECTURE.md) is the source of truth for the `Mesa`
(`com.thamir.mesa`) repository. When this file and any other document disagree,
`ARCHITECTURE.md` wins. Read it before changing crate boundaries, the transport
layout, or the build pipeline.

## Phone-first rule: no local builds

This is a **phone-first** project. The only compiler is GitHub Actions. Never
run any of these locally, on this device or any host:

- `cargo` (including `cargo build`, `cargo check`, `cargo fmt`, `cargo test`,
  `cargo clippy`, `cargo tree`, `cargo deny`, and `cargo-ndk`)
- `rustc`
- `rustfmt`
- `cargo-ndk`
- `dx`
- `./gradlew` or `gradle`
- `cmake`

Never run `git commit` or `git push` from inside a work section; the harness
creates the checkpoint commit.

All compilation, lints, tests, NDK cross-compilation, WASM bundling, APK
packaging and signing happen in the two-stage `.github/workflows/ci.yml`
pipeline. Format Rust by hand to rustfmt defaults (4-space indent, max width
100, trailing commas in multi-line lists, `use` groups sorted
std → external → crate), because CI runs `cargo fmt --all -- --check` and
`cargo clippy --workspace --all-targets -- -D warnings`. Unused imports, unused
variables and long functions fail the build.

### Allowed local checks

Static inspection only:

- `git diff --check` (and reading `git diff`)
- grep / symbol audits (e.g. checking imports, JNI names, byte offsets)
- `node --check` for JavaScript
- `bash -n` for shell scripts
- `python -c "import yaml; yaml.safe_load(...)"` if PyYAML is available

If a change cannot be verified statically, say so explicitly rather than
attempting a local build.

## Crate purity invariants

- `mesa-core` is **synchronous only**. It must never depend on `tokio`, `jni`,
  `nix`, `dioxus` or `mesa-runtime`. CI enforces this with a hard
  `cargo tree -p mesa-core -e normal --prefix none` gate.
- `jni` and `nix` appear **only** in `mesa-runtime`, which wraps them.
- `dioxus` appears **only** in `mesa-ui`, which wraps it.
- `mesa-ui` must never depend on `mesa-core`: `rusqlite` (bundled SQLite)
  cannot build for `wasm32-unknown-unknown`.
- `deny.toml` bans these leaf wrappers only. It deliberately does **not** ban
  `tokio` globally, to avoid transitive false positives across the workspace.

Every crate's `Cargo.toml` contains `[lints] workspace = true`. The workspace
denies `clippy::too_many_lines`; the threshold is 120 lines (`clippy.toml`).
Keep functions small and split them early — do not approach the limit.

## Build artifacts and generated files

- `Cargo.lock` is produced by CI and uploaded as a workflow artifact; it is not
  maintained by hand.
- The Gradle wrapper is **not** committed. CI provides Gradle 8.14.3.
- `android/app/src/main/assets/` (the Dioxus/WASM bundle including xterm.js)
  and `android/app/src/main/jniLibs/` (`libmesa_daemon.so`) are generated in
  CI and are gitignored.

## Scope: Spike 1

Spike 1 exists to empirically prove three things on-device:

1. `WebMessagePort` (`TYPE_ARRAY_BUFFER`) streaming with credit-based
   backpressure.
2. 120 fps `WindowInsetsAnimationCompat` IME transforms that return
   `WindowInsetsCompat.CONSUMED`.
3. `onRenderProcessGone` crash recovery driven by `mesa-daemon` epoch fencing
   and snapshot/PTY-ring replay.

### Explicit exclusions (do not build yet)

- No PRoot, real PTY spawning, Ubuntu rootfs bootstrap, or CLI agent runners
  (Spike 2).
- No full Chat, Orchestrator, Table, Files or Skills product screens (Phase 1,
  after both spikes pass).
- No loopback `127.0.0.1` WebSocket fallback and no cleartext
  `network_security_config`. Spike 1 tests `WebMessagePort` first; keep the
  `Transport` trait abstract enough that a fallback can plug in later if
  Spike 1 fails on-device.

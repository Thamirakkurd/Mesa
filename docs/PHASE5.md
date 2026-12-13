# Phase 5: Draft UI Mode — Runbook & CI Checklist

Draft UI mode provides an isolated, opt-in UI iteration workspace for user
projects (Dioxus, Kotlin Compose, Kotlin Views). Mesa's own repository is not a
preview target and still compiles exclusively on GitHub Actions.

## Architecture Summary

- **Draft storage**: `<workspace_root>/.mesa-drafts/<project_root>/` with a
  private `.git` history (rev 0 = baseline copy, rev N = each AI turn) and
  `.mesa-harness.json` tracking Mesa-injected preview files.
- **Preview server**: loopback-only `127.0.0.1:<ephemeral>` GET server opened
  through the existing `OpenPreview` → `PreviewActivity` path (no Kotlin or JNI
  changes).
- **Three engines**:
  1. **Dioxus Live** (`dx serve` in Ubuntu PRoot)
  2. **Kotlin Translator** (pure-Rust synchronous approximate HTML/CSS/JS in `mesa-core`)
  3. **Kotlin Real Render** (on-device Gradle + ARM64 `aapt2` + `mesa-pilot` install/launch/screenshot)

## On-Device Verification Runbook

1. **Opt-in only**: Add or open a project in Mesa. Confirm Draft UI does **not**
   start automatically.
2. **Dioxus Live**:
   - Open the Draft UI sheet from the Files header or Menu project row.
   - Confirm framework detection (`Dioxus`), run toolchain setup, start Draft UI.
   - Open Preview (Phone / Tablet / Desktop / Fill viewports).
   - Ask chat to edit an `rsx!` element or style. Confirm the Live tab updates
     in **under 1 s**.
3. **Kotlin Compose (Translator + Real Render)**:
   - Open Draft UI for a Kotlin Compose project.
   - Confirm the Translator tab renders immediately ("Approximate · instant").
   - Ask chat to change a sheet slide direction (e.g. bottom → top). Confirm
     the Translator tab updates in **under 1 s** with updated CSS keyframes.
   - Tap **Accept Android SDK licenses** and run Real render setup. Confirm
     an incremental build installs `<appId>.mesadraft` via `mesa-pilot`,
     launches it, and updates the Real render tab screenshot.
4. **Revision history, Apply & Discard**:
   - Revert to an earlier revision in the Draft UI sheet and confirm the preview
     updates.
   - Tap **Apply** and confirm the real project repo receives **one** clean
     commit (`UI draft: <summary>`) with zero Mesa harness files.
   - Start a fresh draft, make an edit, tap **Discard**, and confirm `git status`
     in the real project repo is completely unchanged.

## CI Verification Matrix

- `cargo fmt --all -- --check`
- `cargo clippy --workspace --all-targets -- -D warnings`
- `cargo test --workspace` covering:
  - `mesa-proto`: roundtrip encode/decode of all Draft UI `ClientBody`,
    `DaemonBody` and `AppSnapshot.ui_drafts` frames.
  - `mesa-core`: Schema V18 migration & CRUD, framework detection, change
    classifier, and Kotlin translator fixtures (Compose Scaffold/LazyColumn,
    slide-direction swap, theme colour, XML layout).
  - `mesa-runtime`: `scoped_workspace_bind` for `.mesa-drafts/<name>`,
    `draft_status` read-only tool, Dioxus script/arg builders, Gradle init
    script/arg builders and cancellation.
  - `mesa-ui`: `model/ui_draft.rs` state reducer tests.
- `scripts/check-core-purity.sh` (`mesa-core` has zero `tokio`/`reqwest`/`jni`).
- `cargo deny check`.
- Zero Kotlin or JNI changes.

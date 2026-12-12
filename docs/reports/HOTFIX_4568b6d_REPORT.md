# Hotfix `4568b6d` — implementation report

Scope: the seven sections applied on top of build `4568b6d`. The governing rule
for the whole hotfix is the strict Rust boundary: `mesa-core`, `mesa-proto` and
`mesa-runtime` own 100% of application logic; the Android layer is a minimal OS
boundary shim. No tool loop, orchestrator or skills registry was added.

## 1. Android shell audit

Every Kotlin source under `android/app/src/main/java/com/thamir/mesa/` was read
and classified. The audit found no HTTP client, no URL/JSON parser, no checksum
code and no downloader anywhere in the shell. The only logic that had leaked
into Kotlin was the rootfs bootstrap orchestration (Section 1 moved it into
Rust); what remains is staging of the APK asset plus the JNI call.

| File | Role | Verdict |
| --- | --- | --- |
| `RootfsInstaller.kt` | Stages the bundled Alpine rootfs APK asset into `cacheDir` and calls `nativeBootstrapShell` on a background thread. | **Moved to Rust (Section 1)** — marker/version check, native-library checks, extraction and launcher configuration now live in `bootstrap.rs` behind `jni_bootstrap.rs`. Kotlin only stages the asset. Thin shim. |
| `UpdateInstaller.kt` | Streams a Rust-verified APK into a `PackageInstaller` session and reports the non-secret result. | PackageInstaller shim only; the incoming path is canonicalized and allow-listed under `filesDir/updates`. No download, no SHA-256, no release parsing. |
| `UpdateStatusReceiver.kt` | Receives the `PackageInstaller` commit broadcast and forwards status/confirmation intent. | PackageInstaller shim only; no business logic. |
| `ProviderKeyStore.kt` | AES-GCM encrypt/decrypt of provider keys via the hardware-backed AndroidKeyStore into `filesDir/provider_keys.enc`. | AndroidKeyStore shim. Keys never reach SQLite, logs, WebView or a daemon frame (only `has_api_key` is signalled). |
| `MainActivity.kt` | WebView host, edge-to-edge dark bars, lifecycle reporting, renderer recovery, `open_url` host request. | WebView host plus Custom Tab with a host allow-list (`accounts.google.com`, `claude.ai`, `console.anthropic.com`), HTTPS-only. No URL parsing beyond scheme/host validation and no token handling. |
| `MesaService.kt` | Foreground service lifecycle; starts/stops the native daemon, routes frames and host requests, loads decrypted keys. | FGS lifecycle shim only. |
| `SessionKeeper.kt` | Partial WakeLock + ongoing notification tied to the active-session count. | FGS lifecycle shim only (OS primitives). |
| `PortBridge.kt` | Owns the binary `WebMessagePort`, posts frames, measures contention and forwards host requests. | Transport only (`WebMessagePort` `TYPE_ARRAY_BUFFER`); no frame interpretation. |
| `HostStatusProbe.kt` | Battery-optimization state and `ApplicationExitInfo` kill telemetry for the HUD. | OS telemetry only. |
| `InsetsBridge.kt` | Pushes system-bar/IME insets to the WebView as CSS pixels. | OS telemetry only. |
| `FrameMonitor.kt` | Choreographer frame/jank counter for the IME stress test. | OS telemetry only. |
| `MesaNative.kt` | `external fun` declarations mapping to `Java_com_thamir_mesa_MesaNative_*` Rust exports. | JNI facade (declarations only, no implementation). |

Already in Rust before this hotfix, and left there: the update check and release
parsing (`mesa-runtime/src/update/`), the APK download and SHA-256 verification
against `SHA256SUMS.txt`, and the Ubuntu rootfs download/extraction. Section 1
did **not** newly implement download/extraction; it pulled the surrounding
bootstrap decisions (marker, native-library checks, launcher config) out of
`RootfsInstaller.kt` so that Kotlin now only stages the asset.

`mesa-core` purity is unchanged: its manifest lists only `futures-core`,
`mesa-proto`, `rusqlite`, `serde`, `serde_json`, `thiserror` (plus `tempfile` as
a dev-dependency) — zero `tokio`, `reqwest` or `jni`.

## 2. Root causes and fixes

1. **CRLF bug in `strip_ansi`.** The sanitizer treated every `\r` as a terminal
   overwrite, so CRLF line endings from the harness collapsed lines and broke
   wrapped-URL reconstruction. `strip_ansi` now drops `\r` only when it is the
   first byte of a CRLF pair (a line ending) and preserves overwrite semantics
   for bare `\r`; covered by `strip_ansi_keeps_crlf_line_endings`.
2. **Bare `exec agy` in the login script.** The login script relied on the guest
   `PATH`, which the PRoot shell may not export, so status probes produced
   `exec: agy: not found` in Setup log. `login_script` now guards with `-x` on
   the absolute `/root/.local/bin/<bin>`, launches it by absolute path, and
   keeps `which` / `--version` probes silent; Sign-in stays disabled until the
   binary is installed.
3. **Install state inferred from `state` instead of an `installed` flag.** A
   non-installed harness in a non-idle state could look ready. Section 4 added
   an explicit boolean `installed` to the harness state/proto and gated the
   login controls on it, so the UI no longer infers installation from a status
   string.
4. **Ubuntu `resolv.conf` symlink to systemd's stub resolver.** Inside PRoot the
   symlink is dangling, so `apt-get update` failed with
   `Temporary failure resolving 'ports.ubuntu.com'`. `ubuntu/guest_net.rs`
   unlinks a missing/symlinked/empty `resolv.conf` and writes a real file with
   `nameserver 8.8.8.8` and `nameserver 1.1.1.1`. The same module now also
   writes a minimal `/etc/hosts` (`127.0.0.1 localhost` plus the IPv6 loopback
   aliases) whenever the file is missing, symlinked, unreadable or has no
   `localhost` mapping in any non-comment line, so CLI OAuth loopback callbacks
   resolve locally instead of falling through to public DNS. A valid,
   user-edited `hosts` file is never clobbered. `ensure_guest_network` also
   writes `etc/apt/apt.conf.d/99mesa-proot`, passes `-o DPkg::Lock::Timeout=60`
   to `apt-get`, and serializes installs through the `GuestJobs` tokio mutex.
5. **`/releases/latest` 404 with no non-prerelease release or a private repo.**
   `latest` returns 404 when only prereleases exist or the token cannot see the
   repo. The updater now falls back to `/releases?per_page=1`, reports
   `No published releases yet` when empty, attaches the stored PAT only to
   `api.github.com`, and returns a clear private-repo hint otherwise. CI now
   publishes a non-draft `--latest` release and verifies it after publishing.

The on-device "Antigravity could not reach Google" report came from v5.0.0,
before the guest DNS fix (item 4) shipped, so it does not reflect the hotfix
build: it must be re-tested there using the guest-network checks in
`docs/PHASE3A.md`.

**Pre-push audit (Sections 1–2).** The pre-push audit made three
behaviour-preserving fixes: the `manual_pattern_char_comparison` clippy warning
in `harness/oauth_url.rs` (`trim_end_matches(|ch: char| ch == '.' || ch == ',')`
became `trim_end_matches(['.', ','])`); a duplicate `Starting login…` fallback
in `mesa-ui/src/components/harness.rs` that repeated the status
`session/harness_ops.rs` already sets on the same card; and reducing the API
surface of module-private helpers — `MAX_URL_LEN`, `is_url_char`, `osc8_urls`,
`validate_login_url`, `stitch_wrapped_url`, `PromptRule`, `rules_for` and
`GUEST_BIN_DIR` — from `pub` to private so the workspace's `-D warnings` gate
does not flag them as dead code.

## 3. Test inventory (mapped to the verification items)

All tests are Rust unit tests in `mesa-runtime` (`cargo test --workspace
--exclude mesa-ui` in CI).

| Verification item | Tests |
| --- | --- |
| 1. OSC-8 hyperlink extraction (`\x1b]8;;https://...\x07`) | `harness/oauth_url.rs`: `osc8_links_yield_exact_https_urls`, `incomplete_osc8_waits_for_its_terminator` |
| 2. Multi-line wrapped Google/Claude OAuth URL stitching across ANSI + box-drawing | `harness/oauth_url.rs`: `wrapped_google_url_stitches_exactly`, `boxed_claude_url_stitches_exactly`, `scanner_waits_for_a_complete_line_before_stitching`, `rejects_embedded_prefixes_and_non_https_schemes`, `oversized_candidates_are_rejected`; `harness/ansi.rs`: `strip_ansi_removes_csi_osc_and_cr_overwrites`, `strip_ansi_keeps_crlf_line_endings` |
| 3. `resolv.conf` symlink replacement, guest `hosts` repair + apt mutex serialization | `ubuntu/guest_net.rs`: `symlinked_resolv_conf_is_replaced_by_a_regular_file`, `empty_resolv_conf_is_repaired_and_valid_file_is_left_alone`, `missing_hosts_is_written_with_localhost`, `valid_hosts_file_is_left_alone`, `symlinked_hosts_is_replaced_by_a_regular_file`, `apt_conf_is_written_once`, `guest_jobs_serialize_installs` |
| 4. Updater 404 fallback to `/releases?per_page=1` | `update/fetch.rs`: `falls_back_to_release_list_on_404`, `double_404_without_pat_asks_for_one`, `empty_release_list_is_no_releases`, `asset_get_only_sends_pat_to_api_host`; `update/release.rs`: `release_list_skips_empty_and_draft_entries`, `release_list_returns_the_first_published_entry`, `parses_a_marked_release_and_its_assets` |

Supporting coverage for the related fixes: `harness/prompts.rs` (`agy_login_prompt_fires_once`, `split_needle_still_fires`, `claude_theme_and_login_prompts_each_fire_once`, `claude_continue_prompt_fires_once`, `unrelated_output_fires_nothing`) and `bootstrap.rs` (`missing_lib_names_the_native_library`, `current_marker_and_executable_busybox_mean_no_bootstrap`, `needed_rootfs_without_staged_archive_is_an_error`, `staged_rootfs_is_extracted_and_launcher_is_proot`).

## 4. Verification policy — nothing compiled locally

**No code was compiled, run or tested locally.** Per the phone-first rule, no
`cargo`, `rustc`, `rustfmt`, `gradle`, `./gradlew` or `cmake` was invoked. Local
verification was static only: reading `git diff`, YAML parsing of `ci.yml`,
symbol/name greps, `bash -n` on the new CI step, and `git diff --check`.

All compilation, lints and tests run in the two-stage `.github/workflows/ci.yml`
pipeline:

- `cargo test --workspace --exclude mesa-ui` (the inventory above) and WASM UI
  clippy;
- `bash scripts/check-core-purity.sh` (the hard `cargo tree -p mesa-core` gate:
  zero `tokio`, `reqwest`, `jni`);
- `cargo clippy --workspace --exclude mesa-ui --all-targets -- -D warnings` and
  `cargo fmt --all -- --check`;
- the 16 KB page-alignment gates (`check-elf-align.sh`, `check-16kb.sh`,
  `check-apk-contents.sh`, `check-jni-symbols.sh`), signing verification via
  `apksigner verify --print-certs`, non-draft release publish, and the new
  "Verify published release" step.

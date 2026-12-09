# Hotfix `948b4e7` — implementation report

Scope: Sections 1–8 of the CLI-auth hotfix on top of build `948b4e7`. The strict
invariant holds: 100% of CLI probing, auth detection, PTY state machines and
environment setup stay in Rust (`mesa-runtime` / `mesa-proto` / `mesa-ui`). No
new Kotlin or Java logic, no tool loop, orchestrator or skills registry.

## Root causes

1. **Guest environment drift.** Install/login probes and headless chat runs did
   not inherit the exact `HOME=/root` / XDG config/data layout of the
   interactive Terminal tab, and the guest `PATH` omitted `/root/.local/bin`.
   The same CLI could work in one tab and appear missing or signed out
   everywhere else.
2. **Auth inferred from Mesa's own bookkeeping.** Sign-in state came from the
   in-app "login finished" marker rather than the credentials the CLIs actually
   write, so a login completed from the Terminal was invisible and a stale
   marker claimed a signed-in CLI was ready.
3. **Installed harnesses hidden from the picker.** The header dropdown listed a
   harness only when its state was `Ready`, so an installed but unverified
   `agy`/`claude` disappeared completely instead of being selectable with a
   subtle `unverified` tag.
4. **First-run wizards and screen repaints unhandled.** `agy 1.5.27` shows
   color scheme, Terms, login method, project trust and telemetry prompts;
   pressing Enter while `> Previous` was highlighted looped backwards, trust
   stalled login, there were no `◀`/`▶`/`Tab` keys in the login bar, and
   full-screen clear/redraw ANSI sequences stacked duplicate screens in Setup
   log.
5. **Launchers looked uninstalled and were not on the default PATH.** Both CLIs
   symlink versioned launchers into `~/.local/bin` with absolute guest targets;
   host-style `is_file` checks treated those links as missing, the interactive
   shell was not a login shell, and `/usr/local/bin/{agy,claude}` links were
   never created.

## Changes per crate

- **`mesa-runtime`**
  - `shell/launch.rs`: one `ExecPlan` for Terminal, probes and headless runs —
    `GUEST_PATH` with `/root/.local/bin` first, `HOME=/root`, `XDG_CONFIG_HOME`,
    `XDG_DATA_HOME`, `XDG_CACHE_HOME`; `/bin/bash -l` with `/bin/sh` fallback.
  - `harness/guest_path.rs` (new): guest-namespace symlink resolution
    (`guest_is_file`, 16-hop cap) and `ensure_cli_symlink` for
    `/usr/local/bin/{agy,claude}`; `harness/spec.rs` creates those links in
    `install_script` and no longer contains credential probes.
  - `harness/auth.rs` (new): name/size-only credential scan across the five
    `agy` dirs plus `claude` credential/config paths, one bounded 1 MiB
    `.claude.json` `oauthAccount` presence check, `<id>.verified` /
    `agy.signed_in` / `<id>.signed_out` markers, and the sentinel-guarded
    `timeout -k 2 8 <bin> auth status` tri-state probe (`probe_auth_status` in
    `install.rs`, `status_script` / `parse_status` in `auth.rs`).
  - `session/harness_status.rs` (new): `resolve_auth` precedence (positive
    probe → auth failure → disk credentials → negative probe → `Unverified`),
    repair of CLI symlinks on refresh, promotion on a Completed turn via
    `mark_harness_verified`, and demotion plus **Re-authenticate** on an
    `auth-required:` error via `mark_harness_auth_required`; `gen_ops.rs`,
    `harness_gen_ops.rs`, `harness_ops.rs` and `models_ops.rs` were rewired to
    this policy.
  - `harness/screen.rs` (new): bounded `VirtualScreen` grid applying
    `\x1b[2J`, `\x1b[H`, `\x1b[?1049h/l`, ink erase and carriage-return
    overwrite. `harness/wizard.rs` (new): `WizardAdvancer` answers every
    first-run step once, moves off `> Previous` with `▶`/`Tab`/`▼` and never
    confirms it, trusts only an highlighted `Yes`, and detects completion.
    `harness/login_driver.rs` (new): 250 ms ticks, two-tick stability gate,
    six-tick action gap, 1 s disk checks with two consecutive hits;
    `harness/prompts.rs` was deleted and `login.rs` now uses the driver.
- **`mesa-proto`**: `HarnessState::Unverified`; `HarnessInfo::{in_model_picker,
  auth_verified, accepts_turns, picker_tag, picker_models, picker_label}`;
  `HarnessKey::{Left,Right,Tab}` (Enter remains `\r`); `HarnessLog.screen`
  replacement frames.
- **`mesa-ui`**: `app_model.rs` builds picker groups from `in_model_picker` /
  `picker_models` / `picker_tag` and keeps only the newest `screen` frame per
  harness in Setup log; `components/harness.rs` adds `◀`/`▶`/`Tab` to the key
  bar; `components/header.rs` renders the subtle `unverified` tag.
- **`mesa-core`**: **not touched by this hotfix**. It stays synchronous and
  free of `tokio`, `reqwest`, `jni`, `nix` and `dioxus`; no schema or secret
  handling changed.

## Test inventory

Rust unit tests added or updated in Sections 1–7 (all run by CI):

| Section | File | Tests |
| --- | --- | --- |
| 1 | `harness/guest_path.rs` | `absolute_symlink_chain_resolves_to_a_regular_file`, `relative_symlink_resolves_to_a_regular_file`, `dangling_and_looping_links_are_not_files`, `ensure_cli_symlink_creates_replaces_and_preserves_files` |
| 1 | `session/harness_ops.rs` | `install_probe_follows_an_absolute_symlinked_binary` |
| 1 | `shell/launch.rs` | `ubuntu_terminal_is_bash_login_shell_with_xdg_env` (and the updated exec-plan env assertion) |
| 2 | `mesa-proto/tests/phase1.rs` | `harness_picker_includes_installed_but_unverified_harnesses`; updated `phase3a_client_variants_round_trip` and `phase1_daemon_variants_round_trip` for `Left`/`Right`/`Tab`, screen frames and `Unverified` |
| 3 | `harness/auth.rs` | `credential_names_filter_ephemeral_and_google_accounts`, `agy_scan_reaches_depth_two_and_ignores_junk`, `claude_primary_and_config_credentials_are_detected`, `claude_state_account_requires_object_and_no_tombstone`, `verified_marker_signs_in_and_sign_out_leaves_tombstone`, `sign_out_deletes_on_disk_credentials`, `parse_status_uses_sentinel_and_ordered_phrases`, `status_script_guards_with_timeout_and_sentinel` |
| 4 | `session/harness_status.rs` | `positive_status_wins_over_every_other_signal`, `auth_failure_beats_on_disk_and_negative_status`, `on_disk_credentials_sign_in_without_a_conflict`, `negative_status_is_signed_out_but_selectable`, `no_signal_is_unverified_but_installed` |
| 5 | `harness/screen.rs` | `clear_screen_sequences_replace_the_first_frame`, `home_and_erase_display_leave_no_leftovers`, `ink_erase_pattern_replaces_previous_lines`, `carriage_return_overwrites_and_controls_are_applied`, `sgr_and_osc_sequences_are_invisible`, `escape_split_across_feeds_is_buffered`, `blank_runs_collapse_and_frame_is_bounded`, `line_and_line_count_bounds_hold`, `oversized_escape_is_dropped` |
| 6 | `harness/wizard.rs` | `agy_1_5_27_full_wizard_sequence`, `previous_is_never_confirmed`, `trust_no_exit_moves_up_never_enters`, `claude_theme_login_trust_continue_and_complete`, `unrelated_output_is_ignored` |
| 7 | `harness/login_driver.rs` | `full_screen_redraw_yields_one_replacement_frame`, `duplicate_redraw_and_unchanged_frame_are_not_re_emitted` |

Supporting key-sequence coverage in `harness/login.rs`:
`terminal_keys_use_standard_sequences` and `confirmation_codes_end_with_cr_only`
(now asserting `Left = \x1b[D`, `Right = \x1b[C`, `Tab = \t`).

## Static checks performed

- `git diff --check` is clean; the full `git diff` for Sections 1–8 was read.
- `grep -n "prompts.rs" ARCHITECTURE.md` returns nothing; the module list now
  names `wizard.rs` and states that `spec.rs` no longer owns credential probes.
- Symbol audit: every file and function named in `ARCHITECTURE.md` and this
  report was located with `grep -rn` (including `VirtualScreen`,
  `WizardAdvancer`, `LoginDriver`, `resolve_auth`, `guest_is_file`,
  `ensure_cli_symlink`, `probe_auth_status`, `is_signed_in`, `mark_verified`,
  `HarnessLog.screen` and `HarnessKey::{Left,Right,Tab}`).
- `git diff --name-only 948b4e7..HEAD` confirms no `mesa-core` file changed.

**Nothing was compiled, run or tested locally.** Per the phone-first rule no
`cargo`, `rustc`, `rustfmt`, `gradle`, `./gradlew` or `cmake` command was
invoked. `cargo test --workspace`, the `cargo tree -p mesa-core` purity gate
(`scripts/check-core-purity.sh`),
`cargo clippy --workspace --all-targets -- -D warnings`,
`cargo fmt --all -- --check`, the four 16 KB page-alignment
scripts (`check-elf-align.sh`, `check-16kb.sh`, `check-apk-contents.sh`,
`check-jni-symbols.sh`) and persistent signing verification with `apksigner`
are run by CI only in `.github/workflows/ci.yml`.

## Items needing on-device confirmation

1. **agy's credential layout** — confirm which of `/root/.antigravity`,
   `/root/.config/antigravity`, `/root/.config/agy`,
   `/root/.local/share/antigravity` and `/root/.gemini` holds the post-OAuth
   file and that its name/size matches `is_credential_name`, including after
   sign-out.
2. **`auth status` support in both CLIs** — confirm `agy auth status` and
   `claude auth status` exist on the shipped versions and emit a phrase covered
   by `parse_status`; an unsupported command must stay inconclusive (`None`),
   never signed out.
3. **Navigation key to Done/Confirm** — confirm which of `▶`, `Tab` or `▼`
   actually moves focus off `> Previous` on the `Terms of Service & Data Use`
   and telemetry screens; swap the key order in `WizardAdvancer::to_done` if a
   CLI uses a different binding.
4. **agy's completion footer** — confirm the post-OAuth prompt/model footer is
   matched by `complete_needles` and that signing in from the Terminal is then
   detected on **Refresh**, while **Sign out** returns the row to `signed out`
   but leaves it selectable in the model picker with its `unverified` tag.

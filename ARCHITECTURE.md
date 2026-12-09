# Mesa (مێزە) — Architecture Specification

Package ID: `com.thamir.mesa`
Target: Android 16 (`arm64-v8a`, 16 KB ELF page alignment mandatory)
Build model: Phone-first development; all Rust/Android compilation and APK signing run on GitHub Actions.

---

## 1. Cargo Workspace & Crate Boundaries

```text
mesa/
├── ARCHITECTURE.md
├── Cargo.toml                  # Workspace + [workspace.lints.clippy] too_many_lines = "deny"
├── clippy.toml                 # too-many-lines-threshold
├── deny.toml                   # Bans leaf wrappers (jni/nix -> mesa-runtime, dioxus -> mesa-ui)
│                               # plus openssl/openssl-sys/native-tls (pure-Rust TLS only)
├── crates/
│   ├── mesa-core/              # Pure sync domain: SQLite WAL migrations + session/message CRUD,
│   │                           # PPK kill events, replay; no tokio/jni/nix/reqwest/dioxus
│   ├── mesa-proto/             # 3-lane binary frames (Control/postcard, PTY, ACK), seq + client_epoch
│   ├── mesa-runtime/           # Tokio daemon, writer thread, JNI bridge (libmesa_daemon.so),
│   │                           # provider adapters + cancellable generation engine, PTY/PRoot/PPK
│   └── mesa-ui/                # Dioxus 0.7 WASM: Phase 1 Chat/Terminal + Diagnostics, xterm.js
├── android/                    # Minimal Kotlin shell: WebView, WebMessagePort, AndroidKeyStore, FGS
└── .github/workflows/ci.yml    # 2-stage CI: Linux gates -> 16 KB-aligned signed arm64-v8a APK
```

Transport is `WebMessagePort` `TYPE_ARRAY_BUFFER` only — no WebSocket fallback.
`reqwest` uses `rustls-tls-webpki-roots` in `mesa-runtime` only; raw API keys live
solely in the AndroidKeyStore file and daemon memory, never in SQLite, logs or
WebView storage. See [`docs/PHASE1.md`](docs/PHASE1.md) for the on-device runbook.

---

## 2. Phase 3A additions

`mesa-runtime` adds two self-contained modules:

- `update/` — pure GitHub Release parsing (`ReleaseInfo`, `parse_release`,
  `is_newer`, `parse_sha256sums`) plus a streaming downloader that verifies
  SHA-256 before any install. Release assets are `mesa-arm64.apk` and
  `SHA256SUMS.txt`; the body carries a `mesa-version-code:` marker. The updater
  compares version codes only, never prereleases.
- `harness/` — managed native CLI harnesses (`agy`, `claude`) running inside the
  Ubuntu 24.04 PRoot rootfs. `spec.rs` holds install/login scripts and credential
  probes (existence only); `ansi.rs` sanitises PTY output; `install.rs` and
  `login.rs` own setup and guided sign-in; `stream.rs` parses each harness's
  NDJSON `stream-json`; `run.rs` executes headless turns with `process_group(0)`
  and an SIGINT → SIGTERM → SIGKILL stop ladder. Mesa never extracts, stores or
  proxies a CLI OAuth token. The NDJSON `result` event is authoritative because
  the daemon's `waitpid(-1)` reaper may collect a child's status first.

`Transport::host_request` carries non-secret host actions (`install_update`,
`open_url`) through `onHostRequest` on `MesaService` into `PortBridge`; the Kotlin
side opens only allow-listed HTTPS sign-in URLs in a dark Custom Tab. No tokens
or codes travel over this path.

`mesa-core` stays synchronous. Schema V5 adds
`harness_sessions(session_id, harness, cli_session_id, updated_at_ms)`, keyed to
sessions with `ON DELETE CASCADE`, so a Claude `--resume` id survives a WebView
restart. No secret value is persisted.

CI builds versioned, signed APKs from `MESA_KEYSTORE_B64` /
`MESA_KEYSTORE_PASS` / `MESA_KEY_ALIAS` / `MESA_KEY_PASS`, verifies the signature
with `apksigner verify --print-certs`, re-runs the 16 KB alignment gates and
publishes `v*` releases with `mesa-arm64.apk` plus `SHA256SUMS.txt`.

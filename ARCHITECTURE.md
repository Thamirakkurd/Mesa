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

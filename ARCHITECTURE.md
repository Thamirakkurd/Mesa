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
├── deny.toml                   # Leaf wrappers only (jni/nix -> mesa-runtime, dioxus -> mesa-ui)
├── crates/
│   ├── mesa-core/              # Pure sync domain engine: Single/Orchestrator/Table state machines,
│   │                           # Store trait, AgentBackend trait, skills, SQLite schema/queries
│   ├── mesa-proto/             # Shared binary/serde wire frames + sequence numbers + client_epoch
│   ├── mesa-runtime/           # Tokio daemon, SQLite writer thread, PTY manager, 16 KB PRoot runner,
│   │                           # JNI bridge (cdylib `libmesa_daemon.so`), CLI stream parsers
│   └── mesa-ui/                # Dioxus 0.7 Web (WASM) + CSS + xterm.js + Web Worker highlighter
├── android/                    # Minimal ~200-line Kotlin Gradle shell (owned directly; no Tauri/wry)
└── .github/workflows/ci.yml    # 2-stage CI (fast Linux gates -> signed arm64-v8a
APK)

//! Single-process Tokio daemon, SQLite writer thread and JNI bridge for Mesa.
//!
//! Builds as `libmesa_daemon.so` for `aarch64-linux-android`. All JNI
//! entrypoints live in the `jni_bridge`, `jni_bootstrap` and `jni_host` modules
//! and are gated behind `#[cfg(target_os = "android")]`, so host builds exercise
//! the exact same daemon logic through the `Transport` trait without any JVM
//! present.

pub mod agents;
pub mod assistant;
pub mod attachments;
pub mod backup;
pub mod bootstrap;
pub mod build;
pub mod ci;
pub mod config;
pub mod conv_writer;
pub mod daemon;
pub mod devtools;
pub mod draft;
pub mod error;
pub mod files;
pub mod generation;
pub mod git;
pub mod github;
pub mod global;
pub mod harness;
pub mod host;
pub mod kling;
pub mod local_llm;
pub mod mcp;
pub mod own_tasks;
pub mod pilot;
pub mod procmon;
pub mod programs;
pub mod project_import;
pub mod provider;
pub mod pty;
pub mod resources;
pub mod rootfs;
pub mod sectioned;
pub mod session;
pub mod shape;
pub mod shared;
pub mod shell;
pub mod site;
pub mod skills;
pub mod table;
pub mod tinyasr;
pub mod transport;
pub mod tts;
pub mod ubuntu;
pub mod update;
pub mod util;
pub mod voice_server;
pub mod web_mcp;
pub mod writer;

#[cfg(target_os = "android")]
mod jni_bootstrap;
#[cfg(target_os = "android")]
mod jni_bridge;
#[cfg(target_os = "android")]
mod jni_host;

pub use daemon::MesaDaemon;
pub use error::DaemonError;
pub use host::{HostStatus, OsExitReason};
pub use transport::{RecordingTransport, Transport, TransportError};

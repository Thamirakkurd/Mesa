//! Single-process Tokio daemon and JNI bridge for Mesa.
//!
//! Builds as `libmesa_daemon.so` for `aarch64-linux-android`; JNI entrypoints
//! are gated behind `#[cfg(target_os = "android")]` so host builds stay clean.
//! It is implemented in a later section.

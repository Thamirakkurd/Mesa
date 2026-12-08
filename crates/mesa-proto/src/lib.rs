//! Shared binary/serde wire protocol for Mesa.
//!
//! Frames are length-free and lane-tagged. The 17-byte header is
//! `[lane:u8][client_epoch:u64 LE][seq:u64 LE]`; the remaining bytes depend on
//! the lane:
//!
//! | lane | direction | payload |
//! |------|-----------|---------|
//! | 0 (`CONTROL`) | both | postcard-encoded body |
//! | 1 (`PTY`) | daemon → client | `stream_id: u32 LE` then raw bytes at 21 |
//! | 2 (`ACK`) | client → daemon | `stream_id: u32 LE`, `bytes: u32 LE`; 25 bytes total |
//!
//! The JavaScript client in `mesa-ui` mirrors these offsets exactly.

mod codec;
mod frames;

pub use codec::*;
pub use frames::*;

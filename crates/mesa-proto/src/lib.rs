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
//! Lane 0 bodies cover both the Spike 1/2 diagnostics and Phase 1 control
//! traffic. Client commands manage sessions (`ListSessions`, `CreateSession`,
//! `SelectSession`, `DeleteSession`, `RenameSession`), generation
//! (`SendUserMessage`, `CancelGeneration`, `LoadOlderMessages`) and providers
//! (`SaveProviderConfig`, `SetProviderApiKey`). Daemon events report the
//! authoritative `AppSnapshot`, `MessageCreated`, `StreamDelta`,
//! `StreamFinished` and `MessagePage` alongside the existing health and
//! telemetry bodies. The shared plain-data types are re-exported here so both
//! sides of the bridge can name them without depending on each other.
//!
//! The JavaScript client in `mesa-ui` mirrors these offsets exactly.

mod assistant;
mod assistant_action;
mod codec;
mod conversation;
mod copy;
mod effort;
mod frames;
mod pilot_decision;
mod pilot_live;
mod pilot_review;
mod pilot_session;
mod review;
mod speech_setup;
mod strict_json;

pub use assistant::*;
pub use assistant_action::*;
pub use codec::*;
pub use conversation::*;
pub use copy::*;
pub use effort::*;
pub use frames::*;
pub use pilot_decision::*;
pub use pilot_live::*;
pub use pilot_review::*;
pub use pilot_session::*;
pub use review::*;
pub use speech_setup::*;

//! MCP server registry helpers: dual-harness config sync and live probes.
//!
//! The unified registry lives in SQLite (`mesa-core`); this module writes the
//! harness config files and opens short-lived JSON-RPC connections. A raw
//! env/header secret is resolved from daemon memory at the moment it is needed,
//! never read from SQLite or written back there.

pub mod probe;
pub mod remote;
pub mod sync;

pub use mesa_proto::{
    AGENTS_SERVER_ID, KLING_SERVER_ID, PILOT_SERVER_ID, REDDIT_SERVER_ID, X_SERVER_ID,
    YOUTUBE_SERVER_ID,
};

/// `app_meta` flag recording that the user explicitly disabled `mesa-pilot`,
/// which suppresses the automatic enable when Shizuku connects.
pub const PILOT_DISABLED_META_KEY: &str = "mcp_pilot_user_disabled";

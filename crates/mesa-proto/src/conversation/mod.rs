//! Conversation, provider, harness, tool-trace and table types shared by the
//! WebView client and the daemon.
//!
//! These are plain serde data carried on the control lane. A provider API key
//! value is never part of any snapshot: [`ProviderInfo`] reports only the
//! non-secret `has_api_key` status flag.

mod assistant;
mod files;
mod git;
mod harness;
mod local_models;
mod mcp;
mod message;
mod orchestrator;
mod permission;
mod resources;
mod settings;
mod stream;
mod system;
mod table;
mod ui_draft;

#[cfg(test)]
mod tests;

pub use assistant::*;
pub use files::*;
pub use git::*;
pub use harness::*;
pub use local_models::*;
pub use mcp::*;
pub use message::*;
pub use orchestrator::*;
pub use permission::*;
pub use resources::*;
pub use settings::*;
pub use stream::*;
pub use system::*;
pub use table::*;
pub use ui_draft::*;

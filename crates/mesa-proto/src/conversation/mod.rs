//! Conversation, provider, harness, tool-trace and table types shared by the
//! WebView client and the daemon.
//!
//! These are plain serde data carried on the control lane. A provider API key
//! value is never part of any snapshot: [`ProviderInfo`] reports only the
//! non-secret `has_api_key` status flag.

mod assistant;
mod build;
mod draft;
mod files;
mod git;
mod harness;
mod live;
mod local_models;
mod made;
mod mcp;
mod message;
mod orchestrator;
mod own_tasks;
mod permission;
mod programs;
mod resources;
mod settings;
mod stream;
mod system;
mod table;

#[cfg(test)]
mod tests;

pub use assistant::*;
pub use build::*;
pub use draft::*;
pub use files::*;
pub use git::*;
pub use harness::*;
pub use live::*;
pub use local_models::*;
pub use made::*;
pub use mcp::*;
pub use message::*;
pub use orchestrator::*;
pub use own_tasks::*;
pub use permission::*;
pub use programs::*;
pub use resources::*;
pub use settings::*;
pub use stream::*;
pub use system::*;
pub use table::*;

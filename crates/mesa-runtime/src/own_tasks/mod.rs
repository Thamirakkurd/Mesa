//! Models set themselves triggers and start tasks. They get four small tools for it, and
//! decide by themselves whether they use them.
//!
//! [`Desk`] is the list with its rules, and the session looks after it. Models of an API call
//! the tools in Mesa itself. The CLIs reach them as an MCP server through the same bridge as
//! `mesa-pilot`.

pub mod clock;
mod desk;
pub mod mcp;
mod tools;

pub use desk::{Desk, NewTask, NewTrigger, Place};
pub use tools::{is_tool, tools, DeskAsk, DeskCall, DeskLink, DeskPort};

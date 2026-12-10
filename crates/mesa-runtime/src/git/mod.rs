//! Guest git integration: command execution and non-secret output parsers.

pub mod checkpoint;
mod command;
mod parse;

pub use command::{repo_name_from_url, run_git};
pub use parse::{branch, error_detail, recent_commits, status_counts, strip_exit_marker};

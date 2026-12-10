//! Guest git integration: command execution and non-secret output parsers.

mod command;
pub mod checkpoint;
mod parse;

pub use command::{repo_name_from_url, run_git};
pub use parse::{branch, error_detail, recent_commits, status_counts, strip_exit_marker};

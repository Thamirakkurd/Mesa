//! Guest git integration: command execution and non-secret output parsers.

mod command;
mod parse;

pub use command::run_git;
pub use parse::{branch, error_detail, recent_commits, status_counts, strip_exit_marker};

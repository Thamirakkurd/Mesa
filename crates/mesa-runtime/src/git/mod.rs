//! Guest git integration: command execution and non-secret output parsers.

pub mod auth_env;
mod before_turn;
pub mod checkpoint;
mod command;
mod parse;
pub(crate) mod ref_session;

pub use auth_env::{ensure_askpass, github_env};
pub use before_turn::{BeforeTurn, PendingCheckpoint};
pub use command::{repo_name_from_url, run_git, valid_tag_name};
pub use parse::{
    branch, error_detail, read_guest_output, recent_commits, status_counts, strip_exit_marker,
};

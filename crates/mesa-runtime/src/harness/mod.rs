//! Managed native CLI harnesses inside the Ubuntu PRoot guest.
//!
//! Mesa never extracts, proxies or stores an `agy`/`claude` OAuth token. It
//! only starts the official binary on a wide PTY, relays the one-time browser
//! authorization URL to the host so the user can sign in, and types the
//! user's confirmation code into that PTY. No token is read or persisted.

mod ansi;
mod auth;
mod guest_path;
mod install;
mod login;
mod login_driver;
mod models;
mod oauth_url;
mod permissions;
mod run;
mod screen;
mod spec;
mod stream;
mod wizard;

pub use auth::{
    clear_verified, credential_files, is_signed_in, mark_verified, parse_status, sign_out,
    status_script, verified_marker,
};
pub use guest_path::{ensure_cli_symlink, guest_is_file};
pub use install::probe_auth_status;
pub(crate) use install::{install, probe_version};
pub(crate) use login::{start_login, LoginCommand};
pub use models::{agy_models_script, parse_agy_models_output, probe_agy_models};
pub use permissions::{dsh_permission_args, permission_args, PermMode};
pub use run::{agy_args, claude_args, run, HarnessRun};
pub use screen::VirtualScreen;
pub use spec::{agy_mode_flag, AGY_BIN, AGY_RESUME_FLAG, CLAUDE_BIN, SENTINEL};
pub use stream::{is_auth_error, AgyParser, ClaudeParser, HarnessEvent, HarnessParser};
pub use wizard::{WizardAction, WizardAdvancer, WizardStep};

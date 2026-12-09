//! Managed native CLI harnesses inside the Ubuntu PRoot guest.
//!
//! Mesa never extracts, proxies or stores an `agy`/`claude` OAuth token. It
//! only starts the official binary on a wide PTY, relays the one-time browser
//! URL to the host and types the user's confirmation code into that PTY.

mod ansi;
mod install;
mod login;
mod run;
mod spec;
mod stream;

pub(crate) use install::{install, probe_version};
pub(crate) use login::{start_login, LoginCommand};
pub use run::{agy_args, claude_args, run, HarnessRun};
pub use spec::{
    credential_paths, is_signed_in, sign_out, AGY_BIN, AGY_PERMISSION_FLAG, CLAUDE_BIN, SENTINEL,
};
pub use stream::{is_auth_error, AgyParser, ClaudeParser, HarnessEvent, HarnessParser};

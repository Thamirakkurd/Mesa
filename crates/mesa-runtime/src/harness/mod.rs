//! Managed native CLI harnesses inside the Ubuntu PRoot guest.
//!
//! Mesa never extracts, proxies or stores an `agy`/`claude` OAuth token. It
//! only starts the official binary on a wide PTY, relays the one-time browser
//! authorization URL to the host so the user can sign in, and types the
//! user's confirmation code into that PTY. No token is read or persisted.

mod ansi;
mod approval;
mod auth;
mod background;
mod codex;
mod control;
mod guest_path;
mod install;
mod login;
mod login_driver;
mod models;
mod oauth_url;
mod permissions;
mod plan;
mod run;
mod screen;
mod spec;
mod stream;
mod wizard;

pub(crate) use ansi::strip_ansi;
pub(crate) use approval::{session_rule, SessionAllowlist};
pub use auth::{
    clear_dsh_credentials, clear_verified, credential_files, is_signed_in, mark_verified,
    parse_status, sign_out, status_script, verified_marker, write_dsh_credentials,
};
pub use codex::codex_models;
pub(crate) use control::{decision_frame, error_frame};
pub use control::{parse_control_line, prompt_for, ControlLine, PendingTool};
pub use guest_path::{ensure_cli_symlink, guest_is_file};
pub use install::probe_auth_status;
pub(crate) use install::{
    detect_install_kind, install, probe_update_available, probe_version, update,
};
pub(crate) use login::{start_login, LoginCommand};
pub use models::{agy_models_script, dsh_models_at, parse_agy_models_output, probe_agy_models};
pub use permissions::{dsh_permission_args, effective_perm_mode, permission_args, PermMode};
pub use plan::{read_plan, PlanProblem};
pub use run::{
    agy_args, claude_args, claude_effort_value, dsh_args, run, HarnessRun, NextTurn,
    PermissionReply, PermissionRequestMsg, Steer,
};
pub use screen::VirtualScreen;
pub use spec::{
    agy_mode_flag, InstallKind, AGY_BIN, AGY_RESUME_FLAG, CLAUDE_BIN, CODEX_BIN, DSH_BIN, SENTINEL,
};
pub use stream::{is_auth_error, AgyParser, ClaudeParser, DshParser, HarnessEvent, HarnessParser};
pub use wizard::{WizardAction, WizardAdvancer, WizardStep};

#[cfg(test)]
pub(crate) use run::{fake_guest, spawn_gate};

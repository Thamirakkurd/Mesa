//! Managed PTY sign-in for the two hosted CLIs.
//!
//! The browser URL is delivered to the host through an internal actor event;
//! it is never placed in a control frame or persisted by Mesa.

use std::path::Path;
use std::time::Duration;

use mesa_proto::{HarnessId, HarnessKey};
use tokio::sync::mpsc::{self, UnboundedSender};
use tokio::time::MissedTickBehavior;

use super::login_driver::LoginDriver;
use crate::harness::auth::{credentials_written, is_signed_in, mark_verified};
use crate::harness::spec::login_script;
use crate::session::AuxEvent;
use crate::shell::{default_reap_mode, GuestExec, LaunchOptions, ShellLauncher, ShellSession};

const LOGIN_TIMEOUT: Duration = Duration::from_secs(600);
const TICK_INTERVAL: Duration = Duration::from_millis(250);

/// Commands accepted by one running login PTY.
#[derive(Debug, Clone)]
pub enum LoginCommand {
    SubmitCode(String),
    SendKey(HarnessKey),
    /// The user says that it is done: believe the credentials on the disk.
    Check,
    Cancel,
}

/// Spawn a managed login session and return its command channel.
pub(crate) fn start_login(
    id: HarnessId,
    launcher: &ShellLauncher,
    rootfs: &Path,
    data_dir: &Path,
    tx: UnboundedSender<AuxEvent>,
) -> Result<UnboundedSender<LoginCommand>, String> {
    let session = open_session(id, launcher)?;
    let (cmd_tx, mut cmd_rx) = mpsc::unbounded_channel();
    let rootfs = rootfs.to_path_buf();
    let data_dir = data_dir.to_path_buf();
    let mut driver = LoginDriver::new(id, tx, credentials_written(id, &rootfs));
    tokio::spawn(async move {
        let timeout = tokio::time::sleep(LOGIN_TIMEOUT);
        tokio::pin!(timeout);
        let mut tick = tokio::time::interval(TICK_INTERVAL);
        tick.set_missed_tick_behavior(MissedTickBehavior::Delay);
        let mut session = session;
        let mut completed = false;
        loop {
            tokio::select! {
                _ = &mut timeout => break,
                _ = tick.tick() => {
                    if driver.on_tick(&session, &rootfs, &data_dir) {
                        completed = true;
                        break;
                    }
                }
                command = cmd_rx.recv() => match command {
                    Some(LoginCommand::SubmitCode(code)) => {
                        driver.note_code_submitted();
                        let _ = session.write_input(code_bytes(&code));
                    }
                    Some(LoginCommand::SendKey(key)) => {
                        let _ = session.write_input(key_bytes(key));
                    }
                    Some(LoginCommand::Check) => {
                        if is_signed_in(id, &rootfs, &data_dir) {
                            completed = true;
                            break;
                        }
                    }
                    Some(LoginCommand::Cancel) | None => break,
                },
                output = session.output_rx().recv() => match output {
                    Some(bytes) => driver.on_output(&bytes),
                    None => break,
                },
            }
        }
        let signed_in = finish_session(session, id, &rootfs, &data_dir, completed);
        driver.finish(signed_in);
    });
    Ok(cmd_tx)
}

/// Start a wide PTY with the correct auth defaults for this harness.
fn open_session(id: HarnessId, launcher: &ShellLauncher) -> Result<ShellSession, String> {
    ShellSession::start(
        launcher,
        LaunchOptions {
            no_seccomp: false,
            cols: 400,
            rows: 40,
            workspace: None,
            guest_cwd: Some("/root".to_owned()),
            exec: Some(GuestExec {
                script: login_script(id),
                args: Vec::new(),
            }),
            extra_env: Vec::new(),
        },
    )
    .map_err(|err| err.to_string())
}

/// Promote the harness when completion or real credentials confirm a sign-in,
/// then tear the session down cleanly through the normal reaper.
fn finish_session(
    session: ShellSession,
    id: HarnessId,
    rootfs: &Path,
    data_dir: &Path,
    completed: bool,
) -> bool {
    let signed_in = completed || is_signed_in(id, rootfs, data_dir);
    if signed_in {
        mark_verified(data_dir, id);
    }
    let _ = tokio::task::block_in_place(|| session.terminate(default_reap_mode()));
    signed_in
}

/// One-time confirmation codes are typed with CR, never LF.
fn code_bytes(code: &str) -> Vec<u8> {
    format!("{code}\r").into_bytes()
}

fn key_bytes(key: HarnessKey) -> Vec<u8> {
    match key {
        HarnessKey::Enter => b"\r".to_vec(),
        HarnessKey::Up => b"\x1b[A".to_vec(),
        HarnessKey::Down => b"\x1b[B".to_vec(),
        HarnessKey::Escape => b"\x1b".to_vec(),
        HarnessKey::Left => b"\x1b[D".to_vec(),
        HarnessKey::Right => b"\x1b[C".to_vec(),
        HarnessKey::Tab => b"\t".to_vec(),
    }
}

#[cfg(test)]
mod tests {
    use mesa_proto::HarnessKey;

    use super::{code_bytes, key_bytes};

    #[test]
    fn terminal_keys_use_standard_sequences() {
        assert_eq!(key_bytes(HarnessKey::Enter), b"\r".to_vec());
        assert_eq!(key_bytes(HarnessKey::Up), b"\x1b[A".to_vec());
        assert_eq!(key_bytes(HarnessKey::Down), b"\x1b[B".to_vec());
        assert_eq!(key_bytes(HarnessKey::Escape), b"\x1b".to_vec());
        assert_eq!(key_bytes(HarnessKey::Left), b"\x1b[D".to_vec());
        assert_eq!(key_bytes(HarnessKey::Right), b"\x1b[C".to_vec());
        assert_eq!(key_bytes(HarnessKey::Tab), b"\t".to_vec());
    }

    #[test]
    fn confirmation_codes_end_with_cr_only() {
        let bytes = code_bytes("abc");
        assert_eq!(bytes, b"abc\r".to_vec());
        assert!(!bytes.contains(&b'\n'));
    }
}

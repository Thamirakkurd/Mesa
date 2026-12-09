//! Managed PTY sign-in for the two hosted CLIs.
//!
//! The browser URL is delivered to the host through an internal actor event;
//! it is never placed in a control frame or persisted by Mesa.

use std::fs;
use std::path::Path;
use std::time::Duration;

use mesa_proto::{HarnessId, HarnessKey, HarnessLog};
use tokio::sync::mpsc::{self, UnboundedSender};

use crate::harness::ansi::{clean_line, extract_login_url};
use crate::harness::spec::{agy_marker, is_signed_in, login_script, login_url_prefixes};
use crate::session::AuxEvent;
use crate::shell::{default_reap_mode, GuestExec, LaunchOptions, ShellLauncher, ShellSession};

const LOGIN_TIMEOUT: Duration = Duration::from_secs(600);

/// Commands accepted by one running login PTY.
#[derive(Debug, Clone)]
pub enum LoginCommand {
    SubmitCode(String),
    SendKey(HarnessKey),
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
    let mut session = ShellSession::start(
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
        },
    )
    .map_err(|err| err.to_string())?;
    let (cmd_tx, mut cmd_rx) = mpsc::unbounded_channel();
    let rootfs = rootfs.to_path_buf();
    let data_dir = data_dir.to_path_buf();
    tokio::spawn(async move {
        let timeout = tokio::time::sleep(LOGIN_TIMEOUT);
        tokio::pin!(timeout);
        let mut url_sent = false;
        loop {
            tokio::select! {
                _ = &mut timeout => break,
                command = cmd_rx.recv() => match command {
                    Some(LoginCommand::SubmitCode(code)) => {
                        // One-time confirmation codes are typed, never stored.
                        let bytes = format!("{code}\r").into_bytes();
                        let _ = session.write_input(bytes);
                    }
                    Some(LoginCommand::SendKey(key)) => {
                        let _ = session.write_input(key_bytes(key));
                    }
                    Some(LoginCommand::Cancel) | None => break,
                },
                output = session.output_rx().recv() => match output {
                    Some(bytes) => {
                        let text = String::from_utf8_lossy(&bytes);
                        for line in text.lines() {
                            if let Some(line) = clean_line(line, 300) {
                                let _ = tx.send(AuxEvent::HarnessLog(HarnessLog { id, line }));
                            }
                        }
                        if !url_sent {
                            if let Some(url) = extract_login_url(&text, login_url_prefixes(id)) {
                                url_sent = true;
                                let _ = tx.send(AuxEvent::HarnessLoginUrl { id, url });
                            }
                        }
                    }
                    None => break,
                },
            }
        }
        let _ = tokio::task::block_in_place(|| session.terminate(default_reap_mode()));
        if id == HarnessId::Agy && is_signed_in(id, &rootfs, &data_dir) {
            mark_agy(&data_dir);
        }
        let _ = tx.send(AuxEvent::HarnessLoginFinished {
            id,
            signed_in: is_signed_in(id, &rootfs, &data_dir),
        });
    });
    Ok(cmd_tx)
}

fn key_bytes(key: HarnessKey) -> Vec<u8> {
    match key {
        HarnessKey::Enter => b"\r".to_vec(),
        HarnessKey::Up => b"\x1b[A".to_vec(),
        HarnessKey::Down => b"\x1b[B".to_vec(),
        HarnessKey::Escape => b"\x1b".to_vec(),
    }
}

fn mark_agy(data_dir: &Path) {
    let marker = agy_marker(data_dir);
    if let Some(parent) = marker.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let _ = fs::write(marker, b"1\n");
}

#[cfg(test)]
mod tests {
    use mesa_proto::HarnessKey;

    use super::key_bytes;

    #[test]
    fn terminal_keys_use_standard_sequences() {
        assert_eq!(key_bytes(HarnessKey::Enter), b"\r");
        assert_eq!(key_bytes(HarnessKey::Up), b"\x1b[A");
        assert_eq!(key_bytes(HarnessKey::Down), b"\x1b[B");
        assert_eq!(key_bytes(HarnessKey::Escape), b"\x1b");
    }
}

//! Managed PTY sign-in for the two hosted CLIs.
//!
//! The browser URL is delivered to the host through an internal actor event;
//! it is never placed in a control frame or persisted by Mesa.

use std::fs;
use std::path::Path;
use std::time::Duration;

use mesa_proto::{HarnessId, HarnessKey, HarnessLog};
use tokio::sync::mpsc::{self, UnboundedSender};

use crate::harness::ansi::{clean_line, strip_ansi};
use crate::harness::oauth_url::LoginUrlScanner;
use crate::harness::prompts::PromptAdvancer;
use crate::harness::spec::{agy_marker, is_signed_in, login_script, login_url_prefixes};
use crate::session::AuxEvent;
use crate::shell::{default_reap_mode, GuestExec, LaunchOptions, ShellLauncher, ShellSession};

const LOGIN_TIMEOUT: Duration = Duration::from_secs(600);
const LOG_LINE_LIMIT: usize = 300;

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
    let session = open_session(id, launcher)?;
    let (cmd_tx, mut cmd_rx) = mpsc::unbounded_channel();
    let rootfs = rootfs.to_path_buf();
    let data_dir = data_dir.to_path_buf();
    let mut driver = LoginDriver::new(id, tx);
    tokio::spawn(async move {
        let timeout = tokio::time::sleep(LOGIN_TIMEOUT);
        tokio::pin!(timeout);
        let mut session = session;
        loop {
            tokio::select! {
                _ = &mut timeout => break,
                command = cmd_rx.recv() => match command {
                    Some(LoginCommand::SubmitCode(code)) => {
                        let _ = session.write_input(code_bytes(&code));
                    }
                    Some(LoginCommand::SendKey(key)) => {
                        let _ = session.write_input(key_bytes(key));
                    }
                    Some(LoginCommand::Cancel) | None => break,
                },
                output = session.output_rx().recv() => match output {
                    Some(bytes) => driver.on_output(&mut session, &bytes),
                    None => break,
                },
            }
        }
        let signed_in = finish_session(session, id, &rootfs, &data_dir);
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
        },
    )
    .map_err(|err| err.to_string())
}

/// Tear the session down and update Mesa's own sign-in marker.
fn finish_session(session: ShellSession, id: HarnessId, rootfs: &Path, data_dir: &Path) -> bool {
    let _ = tokio::task::block_in_place(|| session.terminate(default_reap_mode()));
    if id == HarnessId::Agy && is_signed_in(id, rootfs, data_dir) {
        mark_agy(data_dir);
    }
    is_signed_in(id, rootfs, data_dir)
}

/// Owns the per-login scanners and the one-time event channel.
struct LoginDriver {
    id: HarnessId,
    tx: UnboundedSender<AuxEvent>,
    scanner: LoginUrlScanner,
    advancer: PromptAdvancer,
    carry: Vec<u8>,
}

impl LoginDriver {
    fn new(id: HarnessId, tx: UnboundedSender<AuxEvent>) -> Self {
        Self {
            id,
            tx,
            scanner: LoginUrlScanner::new(login_url_prefixes(id)),
            advancer: PromptAdvancer::new(id),
            carry: Vec::new(),
        }
    }

    /// Decode one PTY chunk, carrying an incomplete trailing UTF-8 scalar.
    fn decode(&mut self, bytes: &[u8]) -> String {
        let mut combined = std::mem::take(&mut self.carry);
        combined.extend_from_slice(bytes);
        match std::str::from_utf8(&combined) {
            Ok(text) => {
                self.carry.clear();
                text.to_owned()
            }
            Err(err) => {
                let valid = err.valid_up_to();
                if err.error_len().is_none() {
                    self.carry.extend_from_slice(&combined[valid..]);
                    String::from_utf8_lossy(&combined[..valid]).into_owned()
                } else {
                    self.carry.clear();
                    String::from_utf8_lossy(&combined).into_owned()
                }
            }
        }
    }

    /// Relay sanitised log lines, the one authorization URL and auto-replies.
    fn on_output(&mut self, session: &mut ShellSession, bytes: &[u8]) {
        let text = self.decode(bytes);
        for line in text.lines() {
            if let Some(line) = clean_line(line, LOG_LINE_LIMIT) {
                self.log(&line);
            }
        }
        if let Some(url) = self.scanner.push(&text) {
            let _ = self.tx.send(AuxEvent::HarnessLoginUrl { id: self.id, url });
        }
        for reply in self.advancer.push(&strip_ansi(&text)) {
            let _ = session.write_input(reply.to_vec());
            self.log("↳ auto-selected default option");
        }
    }

    fn log(&self, line: &str) {
        let _ = self.tx.send(AuxEvent::HarnessLog(HarnessLog {
            id: self.id,
            line: line.to_owned(),
            screen: false,
        }));
    }

    fn finish(&self, signed_in: bool) {
        let _ = self.tx.send(AuxEvent::HarnessLoginFinished {
            id: self.id,
            signed_in,
        });
    }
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

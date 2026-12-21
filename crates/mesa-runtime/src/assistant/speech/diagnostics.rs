//! Drain the native pipe even on long lines. Only predefined engine stages
//! and numeric return codes may reach the UI, never raw logs or transcripts.
use tokio::io::{AsyncRead, AsyncReadExt};

#[derive(Default)]
pub(super) struct Diagnostics {
    stage: Option<&'static str>,
    code: Option<i32>,
    detail: Option<&'static str>,
    loaded: bool,
}

impl Diagnostics {
    fn observe(&mut self, line: &[u8]) {
        let line = String::from_utf8_lossy(line);
        if let Some((_, value)) = line.split_once("Return code is: ") {
            self.code = value.split_whitespace().next().and_then(|v| v.parse().ok());
        }
        self.loaded |= line.contains("mesa:htp-loaded");
        for (needle, stage) in [
            ("mesa:cdsprpc ", "Cannot load libcdsprpc.so"),
            ("mesa:htp ", "Cannot load libQnnHtp.so"),
            ("mesa:skel79", "Cannot read libQnnHtpV79Skel.so"),
            ("mesa:stub79 ", "Cannot load libQnnHtpV79Stub.so"),
            ("mesa:sample-mismatch", "Sample words did not match"),
            (
                "No Snapdragon SOC detected",
                "QNN could not identify this chip",
            ),
            ("Failed to init qnn interface", "QNN interface failed"),
            ("Failed to call logCreate", "QNN logCreate"),
            ("Failed to call backendCreate", "QNN backendCreate"),
            ("Failed to call deviceCreate", "QNN deviceCreate"),
            ("Failed to call contextCreate", "QNN contextCreate"),
            ("Failed to call graphFinalize", "QNN graphFinalize"),
            ("Failed to call graphExecute", "QNN graphExecute"),
            ("Failed to dlopen", "Model library load failed"),
        ] {
            if line.contains(needle) {
                self.stage = Some(stage);
            }
        }
        let lower = line.to_ascii_lowercase();
        for (needle, detail) in [
            ("permission denied", "permission denied"),
            (
                "not accessible for the namespace",
                "linker namespace restricted",
            ),
            ("cannot locate symbol", "missing library symbol"),
            ("not found", "file or dependency missing"),
            ("failed to load skel", "DSP skeleton load failed"),
            ("transport layer setup failed", "DSP transport failed"),
            ("fastrpc error", "FastRPC error"),
        ] {
            if lower.contains(needle) {
                self.detail = Some(detail);
                break;
            }
        }
    }

    pub(super) fn describe(self, fallback: String) -> String {
        let mut reason = self.stage.map(str::to_owned).unwrap_or(fallback);
        if let Some(code) = self.code {
            reason.push_str(&format!(" · code {code}"));
        }
        if let Some(detail) = self.detail {
            reason.push_str(" · ");
            reason.push_str(detail);
        }
        if self.loaded {
            reason.push_str(" · FastRPC and HTP libraries loaded");
        }
        reason
    }
}

pub(super) async fn drain(mut pipe: impl AsyncRead + Unpin) -> Diagnostics {
    let mut diagnostics = Diagnostics::default();
    let mut line = Vec::with_capacity(1024);
    let mut chunk = [0; 2048];
    while let Ok(n) = pipe.read(&mut chunk).await {
        if n == 0 {
            break;
        }
        for &byte in &chunk[..n] {
            if byte == b'\n' || line.len() == 1024 {
                diagnostics.observe(&line);
                line.clear();
            }
            if byte != b'\n' {
                line.push(byte);
            }
        }
    }
    diagnostics.observe(&line);
    diagnostics
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn device_create_keeps_the_code_and_drops_private_paths() {
        let log =
            b"mesa:htp-loaded\n/private/path/qnn-backend.cc:InitDevice:214 Return code is: 14001\n\
                    /private/path/qnn-backend.cc:InitDevice:214 Failed to call deviceCreate";
        let reason = drain(&log[..]).await.describe("Stopped".into());
        assert_eq!(
            reason,
            "QNN deviceCreate · code 14001 · FastRPC and HTP libraries loaded"
        );
    }

    #[tokio::test]
    async fn oversized_logs_do_not_hide_loader_failures_or_echo_audio() {
        let mut log = vec![b'x'; 70000];
        log.extend_from_slice(b"\nmesa:cdsprpc dlopen /private/file permission denied\nsecret");
        let reason = drain(&log[..]).await.describe("Stopped".into());
        assert_eq!(reason, "Cannot load libcdsprpc.so · permission denied");
    }
}

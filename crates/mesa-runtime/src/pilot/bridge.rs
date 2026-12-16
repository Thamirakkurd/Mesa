//! Loopback JSON-RPC bridge between the PRoot guest and the daemon.
//!
//! The daemon binds `127.0.0.1:0` and serves newline-delimited MCP messages.
//! A generated `/usr/local/bin/mesa-pilot` bash script inside the Ubuntu rootfs
//! relays stdio over `/dev/tcp`, so `agy`/`claude` can spawn the MCP server
//! without any Binder or network permission inside the guest.
//!
//! The script is a child of the running CLI. When the CLI was launched with a
//! per-attempt launch token in its environment (`MESA_PILOT_LAUNCH`), the
//! script presents it as the very first line of its connection, before any
//! MCP traffic. That line is consumed here and never answered: it is the
//! acknowledgement that the intended CLI really started
//! ([`PilotService::acknowledge_launch`]). A connection, `initialize`,
//! `tools/list` or tool request without that token proves nothing and never
//! authorizes anything.

use std::net::Ipv4Addr;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};

use super::{mcp::PilotServer, PilotService};

/// JSON key of the launch acknowledgement line.
const LAUNCH_ACK_KEY: &str = "mesa_launch_ack";

/// Guest path of the generated stdio bridge.
pub const GUEST_BRIDGE_PATH: &str = "/usr/local/bin/mesa-pilot";
/// Largest single JSON-RPC line accepted from a guest.
const MAX_LINE_BYTES: usize = 1024 * 1024;
/// Idle timeout for one bridge connection.
const IDLE_TIMEOUT: Duration = Duration::from_secs(900);

/// Bind a loopback listener on a random port and serve MCP on it.
pub async fn start_pilot_bridge(pilot: Arc<PilotService>) -> Result<u16, String> {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
        .await
        .map_err(|err| format!("cannot bind the mesa-pilot bridge: {err}"))?;
    let port = listener
        .local_addr()
        .map_err(|err| format!("cannot read the mesa-pilot bridge port: {err}"))?
        .port();
    let base = PilotServer::new(Arc::clone(&pilot));
    tokio::spawn(async move {
        loop {
            match listener.accept().await {
                Ok((stream, _peer)) => {
                    // Each connection carries the lease of the moment it was
                    // accepted: a user Stop kills every earlier lease for good,
                    // so an old connection can never resume on a new run.
                    let server = Arc::new(base.clone().with_bridge_lease(pilot.bridge_lease()));
                    let service = Arc::clone(&pilot);
                    tokio::spawn(async move {
                        serve_connection(stream, server, service).await;
                    });
                }
                Err(err) => {
                    log::warn!("mesa-pilot bridge accept failed: {err}");
                    tokio::time::sleep(Duration::from_millis(150)).await;
                }
            }
        }
    });
    Ok(port)
}

/// The launch token of an acknowledgement line, when `line` is exactly one:
/// a JSON object whose only member is [`LAUNCH_ACK_KEY`] with a string value.
fn launch_ack_token(line: &str) -> Option<String> {
    let value: serde_json::Value = serde_json::from_str(line).ok()?;
    let object = value.as_object()?;
    if object.len() != 1 {
        return None;
    }
    object.get(LAUNCH_ACK_KEY)?.as_str().map(str::to_owned)
}

/// Serve one guest connection until it closes or goes idle.
async fn serve_connection(stream: TcpStream, server: Arc<PilotServer>, pilot: Arc<PilotService>) {
    let (read_half, mut write_half) = stream.into_split();
    let mut reader = BufReader::new(read_half);
    let mut buffer: Vec<u8> = Vec::new();
    let mut first_line = true;
    loop {
        buffer.clear();
        let read = tokio::time::timeout(IDLE_TIMEOUT, reader.read_until(b'\n', &mut buffer)).await;
        match read {
            Ok(Ok(0)) => return,
            Ok(Ok(_)) => {}
            Ok(Err(err)) => {
                log::debug!("mesa-pilot bridge read failed: {err}");
                return;
            }
            Err(_) => return,
        }
        let is_first = std::mem::take(&mut first_line);
        if buffer.len() > MAX_LINE_BYTES {
            log::warn!("mesa-pilot bridge dropped an oversized request");
            continue;
        }
        let line = String::from_utf8_lossy(&buffer);
        if is_first {
            // Only the shim's first line can be an acknowledgement. It is
            // consumed here and never answered, so the MCP stream the CLI
            // sees is untouched; a stale or unknown token changes nothing.
            if let Some(token) = launch_ack_token(line.trim()) {
                if !pilot.acknowledge_launch(&token) {
                    log::debug!("mesa-pilot bridge ignored a launch acknowledgement");
                }
                continue;
            }
        }
        let Some(response) = server.handle_line(line.trim()).await else {
            continue;
        };
        if write_half.write_all(response.as_bytes()).await.is_err() {
            return;
        }
        if write_half.write_all(b"\n").await.is_err() {
            return;
        }
        if write_half.flush().await.is_err() {
            return;
        }
    }
}

/// POSIX `/bin/bash` script forwarding stdio to the daemon's TCP bridge.
pub fn guest_bridge_script(port: u16) -> String {
    format!(
        "#!/bin/bash\n\
         # Generated by Mesa. Forwards MCP stdio to the in-daemon bridge.\n\
         PORT={port}\n\
         exec 3<>/dev/tcp/127.0.0.1/$PORT || {{ \
         echo \"mesa-pilot bridge unavailable on 127.0.0.1:$PORT\" >&2; exit 1; }}\n\
         # The CLI that started this script passes its launch token down in its\n\
         # environment: presenting it first proves that CLI is running.\n\
         if [ -n \"${{MESA_PILOT_LAUNCH:-}}\" ]; then\n\
         printf '{{\"{LAUNCH_ACK_KEY}\":\"%s\"}}\\n' \"$MESA_PILOT_LAUNCH\" >&3\n\
         fi\n\
         cat <&3 &\n\
         reader=$!\n\
         cat >&3\n\
         exec 3>&-\n\
         kill \"$reader\" 2>/dev/null\n\
         wait \"$reader\" 2>/dev/null\n\
         exit 0\n"
    )
}

/// Write `<rootfs>/usr/local/bin/mesa-pilot` (`0755`) for the bound port.
pub fn ensure_guest_bridge(rootfs: &Path, port: u16) -> Result<PathBuf, String> {
    if port == 0 {
        return Err("the mesa-pilot bridge is not running".to_owned());
    }
    let bin_dir = rootfs.join("usr/local/bin");
    std::fs::create_dir_all(&bin_dir)
        .map_err(|err| format!("cannot create {}: {err}", bin_dir.display()))?;
    let path = bin_dir.join("mesa-pilot");
    std::fs::write(&path, guest_bridge_script(port))
        .map_err(|err| format!("cannot write {}: {err}", path.display()))?;
    let mut permissions = std::fs::metadata(&path)
        .map_err(|err| format!("missing {}: {err}", path.display()))?
        .permissions();
    permissions.set_mode(0o755);
    std::fs::set_permissions(&path, permissions)
        .map_err(|err| format!("cannot chmod {}: {err}", path.display()))?;
    Ok(path)
}

/// Write the guest bridge when a complete Ubuntu tree is already staged.
pub fn ensure_guest_bridge_if_ready(data_dir: &Path, port: u16) -> Result<Option<PathBuf>, String> {
    if port == 0 || !crate::ubuntu::ubuntu_ready(data_dir) {
        return Ok(None);
    }
    let rootfs = crate::ubuntu::ubuntu_rootfs_dir(data_dir);
    ensure_guest_bridge(&rootfs, port).map(Some)
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt;
    use std::sync::Arc;

    use serde_json::Value;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    use tokio_util::sync::CancellationToken;

    use super::{
        ensure_guest_bridge, ensure_guest_bridge_if_ready, guest_bridge_script, launch_ack_token,
        start_pilot_bridge, GUEST_BRIDGE_PATH,
    };
    use crate::pilot::rish::{RishFuture, RishOutput, RishRunner, DEFAULT_APP_ID};
    use crate::pilot::PilotService;

    struct NoopRunner;

    impl RishRunner for NoopRunner {
        fn run_shell<'a>(
            &'a self,
            _cmd: &'a str,
            _cancel: &'a CancellationToken,
        ) -> RishFuture<'a> {
            Box::pin(async { Ok(RishOutput::default()) })
        }
    }

    #[tokio::test]
    async fn bridge_answers_json_rpc_over_loopback() {
        let dir = tempfile::tempdir().expect("tempdir");
        let service = Arc::new(PilotService::with_runner(
            dir.path(),
            DEFAULT_APP_ID,
            Arc::new(NoopRunner),
        ));
        let port = start_pilot_bridge(Arc::clone(&service))
            .await
            .expect("bridge port");
        assert!(port > 0);

        let mut stream = tokio::net::TcpStream::connect(("127.0.0.1", port))
            .await
            .expect("connect");
        stream
            .write_all(b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"initialize\"}\n")
            .await
            .expect("write");
        stream.flush().await.expect("flush");
        let mut reader = BufReader::new(stream);
        let mut line = String::new();
        reader.read_line(&mut line).await.expect("read line");
        let response: Value = serde_json::from_str(&line).expect("json");
        assert_eq!(response["result"]["serverInfo"]["name"], "mesa-pilot");
        assert_eq!(response["id"].as_i64(), Some(1));
    }

    #[test]
    fn guest_bridge_script_relays_tcp_stdio() {
        let script = guest_bridge_script(43210);
        assert!(script.starts_with("#!/bin/bash"));
        assert!(script.contains("PORT=43210"));
        assert!(script.contains("/dev/tcp/127.0.0.1/$PORT"));
        assert!(script.contains("cat >&3"));
        assert!(script.contains("cat <&3 &"));
        assert_eq!(GUEST_BRIDGE_PATH, "/usr/local/bin/mesa-pilot");
    }

    #[test]
    fn guest_bridge_script_presents_the_inherited_launch_token_before_any_relay() {
        let script = guest_bridge_script(43210);
        let connect = script.find("exec 3<>/dev/tcp").expect("connect");
        let present = script
            .find("\"mesa_launch_ack\":\"%s\"")
            .expect("acknowledgement line");
        let relay = script.find("cat <&3 &").expect("relay");
        assert!(connect < present && present < relay, "{script}");
        // Only a token the CLI actually passed down is ever presented, and the
        // script never invents or logs one.
        assert!(script.contains("-n \"${MESA_PILOT_LAUNCH:-}\""), "{script}");
        assert!(script.contains("\"$MESA_PILOT_LAUNCH\" >&3"), "{script}");
    }

    #[test]
    fn only_a_lone_string_member_is_an_acknowledgement_line() {
        let token = "0123456789abcdef0123456789abcdef";
        assert_eq!(
            launch_ack_token(&format!("{{\"mesa_launch_ack\":\"{token}\"}}")),
            Some(token.to_owned())
        );
        for line in [
            "",
            "not json",
            "[]",
            r#"{"jsonrpc":"2.0","id":1,"method":"initialize"}"#,
            r#"{"mesa_launch_ack":5}"#,
            r#"{"mesa_launch_ack":"x","id":1}"#,
        ] {
            assert_eq!(launch_ack_token(line), None, "{line:?}");
        }
    }

    #[tokio::test]
    async fn launch_acknowledgement_wakes_only_its_attempt_and_is_never_answered() {
        let dir = tempfile::tempdir().expect("tempdir");
        let service = Arc::new(PilotService::with_runner(
            dir.path(),
            DEFAULT_APP_ID,
            Arc::new(NoopRunner),
        ));
        let port = start_pilot_bridge(Arc::clone(&service))
            .await
            .expect("bridge port");
        service.register_harness("cli-x", 1, CancellationToken::new(), true);
        let mut proof = service
            .begin_launch_attempt("cli-x", 1)
            .expect("a pending explicit run gets a token");
        let token = proof.nonce().to_owned();

        // A stale or unknown token as the first line wakes nobody, and the
        // line is consumed: the first reply is the answer to `initialize`.
        let mut forged = tokio::net::TcpStream::connect(("127.0.0.1", port))
            .await
            .expect("connect");
        forged
            .write_all(
                b"{\"mesa_launch_ack\":\"00000000000000000000000000000000\"}\n\
                  {\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"initialize\"}\n",
            )
            .await
            .expect("write");
        let mut reader = BufReader::new(forged);
        let mut line = String::new();
        reader.read_line(&mut line).await.expect("read line");
        let reply: Value = serde_json::from_str(&line).expect("json");
        assert_eq!(reply["id"].as_i64(), Some(1), "{line}");
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(200), proof.acknowledged())
                .await
                .is_err(),
            "a forged token woke the run"
        );

        // The attempt's own token as the first line wakes its run.
        let mut real = tokio::net::TcpStream::connect(("127.0.0.1", port))
            .await
            .expect("connect");
        real.write_all(
            format!(
                "{{\"mesa_launch_ack\":\"{token}\"}}\n\
                 {{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"initialize\"}}\n"
            )
            .as_bytes(),
        )
        .await
        .expect("write");
        let mut reader = BufReader::new(real);
        let mut line = String::new();
        reader.read_line(&mut line).await.expect("read line");
        let reply: Value = serde_json::from_str(&line).expect("json");
        assert_eq!(reply["id"].as_i64(), Some(2), "{line}");
        let woken = tokio::time::timeout(std::time::Duration::from_secs(5), proof.acknowledged())
            .await
            .expect("the acknowledgement arrives");
        assert!(woken);

        // A token is spent by its first use and ignored as a later line.
        assert!(!service.acknowledge_launch(&token));
    }

    #[test]
    fn guest_bridge_is_written_executable() {
        let dir = tempfile::tempdir().expect("tempdir");
        let rootfs = dir.path().join("ubuntu");
        std::fs::create_dir_all(rootfs.join("usr")).expect("rootfs");
        let path = ensure_guest_bridge(&rootfs, 8080).expect("bridge");
        assert_eq!(
            std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o755
        );
        assert!(std::fs::read_to_string(&path)
            .expect("script")
            .contains("PORT=8080"));
        assert!(ensure_guest_bridge(&rootfs, 0).is_err());
        // No Ubuntu marker yet, so the daemon start path is a clean no-op.
        assert_eq!(ensure_guest_bridge_if_ready(dir.path(), 8080), Ok(None));
    }
}

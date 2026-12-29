//! Loopback JSON-RPC bridge between the vroot guest and the daemon.
//!
//! The daemon binds `127.0.0.1:0` and serves newline-delimited MCP messages.
//! A generated `/usr/local/bin/mesa-pilot` bash script inside the Ubuntu rootfs
//! relays stdio over `/dev/tcp`, so `agy`/`claude` can spawn the MCP server
//! without any Binder or network permission inside the guest.
//!
//! Every connection must authenticate first: the very first line is either
//! `{"mesa_bridge_auth":"<token>"}` or, when the CLI was launched with a
//! per-attempt launch token in its environment (`MESA_PILOT_LAUNCH`),
//! `{"mesa_bridge_auth":"<token>","mesa_launch_ack":"<nonce>"}`. The bridge
//! token is minted per boot from `/dev/urandom` and compared in constant time;
//! a socket whose first line is missing, wrong, or an HTTP verb is closed
//! immediately. The launch acknowledgement is consumed and never answered: it
//! is the proof that the intended CLI really started
//! ([`PilotService::acknowledge_launch`]). A connection, `initialize`,
//! `tools/list` or tool request without a valid bridge token proves nothing and
//! never authorizes anything.

use std::collections::HashMap;
use std::io::Read as _;
use std::net::Ipv4Addr;
use std::os::unix::fs::{OpenOptionsExt as _, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::tcp::{OwnedReadHalf, OwnedWriteHalf};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc::unbounded_channel;
use tokio_util::sync::CancellationToken;

use super::{mcp::PilotServer, PilotService};
use crate::agents::{mcp as agents_mcp, AgentsService, DELEGATE_DEPTH_ENV, DELEGATE_MODE_ENV};
use crate::kling::{mcp as kling_mcp, KlingService};
use crate::mcp::remote::{self, RemoteServers};
use crate::own_tasks::mcp::{ARGUMENT, CHAT_ENV};
use crate::own_tasks::{DeskPort, Place};
use crate::programs::ProgramsPort;
use crate::web_mcp::{mcp as web_mcp_proto, WebMcpService, WebMcpSite};

/// JSON key of the mandatory bridge authentication line.
const BRIDGE_AUTH_KEY: &str = "mesa_bridge_auth";
/// JSON key of the launch acknowledgement, carried by the same first line.
const LAUNCH_ACK_KEY: &str = "mesa_launch_ack";
/// JSON key of the chat whose model wants its triggers and tasks, instead of the pilot.
const TASKS_KEY: &str = "mesa_tasks_of";
/// JSON key selecting the built-in `mesa-kling` MCP server.
const KLING_KEY: &str = "mesa_kling";
/// Optional chat id carried on `mesa-kling` connections for approval & wakeup.
const KLING_CHAT_KEY: &str = "mesa_chat";
/// JSON key selecting one of the built-in research WebView MCPs (`reddit` | `x` | `youtube`).
const WEB_MCP_KEY: &str = "mesa_web_mcp";
/// JSON key selecting the built-in Orchestrator V3 (`mesa-agents`) MCP server.
const AGENTS_KEY: &str = "mesa_agents";
/// JSON key of the id of a remote MCP server of the user.
const REMOTE_KEY: &str = "mesa_remote";
/// Delegation depth carried from `MESA_DELEGATE_DEPTH` (0 = top-level chat, >=1 = delegated worker).
const DEPTH_KEY: &str = "mesa_depth";
/// Delegation mode carried from `MESA_DELEGATE_MODE` (`"research"` | `"edit"`).
const DELEGATE_MODE_KEY: &str = "mesa_delegate_mode";
/// JSON key of a call of `mesa-run`, and of the process that it comes from.
const RUN_KEY: &str = "mesa_run";
const FROM_KEY: &str = "from";

/// Largest single JSON-RPC line accepted from a guest.
const MAX_LINE_BYTES: usize = 1024 * 1024;
/// Idle timeout for one bridge connection.
const IDLE_TIMEOUT: Duration = Duration::from_secs(900);
const TASKS_IDLE_TIMEOUT: Duration = Duration::from_secs(24 * 60 * 60);

/// Length in bytes of a minted bridge token (32 random bytes, hex encoded).
const BRIDGE_TOKEN_BYTES: usize = 32;

/// HTTP verbs a browser or scanner would send; such a socket is never ours.
const HTTP_VERBS: [&str; 7] = ["GET", "POST", "PUT", "HEAD", "OPTIONS", "DELETE", "PATCH"];

/// Mint a per-boot bridge token: 32 bytes from `/dev/urandom`, hex encoded.
///
/// Falls back to a time- and address-mixed value only when the CSPRNG cannot be
/// read, which never happens on Android but keeps the bridge startable.
pub fn mint_bridge_token() -> String {
    let mut bytes = [0u8; BRIDGE_TOKEN_BYTES];
    let filled = std::fs::File::open("/dev/urandom")
        .and_then(|mut file| file.read_exact(&mut bytes))
        .is_ok();
    if !filled {
        let seed = format!("{:?}-{}", std::time::SystemTime::now(), std::process::id());
        // Mix the fallback seed through the default hasher into all bytes.
        use std::hash::{Hash, Hasher};
        for chunk in bytes.chunks_mut(8) {
            let mut hasher = std::collections::hash_map::DefaultHasher::new();
            seed.hash(&mut hasher);
            chunk.len().hash(&mut hasher);
            let word = hasher.finish().to_le_bytes();
            chunk.copy_from_slice(&word[..chunk.len()]);
        }
    }
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// Constant-time byte comparison of two secrets of any length.
fn constant_time_eq(left: &[u8], right: &[u8]) -> bool {
    // Fold the length difference into the accumulator so equal prefixes of
    // different lengths still compare unequal.
    let mut diff = (left.len() ^ right.len()) as u8;
    let len = left.len().max(right.len());
    for index in 0..len {
        let a = left.get(index).copied().unwrap_or(0);
        let b = right.get(index).copied().unwrap_or(0);
        diff |= a ^ b;
    }
    std::hint::black_box(diff) == 0
}

/// The parsed content of a bridge first line.
#[derive(Debug, PartialEq, Eq)]
enum BridgeAuth {
    /// Bridge token only.
    Authenticated,
    /// Bridge token plus a launch acknowledgement nonce.
    AuthenticatedWithLaunch(String),
    /// Bridge token, for the triggers and tasks of this chat.
    Tasks(String),
    /// Bridge token, for the built-in Kling AI consumer MCP server.
    Kling(String, u32),
    /// Bridge token, for one built-in research WebView MCP (`reddit` | `x` | `youtube`).
    WebMcp(WebMcpSite, u32, String),
    /// Bridge token, for the built-in Orchestrator V3 (`mesa-agents`) MCP server.
    Agents(String, u32),
    /// Bridge token, for the remote MCP server with this id.
    Remote(String),
    /// Bridge token, to run a program of the Linux beside Ubuntu.
    Run { call: String, from: u32 },
}

/// True when `line` starts with an HTTP verb followed by a space or the end.
fn looks_like_http(line: &str) -> bool {
    let head = line.trim_start();
    HTTP_VERBS.iter().any(|verb| {
        head.strip_prefix(verb)
            .is_some_and(|rest| rest.is_empty() || rest.starts_with(' '))
    })
}

/// Validate the mandatory first line against the per-boot `expected` token.
///
/// Returns `None` for anything that is not a well-formed authentication line
/// with a matching token; the caller closes that socket at once.
fn parse_bridge_auth(line: &str, expected: &str) -> Option<BridgeAuth> {
    let line = line.trim();
    if line.is_empty() || looks_like_http(line) {
        return None;
    }
    let value: serde_json::Value = serde_json::from_str(line).ok()?;
    let object = value.as_object()?;
    let presented = object.get(BRIDGE_AUTH_KEY)?.as_str()?;
    if !constant_time_eq(presented.as_bytes(), expected.as_bytes()) {
        return None;
    }
    if let Some(chat) = object.get(TASKS_KEY) {
        return Some(BridgeAuth::Tasks(chat.as_str()?.to_owned()));
    }
    let depth = object
        .get(DEPTH_KEY)
        .and_then(|v| {
            v.as_u64()
                .or_else(|| v.as_str().and_then(|s| s.trim().parse::<u64>().ok()))
        })
        .unwrap_or(0) as u32;
    let delegate_mode = object
        .get(DELEGATE_MODE_KEY)
        .and_then(serde_json::Value::as_str)
        .unwrap_or("")
        .to_owned();
    if object.get(KLING_KEY).and_then(serde_json::Value::as_bool) == Some(true) {
        let chat = object
            .get(KLING_CHAT_KEY)
            .and_then(serde_json::Value::as_str)
            .unwrap_or("")
            .to_owned();
        return Some(BridgeAuth::Kling(chat, depth));
    }
    if object.get(AGENTS_KEY).and_then(serde_json::Value::as_bool) == Some(true) {
        let chat = object
            .get(KLING_CHAT_KEY)
            .and_then(serde_json::Value::as_str)
            .unwrap_or("")
            .to_owned();
        return Some(BridgeAuth::Agents(chat, depth));
    }
    if let Some(site_key) = object.get(WEB_MCP_KEY).and_then(serde_json::Value::as_str) {
        return WebMcpSite::parse(site_key).map(|s| BridgeAuth::WebMcp(s, depth, delegate_mode));
    }
    if let Some(id) = object.get(REMOTE_KEY) {
        return Some(BridgeAuth::Remote(id.as_str()?.to_owned()));
    }
    if let Some(call) = object.get(RUN_KEY) {
        let from = object.get(FROM_KEY)?.as_u64()?;
        return Some(BridgeAuth::Run {
            call: call.as_str()?.to_owned(),
            from: u32::try_from(from).ok()?,
        });
    }
    match object.get(LAUNCH_ACK_KEY) {
        None => Some(BridgeAuth::Authenticated),
        Some(ack) => ack
            .as_str()
            .map(|nonce| BridgeAuth::AuthenticatedWithLaunch(nonce.to_owned())),
    }
}

/// Bind a loopback listener on a random port and serve MCP on it.
pub async fn start_pilot_bridge(
    pilot: Arc<PilotService>,
    desk: DeskPort,
    programs: Option<ProgramsPort>,
) -> Result<u16, String> {
    start_pilot_bridge_full(pilot, desk, programs, None, None, None, Arc::default()).await
}

/// Bind the loopback MCP listener with optional built-in Kling MCP support.
pub async fn start_pilot_bridge_with_kling(
    pilot: Arc<PilotService>,
    desk: DeskPort,
    programs: Option<ProgramsPort>,
    kling: Option<Arc<KlingService>>,
) -> Result<u16, String> {
    start_pilot_bridge_full(pilot, desk, programs, kling, None, None, Arc::default()).await
}

/// Bind the loopback MCP listener with optional built-in Kling, WebView research, and Agents MCPs.
pub async fn start_pilot_bridge_full(
    pilot: Arc<PilotService>,
    desk: DeskPort,
    programs: Option<ProgramsPort>,
    kling: Option<Arc<KlingService>>,
    web_mcp: Option<Arc<WebMcpService>>,
    agents: Option<Arc<AgentsService>>,
    remotes: Arc<RemoteServers>,
) -> Result<u16, String> {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
        .await
        .map_err(|err| format!("cannot bind the mesa-pilot bridge: {err}"))?;
    let port = listener
        .local_addr()
        .map_err(|err| format!("cannot read the mesa-pilot bridge port: {err}"))?
        .port();
    // One token per boot, shared by the listener and the generated script.
    let token = mint_bridge_token();
    pilot.set_bridge_token(token.clone());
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
                    let (expected, desk) = (token.clone(), desk.clone());
                    let programs = programs.clone();
                    let kling = kling.clone();
                    let web_mcp = web_mcp.clone();
                    let agents = agents.clone();
                    let remotes = Arc::clone(&remotes);
                    tokio::spawn(async move {
                        serve_connection(
                            stream, server, service, desk, programs, kling, web_mcp, agents,
                            remotes, expected,
                        )
                        .await;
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

/// Which in-daemon MCP server owns an authenticated bridge connection.
enum BridgeRoute {
    Pilot,
    Tasks(crate::own_tasks::DeskLink),
    Kling(String, u32, Arc<KlingService>),
}

/// Serve one guest connection until it closes or goes idle.
///
/// The first line must authenticate (see [`parse_bridge_auth`]); anything else
/// closes the socket before a single byte is answered.
#[allow(clippy::too_many_arguments)]
async fn serve_connection(
    stream: TcpStream,
    server: Arc<PilotServer>,
    pilot: Arc<PilotService>,
    desk: DeskPort,
    programs: Option<ProgramsPort>,
    kling: Option<Arc<KlingService>>,
    web_mcp: Option<Arc<WebMcpService>>,
    agents: Option<Arc<AgentsService>>,
    remotes: Arc<RemoteServers>,
    expected: String,
) {
    let (read_half, mut write_half) = stream.into_split();
    let mut reader = BufReader::new(read_half);
    let mut buffer: Vec<u8> = Vec::new();
    // The mandatory authentication line, read before any MCP traffic.
    buffer.clear();
    let read = tokio::time::timeout(IDLE_TIMEOUT, reader.read_until(b'\n', &mut buffer)).await;
    let authenticated = match read {
        Ok(Ok(n)) if n > 0 && buffer.len() <= MAX_LINE_BYTES => {
            let line = String::from_utf8_lossy(&buffer);
            match parse_bridge_auth(&line, &expected) {
                Some(auth) => Some(auth),
                None => {
                    log::debug!("mesa-pilot bridge closed an unauthenticated connection");
                    None
                }
            }
        }
        _ => None,
    };
    let Some(auth) = authenticated else {
        // Drop the socket without a reply: no error text, no token echo.
        let _ = write_half.shutdown().await;
        return;
    };
    let route = match auth {
        BridgeAuth::AuthenticatedWithLaunch(nonce) => {
            if !pilot.acknowledge_launch(&nonce) {
                log::debug!("mesa-pilot bridge ignored a launch acknowledgement");
            }
            BridgeRoute::Pilot
        }
        BridgeAuth::Tasks(session_id) => BridgeRoute::Tasks(desk.link(Place {
            session_id,
            ..Place::default()
        })),
        BridgeAuth::Kling(chat, depth) => match kling {
            Some(kling) => BridgeRoute::Kling(chat, depth, kling),
            None => {
                let _ = write_half.shutdown().await;
                return;
            }
        },
        BridgeAuth::WebMcp(site, depth, mode) => {
            let Some(web_mcp) = web_mcp else {
                let _ = write_half.shutdown().await;
                return;
            };
            serve_web_mcp_connection(
                reader,
                write_half,
                site,
                depth,
                mode,
                web_mcp,
                TASKS_IDLE_TIMEOUT,
            )
            .await;
            return;
        }
        BridgeAuth::Agents(chat, depth) => {
            let Some(agents) = agents else {
                let _ = write_half.shutdown().await;
                return;
            };
            serve_agents_connection(reader, write_half, chat, depth, agents, TASKS_IDLE_TIMEOUT)
                .await;
            return;
        }
        BridgeAuth::Remote(id) => {
            remote::serve(remotes.get(&id), reader, write_half).await;
            return;
        }
        BridgeAuth::Authenticated => BridgeRoute::Pilot,
        BridgeAuth::Run { call, from } => {
            if let Some(programs) = programs {
                // The caller sends one line only, so nothing of it is lost in `reader`.
                let caller = reader.into_inner();
                crate::programs::serve(programs, &call, from, caller, write_half).await;
            }
            return;
        }
    };
    // A model may think for long before it wants to wake up again.
    let idle = match route {
        BridgeRoute::Tasks(_) | BridgeRoute::Kling(..) => TASKS_IDLE_TIMEOUT,
        BridgeRoute::Pilot => IDLE_TIMEOUT,
    };
    loop {
        buffer.clear();
        let read = tokio::time::timeout(idle, reader.read_until(b'\n', &mut buffer)).await;
        match read {
            Ok(Ok(0)) => return,
            Ok(Ok(_)) => {}
            Ok(Err(err)) => {
                log::debug!("mesa-pilot bridge read failed: {err}");
                return;
            }
            Err(_) => return,
        }
        if buffer.len() > MAX_LINE_BYTES {
            log::warn!("mesa-pilot bridge dropped an oversized request");
            continue;
        }
        let line = String::from_utf8_lossy(&buffer);
        let response = match &route {
            BridgeRoute::Tasks(desk) => crate::own_tasks::mcp::handle_line(line.trim(), desk).await,
            BridgeRoute::Kling(chat, depth, kling) => {
                if *depth > 0 {
                    handle_disabled_delegate_line(line.trim(), kling_mcp::SERVER)
                } else {
                    kling_mcp::handle_line(line.trim(), chat, kling).await
                }
            }
            BridgeRoute::Pilot => server.handle_line(line.trim()).await,
        };
        let Some(response) = response else {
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

/// Serve a persistent `mesa-youtube`/`mesa-x`/`mesa-reddit` connection with
/// `notifications/cancelled` and disconnect cancellation so long video-watch
/// calls drop immediately (killing guest `ffmpeg` and removing temp files).
async fn serve_web_mcp_connection(
    mut reader: BufReader<OwnedReadHalf>,
    mut write_half: OwnedWriteHalf,
    site: WebMcpSite,
    depth: u32,
    mode: String,
    svc: Arc<WebMcpService>,
    idle: Duration,
) {
    let (out_tx, mut out_rx) = unbounded_channel::<String>();
    let conn_cancel = CancellationToken::new();
    let writer_cancel = conn_cancel.clone();
    let mut writer = tokio::spawn(async move {
        while let Some(response) = out_rx.recv().await {
            if write_half.write_all(response.as_bytes()).await.is_err()
                || write_half.write_all(b"\n").await.is_err()
                || write_half.flush().await.is_err()
            {
                writer_cancel.cancel();
                return;
            }
        }
        let _ = write_half.shutdown().await;
    });

    let in_flight: Arc<Mutex<HashMap<String, CancellationToken>>> =
        Arc::new(Mutex::new(HashMap::new()));
    let mut buffer: Vec<u8> = Vec::new();
    let mut clean_eof = false;
    loop {
        buffer.clear();
        let read = tokio::select! {
            biased;
            _ = conn_cancel.cancelled() => break,
            res = tokio::time::timeout(idle, reader.read_until(b'\n', &mut buffer)) => res,
        };
        match read {
            Ok(Ok(0)) => {
                clean_eof = true;
                break;
            }
            Ok(Ok(_)) => {}
            Ok(Err(err)) => {
                log::debug!("mesa-pilot web_mcp bridge read failed: {err}");
                break;
            }
            Err(_) => break,
        }
        if buffer.len() > MAX_LINE_BYTES {
            log::warn!("mesa-pilot web_mcp bridge dropped an oversized request");
            continue;
        }
        let line = String::from_utf8_lossy(&buffer).trim().to_owned();
        if line.is_empty() {
            continue;
        }
        let Ok(req) = serde_json::from_str::<serde_json::Value>(&line) else {
            continue;
        };
        let method = req.get("method").and_then(serde_json::Value::as_str);
        if method == Some("notifications/cancelled") {
            if let Some(req_id) = req
                .get("params")
                .and_then(|p| p.get("requestId"))
                .filter(|v| !v.is_null())
            {
                let key = req_id.to_string();
                if let Some(tok) = in_flight
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .remove(&key)
                {
                    tok.cancel();
                }
            }
            continue;
        }
        let req_id_key = req
            .get("id")
            .filter(|v| !v.is_null())
            .map(ToString::to_string);
        let req_cancel = conn_cancel.child_token();
        if let Some(ref key) = req_id_key {
            in_flight
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .insert(key.clone(), req_cancel.clone());
        }
        let mode = mode.clone();
        let svc = Arc::clone(&svc);
        let out_tx = out_tx.clone();
        let in_flight = Arc::clone(&in_flight);
        tokio::spawn(async move {
            let response = if depth > 0 && mode != "research" {
                handle_disabled_delegate_line(&line, site.server_name())
            } else {
                tokio::select! {
                    biased;
                    _ = req_cancel.cancelled() => None,
                    resp = web_mcp_proto::handle_line(&line, site, &svc) => resp,
                }
            };
            if let Some(key) = req_id_key {
                in_flight
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .remove(&key);
            }
            if let Some(resp) = response {
                let _ = out_tx.send(resp);
            }
        });
    }
    drop(out_tx);
    if clean_eof {
        if tokio::time::timeout(Duration::from_secs(2), &mut writer)
            .await
            .is_err()
        {
            conn_cancel.cancel();
            let _ = writer.await;
        }
    } else {
        conn_cancel.cancel();
        let _ = writer.await;
    }
}

/// Serve a persistent `mesa-agents` JSON-RPC connection concurrently.
///
/// Each JSON-RPC request runs in its own task so a long `check_agents(wait=true)`
/// or `delegate_tasks(wait=true)` never head-of-line blocks a concurrent or
/// follow-up `check_agents(wait=false)` / `list_agents` / `discard_agent` call on
/// the same stdio MCP connection. `notifications/cancelled` cancels the matching
/// in-flight request's wait without disturbing background workers.
async fn serve_agents_connection(
    mut reader: BufReader<OwnedReadHalf>,
    mut write_half: OwnedWriteHalf,
    chat: String,
    depth: u32,
    svc: Arc<AgentsService>,
    idle: Duration,
) {
    let (out_tx, mut out_rx) = unbounded_channel::<String>();
    let conn_cancel = CancellationToken::new();
    let writer_cancel = conn_cancel.clone();
    let mut writer = tokio::spawn(async move {
        while let Some(response) = out_rx.recv().await {
            if write_half.write_all(response.as_bytes()).await.is_err()
                || write_half.write_all(b"\n").await.is_err()
                || write_half.flush().await.is_err()
            {
                writer_cancel.cancel();
                return;
            }
        }
        let _ = write_half.shutdown().await;
    });

    let in_flight: Arc<Mutex<HashMap<String, CancellationToken>>> =
        Arc::new(Mutex::new(HashMap::new()));
    let mut buffer: Vec<u8> = Vec::new();
    let mut clean_eof = false;
    loop {
        buffer.clear();
        let read = tokio::select! {
            biased;
            _ = conn_cancel.cancelled() => break,
            res = tokio::time::timeout(idle, reader.read_until(b'\n', &mut buffer)) => res,
        };
        match read {
            Ok(Ok(0)) => {
                clean_eof = true;
                break;
            }
            Ok(Ok(_)) => {}
            Ok(Err(err)) => {
                log::debug!("mesa-pilot agents bridge read failed: {err}");
                break;
            }
            Err(_) => break,
        }
        if buffer.len() > MAX_LINE_BYTES {
            log::warn!("mesa-pilot agents bridge dropped an oversized request");
            continue;
        }
        let line = String::from_utf8_lossy(&buffer).trim().to_owned();
        if line.is_empty() {
            continue;
        }
        let Ok(req) = serde_json::from_str::<serde_json::Value>(&line) else {
            continue;
        };
        let method = req.get("method").and_then(serde_json::Value::as_str);
        if method == Some("notifications/cancelled") {
            if let Some(req_id) = req
                .get("params")
                .and_then(|p| p.get("requestId"))
                .filter(|v| !v.is_null())
            {
                let key = req_id.to_string();
                if let Some(tok) = in_flight
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .remove(&key)
                {
                    tok.cancel();
                }
            }
            continue;
        }
        let req_id_key = req
            .get("id")
            .filter(|v| !v.is_null())
            .map(ToString::to_string);
        let req_cancel = conn_cancel.child_token();
        if let Some(ref key) = req_id_key {
            in_flight
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .insert(key.clone(), req_cancel.clone());
        }
        let chat = chat.clone();
        let svc = Arc::clone(&svc);
        let out_tx = out_tx.clone();
        let in_flight = Arc::clone(&in_flight);
        tokio::spawn(async move {
            let response = tokio::select! {
                biased;
                _ = req_cancel.cancelled() => None,
                resp = agents_mcp::handle_line(&line, &chat, depth, &svc) => resp,
            };
            if let Some(key) = req_id_key {
                in_flight
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .remove(&key);
            }
            if let Some(resp) = response {
                let _ = out_tx.send(resp);
            }
        });
    }
    drop(out_tx);
    if clean_eof {
        // Give half-closed fast requests a brief grace window to flush before
        // cancelling any long-running waits from a disconnected client.
        if tokio::time::timeout(Duration::from_secs(2), &mut writer)
            .await
            .is_err()
        {
            conn_cancel.cancel();
            let _ = writer.await;
        }
    } else {
        conn_cancel.cancel();
        let _ = writer.await;
    }
}

/// POSIX `/bin/bash` script forwarding stdio to the daemon's TCP bridge.
///
/// The bridge token is embedded in the script (which is written `0700` and
/// owned by the app UID), presented before any relay, and never printed.
pub fn guest_bridge_script(port: u16, token: &str) -> String {
    let kling_arg = kling_mcp::ARGUMENT;
    let agents_arg = agents_mcp::ARGUMENT;
    let remote_arg = remote::ARGUMENT;
    format!(
        "#!/bin/bash\n\
         # Generated by Mesa. Forwards MCP stdio to the in-daemon bridge.\n\
         umask 077\n\
         PORT={port}\n\
         MESA_BRIDGE_TOKEN='{token}'\n\
         MESA_DEPTH=\"${{{DELEGATE_DEPTH_ENV}:-0}}\"\n\
         MESA_DEPTH=\"${{MESA_DEPTH//[^0-9]/}}\"\n\
         [ -z \"$MESA_DEPTH\" ] && MESA_DEPTH=0\n\
         MESA_DMODE=\"${{{DELEGATE_MODE_ENV}:-}}\"\n\
         MESA_DMODE=\"${{MESA_DMODE//[^a-z]/}}\"\n\
         exec 3<>/dev/tcp/127.0.0.1/$PORT || {{ \
         echo \"mesa-pilot bridge unavailable on 127.0.0.1:$PORT\" >&2; exit 1; }}\n\
         # The bridge requires this token as its first line; the CLI that\n\
         # started this script may also pass its launch token down.\n\
         if [ \"${{1:-}}\" = {ARGUMENT} ]; then\n\
         printf '{{\"{BRIDGE_AUTH_KEY}\":\"%s\",\"{TASKS_KEY}\":\"%s\"}}\\n' \
         \"$MESA_BRIDGE_TOKEN\" \"${{{CHAT_ENV}//[^A-Za-z0-9_-]/}}\" >&3\n\
         elif [ \"${{1:-}}\" = {kling_arg} ]; then\n\
         printf '{{\"{BRIDGE_AUTH_KEY}\":\"%s\",\"{KLING_KEY}\":true,\"{KLING_CHAT_KEY}\":\"%s\",\"{DEPTH_KEY}\":%s}}\\n' \
         \"$MESA_BRIDGE_TOKEN\" \"${{{CHAT_ENV}//[^A-Za-z0-9_-]/}}\" \"$MESA_DEPTH\" >&3\n\
         elif [ \"${{1:-}}\" = {agents_arg} ]; then\n\
         printf '{{\"{BRIDGE_AUTH_KEY}\":\"%s\",\"{AGENTS_KEY}\":true,\"{KLING_CHAT_KEY}\":\"%s\",\"{DEPTH_KEY}\":%s}}\\n' \
         \"$MESA_BRIDGE_TOKEN\" \"${{{CHAT_ENV}//[^A-Za-z0-9_-]/}}\" \"$MESA_DEPTH\" >&3\n\
         elif [ \"${{1:-}}\" = reddit ] || [ \"${{1:-}}\" = x ] || [ \"${{1:-}}\" = youtube ]; then\n\
         printf '{{\"{BRIDGE_AUTH_KEY}\":\"%s\",\"{WEB_MCP_KEY}\":\"%s\",\"{DEPTH_KEY}\":%s,\"{DELEGATE_MODE_KEY}\":\"%s\"}}\\n' \
         \"$MESA_BRIDGE_TOKEN\" \"$1\" \"$MESA_DEPTH\" \"$MESA_DMODE\" >&3\n\
         elif [ \"${{1:-}}\" = {remote_arg} ]; then\n\
         MESA_REMOTE=\"${{2:-}}\"\n\
         printf '{{\"{BRIDGE_AUTH_KEY}\":\"%s\",\"{REMOTE_KEY}\":\"%s\"}}\\n' \
         \"$MESA_BRIDGE_TOKEN\" \"${{MESA_REMOTE//[^A-Za-z0-9_-]/}}\" >&3\n\
         elif [ -n \"${{MESA_PILOT_LAUNCH:-}}\" ]; then\n\
         printf '{{\"{BRIDGE_AUTH_KEY}\":\"%s\",\"{LAUNCH_ACK_KEY}\":\"%s\"}}\\n' \
         \"$MESA_BRIDGE_TOKEN\" \"$MESA_PILOT_LAUNCH\" >&3\n\
         else\n\
         printf '{{\"{BRIDGE_AUTH_KEY}\":\"%s\"}}\\n' \"$MESA_BRIDGE_TOKEN\" >&3\n\
         fi\n\
         unset MESA_BRIDGE_TOKEN\n\
         cat <&3 &\n\
         reader=$!\n\
         cat >&3\n\
         exec 3>&-\n\
         kill \"$reader\" 2>/dev/null\n\
         wait \"$reader\" 2>/dev/null\n\
         exit 0\n"
    )
}

/// Answer MCP requests with an empty toolset when a server is disabled for delegated workers.
fn handle_disabled_delegate_line(line: &str, server_name: &str) -> Option<String> {
    let request: serde_json::Value = serde_json::from_str(line).ok()?;
    let id = request.get("id").filter(|id| !id.is_null())?.clone();
    let method = request.get("method").and_then(serde_json::Value::as_str)?;
    let result = match method {
        "initialize" => serde_json::json!({
            "protocolVersion": "2024-11-05",
            "capabilities": { "tools": { "listChanged": false } },
            "serverInfo": { "name": server_name, "version": env!("CARGO_PKG_VERSION") },
        }),
        "ping" => serde_json::json!({}),
        "tools/list" => serde_json::json!({ "tools": [] }),
        "tools/call" => serde_json::json!({
            "content": [{ "type": "text", "text": format!("{server_name} is disabled for delegated workers.") }],
            "isError": true
        }),
        _ => {
            let error = serde_json::json!({ "code": -32601, "message": format!("no {method}") });
            return Some(
                serde_json::json!({ "jsonrpc": "2.0", "id": id, "error": error }).to_string(),
            );
        }
    };
    Some(serde_json::json!({ "jsonrpc": "2.0", "id": id, "result": result }).to_string())
}

/// Write `<rootfs>/usr/local/bin/mesa-pilot` (`0700`) for the bound port.
///
/// The script carries the per-boot bridge token, so it is readable only by the
/// owner (the app UID): group and other have no access at all.
pub fn ensure_guest_bridge(rootfs: &Path, port: u16, token: &str) -> Result<PathBuf, String> {
    if port == 0 {
        return Err("the mesa-pilot bridge is not running".to_owned());
    }
    if token.is_empty() {
        return Err("the mesa-pilot bridge has no token".to_owned());
    }
    let bin_dir = rootfs.join("usr/local/bin");
    std::fs::create_dir_all(&bin_dir)
        .map_err(|err| format!("cannot create {}: {err}", bin_dir.display()))?;
    let path = bin_dir.join("mesa-pilot");
    // Create the file owner-only from the first byte, then replace it.
    let tmp = bin_dir.join(".mesa-pilot.new");
    let _ = std::fs::remove_file(&tmp);
    {
        use std::io::Write as _;
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o700)
            .open(&tmp)
            .map_err(|err| format!("cannot create {}: {err}", tmp.display()))?;
        file.write_all(guest_bridge_script(port, token).as_bytes())
            .map_err(|err| format!("cannot write {}: {err}", tmp.display()))?;
    }
    std::fs::rename(&tmp, &path)
        .map_err(|err| format!("cannot install {}: {err}", path.display()))?;
    let mut permissions = std::fs::metadata(&path)
        .map_err(|err| format!("missing {}: {err}", path.display()))?
        .permissions();
    permissions.set_mode(0o700);
    std::fs::set_permissions(&path, permissions)
        .map_err(|err| format!("cannot chmod {}: {err}", path.display()))?;
    Ok(path)
}

/// Write the guest bridge when a complete Ubuntu tree is already staged.
pub fn ensure_guest_bridge_if_ready(
    data_dir: &Path,
    port: u16,
    token: &str,
) -> Result<Option<PathBuf>, String> {
    if port == 0 || !crate::ubuntu::ubuntu_ready(data_dir) {
        return Ok(None);
    }
    let rootfs = crate::ubuntu::ubuntu_rootfs_dir(data_dir);
    ensure_guest_bridge(&rootfs, port, token).map(Some)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The script that a CLI starts, against the real bridge.
    #[tokio::test]
    async fn a_cli_in_a_chat_reaches_its_triggers_and_tasks() {
        let dir = tempfile::tempdir().expect("a folder");
        let pilot = Arc::new(PilotService::new(dir.path(), "com.thamir.mesa"));
        let (desk, mut asks) = DeskPort::new();
        let port = start_pilot_bridge(Arc::clone(&pilot), desk, None)
            .await
            .expect("a port");
        let script = dir.path().join("mesa-pilot");
        std::fs::write(&script, guest_bridge_script(port, &pilot.bridge_token())).expect("a file");
        let ask = async |chat: &str, line: &str| {
            let mut cli = tokio::process::Command::new("bash")
                .arg(&script)
                .arg(ARGUMENT)
                .env(CHAT_ENV, chat)
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::piped())
                .kill_on_drop(true)
                .spawn()
                .expect("starts");
            let mut stdin = cli.stdin.take().expect("stdin");
            let line = format!("{line}\n");
            stdin.write_all(line.as_bytes()).await.expect("written");
            let mut answer = String::new();
            let mut stdout = BufReader::new(cli.stdout.take().expect("stdout"));
            stdout.read_line(&mut answer).await.expect("an answer");
            serde_json::from_str::<serde_json::Value>(&answer).expect("JSON")
        };
        let list = r#"{"jsonrpc":"2.0","id":1,"method":"tools/list"}"#;
        let tools = ask("ses_1a", list).await;
        assert_eq!(tools["result"]["tools"][0]["name"], "set_trigger");
        // Someone has started it by hand in the terminal.
        let tools = ask("", list).await;
        assert_eq!(tools["result"]["tools"].as_array().map(Vec::len), Some(0));

        let session = tokio::spawn(async move {
            let asked = asks.recv().await.expect("a question");
            let _ = asked.reply.send(Ok("nothing".to_owned()));
            asked.place.session_id
        });
        let call =
            r#"{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"list_tasks"}}"#;
        let answer = ask("ses_1a", call).await;
        assert_eq!(answer["result"]["content"][0]["text"], "nothing");
        assert_eq!(session.await.expect("ends"), "ses_1a");
    }

    #[test]
    fn minted_tokens_are_64_hex_chars_and_unique() {
        let first = mint_bridge_token();
        let second = mint_bridge_token();
        assert_eq!(first.len(), BRIDGE_TOKEN_BYTES * 2);
        assert!(first.chars().all(|c| c.is_ascii_hexdigit()));
        assert_ne!(first, second);
    }

    #[test]
    fn constant_time_eq_matches_ordinary_equality() {
        assert!(constant_time_eq(b"abc", b"abc"));
        assert!(!constant_time_eq(b"abc", b"abd"));
        assert!(!constant_time_eq(b"abc", b"abcd"));
        assert!(!constant_time_eq(b"", b"a"));
        assert!(constant_time_eq(b"", b""));
    }

    #[test]
    fn parse_bridge_auth_requires_the_exact_token() {
        let token = "deadbeef";
        assert_eq!(
            parse_bridge_auth(r#"{"mesa_bridge_auth":"deadbeef"}"#, token),
            Some(BridgeAuth::Authenticated)
        );
        assert_eq!(
            parse_bridge_auth(
                r#"{"mesa_bridge_auth":"deadbeef","mesa_launch_ack":"n1"}"#,
                token
            ),
            Some(BridgeAuth::AuthenticatedWithLaunch("n1".to_owned()))
        );
        assert_eq!(
            parse_bridge_auth(
                r#"{"mesa_bridge_auth":"deadbeef","mesa_kling":true}"#,
                token
            ),
            Some(BridgeAuth::Kling(String::new(), 0))
        );
        assert_eq!(
            parse_bridge_auth(
                r#"{"mesa_bridge_auth":"deadbeef","mesa_agents":true,"mesa_chat":"s1","mesa_depth":1}"#,
                token
            ),
            Some(BridgeAuth::Agents("s1".to_owned(), 1))
        );
        assert_eq!(
            parse_bridge_auth(
                r#"{"mesa_bridge_auth":"deadbeef","mesa_web_mcp":"reddit"}"#,
                token
            ),
            Some(BridgeAuth::WebMcp(WebMcpSite::Reddit, 0, String::new()))
        );
        // Missing, empty, wrong, truncated and over-long tokens are refused.
        for line in [
            "",
            "{}",
            r#"{"mesa_bridge_auth":""}"#,
            r#"{"mesa_bridge_auth":"deadbee"}"#,
            r#"{"mesa_bridge_auth":"deadbeef0"}"#,
            r#"{"mesa_bridge_auth":"DEADBEEF"}"#,
            r#"{"mesa_bridge_auth":123}"#,
            r#"{"mesa_bridge_auth":"deadbeef","mesa_launch_ack":7}"#,
            "not json",
        ] {
            assert_eq!(parse_bridge_auth(line, token), None, "accepted {line:?}");
        }
    }

    #[test]
    fn http_verbs_are_recognized_and_never_authenticate() {
        for line in [
            "GET / HTTP/1.1",
            "POST /mcp HTTP/1.1",
            "PUT /",
            "HEAD / HTTP/1.0",
            "OPTIONS * HTTP/1.1",
            "DELETE /x",
            "PATCH /mcp HTTP/1.1",
            "  GET /",
            "GET",
        ] {
            assert!(looks_like_http(line), "{line:?}");
            assert_eq!(parse_bridge_auth(line, "tok"), None);
        }
        // A JSON object whose token merely starts with a verb is not HTTP.
        assert!(!looks_like_http(r#"{"mesa_bridge_auth":"GET"}"#));
        assert!(!looks_like_http("GETTING there"));
        assert_eq!(
            parse_bridge_auth(r#"{"mesa_bridge_auth":"GET"}"#, "GET"),
            Some(BridgeAuth::Authenticated)
        );
    }

    #[test]
    fn guest_script_presents_the_token_first_and_never_echoes_it() {
        let script = guest_bridge_script(4242, "s3cret");
        assert!(script.contains("MESA_BRIDGE_TOKEN='s3cret'"));
        assert!(script.contains("PORT=4242"));
        // The token is only ever printed into fd 3 (the socket).
        for line in script.lines().filter(|line| line.contains("s3cret")) {
            assert!(line.contains("MESA_BRIDGE_TOKEN='s3cret'"));
        }
        assert!(script.contains("> /dev/null") || !script.contains("echo $MESA_BRIDGE_TOKEN"));
        assert!(script.contains("mesa_bridge_auth"));
        assert!(script.contains("MESA_PILOT_LAUNCH"));
    }

    #[tokio::test]
    async fn a_cli_reaches_the_kling_mcp_server() {
        let dir = tempfile::tempdir().expect("a folder");
        let pilot = Arc::new(PilotService::new(dir.path(), "com.thamir.mesa"));
        let kling = Arc::new(KlingService::new(dir.path().to_path_buf()));
        kling.apply_status_json(r#"{"signed_in":true,"plan":"Pro","credits_remaining":980}"#);
        let (desk, _asks) = DeskPort::new();
        let port =
            start_pilot_bridge_with_kling(Arc::clone(&pilot), desk, None, Some(Arc::clone(&kling)))
                .await
                .expect("a port");
        let script = dir.path().join("mesa-pilot");
        std::fs::write(&script, guest_bridge_script(port, &pilot.bridge_token())).expect("a file");
        let mut cli = tokio::process::Command::new("bash")
            .arg(&script)
            .arg(kling_mcp::ARGUMENT)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .expect("starts");
        let mut stdin = cli.stdin.take().expect("stdin");
        let call =
            r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"kling_account"}}"#;
        stdin
            .write_all(format!("{call}\n").as_bytes())
            .await
            .expect("written");
        let mut answer = String::new();
        let mut stdout = BufReader::new(cli.stdout.take().expect("stdout"));
        stdout.read_line(&mut answer).await.expect("an answer");
        let parsed: serde_json::Value = serde_json::from_str(&answer).expect("JSON");
        let body = parsed["result"]["content"][0]["text"]
            .as_str()
            .expect("text");
        assert!(body.contains("980"));
    }

    #[tokio::test]
    async fn a_cli_reaches_a_remote_server_through_the_script() {
        let dir = tempfile::tempdir().expect("a folder");
        let pilot = Arc::new(PilotService::new(dir.path(), "com.thamir.mesa"));
        let (desk, _asks) = DeskPort::new();
        let server = remote::tests::server_without_a_stream().await;
        let remotes = Arc::new(RemoteServers::default());
        remotes.set(&[server], &HashMap::new());
        let pilot_too = Arc::clone(&pilot);
        let port = start_pilot_bridge_full(pilot_too, desk, None, None, None, None, remotes)
            .await
            .expect("a port");
        let script = dir.path().join("mesa-pilot");
        std::fs::write(&script, guest_bridge_script(port, &pilot.bridge_token())).expect("a file");
        let ask = async |id: &str| {
            let mut cli = tokio::process::Command::new("bash")
                .arg(&script)
                .args([remote::ARGUMENT, id])
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::piped())
                .kill_on_drop(true)
                .spawn()
                .expect("bash");
            let hello = "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"initialize\",\"params\":{}}\n";
            let mut stdin = cli.stdin.take().expect("stdin");
            let _ = stdin.write_all(hello.as_bytes()).await;
            let mut line = String::new();
            let mut stdout = BufReader::new(cli.stdout.take().expect("stdout"));
            let read = stdout.read_line(&mut line);
            let read = tokio::time::timeout(Duration::from_secs(10), read).await;
            read.expect("in time").expect("a line");
            line
        };
        assert!(ask("mcp-far").await.contains("protocolVersion"));
        // It hears at once that this one is off.
        assert!(ask("mcp-other").await.contains("switched off"));
    }

    #[tokio::test]
    async fn delegate_depth_blocks_agents_and_kling_and_gates_web_mcp_to_research() {
        let dir = tempfile::tempdir().expect("a folder");
        let pilot = Arc::new(PilotService::new(dir.path(), "com.thamir.mesa"));
        let kling = Arc::new(KlingService::new(dir.path().to_path_buf()));
        let transport: Arc<dyn crate::transport::Transport> =
            Arc::new(crate::transport::RecordingTransport::new());
        let web_mcp = Arc::new(WebMcpService::new(transport));
        let agents = Arc::new(AgentsService::new(Arc::clone(&web_mcp)));
        let (desk, _asks) = DeskPort::new();
        let port = start_pilot_bridge_full(
            Arc::clone(&pilot),
            desk,
            None,
            Some(kling),
            Some(web_mcp),
            Some(agents),
            Arc::default(),
        )
        .await
        .expect("a port");
        let script = dir.path().join("mesa-pilot");
        std::fs::write(&script, guest_bridge_script(port, &pilot.bridge_token())).expect("a file");

        let list_tools = async |arg: &str, depth: &str, mode: &str| {
            let mut cmd = tokio::process::Command::new("bash");
            cmd.arg(&script)
                .arg(arg)
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::piped())
                .kill_on_drop(true);
            if !depth.is_empty() {
                cmd.env(DELEGATE_DEPTH_ENV, depth);
            }
            if !mode.is_empty() {
                cmd.env(DELEGATE_MODE_ENV, mode);
            }
            let mut cli = cmd.spawn().expect("starts");
            let mut stdin = cli.stdin.take().expect("stdin");
            stdin
                .write_all(b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"tools/list\"}\n")
                .await
                .expect("written");
            let mut answer = String::new();
            let mut stdout = BufReader::new(cli.stdout.take().expect("stdout"));
            stdout.read_line(&mut answer).await.expect("an answer");
            let parsed: serde_json::Value = serde_json::from_str(&answer).expect("JSON");
            parsed["result"]["tools"]
                .as_array()
                .map(Vec::len)
                .unwrap_or(0)
        };

        // Top-level Orchestrator chat gets all 6 `mesa-agents` tools.
        assert_eq!(list_tools(agents_mcp::ARGUMENT, "0", "").await, 6);
        // Delegated worker (depth=1) gets 0 tools on `mesa-agents` and `mesa-kling`.
        assert_eq!(list_tools(agents_mcp::ARGUMENT, "1", "research").await, 0);
        assert_eq!(list_tools(kling_mcp::ARGUMENT, "1", "research").await, 0);
        // Delegated worker gets `mesa-reddit` only in research mode, never in edit mode.
        assert!(list_tools("reddit", "1", "research").await > 0);
        assert_eq!(list_tools("reddit", "1", "edit").await, 0);
    }

    #[test]
    fn guest_bridge_is_owner_only() {
        let dir = std::env::temp_dir().join(format!("mesa-bridge-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = ensure_guest_bridge(&dir, 1234, "tok").unwrap();
        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o700);
        let body = std::fs::read_to_string(&path).unwrap();
        assert!(body.contains("MESA_BRIDGE_TOKEN='tok'"));
        assert!(ensure_guest_bridge(&dir, 1234, "").is_err());
        assert!(ensure_guest_bridge(&dir, 0, "tok").is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn agents_bridge_dispatches_concurrently_without_head_of_line_blocking() {
        let dir = tempfile::tempdir().expect("a folder");
        let pilot = Arc::new(PilotService::new(dir.path(), "com.thamir.mesa"));
        let transport: Arc<dyn crate::transport::Transport> =
            Arc::new(crate::transport::RecordingTransport::new());
        let web_mcp = Arc::new(WebMcpService::new(transport));
        let agents = Arc::new(AgentsService::new(Arc::clone(&web_mcp)));
        agents.insert_test_worker("ag_1", "Codex");
        let (desk, _asks) = DeskPort::new();
        let port = start_pilot_bridge_full(
            Arc::clone(&pilot),
            desk,
            None,
            None,
            Some(web_mcp),
            Some(Arc::clone(&agents)),
            Arc::default(),
        )
        .await
        .expect("a port");

        // Connect directly over one persistent MCP TCP socket (identical to `mesa-pilot agents`).
        let stream = TcpStream::connect((Ipv4Addr::LOCALHOST, port))
            .await
            .expect("connect");
        let (read_half, mut write_half) = stream.into_split();
        let mut stdout = BufReader::new(read_half);

        let auth = serde_json::json!({
            BRIDGE_AUTH_KEY: pilot.bridge_token(),
            AGENTS_KEY: true,
            KLING_CHAT_KEY: "ses_1",
            DEPTH_KEY: 0,
        });
        write_half
            .write_all(format!("{auth}\n").as_bytes())
            .await
            .expect("auth");

        // 1. Send a blocking check_agents(wait=true, timeout_secs=30) on id 10.
        let wait_req = r#"{"jsonrpc":"2.0","id":10,"method":"tools/call","params":{"name":"check_agents","arguments":{"agent_ids":["ag_1"],"wait":true,"timeout_secs":30}}}"#;
        // 2. Immediately send a non-blocking check_agents(wait=false) on id 11 over the SAME connection.
        let poll_req = r#"{"jsonrpc":"2.0","id":11,"method":"tools/call","params":{"name":"check_agents","arguments":{"agent_ids":["ag_1"],"wait":false}}}"#;
        write_half
            .write_all(format!("{wait_req}\n{poll_req}\n").as_bytes())
            .await
            .expect("write requests");
        write_half.flush().await.expect("flush");

        // id 11 MUST answer immediately instead of blocking behind id 10!
        let mut line = String::new();
        tokio::time::timeout(Duration::from_secs(2), stdout.read_line(&mut line))
            .await
            .expect("check_agents(wait=false) must not block behind check_agents(wait=true)")
            .expect("read");
        let resp11: serde_json::Value = serde_json::from_str(&line).expect("json 11");
        assert_eq!(resp11["id"], 11);
        let text11 = resp11["result"]["content"][0]["text"]
            .as_str()
            .expect("text");
        assert!(text11.contains("\"running\""), "{text11}");

        // 3. Cancel id 10 via MCP notifications/cancelled, then finish ag_1 and verify id 12 completes cleanly.
        let cancel_notif = r#"{"jsonrpc":"2.0","method":"notifications/cancelled","params":{"requestId":10,"reason":"client timeout"}}"#;
        write_half
            .write_all(format!("{cancel_notif}\n").as_bytes())
            .await
            .expect("write cancel");
        write_half.flush().await.expect("flush");
        tokio::time::sleep(Duration::from_millis(50)).await;

        agents.finish_test_worker("ag_1", "Final answer from Codex", None);

        let poll2_req = r#"{"jsonrpc":"2.0","id":12,"method":"tools/call","params":{"name":"check_agents","arguments":{"agent_ids":["ag_1"],"wait":false}}}"#;
        write_half
            .write_all(format!("{poll2_req}\n").as_bytes())
            .await
            .expect("write poll2");
        write_half.flush().await.expect("flush");

        line.clear();
        tokio::time::timeout(Duration::from_secs(2), stdout.read_line(&mut line))
            .await
            .expect("poll2 must respond cleanly")
            .expect("read");
        let resp12: serde_json::Value = serde_json::from_str(&line).expect("json 12");
        // Cancelled id 10 must not emit a stale response ahead of id 12.
        assert_eq!(resp12["id"], 12);
        let text12 = resp12["result"]["content"][0]["text"]
            .as_str()
            .expect("text");
        assert!(text12.contains("Final answer from Codex"), "{text12}");
    }

    #[tokio::test]
    async fn web_mcp_bridge_cancels_in_flight_request_cleanly() {
        let dir = tempfile::tempdir().expect("a folder");
        let pilot = Arc::new(PilotService::new(dir.path(), "com.thamir.mesa"));
        let transport = Arc::new(crate::transport::RecordingTransport::new());
        let web_mcp = Arc::new(WebMcpService::new(Arc::clone(&transport) as _));
        let (desk, _asks) = DeskPort::new();
        let port = start_pilot_bridge_full(
            Arc::clone(&pilot),
            desk,
            None,
            None,
            Some(Arc::clone(&web_mcp)),
            None,
            Arc::default(),
        )
        .await
        .expect("a port");

        let stream = TcpStream::connect((Ipv4Addr::LOCALHOST, port))
            .await
            .expect("connect");
        let (read_half, mut write_half) = stream.into_split();
        let mut stdout = BufReader::new(read_half);

        let auth = serde_json::json!({
            BRIDGE_AUTH_KEY: pilot.bridge_token(),
            WEB_MCP_KEY: "reddit",
            DEPTH_KEY: 0,
            DELEGATE_MODE_KEY: "",
        });
        write_half
            .write_all(format!("{auth}\n").as_bytes())
            .await
            .expect("auth");

        // Start a reddit_video_watch call that waits on a WebView RPC, then cancel it.
        let watch_req = r#"{"jsonrpc":"2.0","id":20,"method":"tools/call","params":{"name":"reddit_video_watch","arguments":{"url_or_id":"1ykx7wp"}}}"#;
        write_half
            .write_all(format!("{watch_req}\n").as_bytes())
            .await
            .expect("write watch");
        write_half.flush().await.expect("flush");

        // Wait briefly for the WebView RPC to be emitted.
        for _ in 0..20 {
            if !transport.host_requests().is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(!transport.host_requests().is_empty());

        // Cancel id 20 and follow up with reddit_account (id 21).
        let cancel = r#"{"jsonrpc":"2.0","method":"notifications/cancelled","params":{"requestId":20,"reason":"user stop"}}"#;
        let acct = r#"{"jsonrpc":"2.0","id":21,"method":"tools/call","params":{"name":"reddit_account","arguments":{}}}"#;
        write_half
            .write_all(format!("{cancel}\n{acct}\n").as_bytes())
            .await
            .expect("write cancel + acct");
        write_half.flush().await.expect("flush");

        let mut line = String::new();
        tokio::time::timeout(Duration::from_secs(2), stdout.read_line(&mut line))
            .await
            .expect("account call responds without waiting for cancelled watch")
            .expect("read");
        let resp21: serde_json::Value = serde_json::from_str(&line).expect("json 21");
        assert_eq!(resp21["id"], 21);
        assert_eq!(resp21["result"]["isError"], false);

        // Late completion of the cancelled RPC must be ignored cleanly.
        let req_payload: serde_json::Value =
            serde_json::from_str(&transport.host_requests()[0].1).expect("rpc json");
        let req_id = req_payload["id"].as_str().expect("id");
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(!web_mcp.complete_rpc(req_id, true, "{}".to_owned()));
    }
}

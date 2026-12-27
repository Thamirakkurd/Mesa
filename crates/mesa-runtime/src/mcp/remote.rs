//! Remote MCP servers for `agy`, through Mesa's bridge.
//!
//! At its start `agy` opens the optional stream of each remote server (`GET`), and reads no
//! message of the user before the server answers that. Some servers answer only with their first
//! ping, 15 seconds later. Here every message is one `POST`, and nothing waits for that stream.
//! What a server would tell without being asked (`tools/list_changed`) is lost with it.

use std::collections::HashMap;
use std::sync::{Arc, PoisonError, RwLock};
use std::time::Duration;

use mesa_proto::{McpServerConfig, McpTransport};
use reqwest::{Client, RequestBuilder, Response};
use serde_json::{json, Value};
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncWrite, AsyncWriteExt};
use tokio::sync::mpsc::{unbounded_channel, UnboundedReceiver, UnboundedSender};
use tokio::task::JoinSet;
use tokio::time::timeout;

use super::probe::{check_http_target, strip_secrets_on_cross_origin_redirect};
use super::sync::entries_json;
use crate::provider::SseDecoder;

/// What `mesa-pilot` is started with for a remote server. The id of the server comes after it.
pub const ARGUMENT: &str = "http";

/// A picture or a 3D model can be a part of a message.
const MAX_MESSAGE_BYTES: usize = 32 * 1024 * 1024;
const CONNECT_WITHIN: Duration = Duration::from_secs(15);
/// For the first words between the two, and for messages that want no answer.
const GREET_WITHIN: Duration = Duration::from_secs(30);
/// A tool may work for long. Servers send pings meanwhile.
const SILENT_FOR: Duration = Duration::from_secs(10 * 60);
const GOODBYE_WITHIN: Duration = Duration::from_secs(3);

/// Where a server is, and what it wants to be told with each message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Remote {
    url: String,
    headers: Vec<(String, String)>,
}

/// The remote servers that are switched on, by their id. Their secrets stay in memory.
#[derive(Default)]
pub struct RemoteServers(RwLock<HashMap<String, Arc<Remote>>>);

impl RemoteServers {
    pub fn set(&self, servers: &[McpServerConfig], secrets: &HashMap<String, String>) {
        let all = servers.iter().filter(|one| one.enabled && relayed(one));
        let all = all.map(|one| {
            let headers = entries_json(&one.headers, secrets).into_iter();
            let headers =
                headers.filter_map(|(key, value)| Some((key, value.as_str()?.to_owned())));
            let remote = Remote {
                url: one.url.trim().to_owned(),
                headers: headers.collect(),
            };
            (one.id.clone(), Arc::new(remote))
        });
        *self.0.write().unwrap_or_else(PoisonError::into_inner) = all.collect();
    }

    pub fn get(&self, id: &str) -> Option<Arc<Remote>> {
        let all = self.0.read().unwrap_or_else(PoisonError::into_inner);
        all.get(id).cloned()
    }
}

/// Whether `agy` reaches this server through Mesa. To all others it goes by itself.
pub fn relayed(server: &McpServerConfig) -> bool {
    let plain = |ch: char| ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-');
    server.transport == McpTransport::Http
        && !server.id.is_empty()
        && server.id.chars().all(plain)
        && check_http_target(server.url.trim()).is_ok()
}

/// What the two agreed on with their first words.
#[derive(Debug, Clone, Default)]
struct Link {
    session: Option<String>,
    version: Option<String>,
}

/// Pass on the messages of one CLI, one a line, until it goes. Without a server, it is told so:
/// it would not notice that nobody listens.
pub async fn serve<R, W>(remote: Option<Arc<Remote>>, mut from: R, to: W)
where
    R: AsyncBufRead + Unpin,
    W: AsyncWrite + Unpin + Send + 'static,
{
    let client = Client::builder()
        .connect_timeout(CONNECT_WITHIN)
        .read_timeout(SILENT_FOR)
        .no_proxy()
        .redirect(strip_secrets_on_cross_origin_redirect())
        .build();
    let Ok(client) = client else {
        log::warn!("no HTTP client for a remote MCP server");
        return;
    };
    let (out, lines) = unbounded_channel();
    // All of them end with this function.
    let mut tasks = JoinSet::new();
    tasks.spawn(write_lines(lines, to));
    let mut link = Link::default();
    let mut buffer = Vec::new();
    loop {
        buffer.clear();
        match from.read_until(b'\n', &mut buffer).await {
            Ok(0) | Err(_) => break,
            Ok(_) if buffer.len() > MAX_MESSAGE_BYTES => {
                log::warn!("dropped an oversized message to a remote MCP server");
                continue;
            }
            Ok(_) => {}
        }
        while tasks.try_join_next().is_some() {}
        let Ok(message) = serde_json::from_slice::<Value>(&buffer) else {
            continue;
        };
        let method = message["method"].as_str().unwrap_or_default();
        let id = message.get("id").filter(|id| !id.is_null()).cloned();
        let greets = method == "initialize";
        let Some(remote) = &remote else {
            if let Some(id) = id.filter(|_| !method.is_empty()) {
                let _ = out.send(failure(&id, "this server is switched off in Mesa"));
            }
            continue;
        };
        let post = post(&client, remote, &link, &message);
        match id.filter(|_| !method.is_empty()) {
            Some(id) if greets => {
                let answer = timeout(GREET_WITHIN, ask(post, &id, &out)).await;
                link = answer.unwrap_or_else(|_| {
                    let _ = out.send(failure(&id, "the server did not answer"));
                    Link::default()
                });
            }
            Some(id) => {
                let out = out.clone();
                tasks.spawn(async move {
                    ask(post, &id, &out).await;
                });
            }
            // The server has to know of these before the next message.
            None => {
                let _ = timeout(GREET_WITHIN, post.send()).await;
            }
        }
    }
    if let Some(remote) = remote.filter(|_| link.session.is_some()) {
        let goodbye = dressed(client.delete(&remote.url), &remote, &link);
        let _ = timeout(GOODBYE_WITHIN, goodbye.send()).await;
    }
}

async fn write_lines<W: AsyncWrite + Unpin>(mut lines: UnboundedReceiver<String>, mut to: W) {
    while let Some(mut line) = lines.recv().await {
        line.push('\n');
        if to.write_all(line.as_bytes()).await.is_err() || to.flush().await.is_err() {
            return;
        }
    }
}

fn dressed(mut request: RequestBuilder, remote: &Remote, link: &Link) -> RequestBuilder {
    for (key, value) in &remote.headers {
        request = request.header(key.as_str(), value.as_str());
    }
    if let Some(session) = &link.session {
        request = request.header("mcp-session-id", session);
    }
    if let Some(version) = &link.version {
        request = request.header("mcp-protocol-version", version);
    }
    request
}

fn post(client: &Client, remote: &Remote, link: &Link, message: &Value) -> RequestBuilder {
    let request = client
        .post(&remote.url)
        .header("content-type", "application/json")
        .header("accept", "application/json, text/event-stream")
        .body(message.to_string());
    dressed(request, remote, link)
}

/// One question. All that comes back goes to `out`, and there is always an answer to `id`.
async fn ask(post: RequestBuilder, id: &Value, out: &UnboundedSender<String>) -> Link {
    let mut link = Link::default();
    let problem = match post.send().await {
        Ok(response) if response.status().is_success() => {
            let session = response.headers().get("mcp-session-id");
            link.session = session
                .and_then(|value| value.to_str().ok())
                .filter(|value| !value.is_empty())
                .map(str::to_owned);
            match pass_on(response, id, out).await {
                Ok(Some(answer)) => {
                    let version = answer["result"]["protocolVersion"].as_str();
                    link.version = version.map(str::to_owned);
                    return link;
                }
                Ok(None) => "the server gave no answer".to_owned(),
                Err(problem) => problem,
            }
        }
        // Its words could hold a secret.
        Ok(response) => format!("the server said HTTP {}", response.status().as_u16()),
        Err(_) => "the server cannot be reached".to_owned(),
    };
    let _ = out.send(failure(id, &problem));
    link
}

/// Returns the answer to `id`, when it was among the messages.
async fn pass_on(
    mut response: Response,
    id: &Value,
    out: &UnboundedSender<String>,
) -> Result<Option<Value>, String> {
    let kind = response.headers().get("content-type");
    let kind = kind.and_then(|value| value.to_str().ok());
    let streams = kind.is_some_and(|kind| kind.starts_with("text/event-stream"));
    let mut events = SseDecoder::with_limit(MAX_MESSAGE_BYTES);
    let mut body = Vec::new();
    let mut answer = None;
    let mut pass = |text: &str| {
        // A message is one line here, however the server wrote it.
        if let Ok(message) = serde_json::from_str::<Value>(text) {
            let _ = out.send(message.to_string());
            if message["id"] == *id && message.get("method").is_none() {
                answer = Some(message);
            }
        }
    };
    loop {
        let chunk = response.chunk().await;
        let chunk = chunk.map_err(|_| "the connection to the server broke".to_owned())?;
        let Some(chunk) = chunk else { break };
        if streams {
            for event in events.push(&chunk) {
                pass(&event.data);
            }
        } else if body.len() + chunk.len() > MAX_MESSAGE_BYTES {
            return Err("the answer of the server is too large".to_owned());
        } else {
            body.extend_from_slice(&chunk);
        }
    }
    for event in events.finish() {
        pass(&event.data);
    }
    pass(&String::from_utf8_lossy(&body));
    Ok(answer)
}

fn failure(id: &Value, problem: &str) -> String {
    let error = json!({"code": -32000, "message": problem});
    json!({"jsonrpc": "2.0", "id": id, "error": error}).to_string()
}

#[cfg(test)]
#[path = "remote_tests.rs"]
pub(crate) mod tests;

use std::collections::HashMap;
use std::time::Duration;

use mesa_proto::{McpEnvEntry, McpServerConfig, McpTransport};
use serde_json::{json, Value};
use tokio::io::{
    duplex, split, AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader, DuplexStream, Lines,
    ReadHalf, WriteHalf,
};
use tokio::net::{TcpListener, TcpStream};

use super::{relayed, serve, RemoteServers};

fn far(url: String) -> McpServerConfig {
    McpServerConfig {
        id: "mcp-far".to_owned(),
        name: "far".to_owned(),
        transport: McpTransport::Http,
        command: String::new(),
        args: Vec::new(),
        url,
        env: Vec::new(),
        headers: vec![McpEnvEntry {
            key: "x-key".to_owned(),
            value: String::new(),
            secret_slot: Some("mcp_secret:far".to_owned()),
            has_secret: true,
        }],
        enabled: true,
        builtin: false,
        project_id: None,
    }
}

/// It never answers a `GET`, as those that made `agy` wait.
pub(crate) async fn server_without_a_stream() -> McpServerConfig {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("a port");
    let port = listener.local_addr().expect("an address").port();
    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            tokio::spawn(answer(stream));
        }
    });
    far(format!("http://127.0.0.1:{port}/mcp/"))
}

async fn answer(stream: TcpStream) {
    let mut stream = BufReader::new(stream);
    let mut head = String::new();
    while !head.ends_with("\r\n\r\n") {
        if stream.read_line(&mut head).await.unwrap_or(0) == 0 {
            return;
        }
    }
    let head = head.to_lowercase();
    if !head.starts_with("post") {
        tokio::time::sleep(Duration::from_secs(60)).await;
        return;
    }
    let header = |name: &str| {
        let line = head.lines().find_map(|line| line.strip_prefix(name));
        line.unwrap_or_default().trim().to_owned()
    };
    let mut body = vec![0; header("content-length:").parse().expect("a length")];
    stream.read_exact(&mut body).await.expect("a body");
    let asked: Value = serde_json::from_slice(&body).expect("JSON");
    let reply = |result: Value| json!({"jsonrpc": "2.0", "id": asked["id"], "result": result});
    let sse = "content-type: text/event-stream\r\nmcp-session-id: s1";
    let (status, kind, body) = match asked["method"].as_str().unwrap_or_default() {
        "initialize" => {
            let hello = reply(json!({"protocolVersion": "2025-06-18"}));
            (200, sse, format!("event: message\r\ndata: {hello}\r\n\r\n"))
        }
        "tools/list" => {
            let heard = json!({
                "session": header("mcp-session-id:"),
                "version": header("mcp-protocol-version:"),
                "key": header("x-key:"),
            });
            (
                200,
                "content-type: application/json",
                reply(heard).to_string(),
            )
        }
        "slow" => {
            tokio::time::sleep(Duration::from_millis(600)).await;
            let step = json!({"jsonrpc": "2.0", "method": "notifications/progress"});
            // Longer than a line of a model may be.
            let done = reply(json!({"model": "x".repeat(3 * 1024 * 1024)}));
            (
                200,
                sse,
                format!(": ping\n\ndata: {step}\n\ndata: {done}\n\n"),
            )
        }
        "silent" => (200, sse, ": ping\n\n".to_owned()),
        "refused" => (
            403,
            "content-type: text/plain",
            "token s3cret is wrong".to_owned(),
        ),
        _ => (202, "content-type: application/json", String::new()),
    };
    let length = body.len();
    let whole = format!(
        "HTTP/1.1 {status} X\r\n{kind}\r\ncontent-length: {length}\r\nconnection: close\r\n\r\n{body}"
    );
    let _ = stream.write_all(whole.as_bytes()).await;
}

struct Cli {
    from: Lines<BufReader<ReadHalf<DuplexStream>>>,
    to: WriteHalf<DuplexStream>,
}

impl Cli {
    async fn of(server: &McpServerConfig) -> Self {
        let secrets = HashMap::from([("mcp_secret:far".to_owned(), "abc".to_owned())]);
        let servers = RemoteServers::default();
        servers.set(std::slice::from_ref(server), &secrets);
        let (ours, theirs) = duplex(1 << 16);
        let (from, to) = split(theirs);
        tokio::spawn(serve(servers.get("mcp-far"), BufReader::new(from), to));
        let (from, to) = split(ours);
        Self {
            from: BufReader::new(from).lines(),
            to,
        }
    }

    async fn say(&mut self, message: &Value) {
        let line = format!("{message}\n");
        self.to.write_all(line.as_bytes()).await.expect("write");
    }

    async fn hear(&mut self) -> Value {
        let line = tokio::time::timeout(Duration::from_secs(10), self.from.next_line()).await;
        let line = line.expect("in time").expect("a read").expect("a line");
        serde_json::from_str(&line).expect("JSON")
    }
}

fn call(id: u64, method: &str) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "method": method})
}

#[tokio::test]
async fn a_server_that_answers_no_get_is_there_at_once() {
    let mut cli = Cli::of(&server_without_a_stream().await).await;
    let begin = std::time::Instant::now();
    cli.say(&call(1, "initialize")).await;
    assert_eq!(cli.hear().await["result"]["protocolVersion"], "2025-06-18");
    cli.say(&json!({"jsonrpc": "2.0", "method": "notifications/initialized"}))
        .await;
    cli.say(&call(2, "tools/list")).await;
    let heard = cli.hear().await;
    assert_eq!(heard["id"], 2);
    let expected = json!({"session": "s1", "version": "2025-06-18", "key": "abc"});
    assert_eq!(heard["result"], expected);
    assert!(begin.elapsed() < Duration::from_secs(5));
}

#[tokio::test]
async fn a_slow_tool_holds_up_no_other_one() {
    let mut cli = Cli::of(&server_without_a_stream().await).await;
    cli.say(&call(1, "slow")).await;
    cli.say(&call(2, "tools/list")).await;
    assert_eq!(cli.hear().await["id"], 2);
    assert_eq!(cli.hear().await["method"], "notifications/progress");
    let done = cli.hear().await;
    assert_eq!(done["id"], 1);
    let model = done["result"]["model"].as_str().expect("a model");
    assert_eq!(model.len(), 3 * 1024 * 1024);
}

#[tokio::test]
async fn every_question_gets_an_answer_and_no_secret_with_it() {
    let mut cli = Cli::of(&server_without_a_stream().await).await;
    cli.say(&call(1, "refused")).await;
    let refused = cli.hear().await;
    assert_eq!(refused["id"], 1);
    assert_eq!(refused["error"]["message"], "the server said HTTP 403");
    cli.say(&call(2, "silent")).await;
    let silent = cli.hear().await;
    assert_eq!(silent["id"], 2);
    assert_eq!(silent["error"]["message"], "the server gave no answer");
    let mut gone = Cli::of(&far("http://127.0.0.1:9/".to_owned())).await;
    gone.say(&call(3, "initialize")).await;
    let gone = gone.hear().await;
    assert_eq!(gone["error"]["message"], "the server cannot be reached");
}

#[test]
fn only_servers_that_mesa_may_reach_go_through_it() {
    let far = |url: &str| far(url.to_owned());
    assert!(relayed(&far("https://example.test/mcp")));
    // In the network at home, without encryption. The CLI goes there by itself, as before.
    assert!(!relayed(&far("http://192.168.1.5/mcp")));
    let mut odd = far("https://example.test/mcp");
    odd.id = "a b\"".to_owned();
    assert!(!relayed(&odd));
    let servers = RemoteServers::default();
    let mut off = far("https://example.test/mcp");
    off.enabled = false;
    servers.set(&[off], &HashMap::new());
    assert!(servers.get("mcp-far").is_none());
}

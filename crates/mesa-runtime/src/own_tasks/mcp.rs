//! The same tools as an MCP server, for the CLIs.

use mesa_proto::{McpServerConfig, McpTransport};
use serde_json::{json, Value};

use super::tools::{tools, DeskLink};

/// The name of the server in the settings of a CLI.
pub const SERVER: &str = "mesa-tasks";
/// How the bridge script is told that it is about this and not about the pilot.
pub const ARGUMENT: &str = "tasks";
/// In which chat of Mesa a CLI works. Without it there is nothing to offer.
pub const CHAT_ENV: &str = "MESA_CHAT";
const BRIDGE: &str = "/usr/local/bin/mesa-pilot";
const PROTOCOL: &str = "2024-11-05";
const METHOD_NOT_FOUND: i64 = -32601;

/// How it stands in the settings of a CLI.
pub fn server() -> McpServerConfig {
    McpServerConfig {
        id: SERVER.to_owned(),
        name: SERVER.to_owned(),
        transport: McpTransport::Stdio,
        command: BRIDGE.to_owned(),
        args: vec![ARGUMENT.to_owned()],
        enabled: true,
        ..McpServerConfig::default()
    }
}

/// Answer one line. Notifications get no answer.
pub async fn handle_line(line: &str, desk: &DeskLink) -> Option<String> {
    let request: Value = serde_json::from_str(line).ok()?;
    let id = request.get("id").filter(|id| !id.is_null())?.clone();
    let params = request.get("params").cloned().unwrap_or(Value::Null);
    let result = match request.get("method").and_then(Value::as_str)? {
        "initialize" => {
            let asked = params.get("protocolVersion").and_then(Value::as_str);
            json!({
                "protocolVersion": asked.unwrap_or(PROTOCOL),
                "capabilities": { "tools": { "listChanged": false } },
                "serverInfo": { "name": SERVER, "version": env!("CARGO_PKG_VERSION") },
            })
        }
        "ping" => json!({}),
        "tools/list" if !desk.is_in_a_chat() => json!({ "tools": [] }),
        "tools/list" => {
            let tools = tools().map(|tool| {
                json!({
                    "name": tool.name,
                    "description": tool.description,
                    "inputSchema": tool.parameters,
                })
            });
            json!({ "tools": tools })
        }
        "tools/call" => {
            let name = params.get("name").and_then(Value::as_str).unwrap_or("");
            let none = json!({});
            let arguments = params.get("arguments").unwrap_or(&none);
            let answer = desk.call(name, arguments).await;
            let failed = answer.is_err();
            let text = answer.unwrap_or_else(|problem| problem);
            json!({ "content": [{ "type": "text", "text": text }], "isError": failed })
        }
        method => {
            let error = json!({ "code": METHOD_NOT_FOUND, "message": format!("no {method}") });
            return Some(json!({ "jsonrpc": "2.0", "id": id, "error": error }).to_string());
        }
    };
    Some(json!({ "jsonrpc": "2.0", "id": id, "result": result }).to_string())
}

#[cfg(test)]
mod tests {
    use super::super::tools::{DeskCall, DeskPort};
    use super::*;
    use crate::own_tasks::Place;

    async fn ask(line: &str, desk: &DeskLink) -> Value {
        let answer = handle_line(line, desk).await.expect("an answer");
        serde_json::from_str(&answer).expect("JSON")
    }

    #[tokio::test]
    async fn a_cli_sees_the_tools_and_calls_them_from_its_chat() {
        let (port, mut asks) = DeskPort::new();
        let place = Place {
            session_id: "ses_1".to_owned(),
            ..Place::default()
        };
        let desk = port.link(place.clone());
        let hello = r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18"}}"#;
        assert_eq!(
            ask(hello, &desk).await["result"]["protocolVersion"],
            "2025-06-18"
        );
        let ready = r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#;
        assert!(handle_line(ready, &desk).await.is_none());
        let list = ask(r#"{"jsonrpc":"2.0","id":2,"method":"tools/list"}"#, &desk).await;
        assert_eq!(list["result"]["tools"].as_array().map(Vec::len), Some(4));

        let session = tokio::spawn(async move {
            let asked = asks.recv().await.expect("a question");
            assert_eq!(asked.place, place);
            assert_eq!(asked.call, DeskCall::Stop("trg_1".to_owned()));
            let _ = asked.reply.send(Err("there is no trg_1".to_owned()));
        });
        let stop = r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"stop_task","arguments":{"id":"trg_1"}}}"#;
        let answer = ask(stop, &desk).await;
        assert_eq!(answer["result"]["isError"], true);
        assert_eq!(answer["result"]["content"][0]["text"], "there is no trg_1");
        session.await.expect("ends");
        let odd = ask(
            r#"{"jsonrpc":"2.0","id":4,"method":"resources/list"}"#,
            &desk,
        )
        .await;
        assert_eq!(odd["error"]["code"], METHOD_NOT_FOUND);
    }
}

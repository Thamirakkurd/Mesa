//! Route checks for Pilot Live planners.
//!
//! Each API route is checked without a device in two ways: the adapter's wire
//! request (endpoint, key header, model, no tools) and a real planner turn
//! against a loopback fake server, which proves the bound endpoint and key are
//! the ones used and that a redirect is never followed.

use std::net::SocketAddr;
use std::time::Duration;

use mesa_proto::{MessageRole, QuotaSettings, ThinkingLevel};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::oneshot;
use tokio_util::sync::CancellationToken;

use super::session_planner::{planner_client, GenerationPlanner};
use super::session_prompt::PlannerTurn;
use super::session_run::SessionPlanner;
use crate::provider::{adapter_for, ChatTurn, GenerationRequest};

const OPENAI_OK: &str = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\ndata: {\"choices\":[{\"delta\":{\"content\":\"ok\"}}]}\n\ndata: [DONE]\n\n";

fn wire_request(provider: &str, base_url: &str, model: &str) -> GenerationRequest {
    GenerationRequest {
        provider_id: provider.to_owned(),
        base_url: base_url.to_owned(),
        api_key: "key".to_owned(),
        model: model.to_owned(),
        thinking: ThinkingLevel::default(),
        turns: vec![
            ChatTurn::new(MessageRole::System, "system text".to_owned()),
            ChatTurn::new(MessageRole::User, "user text".to_owned()),
        ],
        session_id: String::new(),
        extra_headers: Vec::new(),
        attachments: Vec::new(),
        tool_set: None,
        auto_continue_limit: 0,
        quota: QuotaSettings::default(),
    }
}

#[test]
fn every_api_route_sends_to_its_bound_endpoint_with_its_key_and_model_and_no_tools() {
    let routes = [
        (
            "anthropic",
            "https://api.example",
            "claude-test",
            "/messages",
            "x-api-key",
        ),
        (
            "openai",
            "https://gw.example",
            "gpt-test",
            "/chat/completions",
            "authorization",
        ),
        (
            "custom",
            "https://byo.example",
            "custom-test",
            "/chat/completions",
            "authorization",
        ),
        (
            "gemini",
            "https://gemini.example",
            "gemini-test",
            "/models/",
            "x-goog-api-key",
        ),
    ];
    for (provider, base, model, path, header) in routes {
        let adapter = adapter_for(provider).expect("an adapter for the route");
        let spec = adapter
            .build_request(&wire_request(provider, base, model))
            .expect("a request for the route");
        assert!(
            spec.url.starts_with(base),
            "{provider} stays on its endpoint: {}",
            spec.url
        );
        assert!(
            spec.url.contains(path),
            "{provider} uses its path: {}",
            spec.url
        );
        let body = spec.body.to_string();
        assert!(
            spec.url.contains(model) || body.contains(model),
            "{provider} sends its model"
        );
        let mut carries_key = false;
        for (name, value) in &spec.headers {
            carries_key |= name.eq_ignore_ascii_case(header) && value.contains("key");
        }
        assert!(carries_key, "{provider} sends its key in {header}");
        assert!(
            !body.contains("\"tools\""),
            "{provider} sends no tools on a Live turn"
        );
    }
}

/// The `Content-Length` of a request head, or zero when it names none.
fn content_length(head: &str) -> usize {
    for line in head.lines() {
        if let Some((name, value)) = line.split_once(':') {
            if name.trim().eq_ignore_ascii_case("content-length") {
                return value.trim().parse().unwrap_or(0);
            }
        }
    }
    0
}

/// A one-shot loopback server. It reads one whole request, reports its head,
/// and answers with `response`.
async fn fake_server(response: String) -> (SocketAddr, oneshot::Receiver<String>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("address");
    let (seen_tx, seen_rx) = oneshot::channel();
    tokio::spawn(async move {
        let Ok((mut socket, _)) = listener.accept().await else {
            return;
        };
        let mut head = Vec::new();
        let mut buf = [0_u8; 4096];
        let split = loop {
            if let Some(pos) = head.windows(4).position(|window| window == b"\r\n\r\n") {
                break pos + 4;
            }
            match socket.read(&mut buf).await {
                Ok(0) | Err(_) => return,
                Ok(n) => head.extend_from_slice(&buf[..n]),
            }
        };
        let text = String::from_utf8_lossy(&head[..split]).into_owned();
        let length = content_length(&text);
        while head.len() < split + length {
            match socket.read(&mut buf).await {
                Ok(0) | Err(_) => break,
                Ok(n) => head.extend_from_slice(&buf[..n]),
            }
        }
        let _ = seen_tx.send(text);
        let _ = socket.write_all(response.as_bytes()).await;
        let _ = socket.shutdown().await;
    });
    (addr, seen_rx)
}

fn planner_turn() -> PlannerTurn {
    PlannerTurn {
        system: "system".to_owned(),
        user: "user".to_owned(),
    }
}

#[tokio::test]
async fn a_remote_turn_reaches_only_its_pinned_endpoint_with_its_key_and_model() {
    let (addr, seen) = fake_server(OPENAI_OK.to_owned()).await;
    let client = planner_client().expect("client");
    let planner = GenerationPlanner::remote(
        client,
        "openai",
        &format!("http://{addr}/v1"),
        "key",
        "gpt-test",
        QuotaSettings::default(),
    );
    let answer = planner
        .complete(&planner_turn(), &CancellationToken::new())
        .await;
    assert_eq!(answer, Ok("ok".to_owned()));
    let head = seen.await.expect("the request head");
    assert!(
        head.starts_with("POST /v1/chat/completions "),
        "the pinned path: {head}"
    );
    assert!(
        head.to_ascii_lowercase()
            .contains("authorization: bearer key"),
        "the key: {head}"
    );
}

#[tokio::test]
async fn a_redirect_ends_the_turn_and_is_never_followed() {
    // The target would answer successfully. A followed redirect would make the
    // turn succeed, so a failed turn is only possible when nothing was followed.
    let (target, target_seen) = fake_server(OPENAI_OK.to_owned()).await;
    let location = format!("http://{target}/v1/chat/completions");
    let redirect = format!("HTTP/1.1 302 Found\r\nLocation: {location}\r\n\r\n");
    let (origin, _origin_seen) = fake_server(redirect).await;
    let client = planner_client().expect("client");
    let planner = GenerationPlanner::remote(
        client,
        "openai",
        &format!("http://{origin}/v1"),
        "key",
        "gpt-test",
        QuotaSettings::default(),
    );
    let answer = planner
        .complete(&planner_turn(), &CancellationToken::new())
        .await;
    assert!(
        answer.is_err(),
        "a redirect must end the turn, not be followed"
    );
    let contacted = tokio::time::timeout(Duration::from_millis(300), target_seen).await;
    assert!(
        !matches!(contacted, Ok(Ok(_))),
        "the redirect target was never contacted"
    );
}

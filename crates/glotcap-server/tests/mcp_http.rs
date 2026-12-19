use std::{fmt::Write as _, net::SocketAddr, time::Duration};

use base64::{Engine, engine::general_purpose::STANDARD};
use glotcap_server::{AppState, Config, GENERATED_MCP_JSON, mcp_http_router};
use serde_json::{Value, json};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
    sync::oneshot,
};

const REQUEST_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_RESPONSE_BYTES: usize = 1024 * 1024;

async fn post_json(
    address: SocketAddr,
    method: &str,
    name: Option<&str>,
    params: Value,
    id: u64,
) -> (u16, String, Value) {
    post_json_with_origin(address, method, name, params, id, None).await
}

async fn post_json_with_origin(
    address: SocketAddr,
    method: &str,
    name: Option<&str>,
    params: Value,
    id: u64,
    origin: Option<&str>,
) -> (u16, String, Value) {
    let body = json!({
        "jsonrpc": "2.0",
        "id": id,
        "method": method,
        "params": params
    })
    .to_string();
    let mut request = format!(
        "POST /mcp HTTP/1.1\r\nHost: {address}\r\nConnection: close\r\nContent-Type: application/json\r\nAccept: application/json, text/event-stream\r\nMCP-Protocol-Version: 2026-07-28\r\nMcp-Method: {method}\r\nContent-Length: {}\r\n",
        body.len()
    );
    if let Some(name) = name {
        let _ = write!(request, "Mcp-Name: {name}\r\n");
    }
    if let Some(origin) = origin {
        let _ = write!(request, "Origin: {origin}\r\n");
    }
    request.push_str("\r\n");

    let response = tokio::time::timeout(REQUEST_TIMEOUT, async {
        let mut stream = TcpStream::connect(address).await.unwrap();
        stream.write_all(request.as_bytes()).await.unwrap();
        stream.write_all(body.as_bytes()).await.unwrap();
        let mut response = Vec::new();
        stream
            .take((MAX_RESPONSE_BYTES + 1) as u64)
            .read_to_end(&mut response)
            .await
            .unwrap();
        response
    })
    .await
    .expect("HTTP request exceeded its per-request timeout");
    assert!(
        response.len() <= MAX_RESPONSE_BYTES,
        "HTTP response exceeded the configured size limit"
    );

    let separator = response
        .windows(4)
        .position(|window| window == b"\r\n\r\n")
        .expect("HTTP response headers");
    let header_bytes = &response[..separator];
    let body_bytes = &response[separator + 4..];
    let header_text = String::from_utf8(header_bytes.to_vec()).unwrap();
    let status = header_text
        .lines()
        .next()
        .unwrap()
        .split_whitespace()
        .nth(1)
        .unwrap()
        .parse()
        .unwrap();
    let value = serde_json::from_slice(body_bytes).unwrap();
    (status, header_text, value)
}

fn metadata() -> Value {
    json!({
        "_meta": {
            "io.modelcontextprotocol/protocolVersion": "2026-07-28",
            "io.modelcontextprotocol/clientCapabilities": {}
        }
    })
}

#[tokio::test]
async fn loopback_client_discovers_lists_and_runs_synthetic_session() {
    let app = mcp_http_router(AppState::synthetic(Config::default())).unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let (shutdown, shutdown_signal) = oneshot::channel();
    let server = tokio::spawn(async move {
        axum::serve(listener, app)
            .with_graceful_shutdown(async {
                let _ = shutdown_signal.await;
            })
            .await
            .unwrap();
    });

    let (status, _, discover) = post_json(address, "server/discover", None, metadata(), 1).await;
    assert_eq!(status, 200);
    assert_eq!(discover["result"]["resultType"], "complete");
    assert_eq!(
        discover["result"]["supportedVersions"],
        json!(["2026-07-28"])
    );
    assert_eq!(
        discover["result"]["_meta"]["io.modelcontextprotocol/serverInfo"]["name"],
        "glotcap"
    );

    let (status, _, list) = post_json(address, "tools/list", None, metadata(), 2).await;
    assert_eq!(status, 200);
    let generated: Value = serde_json::from_str(GENERATED_MCP_JSON).unwrap();
    assert_eq!(list["result"]["tools"], generated["tools"]);
    let names: Vec<&str> = list["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|tool| tool["name"].as_str().unwrap())
        .collect();
    assert_eq!(
        names,
        [
            "start_session",
            "append_audio",
            "finish_session",
            "cancel_session",
            "read_events"
        ]
    );

    let mut start = metadata();
    start["name"] = json!("start_session");
    start["arguments"] = json!({ "format": "pcm_s16le_16000_mono" });
    let (status, _, started) =
        post_json(address, "tools/call", Some("start_session"), start, 3).await;
    assert_eq!(status, 200);
    assert_eq!(started["result"]["resultType"], "complete");
    let session_id = started["result"]["structuredContent"]["session_id"]
        .as_str()
        .expect("start_session returns a session_id")
        .to_owned();

    let chunk = STANDARD.encode([0_u8; 320]);
    let mut append = metadata();
    append["name"] = json!("append_audio");
    append["arguments"] = json!({
        "session_id": session_id.clone(),
        "sequence": 0,
        "data_base64": chunk
    });
    let (status, _, appended) =
        post_json(address, "tools/call", Some("append_audio"), append, 4).await;
    assert_eq!(status, 200);
    assert_eq!(appended["result"]["resultType"], "complete");
    assert_eq!(appended["result"]["structuredContent"]["next_sequence"], 1);

    let mut read = metadata();
    read["name"] = json!("read_events");
    read["arguments"] = json!({ "session_id": session_id.clone(), "after": 0 });
    let (status, _, events) = post_json(address, "tools/call", Some("read_events"), read, 5).await;
    assert_eq!(status, 200);
    assert_eq!(events["result"]["resultType"], "complete");
    assert!(events["result"]["structuredContent"]["status"].is_string());

    let mut finish = metadata();
    finish["name"] = json!("finish_session");
    finish["arguments"] = json!({ "session_id": session_id });
    let (status, _, finished) =
        post_json(address, "tools/call", Some("finish_session"), finish, 6).await;
    assert_eq!(status, 200);
    assert_eq!(finished["result"]["resultType"], "complete");
    assert_eq!(
        finished["result"]["structuredContent"]["status"],
        "draining"
    );

    let (status, headers, rejected) = post_json_with_origin(
        address,
        "tools/list",
        None,
        metadata(),
        7,
        Some("https://evil.example"),
    )
    .await;
    assert_eq!(status, 403);
    assert_eq!(rejected["error"]["message"], "Origin rejected");
    assert!(!headers.to_ascii_lowercase().contains("access-control-"));

    let mut unknown = metadata();
    unknown["name"] = json!("unknown_tool");
    unknown["arguments"] = json!({});
    let (status, _, unknown_response) =
        post_json(address, "tools/call", Some("unknown_tool"), unknown, 8).await;
    assert_eq!(status, 400);
    assert_eq!(unknown_response["error"]["code"], -32602);

    shutdown.send(()).unwrap();
    server.await.unwrap();
}

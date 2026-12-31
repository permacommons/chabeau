use super::*;
use rust_mcp_schema::LATEST_PROTOCOL_VERSION;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use tokio::sync::Mutex;

fn sample_config() -> McpServerConfig {
    McpServerConfig {
        id: "alpha".to_string(),
        display_name: "Alpha MCP".to_string(),
        base_url: Some("https://mcp.example.com".to_string()),
        command: None,
        args: None,
        env: None,
        secret_name: None,
        headers: None,
        transport: Some("streamable-http".to_string()),
        allowed_tools: None,
        protocol_version: None,
        enabled: Some(true),
        tool_payloads: None,
        tool_payload_window: None,
        tool_timeout: None,
        instructions: None,
        yolo: None,
    }
}

fn init_with_caps(caps: ServerCapabilities) -> InitializeResult {
    InitializeResult {
        capabilities: caps,
        instructions: None,
        meta: None,
        protocol_version: "2025-11-25".to_string(),
        server_info: Implementation {
            name: "server".to_string(),
            version: "0.1.0".to_string(),
            title: None,
            description: None,
            icons: Vec::new(),
            website_url: None,
        },
    }
}

#[test]
fn server_capability_defaults_to_supported() {
    let mut state = McpServerState::new(sample_config());
    state.server_details = None;
    assert!(state.supports_tools());
    assert!(state.supports_resources());
    assert!(state.supports_prompts());
}

#[test]
fn server_capability_flags_disable_missing_lists() {
    let mut state = McpServerState::new(sample_config());
    let caps = ServerCapabilities::default();
    state.server_details = Some(init_with_caps(caps));
    assert!(!state.supports_tools());
    assert!(!state.supports_resources());
    assert!(!state.supports_prompts());
}

#[test]
fn server_capability_flags_enable_present_lists() {
    let mut state = McpServerState::new(sample_config());
    let caps = ServerCapabilities {
        tools: Some(rust_mcp_schema::ServerCapabilitiesTools::default()),
        resources: Some(rust_mcp_schema::ServerCapabilitiesResources::default()),
        prompts: Some(rust_mcp_schema::ServerCapabilitiesPrompts::default()),
        ..ServerCapabilities::default()
    };
    state.server_details = Some(init_with_caps(caps));
    assert!(state.supports_tools());
    assert!(state.supports_resources());
    assert!(state.supports_prompts());
}

#[tokio::test]
async fn connect_all_attempts_each_enabled_server_when_one_fails() {
    let config = Config {
        mcp_servers: vec![
            McpServerConfig {
                id: "alpha".to_string(),
                display_name: "Alpha".to_string(),
                base_url: None,
                command: Some("/definitely-missing-command".to_string()),
                args: None,
                env: None,
                secret_name: None,
                headers: None,
                transport: Some("stdio".to_string()),
                allowed_tools: None,
                protocol_version: None,
                enabled: Some(true),
                tool_payloads: None,
                tool_payload_window: None,
                tool_timeout: None,
                instructions: None,
                yolo: None,
            },
            McpServerConfig {
                id: "beta".to_string(),
                display_name: "Beta".to_string(),
                base_url: None,
                command: Some("/definitely-missing-command-2".to_string()),
                args: None,
                env: None,
                secret_name: None,
                headers: None,
                transport: Some("stdio".to_string()),
                allowed_tools: None,
                protocol_version: None,
                enabled: Some(true),
                tool_payloads: None,
                tool_payload_window: None,
                tool_timeout: None,
                instructions: None,
                yolo: None,
            },
        ],
        ..Config::default()
    };

    let mut manager = McpClientManager::from_config(&config);
    let token_store = McpTokenStore::new_with_keyring(false);

    manager.connect_all(&token_store).await;

    assert!(manager
        .server("alpha")
        .and_then(|s| s.last_error.as_ref())
        .is_some());
    assert!(manager
        .server("beta")
        .and_then(|s| s.last_error.as_ref())
        .is_some());
}

#[test]
fn streamable_http_client_post_headers_include_json_and_sse_accept() {
    let client = reqwest::Client::new();
    let request = apply_streamable_http_client_post_headers(client.post("https://example.com"))
        .build()
        .expect("request should build");

    assert_eq!(
        request
            .headers()
            .get("Content-Type")
            .and_then(|v| v.to_str().ok()),
        Some(MCP_JSON_CONTENT_TYPE)
    );
    assert_eq!(
        request
            .headers()
            .get("Accept")
            .and_then(|v| v.to_str().ok()),
        Some(MCP_JSON_AND_SSE_ACCEPT)
    );
}

#[test]
fn streamable_http_protocol_version_header_is_applied_when_present() {
    let client = reqwest::Client::new();
    let request = apply_streamable_http_protocol_version_header(
        client.post("https://example.com"),
        Some("2025-11-25"),
    )
    .build()
    .expect("request should build");

    assert_eq!(
        request
            .headers()
            .get(MCP_PROTOCOL_VERSION_HEADER)
            .and_then(|value| value.to_str().ok()),
        Some("2025-11-25")
    );
}

#[test]
fn effective_protocol_version_prefers_negotiated_value() {
    let mut config = sample_config();
    config.protocol_version = Some("2025-01-01".to_string());

    assert_eq!(
        protocol::effective_protocol_version(&config, Some("2025-11-25")),
        "2025-11-25"
    );
    assert_eq!(
        protocol::effective_protocol_version(&config, None),
        "2025-01-01"
    );
}

fn sample_tool(name: String) -> crate::mcp::tools::McpTool {
    let tool = serde_json::json!({"name": name, "inputSchema": {"type": "object"}});
    serde_json::from_value(tool).unwrap()
}

struct ToolPageState {
    calls: Vec<Option<String>>,
}

type CapturedHttpRequests = Arc<
    Mutex<
        Vec<(
            String,
            String,
            String,
            String,
            String,
            Option<String>,
            Option<String>,
        )>,
    >,
>;

async fn fetch_tools_page_test(
    state: &Arc<Mutex<ToolPageState>>,
    cursor: Option<String>,
) -> Result<Option<McpToolList>, String> {
    let mut state = state.lock().await;
    state.calls.push(cursor.clone());
    let result = match cursor.as_deref() {
        None => McpToolList {
            next_cursor: Some("c1".to_string()),
            tools: (0..600)
                .map(|idx| sample_tool(format!("tool-{idx}")))
                .collect(),
        },
        Some("c1") => McpToolList {
            next_cursor: Some("c2".to_string()),
            tools: (600..1200)
                .map(|idx| sample_tool(format!("tool-{idx}")))
                .collect(),
        },
        Some("c2") => McpToolList {
            next_cursor: None,
            tools: vec![sample_tool("tool-1200".to_string())],
        },
        Some(other) => {
            return Err(format!("Unexpected cursor: {other}"));
        }
    };

    Ok(Some(result))
}

#[tokio::test]
async fn paginate_tools_list_caps_and_preserves_cursor() {
    let state = Arc::new(Mutex::new(ToolPageState { calls: Vec::new() }));
    let result = paginate_tools_list_with!(fetch_tools_page_test, (&state))
        .expect("pagination should succeed")
        .expect("expected list tools result");

    assert_eq!(result.tools.len(), MCP_MAX_TOOL_LIST);
    assert_eq!(result.next_cursor.as_deref(), Some("c2"));
    let calls = state.lock().await.calls.clone();
    assert_eq!(calls, vec![None, Some("c1".to_string())]);
}

async fn fetch_tools_page_first_page_full(
    state: &Arc<Mutex<ToolPageState>>,
    cursor: Option<String>,
) -> Result<Option<McpToolList>, String> {
    let mut state = state.lock().await;
    state.calls.push(cursor.clone());
    let result = McpToolList {
        next_cursor: Some("c1".to_string()),
        tools: (0..MCP_MAX_TOOL_LIST + 5)
            .map(|idx| sample_tool(format!("tool-{idx}")))
            .collect(),
    };
    Ok(Some(result))
}

#[tokio::test]
async fn paginate_tools_list_stops_when_first_page_is_full() {
    let state = Arc::new(Mutex::new(ToolPageState { calls: Vec::new() }));
    let result = paginate_tools_list_with!(fetch_tools_page_first_page_full, (&state))
        .expect("pagination should succeed")
        .expect("expected list tools result");

    assert_eq!(result.tools.len(), MCP_MAX_TOOL_LIST);
    assert_eq!(result.next_cursor.as_deref(), Some("c1"));
    let calls = state.lock().await.calls.clone();
    assert_eq!(calls, vec![None]);
}
async fn read_http_request(
    stream: &mut tokio::net::TcpStream,
) -> Result<(String, Vec<(String, String)>, Vec<u8>), String> {
    use tokio::io::AsyncReadExt;

    let mut buffer = Vec::new();
    let mut header_end = None;
    while header_end.is_none() {
        let mut chunk = [0_u8; 1024];
        let read = stream
            .read(&mut chunk)
            .await
            .map_err(|err| err.to_string())?;
        if read == 0 {
            return Err("Unexpected EOF while reading HTTP headers".to_string());
        }
        buffer.extend_from_slice(&chunk[..read]);
        header_end = buffer
            .windows(4)
            .position(|window| window == b"\r\n\r\n")
            .map(|index| index + 4);
    }

    let header_end = header_end.expect("header end should exist");
    let header_bytes = &buffer[..header_end];
    let header_text = std::str::from_utf8(header_bytes).map_err(|err| err.to_string())?;
    let mut lines = header_text.split("\r\n").filter(|line| !line.is_empty());
    let request_line = lines
        .next()
        .ok_or_else(|| "Missing HTTP request line".to_string())?
        .to_string();

    let mut headers = Vec::new();
    let mut content_length = 0_usize;
    for line in lines {
        let mut parts = line.splitn(2, ':');
        let Some(name) = parts.next() else {
            continue;
        };
        let value = parts.next().unwrap_or_default().trim().to_string();
        if name.eq_ignore_ascii_case("content-length") {
            content_length = value.parse::<usize>().map_err(|err| err.to_string())?;
        }
        headers.push((name.to_string(), value));
    }

    let mut body = buffer[header_end..].to_vec();
    while body.len() < content_length {
        let mut chunk = vec![0_u8; content_length.saturating_sub(body.len())];
        let read = stream
            .read(&mut chunk)
            .await
            .map_err(|err| err.to_string())?;
        if read == 0 {
            return Err("Unexpected EOF while reading HTTP body".to_string());
        }
        body.extend_from_slice(&chunk[..read]);
    }
    body.truncate(content_length);

    Ok((request_line, headers, body))
}

#[tokio::test]
async fn streamable_http_end_to_end_handles_json_and_sse_responses() {
    use tokio::io::AsyncWriteExt;
    use tokio::net::TcpListener;

    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("listener should bind");
    let addr = listener.local_addr().expect("local addr should resolve");
    let captured_requests: CapturedHttpRequests = Arc::new(Mutex::new(Vec::new()));
    let captured_for_server = Arc::clone(&captured_requests);

    let server_task = tokio::spawn(async move {
        for _ in 0..4 {
            let (mut stream, _) = listener.accept().await.map_err(|err| err.to_string())?;
            let (request_line, headers, body) = read_http_request(&mut stream).await?;
            let accept = headers
                .iter()
                .find(|(name, _)| name.eq_ignore_ascii_case("accept"))
                .map(|(_, value)| value.clone())
                .unwrap_or_default();
            let content_type = headers
                .iter()
                .find(|(name, _)| name.eq_ignore_ascii_case("content-type"))
                .map(|(_, value)| value.clone())
                .unwrap_or_default();
            let protocol_version = headers
                .iter()
                .find(|(name, _)| name.eq_ignore_ascii_case(MCP_PROTOCOL_VERSION_HEADER))
                .map(|(_, value)| value.clone())
                .unwrap_or_default();
            let session_id = headers
                .iter()
                .find(|(name, _)| name.eq_ignore_ascii_case("mcp-session-id"))
                .map(|(_, value)| value.clone());
            let context7_api_key = headers
                .iter()
                .find(|(name, _)| name.eq_ignore_ascii_case("context7_api_key"))
                .map(|(_, value)| value.clone());

            let body_json: serde_json::Value =
                serde_json::from_slice(&body).map_err(|err| err.to_string())?;
            let method = body_json
                .get("method")
                .and_then(|value| value.as_str())
                .unwrap_or_default()
                .to_string();

            captured_for_server.lock().await.push((
                request_line,
                method.clone(),
                accept,
                content_type,
                protocol_version,
                session_id,
                context7_api_key,
            ));

            let response = if method == "initialize" {
                let body = serde_json::json!({
                    "jsonrpc": "2.0",
                    "id": 0,
                    "result": {
                        "protocolVersion": "2025-12-31",
                        "capabilities": {},
                        "serverInfo": {
                            "name": "mock",
                            "version": "0.1.0",
                            "icons": []
                        }
                    }
                })
                .to_string();
                format!(
                        "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\nmcp-session-id: test-session\r\nconnection: close\r\ncontent-length: {}\r\n\r\n{}",
                        body.len(), body
                    )
            } else if method == "notifications/initialized" {
                let body = "{}";
                format!(
                        "HTTP/1.1 202 Accepted\r\ncontent-type: application/json\r\nconnection: close\r\ncontent-length: {}\r\n\r\n{}",
                        body.len(), body
                    )
            } else if method == "resources/list" {
                let event = "data: {\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{\"ok\":true}}\n\n";
                format!(
                        "HTTP/1.1 200 OK\r\ncontent-type: Text/Event-Stream; Charset=UTF-8\r\nmcp-session-id: test-session-2\r\nconnection: close\r\ncontent-length: {}\r\n\r\n{}",
                        event.len(), event
                    )
            } else {
                let event = "data: {\"jsonrpc\":\"2.0\",\"id\":2,\"result\":{\"ok\":true}}\n\n";
                format!(
                        "HTTP/1.1 200 OK\r\ncontent-type: Text/Event-Stream; Charset=UTF-8\r\nconnection: close\r\ncontent-length: {}\r\n\r\n{}",
                        event.len(), event
                    )
            };

            stream
                .write_all(response.as_bytes())
                .await
                .map_err(|err| err.to_string())?;
        }
        Ok::<(), String>(())
    });

    std::env::remove_var("HTTP_PROXY");
    std::env::remove_var("http_proxy");
    std::env::remove_var("HTTPS_PROXY");
    std::env::remove_var("https_proxy");
    std::env::remove_var("ALL_PROXY");
    std::env::remove_var("all_proxy");
    std::env::set_var("NO_PROXY", "*");
    std::env::set_var("no_proxy", "*");

    let config = Config {
        mcp_servers: vec![McpServerConfig {
            secret_name: None,
            id: "alpha".to_string(),
            display_name: "Alpha".to_string(),
            base_url: Some(format!("http://{}", addr)),
            command: None,
            args: None,
            env: None,
            headers: Some(
                [(
                    "CONTEXT7_API_KEY".to_string(),
                    "test-context7-key".to_string(),
                )]
                .into_iter()
                .collect(),
            ),
            transport: Some("streamable-http".to_string()),
            allowed_tools: None,
            protocol_version: Some(LATEST_PROTOCOL_VERSION.to_string()),
            enabled: Some(true),
            tool_payloads: None,
            tool_payload_window: None,
            tool_timeout: None,
            instructions: None,
            yolo: None,
        }],
        ..Config::default()
    };

    let mut manager = McpClientManager::from_config(&config);
    manager
        .ensure_streamable_http_session("alpha")
        .await
        .expect("initialize should succeed");

    let message = manager
        .send_streamable_http_request("alpha", RequestFromClient::ListResourcesRequest(None))
        .await
        .expect("SSE request should succeed");
    let value = protocol::parse_response_value(message).expect("response value should parse");
    assert_eq!(value.get("ok").and_then(|item| item.as_bool()), Some(true));

    let message = manager
        .send_streamable_http_request("alpha", RequestFromClient::ListResourcesRequest(None))
        .await
        .expect("second SSE request should succeed");
    let value = protocol::parse_response_value(message).expect("response value should parse");
    assert_eq!(value.get("ok").and_then(|item| item.as_bool()), Some(true));

    server_task
        .await
        .expect("mock server task should join")
        .expect("mock server should succeed");

    let captured = captured_requests.lock().await.clone();
    assert_eq!(captured.len(), 4);
    assert_eq!(captured[0].1, "initialize");
    assert_eq!(captured[1].1, "notifications/initialized");
    assert_eq!(captured[2].1, "resources/list");
    assert_eq!(captured[0].2, MCP_JSON_AND_SSE_ACCEPT);
    assert_eq!(captured[1].2, MCP_JSON_AND_SSE_ACCEPT);
    assert_eq!(captured[2].2, MCP_JSON_AND_SSE_ACCEPT);
    assert_eq!(captured[0].3, MCP_JSON_CONTENT_TYPE);
    assert_eq!(captured[1].3, MCP_JSON_CONTENT_TYPE);
    assert_eq!(captured[2].3, MCP_JSON_CONTENT_TYPE);
    assert_eq!(captured[0].4, LATEST_PROTOCOL_VERSION);
    assert_eq!(captured[1].4, "2025-12-31");
    assert_eq!(captured[2].4, "2025-12-31");
    assert_eq!(captured[2].5.as_deref(), Some("test-session"));
    assert_eq!(captured[0].6.as_deref(), Some("test-context7-key"));
    assert_eq!(captured[1].6.as_deref(), Some("test-context7-key"));
    assert_eq!(captured[2].6.as_deref(), Some("test-context7-key"));
    assert_eq!(captured[3].1, "resources/list");
    assert_eq!(captured[3].5.as_deref(), Some("test-session-2"));
    assert_eq!(captured[3].6.as_deref(), Some("test-context7-key"));

    let stored_session = manager
        .server("alpha")
        .and_then(|server| server.session_id.as_deref());
    assert_eq!(stored_session, Some("test-session-2"));
}

/// Answers requests with a different set of tools after each tool call, which also
/// asks for sampling. Streams for other messages end at once.
struct ToolServer {
    url: String,
    /// The ID or `Last-Event-ID` of each request, after its method.
    log: Arc<std::sync::Mutex<Vec<String>>>,
}

impl ToolServer {
    async fn start(stream_events: &'static str) -> Self {
        use tokio::io::AsyncWriteExt;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let log = Arc::new(std::sync::Mutex::new(Vec::new()));
        let server_log = log.clone();
        tokio::spawn(async move {
            let mut calls = 0;
            let mut unanswered = Vec::new();
            while let Ok((mut stream, _)) = listener.accept().await {
                let Ok((request_line, headers, body)) = read_http_request(&mut stream).await else {
                    continue;
                };
                let (name, content_type, body) = if request_line.starts_with("GET") {
                    let last_id = headers
                        .iter()
                        .find(|(name, _)| name.eq_ignore_ascii_case("last-event-id"));
                    let last_id = last_id.map_or("none", |(_, id)| id.as_str());
                    let name = format!("GET {last_id}");
                    (name, "text/event-stream", stream_events.to_owned())
                } else {
                    let request: Value = serde_json::from_slice(&body).unwrap();
                    let method = request["method"].as_str().unwrap_or("result").to_owned();
                    let result = match method.as_str() {
                        "initialize" => serde_json::json!({
                            "protocolVersion": "2025-11-25",
                            "capabilities": {"tools": {"listChanged": true}},
                            "serverInfo": {"name": "mock", "version": "1"}
                        }),
                        "tools/list" => serde_json::json!({"tools": (0..=calls)
                            .map(|n| serde_json::json!({
                                "name": format!("tool-{n}"), "inputSchema": {"type": "object"}
                            }))
                            .collect::<Vec<_>>()}),
                        _ => serde_json::json!({"content": []}),
                    };
                    if request["params"]["name"] == "slow" {
                        unanswered.push(stream);
                        continue;
                    }
                    let id = match method.as_str() {
                        "notifications/cancelled" => &request["params"]["requestId"],
                        _ => &request["id"],
                    };
                    let response =
                        serde_json::json!({"jsonrpc": "2.0", "id": id, "result": result});
                    let name = format!("{method} {id}");
                    if method == "tools/call" {
                        calls += 1;
                        let changed =
                            r#"{"jsonrpc":"2.0","method":"notifications/tools/list_changed"}"#;
                        let ask = r#"{"jsonrpc":"2.0","id":"ask","method":"sampling/createMessage","params":{"messages":[],"maxTokens":5}}"#;
                        let body =
                            format!("data: {changed}\n\ndata: {ask}\n\ndata: {response}\n\n");
                        (name, "text/event-stream", body)
                    } else {
                        (name, "application/json", response.to_string())
                    }
                };
                server_log.lock().unwrap().push(name);
                let response = format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: {content_type}\r\nmcp-session-id: s\r\nconnection: close\r\ncontent-length: {}\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(response.as_bytes()).await;
            }
        });
        Self { url, log }
    }

    async fn connect(&self) -> (McpClientManager, mpsc::UnboundedReceiver<McpServerEvent>) {
        let mut config = sample_config();
        config.base_url = Some(self.url.clone());
        let mut manager = McpClientManager::from_config(&Config {
            mcp_servers: vec![config],
            ..Config::default()
        });
        let (event_tx, events) = mpsc::unbounded_channel();
        manager.set_event_sender(event_tx);
        let token_store = McpTokenStore::new_with_keyring(false);
        manager.connect_server("alpha", &token_store).await;
        let server = manager.server("alpha").unwrap();
        assert!(server.connected, "{:?}", server.last_error);
        (manager, events)
    }

    fn requests(&self, method: &str) -> Vec<String> {
        let log = self.log.lock().unwrap();
        let mut requests = log.clone();
        requests.retain(|entry| entry.starts_with(method));
        requests
    }
}

async fn next_event(events: &mut mpsc::UnboundedReceiver<McpServerEvent>) -> McpServerEvent {
    let event = tokio::time::timeout(Duration::from_secs(10), events.recv());
    event.await.expect("an event should arrive").unwrap()
}

#[tokio::test]
async fn http_tool_calls_pass_on_changed_lists_and_sampling_requests() {
    let server = ToolServer::start("").await;
    let (mut manager, mut events) = server.connect().await;
    manager.refresh_tools("alpha").await;

    let request = tool_call("tool-0");
    let mut call = manager.connection("alpha").unwrap();
    execute_tool_call(&mut call, &request).await.unwrap();
    let changed = next_event(&mut events).await;
    assert!(matches!(changed, McpServerEvent::ListsChanged { server_id } if server_id == "alpha"));
    let asked = next_event(&mut events).await;
    assert!(matches!(asked, McpServerEvent::Request(_)));

    let state = manager.server("alpha").unwrap();
    assert!(state.stale_lists.begin_reload().is_some());
    let lists = state.stale_lists.take();
    assert_eq!(lists, BTreeSet::from([McpList::Tools]));
    let mut copy = manager.copy_with_server("alpha").unwrap();
    copy.refresh_lists("alpha", &lists).await;
    let outdated = manager.server("alpha").unwrap().clone();
    manager.adopt_lists(copy.server("alpha").unwrap().clone(), &lists);

    // A copy made before the change doesn't bring the old list back.
    assert!(manager.adopt(outdated));
    let state = manager.server("alpha").unwrap();
    assert_eq!(state.cached_tools.as_ref().unwrap().tools.len(), 2);
    assert_eq!(state.cached_tool_validators.len(), 2);
    assert!(state.last_error.is_none());

    let mut ids: Vec<String> = ["initialize", "tools/"]
        .iter()
        .flat_map(|method| server.requests(method))
        .map(|entry| entry.split_once(' ').unwrap().1.to_owned())
        .collect();
    assert_eq!(ids.len(), 4);
    ids.sort();
    ids.dedup();
    assert_eq!(ids.len(), 4, "request IDs should be unique");
}

#[tokio::test]
async fn http_listener_reconnects_and_reports_missed_changes() {
    let server = ToolServer::start(": hello\n\n").await;
    let (manager, mut events) = server.connect().await;
    next_event(&mut events).await;
    let stale = &manager.server("alpha").unwrap().stale_lists;
    assert_eq!(stale.take(), BTreeSet::from(McpList::ALL));
    assert_eq!(server.requests("GET").len(), 2);

    drop(manager);
    let closed = tokio::time::timeout(Duration::from_secs(10), async {
        while events.recv().await.is_some() {}
    });
    closed.await.expect("the listener should stop");
}

#[tokio::test]
async fn http_pings_are_answered_and_cancelled_calls_reported() {
    let server =
        ToolServer::start("data: {\"jsonrpc\":\"2.0\",\"id\":\"p\",\"method\":\"ping\"}\n\n").await;
    let (manager, mut events) = server.connect().await;
    let mut call = manager.connection("alpha").unwrap();
    let request = tool_call("slow");
    let call = execute_tool_call(&mut call, &request);
    let call = tokio::time::timeout(Duration::from_millis(200), call);
    assert!(call.await.is_err());

    let is_done = async {
        while server.requests("notifications/cancelled").is_empty()
            || server.requests("result").is_empty()
        {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    };
    let is_done = tokio::time::timeout(Duration::from_secs(10), is_done);
    is_done.await.expect("both messages should arrive");
    assert_eq!(server.requests("result")[0], "result \"p\"");
    assert_eq!(
        server.requests("notifications/cancelled"),
        ["notifications/cancelled 2"]
    );
    assert!(events.try_recv().is_err(), "the app has nothing to do");
}

#[tokio::test]
async fn http_listener_continues_where_the_stream_ended() {
    let server = ToolServer::start(
        "id: 7\nretry: 10\ndata: {\"jsonrpc\":\"2.0\",\"method\":\"notifications/prompts/list_changed\"}\n\n",
    )
    .await;
    let (manager, mut events) = server.connect().await;
    next_event(&mut events).await;
    next_event(&mut events).await;
    assert_eq!(server.requests("GET"), ["GET none", "GET 7"]);
    let stale = &manager.server("alpha").unwrap().stale_lists;
    assert_eq!(stale.take(), BTreeSet::from([McpList::Prompts]));
}

#[test]
fn unchanged_tools_are_kept() {
    let mut state = McpServerState::new(sample_config());
    let list = |description: &str| {
        let mut tool = sample_tool("lookup".into());
        tool.description = Some(description.into());
        McpToolList {
            tools: vec![tool],
            ..empty_list_tools()
        }
    };
    let tools_address =
        |state: &McpServerState| state.cached_tools.as_ref().unwrap().tools.as_ptr();
    state.set_cached_tools(list("Same"));
    let address = tools_address(&state);
    let fresh = list("Same");
    state.set_cached_tools(fresh);
    assert_eq!(tools_address(&state), address);
    state.set_cached_tools(list("New"));
    assert_ne!(tools_address(&state), address);
}

/// Answers with what `answer` returns for the headers and the message, as status and body.
/// Text is sent as an event stream. Without an answer, it closes the connection.
async fn answering_server(
    mut answer: impl FnMut(&HashMap<String, String>, &Value) -> Option<(u16, Value)> + Send + 'static,
) -> McpServerConfig {
    use tokio::io::AsyncWriteExt;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut config = sample_config();
    config.base_url = Some(format!("http://{}", listener.local_addr().unwrap()));
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            let Ok((_, headers, body)) = read_http_request(&mut stream).await else {
                continue;
            };
            let headers = headers
                .into_iter()
                .map(|(n, v)| (n.to_ascii_lowercase(), v));
            let message: Value = serde_json::from_slice(&body).unwrap_or_default();
            let Some((status, mut body)) = answer(&headers.collect(), &message) else {
                continue;
            };
            if body.is_object() {
                body["jsonrpc"] = "2.0".into();
                body["id"] = message["id"].clone();
            }
            let (kind, body) = match body {
                Value::String(events) => ("text/event-stream", events),
                body => ("application/json", body.to_string()),
            };
            let response = format!(
                "HTTP/1.1 {status} Status\r\ncontent-type: {kind}\r\nconnection: close\r\ncontent-length: {}\r\n\r\n{body}",
                body.len()
            );
            let _ = stream.write_all(response.as_bytes()).await;
        }
    });
    config
}

async fn connect(config: McpServerConfig) -> McpClientManager {
    connect_with_events(config).await.0
}

async fn connect_with_events(
    config: McpServerConfig,
) -> (McpClientManager, mpsc::UnboundedReceiver<McpServerEvent>) {
    let mut manager = McpClientManager::from_config(&Config {
        mcp_servers: vec![config],
        ..Config::default()
    });
    let (event_tx, events) = mpsc::unbounded_channel();
    manager.set_event_sender(event_tx);
    let token_store = McpTokenStore::new_with_keyring(false);
    manager.connect_server("alpha", &token_store).await;
    (manager, events)
}

fn handshake() -> Value {
    serde_json::json!({"result": {
        "protocolVersion": "2025-06-18",
        "capabilities": {},
        "serverInfo": {"name": "mock", "version": "1"}
    }})
}

fn discovery() -> Value {
    serde_json::json!({"result": {
        "supportedVersions": ["2026-07-28"],
        "capabilities": {"tools": {"listChanged": true}, "prompts": {}},
    }})
}

#[tokio::test]
async fn http_servers_get_a_handshake_if_they_do_not_know_discovery() {
    let error = |code: i64| serde_json::json!({"error": {"code": code, "message": "?"}});
    for answer in [
        Some((400, error(-32000))),
        Some((404, error(-32601))),
        Some((200, error(-32602))),
        Some((405, Value::Null)),
        Some((500, Value::Null)),
        Some((202, Value::Null)),
        None,
    ] {
        let expected = format!("{answer:?}");
        let config = answering_server(move |_, message| match message["method"].as_str() {
            Some("server/discover") => answer.clone(),
            Some("initialize") => Some((200, handshake())),
            _ => Some((202, Value::Null)),
        });
        let manager = connect(config.await).await;
        let server = manager.server("alpha").unwrap();
        assert!(server.connected, "{expected}: {:?}", server.last_error);
        assert!(!server.is_modern());
    }
}

#[tokio::test]
async fn http_servers_are_not_asked_for_a_handshake_without_need() {
    let unauthorized = answering_server(|_, message| {
        assert_eq!(message["method"], "server/discover");
        Some((401, Value::Null))
    });
    let manager = connect(unauthorized.await).await;
    let error = manager.server("alpha").unwrap().last_error.clone();
    assert!(error.unwrap().starts_with("Sign in with"));

    let mut pinned = answering_server(|_, message| {
        assert_eq!(message["method"], "server/discover");
        Some((400, Value::Null))
    })
    .await;
    pinned.protocol_version = Some("2026-07-28".into());
    let manager = connect(pinned).await;
    let error = manager.server("alpha").unwrap().last_error.clone();
    assert!(error.unwrap().contains("doesn't accept version 2026-07-28"));
}

#[tokio::test]
async fn http_tool_calls_repeat_arguments_in_headers() {
    let lists = Arc::new(AtomicI64::new(0));
    let server_lists = lists.clone();
    let config = answering_server(move |headers, message| {
        assert_eq!(headers["mcp-protocol-version"], "2026-07-28");
        assert_eq!(headers["mcp-method"], message["method"].as_str().unwrap());
        assert!(!headers.contains_key("mcp-session-id"));
        let meta = &message["params"]["_meta"];
        assert_eq!(
            meta["io.modelcontextprotocol/protocolVersion"],
            "2026-07-28"
        );
        Some(match message["method"].as_str().unwrap() {
            "server/discover" => (200, discovery()),
            "subscriptions/listen" => (404, Value::Null),
            "tools/list" => {
                // The header has a new name after the tools were loaded.
                let name = match server_lists.fetch_add(1, Ordering::SeqCst) {
                    0 => "Old",
                    _ => "New",
                };
                let place = serde_json::json!({"type": "string", "x-mcp-header": name});
                let schema = serde_json::json!({"type": "object", "properties": {"place": place}});
                let tools = serde_json::json!([{"name": "weather", "inputSchema": schema}]);
                (200, serde_json::json!({"result": {"tools": tools}}))
            }
            _ if headers.get("mcp-param-new").map(String::as_str) != Some("Rome") => {
                let error = serde_json::json!({"code": -32020, "message": "Header mismatch"});
                (400, serde_json::json!({"error": error}))
            }
            _ => {
                assert_eq!(headers["mcp-name"], "weather");
                let result = serde_json::json!({
                    "resultType": "complete", "content": [], "structuredContent": [21, 22]
                });
                (200, serde_json::json!({"result": result}))
            }
        })
    });
    let mut manager = connect(config.await).await;
    manager.refresh_tools("alpha").await;
    assert_eq!(manager.server("alpha").unwrap().last_error, None);

    let arguments = serde_json::json!({"place": "Rome"});
    let request = crate::core::tool_call::ToolCallRequest {
        server_id: "alpha".into(),
        tool_name: "weather".into(),
        raw_arguments: arguments.to_string(),
        arguments: arguments.as_object().cloned(),
        tool_call_id: None,
    };
    let mut call = manager.connection("alpha").unwrap();
    let result = execute_tool_call(&mut call, &request).await.unwrap();
    assert_eq!(result.structured_content, Some(serde_json::json!([21, 22])));
    assert_eq!(lists.load(Ordering::SeqCst), 2);
    let stale = &manager.server("alpha").unwrap().stale_lists;
    assert_eq!(stale.take(), BTreeSet::from([McpList::Tools]));
}

const TOOLS_CHANGED: &str = r#"{"jsonrpc":"2.0","method":"notifications/tools/list_changed"}"#;

#[tokio::test]
async fn http_servers_without_sessions_report_changes_of_the_lists_asked_for() {
    let listens = Arc::new(std::sync::Mutex::new(Vec::new()));
    let server_listens = listens.clone();
    let config = answering_server(move |headers, message| {
        assert!(!headers.contains_key("last-event-id"));
        match message["method"].as_str() {
            Some("server/discover") => return Some((200, discovery())),
            Some("subscriptions/listen") => {}
            method => panic!("unexpected {method:?}"),
        }
        assert_eq!(headers["mcp-method"], "subscriptions/listen");
        let wanted = serde_json::json!({"toolsListChanged": true});
        assert_eq!(message["params"]["notifications"], wanted);
        let mut listens = server_listens.lock().unwrap();
        listens.push(message["id"].clone());
        let end = match listens.len() {
            1 => r#"{"jsonrpc":"2.0","id":1,"result":{}}"#,
            _ => r#"{"jsonrpc":"2.0","id":2,"error":{"code":-1,"message":"no more"}}"#,
        };
        let events = format!("id: 7\ndata: {TOOLS_CHANGED}\n\ndata: {end}\n\n");
        Some((200, events.into()))
    });
    let (manager, mut events) = connect_with_events(config.await).await;
    let stale = &manager.server("alpha").unwrap().stale_lists;
    // One for each notification, and one for what was missed in between
    for _ in 0..3 {
        let event = next_event(&mut events).await;
        assert!(matches!(event, McpServerEvent::ListsChanged { .. }));
    }
    assert_eq!(stale.take(), BTreeSet::from([McpList::Tools]));
    let more = tokio::time::timeout(Duration::from_millis(2500), events.recv());
    assert!(more.await.is_err(), "an error ends the subscription");
    assert_eq!(*listens.lock().unwrap(), [1, 2]);
}

#[tokio::test]
async fn lists_expire_unless_the_server_reports_changes() {
    let config = answering_server(|_, message| {
        Some(match message["method"].as_str().unwrap() {
            "server/discover" => (200, discovery()),
            "subscriptions/listen" => (404, Value::Null),
            _ => {
                let result = serde_json::json!({"tools": [], "prompts": [], "ttlMs": 90_000});
                (200, serde_json::json!({"result": result}))
            }
        })
    });
    let (mut manager, mut events) = connect_with_events(config.await).await;
    manager.refresh_tools("alpha").await;
    manager.refresh_prompts("alpha").await;
    let state = manager.server("alpha").unwrap();
    assert_eq!(state.last_error, None);

    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(80)).await;
    manager.reload_expired_lists();
    assert!(events.try_recv().is_err());
    tokio::time::advance(Duration::from_secs(20)).await;
    manager.reload_expired_lists();
    assert!(events.try_recv().is_ok());
    assert_eq!(state.stale_lists.take(), BTreeSet::from([McpList::Prompts]));
}

/// Starts a shell script as the server. `$line` is the last message that it read.
#[cfg(unix)]
async fn connect_to_script(
    script: &str,
) -> (McpServerState, mpsc::UnboundedReceiver<McpServerEvent>) {
    // Without the outer braces, as the script adds more fields
    let fields = |answer: Value| {
        let answer = answer.to_string();
        answer[1..answer.len() - 1].to_owned()
    };
    let answers = format!(
        "answer() {{ id=${{line#*'\"id\":'}}; id=${{id%%[!0-9]*}}; printf '{{\"jsonrpc\":\"2.0\",\"id\":%s,%s}}\\n' \"$id\" \"$1\"; }}\nhandshake='{}'\ndiscovery='{}'\n",
        fields(handshake()),
        fields(discovery()),
    );
    let mut config = sample_config();
    config.transport = Some("stdio".into());
    config.command = Some("sh".into());
    config.args = Some(vec!["-c".into(), answers + script]);
    let started = std::time::Instant::now();
    let (manager, events) = connect_with_events(config).await;
    assert!(started.elapsed() < Duration::from_secs(20));
    (manager.server("alpha").unwrap().clone(), events)
}

#[cfg(unix)]
#[tokio::test]
async fn stdio_servers_get_the_version_they_speak() {
    let error = r#"answer '"error":{"code":-32601,"message":"?"}'"#;
    let for_methods = |discover: &str, initialize: &str| {
        format!(
            "while read -r line; do case $line in *server/discover*) {discover};; *'\"initialize\"'*) {initialize};; esac; done"
        )
    };
    let handshake = "answer \"$handshake\"";
    let discovery = "answer \"$discovery\"";
    let quit = "exit 1";
    let (modern, legacy) = (true, false);
    let cases = [
        (for_methods(discovery, quit), modern),
        (for_methods(error, handshake), legacy),
        (for_methods(":", handshake), legacy),
        (for_methods(quit, handshake), legacy),
        (for_methods(&format!("{error}; {quit}"), handshake), legacy),
        // Slow to start, so that both questions wait for an answer
        (
            format!("sleep 3; {}", for_methods(discovery, error)),
            modern,
        ),
        (
            format!("sleep 3; {}", for_methods(error, handshake)),
            legacy,
        ),
    ];
    let checks = cases.map(|(script, expected)| async move {
        let (server, _) = connect_to_script(&script).await;
        assert!(server.connected, "{script}: {:?}", server.last_error);
        assert_eq!(server.is_modern(), expected, "{script}");
        assert!(server.server_details.is_some());
    });
    futures_util::future::join_all(checks).await;
}

#[cfg(unix)]
#[tokio::test]
async fn stdio_servers_report_changes_until_the_client_is_gone() {
    let script = format!(
        r#"listens=0
while read -r line; do case $line in
*server/discover*) answer "$discovery";;
*subscriptions/listen*)
    listens=$((listens + 1))
    echo '{TOOLS_CHANGED}'
    if [ $listens = 1 ]; then
        echo '{{"jsonrpc":"2.0","method":"notifications/cancelled","params":{{"requestId":1}}}}'
    fi;;
esac; done"#
    );
    let (server, mut events) = connect_to_script(&script).await;
    for _ in 0..3 {
        next_event(&mut events).await;
    }
    assert_eq!(server.stale_lists.take(), BTreeSet::from([McpList::Tools]));
    drop(server);
    let closed = tokio::time::timeout(Duration::from_secs(10), async {
        while events.recv().await.is_some() {}
    });
    closed.await.expect("the server should be stopped");
}

fn tool_call(tool_name: &str) -> crate::core::tool_call::ToolCallRequest {
    crate::core::tool_call::ToolCallRequest {
        server_id: "alpha".into(),
        tool_name: tool_name.into(),
        arguments: None,
        raw_arguments: String::new(),
        tool_call_id: None,
    }
}

/// A server that needs input before it finishes a tool call.
async fn asking_server() -> McpServerConfig {
    use serde_json::json;
    let ids = std::sync::Mutex::new(BTreeSet::new());
    let config = answering_server(move |_, message| {
        let params = &message["params"];
        let is_new = ids.lock().unwrap().insert(message["id"].as_i64());
        assert!(is_new, "request IDs should be unique");
        let answers = &params["inputResponses"];
        let ask = |method: &str, state: &str| {
            let question = json!({"method": method, "params": {"messages": [], "maxTokens": 5}});
            json!({"resultType": "input_required", "inputRequests": {"q": question}, "requestState": state})
        };
        let result = match (params["name"].as_str(), params["requestState"].as_str()) {
            (None, _) => return Some((200, discovery())),
            (Some("sample"), None) => {
                assert!(answers.is_null());
                ask("sampling/createMessage", "one")
            }
            (Some("sample"), Some("one")) => {
                assert_eq!(answers["q"]["content"]["text"], "Hi");
                json!({"resultType": "input_required", "requestState": "two"})
            }
            (Some("sample"), Some("two")) => {
                assert!(answers.is_null(), "answers are only for one repetition");
                json!({"resultType": "complete", "content": []})
            }
            (Some("elicit"), None) => ask("elicitation/create", "one"),
            (Some("elicit"), Some(_)) => {
                assert_eq!(answers["q"], json!({"action": "decline"}));
                json!({"resultType": "complete", "content": []})
            }
            (Some("roots"), _) => ask("roots/list", "one"),
            _ => json!({"resultType": "input_required", "requestState": "again"}),
        };
        Some((200, json!({"result": result})))
    });
    config.await
}

#[tokio::test]
async fn requests_are_repeated_with_the_input_that_servers_need() {
    let (manager, mut events) = connect_with_events(asking_server().await).await;
    let mut call = manager.connection("alpha").unwrap();
    let mut answer = manager.connection("alpha").unwrap();
    for is_allowed in [true, false] {
        let request = tool_call("sample");
        let call = execute_tool_call(&mut call, &request);
        let user = async {
            let McpServerEvent::Request(asked) = next_event(&mut events).await else {
                panic!("expected a request");
            };
            assert_eq!(asked.request.method(), "sampling/createMessage");
            let id = asked.request.id().clone();
            if is_allowed {
                let message = serde_json::json!({
                    "role": "assistant", "model": "m", "content": {"type": "text", "text": "Hi"}
                });
                send_answer(&mut answer, id, Ok(message)).await.unwrap();
            } else {
                let error = RpcError {
                    code: crate::mcp::MCP_DECLINED_BY_USER,
                    message: "Denied".into(),
                    data: None,
                };
                send_answer(&mut answer, id, Err(error)).await.unwrap();
            }
        };
        let (result, ()) = tokio::join!(call, user);
        let result = result.unwrap();
        assert_eq!(result.is_error, (!is_allowed).then_some(true));
        assert_eq!(result.content.is_empty(), is_allowed);
    }
}

#[tokio::test]
async fn users_can_decline_questions_without_ending_the_request() {
    let (manager, mut events) = connect_with_events(asking_server().await).await;
    let mut call = manager.connection("alpha").unwrap();
    let mut answer = manager.connection("alpha").unwrap();
    let request = tool_call("elicit");
    let call = execute_tool_call(&mut call, &request);
    let user = async {
        let McpServerEvent::Request(asked) = next_event(&mut events).await else {
            panic!("expected a request");
        };
        assert_eq!(asked.request.method(), "elicitation/create");
        let declined = serde_json::json!({"action": "decline"});
        let id = asked.request.id().clone();
        send_answer(&mut answer, id, Ok(declined)).await.unwrap();
    };
    let (result, ()) = tokio::join!(call, user);
    assert_eq!(result.unwrap().is_error, None);
}

#[tokio::test]
async fn requests_are_repeated_after_the_user_opened_a_page() {
    use serde_json::json;
    let is_open = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let opened = is_open.clone();
    let config = answering_server(move |_, message| {
        let result = match message["method"].as_str() {
            Some("initialize") => json!({
                "protocolVersion": "2025-11-25", "capabilities": {},
                "serverInfo": {"name": "s", "version": "1"},
            }),
            Some("tools/call") if opened.load(std::sync::atomic::Ordering::SeqCst) => {
                assert!(message["params"].get("inputResponses").is_none());
                json!({"content": []})
            }
            Some("tools/call") => {
                let page = json!({"mode": "url", "elicitationId": "e", "message": "?", "url": "https://example.com"});
                let error =
                    json!({"code": -32042, "message": "?", "data": {"elicitations": [page]}});
                return Some((200, json!({"error": error})));
            }
            _ => return Some((202, json!({}))),
        };
        Some((200, json!({"result": result})))
    });
    let mut config = config.await;
    config.protocol_version = Some("2025-11-25".into());
    let (manager, mut events) = connect_with_events(config).await;
    let mut call = manager.connection("alpha").unwrap();
    let mut answer = manager.connection("alpha").unwrap();
    for action in ["cancel", "accept"] {
        let request = tool_call("page");
        let call = execute_tool_call(&mut call, &request);
        let user = async {
            let McpServerEvent::Request(asked) = next_event(&mut events).await else {
                panic!("expected a request");
            };
            is_open.store(action == "accept", std::sync::atomic::Ordering::SeqCst);
            let id = asked.request.id().clone();
            let action = json!({"action": action});
            send_answer(&mut answer, id, Ok(action)).await.unwrap();
        };
        let (result, ()) = tokio::join!(call, user);
        let expected = (action == "cancel").then_some(true);
        assert_eq!(result.unwrap().is_error, expected);
    }
}

#[tokio::test]
async fn unusable_questions_end_the_request() {
    let (manager, events) = connect_with_events(asking_server().await).await;
    let mut call = manager.connection("alpha").unwrap();
    for (tool, expected) in [
        ("roots", "can't give: roots/list"),
        ("endless", "keeps asking for input"),
    ] {
        let result = execute_tool_call(&mut call, &tool_call(tool)).await;
        let err = result.unwrap_err();
        assert!(err.contains(expected), "{err}");
    }
    drop(events);
    let result = execute_tool_call(&mut call, &tool_call("sample")).await;
    assert!(result.unwrap_err().contains("nothing can answer"));
}

#[tokio::test]
async fn responses_continue_when_their_stream_ends_early() {
    use serde_json::json;
    let continued = Arc::new(std::sync::Mutex::new(Vec::new()));
    let log = continued.clone();
    let mut request_id = Value::Null;
    let config = answering_server(move |headers, message| {
        let start = "id: a\nretry: 1\ndata:\n\n";
        match message["method"].as_str() {
            Some("initialize") => return Some((200, handshake())),
            Some("tools/call") => {
                request_id = message["id"].clone();
                return Some(match message["params"]["name"].as_str() {
                    Some("refused") => (200, start.replace('a', "gone").into()),
                    Some("no-id") => (200, "retry: 1\ndata:\n\n".into()),
                    _ => (200, start.into()),
                });
            }
            Some(_) => return Some((202, json!({}))),
            None => {}
        }
        let Some(id) = headers.get("last-event-id") else {
            return Some((405, json!({})));
        };
        let mut log = log.lock().unwrap();
        log.push(id.clone());
        let answer = json!({"jsonrpc": "2.0", "id": request_id, "result": {"content": []}});
        match (id.as_str(), log.len()) {
            ("a", _) => Some((200, "id: b\ndata:\n\n".into())),
            // Can't be reached for a moment.
            ("b", 2) => None,
            ("b", 3) => Some((200, "id: c\ndata: {\"jsonrpc\":".into())),
            ("b", _) => Some((200, format!("data: {answer}\n\n").into())),
            _ => Some((404, json!({}))),
        }
    })
    .await;
    let manager = connect(config).await;
    let mut call = manager.connection("alpha").unwrap();
    let result = execute_tool_call(&mut call, &tool_call("long")).await;
    assert!(result.unwrap().content.is_empty());
    assert_eq!(*continued.lock().unwrap(), ["a", "b", "b", "b"]);

    let result = execute_tool_call(&mut call, &tool_call("refused")).await;
    let err = result.unwrap_err();
    assert!(err.contains("couldn't be continued"), "{err}");
    let result = execute_tool_call(&mut call, &tool_call("no-id")).await;
    assert!(result.unwrap_err().contains("Empty event-stream"));
    assert_eq!(continued.lock().unwrap().len(), 5);
}

#[tokio::test]
async fn private_headers_only_reach_the_reviewed_endpoint() {
    use tokio::io::AsyncWriteExt;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut server = sample_config();
    server.base_url = Some(format!("http://{}/mcp", listener.local_addr().unwrap()));
    server.secret_name = Some("X-Private".into());
    let store = McpTokenStore::new_in_memory();
    store.set_private(&server, "local-only").unwrap();
    let client = build_mcp_http_client(&server, &store).unwrap();
    let task = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        let (_, headers, _) = read_http_request(&mut stream).await.unwrap();
        assert!(headers
            .iter()
            .any(|(name, value)| name.eq_ignore_ascii_case("x-private") && value == "local-only"));
        stream
            .write_all(b"HTTP/1.1 302 Found\r\nLocation: /other\r\nContent-Length: 0\r\n\r\n")
            .await
            .unwrap();
    });
    let response = client
        .get(server.base_url.as_ref().unwrap())
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 302);
    task.await.unwrap();
    server.base_url = Some("https://other.example/mcp".into());
    assert!(build_mcp_http_client(&server, &store).is_err());
}

#[test]
fn private_headers_require_https_except_on_loopback() {
    let store = McpTokenStore::new_in_memory();
    let mut server = sample_config();
    for (url, allowed) in [
        ("https://example.org/mcp", true),
        ("http://localhost:3000/mcp", true),
        ("http://127.0.0.1:3000/mcp", true),
        ("http://127.25.0.2/mcp", true),
        ("http://[::1]:3000/mcp", true),
        ("http://192.168.1.100/mcp", false),
        ("http://example.org/mcp", false),
        ("http://localhost.example.org/mcp", false),
    ] {
        server.base_url = Some(url.into());
        server.secret_name = None;
        assert!(build_mcp_http_client(&server, &store).is_ok(), "{url}");
        server.secret_name = Some("X-Api-Key".into());
        store.set_private(&server, "test").unwrap();
        assert_eq!(
            build_mcp_http_client(&server, &store).is_ok(),
            allowed,
            "{url}"
        );
    }
}

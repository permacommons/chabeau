//! Streamable HTTP transport helpers used by MCP client operations.
//!
//! Transport expectations:
//! - Requests are sent as JSON `POST` payloads.
//! - The client advertises `Accept: application/json, text/event-stream` because
//!   servers may answer with one-shot JSON or SSE frames.
//! - Protocol negotiation is carried by `MCP-Protocol-Version` after initialize.
//! - Auth/session headers are applied in this order: configured custom headers,
//!   then `Authorization`, then `mcp-session-id` if available.
//!
//! Failure semantics:
//! - Missing base URL or client wiring returns a typed `Err(String)`.
//! - A 401 renews the access token and repeats the request, which the server did
//!   not run. If that isn't possible, the error says how to sign in.
//! - Other non-2xx status codes surface as `HTTP error: <status>`.
//! - Invalid/missing SSE terminal messages are treated as transport failures.
//! - The listener reconnects by itself and never reports errors. Lists that may have
//!   changed while it was disconnected are loaded again.

use super::auth::McpHttpAuth;
use super::{
    apply_streamable_http_client_post_headers, apply_streamable_http_protocol_version_header,
    client_details_for, protocol, require_http_base_url, McpServerRequestContext,
    MCP_HTTP_REQUEST_TIMEOUT_SECONDS, SAMPLING_TIMEOUT_MULTIPLIER,
};
use crate::core::config::data::McpServerConfig;
use crate::mcp::events::McpEventSink;
use crate::mcp::transport::streamable_http::{
    is_event_stream_content_type, next_sse_server_message, sse_data_payload, SseLineBuffer,
};
use futures_util::StreamExt;
use rust_mcp_schema::schema_utils::{
    ClientMessage, FromMessage, MessageFromClient, NotificationFromClient, RequestFromClient,
    ServerMessage,
};
use rust_mcp_schema::RequestId;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use tokio::time::Instant;
use tokio_util::sync::{CancellationToken, DropGuard};
use tracing::debug;

const LISTENER_MIN_PAUSE: Duration = Duration::from_secs(1);
const LISTENER_MAX_PAUSE: Duration = Duration::from_secs(300);
/// The listener stays open for as long as the server wants. TCP notices if the
/// connection is lost.
const LISTENER_TIMEOUT: Duration = Duration::from_secs(365 * 24 * 60 * 60);

const REQUEST_TIMEOUT: Duration = Duration::from_secs(MCP_HTTP_REQUEST_TIMEOUT_SECONDS);
/// For requests during which the server asks for something, such as sampling.
const EXTENDED_REQUEST_TIMEOUT: Duration =
    Duration::from_secs(MCP_HTTP_REQUEST_TIMEOUT_SECONDS * SAMPLING_TIMEOUT_MULTIPLIER);

fn apply_mcp_http_headers(
    request: reqwest::RequestBuilder,
    headers: Option<&std::collections::HashMap<String, String>>,
) -> reqwest::RequestBuilder {
    let mut request = request;
    if let Some(headers) = headers {
        for (name, value) in headers {
            request = request.header(name, value);
        }
    }
    request
}

/// Context contract required by streamable HTTP operation helpers.
///
/// Implementations provide access to auth/session state that is mutated as
/// requests complete (for example when a server rotates `mcp-session-id`).
pub(crate) trait StreamableHttpContext {
    fn config(&self) -> &McpServerConfig;
    fn auth(&self) -> Option<&McpHttpAuth>;
    fn session_id(&self) -> Option<&String>;
    fn http_client(&self) -> Option<&reqwest::Client>;
    fn set_session_id(&mut self, session_id: Option<String>);
    /// Request IDs must be unique within a session.
    fn next_request_id(&self) -> i64;
    /// Where to report other messages that arrive with a response.
    fn events(&self) -> Option<&McpEventSink>;
    fn negotiated_protocol_version(&self) -> Option<&str>;
    fn set_negotiated_protocol_version(&mut self, protocol_version: Option<String>);

    fn effective_protocol_version(&self) -> String {
        protocol::effective_protocol_version(self.config(), self.negotiated_protocol_version())
    }
}

/// Immutable configuration for the background SSE listener.
///
/// Use this for messages that the server sends outside direct response handling, such
/// as sampling requests and changed lists.
pub(crate) struct StreamableHttpListenerConfig {
    pub base_url: String,
    pub auth: Option<McpHttpAuth>,
    pub custom_headers: Option<std::collections::HashMap<String, String>>,
    pub session_id: Option<String>,
    pub protocol_version: String,
    pub events: McpEventSink,
}

/// Ensures initialize/initialized handshake has completed for HTTP sessions.
///
/// If a session id already exists this is a no-op; otherwise it runs initialize
/// and stores negotiated protocol/session details in the provided context.
pub(crate) async fn ensure_session_context<C: StreamableHttpContext>(
    context: &mut C,
) -> Result<(), String> {
    if context.session_id().is_some() {
        return Ok(());
    }

    let client_details = client_details_for(context.config());
    let response = send_request_with_context(
        context,
        RequestFromClient::InitializeRequest(client_details),
    )
    .await?;
    let initialize = super::protocol::parse_initialize_result(response)?;
    context.set_negotiated_protocol_version(Some(initialize.protocol_version));

    send_notification(
        context,
        NotificationFromClient::InitializedNotification(None),
    )
    .await
}

pub(crate) async fn send_request_with_context<C: StreamableHttpContext>(
    context: &mut C,
    request: RequestFromClient,
) -> Result<ServerMessage, String> {
    let request_id = context.next_request_id();
    let message = ClientMessage::from_message(
        MessageFromClient::RequestFromClient(request),
        Some(RequestId::Integer(request_id)),
    )
    .map_err(|err| err.to_string())?;
    send_message(context, message).await
}

pub(crate) async fn send_server_result_message(
    context: &mut McpServerRequestContext,
    message: ClientMessage,
) -> Result<(), String> {
    send_client_message_with_context(context, message).await
}

/// Spawns an SSE listener for messages that the server sends on its own initiative.
///
/// It reconnects when the connection ends, with growing pauses, until the server
/// declines or the returned guard is dropped.
pub(crate) fn spawn_streamable_http_listener(
    client: reqwest::Client,
    listener: StreamableHttpListenerConfig,
) -> DropGuard {
    let stop = CancellationToken::new();
    let stopped = stop.clone();
    tokio::spawn(async move {
        tokio::select! {
            _ = stopped.cancelled() => {}
            _ = listen(&client, &listener) => {}
        }
    });
    stop.drop_guard()
}

enum Connection {
    Open(reqwest::Response),
    Failed,
    /// The server doesn't offer a stream, or no longer knows the session.
    Declined,
}

/// Where a stream ended, to continue there.
#[derive(Default)]
struct StreamPosition {
    last_event_id: Option<String>,
    /// How long the server wants clients to wait before they reconnect.
    retry: Duration,
}

async fn listen(client: &reqwest::Client, listener: &StreamableHttpListenerConfig) {
    let mut position = StreamPosition::default();
    let mut pause = LISTENER_MIN_PAUSE;
    let mut is_first_attempt = true;
    loop {
        match connect_listener(client, listener, position.last_event_id.as_deref()).await {
            Connection::Open(response) => {
                if !is_first_attempt && position.last_event_id.is_none() {
                    listener.events.report_missed_messages();
                }
                let opened = Instant::now();
                read_events(response, &listener.events, &mut position).await;
                if opened.elapsed() >= LISTENER_MAX_PAUSE {
                    pause = LISTENER_MIN_PAUSE;
                }
            }
            Connection::Failed => {}
            // It may only have declined to continue the previous stream.
            Connection::Declined if position.last_event_id.take().is_some() => {}
            Connection::Declined => return,
        }
        is_first_attempt = false;
        tokio::time::sleep(pause.max(position.retry)).await;
        pause = (pause * 2).min(LISTENER_MAX_PAUSE);
    }
}

async fn connect_listener(
    client: &reqwest::Client,
    listener: &StreamableHttpListenerConfig,
    last_event_id: Option<&str>,
) -> Connection {
    let connect = |token: Option<String>| {
        let mut request = apply_streamable_http_protocol_version_header(
            client
                .get(&listener.base_url)
                .header("Accept", "text/event-stream")
                .timeout(LISTENER_TIMEOUT),
            Some(&listener.protocol_version),
        );
        request = apply_mcp_http_headers(request, listener.custom_headers.as_ref());
        if let Some(token) = token {
            request = request.bearer_auth(token);
        }
        if let Some(session_id) = &listener.session_id {
            request = request.header("mcp-session-id", session_id);
        }
        if let Some(id) = last_event_id {
            request = request.header("Last-Event-ID", id);
        }
        request.send()
    };

    let token = listener.auth.as_ref().and_then(McpHttpAuth::token);
    let mut response = connect(token.clone()).await;
    if let (Ok(reqwest::StatusCode::UNAUTHORIZED), Some(auth)) = (
        response.as_ref().map(reqwest::Response::status),
        &listener.auth,
    ) {
        if let Ok(Some(renewed)) = auth.renew(token).await {
            response = connect(Some(renewed)).await;
        }
    }
    let Ok(response) = response else {
        return Connection::Failed;
    };

    let status = response.status();
    if status.is_server_error()
        || status == reqwest::StatusCode::TOO_MANY_REQUESTS
        || status == reqwest::StatusCode::REQUEST_TIMEOUT
    {
        // Such as "not implemented", which won't change.
        return match status {
            reqwest::StatusCode::NOT_IMPLEMENTED => Connection::Declined,
            _ => Connection::Failed,
        };
    }
    let content_type = response.headers().get(reqwest::header::CONTENT_TYPE);
    let is_stream = content_type
        .and_then(|value| value.to_str().ok())
        .is_some_and(is_event_stream_content_type);
    if status.is_success() && is_stream {
        Connection::Open(response)
    } else {
        Connection::Declined
    }
}

/// Reads until the connection ends.
async fn read_events(
    response: reqwest::Response,
    events: &McpEventSink,
    position: &mut StreamPosition,
) {
    let mut handle = |line: &str| {
        if let Some(id) = line.strip_prefix("id:").map(str::trim) {
            position.last_event_id = (!id.is_empty()).then(|| id.to_owned());
        } else if let Some(retry) = line.strip_prefix("retry:") {
            if let Ok(retry) = retry.trim().parse() {
                position.retry = Duration::from_millis(retry).min(LISTENER_MAX_PAUSE);
            }
        } else if let Some(payload) = sse_data_payload(line) {
            if let Ok(message) = serde_json::from_str(payload) {
                events.handle(&message);
            }
        }
    };
    let mut stream = response.bytes_stream();
    let mut buffer = SseLineBuffer::default();
    while let Some(Ok(chunk)) = stream.next().await {
        for line in buffer.push(&chunk) {
            handle(&line);
        }
    }
    for line in buffer.finish() {
        handle(&line);
    }
}

async fn send_notification<C: StreamableHttpContext>(
    context: &mut C,
    notification: NotificationFromClient,
) -> Result<(), String> {
    let message = ClientMessage::from_message(
        MessageFromClient::NotificationFromClient(notification),
        None,
    )
    .map_err(|err| err.to_string())?;
    send_client_message_with_context(context, message).await
}

/// Posts a message, with a new access token if the server rejects the current one.
async fn post<C: StreamableHttpContext>(
    context: &C,
    message: &ClientMessage,
    timeout: Duration,
) -> Result<reqwest::Response, String> {
    let payload = serde_json::to_string(message).map_err(|err| err.to_string())?;
    let mut token = context.auth().and_then(McpHttpAuth::token);
    let mut response = post_with_token(context, &payload, token.as_deref(), timeout).await?;
    let mut problem = None;
    // The first replacement can be a stored token that has expired as well.
    for _ in 0..2 {
        let (reqwest::StatusCode::UNAUTHORIZED, Some(auth)) = (response.status(), context.auth())
        else {
            break;
        };
        debug!(server_id = %context.config().id, "Renewing rejected MCP access token");
        match auth.renew(token).await {
            Ok(Some(renewed)) => {
                response = post_with_token(context, &payload, Some(&renewed), timeout).await?;
                token = Some(renewed);
            }
            Ok(None) => break,
            Err(err) => {
                problem = Some(err);
                break;
            }
        }
    }

    let status = response.status();
    if status == reqwest::StatusCode::UNAUTHORIZED {
        let id = &context.config().id;
        let problem = problem.map(|err| format!(" The access token couldn't be renewed: {err}"));
        return Err(format!(
            "Sign in with `chabeau mcp oauth add {id}`, or store a new token with `chabeau mcp token add {id}`. HTTP error: {status}.{}",
            problem.unwrap_or_default()
        ));
    }
    if !status.is_success() {
        return Err(format!("HTTP error: {status}"));
    }
    Ok(response)
}

async fn post_with_token<C: StreamableHttpContext>(
    context: &C,
    payload: &str,
    token: Option<&str>,
    timeout: Duration,
) -> Result<reqwest::Response, String> {
    let client = context
        .http_client()
        .ok_or_else(|| "MCP HTTP client not connected.".to_string())?;
    let base_url = require_http_base_url(context.config())?;
    let protocol_version = context.effective_protocol_version();
    let mut request = apply_streamable_http_protocol_version_header(
        apply_streamable_http_client_post_headers(client.post(base_url)),
        Some(protocol_version.as_str()),
    )
    .timeout(timeout)
    .body(payload.to_string());

    request = apply_mcp_http_headers(request, context.config().headers.as_ref());
    if let Some(token) = token {
        request = request.bearer_auth(token);
    }
    if let Some(session_id) = context.session_id() {
        request = request.header("mcp-session-id", session_id);
    }

    request.send().await.map_err(|err| err.to_string())
}

async fn send_client_message_with_context<C: StreamableHttpContext>(
    context: &mut C,
    message: ClientMessage,
) -> Result<(), String> {
    let response = post(context, &message, REQUEST_TIMEOUT).await?;
    if let Some(session_id) = response
        .headers()
        .get("mcp-session-id")
        .and_then(|value| value.to_str().ok())
        .map(|value| value.to_string())
    {
        context.set_session_id(Some(session_id));
    }

    Ok(())
}

async fn send_message<C: StreamableHttpContext>(
    context: &mut C,
    message: ClientMessage,
) -> Result<ServerMessage, String> {
    debug!(server_id = %context.config().id, "Sending MCP HTTP request");
    let started = Instant::now();
    let was_asked = AtomicBool::new(false);
    let result = {
        let exchange = exchange_message(context, &message, &was_asked);
        tokio::pin!(exchange);
        match tokio::time::timeout_at(started + REQUEST_TIMEOUT, &mut exchange).await {
            // The user may have to approve what the server asks for.
            Err(_) if was_asked.load(Ordering::Relaxed) => {
                tokio::time::timeout_at(started + EXTENDED_REQUEST_TIMEOUT, exchange).await
            }
            result => result,
        }
    };
    let (server_message, session_id) =
        result.map_err(|_| "Timed out waiting for MCP HTTP response.".to_string())??;
    if let Some(session_id) = session_id {
        context.set_session_id(Some(session_id));
    }
    Ok(server_message)
}

/// Posts a message and returns the response with the session ID, if it has one.
/// `was_asked` tells whether the server sent requests of its own in the meantime.
async fn exchange_message<C: StreamableHttpContext>(
    context: &C,
    message: &ClientMessage,
    was_asked: &AtomicBool,
) -> Result<(ServerMessage, Option<String>), String> {
    let response = post(context, message, EXTENDED_REQUEST_TIMEOUT).await?;

    let session_id = response
        .headers()
        .get("mcp-session-id")
        .and_then(|value| value.to_str().ok())
        .map(|value| value.to_string());
    let content_type = response
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .unwrap_or("")
        .to_string();

    let server_message = if is_event_stream_content_type(&content_type) {
        next_sse_server_message(response, |message| {
            if matches!(message, ServerMessage::Request(_)) {
                was_asked.store(true, Ordering::Relaxed);
            }
            if let Some(events) = context.events() {
                events.handle(message);
            }
        })
        .await?
    } else {
        let body = response.bytes().await.map_err(|err| err.to_string())?;
        serde_json::from_slice::<ServerMessage>(&body).map_err(|err| err.to_string())?
    };
    Ok((server_message, session_id))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ensure_session_requires_http_client() {
        struct Dummy {
            config: McpServerConfig,
            session: Option<String>,
        }
        impl StreamableHttpContext for Dummy {
            fn config(&self) -> &McpServerConfig {
                &self.config
            }
            fn auth(&self) -> Option<&McpHttpAuth> {
                None
            }
            fn session_id(&self) -> Option<&String> {
                self.session.as_ref()
            }
            fn http_client(&self) -> Option<&reqwest::Client> {
                None
            }
            fn set_session_id(&mut self, session_id: Option<String>) {
                self.session = session_id;
            }
            fn next_request_id(&self) -> i64 {
                0
            }
            fn events(&self) -> Option<&McpEventSink> {
                None
            }
            fn negotiated_protocol_version(&self) -> Option<&str> {
                None
            }
            fn set_negotiated_protocol_version(&mut self, _protocol_version: Option<String>) {}
        }

        let mut ctx = Dummy {
            config: McpServerConfig {
                id: "alpha".to_string(),
                display_name: "Alpha".to_string(),
                base_url: Some("https://example.com".to_string()),
                command: None,
                args: None,
                env: None,
                headers: None,
                transport: Some("streamable-http".to_string()),
                allowed_tools: None,
                protocol_version: None,
                enabled: Some(true),
                tool_payloads: None,
                tool_payload_window: None,
                yolo: None,
            },
            session: None,
        };
        let rt = tokio::runtime::Runtime::new().expect("runtime");
        let err = rt
            .block_on(ensure_session_context(&mut ctx))
            .expect_err("expected error");
        assert_eq!(err, "MCP HTTP client not connected.");
    }
}

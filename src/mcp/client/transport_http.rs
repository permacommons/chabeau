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
use crate::core::oauth::BearerChallenge;
use crate::mcp::events::McpEventSink;
use crate::mcp::message::ServerMessage;
use crate::mcp::transport::streamable_http::{
    is_event_stream_content_type, next_sse_server_message, sse_data_payload, SseLineBuffer,
};
use futures_util::StreamExt;
use rust_mcp_schema::schema_utils::{
    ClientMessage, FromMessage, MessageFromClient, NotificationFromClient, RequestFromClient,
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

const TIMED_OUT: &str = "Timed out waiting for MCP HTTP response.";
const REQUEST_TIMEOUT: Duration = Duration::from_secs(MCP_HTTP_REQUEST_TIMEOUT_SECONDS);
/// For requests during which the server asks for something, such as sampling.
const EXTENDED_REQUEST_TIMEOUT: Duration =
    Duration::from_secs(MCP_HTTP_REQUEST_TIMEOUT_SECONDS * SAMPLING_TIMEOUT_MULTIPLIER);

/// Where and how to reach a server.
#[derive(Clone)]
pub(crate) struct HttpEndpoint {
    pub client: reqwest::Client,
    pub url: String,
    pub headers: Option<std::collections::HashMap<String, String>>,
    pub auth: Option<McpHttpAuth>,
    pub session_id: Option<String>,
    pub protocol_version: String,
}

impl HttpEndpoint {
    fn from_context<C: StreamableHttpContext>(context: &C) -> Result<Self, String> {
        Ok(Self {
            client: context
                .http_client()
                .ok_or_else(|| "MCP HTTP client not connected.".to_string())?
                .clone(),
            url: require_http_base_url(context.config())?,
            headers: context.config().headers.clone(),
            auth: context.auth().cloned(),
            session_id: context.session_id().cloned(),
            protocol_version: context.effective_protocol_version(),
        })
    }

    fn token(&self) -> Option<String> {
        self.auth.as_ref().and_then(McpHttpAuth::token)
    }

    fn add_headers(
        &self,
        request: reqwest::RequestBuilder,
        token: Option<&str>,
    ) -> reqwest::RequestBuilder {
        let mut request =
            apply_streamable_http_protocol_version_header(request, Some(&self.protocol_version));
        for (name, value) in self.headers.iter().flatten() {
            request = request.header(name, value);
        }
        if let Some(token) = token {
            request = request.bearer_auth(token);
        }
        if let Some(session_id) = &self.session_id {
            request = request.header("mcp-session-id", session_id);
        }
        request
    }

    fn post(&self, payload: &str, token: Option<&str>) -> reqwest::RequestBuilder {
        let request = apply_streamable_http_client_post_headers(self.client.post(&self.url));
        self.add_headers(request, token).body(payload.to_string())
    }

    /// Failures are ignored, as nothing depends on these messages.
    fn send_in_background(&self, message: Option<ClientMessage>) {
        let payload = message.and_then(|message| serde_json::to_string(&message).ok());
        let (Some(payload), Ok(runtime)) = (payload, tokio::runtime::Handle::try_current()) else {
            return;
        };
        let request = self.post(&payload, self.token().as_deref());
        runtime.spawn(async move {
            let _ = request.send().await;
        });
    }

    fn answer_ping(&self, message: &ServerMessage) {
        if let Some(request_id) = message.ping_id() {
            self.send_in_background(protocol::ping_response(request_id.clone()));
        }
    }
}

/// Tells the server if a request is no longer waited for.
struct CancelGuard(Option<(HttpEndpoint, RequestId)>);

impl CancelGuard {
    fn disarm(&mut self) {
        self.0 = None;
    }
}

impl Drop for CancelGuard {
    fn drop(&mut self) {
        if let Some((endpoint, request_id)) = self.0.take() {
            endpoint.send_in_background(protocol::cancellation(request_id));
        }
    }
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
    let request_id = RequestId::Integer(context.next_request_id());
    // The protocol doesn't allow to cancel this one.
    let can_cancel = !matches!(request, RequestFromClient::InitializeRequest(_));
    let message = ClientMessage::from_message(
        MessageFromClient::RequestFromClient(request),
        Some(request_id.clone()),
    )
    .map_err(|err| err.to_string())?;
    let endpoint = HttpEndpoint::from_context(context)?;
    let mut guard = CancelGuard(can_cancel.then(|| (endpoint.clone(), request_id)));
    let result = send_message(context, &endpoint, message).await;
    if !matches!(&result, Err(err) if err == TIMED_OUT) {
        guard.disarm();
    }
    result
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
    endpoint: HttpEndpoint,
    events: McpEventSink,
) -> DropGuard {
    let stop = CancellationToken::new();
    let stopped = stop.clone();
    tokio::spawn(async move {
        tokio::select! {
            _ = stopped.cancelled() => {}
            _ = listen(&endpoint, &events) => {}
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

async fn listen(endpoint: &HttpEndpoint, events: &McpEventSink) {
    let mut position = StreamPosition::default();
    let mut pause = LISTENER_MIN_PAUSE;
    let mut is_first_attempt = true;
    loop {
        match connect_listener(endpoint, position.last_event_id.as_deref()).await {
            Connection::Open(response) => {
                if !is_first_attempt && position.last_event_id.is_none() {
                    events.report_missed_messages();
                }
                let opened = Instant::now();
                read_events(response, endpoint, events, &mut position).await;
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

async fn connect_listener(endpoint: &HttpEndpoint, last_event_id: Option<&str>) -> Connection {
    let connect = |token: Option<String>| {
        let request = endpoint
            .client
            .get(&endpoint.url)
            .header("Accept", "text/event-stream")
            .timeout(LISTENER_TIMEOUT);
        let mut request = endpoint.add_headers(request, token.as_deref());
        if let Some(id) = last_event_id {
            request = request.header("Last-Event-ID", id);
        }
        request.send()
    };

    let token = endpoint.token();
    let mut response = connect(token.clone()).await;
    if let (Ok(reqwest::StatusCode::UNAUTHORIZED), Some(auth)) = (
        response.as_ref().map(reqwest::Response::status),
        &endpoint.auth,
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
    endpoint: &HttpEndpoint,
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
                endpoint.answer_ping(&message);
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
async fn post(
    endpoint: &HttpEndpoint,
    server_id: &str,
    message: &ClientMessage,
    timeout: Duration,
) -> Result<reqwest::Response, String> {
    let payload = serde_json::to_string(message).map_err(|err| err.to_string())?;
    let send = |token: Option<String>| {
        let request = endpoint.post(&payload, token.as_deref()).timeout(timeout);
        async { request.send().await.map_err(|err| err.to_string()) }
    };
    let mut token = endpoint.token();
    let mut response = send(token.clone()).await?;
    let mut problem = None;
    // The first replacement can be a stored token that has expired as well.
    for _ in 0..2 {
        let (reqwest::StatusCode::UNAUTHORIZED, Some(auth)) = (response.status(), &endpoint.auth)
        else {
            break;
        };
        debug!(%server_id, "Renewing rejected MCP access token");
        match auth.renew(token.clone()).await {
            Ok(Some(renewed)) => {
                response = send(Some(renewed.clone())).await?;
                token = Some(renewed);
            }
            Ok(None) => break,
            Err(err) => {
                problem = Some(err);
                break;
            }
        }
    }

    let mut challenge = BearerChallenge::default();
    if response.status() == reqwest::StatusCode::FORBIDDEN {
        challenge = BearerChallenge::from_headers(response.headers());
        let auth = endpoint.auth.as_ref();
        if let Some(newer) = auth.and_then(|auth| auth.newer_token(token.as_deref())) {
            response = send(Some(newer)).await?;
            challenge = BearerChallenge::from_headers(response.headers());
        }
    }

    let status = response.status();
    if status == reqwest::StatusCode::FORBIDDEN
        && challenge.error.as_deref() == Some("insufficient_scope")
    {
        return Err(insufficient_scope_message(server_id, challenge.scope));
    }
    if status == reqwest::StatusCode::UNAUTHORIZED {
        let id = server_id;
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

/// Says how to get the missing permissions. The scope is part of a command that people may
/// copy, so it is left out if it has unusual characters.
fn insufficient_scope_message(server_id: &str, scope: Option<String>) -> String {
    let is_safe = |c: char| c.is_ascii_alphanumeric() || " .:/_-".contains(c);
    let option = scope
        .filter(|scope| !scope.trim().is_empty() && scope.chars().all(is_safe))
        .map(|scope| format!(" --scope \"{scope}\""))
        .unwrap_or_default();
    format!(
        "The server requires more permissions for this. Sign in again with `chabeau mcp oauth add {server_id}{option}`."
    )
}

async fn send_client_message_with_context<C: StreamableHttpContext>(
    context: &mut C,
    message: ClientMessage,
) -> Result<(), String> {
    let endpoint = HttpEndpoint::from_context(context)?;
    let response = post(&endpoint, &context.config().id, &message, REQUEST_TIMEOUT).await?;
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
    endpoint: &HttpEndpoint,
    message: ClientMessage,
) -> Result<ServerMessage, String> {
    debug!(server_id = %context.config().id, "Sending MCP HTTP request");
    let started = Instant::now();
    let was_asked = AtomicBool::new(false);
    let result = {
        let exchange = exchange_message(context, endpoint, &message, &was_asked);
        tokio::pin!(exchange);
        match tokio::time::timeout_at(started + REQUEST_TIMEOUT, &mut exchange).await {
            // The user may have to approve what the server asks for.
            Err(_) if was_asked.load(Ordering::Relaxed) => {
                tokio::time::timeout_at(started + EXTENDED_REQUEST_TIMEOUT, exchange).await
            }
            result => result,
        }
    };
    let (server_message, session_id) = result.map_err(|_| TIMED_OUT.to_string())??;
    if let Some(session_id) = session_id {
        context.set_session_id(Some(session_id));
    }
    Ok(server_message)
}

/// Posts a message and returns the response with the session ID, if it has one.
/// `was_asked` tells whether the server sent requests of its own in the meantime.
async fn exchange_message<C: StreamableHttpContext>(
    context: &C,
    endpoint: &HttpEndpoint,
    message: &ClientMessage,
    was_asked: &AtomicBool,
) -> Result<(ServerMessage, Option<String>), String> {
    let server_id = &context.config().id;
    let response = post(endpoint, server_id, message, EXTENDED_REQUEST_TIMEOUT).await?;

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
            endpoint.answer_ping(message);
            if matches!(message, ServerMessage::Request(_)) && message.ping_id().is_none() {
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

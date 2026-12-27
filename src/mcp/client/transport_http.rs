//! Streamable HTTP transport helpers used by MCP client operations.
//!
//! Transport expectations:
//! - Requests are sent as JSON `POST` payloads.
//! - The client advertises `Accept: application/json, text/event-stream` because
//!   servers may answer with one-shot JSON or SSE frames.
//! - `MCP-Protocol-Version` has the version of the protocol. Servers that work without a
//!   handshake answer `server/discover`; others are initialized.
//! - Auth/session headers are applied in this order: configured custom headers,
//!   then `Authorization`, then `mcp-session-id` if available.
//!
//! Failure semantics:
//! - Missing base URL or client wiring returns a typed `Err(String)`.
//! - A 401 renews the access token and repeats the request, which the server did
//!   not run. If that isn't possible, the error says how to sign in.
//! - Other non-2xx status codes surface as `HTTP error: <status>`, unless the server
//!   explains the error in a message.
//! - If a stream ends before the response, it is continued after the last event that has an
//!   ID. Without one, or if the server declines, the request fails.
//! - Invalid messages are treated as transport failures.
//! - The listener reconnects by itself and never reports errors. Lists that may have
//!   changed while it was disconnected are loaded again.

use super::auth::McpHttpAuth;
use super::input::TimeLimit;
use super::protocol::{self, Discovery};
use super::request::{is_modern, Request};
use super::{
    apply_streamable_http_client_post_headers, apply_streamable_http_protocol_version_header,
    client_details_for, require_http_base_url, McpConnection, REQUEST_TIMEOUT,
};
use crate::core::oauth::BearerChallenge;
use crate::mcp::events::{McpEventSink, McpList};
use crate::mcp::message::ServerMessage;
use crate::mcp::transport::streamable_http::{is_event_stream_content_type, read_events, SseEvent};
use rust_mcp_schema::schema_utils::{
    ClientMessage, FromMessage, MessageFromClient, NotificationFromClient, RequestFromClient,
};
use rust_mcp_schema::{InitializeResult, RequestId};
use serde::Serialize;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tokio::time::Instant;
use tokio_util::sync::{CancellationToken, DropGuard};
use tracing::debug;

pub(super) const LISTENER_MIN_PAUSE: Duration = Duration::from_secs(1);
pub(super) const LISTENER_MAX_PAUSE: Duration = Duration::from_secs(300);
/// For connections that stay open for as long as the server wants, or that have their own
/// limit. TCP notices if the connection is lost.
const NO_TIMEOUT: Duration = Duration::from_secs(365 * 24 * 60 * 60);

/// How long a server may take to show that it works without a handshake.
const DISCOVERY_TIMEOUT: Duration = Duration::from_secs(10);

/// How often to try to continue a response while the server can't be reached.
const MAX_FAILED_RECONNECTS: u32 = 5;
const MIN_RESPONSE_PAUSE: Duration = Duration::from_millis(100);

const TIMED_OUT: &str = "Timed out waiting for MCP HTTP response.";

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
    fn from_connection(connection: &McpConnection) -> Result<Self, String> {
        Ok(Self {
            client: connection
                .http_client
                .as_ref()
                .ok_or_else(|| "MCP HTTP client not connected.".to_string())?
                .clone(),
            url: require_http_base_url(&connection.config)?,
            headers: connection.config.headers.clone(),
            auth: connection.auth.clone(),
            session_id: connection.session_id.clone(),
            protocol_version: connection.effective_protocol_version(),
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

    fn is_modern(&self) -> bool {
        is_modern(&self.protocol_version)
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

    /// Handles what the server sent besides the answer to a request.
    fn handle_message(&self, message: &ServerMessage, events: &McpEventSink) {
        if self.is_modern() && matches!(message, ServerMessage::Request(_)) {
            debug!(server_id = %events.server_id, "Ignoring a request that MCP servers may no longer send");
            return;
        }
        if let Some(request_id) = message.ping_id() {
            self.send_in_background(protocol::ping_response(request_id.clone()));
        }
        events.handle(message);
    }
}

/// Tells servers with sessions if a request is no longer waited for. Others notice that the
/// connection is closed.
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

/// Why a request has no answer.
enum Failure {
    /// The server answered with something else, as it may not know the request.
    NotUnderstood(String),
    Other(String),
}

impl From<Failure> for String {
    fn from(failure: Failure) -> Self {
        match failure {
            Failure::NotUnderstood(message) | Failure::Other(message) => message,
        }
    }
}

impl From<reqwest::Error> for Failure {
    fn from(err: reqwest::Error) -> Self {
        if err.is_connect() {
            Self::Other(err.to_string())
        } else {
            Self::NotUnderstood(err.to_string())
        }
    }
}

/// Finds out how to talk to the server, unless that is known already.
///
/// Returns what the server says about itself if it works without a handshake. Otherwise
/// the connection has the ID of a session afterwards, if the server uses them.
pub(crate) async fn ensure_session(
    connection: &mut McpConnection,
) -> Result<Option<InitializeResult>, String> {
    let known_version = connection.negotiated_protocol_version.as_deref();
    if connection.session_id.is_some() || known_version.is_some_and(is_modern) {
        return Ok(None);
    }
    let version = protocol::version_to_discover(&connection.config).map(str::to_owned);
    let (None, Some(version)) = (known_version, version) else {
        return initialize(connection).await.map(|()| None);
    };

    let discovery = if connection.config.protocol_version.is_some() {
        match discover(connection, &version).await? {
            Discovery::Legacy => return Err(protocol::unsupported_version(&version)),
            discovery => discovery,
        }
    } else {
        let discovery = discover(connection, &version);
        match tokio::time::timeout(DISCOVERY_TIMEOUT, discovery).await {
            Ok(discovery) => discovery?,
            // It may ignore the question, or be slow to start.
            Err(_) => match initialize(connection).await {
                Ok(()) => return Ok(None),
                Err(err) => match discover(connection, &version).await {
                    Ok(Discovery::Modern(details)) => Discovery::Modern(details),
                    _ => return Err(err),
                },
            },
        }
    };
    match discovery {
        Discovery::Modern(details) => {
            connection.negotiated_protocol_version = Some(version);
            Ok(Some(*details))
        }
        Discovery::Legacy => initialize(connection).await.map(|()| None),
    }
}

async fn discover(connection: &McpConnection, version: &str) -> Result<Discovery, String> {
    let endpoint = HttpEndpoint {
        protocol_version: version.to_owned(),
        ..HttpEndpoint::from_connection(connection)?
    };
    for _ in 0..protocol::MAX_DISCOVERY_ATTEMPTS {
        match exchange_request(connection, &endpoint, &Request::discover()).await {
            Ok((message, _)) => {
                if let Some(discovery) = protocol::parse_discovery(message, version)? {
                    return Ok(discovery);
                }
            }
            Err(Failure::NotUnderstood(err)) => {
                debug!(server_id = %connection.config.id, %err, "MCP server needs a handshake");
                return Ok(Discovery::Legacy);
            }
            Err(Failure::Other(err)) => return Err(err),
        }
    }
    Err(protocol::unsupported_version(version))
}

async fn initialize(connection: &mut McpConnection) -> Result<(), String> {
    let client_details = client_details_for(&connection.config);
    let request = RequestFromClient::InitializeRequest(client_details).into();
    let response = send_request(connection, &request).await?;
    let initialize = protocol::parse_initialize_result(response)?;
    connection.negotiated_protocol_version = Some(initialize.protocol_version);

    send_notification(
        connection,
        NotificationFromClient::InitializedNotification(None),
    )
    .await
}

pub(crate) async fn send_request(
    connection: &mut McpConnection,
    request: &Request,
) -> Result<ServerMessage, String> {
    let endpoint = HttpEndpoint::from_connection(connection)?;
    let (message, session_id) = exchange_request(connection, &endpoint, request).await?;
    if session_id.is_some() && !endpoint.is_modern() {
        connection.session_id = session_id;
    }
    Ok(message)
}

/// Returns the response with the session ID, if it has one.
async fn exchange_request(
    connection: &McpConnection,
    endpoint: &HttpEndpoint,
    request: &Request,
) -> Result<(ServerMessage, Option<String>), Failure> {
    let request_id = RequestId::Integer(connection.next_http_request_id());
    let post = Post::new(request, &request_id, &endpoint.protocol_version);
    let tool_timeout = connection.config.tool_timeout();
    let limit = TimeLimit::new(request, &request_id, &connection.events, tool_timeout);
    // The protocol doesn't allow to cancel the handshake.
    let can_cancel = !endpoint.is_modern() && request.method != "initialize";
    let mut guard = CancelGuard(can_cancel.then(|| (endpoint.clone(), request_id)));
    let result = exchange_in_time(connection, endpoint, &post, limit).await;
    if !matches!(&result, Err(Failure::Other(err)) if err == TIMED_OUT) {
        guard.disarm();
    }
    result
}

/// A message on its way to the server.
struct Post {
    payload: String,
    headers: Vec<(String, String)>,
}

impl Post {
    fn new(request: &Request, id: &RequestId, protocol_version: &str) -> Self {
        Self {
            payload: request.to_message(id, protocol_version).to_string(),
            headers: request.headers(protocol_version),
        }
    }

    fn to_http(&self, endpoint: &HttpEndpoint, token: Option<&str>) -> reqwest::RequestBuilder {
        let headers = self.headers.iter();
        headers.fold(
            endpoint.post(&self.payload, token),
            |request, (name, value)| request.header(name, value),
        )
    }
}

/// What to listen for on servers without sessions, which only send what was asked for.
pub(crate) struct Subscription {
    pub request: Request,
    pub request_ids: Arc<AtomicI64>,
    pub lists: Vec<McpList>,
}

/// Spawns an SSE listener for messages that the server sends on its own initiative.
///
/// It reconnects when the connection ends, with growing pauses, until the server
/// declines or the returned guard is dropped.
pub(crate) fn spawn_streamable_http_listener(
    endpoint: HttpEndpoint,
    subscription: Option<Subscription>,
    events: McpEventSink,
) -> DropGuard {
    let stop = CancellationToken::new();
    let stopped = stop.clone();
    tokio::spawn(async move {
        tokio::select! {
            _ = stopped.cancelled() => {}
            _ = listen(&endpoint, subscription.as_ref(), &events) => {}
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
    retry: Option<Duration>,
}

impl StreamPosition {
    fn update(&mut self, event: &SseEvent) {
        if let Some(id) = &event.id {
            self.last_event_id = (!id.is_empty()).then(|| id.clone());
        }
        if let Some(retry) = event.retry {
            self.retry = Some(retry.min(LISTENER_MAX_PAUSE));
        }
    }
}

async fn listen(
    endpoint: &HttpEndpoint,
    subscription: Option<&Subscription>,
    events: &McpEventSink,
) {
    let mut position = StreamPosition::default();
    let mut pause = LISTENER_MIN_PAUSE;
    let mut is_first_attempt = true;
    loop {
        match open_stream(endpoint, subscription, position.last_event_id.as_deref()).await {
            Connection::Open(response) => {
                if !is_first_attempt && position.last_event_id.is_none() {
                    // Changes may have been missed.
                    let lists = subscription.map_or(&McpList::ALL[..], |s| &s.lists);
                    events.report_changes(lists);
                }
                let opened = Instant::now();
                let end = read_events(response, |event| {
                    if !endpoint.is_modern() {
                        position.update(&event);
                    }
                    let message = serde_json::from_str(&event.data).ok()?;
                    if endpoint.is_modern() && is_answer(&message) {
                        return Some(message);
                    }
                    endpoint.handle_message(&message, events);
                    None
                });
                if matches!(end.await, Ok(Some(ServerMessage::Error(_)))) {
                    return;
                }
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
        tokio::time::sleep(pause.max(position.retry.unwrap_or_default())).await;
        pause = (pause * 2).min(LISTENER_MAX_PAUSE);
    }
}

async fn open_stream(
    endpoint: &HttpEndpoint,
    subscription: Option<&Subscription>,
    last_event_id: Option<&str>,
) -> Connection {
    let connect = |token: Option<String>| {
        let mut request = match subscription {
            Some(subscription) => {
                let id = subscription.request_ids.fetch_add(1, Ordering::Relaxed);
                let request = &subscription.request;
                Post::new(request, &RequestId::Integer(id), &endpoint.protocol_version)
                    .to_http(endpoint, token.as_deref())
            }
            None => {
                let request = endpoint.client.get(&endpoint.url);
                let request = request.header("Accept", "text/event-stream");
                endpoint.add_headers(request, token.as_deref())
            }
        }
        .timeout(NO_TIMEOUT);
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

fn is_answer(message: &ServerMessage) -> bool {
    matches!(
        message,
        ServerMessage::Response(_) | ServerMessage::Error(_)
    )
}

/// Reads the stream that has the answer to a request, and continues it if it ends early.
/// Servers may close it on purpose, so that long requests don't need an open connection.
async fn read_answer(
    mut response: reqwest::Response,
    endpoint: &HttpEndpoint,
    events: &McpEventSink,
) -> Result<ServerMessage, Failure> {
    let mut position = StreamPosition::default();
    loop {
        let answer = read_events(response, |event| {
            position.update(&event);
            if event.data.is_empty() {
                return None;
            }
            match serde_json::from_str(&event.data) {
                Ok(message) if is_answer(&message) => Some(Ok(message)),
                Ok(message) => {
                    endpoint.handle_message(&message, events);
                    None
                }
                Err(err) => Some(Err(Failure::NotUnderstood(err.to_string()))),
            }
        });
        let problem = match answer.await {
            Ok(Some(answer)) => return answer,
            Ok(None) => "Empty event-stream response.".to_string(),
            Err(err) => err.to_string(),
        };
        if endpoint.is_modern() || position.last_event_id.is_none() {
            return Err(Failure::NotUnderstood(problem));
        }
        debug!(server_id = %events.server_id, %problem, "Continuing an MCP response");
        response = continue_stream(endpoint, &position).await?;
    }
}

async fn continue_stream(
    endpoint: &HttpEndpoint,
    position: &StreamPosition,
) -> Result<reqwest::Response, Failure> {
    let retry = position.retry.unwrap_or(LISTENER_MIN_PAUSE);
    let mut pause = retry.max(MIN_RESPONSE_PAUSE);
    for _ in 0..MAX_FAILED_RECONNECTS {
        tokio::time::sleep(pause).await;
        match open_stream(endpoint, None, position.last_event_id.as_deref()).await {
            Connection::Open(response) => return Ok(response),
            Connection::Failed => pause = (pause * 2).min(LISTENER_MAX_PAUSE),
            Connection::Declined => break,
        }
    }
    Err(Failure::Other(
        "The connection ended before the response, and couldn't be continued.".to_string(),
    ))
}

async fn send_notification(
    connection: &mut McpConnection,
    notification: NotificationFromClient,
) -> Result<(), String> {
    let message = ClientMessage::from_message(
        MessageFromClient::NotificationFromClient(notification),
        None,
    )
    .map_err(|err| err.to_string())?;
    send_message(connection, &message).await
}

/// Posts a message, with a new access token if the server rejects the current one. The
/// response can have an error status.
async fn post(
    endpoint: &HttpEndpoint,
    server_id: &str,
    message: &Post,
    timeout: Duration,
) -> Result<reqwest::Response, Failure> {
    let send = |token: Option<String>| {
        let request = message.to_http(endpoint, token.as_deref());
        request.timeout(timeout).send()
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
        let message = insufficient_scope_message(server_id, challenge.scope);
        return Err(Failure::Other(message));
    }
    if status == reqwest::StatusCode::UNAUTHORIZED {
        let id = server_id;
        let problem = problem.map(|err| format!(" The access token couldn't be renewed: {err}"));
        return Err(Failure::Other(format!(
            "Sign in with `chabeau mcp oauth add {id}`, or store a new token with `chabeau mcp token add {id}`. HTTP error: {status}.{}",
            problem.unwrap_or_default()
        )));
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

pub(crate) async fn send_message(
    connection: &mut McpConnection,
    message: &impl Serialize,
) -> Result<(), String> {
    let endpoint = HttpEndpoint::from_connection(connection)?;
    let message = Post {
        payload: serde_json::to_string(message).map_err(|err| err.to_string())?,
        headers: Vec::new(),
    };
    let response = post(&endpoint, &connection.config.id, &message, REQUEST_TIMEOUT).await?;
    if !response.status().is_success() {
        return Err(format!("HTTP error: {}", response.status()));
    }
    if let Some(session_id) = response
        .headers()
        .get("mcp-session-id")
        .and_then(|value| value.to_str().ok())
        .map(|value| value.to_string())
    {
        connection.session_id = Some(session_id);
    }

    Ok(())
}

async fn exchange_in_time(
    connection: &McpConnection,
    endpoint: &HttpEndpoint,
    message: &Post,
    limit: TimeLimit<'_>,
) -> Result<(ServerMessage, Option<String>), Failure> {
    debug!(server_id = %connection.config.id, "Sending MCP HTTP request");
    let exchange = exchange_message(connection, endpoint, message);
    let result = limit.apply(exchange).await;
    result.ok_or_else(|| Failure::Other(TIMED_OUT.to_string()))?
}

/// Posts a message and returns the response with the session ID, if it has one.
async fn exchange_message(
    connection: &McpConnection,
    endpoint: &HttpEndpoint,
    message: &Post,
) -> Result<(ServerMessage, Option<String>), Failure> {
    let server_id = &connection.config.id;
    let response = post(endpoint, server_id, message, NO_TIMEOUT).await?;
    let status = response.status();
    if !status.is_success() {
        if endpoint.is_modern() {
            let body = response.bytes().await?;
            if let Ok(message @ ServerMessage::Error(_)) = serde_json::from_slice(&body) {
                return Ok((message, None));
            }
        }
        return Err(Failure::NotUnderstood(format!("HTTP error: {status}")));
    }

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
        let endpoint = HttpEndpoint {
            session_id: session_id.clone().or_else(|| endpoint.session_id.clone()),
            ..endpoint.clone()
        };
        read_answer(response, &endpoint, &connection.events).await?
    } else {
        let body = response.bytes().await?;
        let message = serde_json::from_slice::<ServerMessage>(&body);
        message.map_err(|err| Failure::NotUnderstood(err.to_string()))?
    };
    Ok((server_message, session_id))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::config::data::{Config, McpServerConfig};
    use crate::mcp::client::McpClientManager;

    #[test]
    fn ensure_session_requires_http_client() {
        let server = McpServerConfig {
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
            tool_timeout: None,
            instructions: None,
            yolo: None,
        };
        let manager = McpClientManager::from_config(&Config {
            mcp_servers: vec![server],
            ..Config::default()
        });
        let mut connection = manager.connection("alpha").expect("connection");
        let rt = tokio::runtime::Runtime::new().expect("runtime");
        let err = rt
            .block_on(ensure_session(&mut connection))
            .expect_err("expected error");
        assert_eq!(err, "MCP HTTP client not connected.");
    }
}

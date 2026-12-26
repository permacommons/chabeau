//! Stdio transport client for MCP servers started as local child processes.
//!
//! Transport expectations:
//! - The configured command must exist and support newline-delimited JSON-RPC
//!   messages on stdin/stdout.
//! - Optional env overrides are applied only to the child process.
//! - Server-initiated requests are forwarded through `McpEventSink` so the
//!   app can answer sampling/tool callbacks while regular requests are pending.
//!
//! Which version of the protocol the server speaks turns out when it starts, see [`connect`].
//!
//! Failure semantics:
//! - Spawn/setup failures return immediate `Err(String)` values.
//! - Request send/wait paths enforce lock, write, and response timeouts.
//! - Response channel closure or malformed stdout messages are treated as
//!   per-request failures without panicking the runtime.

use super::protocol::{self, Discovery};
use super::request::{is_modern, Request};
use super::transport_http::{LISTENER_MAX_PAUSE, LISTENER_MIN_PAUSE};
use super::{
    client_details_for, require_stdio_command, stdio_args, stdio_env, SAMPLING_TIMEOUT_MULTIPLIER,
    STDIO_REQUEST_TIMEOUT_SECONDS,
};
use crate::core::config::data::McpServerConfig;
use crate::mcp::events::{McpEventSink, McpList};
use crate::mcp::message::ServerMessage;
use rust_mcp_schema::schema_utils::{
    ClientMessage, FromMessage, MessageFromClient, NotificationFromClient, RequestFromClient,
    ResultFromClient, ServerJsonrpcNotification,
};
use rust_mcp_schema::{InitializeResult, RequestId, RpcError};
use serde::Serialize;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::{Arc, OnceLock, Weak};
use tokio::io::{AsyncBufReadExt, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::process::Command;
use tokio::sync::{oneshot, Mutex, Notify};
use tracing::debug;

const STDIN_LOCK_TIMEOUT: tokio::time::Duration = tokio::time::Duration::from_secs(10);
const STDIN_WRITE_TIMEOUT: tokio::time::Duration = tokio::time::Duration::from_secs(10);
/// How long to wait for a sign that the server works without a handshake, before trying
/// one as well. Some servers ignore requests that they don't know.
const DISCOVERY_PATIENCE: tokio::time::Duration = tokio::time::Duration::from_secs(2);
/// How long it may take to notice that a server has quit.
const EXIT_PATIENCE: tokio::time::Duration = tokio::time::Duration::from_millis(200);

type PendingRequests = Arc<Mutex<HashMap<RequestId, oneshot::Sender<ServerMessage>>>>;

/// Forgets a request that is no longer waited for, and tells the server if it has
/// received the request.
struct PendingRequestGuard {
    client: Arc<StdioClient>,
    request_id: Option<RequestId>,
    can_cancel: bool,
}

impl PendingRequestGuard {
    fn disarm(&mut self) {
        self.request_id = None;
    }
}

impl Drop for PendingRequestGuard {
    fn drop(&mut self) {
        let Some(request_id) = self.request_id.take() else {
            return;
        };
        let is_removed = match self.client.pending.try_lock() {
            Ok(mut pending) => {
                pending.remove(&request_id);
                true
            }
            Err(_) => false,
        };
        if is_removed && !self.can_cancel {
            return;
        }
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let client = self.client.clone();
        let can_cancel = self.can_cancel;
        runtime.spawn(async move {
            client.pending.lock().await.remove(&request_id);
            if can_cancel {
                client.send_in_background(protocol::cancellation(request_id));
            }
        });
    }
}

/// Starts a server and finds out which version of the protocol it speaks. If the server
/// can't cope with that, it is started again for a handshake.
pub(crate) async fn connect(
    config: &McpServerConfig,
    events: McpEventSink,
) -> Result<(Arc<StdioClient>, InitializeResult), String> {
    let client = StdioClient::spawn(config, events.clone()).await?;
    let Some(version) = protocol::version_to_discover(config) else {
        let details = client.initialize(config).await?;
        return Ok((client, details));
    };
    if config.protocol_version.is_some() {
        return match client.discover(version).await? {
            Discovery::Modern(details) => Ok((client, *details)),
            Discovery::Legacy => Err(protocol::unsupported_version(version)),
        };
    }

    match find_version(&client, config, version).await {
        Ok(details) => Ok((client, details)),
        Err(err) => {
            tokio::time::sleep(EXIT_PATIENCE).await;
            if !client.has_exited() {
                return Err(err);
            }
            debug!(server_id = %config.id, %err, "Restarting MCP stdio server that quit");
            let client = StdioClient::spawn(config, events).await?;
            let details = client.initialize(config).await?;
            Ok((client, details))
        }
    }
}

async fn find_version(
    client: &Arc<StdioClient>,
    config: &McpServerConfig,
    version: &str,
) -> Result<InitializeResult, String> {
    let discovery = client.discover(version);
    tokio::pin!(discovery);
    let discovered = match tokio::time::timeout(DISCOVERY_PATIENCE, &mut discovery).await {
        Ok(discovered) => discovered,
        // The server may also be slow to start, so the first useful answer counts.
        Err(_) => {
            let handshake = client.initialize(config);
            tokio::pin!(handshake);
            tokio::select! {
                discovered = &mut discovery => match discovered {
                    Ok(Discovery::Legacy) => return handshake.await,
                    discovered => discovered,
                },
                details = &mut handshake => match details {
                    Ok(details) => return Ok(details),
                    Err(_) => discovery.await,
                },
            }
        }
    };
    match discovered? {
        Discovery::Modern(details) => Ok(*details),
        Discovery::Legacy => client.initialize(config).await,
    }
}

/// Stateful stdio transport client with pending-request correlation.
///
/// This client tracks inflight server-initiated work so request timeouts can be
/// extended while the application is processing callbacks such as sampling.
pub(crate) struct StdioClient {
    stdin: Mutex<Box<dyn AsyncWrite + Send + Unpin>>,
    pending: PendingRequests,
    next_request_id: AtomicI64,
    /// Unknown until the server has answered.
    protocol_version: OnceLock<String>,
    has_exited: Arc<AtomicBool>,
    events: McpEventSink,
    activity_notify: Arc<Notify>,
    inflight_server_requests: Arc<AtomicI64>,
}

impl StdioClient {
    /// Starts the configured MCP server process and wires async readers.
    async fn spawn(config: &McpServerConfig, events: McpEventSink) -> Result<Arc<Self>, String> {
        let command = require_stdio_command(config)?;
        let args = stdio_args(config);
        debug!(command = %command, args = ?args, "Starting MCP stdio server");
        let mut cmd = Command::new(command);
        cmd.args(args)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped());

        if let Some(env) = stdio_env(config) {
            cmd.envs(env);
        }

        let mut child = cmd.spawn().map_err(|err| err.to_string())?;
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| "Unable to retrieve stdin.".to_string())?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| "Unable to retrieve stdout.".to_string())?;
        let stderr = child
            .stderr
            .take()
            .ok_or_else(|| "Unable to retrieve stderr.".to_string())?;

        let pending: Arc<Mutex<HashMap<RequestId, oneshot::Sender<ServerMessage>>>> =
            Arc::new(Mutex::new(HashMap::new()));
        let client = Arc::new(Self {
            stdin: Mutex::new(Box::new(stdin)),
            pending: pending.clone(),
            next_request_id: AtomicI64::new(0),
            protocol_version: OnceLock::new(),
            has_exited: Arc::default(),
            events,
            activity_notify: Arc::new(Notify::new()),
            inflight_server_requests: Arc::new(AtomicI64::new(0)),
        });

        Self::spawn_stdout_reader(Arc::downgrade(&client), stdout);
        Self::spawn_stderr_drain(stderr);

        let has_exited = client.has_exited.clone();
        tokio::spawn(async move {
            let _ = child.wait().await;
            has_exited.store(true, Ordering::SeqCst);
            let mut pending = pending.lock().await;
            pending.clear();
        });

        Ok(client)
    }

    /// Asks a server that may not need a handshake how to talk to it.
    async fn discover(self: &Arc<Self>, version: &str) -> Result<Discovery, String> {
        let mut discovery = None;
        for _ in 0..protocol::MAX_DISCOVERY_ATTEMPTS {
            let response = self.exchange(Request::discover(), version).await?;
            discovery = protocol::parse_discovery(response, version)?;
            if discovery.is_some() {
                break;
            }
        }
        let discovery = discovery.ok_or_else(|| protocol::unsupported_version(version))?;
        if let Discovery::Modern(details) = &discovery {
            let _ = self.protocol_version.set(details.protocol_version.clone());
        }
        Ok(discovery)
    }

    async fn initialize(
        self: &Arc<Self>,
        config: &McpServerConfig,
    ) -> Result<InitializeResult, String> {
        let request = RequestFromClient::InitializeRequest(client_details_for(config));
        let response = self.send_request(request).await?;
        let result = protocol::parse_initialize_result(response)?;
        let _ = self.protocol_version.set(result.protocol_version.clone());
        self.send_notification(NotificationFromClient::InitializedNotification(None))
            .await?;
        Ok(result)
    }

    /// Subscribes to changes of these lists for as long as the client is used.
    pub(crate) fn listen(self: &Arc<Self>, request: Request, lists: Vec<McpList>) {
        let client = Arc::downgrade(self);
        tokio::spawn(async move {
            let mut pause = LISTENER_MIN_PAUSE;
            for attempt in 0.. {
                let Some(client) = client.upgrade() else {
                    return;
                };
                let Ok(end) = client.subscribe(&request).await else {
                    return;
                };
                if attempt > 0 {
                    // Changes may have been missed.
                    client.events.report_changes(&lists);
                }
                drop(client);
                match end.await {
                    Ok(ServerMessage::Response(_) | ServerMessage::Notification(_)) => {}
                    // The server doesn't offer this, or has exited.
                    _ => return,
                }
                tokio::time::sleep(pause).await;
                pause = (pause * 2).min(LISTENER_MAX_PAUSE);
            }
        });
    }

    /// The returned channel gets a message when the server ends the subscription.
    async fn subscribe(
        &self,
        request: &Request,
    ) -> Result<oneshot::Receiver<ServerMessage>, String> {
        let request_id = self.next_request_id();
        let version = self.protocol_version.get().map_or("", String::as_str);
        let message = request.to_message(&request_id, version);
        let (tx, rx) = oneshot::channel();
        self.pending.lock().await.insert(request_id.clone(), tx);
        let result = self.send_client_message(&message).await;
        if result.is_err() {
            self.pending.lock().await.remove(&request_id);
        }
        result.map(|()| rx)
    }

    fn has_exited(&self) -> bool {
        self.has_exited.load(Ordering::SeqCst)
    }

    /// Whether requests to the server work without a handshake.
    fn is_modern(&self) -> bool {
        let version = self.protocol_version.get();
        version.is_some_and(|version| is_modern(version))
    }

    pub(crate) async fn send_request(
        self: &Arc<Self>,
        request: impl Into<Request>,
    ) -> Result<ServerMessage, String> {
        let version = self.protocol_version.get().map_or("", String::as_str);
        self.exchange(request.into(), version).await
    }

    async fn exchange(
        self: &Arc<Self>,
        request: Request,
        protocol_version: &str,
    ) -> Result<ServerMessage, String> {
        let request_id = self.next_request_id();
        debug!(request_id = ?request_id, "Sending MCP stdio request");
        let is_initialize = request.method == "initialize";
        let message = request.to_message(&request_id, protocol_version);

        let (tx, rx) = oneshot::channel();
        {
            let mut pending = self.pending.lock().await;
            pending.insert(request_id.clone(), tx);
        }
        let mut pending_guard = PendingRequestGuard {
            client: self.clone(),
            request_id: Some(request_id),
            can_cancel: false,
        };

        self.send_client_message(&message).await?;
        pending_guard.can_cancel = !is_initialize;

        let wait_timeout = self.timeout_for_wait();
        match tokio::time::timeout(wait_timeout, rx).await {
            Ok(Ok(message)) => {
                pending_guard.disarm();
                Ok(message)
            }
            Ok(Err(_)) => {
                pending_guard.disarm();
                Err("MCP stdio response channel closed.".to_string())
            }
            Err(_) => Err("Timed out waiting for MCP stdio response.".to_string()),
        }
    }

    pub(crate) async fn send_result(
        &self,
        request_id: RequestId,
        result: ResultFromClient,
    ) -> Result<(), String> {
        debug!(
            server_id = %self.events.server_id,
            request_id = ?request_id,
            "Preparing MCP stdio result"
        );
        let message = ClientMessage::from_message(
            MessageFromClient::ResultFromClient(result),
            Some(request_id.clone()),
        )
        .map_err(|err| err.to_string())?;
        let result = self.send_client_message(&message).await;
        if result.is_ok() {
            let inflight = self.decrement_inflight();
            debug!(
                request_id = ?request_id,
                inflight_server_requests = inflight,
                "Sent MCP stdio result"
            );
            self.activity_notify.notify_waiters();
        }
        result
    }

    pub(crate) async fn send_error(
        &self,
        request_id: RequestId,
        error: RpcError,
    ) -> Result<(), String> {
        debug!(
            server_id = %self.events.server_id,
            request_id = ?request_id,
            "Preparing MCP stdio error response"
        );
        let message =
            ClientMessage::from_message(MessageFromClient::Error(error), Some(request_id.clone()))
                .map_err(|err| err.to_string())?;
        let result = self.send_client_message(&message).await;
        if result.is_ok() {
            let inflight = self.decrement_inflight();
            debug!(
                request_id = ?request_id,
                inflight_server_requests = inflight,
                "Sent MCP stdio error response"
            );
            self.activity_notify.notify_waiters();
        }
        result
    }

    async fn send_notification(&self, notification: NotificationFromClient) -> Result<(), String> {
        let message = ClientMessage::from_message(
            MessageFromClient::NotificationFromClient(notification),
            None,
        )
        .map_err(|err| err.to_string())?;
        self.send_client_message(&message).await
    }

    async fn send_client_message(&self, message: &impl Serialize) -> Result<(), String> {
        let payload = serde_json::to_string(message).map_err(|err| err.to_string())?;
        let mut stdin = match tokio::time::timeout(STDIN_LOCK_TIMEOUT, self.stdin.lock()).await {
            Ok(stdin) => stdin,
            Err(_) => return Err("Timed out waiting for MCP stdio stdin lock.".to_string()),
        };

        tokio::time::timeout(STDIN_WRITE_TIMEOUT, stdin.write_all(payload.as_bytes()))
            .await
            .map_err(|_| "Timed out writing MCP stdio client message.".to_string())?
            .map_err(|err| err.to_string())?;
        tokio::time::timeout(STDIN_WRITE_TIMEOUT, stdin.write_all(b"\n"))
            .await
            .map_err(|_| "Timed out writing MCP stdio newline.".to_string())?
            .map_err(|err| err.to_string())?;
        tokio::time::timeout(STDIN_WRITE_TIMEOUT, stdin.flush())
            .await
            .map_err(|_| "Timed out flushing MCP stdio client message.".to_string())?
            .map_err(|err| err.to_string())?;
        Ok(())
    }

    /// Failures are ignored, as nothing depends on these messages.
    fn send_in_background(self: &Arc<Self>, message: Option<ClientMessage>) {
        let client = self.clone();
        tokio::spawn(async move {
            if let Some(message) = message {
                let _ = client.send_client_message(&message).await;
            }
        });
    }

    fn timeout_for_wait(&self) -> tokio::time::Duration {
        let inflight = self.inflight_server_requests.load(Ordering::SeqCst);
        let multiplier = if inflight > 0 {
            SAMPLING_TIMEOUT_MULTIPLIER
        } else {
            1
        };
        tokio::time::Duration::from_secs(STDIO_REQUEST_TIMEOUT_SECONDS * multiplier)
    }

    fn decrement_inflight(&self) -> i64 {
        let mut current = self.inflight_server_requests.load(Ordering::SeqCst);
        while current > 0 {
            match self.inflight_server_requests.compare_exchange(
                current,
                current - 1,
                Ordering::SeqCst,
                Ordering::SeqCst,
            ) {
                Ok(_) => return current - 1,
                Err(next) => current = next,
            }
        }
        current
    }

    fn next_request_id(&self) -> RequestId {
        let id = self.next_request_id.fetch_add(1, Ordering::SeqCst);
        RequestId::Integer(id)
    }

    /// Reads until the server exits or the client is no longer used.
    fn spawn_stdout_reader(client: Weak<Self>, stdout: tokio::process::ChildStdout) {
        tokio::spawn(async move {
            let mut reader = BufReader::new(stdout).lines();
            while let Ok(Some(line)) = reader.next_line().await {
                let Ok(value) = serde_json::from_str::<serde_json::Value>(&line) else {
                    continue;
                };
                let messages = match value {
                    serde_json::Value::Array(messages) => messages,
                    message => vec![message],
                };
                let Some(client) = client.upgrade() else {
                    return;
                };
                for message in messages {
                    if let Ok(message) = serde_json::from_value(message) {
                        client.dispatch_message(message).await;
                    }
                }
            }
        });
    }

    fn spawn_stderr_drain(stderr: tokio::process::ChildStderr) {
        tokio::spawn(async move {
            let mut reader = BufReader::new(stderr).lines();
            while let Ok(Some(_)) = reader.next_line().await {}
        });
    }

    async fn dispatch_message(self: &Arc<Self>, message: ServerMessage) {
        if self.is_modern() && matches!(message, ServerMessage::Request(_)) {
            debug!("Ignoring a request that MCP servers may no longer send");
            return;
        }
        if let Some(request_id) = message.ping_id() {
            self.send_in_background(protocol::ping_response(request_id.clone()));
            return;
        }
        self.events.handle(&message);
        let request_id = match &message {
            ServerMessage::Response(response) => Some(&response.id),
            ServerMessage::Error(error) => error.id.as_ref(),
            ServerMessage::Request(_) => {
                let _ = self.inflight_server_requests.fetch_add(1, Ordering::SeqCst);
                self.activity_notify.notify_waiters();
                None
            }
            ServerMessage::Notification(notification) => {
                self.activity_notify.notify_waiters();
                match notification {
                    // Ends a subscription.
                    ServerJsonrpcNotification::CancelledNotification(cancelled) => {
                        cancelled.params.request_id.as_ref()
                    }
                    _ => None,
                }
            }
        };
        if let Some(request_id) = request_id {
            if let Some(tx) = self.pending.lock().await.remove(request_id) {
                let _ = tx.send(message);
            }
        }
    }
}

pub(crate) async fn send_request(
    client: Option<Arc<StdioClient>>,
    request: impl Into<Request>,
) -> Result<ServerMessage, String> {
    let Some(client) = client else {
        return Err("MCP client not connected.".to_string());
    };
    client.send_request(request).await
}

pub(crate) async fn send_result(
    client: Option<Arc<StdioClient>>,
    request_id: RequestId,
    result: ResultFromClient,
) -> Result<(), String> {
    let Some(client) = client else {
        return Err("MCP client not connected.".to_string());
    };
    client.send_result(request_id, result).await
}

pub(crate) async fn send_error(
    client: Option<Arc<StdioClient>>,
    request_id: RequestId,
    error: RpcError,
) -> Result<(), String> {
    let Some(client) = client else {
        return Err("MCP client not connected.".to_string());
    };
    client.send_error(request_id, error).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io;
    use std::pin::Pin;
    use std::task::{Context, Poll};

    enum Failure {
        Write,
        Flush,
    }

    struct FailingWriter(Failure);

    struct StalledWriter;

    impl AsyncWrite for FailingWriter {
        fn poll_write(
            self: Pin<&mut Self>,
            _cx: &mut Context<'_>,
            buffer: &[u8],
        ) -> Poll<io::Result<usize>> {
            match self.0 {
                Failure::Write => Poll::Ready(Err(io::Error::other("controlled write failure"))),
                Failure::Flush => Poll::Ready(Ok(buffer.len())),
            }
        }

        fn poll_flush(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
            match self.0 {
                Failure::Write => Poll::Ready(Ok(())),
                Failure::Flush => Poll::Ready(Err(io::Error::other("controlled flush failure"))),
            }
        }

        fn poll_shutdown(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
            Poll::Ready(Ok(()))
        }
    }

    impl AsyncWrite for StalledWriter {
        fn poll_write(
            self: Pin<&mut Self>,
            _cx: &mut Context<'_>,
            _buffer: &[u8],
        ) -> Poll<io::Result<usize>> {
            Poll::Pending
        }

        fn poll_flush(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
            Poll::Ready(Ok(()))
        }

        fn poll_shutdown(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
            Poll::Ready(Ok(()))
        }
    }

    fn test_client(writer: impl AsyncWrite + Send + Unpin + 'static) -> Arc<StdioClient> {
        Arc::new(StdioClient {
            stdin: Mutex::new(Box::new(writer)),
            pending: Arc::new(Mutex::new(HashMap::new())),
            next_request_id: AtomicI64::new(0),
            protocol_version: OnceLock::new(),
            has_exited: Arc::default(),
            events: McpEventSink {
                server_id: "test-server".to_string(),
                stale_lists: Arc::default(),
                event_tx: None,
            },
            activity_notify: Arc::new(Notify::new()),
            inflight_server_requests: Arc::new(AtomicI64::new(0)),
        })
    }

    async fn assert_send_failure_cleans_pending(client: &Arc<StdioClient>, expected: &str) {
        let error = client
            .send_request(RequestFromClient::PingRequest(None))
            .await
            .expect_err("request should fail");

        assert_eq!(error, expected);
        assert!(client.pending.lock().await.is_empty());
    }

    #[tokio::test]
    async fn stdio_requires_connected_client() {
        let err = send_request(None, RequestFromClient::PingRequest(None))
            .await
            .expect_err("expected missing client error");
        assert_eq!(err, "MCP client not connected.");
    }

    #[tokio::test]
    async fn write_failure_removes_pending_request() {
        let client = test_client(FailingWriter(Failure::Write));

        assert_send_failure_cleans_pending(&client, "controlled write failure").await;
    }

    #[tokio::test]
    async fn flush_failure_removes_pending_request() {
        let client = test_client(FailingWriter(Failure::Flush));

        assert_send_failure_cleans_pending(&client, "controlled flush failure").await;
    }

    #[tokio::test(start_paused = true)]
    async fn stdin_lock_timeout_removes_pending_request() {
        let client = test_client(tokio::io::sink());
        let _stdin = client.stdin.lock().await;

        assert_send_failure_cleans_pending(&client, "Timed out waiting for MCP stdio stdin lock.")
            .await;
    }

    #[tokio::test(start_paused = true)]
    async fn stalled_write_timeout_removes_pending_request() {
        let client = test_client(StalledWriter);

        assert_send_failure_cleans_pending(&client, "Timed out writing MCP stdio client message.")
            .await;
    }

    #[tokio::test(start_paused = true)]
    async fn cancelled_request_removes_pending_request() {
        let client = test_client(tokio::io::sink());

        let result = tokio::time::timeout(
            tokio::time::Duration::from_millis(1),
            client.send_request(RequestFromClient::PingRequest(None)),
        )
        .await;

        assert!(result.is_err());
        tokio::task::yield_now().await;
        assert!(client.pending.lock().await.is_empty());
    }

    #[tokio::test]
    async fn server_learns_of_cancelled_requests_and_gets_ping_responses() {
        let (writer, reader) = tokio::io::duplex(4096);
        let client = test_client(writer);
        let mut sent = BufReader::new(reader).lines();
        let mut next = async || -> serde_json::Value {
            let line = tokio::time::timeout(tokio::time::Duration::from_secs(10), sent.next_line());
            serde_json::from_str(&line.await.unwrap().unwrap().unwrap()).unwrap()
        };

        let request = client.send_request(RequestFromClient::ListToolsRequest(None));
        let mut request = Box::pin(request);
        assert!(futures_util::poll!(&mut request).is_pending());
        assert_eq!(next().await["method"], "tools/list");
        drop(request);
        let cancelled = next().await;
        assert_eq!(cancelled["method"], "notifications/cancelled");
        assert_eq!(cancelled["params"]["requestId"], 0);

        let ping = serde_json::json!({"jsonrpc": "2.0", "id": "p", "method": "ping"});
        client
            .dispatch_message(serde_json::from_value(ping).unwrap())
            .await;
        let response = serde_json::json!({"jsonrpc": "2.0", "id": "p", "result": {}});
        assert_eq!(next().await, response);
    }

    #[tokio::test]
    async fn successful_response_disarms_pending_guard() {
        let client = test_client(tokio::io::sink());
        let unrelated_id = RequestId::Integer(99);
        let (unrelated_tx, _unrelated_rx) = oneshot::channel();
        client
            .pending
            .lock()
            .await
            .insert(unrelated_id.clone(), unrelated_tx);

        let pending = client.pending.clone();
        tokio::spawn(async move {
            loop {
                if let Some(tx) = pending.lock().await.remove(&RequestId::Integer(0)) {
                    let response = serde_json::from_value(serde_json::json!({
                        "jsonrpc": "2.0",
                        "id": 0,
                        "result": {}
                    }))
                    .expect("response should deserialize");
                    tx.send(response).expect("request should receive response");
                    return;
                }
                tokio::task::yield_now().await;
            }
        });

        let response = client
            .send_request(RequestFromClient::PingRequest(None))
            .await
            .expect("request should receive response");

        assert!(matches!(response, ServerMessage::Response(_)));
        let pending = client.pending.lock().await;
        assert_eq!(pending.len(), 1);
        assert!(pending.contains_key(&unrelated_id));
    }
}

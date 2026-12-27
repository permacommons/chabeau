//! What requests need to know about a server, so that they can run without the manager.

use super::auth::McpHttpAuth;
use super::protocol;
use super::request::is_modern;
use super::tool_headers::ToolHeaders;
use super::transport_stdio::StdioClient;
use super::McpClientManager;
use crate::core::config::data::McpServerConfig;
use crate::mcp::events::McpEventSink;
use crate::mcp::transport::McpTransportKind;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::Arc;

/// A copy of the details of a server's connection. Requests change the session ID and the
/// version of the protocol in it, which [`McpClientManager::update_session`] and the
/// manager's own requests take over.
#[derive(Clone)]
pub struct McpConnection {
    pub(crate) server_id: String,
    pub(super) config: McpServerConfig,
    pub(super) transport_kind: McpTransportKind,
    pub(super) auth: Option<McpHttpAuth>,
    pub(super) session_id: Option<String>,
    pub(super) http_client: Option<reqwest::Client>,
    pub(super) stdio_client: Option<Arc<StdioClient>>,
    http_request_ids: Arc<AtomicI64>,
    /// Where to report other messages that arrive with a response.
    pub(super) events: McpEventSink,
    pub(super) negotiated_protocol_version: Option<String>,
    pub(super) tool_headers: Arc<ToolHeaders>,
}

impl McpConnection {
    /// Waits until the tools are loaded again if the server reported a change.
    pub(crate) async fn wait_for_tools(&self) {
        self.events.stale_lists.wait_for_tools().await;
    }

    /// Request IDs must be unique within a session.
    pub(super) fn next_http_request_id(&self) -> i64 {
        self.http_request_ids.fetch_add(1, Ordering::Relaxed)
    }

    pub(super) fn effective_protocol_version(&self) -> String {
        let negotiated = self.negotiated_protocol_version.as_deref();
        protocol::effective_protocol_version(&self.config, negotiated)
    }

    /// Whether the server works without a handshake, and gets answers to its questions
    /// together with the request that it had to interrupt.
    pub(super) fn is_modern(&self) -> bool {
        let version = self.negotiated_protocol_version.as_deref();
        version.is_some_and(is_modern)
    }
}

impl McpClientManager {
    /// Returns nothing if the server is unknown or disabled.
    pub fn connection(&self, id: &str) -> Option<McpConnection> {
        let server = self.server(id)?;
        if !server.config.is_enabled() {
            return None;
        }
        Some(McpConnection {
            server_id: server.config.id.clone(),
            config: server.config.clone(),
            transport_kind: McpTransportKind::from_config(&server.config).ok()?,
            auth: server.auth.clone(),
            session_id: server.session_id.clone(),
            http_client: server.http_client.clone(),
            stdio_client: server.client.clone(),
            http_request_ids: server.http_request_ids.clone(),
            events: self.event_sink(server),
            negotiated_protocol_version: server.negotiated_protocol_version.clone(),
            tool_headers: server.tool_headers.clone(),
        })
    }

    /// Takes over the session of a connection after a request, and how the request went.
    pub fn update_session(&mut self, connection: &McpConnection, last_error: Option<String>) {
        if let Some(server) = self.server_mut(&connection.server_id) {
            if connection.session_id.is_some() {
                server.session_id = connection.session_id.clone();
            }
            server.last_error = last_error;
        }
    }
}

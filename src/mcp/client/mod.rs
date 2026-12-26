//! MCP client orchestration for connection lifecycle, capability caching, and
//! request execution.
//!
//! Lifecycle overview:
//! - **Initialization:** [`McpClientManager::connect_server`] validates config,
//!   acquires auth where needed, initializes the selected transport, and stores
//!   server details plus negotiated protocol version.
//! - **Capability detection:** support checks (tools/resources/prompts) prefer
//!   negotiated `initialize` capabilities and default to permissive behavior
//!   until capabilities are known.
//! - **Cache behavior:** metadata lists are cached per server in
//!   [`McpServerState`] and refreshed via `refresh_*` helpers; partial refreshes
//!   update only the successful cache slots.
//! - **Changed lists:** when a server reports that a list changed, its connection marks
//!   the list in [`StaleLists`] and wakes the app, which loads it again in the
//!   background. The old list stays in use until then.
//! - **Reset/clear semantics:** [`McpServerState::clear_runtime_state`] drops
//!   transport clients, session/auth headers, and cached lists so reconnects
//!   start from a clean protocol state.
//!
//! Extension notes for contributors adding new MCP operations:
//! - Add request/response parsing in `client/protocol.rs`.
//! - Route the operation through `client/operations.rs` so both stdio and
//!   streamable HTTP remain behaviorally aligned.
//! - Wire any cache updates in [`McpClientManager`] and preserve invariants:
//!   `connected` reflects handshake success, `session_id` mirrors server-issued
//!   values, and `last_error` describes the latest recoverable transport/protocol
//!   failure without invalidating unrelated caches.

use crate::core::config::data::{Config, McpServerConfig};
use crate::core::mcp_auth::McpTokenStore;
use crate::mcp::events::{McpEventSink, McpList, McpServerEvent, StaleLists};
pub use crate::mcp::transport::McpTransportKind;
use crate::mcp::transport::{self, ListFetch};
use futures_util::{stream, StreamExt};
use jsonschema::Validator as JsonSchemaValidator;
pub use operations::{
    execute_prompt, execute_resource_list, execute_resource_read, execute_resource_template_list,
    execute_tool_call, send_client_error, send_client_result,
};
use rust_mcp_schema::schema_utils::{RequestFromClient, ServerMessage};
use rust_mcp_schema::{
    ClientCapabilities, ClientSampling, Implementation, InitializeRequestParams, InitializeResult,
    ListPromptsResult, ListResourceTemplatesResult, ListResourcesResult, ListToolsResult,
    PaginatedRequestParams, RpcError, ServerCapabilities,
};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::mpsc;
use tokio_util::sync::DropGuard;

mod auth;
mod operations;
mod protocol;
mod transport_http;
mod transport_stdio;

pub use auth::McpHttpAuth;
use transport_http::StreamableHttpContext;
use transport_stdio::StdioClient;

/// Upper bound for merged `tools/list` pagination results kept in cache.
const MCP_MAX_TOOL_LIST: usize = 100;

/// Number of servers initialized concurrently during startup.
const MCP_STARTUP_CONCURRENCY_LIMIT: usize = 3;

/// Content type used for JSON POSTs over streamable HTTP.
const MCP_JSON_CONTENT_TYPE: &str = "application/json";

/// Accept header for endpoints that may return either JSON or SSE.
const MCP_JSON_AND_SSE_ACCEPT: &str = "application/json, text/event-stream";

/// MCP protocol negotiation header used by streamable HTTP requests.
const MCP_PROTOCOL_VERSION_HEADER: &str = "MCP-Protocol-Version";

/// TCP connect timeout used for MCP HTTP clients.
const MCP_HTTP_CONNECT_TIMEOUT_SECONDS: u64 = 10;

/// End-to-end timeout for MCP HTTP requests.
const MCP_HTTP_REQUEST_TIMEOUT_SECONDS: u64 = 60;

/// Idle keep-alive timeout for pooled MCP HTTP connections.
const MCP_HTTP_POOL_IDLE_TIMEOUT_SECONDS: u64 = 90;

/// Per-host idle connection pool size for MCP HTTP clients.
const MCP_HTTP_POOL_MAX_IDLE_PER_HOST: usize = 8;

fn build_mcp_http_client() -> Result<reqwest::Client, String> {
    reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(MCP_HTTP_CONNECT_TIMEOUT_SECONDS))
        .timeout(Duration::from_secs(MCP_HTTP_REQUEST_TIMEOUT_SECONDS))
        .pool_idle_timeout(Duration::from_secs(MCP_HTTP_POOL_IDLE_TIMEOUT_SECONDS))
        .pool_max_idle_per_host(MCP_HTTP_POOL_MAX_IDLE_PER_HOST)
        .build()
        .map_err(|err| err.to_string())
}

fn require_http_base_url(config: &McpServerConfig) -> Result<String, String> {
    config
        .base_url
        .clone()
        .ok_or_else(|| "MCP base_url is required for HTTP transports.".to_string())
}

fn require_stdio_command(config: &McpServerConfig) -> Result<String, String> {
    config
        .command
        .clone()
        .ok_or_else(|| "MCP command is required for stdio transport.".to_string())
}

fn stdio_args(config: &McpServerConfig) -> Vec<String> {
    config.args.clone().unwrap_or_default()
}

fn stdio_env(config: &McpServerConfig) -> Option<HashMap<String, String>> {
    config.env.clone()
}

fn apply_streamable_http_client_post_headers(
    request: reqwest::RequestBuilder,
) -> reqwest::RequestBuilder {
    request
        .header("Content-Type", MCP_JSON_CONTENT_TYPE)
        .header("Accept", MCP_JSON_AND_SSE_ACCEPT)
}

fn apply_streamable_http_protocol_version_header(
    request: reqwest::RequestBuilder,
    protocol_version: Option<&str>,
) -> reqwest::RequestBuilder {
    match protocol_version {
        Some(protocol_version) if !protocol_version.trim().is_empty() => {
            request.header(MCP_PROTOCOL_VERSION_HEADER, protocol_version)
        }
        _ => request,
    }
}

/// Base timeout for stdio request/response round-trips.
const STDIO_REQUEST_TIMEOUT_SECONDS: u64 = 60;

/// Timeout multiplier while server-initiated requests are inflight.
const SAMPLING_TIMEOUT_MULTIPLIER: u64 = 5;

/// Mutable runtime state for one configured MCP server.
///
/// The state combines static config, connection/session data, negotiated
/// capabilities, and metadata caches. Caches are invalidated by
/// [`McpServerState::clear_runtime_state`] and repopulated after successful
/// refresh operations.
#[derive(Clone)]
pub struct CachedToolSchemaValidator {
    pub validator: Option<Arc<JsonSchemaValidator>>,
    pub compile_error: Option<String>,
}

impl CachedToolSchemaValidator {
    fn enabled(validator: JsonSchemaValidator) -> Self {
        Self {
            validator: Some(Arc::new(validator)),
            compile_error: None,
        }
    }

    fn disabled(error: String) -> Self {
        Self {
            validator: None,
            compile_error: Some(error),
        }
    }
}

#[derive(Clone)]
pub struct McpServerState {
    pub config: McpServerConfig,
    pub connected: bool,
    pub last_error: Option<String>,
    pub cached_tools: Option<ListToolsResult>,
    pub cached_tool_validators: HashMap<String, CachedToolSchemaValidator>,
    pub cached_resources: Option<ListResourcesResult>,
    pub cached_resource_templates: Option<ListResourceTemplatesResult>,
    pub cached_prompts: Option<ListPromptsResult>,
    pub session_id: Option<String>,
    pub auth: Option<McpHttpAuth>,
    pub server_details: Option<InitializeResult>,
    pub negotiated_protocol_version: Option<String>,
    pub(crate) http_request_ids: Arc<AtomicI64>,
    /// Stops the listener when the last copy of this state is gone.
    pub(crate) http_listener: Option<Arc<DropGuard>>,
    pub(crate) stale_lists: Arc<StaleLists>,
    /// How often lists were replaced after the server reported a change.
    list_reloads: u64,
    http_client: Option<reqwest::Client>,
    client: Option<Arc<StdioClient>>,
}

impl McpServerState {
    /// Creates a disconnected state with empty capability and metadata caches.
    pub fn new(config: McpServerConfig) -> Self {
        Self {
            config,
            connected: false,
            last_error: None,
            cached_tools: None,
            cached_tool_validators: HashMap::new(),
            cached_resources: None,
            cached_resource_templates: None,
            cached_prompts: None,
            session_id: None,
            auth: None,
            server_details: None,
            negotiated_protocol_version: None,
            http_request_ids: Arc::default(),
            http_listener: None,
            stale_lists: Arc::default(),
            list_reloads: 0,
            http_client: None,
            client: None,
        }
    }

    /// Returns the server-specific allow-list configured for tool filtering.
    pub fn allowed_tools(&self) -> Option<&[String]> {
        self.config.allowed_tools.as_deref()
    }

    /// Keeps the current tools if nothing changed, so that their schemas don't have to
    /// be compiled again and requests stay the same.
    pub fn set_cached_tools(&mut self, list: ListToolsResult) {
        if self.cached_tools.as_ref().is_some_and(|current| {
            current.next_cursor == list.next_cursor
                && serde_json::to_value(&current.tools).ok()
                    == serde_json::to_value(&list.tools).ok()
        }) {
            return;
        }
        self.cached_tool_validators = compile_tool_schema_validators(&list);
        self.cached_tools = Some(list);
    }

    pub fn tool_validator(&self, tool_name: &str) -> Option<&CachedToolSchemaValidator> {
        self.cached_tool_validators
            .get(&tool_name.to_ascii_lowercase())
    }

    pub fn disabled_tool_validation_entries(&self) -> Vec<(&str, &str)> {
        let Some(list) = self.cached_tools.as_ref() else {
            return Vec::new();
        };

        list.tools
            .iter()
            .filter_map(|tool| {
                let state = self.tool_validator(&tool.name)?;
                state
                    .compile_error
                    .as_deref()
                    .map(|error| (tool.name.as_str(), error))
            })
            .collect()
    }

    fn take_lists(&mut self, from: &mut Self, lists: &BTreeSet<McpList>) {
        for list in lists {
            match list {
                McpList::Tools => {
                    self.cached_tools = from.cached_tools.take();
                    self.cached_tool_validators = std::mem::take(&mut from.cached_tool_validators);
                }
                McpList::Resources => {
                    self.cached_resources = from.cached_resources.take();
                    self.cached_resource_templates = from.cached_resource_templates.take();
                }
                McpList::Prompts => self.cached_prompts = from.cached_prompts.take(),
            }
        }
    }

    fn server_capabilities(&self) -> Option<&ServerCapabilities> {
        self.server_details
            .as_ref()
            .map(|details| &details.capabilities)
    }

    fn supports_tools(&self) -> bool {
        self.server_capabilities()
            .map(|caps| caps.tools.is_some())
            .unwrap_or(true)
    }

    fn supports_resources(&self) -> bool {
        self.server_capabilities()
            .map(|caps| caps.resources.is_some())
            .unwrap_or(true)
    }

    fn supports_prompts(&self) -> bool {
        self.server_capabilities()
            .map(|caps| caps.prompts.is_some())
            .unwrap_or(true)
    }

    /// Clears all runtime-only fields while preserving persisted configuration.
    ///
    /// This is used before reconnecting to force a fresh initialize handshake,
    /// invalidate stale metadata, and drop any cached auth/session headers.
    pub fn clear_runtime_state(&mut self) {
        self.connected = false;
        self.last_error = None;
        self.cached_tools = None;
        self.cached_tool_validators.clear();
        self.cached_resources = None;
        self.cached_resource_templates = None;
        self.cached_prompts = None;
        self.session_id = None;
        self.auth = None;
        self.server_details = None;
        self.negotiated_protocol_version = None;
        self.http_request_ids = Arc::default();
        self.http_listener = None;
        self.stale_lists = Arc::default();
        self.list_reloads = 0;
        self.http_client = None;
        self.client = None;
    }
}

/// Registry/orchestrator that owns all configured MCP server states.
#[derive(Default, Clone)]
///
/// Use this type to:
/// - connect all enabled servers,
/// - refresh capability-dependent metadata caches,
/// - dispatch operations over stdio or streamable HTTP,
/// - keep per-server lifecycle state consistent across reconnects.
///
/// Transport selection follows each server config:
/// - **stdio** is preferred when running a local MCP binary or script where
///   process env and direct stdin/stdout IPC are available.
/// - **streamable-http** is preferred for remote hosted MCP endpoints where
///   bearer tokens and custom headers must be attached to HTTP requests.
pub struct McpClientManager {
    /// Sorted by id, so that requests list tools and resources in the same order
    /// every time and the provider can reuse its prompt cache.
    servers: BTreeMap<String, McpServerState>,
    event_tx: Option<mpsc::UnboundedSender<McpServerEvent>>,
}

macro_rules! paginate_tools_list_with {
    ($fetch_fn:path, ($($arg:expr),*)) => {{
        match $fetch_fn($($arg),*, None).await {
            Ok(Some(mut list)) => {
                let meta = list.meta.take();
                let mut tools = std::mem::take(&mut list.tools);
                let mut next_cursor = list.next_cursor.take();
                let mut error: Option<String> = None;

                if tools.len() >= MCP_MAX_TOOL_LIST {
                    tools.truncate(MCP_MAX_TOOL_LIST);
                } else {
                    while let Some(cursor) = next_cursor.clone() {
                        match $fetch_fn($($arg),*, Some(cursor)).await {
                            Ok(Some(next_list)) => {
                                tools.extend(next_list.tools);
                                next_cursor = next_list.next_cursor;
                                if tools.len() >= MCP_MAX_TOOL_LIST {
                                    tools.truncate(MCP_MAX_TOOL_LIST);
                                    break;
                                }
                            }
                            Ok(None) => {
                                next_cursor = None;
                                break;
                            }
                            Err(message) => {
                                error = Some(message);
                                break;
                            }
                        }
                    }
                }

                match error {
                    Some(message) => Err(message),
                    None => Ok(Some(ListToolsResult {
                        meta,
                        next_cursor,
                        tools,
                    })),
                }
            }
            Ok(None) => Ok(None),
            Err(message) => Err(message),
        }
    }};
}

impl McpClientManager {
    pub fn set_event_sender(&mut self, sender: mpsc::UnboundedSender<McpServerEvent>) {
        self.event_tx = Some(sender);
    }

    fn ensure_http_client(&mut self, id: &str) -> Result<(), String> {
        let Some(server) = self.server_mut(id) else {
            return Err("Unknown MCP server".to_string());
        };
        if server.http_client.is_none() {
            let client = build_mcp_http_client()
                .map_err(|err| format!("Failed to build HTTP client: {err}"))?;
            server.http_client = Some(client);
        }
        Ok(())
    }

    fn apply_list_fetch<T>(
        server: &mut McpServerState,
        fetch: ListFetch<T>,
        label: &str,
        empty: impl FnOnce() -> T,
        set: impl FnOnce(&mut McpServerState, T),
    ) {
        match fetch {
            ListFetch::Ok(list, session_id) => {
                set(server, list);
                server.last_error = None;
                if let Some(session_id) = session_id {
                    server.session_id = Some(session_id);
                }
            }
            ListFetch::MethodNotFound(session_id) => {
                set(server, empty());
                server.last_error = None;
                if let Some(session_id) = session_id {
                    server.session_id = Some(session_id);
                }
            }
            ListFetch::Err(message) => {
                server.last_error = Some(format!("{label} listing failed: {message}"));
            }
        }
    }

    pub fn from_config(config: &Config) -> Self {
        let servers = config
            .mcp_servers
            .iter()
            .cloned()
            .map(|server| (server.id.to_ascii_lowercase(), McpServerState::new(server)))
            .collect();
        Self {
            servers,
            event_tx: None,
        }
    }

    pub fn servers(&self) -> impl Iterator<Item = &McpServerState> {
        self.servers.values()
    }

    pub fn server(&self, id: &str) -> Option<&McpServerState> {
        self.servers.get(&id.to_ascii_lowercase())
    }

    pub fn server_mut(&mut self, id: &str) -> Option<&mut McpServerState> {
        self.servers.get_mut(&id.to_ascii_lowercase())
    }

    /// Takes over a server that was connected or refreshed on a copy of this
    /// manager. Settings changed since the copy was made are kept, and a server
    /// that has been turned off stays disconnected. Returns whether it was used.
    pub fn adopt(&mut self, refreshed: McpServerState) -> bool {
        let id = refreshed.config.id.to_ascii_lowercase();
        let Some(current) = self.servers.get_mut(&id) else {
            return false;
        };
        if !current.config.is_enabled() {
            return false;
        }
        let mut refreshed = McpServerState {
            config: current.config.clone(),
            ..refreshed
        };
        if Arc::ptr_eq(&current.stale_lists, &refreshed.stale_lists)
            && current.list_reloads > refreshed.list_reloads
        {
            refreshed.take_lists(current, &McpList::ALL.into());
            refreshed.list_reloads = current.list_reloads;
        }
        *current = refreshed;
        true
    }

    /// Takes over the lists that were loaded again on a copy of this manager, unless
    /// the connection has been replaced since.
    pub(crate) fn adopt_lists(&mut self, mut reloaded: McpServerState, lists: &BTreeSet<McpList>) {
        let Some(current) = self.server_mut(&reloaded.config.id) else {
            return;
        };
        if !Arc::ptr_eq(&current.stale_lists, &reloaded.stale_lists) {
            return;
        }
        current.take_lists(&mut reloaded, lists);
        current.list_reloads += 1;
        current.last_error = reloaded.last_error;
        if reloaded.session_id.is_some() {
            current.session_id = reloaded.session_id;
        }
    }

    /// A manager with a copy of only this server, to work on in the background.
    pub(crate) fn copy_with_server(&self, id: &str) -> Option<Self> {
        let server = self.server(id)?.clone();
        Some(Self {
            servers: BTreeMap::from([(id.to_ascii_lowercase(), server)]),
            event_tx: self.event_tx.clone(),
        })
    }

    fn event_sink(&self, server: &McpServerState) -> McpEventSink {
        McpEventSink {
            server_id: server.config.id.clone(),
            stale_lists: server.stale_lists.clone(),
            event_tx: self.event_tx.clone(),
        }
    }

    pub async fn connect_all(&mut self, token_store: &McpTokenStore) {
        let event_tx = self.event_tx.clone();
        let enabled_server_configs: Vec<McpServerConfig> = self
            .servers
            .values()
            .filter(|server| server.config.is_enabled())
            .map(|server| server.config.clone())
            .collect();

        let connected_states: Vec<McpServerState> = stream::iter(enabled_server_configs)
            .map(|server_config| {
                let event_tx = event_tx.clone();
                async move {
                    let server_id = server_config.id.clone();
                    let mut manager = McpClientManager::from_config(&Config {
                        mcp_servers: vec![server_config],
                        ..Config::default()
                    });
                    if let Some(tx) = event_tx {
                        manager.set_event_sender(tx);
                    }
                    manager.connect_server(&server_id, token_store).await;
                    manager.server(&server_id).cloned()
                }
            })
            .buffer_unordered(MCP_STARTUP_CONCURRENCY_LIMIT)
            .collect::<Vec<_>>()
            .await
            .into_iter()
            .flatten()
            .collect();

        for server_state in connected_states {
            self.servers
                .insert(server_state.config.id.to_ascii_lowercase(), server_state);
        }
    }

    pub async fn refresh_server_metadata_concurrently(&mut self, id: &str) {
        let Some(server) = self.server(id).cloned() else {
            return;
        };

        #[derive(Clone, Copy)]
        enum RefreshOperation {
            Tools,
            Prompts,
            Resources,
            ResourceTemplates,
        }

        let server_id = server.config.id.clone();
        let event_tx = self.event_tx.clone();

        let operation_results: Vec<McpServerState> = stream::iter([
            RefreshOperation::Tools,
            RefreshOperation::Prompts,
            RefreshOperation::Resources,
            RefreshOperation::ResourceTemplates,
        ])
        .map(|operation| {
            let mut manager = Self {
                servers: BTreeMap::from([(server_id.to_ascii_lowercase(), server.clone())]),
                event_tx: event_tx.clone(),
            };
            let server_id = server_id.clone();
            async move {
                match operation {
                    RefreshOperation::Tools => manager.refresh_tools(&server_id).await,
                    RefreshOperation::Prompts => manager.refresh_prompts(&server_id).await,
                    RefreshOperation::Resources => manager.refresh_resources(&server_id).await,
                    RefreshOperation::ResourceTemplates => {
                        manager.refresh_resource_templates(&server_id).await
                    }
                }
                manager.server(&server_id).cloned()
            }
        })
        .buffer_unordered(4)
        .collect::<Vec<_>>()
        .await
        .into_iter()
        .flatten()
        .collect();

        if let Some(target) = self.server_mut(id) {
            for result in operation_results {
                if let Some(cached_tools) = result.cached_tools {
                    target.set_cached_tools(cached_tools);
                }
                if let Some(cached_prompts) = result.cached_prompts {
                    target.cached_prompts = Some(cached_prompts);
                }
                if let Some(cached_resources) = result.cached_resources {
                    target.cached_resources = Some(cached_resources);
                }
                if let Some(cached_resource_templates) = result.cached_resource_templates {
                    target.cached_resource_templates = Some(cached_resource_templates);
                }
                if result.last_error.is_some() {
                    target.last_error = result.last_error;
                }
                if result.session_id.is_some() {
                    target.session_id = result.session_id;
                }
            }
        }
    }

    pub async fn connect_server(&mut self, id: &str, token_store: &McpTokenStore) {
        let http_auth = match self.server(id) {
            None => return,
            Some(server) => {
                let is_http = matches!(
                    McpTransportKind::from_config(&server.config),
                    Ok(McpTransportKind::StreamableHttp)
                );
                (is_http && server.config.is_enabled()).then(|| {
                    let new = || McpHttpAuth::new(&server.config.id, *token_store);
                    server.auth.clone().unwrap_or_else(new)
                })
            }
        };
        let refresh_error = match &http_auth {
            Some(auth) => auth.refresh_if_needed().await.err(),
            None => None,
        };

        let (config, transport_kind, oauth_refresh_warning) = {
            let Some(server) = self.server_mut(id) else {
                return;
            };

            if !server.config.is_enabled() {
                server.connected = false;
                server.http_client = None;
                server.client = None;
                return;
            }

            let transport_kind = match McpTransportKind::from_config(&server.config) {
                Ok(kind) => kind,
                Err(err) => {
                    server.last_error = Some(err);
                    server.connected = false;
                    server.http_client = None;
                    server.client = None;
                    return;
                }
            };

            let oauth_refresh_warning = refresh_error.map(|err| {
                format!(
                    "OAuth refresh failed for {}: {}. Re-authenticate with `chabeau mcp oauth add {}`.",
                    server.config.display_name, err, server.config.id
                )
            });

            if server.connected {
                match transport_kind {
                    McpTransportKind::Stdio if server.client.is_some() => return,
                    McpTransportKind::StreamableHttp if server.http_client.is_some() => {
                        let loaded = http_auth.map_or(Ok(()), |auth| auth.load_token());
                        server.last_error = oauth_refresh_warning.or(loaded.err());
                        return;
                    }
                    _ => {}
                }
            }

            server.auth = match transport_kind {
                McpTransportKind::StreamableHttp => {
                    if let Err(err) = require_http_base_url(&server.config) {
                        server.last_error = Some(err);
                        server.connected = false;
                        server.http_client = None;
                        server.client = None;
                        return;
                    }

                    let http_client = match server.http_client.clone() {
                        Some(client) => client,
                        None => match build_mcp_http_client() {
                            Ok(client) => client,
                            Err(err) => {
                                server.last_error =
                                    Some(format!("Failed to build HTTP client: {err}"));
                                server.connected = false;
                                server.http_client = None;
                                server.client = None;
                                return;
                            }
                        },
                    };

                    if let Some(Err(err)) = http_auth.as_ref().map(McpHttpAuth::load_token) {
                        server.last_error = Some(err);
                        server.connected = false;
                        server.http_client = None;
                        server.client = None;
                        return;
                    }

                    server.http_client = Some(http_client);
                    http_auth
                }
                McpTransportKind::Stdio => {
                    if let Err(err) = require_stdio_command(&server.config) {
                        server.last_error = Some(err);
                        server.connected = false;
                        server.http_client = None;
                        server.client = None;
                        return;
                    }
                    server.http_client = None;
                    None
                }
            };

            (server.config.clone(), transport_kind, oauth_refresh_warning)
        };

        match transport_kind {
            McpTransportKind::StreamableHttp => {
                match self.ensure_streamable_http_session(id).await {
                    Ok(()) => {
                        if let Some(server) = self.server_mut(id) {
                            server.connected = true;
                            server.last_error = oauth_refresh_warning.clone();
                        }
                        self.start_http_listener(id);
                    }
                    Err(err) => {
                        if let Some(server) = self.server_mut(id) {
                            server.connected = false;
                            server.last_error = Some(match oauth_refresh_warning.clone() {
                                Some(refresh_warning) => {
                                    format!("{refresh_warning} Connection failed: {err}")
                                }
                                None => err,
                            });
                        }
                    }
                }
            }
            McpTransportKind::Stdio => {
                let Some(events) = self.server(id).map(|server| self.event_sink(server)) else {
                    return;
                };
                let client = match StdioClient::connect(&config, events).await {
                    Ok(client) => client,
                    Err(err) => {
                        if let Some(server) = self.server_mut(id) {
                            server.last_error = Some(err);
                            server.connected = false;
                            server.client = None;
                        }
                        return;
                    }
                };

                let client_details = client_details_for(&config);
                match client.initialize(client_details).await {
                    Ok(details) => {
                        if let Some(server) = self.server_mut(id) {
                            server.negotiated_protocol_version =
                                Some(details.protocol_version.clone());
                            server.server_details = Some(details);
                        }
                    }
                    Err(err) => {
                        if let Some(server) = self.server_mut(id) {
                            server.last_error = Some(err);
                            server.connected = false;
                            server.client = None;
                        }
                        return;
                    }
                }

                if let Some(server) = self.server_mut(id) {
                    server.connected = true;
                    server.client = Some(client.clone());
                    server.last_error = None;
                }
            }
        }
    }

    fn start_http_listener(&mut self, id: &str) {
        let Some(server) = self.server(id) else {
            return;
        };
        if self.event_tx.is_none() || server.http_listener.is_some() {
            return;
        }
        let (Some(client), Some(base_url)) =
            (server.http_client.clone(), server.config.base_url.clone())
        else {
            return;
        };
        let listener = transport_http::StreamableHttpListenerConfig {
            base_url,
            auth: server.auth.clone(),
            custom_headers: server.config.headers.clone(),
            session_id: server.session_id.clone(),
            protocol_version: protocol::effective_protocol_version(
                &server.config,
                server.negotiated_protocol_version.as_deref(),
            ),
            events: self.event_sink(server),
        };
        let guard = transport_http::spawn_streamable_http_listener(client, listener);
        if let Some(server) = self.server_mut(id) {
            server.http_listener = Some(Arc::new(guard));
        }
    }

    /// Loads only some of the lists. Those that can't be loaded stay as they are.
    pub(crate) async fn refresh_lists(&mut self, id: &str, lists: &BTreeSet<McpList>) {
        let mut errors = Vec::new();
        for list in lists {
            match list {
                McpList::Tools => self.refresh_tools(id).await,
                McpList::Resources => {
                    self.refresh_resources(id).await;
                    errors.extend(self.server_mut(id).and_then(|s| s.last_error.take()));
                    self.refresh_resource_templates(id).await;
                }
                McpList::Prompts => self.refresh_prompts(id).await,
            }
            errors.extend(self.server_mut(id).and_then(|s| s.last_error.take()));
        }
        if let Some(server) = self.server_mut(id) {
            server.last_error = errors.into_iter().next();
        }
    }

    pub async fn refresh_tools(&mut self, id: &str) {
        let fetch = self.fetch_tools_listing(id).await;
        self.refresh_listing(
            id,
            |server| server.supports_tools(),
            "Tools",
            empty_list_tools,
            |server, list| server.set_cached_tools(list),
            fetch,
        )
        .await;
    }

    pub async fn refresh_resources(&mut self, id: &str) {
        let fetch = self.fetch_resources_listing(id).await;
        self.refresh_listing(
            id,
            |server| server.supports_resources(),
            "Resources",
            empty_list_resources,
            |server, list| server.cached_resources = Some(list),
            fetch,
        )
        .await;
    }

    pub async fn refresh_resource_templates(&mut self, id: &str) {
        let fetch = self.fetch_resource_templates_listing(id).await;
        self.refresh_listing(
            id,
            |server| server.supports_resources(),
            "Resource templates",
            empty_list_resource_templates,
            |server, list| server.cached_resource_templates = Some(list),
            fetch,
        )
        .await;
    }

    pub async fn refresh_prompts(&mut self, id: &str) {
        let fetch = self.fetch_prompts_listing(id).await;
        self.refresh_listing(
            id,
            |server| server.supports_prompts(),
            "Prompts",
            empty_list_prompts,
            |server, list| server.cached_prompts = Some(list),
            fetch,
        )
        .await;
    }

    async fn refresh_listing<T, Supports, Empty, Setter>(
        &mut self,
        id: &str,
        supports: Supports,
        label: &str,
        empty: Empty,
        set: Setter,
        fetch: ListFetch<T>,
    ) where
        Supports: Fn(&McpServerState) -> bool,
        Empty: FnOnce() -> T,
        Setter: FnOnce(&mut McpServerState, T),
    {
        if let Some(server) = self.server(id) {
            if !supports(server) {
                if let Some(server) = self.server_mut(id) {
                    set(server, empty());
                    server.last_error = None;
                }
                return;
            }
        }

        if let Some(server) = self.server_mut(id) {
            Self::apply_list_fetch(server, fetch, label, empty, set);
        }
    }

    async fn fetch_tools_listing(&mut self, id: &str) -> ListFetch<ListToolsResult> {
        if self.uses_http(id) {
            if let Err(err) = self.ensure_streamable_http_session(id).await {
                return ListFetch::Err(err);
            }
            let list = paginate_tools_list_with!(fetch_tools_page_http, (self, id));
            return match list {
                Ok(Some(list)) => ListFetch::Ok(list, None),
                Ok(None) => ListFetch::MethodNotFound(None),
                Err(message) => ListFetch::Err(message),
            };
        }

        let Some(client) = self
            .servers
            .get(&id.to_ascii_lowercase())
            .and_then(|server| server.client.clone())
        else {
            return ListFetch::Err("MCP client not connected.".to_string());
        };

        let list = paginate_tools_list_with!(fetch_tools_page_stdio, (&client));
        match list {
            Ok(Some(list)) => ListFetch::Ok(list, None),
            Ok(None) => ListFetch::MethodNotFound(None),
            Err(message) => ListFetch::Err(message),
        }
    }

    async fn fetch_resources_listing(&mut self, id: &str) -> ListFetch<ListResourcesResult> {
        if self.uses_http(id) {
            if let Err(err) = self.ensure_streamable_http_session(id).await {
                return ListFetch::Err(err);
            }

            let response = self
                .send_streamable_http_request(id, RequestFromClient::ListResourcesRequest(None))
                .await;
            return transport::streamable_http::fetch_list(
                response,
                protocol::parse_list_resources,
            );
        }

        let Some(client) = self
            .servers
            .get(&id.to_ascii_lowercase())
            .and_then(|server| server.client.clone())
        else {
            return ListFetch::Err("MCP client not connected.".to_string());
        };

        transport::stdio::fetch_list(
            client.send_request(RequestFromClient::ListResourcesRequest(None)),
            protocol::parse_list_resources,
        )
        .await
    }

    async fn fetch_resource_templates_listing(
        &mut self,
        id: &str,
    ) -> ListFetch<ListResourceTemplatesResult> {
        if self.uses_http(id) {
            if let Err(err) = self.ensure_streamable_http_session(id).await {
                return ListFetch::Err(err);
            }

            let response = self
                .send_streamable_http_request(
                    id,
                    RequestFromClient::ListResourceTemplatesRequest(None),
                )
                .await;
            return transport::streamable_http::fetch_list(
                response,
                protocol::parse_list_resource_templates,
            );
        }

        let Some(client) = self
            .servers
            .get(&id.to_ascii_lowercase())
            .and_then(|server| server.client.clone())
        else {
            return ListFetch::Err("MCP client not connected.".to_string());
        };

        transport::stdio::fetch_list(
            client.send_request(RequestFromClient::ListResourceTemplatesRequest(None)),
            protocol::parse_list_resource_templates,
        )
        .await
    }

    async fn fetch_prompts_listing(&mut self, id: &str) -> ListFetch<ListPromptsResult> {
        if self.uses_http(id) {
            if let Err(err) = self.ensure_streamable_http_session(id).await {
                return ListFetch::Err(err);
            }

            let response = self
                .send_streamable_http_request(id, RequestFromClient::ListPromptsRequest(None))
                .await;
            return transport::streamable_http::fetch_list(response, protocol::parse_list_prompts);
        }

        let Some(client) = self
            .servers
            .get(&id.to_ascii_lowercase())
            .and_then(|server| server.client.clone())
        else {
            return ListFetch::Err("MCP client not connected.".to_string());
        };

        transport::stdio::fetch_list(
            client.send_request(RequestFromClient::ListPromptsRequest(None)),
            protocol::parse_list_prompts,
        )
        .await
    }

    fn uses_http(&self, id: &str) -> bool {
        self.server(id).is_some_and(|server| {
            matches!(
                McpTransportKind::from_config(&server.config),
                Ok(McpTransportKind::StreamableHttp)
            )
        })
    }

    async fn ensure_streamable_http_session(&mut self, id: &str) -> Result<(), String> {
        self.ensure_http_client(id)?;

        let Some(mut context) = self.tool_call_context(id) else {
            return Err("Unknown MCP server".to_string());
        };

        transport_http::ensure_session_context(&mut context).await?;
        self.update_tool_call_session(id, context.session_id.clone(), None);
        if let Some(server) = self.server_mut(id) {
            server.negotiated_protocol_version = context.negotiated_protocol_version.clone();
        }
        Ok(())
    }

    async fn send_streamable_http_request(
        &mut self,
        id: &str,
        request: RequestFromClient,
    ) -> Result<ServerMessage, String> {
        self.ensure_http_client(id)?;

        let Some(mut context) = self.tool_call_context(id) else {
            return Err("Unknown MCP server".to_string());
        };

        let response = transport_http::send_request_with_context(&mut context, request).await?;
        self.update_tool_call_session(id, context.session_id.clone(), None);
        if let Some(server) = self.server_mut(id) {
            server.negotiated_protocol_version = context.negotiated_protocol_version.clone();
        }
        Ok(response)
    }
}

#[derive(Clone)]
pub struct McpToolCallContext {
    pub(crate) server_id: String,
    config: McpServerConfig,
    transport_kind: McpTransportKind,
    auth: Option<McpHttpAuth>,
    pub(crate) session_id: Option<String>,
    http_client: Option<reqwest::Client>,
    client: Option<Arc<StdioClient>>,
    http_request_ids: Arc<AtomicI64>,
    events: McpEventSink,
    negotiated_protocol_version: Option<String>,
}

pub struct McpPromptContext {
    pub(crate) server_id: String,
    config: McpServerConfig,
    transport_kind: McpTransportKind,
    auth: Option<McpHttpAuth>,
    pub(crate) session_id: Option<String>,
    http_client: Option<reqwest::Client>,
    client: Option<Arc<StdioClient>>,
    http_request_ids: Arc<AtomicI64>,
    events: McpEventSink,
    negotiated_protocol_version: Option<String>,
}

#[derive(Clone)]
pub struct McpServerRequestContext {
    pub(crate) server_id: String,
    config: McpServerConfig,
    transport_kind: McpTransportKind,
    auth: Option<McpHttpAuth>,
    pub(crate) session_id: Option<String>,
    http_client: Option<reqwest::Client>,
    client: Option<Arc<StdioClient>>,
    negotiated_protocol_version: Option<String>,
}

impl McpToolCallContext {
    /// Waits until the tools are loaded again if the server reported a change.
    pub(crate) async fn wait_for_tools(&self) {
        self.events.stale_lists.wait_for_tools().await;
    }
}

impl StreamableHttpContext for McpToolCallContext {
    fn config(&self) -> &McpServerConfig {
        &self.config
    }

    fn auth(&self) -> Option<&McpHttpAuth> {
        self.auth.as_ref()
    }

    fn session_id(&self) -> Option<&String> {
        self.session_id.as_ref()
    }

    fn http_client(&self) -> Option<&reqwest::Client> {
        self.http_client.as_ref()
    }

    fn set_session_id(&mut self, session_id: Option<String>) {
        self.session_id = session_id;
    }

    fn next_request_id(&self) -> i64 {
        self.http_request_ids.fetch_add(1, Ordering::Relaxed)
    }

    fn events(&self) -> Option<&McpEventSink> {
        Some(&self.events)
    }

    fn negotiated_protocol_version(&self) -> Option<&str> {
        self.negotiated_protocol_version.as_deref()
    }

    fn set_negotiated_protocol_version(&mut self, protocol_version: Option<String>) {
        self.negotiated_protocol_version = protocol_version;
    }
}

impl StreamableHttpContext for McpPromptContext {
    fn config(&self) -> &McpServerConfig {
        &self.config
    }

    fn auth(&self) -> Option<&McpHttpAuth> {
        self.auth.as_ref()
    }

    fn session_id(&self) -> Option<&String> {
        self.session_id.as_ref()
    }

    fn http_client(&self) -> Option<&reqwest::Client> {
        self.http_client.as_ref()
    }

    fn set_session_id(&mut self, session_id: Option<String>) {
        self.session_id = session_id;
    }

    fn next_request_id(&self) -> i64 {
        self.http_request_ids.fetch_add(1, Ordering::Relaxed)
    }

    fn events(&self) -> Option<&McpEventSink> {
        Some(&self.events)
    }

    fn negotiated_protocol_version(&self) -> Option<&str> {
        self.negotiated_protocol_version.as_deref()
    }

    fn set_negotiated_protocol_version(&mut self, protocol_version: Option<String>) {
        self.negotiated_protocol_version = protocol_version;
    }
}

impl StreamableHttpContext for McpServerRequestContext {
    fn config(&self) -> &McpServerConfig {
        &self.config
    }

    fn auth(&self) -> Option<&McpHttpAuth> {
        self.auth.as_ref()
    }

    fn session_id(&self) -> Option<&String> {
        self.session_id.as_ref()
    }

    fn http_client(&self) -> Option<&reqwest::Client> {
        self.http_client.as_ref()
    }

    fn set_session_id(&mut self, session_id: Option<String>) {
        self.session_id = session_id;
    }

    fn next_request_id(&self) -> i64 {
        0
    }

    fn events(&self) -> Option<&McpEventSink> {
        None
    }

    fn negotiated_protocol_version(&self) -> Option<&str> {
        self.negotiated_protocol_version.as_deref()
    }

    fn set_negotiated_protocol_version(&mut self, protocol_version: Option<String>) {
        self.negotiated_protocol_version = protocol_version;
    }
}

impl McpClientManager {
    pub fn tool_call_context(&self, id: &str) -> Option<McpToolCallContext> {
        let server = self.server(id)?;
        if !server.config.is_enabled() {
            return None;
        }
        let transport_kind = McpTransportKind::from_config(&server.config).ok()?;
        Some(McpToolCallContext {
            server_id: server.config.id.clone(),
            config: server.config.clone(),
            transport_kind,
            auth: server.auth.clone(),
            session_id: server.session_id.clone(),
            http_client: server.http_client.clone(),
            client: server.client.clone(),
            http_request_ids: server.http_request_ids.clone(),
            events: self.event_sink(server),
            negotiated_protocol_version: server.negotiated_protocol_version.clone(),
        })
    }

    pub fn prompt_call_context(&self, id: &str) -> Option<McpPromptContext> {
        let server = self.server(id)?;
        if !server.config.is_enabled() {
            return None;
        }
        let transport_kind = McpTransportKind::from_config(&server.config).ok()?;
        Some(McpPromptContext {
            server_id: server.config.id.clone(),
            config: server.config.clone(),
            transport_kind,
            auth: server.auth.clone(),
            session_id: server.session_id.clone(),
            http_client: server.http_client.clone(),
            client: server.client.clone(),
            http_request_ids: server.http_request_ids.clone(),
            events: self.event_sink(server),
            negotiated_protocol_version: server.negotiated_protocol_version.clone(),
        })
    }

    pub fn server_request_context(&self, id: &str) -> Option<McpServerRequestContext> {
        let server = self.server(id)?;
        if !server.config.is_enabled() {
            return None;
        }
        let transport_kind = McpTransportKind::from_config(&server.config).ok()?;
        Some(McpServerRequestContext {
            server_id: server.config.id.clone(),
            config: server.config.clone(),
            transport_kind,
            auth: server.auth.clone(),
            session_id: server.session_id.clone(),
            http_client: server.http_client.clone(),
            client: server.client.clone(),
            negotiated_protocol_version: server.negotiated_protocol_version.clone(),
        })
    }

    pub fn update_tool_call_session(
        &mut self,
        id: &str,
        session_id: Option<String>,
        last_error: Option<String>,
    ) {
        if let Some(server) = self.server_mut(id) {
            if let Some(session_id) = session_id {
                server.session_id = Some(session_id);
            }
            server.last_error = last_error;
        }
    }

    pub fn update_prompt_session(
        &mut self,
        id: &str,
        session_id: Option<String>,
        last_error: Option<String>,
    ) {
        if let Some(server) = self.server_mut(id) {
            if let Some(session_id) = session_id {
                server.session_id = Some(session_id);
            }
            server.last_error = last_error;
        }
    }

    pub fn update_server_request_session(
        &mut self,
        id: &str,
        session_id: Option<String>,
        last_error: Option<String>,
    ) {
        if let Some(server) = self.server_mut(id) {
            if let Some(session_id) = session_id {
                server.session_id = Some(session_id);
            }
            server.last_error = last_error;
        }
    }
}

fn client_details_for(config: &McpServerConfig) -> InitializeRequestParams {
    let protocol_version = protocol::requested_protocol_version(config);
    let capabilities = ClientCapabilities {
        sampling: Some(ClientSampling::default()),
        ..ClientCapabilities::default()
    };
    InitializeRequestParams {
        capabilities,
        client_info: Implementation {
            name: "chabeau".to_string(),
            version: env!("CARGO_PKG_VERSION").to_string(),
            title: Some("Chabeau MCP Client".to_string()),
            description: Some("Chabeau MCP client runtime".to_string()),
            icons: Vec::new(),
            website_url: Some("https://github.com/permacommons/chabeau".to_string()),
        },
        meta: None,
        protocol_version,
    }
}

fn paginated_params(cursor: Option<String>) -> Option<PaginatedRequestParams> {
    cursor.map(|cursor| PaginatedRequestParams {
        cursor: Some(cursor),
        meta: None,
    })
}

async fn fetch_tools_page_stdio(
    client: &Arc<StdioClient>,
    cursor: Option<String>,
) -> Result<Option<ListToolsResult>, String> {
    let params = paginated_params(cursor);
    let response = client
        .send_request(RequestFromClient::ListToolsRequest(params))
        .await;
    match response {
        Ok(message) if transport::is_method_not_found(&message) => Ok(None),
        Ok(message) => protocol::parse_list_tools(message)
            .map(Some)
            .map_err(|err| err.to_string()),
        Err(err) => Err(err),
    }
}

async fn fetch_tools_page_http(
    manager: &mut McpClientManager,
    id: &str,
    cursor: Option<String>,
) -> Result<Option<ListToolsResult>, String> {
    let params = paginated_params(cursor);
    let response = manager
        .send_streamable_http_request(id, RequestFromClient::ListToolsRequest(params))
        .await;
    let fetch = transport::streamable_http::fetch_list(response, protocol::parse_list_tools);
    match fetch {
        ListFetch::Ok(list, _) => Ok(Some(list)),
        ListFetch::MethodNotFound(_) => Ok(None),
        ListFetch::Err(message) => Err(message),
    }
}

fn empty_list_tools() -> ListToolsResult {
    ListToolsResult {
        meta: None,
        next_cursor: None,
        tools: Vec::new(),
    }
}

fn compile_tool_schema_validators(
    list: &ListToolsResult,
) -> HashMap<String, CachedToolSchemaValidator> {
    list.tools
        .iter()
        .map(|tool| {
            let state = match serde_json::to_value(&tool.input_schema) {
                Ok(schema) => match build_tool_schema_validator(&schema) {
                    Ok(validator) => CachedToolSchemaValidator::enabled(validator),
                    Err(err) => CachedToolSchemaValidator::disabled(err),
                },
                Err(err) => CachedToolSchemaValidator::disabled(err.to_string()),
            };
            (tool.name.to_ascii_lowercase(), state)
        })
        .collect()
}

pub fn build_tool_schema_validator(schema: &Value) -> Result<JsonSchemaValidator, String> {
    jsonschema::options()
        .should_validate_formats(true)
        .build(schema)
        .map_err(|err| err.to_string())
}

fn empty_list_resources() -> ListResourcesResult {
    ListResourcesResult {
        meta: None,
        next_cursor: None,
        resources: Vec::new(),
    }
}

fn empty_list_resource_templates() -> ListResourceTemplatesResult {
    ListResourceTemplatesResult {
        meta: None,
        next_cursor: None,
        resource_templates: Vec::new(),
    }
}

fn empty_list_prompts() -> ListPromptsResult {
    ListPromptsResult {
        meta: None,
        next_cursor: None,
        prompts: Vec::new(),
    }
}

fn format_unexpected_server_message(message: &ServerMessage) -> String {
    format!("Unexpected MCP server message: {message:?}")
}

fn format_rpc_error(error: &RpcError) -> String {
    let mut output = format!("MCP error {}: {}", error.code, error.message);
    if let Some(data) = &error.data {
        let details = data
            .get("details")
            .and_then(|value| value.as_str())
            .map(|value| value.to_string())
            .or_else(|| data.as_str().map(|value| value.to_string()))
            .or_else(|| serde_json::to_string_pretty(data).ok());

        if let Some(details) = details {
            if !details.is_empty() {
                output.push('\n');
                output.push_str(&details);
            }
        }
    }
    output
}

#[cfg(test)]
mod tests;

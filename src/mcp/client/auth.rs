//! Access tokens of streamable HTTP servers.

use crate::core::mcp_auth::McpTokenStore;
use crate::core::oauth::{refresh_oauth_grant, refresh_oauth_grant_if_needed};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, PoisonError, RwLock};
use tokio::sync::Mutex;

/// The access token of a server. Copies of the server's state and pending
/// requests share it, so that all of them use a renewed token.
#[derive(Clone)]
pub struct McpHttpAuth(Arc<SharedAuth>);

struct SharedAuth {
    server_id: String,
    token_store: McpTokenStore,
    token: RwLock<Option<String>>,
    /// What the server asked for when it last refused something.
    missing_scope: RwLock<Option<String>>,
    /// Whether the server refused the last request for lack of a valid token.
    needs_sign_in: AtomicBool,
    /// Held during a renewal, since refresh tokens may only work once.
    renewal: Mutex<()>,
}

impl McpHttpAuth {
    pub(crate) fn new(server_id: &str, token_store: McpTokenStore) -> Self {
        Self(Arc::new(SharedAuth {
            server_id: server_id.to_string(),
            token_store,
            token: RwLock::new(None),
            missing_scope: RwLock::new(None),
            needs_sign_in: AtomicBool::new(false),
            renewal: Mutex::new(()),
        }))
    }

    pub(crate) fn token(&self) -> Option<String> {
        let token = self.0.token.read();
        token.unwrap_or_else(PoisonError::into_inner).clone()
    }

    fn set_token(&self, token: Option<String>) {
        let mut current = self.0.token.write().unwrap_or_else(PoisonError::into_inner);
        *current = token;
    }

    /// The permissions to ask for in the next sign-in.
    pub fn missing_scope(&self) -> Option<String> {
        let scope = self.0.missing_scope.read();
        scope.unwrap_or_else(PoisonError::into_inner).clone()
    }

    pub(crate) fn set_missing_scope(&self, scope: Option<String>) {
        let current = self.0.missing_scope.write();
        *current.unwrap_or_else(PoisonError::into_inner) = scope;
    }

    pub fn needs_sign_in(&self) -> bool {
        self.0.needs_sign_in.load(Ordering::Relaxed)
    }

    pub(crate) fn set_needs_sign_in(&self, needs_sign_in: bool) {
        self.0.needs_sign_in.store(needs_sign_in, Ordering::Relaxed);
    }

    /// Reads the stored token, which another process may have changed.
    pub(crate) fn load_token(&self) -> Result<(), String> {
        let stored = self.0.token_store.get_token(&self.0.server_id);
        self.set_token(stored.map_err(|err| format!("Token lookup failed: {err}"))?);
        Ok(())
    }

    /// Refreshes the stored OAuth grant if it is about to expire.
    pub(crate) async fn refresh_if_needed(&self) -> Result<(), String> {
        let _renewal = self.0.renewal.lock().await;
        refresh_oauth_grant_if_needed(&self.0.server_id, &self.0.token_store)
            .await
            .map_err(|err| err.to_string())
    }

    /// Finds a token that was stored since, such as one with more permissions.
    pub(crate) fn newer_token(&self, current: Option<&str>) -> Option<String> {
        let stored = self.0.token_store.get_token(&self.0.server_id).ok()??;
        if Some(stored.as_str()) == current {
            return None;
        }
        self.set_token(Some(stored.clone()));
        Some(stored)
    }

    /// Finds a replacement for a token that the server rejected. Returns `None` if
    /// there is no other token and no way to get one.
    pub(crate) async fn renew(&self, rejected: Option<String>) -> Result<Option<String>, String> {
        let auth = self.clone();
        // Runs to the end even if the request is cancelled. Otherwise, a refresh
        // token could be used up without its replacement being stored.
        let renewal = tokio::spawn(async move { auth.renew_token(rejected).await });
        renewal.await.map_err(|err| err.to_string())?
    }

    async fn renew_token(&self, rejected: Option<String>) -> Result<Option<String>, String> {
        let _renewal = self.0.renewal.lock().await;
        if self.token() != rejected {
            return Ok(self.token());
        }
        self.load_token()?;
        if self.token().is_some() && self.token() != rejected {
            return Ok(self.token());
        }
        let renewed = refresh_oauth_grant(&self.0.server_id, &self.0.token_store)
            .await
            .map_err(|err| err.to_string())?;
        if renewed.is_some() {
            self.set_token(renewed.clone());
        }
        Ok(renewed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::config::data::{Config, McpServerConfig};
    use crate::core::mcp_auth::McpOAuthGrant;
    use crate::core::tool_call::ToolCallRequest;
    use crate::mcp::client::{execute_tool_call, McpClientManager};
    use serde_json::{json, Value};
    use std::sync::Mutex as StdMutex;
    use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
    use tokio::net::{TcpListener, TcpStream};

    /// Accepts one access token and one refresh token at a time.
    #[derive(Default)]
    struct TokenServer {
        access: StdMutex<String>,
        refresh: StdMutex<String>,
        /// Only accepts the token `wide`, and asks for this scope otherwise.
        required_scope: StdMutex<Option<&'static str>>,
        /// The JSON-RPC methods and refreshes that were asked for, with the status.
        log: StdMutex<Vec<String>>,
    }

    impl TokenServer {
        fn answer(&self, authorization: &str, body: &str) -> (u16, Value) {
            if let Some(sent) = body
                .split('&')
                .find_map(|f| f.strip_prefix("refresh_token="))
            {
                let mut refresh = self.refresh.lock().unwrap();
                if *refresh != sent {
                    return (400, json!({"error": "invalid_grant"}));
                }
                *refresh = format!("{sent}_");
                let mut access = self.access.lock().unwrap();
                access.push('_');
                return (
                    200,
                    json!({"access_token": *access, "refresh_token": *refresh, "expires_in": 3600}),
                );
            }
            let is_wide = authorization == "Bearer wide";
            if !is_wide && self.required_scope.lock().unwrap().is_some() {
                return (403, json!({}));
            }
            if !is_wide && authorization != format!("Bearer {}", self.access.lock().unwrap()) {
                return (401, json!({}));
            }
            let message: Value = serde_json::from_str(body).unwrap();
            let result = match message["method"].as_str().unwrap() {
                "initialize" => json!({
                    "protocolVersion": "2025-11-25",
                    "capabilities": {},
                    "serverInfo": {"name": "mock", "version": "1"},
                }),
                _ => json!({"content": [{"type": "text", "text": "pong"}]}),
            };
            let id = &message["id"];
            (200, json!({"jsonrpc": "2.0", "id": id, "result": result}))
        }

        async fn handle(&self, stream: TcpStream) {
            let mut stream = BufReader::new(stream);
            let (mut length, mut authorization) = (0, String::new());
            loop {
                let mut line = String::new();
                stream.read_line(&mut line).await.unwrap();
                let Some((name, value)) = line.trim().split_once(':') else {
                    if line.trim().is_empty() {
                        break;
                    }
                    continue;
                };
                match name.to_ascii_lowercase().as_str() {
                    "content-length" => length = value.trim().parse().unwrap(),
                    "authorization" => authorization = value.trim().to_string(),
                    _ => {}
                }
            }
            let mut body = vec![0; length];
            stream.read_exact(&mut body).await.unwrap();
            let body = String::from_utf8(body).unwrap();
            let (status, answer) = self.answer(&authorization, &body);
            let method = serde_json::from_str::<Value>(&body).map_or("refresh".into(), |body| {
                body["method"].as_str().unwrap().to_string()
            });
            self.log.lock().unwrap().push(format!("{method} {status}"));
            let answer = answer.to_string();
            let scope = self.required_scope.lock().unwrap().unwrap_or_default();
            let reply = format!(
                "HTTP/1.1 {status} Status\r\nWWW-Authenticate: Bearer error=\"insufficient_scope\", scope=\"{scope}\"\r\nContent-Type: application/json\r\nmcp-session-id: s\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{answer}",
                answer.len()
            );
            stream.write_all(reply.as_bytes()).await.unwrap();
        }

        fn take_log(&self) -> Vec<String> {
            std::mem::take(&mut *self.log.lock().unwrap())
        }

        fn expire_token(&self) {
            self.access.lock().unwrap().push('!');
        }
    }

    /// A connected manager, for a server that accepts `access` and `refresh`.
    async fn connect(
        expires_at_epoch_s: Option<i64>,
    ) -> (Arc<TokenServer>, McpClientManager, McpTokenStore) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base_url = format!("http://{}", listener.local_addr().unwrap());
        let server = Arc::new(TokenServer::default());
        *server.access.lock().unwrap() = "access".into();
        *server.refresh.lock().unwrap() = "refresh".into();
        let accepting = server.clone();
        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let server = accepting.clone();
                tokio::spawn(async move { server.handle(stream).await });
            }
        });

        let store = McpTokenStore::new_in_memory();
        let grant = McpOAuthGrant {
            access_token: "access".into(),
            refresh_token: Some("refresh".into()),
            token_type: None,
            scope: None,
            expires_at_epoch_s,
            client_id: None,
            client_secret: None,
            client_auth_method: Default::default(),
            redirect_uri: None,
            authorization_endpoint: None,
            token_endpoint: Some(format!("{base_url}/token")),
            revocation_endpoint: None,
            issuer: None,
            resource: None,
        };
        store.set_oauth_grant("alpha", &grant).unwrap();
        store.set_token("alpha", "access").unwrap();

        let config = Config {
            mcp_servers: vec![McpServerConfig {
                id: "alpha".into(),
                display_name: "Alpha".into(),
                base_url: Some(base_url),
                command: None,
                args: None,
                env: None,
                secret_name: None,
                headers: None,
                transport: Some("streamable-http".into()),
                allowed_tools: None,
                protocol_version: None,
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
        manager.connect_server("alpha", &store).await;
        let state = manager.server("alpha").unwrap();
        assert!(state.connected, "{:?}", state.last_error);
        (server, manager, store)
    }

    async fn call(manager: &McpClientManager) -> Result<(), String> {
        let mut connection = manager.connection("alpha").unwrap();
        let request = ToolCallRequest {
            server_id: "alpha".into(),
            tool_name: "ping".into(),
            arguments: None,
            raw_arguments: String::new(),
            tool_call_id: None,
        };
        execute_tool_call(&mut connection, &request)
            .await
            .map(|_| ())
    }

    #[tokio::test]
    async fn parallel_calls_renew_a_rejected_token_once() {
        let (server, manager, store) = connect(None).await;
        call(&manager).await.unwrap();
        server.expire_token();
        server.take_log();

        let copy = manager.clone();
        let results = tokio::join!(call(&manager), call(&manager), call(&copy));
        assert_eq!(results, (Ok(()), Ok(()), Ok(())));
        let log = server.take_log();
        let count = |entry: &str| log.iter().filter(|logged| *logged == entry).count();
        assert_eq!((count("refresh 200"), count("refresh 400")), (1, 0));
        assert_eq!(count("tools/call 200"), 3);

        call(&manager).await.unwrap();
        assert_eq!(server.take_log(), ["tools/call 200"]);
        let grant = store.get_oauth_grant("alpha").unwrap().unwrap();
        assert_eq!(grant.refresh_token.as_deref(), Some("refresh_"));
        assert_eq!(store.get_token("alpha").unwrap(), Some(grant.access_token));
    }

    #[tokio::test]
    async fn cancelled_calls_still_store_the_new_token() {
        let (server, manager, store) = connect(None).await;
        server.expire_token();
        let rejected = store.get_token("alpha").unwrap();
        let auth = manager.server("alpha").unwrap().auth.clone().unwrap();
        {
            let renewal = auth.renew(rejected.clone());
            tokio::pin!(renewal);
            assert!(futures_util::poll!(&mut renewal).is_pending());
        }
        let renewed = auth.renew(rejected).await.unwrap();
        assert_eq!(server.take_log().last().unwrap(), "refresh 200");
        assert_eq!(store.get_token("alpha").unwrap(), renewed);
        call(&manager).await.unwrap();
    }

    #[tokio::test]
    async fn tokens_stored_by_another_process_are_used() {
        let (server, manager, store) = connect(None).await;
        server.expire_token();
        store.set_token("alpha", "access!").unwrap();
        server.take_log();
        call(&manager).await.unwrap();
        assert_eq!(server.take_log(), ["tools/call 401", "tools/call 200"]);

        // The stored token may have expired too.
        store.set_token("alpha", "outdated").unwrap();
        server.expire_token();
        call(&manager).await.unwrap();
        assert!(server.take_log().contains(&"refresh 200".to_string()));
    }

    #[tokio::test]
    async fn missing_permissions_are_explained_and_new_ones_used() {
        let (server, manager, store) = connect(None).await;
        *server.required_scope.lock().unwrap() = Some("files:read files:write");
        let err = call(&manager).await.unwrap_err();
        assert!(err.contains("`/mcp alpha sign-in`"), "{err}");
        assert!(err.contains("(files:read files:write)"), "{err}");
        let missing_scope = || {
            let server = manager.server("alpha").unwrap();
            server.auth.as_ref().unwrap().missing_scope()
        };
        assert_eq!(missing_scope().as_deref(), Some("files:read files:write"));

        *server.required_scope.lock().unwrap() = Some("");
        let err = call(&manager).await.unwrap_err();
        assert!(err.contains("for this. Sign in"), "{err}");
        assert_eq!(missing_scope(), None);

        store.set_token("alpha", "wide").unwrap();
        server.take_log();
        call(&manager).await.unwrap();
        assert_eq!(server.take_log(), ["tools/call 403", "tools/call 200"]);
    }

    #[tokio::test]
    async fn reconnecting_updates_the_token_in_use() {
        // Expired according to its grant, but still accepted at first
        let (server, mut manager, store) = connect(Some(0)).await;
        assert_eq!(server.take_log()[0], "refresh 200");
        let mut grant = store.get_oauth_grant("alpha").unwrap().unwrap();
        grant.expires_at_epoch_s = Some(0);
        store.set_oauth_grant("alpha", &grant).unwrap();
        server.expire_token();

        manager.connect_server("alpha", &store).await;
        call(&manager).await.unwrap();
        assert_eq!(server.take_log(), ["refresh 200", "tools/call 200"]);
    }

    #[tokio::test]
    async fn failed_renewals_say_how_to_sign_in() {
        let (server, manager, _) = connect(None).await;
        server.expire_token();
        *server.refresh.lock().unwrap() = "revoked".into();
        let error = call(&manager).await.unwrap_err();
        for part in ["401", "invalid_grant", "/mcp alpha sign-in"] {
            assert!(error.contains(part), "{error}");
        }
        let server = manager.server("alpha").unwrap();
        assert!(server.auth.as_ref().unwrap().needs_sign_in());
    }
}

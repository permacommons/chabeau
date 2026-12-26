//! Finds out where and how to sign in to an MCP server.
//!
//! The server names its authorization servers, which describe their endpoints. A document
//! is only used if it is about the server or issuer that it was requested for.

use super::{validate_oauth_endpoint_url, OAuthMetadata};
use crate::core::config::data::McpServerConfig;
use crate::core::mcp_auth::McpOAuthGrant;
use crate::mcp::client::request::{is_modern, Request, MODERN_PROTOCOL_VERSION};
use reqwest::header::{HeaderMap, WWW_AUTHENTICATE};
use reqwest::Url;
use rust_mcp_schema::RequestId;
use serde::de::DeserializeOwned;
use std::collections::HashMap;
use std::error::Error;
use std::time::Duration;

const TIMEOUT: Duration = Duration::from_secs(15);
const SESSION_ID: &str = "mcp-session-id";

/// What is needed to sign in to a server.
#[derive(Debug, Clone)]
pub struct OAuthDiscovery {
    pub metadata: OAuthMetadata,
    /// The identifier of the MCP server that tokens are requested for.
    pub resource: String,
    /// The permissions that the server asks for.
    pub scopes: Vec<String>,
}

impl OAuthDiscovery {
    /// The permissions to request, including additional ones, separated by spaces. Keeps
    /// those of the previous sign-in, as signing in for one more must not lose the others.
    pub fn scope(&self, previous: Option<&McpOAuthGrant>, additional: &str) -> Option<String> {
        let previous = previous
            .filter(|grant| grant.issuer == self.metadata.issuer)
            .and_then(|grant| grant.scope.as_deref())
            .unwrap_or_default();
        let additional = previous
            .split_whitespace()
            .chain(additional.split_whitespace());
        let mut scopes: Vec<&str> = Vec::new();
        for scope in self.scopes.iter().map(String::as_str).chain(additional) {
            if !scopes.contains(&scope) {
                scopes.push(scope);
            }
        }
        // Some servers only issue refresh tokens if asked. On its own, this scope would
        // replace the server's defaults.
        const OFFLINE: &str = "offline_access";
        let supported = self.metadata.scopes_supported.iter().flatten();
        if !scopes.is_empty()
            && !scopes.contains(&OFFLINE)
            && supported.into_iter().any(|scope| scope == OFFLINE)
        {
            scopes.push(OFFLINE);
        }
        (!scopes.is_empty()).then(|| scopes.join(" "))
    }
}

/// What a server says about the token it wants, in its `WWW-Authenticate` header.
#[derive(Debug, Default, PartialEq)]
pub struct BearerChallenge {
    pub error: Option<String>,
    pub scope: Option<String>,
    pub resource_metadata: Option<String>,
}

impl BearerChallenge {
    pub fn from_headers(headers: &HeaderMap) -> Self {
        let mut params = HashMap::new();
        for value in headers.get_all(WWW_AUTHENTICATE) {
            if let Ok(value) = value.to_str() {
                read_bearer_params(value, &mut params);
            }
        }
        Self {
            error: params.remove("error"),
            scope: params.remove("scope"),
            resource_metadata: params.remove("resource_metadata"),
        }
    }
}

/// A header can hold several schemes: `Basic realm="a", Bearer scope="b c", error="d"`
fn read_bearer_params(header: &str, params: &mut HashMap<String, String>) {
    let mut chars = header.chars().peekable();
    let mut is_bearer = false;
    loop {
        while chars.next_if(|c| *c == ',' || c.is_whitespace()).is_some() {}
        let mut name = String::new();
        while let Some(c) = chars.next_if(|c| !matches!(c, ',' | '=') && !c.is_whitespace()) {
            name.push(c);
        }
        while chars.next_if(|c| c.is_whitespace()).is_some() {}
        if chars.next_if_eq(&'=').is_none() {
            if name.is_empty() {
                return;
            }
            is_bearer = name.eq_ignore_ascii_case("bearer");
            continue;
        }

        while chars.next_if(|c| c.is_whitespace()).is_some() {}
        let mut value = String::new();
        if chars.next_if_eq(&'"').is_some() {
            while let Some(c) = chars.next().filter(|c| *c != '"') {
                value.extend(if c == '\\' { chars.next() } else { Some(c) });
            }
        } else {
            while let Some(c) = chars.next_if(|c| *c != ',' && !c.is_whitespace()) {
                value.push(c);
            }
        }
        if is_bearer {
            params.entry(name.to_ascii_lowercase()).or_insert(value);
        }
    }
}

#[derive(Debug, Default, serde::Deserialize)]
struct ResourceMetadata {
    resource: Option<String>,
    authorization_servers: Option<Vec<String>>,
    scopes_supported: Option<Vec<String>>,
}

/// Returns `None` if the server doesn't say how to sign in, and an error if what it says
/// can't be used.
pub async fn discover_oauth(
    server: &McpServerConfig,
) -> Result<Option<OAuthDiscovery>, Box<dyn Error>> {
    let Some(url) = server.base_url.as_deref() else {
        return Ok(None);
    };
    if !url.starts_with("http://") && !url.starts_with("https://") {
        return Ok(None);
    }
    let url = Url::parse(url)?;
    let client = reqwest::Client::builder().timeout(TIMEOUT).build()?;

    let challenge = request_challenge(&client, server, &url).await;
    let resource = find_resource_metadata(&client, &url, &challenge).await?;
    let issuers = match &resource.authorization_servers {
        Some(issuers) if !issuers.is_empty() => issuers.clone(),
        // Servers for early versions of the protocol are their own authorization server.
        _ => vec![url.origin().ascii_serialization()],
    };

    let mut problem = None;
    for issuer in &issuers {
        match find_server_metadata(&client, issuer).await {
            Ok(Some(metadata)) => {
                let scopes = match &challenge.scope {
                    Some(scope) => scope.split_whitespace().map(str::to_owned).collect(),
                    None => resource.scopes_supported.unwrap_or_default(),
                };
                return Ok(Some(OAuthDiscovery {
                    metadata,
                    resource: resource.resource.unwrap_or_else(|| resource_uri(&url)),
                    scopes,
                }));
            }
            Ok(None) if resource.authorization_servers.is_some() => {
                problem.get_or_insert(format!("{issuer} doesn't describe how to sign in."));
            }
            Ok(None) => {}
            Err(err) => {
                problem.get_or_insert(err);
            }
        }
    }
    match problem {
        Some(problem) => Err(problem.into()),
        None => Ok(None),
    }
}

/// Sends requests without a token, since the answer can say which one is needed. Some
/// servers only want a token after the handshake, and some don't have one.
async fn request_challenge(
    client: &reqwest::Client,
    server: &McpServerConfig,
    url: &Url,
) -> BearerChallenge {
    let version = server.protocol_version.as_deref();
    let mut messages = Vec::new();
    if version.is_none_or(|version| !is_modern(version)) {
        let version = version.unwrap_or("2025-11-25");
        let handshake = serde_json::json!({
            "protocolVersion": version,
            "capabilities": {},
            "clientInfo": {"name": "chabeau", "version": env!("CARGO_PKG_VERSION")},
        });
        let handshake = handshake.as_object().cloned().unwrap_or_default();
        messages.push((version, Request::new("initialize", handshake)));
        messages.push((version, Request::new("tools/list", Default::default())));
    }
    let version = version.unwrap_or(MODERN_PROTOCOL_VERSION);
    if is_modern(version) {
        messages.push((version, Request::new("tools/list", Default::default())));
    }

    let mut session_id = None;
    for (id, (version, message)) in (0..).zip(messages) {
        let mut request = client
            .post(url.clone())
            .header("Accept", "application/json, text/event-stream")
            .header("MCP-Protocol-Version", version);
        for (name, value) in message.headers(version) {
            request = request.header(name, value);
        }
        let message = message.to_message(&RequestId::Integer(id), version);
        for (name, value) in server.headers.iter().flatten() {
            if !name.eq_ignore_ascii_case("authorization") {
                request = request.header(name, value);
            }
        }
        if let Some(session_id) = session_id.take() {
            request = request.header(SESSION_ID, session_id);
        }
        let Ok(response) = request.json(&message).send().await else {
            break;
        };
        if response.status() == reqwest::StatusCode::UNAUTHORIZED {
            return BearerChallenge::from_headers(response.headers());
        }
        session_id = response.headers().get(SESSION_ID).cloned();
    }
    BearerChallenge::default()
}

async fn find_resource_metadata(
    client: &reqwest::Client,
    url: &Url,
    challenge: &BearerChallenge,
) -> Result<ResourceMetadata, Box<dyn Error>> {
    let mut candidates = Vec::new();
    if let Some(named) = &challenge.resource_metadata {
        let is_same_origin = Url::parse(named).is_ok_and(|named| named.origin() == url.origin());
        if !is_same_origin {
            validate_oauth_endpoint_url("resource_metadata", named)?;
        }
        candidates.push(named.clone());
    }
    let well_known = format!(
        "{}/.well-known/oauth-protected-resource",
        url.origin().ascii_serialization()
    );
    let path = url.path().trim_end_matches('/');
    if !path.is_empty() {
        candidates.push(format!("{well_known}{path}"));
    }
    candidates.push(well_known);

    for candidate in candidates {
        let Some(metadata) = fetch::<ResourceMetadata>(client, &candidate).await else {
            continue;
        };
        if let Some(resource) = &metadata.resource {
            if !covers(resource, url) {
                return Err(format!(
                    "{candidate} is about {resource}, not about this server. Check the server's URL."
                )
                .into());
            }
        }
        return Ok(metadata);
    }
    Ok(ResourceMetadata::default())
}

/// Whether a resource is the server at this URL, or a parent of it. A token for anything
/// else must not be requested, since the server could use it there.
fn covers(resource: &str, url: &Url) -> bool {
    let Ok(resource) = Url::parse(resource) else {
        return false;
    };
    let parent = resource.path().trim_end_matches('/');
    let rest = url.path().strip_prefix(parent);
    resource.origin() == url.origin()
        && rest.is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
}

/// The identifier of a server that doesn't state one itself.
fn resource_uri(url: &Url) -> String {
    let path = if url.path() == "/" { "" } else { url.path() };
    format!("{}{path}", url.origin().ascii_serialization())
}

/// Gets the description of an authorization server. Returns an error if there is one, but
/// it can't be used.
async fn find_server_metadata(
    client: &reqwest::Client,
    issuer: &str,
) -> Result<Option<OAuthMetadata>, String> {
    let url = Url::parse(issuer).map_err(|err| format!("Invalid issuer '{issuer}': {err}"))?;
    let origin = url.origin().ascii_serialization();
    let path = url.path().trim_end_matches('/');
    let mut candidates = vec![
        format!("{origin}/.well-known/oauth-authorization-server{path}"),
        format!("{origin}/.well-known/openid-configuration{path}"),
    ];
    if !path.is_empty() {
        candidates.push(format!("{origin}{path}/.well-known/openid-configuration"));
    }

    let mut problem = None;
    for candidate in candidates {
        if let Some(metadata) = fetch::<OAuthMetadata>(client, &candidate).await {
            match check_server_metadata(&metadata, issuer) {
                Ok(()) => return Ok(Some(metadata)),
                Err(err) => {
                    problem.get_or_insert(format!("{candidate} can't be used: {err}"));
                }
            }
        }
    }
    problem.map_or(Ok(None), Err)
}

fn check_server_metadata(metadata: &OAuthMetadata, issuer: &str) -> Result<(), String> {
    let stated = metadata.issuer.as_deref().unwrap_or_default();
    // Many servers are inconsistent about a slash at the end, which can't lead elsewhere.
    if stated.trim_end_matches('/') != issuer.trim_end_matches('/') {
        return Err(format!("Its issuer is '{stated}' instead of '{issuer}'."));
    }
    if metadata.authorization_endpoint.is_none() || metadata.token_endpoint.is_none() {
        return Err("It has no authorization_endpoint or token_endpoint.".to_owned());
    }
    let mut methods = metadata.code_challenge_methods_supported.iter().flatten();
    if !methods.any(|method| method == "S256") {
        return Err("It doesn't state support for PKCE with S256, which MCP requires.".to_owned());
    }
    Ok(())
}

async fn fetch<T: DeserializeOwned>(client: &reqwest::Client, url: &str) -> Option<T> {
    let request = client.get(url).header("Accept", "application/json");
    let response = request.send().await.ok()?.error_for_status().ok()?;
    response.json().await.ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::oauth::tests::MockServer;
    use serde_json::json;

    fn challenge(values: &[&'static str]) -> BearerChallenge {
        let mut headers = HeaderMap::new();
        for value in values {
            headers.append(WWW_AUTHENTICATE, value.parse().unwrap());
        }
        BearerChallenge::from_headers(&headers)
    }

    #[test]
    fn challenges_are_parsed() {
        let expected = BearerChallenge {
            error: Some("insufficient_scope".into()),
            scope: Some("a, b=\"c\"".into()),
            resource_metadata: Some("https://x/y?z=1".into()),
        };
        let bearer = r#"bearer error=insufficient_scope, Scope = "a, b=\"c\"",resource_metadata="https://x/y?z=1""#;
        assert_eq!(challenge(&[bearer]), expected);
        assert_eq!(challenge(&["Negotiate abc==", bearer]), expected);
        assert_eq!(
            challenge(&[r#"Basic scope="no", Bearer scope="yes", Digest error="no""#]),
            BearerChallenge {
                scope: Some("yes".into()),
                ..Default::default()
            }
        );
        for broken in ["", "Bearer", "=", "Bearer scope=\"", "Bearer =,=\\"] {
            assert_eq!(challenge(&[broken]).error, None);
        }
    }

    #[test]
    fn resources_must_cover_the_server() {
        let covers = |resource| covers(resource, &Url::parse("https://a.example/mcp/x").unwrap());
        assert!(covers("https://a.example"));
        assert!(covers("https://A.example:443/mcp/"));
        assert!(covers("https://a.example/mcp/x"));
        assert!(!covers("https://a.example/mc"));
        assert!(!covers("https://a.example/mcp/x/y"));
        assert!(!covers("https://b.example/mcp/x"));
        assert!(!covers("http://a.example/mcp/x"));
        assert!(!covers("a.example"));

        let uri = |url| resource_uri(&Url::parse(url).unwrap());
        assert_eq!(uri("https://A.example/"), "https://a.example");
        assert_eq!(
            uri("https://u:p@a.example/mcp?key=1#f"),
            "https://a.example/mcp"
        );
    }

    #[test]
    fn scopes_are_combined() {
        let mut discovery = OAuthDiscovery {
            metadata: OAuthMetadata {
                scopes_supported: Some(vec!["admin".into(), "offline_access".into()]),
                ..Default::default()
            },
            resource: String::new(),
            scopes: vec!["read".into()],
        };
        assert_eq!(
            discovery.scope(None, "write read").as_deref(),
            Some("read write offline_access")
        );
        discovery.scopes.clear();
        assert_eq!(discovery.scope(None, ""), None);

        let mut grant: McpOAuthGrant =
            serde_json::from_value(json!({"access_token": "a", "scope": "old"})).unwrap();
        let scope = discovery.scope(Some(&grant), "new");
        assert_eq!(scope.as_deref(), Some("old new offline_access"));
        grant.issuer = Some("https://other.example".into());
        assert_eq!(discovery.scope(Some(&grant), ""), None);
    }

    #[tokio::test]
    async fn servers_name_their_authorization_server_and_scopes() {
        let mock = MockServer::start().await;
        let url = &mock.url;
        mock.set("/mcp", 401, json!({}));
        mock.set_challenge(format!(
            r#"Bearer resource_metadata="{url}/meta", scope="files:read""#
        ));
        mock.set(
            "/meta",
            200,
            json!({
                "resource": format!("{url}/mcp"),
                "authorization_servers": [format!("{url}/tenant")],
                "scopes_supported": ["everything"],
            }),
        );
        mock.set(
            "/tenant/.well-known/openid-configuration",
            200,
            mock.metadata("/tenant"),
        );

        let found = discover_oauth(&mock.config()).await.unwrap().unwrap();
        assert_eq!(found.resource, format!("{url}/mcp"));
        assert_eq!(found.scopes, ["files:read"]);
        assert_eq!(found.metadata.issuer, Some(format!("{url}/tenant")));
        assert_eq!(
            mock.paths(),
            [
                "/mcp",
                "/meta",
                "/.well-known/oauth-authorization-server/tenant",
                "/.well-known/openid-configuration/tenant",
                "/tenant/.well-known/openid-configuration",
            ]
        );
    }

    #[tokio::test]
    async fn tokens_may_only_be_required_after_the_handshake() {
        let mock = MockServer::start().await;
        mock.set("/mcp", 200, json!({}));
        mock.set("/mcp tools/list", 401, json!({}));
        mock.set_challenge(r#"Bearer scope="read""#.to_owned());
        let authorization_server = "/.well-known/oauth-authorization-server";
        mock.set(authorization_server, 200, mock.metadata(""));
        let found = discover_oauth(&mock.config()).await.unwrap().unwrap();
        assert_eq!(found.scopes, ["read"]);
    }

    #[tokio::test]
    async fn well_known_locations_are_tried_without_a_challenge() {
        let mock = MockServer::start().await;
        assert!(discover_oauth(&mock.config()).await.unwrap().is_none());
        assert_eq!(
            mock.paths()[3..5],
            [
                "/.well-known/oauth-protected-resource/mcp",
                "/.well-known/oauth-protected-resource",
            ]
        );

        let authorization_server = "/.well-known/oauth-authorization-server";
        mock.set(authorization_server, 200, mock.metadata(""));
        let found = discover_oauth(&mock.config()).await.unwrap().unwrap();
        assert_eq!(found.resource, format!("{}/mcp", mock.url));
        assert!(found.scopes.is_empty());

        mock.set(
            "/.well-known/oauth-protected-resource",
            200,
            json!({"resource": mock.url, "scopes_supported": ["read"]}),
        );
        let found = discover_oauth(&mock.config()).await.unwrap().unwrap();
        assert_eq!(found.resource, mock.url);
        assert_eq!(found.scopes, ["read"]);
    }

    #[tokio::test]
    async fn servers_are_asked_in_the_versions_they_may_speak() {
        let methods = |mock: &MockServer| {
            let bodies = mock.bodies().into_iter();
            let requests =
                bodies.filter_map(|b| serde_json::from_str::<serde_json::Value>(&b).ok());
            let describe = |request: serde_json::Value| {
                let is_modern = request["params"]["_meta"].is_object();
                (request["method"].as_str().unwrap().to_owned(), is_modern)
            };
            requests.map(describe).collect::<Vec<_>>()
        };
        let old = [
            ("initialize".to_owned(), false),
            ("tools/list".to_owned(), false),
        ];
        let new = [("tools/list".to_owned(), true)];
        for (version, expected) in [
            (None, [&old[..], &new[..]].concat()),
            (Some("2025-06-18"), old.to_vec()),
            (Some("2026-07-28"), new.to_vec()),
        ] {
            let mock = MockServer::start().await;
            let mut config = mock.config();
            config.protocol_version = version.map(str::to_owned);
            discover_oauth(&config).await.unwrap();
            assert_eq!(methods(&mock), expected);
        }
    }

    #[tokio::test]
    async fn untrustworthy_metadata_is_rejected() {
        let mock = MockServer::start().await;
        let path = "/.well-known/oauth-authorization-server";
        let cases = [
            ("issuer", json!("https://honest.example"), "Its issuer is"),
            ("issuer", json!(null), "Its issuer is"),
            ("code_challenge_methods_supported", json!(null), "PKCE"),
            ("code_challenge_methods_supported", json!(["plain"]), "PKCE"),
            ("token_endpoint", json!(null), "token_endpoint"),
        ];
        for (field, value, expected) in cases {
            let mut metadata = mock.metadata("");
            metadata[field] = value;
            mock.set(path, 200, metadata);
            let err = discover_oauth(&mock.config())
                .await
                .unwrap_err()
                .to_string();
            assert!(err.contains(expected), "{err}");
        }

        mock.set(path, 200, mock.metadata(""));
        mock.set(
            "/.well-known/oauth-protected-resource",
            200,
            json!({"resource": "https://honest.example/mcp"}),
        );
        let err = discover_oauth(&mock.config())
            .await
            .unwrap_err()
            .to_string();
        assert!(err.contains("not about this server"), "{err}");
    }
}

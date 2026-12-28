//! Signs in to MCP servers. The shell command and the app both use this, and only differ in
//! how they ask for things and report them.

use super::{
    authorize, register_oauth_client, validate_oauth_endpoint_url, OAuthClient, OAuthDiscovery,
};
use crate::core::mcp_auth::{McpOAuthGrant, McpTokenStore};
use std::error::Error;
use std::time::Duration;
use tokio::net::TcpListener;

const REVOCATION_TIMEOUT: Duration = Duration::from_secs(30);

/// Everything that is known before the user goes to the browser.
pub struct SignIn {
    discovery: OAuthDiscovery,
    scope: Option<String>,
    /// Receives the answer at the redirect URI.
    listener: TcpListener,
    port: u16,
    /// The client of the previous sign-in, if it should be used again.
    pub known_client: Option<OAuthClient>,
    /// Problems that don't prevent the sign-in.
    pub warnings: Vec<String>,
}

impl SignIn {
    /// Starts to listen for the answer. Permissions of the `previous` sign-in are kept, and
    /// `scope` adds more. `port` is for clients that only work with a certain redirect URI.
    pub async fn new(
        mut discovery: OAuthDiscovery,
        previous: Option<&McpOAuthGrant>,
        scope: &str,
        port: Option<u16>,
        reuse_client: bool,
    ) -> Result<Self, String> {
        let metadata = &mut discovery.metadata;
        let warnings = [
            drop_unsafe_endpoint("revocation_endpoint", &mut metadata.revocation_endpoint),
            drop_unsafe_endpoint("registration_endpoint", &mut metadata.registration_endpoint),
        ];
        let scope = discovery.scope(previous, scope);
        let known_client = reusable_client(previous, &discovery).filter(|_| reuse_client);
        // The client may be registered with this port only.
        let known_port = previous.and_then(redirect_port);
        let port = port.or(known_port.filter(|_| known_client.is_some()));
        let (listener, port) = listen(port.unwrap_or(0)).await?;
        Ok(Self {
            discovery,
            scope,
            listener,
            port,
            known_client,
            warnings: warnings.into_iter().flatten().collect(),
        })
    }

    pub fn port(&self) -> u16 {
        self.port
    }

    pub async fn use_port(&mut self, port: u16) -> Result<(), String> {
        if port != self.port {
            (self.listener, self.port) = listen(port).await?;
        }
        Ok(())
    }

    pub fn redirect_uri(&self) -> String {
        format!("http://127.0.0.1:{}/oauth/callback", self.port)
    }

    pub fn can_register(&self) -> bool {
        self.discovery.metadata.registration_endpoint.is_some()
    }

    /// Registers Chabeau with the authorization server.
    pub async fn register(&self) -> Result<OAuthClient, String> {
        let metadata = &self.discovery.metadata;
        let endpoint = metadata.registration_endpoint.as_deref();
        let endpoint =
            endpoint.ok_or("The authorization server doesn't offer automatic registration")?;
        register_oauth_client(endpoint, metadata, &self.redirect_uri())
            .await
            .map_err(|err| err.to_string())
    }

    /// A client that the user registered. The secret may be empty.
    pub fn client(&self, id: &str, secret: &str) -> Result<OAuthClient, String> {
        OAuthClient::new(id, secret, &self.discovery.metadata)
    }

    /// Waits until the user has signed in. `open` shows them the page.
    pub async fn finish(
        self,
        client: &OAuthClient,
        open: impl FnOnce(&reqwest::Url),
    ) -> Result<McpOAuthGrant, String> {
        let redirect_uri = self.redirect_uri();
        let (listener, scope) = (self.listener, self.scope);
        authorize(
            &self.discovery,
            client,
            scope,
            listener,
            &redirect_uri,
            open,
        )
        .await
        .map_err(|err| err.to_string())
    }
}

async fn listen(port: u16) -> Result<(TcpListener, u16), String> {
    let problem = |err| format!("Can't wait for the sign-in on port {port}: {err}");
    let listener = TcpListener::bind(("127.0.0.1", port)).await;
    let listener = listener.map_err(problem)?;
    let port = listener.local_addr().map_err(problem)?.port();
    Ok((listener, port))
}

/// Uses the result of a sign-in for a server from now on.
pub fn store_grant(
    store: &McpTokenStore,
    server_id: &str,
    grant: &McpOAuthGrant,
) -> Result<(), Box<dyn Error>> {
    store.set_oauth_grant(server_id, grant)?;
    store.set_token(server_id, &grant.access_token)
}

/// Tells the authorization server that the token isn't needed any more.
pub async fn revoke_grant(grant: &McpOAuthGrant) -> Result<(), String> {
    let endpoint = grant.revocation_endpoint.as_deref();
    let endpoint = endpoint.ok_or("The authorization server doesn't offer to revoke tokens")?;
    validate_oauth_endpoint_url("revocation_endpoint", endpoint).map_err(|err| err.to_string())?;
    let request = reqwest::Client::new()
        .post(endpoint)
        .timeout(REVOCATION_TIMEOUT);
    // Where possible, the token for getting new ones, which ends all of them.
    let token = grant.refresh_token.as_ref().unwrap_or(&grant.access_token);
    let form = [("token", token.as_str())];
    let request = match OAuthClient::from_grant(grant) {
        Some(client) => client.send_form(request, &form),
        None => request.form(&form),
    };
    let response = request.send().await.map_err(|err| err.to_string())?;
    match response.status() {
        status if status.is_success() => Ok(()),
        status => Err(format!("The authorization server answered HTTP {status}")),
    }
}

/// The client of the previous sign-in, if its secret would have to be entered again
/// otherwise. Clients belong to one authorization server.
fn reusable_client(
    previous: Option<&McpOAuthGrant>,
    discovery: &OAuthDiscovery,
) -> Option<OAuthClient> {
    let same_server = |grant: &&McpOAuthGrant| {
        grant.issuer == discovery.metadata.issuer
            && grant.token_endpoint == discovery.metadata.token_endpoint
    };
    let client = OAuthClient::from_grant(previous.filter(same_server)?)?;
    client.has_secret().then_some(client)
}

fn redirect_port(grant: &McpOAuthGrant) -> Option<u16> {
    let url = reqwest::Url::parse(grant.redirect_uri.as_deref()?).ok()?;
    url.port()
}

/// Returns why the endpoint can't be used.
fn drop_unsafe_endpoint(name: &str, endpoint: &mut Option<String>) -> Option<String> {
    let problem = validate_oauth_endpoint_url(name, endpoint.as_deref()?).err()?;
    *endpoint = None;
    Some(problem.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::oauth::tests::MockServer;

    fn discovery(mock: &MockServer) -> OAuthDiscovery {
        let mut metadata = mock.metadata("");
        metadata["registration_endpoint"] = "http://unsafe.example/register".into();
        metadata["revocation_endpoint"] = format!("{}/revoke", mock.url).into();
        OAuthDiscovery {
            metadata: serde_json::from_value(metadata).unwrap(),
            resource: format!("{}/mcp", mock.url),
            scopes: Vec::new(),
        }
    }

    #[tokio::test]
    async fn clients_with_a_secret_are_used_again_with_their_port() {
        let mock = MockServer::start().await;
        mock.set("/token", 200, serde_json::json!({"access_token": "a"}));
        let sign_in = SignIn::new(discovery(&mock), None, "read", None, true);
        let sign_in = sign_in.await.unwrap();
        assert!(sign_in.known_client.is_none() && !sign_in.can_register());
        assert!(sign_in.warnings[0].contains("registration_endpoint"));
        let (port, client) = (sign_in.port(), sign_in.client("client", "secret").unwrap());
        let open = |url: &reqwest::Url| {
            let query: std::collections::HashMap<_, _> = url.query_pairs().into_owned().collect();
            let callback = format!("{}?state={}&code=c", query["redirect_uri"], query["state"]);
            tokio::spawn(reqwest::get(callback));
        };
        let mut grant = sign_in.finish(&client, open).await.unwrap();

        let next = SignIn::new(discovery(&mock), Some(&grant), "write", None, true);
        let next = next.await.unwrap();
        assert_eq!(next.port(), port);
        assert_eq!(next.scope.as_deref(), Some("read write"));
        assert_eq!(next.known_client.as_ref().unwrap().id, "client");
        let taken = SignIn::new(discovery(&mock), None, "", Some(port), true).await;
        assert!(taken.err().unwrap().contains(&port.to_string()));
        let mut other = discovery(&mock);
        other.metadata.issuer = Some("https://other.example".into());
        let other = SignIn::new(other, Some(&grant), "", None, true).await;
        assert!(other.unwrap().known_client.is_none());

        assert!(revoke_grant(&grant).await.unwrap_err().contains("404"));
        mock.set("/revoke", 200, serde_json::json!({}));
        grant.refresh_token = Some("refresh".into());
        revoke_grant(&grant).await.unwrap();
        assert!(mock.bodies().last().unwrap().contains("token=refresh"));
    }

    #[test]
    fn clients_with_a_secret_are_only_reused_for_the_same_server() {
        let discovery = |server: &str| OAuthDiscovery {
            metadata: serde_json::from_value(serde_json::json!({
                "issuer": server,
                "token_endpoint": format!("{server}/token"),
            }))
            .unwrap(),
            resource: "https://mcp.example".into(),
            scopes: Vec::new(),
        };
        let mut grant: McpOAuthGrant = serde_json::from_value(serde_json::json!({
            "access_token": "a",
            "client_id": "id",
            "client_secret": "s",
            "issuer": "https://a.example",
            "token_endpoint": "https://a.example/token",
        }))
        .unwrap();
        let client = reusable_client(Some(&grant), &discovery("https://a.example"));
        assert_eq!(client.unwrap().id, "id");
        assert!(reusable_client(Some(&grant), &discovery("https://b.example")).is_none());
        assert!(reusable_client(None, &discovery("https://a.example")).is_none());
        grant.client_secret = None;
        assert!(reusable_client(Some(&grant), &discovery("https://a.example")).is_none());
    }
}

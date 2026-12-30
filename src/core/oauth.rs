mod client;
mod discovery;
mod sign_in;

pub use client::{register_oauth_client, ClientAuthMethod, OAuthClient};
pub use discovery::{discover_oauth, BearerChallenge, OAuthDiscovery};
pub use sign_in::{revoke_grant, store_grant, SignIn};

use std::error::Error;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use base64::Engine as _;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

use crate::core::builtin_oauth::{render_oauth_callback_page, OAuthCallbackVariant};
use crate::core::mcp_auth::{McpOAuthGrant, McpTokenStore};

#[derive(Debug, Clone, Default, serde::Deserialize)]
pub struct OAuthMetadata {
    pub authorization_endpoint: Option<String>,
    pub token_endpoint: Option<String>,
    pub revocation_endpoint: Option<String>,
    pub issuer: Option<String>,
    #[serde(default)]
    pub registration_endpoint: Option<String>,
    /// Whether a client's ID can be the address of a document that describes it.
    #[serde(default)]
    pub client_id_metadata_document_supported: bool,
    #[serde(default)]
    pub scopes_supported: Option<Vec<String>>,
    #[serde(default)]
    pub code_challenge_methods_supported: Option<Vec<String>>,
    #[serde(default)]
    pub token_endpoint_auth_methods_supported: Option<Vec<String>>,
    #[serde(default)]
    pub authorization_response_iss_parameter_supported: bool,
}

#[derive(Debug, serde::Deserialize)]
pub struct OAuthTokenResponse {
    pub access_token: String,
    #[serde(default)]
    pub token_type: Option<String>,
    #[serde(default)]
    pub expires_in: Option<i64>,
    #[serde(default)]
    pub refresh_token: Option<String>,
    #[serde(default)]
    pub scope: Option<String>,
}

const OAUTH_REFRESH_SAFETY_WINDOW_S: i64 = 60;
const OAUTH_REFRESH_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);

pub struct AuthorizationUrlParams<'a> {
    pub authorization_endpoint: &'a str,
    pub client_id: Option<&'a str>,
    pub redirect_uri: &'a str,
    pub state: &'a str,
    pub code_challenge: &'a str,
    pub code_challenge_method: &'a str,
    /// The identifier of the MCP server that the token is for.
    pub resource: &'a str,
    pub scope: Option<&'a str>,
}

pub fn current_unix_epoch_s() -> Option<i64> {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .map(|duration| duration.as_secs() as i64)
}

fn oauth_grant_needs_refresh(
    expires_at_epoch_s: Option<i64>,
    now_epoch_s: i64,
    safety_window_s: i64,
) -> bool {
    match expires_at_epoch_s {
        Some(expires_at) => expires_at <= now_epoch_s.saturating_add(safety_window_s),
        None => false,
    }
}

pub fn apply_oauth_token_response(
    existing_grant: &McpOAuthGrant,
    token: OAuthTokenResponse,
    now_epoch_s: i64,
) -> McpOAuthGrant {
    let expires_at_epoch_s = token
        .expires_in
        .and_then(|seconds| now_epoch_s.checked_add(seconds));

    McpOAuthGrant {
        access_token: token.access_token,
        refresh_token: token
            .refresh_token
            .or_else(|| existing_grant.refresh_token.clone()),
        token_type: token
            .token_type
            .or_else(|| existing_grant.token_type.clone()),
        scope: token.scope.or_else(|| existing_grant.scope.clone()),
        expires_at_epoch_s,
        ..existing_grant.clone()
    }
}

fn is_local_oauth_host(host: &str) -> bool {
    let normalized = host.trim_matches(['[', ']']);
    if normalized.eq_ignore_ascii_case("localhost") {
        return true;
    }
    normalized
        .parse::<std::net::IpAddr>()
        .map(|address| address.is_loopback())
        .unwrap_or(false)
}

pub fn validate_oauth_endpoint_url(endpoint_name: &str, url: &str) -> Result<(), Box<dyn Error>> {
    let parsed = reqwest::Url::parse(url)
        .map_err(|err| format!("Invalid {endpoint_name} URL '{url}': {err}"))?;
    match parsed.scheme() {
        "https" => Ok(()),
        "http" => {
            let host = parsed
                .host_str()
                .ok_or_else(|| format!("Invalid {endpoint_name} URL '{url}': missing host"))?;
            if is_local_oauth_host(host) {
                Ok(())
            } else {
                Err(format!(
                    "Invalid {endpoint_name} URL '{url}': HTTP is only allowed for loopback hosts (localhost, 127.0.0.0/8, [::1])."
                )
                .into())
            }
        }
        scheme => Err(format!(
            "Invalid {endpoint_name} URL '{url}': unsupported scheme '{scheme}'."
        )
        .into()),
    }
}

async fn refresh_oauth_access_token(
    token_endpoint: &str,
    refresh_token: &str,
    client: Option<&OAuthClient>,
    resource: Option<&str>,
) -> Result<OAuthTokenResponse, Box<dyn Error>> {
    let mut form_fields = vec![
        ("grant_type", "refresh_token"),
        ("refresh_token", refresh_token),
    ];
    if let Some(resource) = resource {
        form_fields.push(("resource", resource));
    }

    let request = reqwest::Client::new()
        .post(token_endpoint)
        .timeout(OAUTH_REFRESH_TIMEOUT);
    let request = match client {
        Some(client) => client.send_form(request, &form_fields),
        None => request.form(&form_fields),
    };
    let response = request.send().await?;

    if !response.status().is_success() {
        let problem = describe_error(response).await;
        return Err(format!("OAuth refresh failed: {problem}").into());
    }

    Ok(response.json::<OAuthTokenResponse>().await?)
}

/// Refreshes the stored grant of a server if it expires soon.
pub async fn refresh_oauth_grant_if_needed(
    server_id: &str,
    token_store: &McpTokenStore,
) -> Result<(), Box<dyn Error>> {
    let expires_soon = match (
        token_store.get_oauth_grant(server_id)?,
        current_unix_epoch_s(),
    ) {
        (Some(grant), Some(now_epoch_s)) => oauth_grant_needs_refresh(
            grant.expires_at_epoch_s,
            now_epoch_s,
            OAUTH_REFRESH_SAFETY_WINDOW_S,
        ),
        _ => false,
    };
    if expires_soon {
        refresh_oauth_grant(server_id, token_store).await?;
    }
    Ok(())
}

/// Gets and stores a new access token for a server. Returns `None` if there is no
/// refresh token for it.
pub async fn refresh_oauth_grant(
    server_id: &str,
    token_store: &McpTokenStore,
) -> Result<Option<String>, Box<dyn Error>> {
    let Some(grant) = token_store.get_oauth_grant(server_id)? else {
        return Ok(None);
    };
    let Some(refresh_token) = grant.refresh_token.clone() else {
        return Ok(None);
    };

    let token_endpoint = grant
        .token_endpoint
        .as_deref()
        .ok_or("OAuth grant is missing token endpoint; re-auth required.")?;
    validate_oauth_endpoint_url("token_endpoint", token_endpoint)?;

    let token = refresh_oauth_access_token(
        token_endpoint,
        &refresh_token,
        OAuthClient::from_grant(&grant).as_ref(),
        grant.resource.as_deref(),
    )
    .await?;
    let now_epoch_s = current_unix_epoch_s().unwrap_or_default();
    let updated_grant = apply_oauth_token_response(&grant, token, now_epoch_s);
    token_store.set_oauth_grant(server_id, &updated_grant)?;
    token_store.set_token(server_id, &updated_grant.access_token)?;
    Ok(Some(updated_grant.access_token))
}

pub fn random_urlsafe(bytes_len: usize) -> Result<String, Box<dyn Error>> {
    random_urlsafe_with(bytes_len, fill_random_bytes)
        .map_err(|error| format!("failed to generate cryptographic random bytes: {error}").into())
}

pub fn pkce_s256_challenge(verifier: &str) -> String {
    let digest = sha256_digest(verifier.as_bytes());
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(digest)
}

fn random_urlsafe_with<E, F>(bytes_len: usize, fill_random: F) -> Result<String, E>
where
    F: FnOnce(&mut [u8]) -> Result<(), E>,
{
    let mut bytes = vec![0_u8; bytes_len];
    fill_random(&mut bytes)?;
    Ok(base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes))
}

fn fill_random_bytes(buffer: &mut [u8]) -> Result<(), getrandom::Error> {
    getrandom::fill(buffer)
}

fn sha256_digest(input: &[u8]) -> [u8; 32] {
    const H0: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];

    let mut message = input.to_vec();
    let bit_len = (message.len() as u64) * 8;
    message.push(0x80);
    while (message.len() % 64) != 56 {
        message.push(0);
    }
    message.extend_from_slice(&bit_len.to_be_bytes());

    let mut h = H0;
    for chunk in message.as_chunks::<64>().0 {
        let mut w = [0_u32; 64];
        for (i, word) in w.iter_mut().take(16).enumerate() {
            let base = i * 4;
            *word = u32::from_be_bytes([
                chunk[base],
                chunk[base + 1],
                chunk[base + 2],
                chunk[base + 3],
            ]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }

        let mut a = h[0];
        let mut b = h[1];
        let mut c = h[2];
        let mut d = h[3];
        let mut e = h[4];
        let mut f = h[5];
        let mut g = h[6];
        let mut hh = h[7];

        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);

            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }

        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
        h[5] = h[5].wrapping_add(f);
        h[6] = h[6].wrapping_add(g);
        h[7] = h[7].wrapping_add(hh);
    }

    let mut out = [0_u8; 32];
    for (index, word) in h.iter().enumerate() {
        out[index * 4..index * 4 + 4].copy_from_slice(&word.to_be_bytes());
    }
    out
}

pub fn build_authorization_url(
    params: AuthorizationUrlParams<'_>,
) -> Result<reqwest::Url, Box<dyn Error>> {
    let mut url = reqwest::Url::parse(params.authorization_endpoint)?;
    {
        let mut query = url.query_pairs_mut();
        query.append_pair("response_type", "code");
        if let Some(client_id) = params.client_id.filter(|value| !value.trim().is_empty()) {
            query.append_pair("client_id", client_id);
        }
        query.append_pair("redirect_uri", params.redirect_uri);
        query.append_pair("state", params.state);
        query.append_pair("code_challenge", params.code_challenge);
        query.append_pair("code_challenge_method", params.code_challenge_method);
        if let Some(scope) = params.scope.filter(|value| !value.trim().is_empty()) {
            query.append_pair("scope", scope);
        }
        query.append_pair("resource", params.resource);
    }
    Ok(url)
}

/// Checks that a response comes from the authorization server that was asked. Otherwise, a
/// code from one server could be sent to another.
fn check_response_issuer(metadata: &OAuthMetadata, issuer: Option<&str>) -> Result<(), String> {
    match issuer {
        Some(issuer) if metadata.issuer.as_deref() != Some(issuer) => {
            Err("OAuth callback came from a different authorization server".to_owned())
        }
        None if metadata.authorization_response_iss_parameter_supported => {
            Err("OAuth callback doesn't say which authorization server it is from".to_owned())
        }
        _ => Ok(()),
    }
}

pub async fn wait_for_oauth_callback(
    listener: TcpListener,
    expected_state: &str,
    metadata: &OAuthMetadata,
) -> Result<String, Box<dyn Error>> {
    let (mut stream, _) =
        tokio::time::timeout(Duration::from_secs(300), listener.accept()).await??;
    let mut buffer = vec![0_u8; 16 * 1024];
    let bytes_read = stream.read(&mut buffer).await?;
    if bytes_read == 0 {
        return Err("OAuth callback received no data".into());
    }
    let request = String::from_utf8_lossy(&buffer[..bytes_read]);
    let first_line = request
        .lines()
        .next()
        .ok_or("OAuth callback request line missing")?;
    let mut parts = first_line.split_whitespace();
    let _method = parts.next().ok_or("OAuth callback method missing")?;
    let target = parts.next().ok_or("OAuth callback target missing")?;
    let callback_url = reqwest::Url::parse(&format!("http://localhost{target}"))?;

    let mut state = None::<String>;
    let mut code = None::<String>;
    let mut issuer = None::<String>;
    let mut error = None::<String>;
    let mut error_description = None::<String>;
    for (key, value) in callback_url.query_pairs() {
        match key.as_ref() {
            "state" => state = Some(value.to_string()),
            "iss" => issuer = Some(value.to_string()),
            "code" => code = Some(value.to_string()),
            "error" => error = Some(value.to_string()),
            "error_description" => error_description = Some(value.to_string()),
            _ => {}
        }
    }

    if state.as_deref() != Some(expected_state) {
        write_oauth_callback_response(
            &mut stream,
            "400 Bad Request",
            "OAuth state validation failed",
            "The callback state token did not match this session. Close this tab and retry in Chabeau.",
            OAuthCallbackVariant::Error,
        )
        .await?;
        return Err("OAuth callback state mismatch".into());
    }

    if let Err(err) = check_response_issuer(metadata, issuer.as_deref()) {
        write_oauth_callback_response(
            &mut stream,
            "400 Bad Request",
            "OAuth issuer validation failed",
            "The response did not come from the expected authorization server. Close this tab and retry in Chabeau.",
            OAuthCallbackVariant::Error,
        )
        .await?;
        return Err(err.into());
    }

    if let Some(error) = error {
        write_oauth_callback_response(
            &mut stream,
            "400 Bad Request",
            "OAuth authorization failed",
            "The identity provider rejected the authorization request. Close this tab and retry in Chabeau.",
            OAuthCallbackVariant::Error,
        )
        .await?;
        let detail = error_description.unwrap_or_default();
        return Err(format!("OAuth callback error: {error} {detail}").into());
    }

    let Some(code) = code else {
        write_oauth_callback_response(
            &mut stream,
            "400 Bad Request",
            "OAuth callback missing code",
            "The callback response did not include an authorization code. Close this tab and retry in Chabeau.",
            OAuthCallbackVariant::Error,
        )
        .await?;
        return Err("OAuth callback missing code".into());
    };

    write_oauth_callback_response(
        &mut stream,
        "200 OK",
        "You're signed in to Chabeau",
        "OAuth authorization completed successfully. Close this tab and return to Chabeau.",
        OAuthCallbackVariant::Success,
    )
    .await?;
    Ok(code)
}

async fn write_oauth_callback_response(
    stream: &mut tokio::net::TcpStream,
    status: &str,
    heading: &str,
    detail: &str,
    variant: OAuthCallbackVariant,
) -> Result<(), Box<dyn Error>> {
    let body = render_oauth_callback_page("Chabeau OAuth", heading, detail, variant);
    let response = format!(
        "HTTP/1.1 {status}\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
        body.len(),
        body
    );
    stream.write_all(response.as_bytes()).await?;
    stream.flush().await?;
    Ok(())
}

/// Says what is wrong according to an authorization server.
async fn describe_error(response: reqwest::Response) -> String {
    #[derive(serde::Deserialize)]
    struct OAuthError {
        error: String,
        error_description: Option<String>,
    }

    let status = response.status();
    let text = response.text().await.unwrap_or_default();
    match serde_json::from_str(&text) {
        Ok(OAuthError {
            error,
            error_description: Some(description),
        }) => format!("{description} ({error}, HTTP {status})"),
        Ok(OAuthError { error, .. }) => format!("{error} (HTTP {status})"),
        Err(_) if text.trim().is_empty() => format!("HTTP {status}"),
        Err(_) => format!("HTTP {status}: {text}"),
    }
}

async fn exchange_oauth_code(
    token_endpoint: &str,
    client: &OAuthClient,
    redirect_uri: &str,
    code: &str,
    code_verifier: &str,
    resource: &str,
) -> Result<OAuthTokenResponse, Box<dyn Error>> {
    let form_fields = [
        ("grant_type", "authorization_code"),
        ("redirect_uri", redirect_uri),
        ("code", code),
        ("code_verifier", code_verifier),
        ("resource", resource),
    ];
    let request = reqwest::Client::new().post(token_endpoint);
    let request = client.send_form(request, &form_fields);
    let response = request.send().await?;
    if !response.status().is_success() {
        let problem = describe_error(response).await;
        return Err(format!("OAuth token exchange failed: {problem}").into());
    }
    let token = response.json::<OAuthTokenResponse>().await?;
    Ok(token)
}

/// Lets the user sign in in the browser, and waits for the result. The listener receives
/// the response at the redirect URI. `open` shows the page to the user.
pub async fn authorize(
    discovery: &OAuthDiscovery,
    client: &OAuthClient,
    scope: Option<String>,
    listener: TcpListener,
    redirect_uri: &str,
    open: impl FnOnce(&reqwest::Url),
) -> Result<McpOAuthGrant, Box<dyn Error>> {
    let metadata = &discovery.metadata;
    let authorization_endpoint = metadata
        .authorization_endpoint
        .as_deref()
        .ok_or("OAuth metadata is missing authorization_endpoint.")?;
    validate_oauth_endpoint_url("authorization_endpoint", authorization_endpoint)?;
    let token_endpoint = metadata
        .token_endpoint
        .as_deref()
        .ok_or("OAuth metadata is missing token_endpoint.")?;
    validate_oauth_endpoint_url("token_endpoint", token_endpoint)?;

    let state = random_urlsafe(24)?;
    let code_verifier = random_urlsafe(64)?;
    let url = build_authorization_url(AuthorizationUrlParams {
        authorization_endpoint,
        client_id: Some(&client.id),
        redirect_uri,
        state: &state,
        code_challenge: &pkce_s256_challenge(&code_verifier),
        code_challenge_method: "S256",
        resource: &discovery.resource,
        scope: scope.as_deref(),
    })?;
    open(&url);

    let code = wait_for_oauth_callback(listener, &state, metadata).await?;
    let token = exchange_oauth_code(
        token_endpoint,
        client,
        redirect_uri,
        &code,
        &code_verifier,
        &discovery.resource,
    )
    .await?;
    let mut grant = McpOAuthGrant {
        access_token: String::new(),
        refresh_token: None,
        token_type: None,
        // The server only states the scope if it differs from the requested one.
        scope,
        expires_at_epoch_s: None,
        client_id: None,
        client_secret: None,
        client_auth_method: ClientAuthMethod::None,
        redirect_uri: Some(redirect_uri.to_owned()),
        authorization_endpoint: metadata.authorization_endpoint.clone(),
        token_endpoint: metadata.token_endpoint.clone(),
        revocation_endpoint: metadata.revocation_endpoint.clone(),
        issuer: metadata.issuer.clone(),
        resource: Some(discovery.resource.clone()),
    };
    client.add_to_grant(&mut grant);
    let now_epoch_s = current_unix_epoch_s().unwrap_or_default();
    Ok(apply_oauth_token_response(&grant, token, now_epoch_s))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    #[test]
    fn test_random_urlsafe_is_urlsafe() {
        let token = random_urlsafe(32).expect("random token generation should work");
        assert!(token
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || ch == '-' || ch == '_'));
        assert!(!token.contains('='));
    }

    #[test]
    fn test_random_urlsafe_propagates_rng_errors() {
        let token = random_urlsafe_with::<&'static str, _>(32, |_| Err("rng unavailable"));
        assert_eq!(
            token.expect_err("error should propagate"),
            "rng unavailable"
        );
    }

    #[test]
    fn test_pkce_s256_matches_rfc_example() {
        let verifier = "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk";
        let challenge = pkce_s256_challenge(verifier);
        assert_eq!(challenge, "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM");
    }

    #[test]
    fn test_build_authorization_url_includes_required_params() {
        let url = build_authorization_url(AuthorizationUrlParams {
            authorization_endpoint: "https://auth.example.com/authorize",
            client_id: Some("chabeau"),
            redirect_uri: "http://127.0.0.1:7777/oauth/callback",
            state: "state123",
            code_challenge: "challenge123",
            code_challenge_method: "S256",
            resource: "https://mcp.example.com",
            scope: None,
        })
        .expect("authorization URL should build");
        let params: std::collections::HashMap<String, String> =
            url.query_pairs().into_owned().collect();
        assert_eq!(params.get("response_type"), Some(&"code".to_string()));
        assert_eq!(params.get("client_id"), Some(&"chabeau".to_string()));
        assert_eq!(
            params.get("redirect_uri"),
            Some(&"http://127.0.0.1:7777/oauth/callback".to_string())
        );
        assert_eq!(params.get("state"), Some(&"state123".to_string()));
        assert_eq!(
            params.get("code_challenge"),
            Some(&"challenge123".to_string())
        );
        assert_eq!(
            params.get("code_challenge_method"),
            Some(&"S256".to_string())
        );
        assert_eq!(params["resource"], "https://mcp.example.com");
    }

    #[test]
    fn test_build_authorization_url_omits_empty_client_id() {
        let url = build_authorization_url(AuthorizationUrlParams {
            authorization_endpoint: "https://auth.example.com/authorize",
            client_id: None,
            redirect_uri: "http://127.0.0.1:7777/oauth/callback",
            state: "state123",
            code_challenge: "challenge123",
            code_challenge_method: "S256",
            resource: "https://mcp.example.com",
            scope: None,
        })
        .expect("authorization URL should build");
        let params: std::collections::HashMap<String, String> =
            url.query_pairs().into_owned().collect();
        assert!(!params.contains_key("client_id"));
    }

    #[test]
    fn test_build_authorization_url_includes_scope() {
        let url = build_authorization_url(AuthorizationUrlParams {
            authorization_endpoint: "https://auth.example.com/authorize",
            client_id: Some("chabeau"),
            redirect_uri: "http://127.0.0.1:7777/oauth/callback",
            state: "state123",
            code_challenge: "challenge123",
            code_challenge_method: "S256",
            resource: "https://mcp.example.com",
            scope: Some("mcp.read mcp.write"),
        })
        .expect("authorization URL should build");
        let params: std::collections::HashMap<String, String> =
            url.query_pairs().into_owned().collect();
        assert_eq!(params.get("scope"), Some(&"mcp.read mcp.write".to_string()));
    }

    #[test]
    fn test_oauth_grant_needs_refresh_with_safety_window() {
        assert!(oauth_grant_needs_refresh(Some(160), 100, 60));
        assert!(oauth_grant_needs_refresh(Some(100), 100, 60));
        assert!(!oauth_grant_needs_refresh(Some(161), 100, 60));
        assert!(!oauth_grant_needs_refresh(None, 100, 60));
    }

    #[test]
    fn test_apply_oauth_token_response_preserves_existing_refresh_token() {
        let grant = McpOAuthGrant {
            access_token: "old-access".to_string(),
            refresh_token: Some("existing-refresh".to_string()),
            token_type: Some("Bearer".to_string()),
            scope: Some("mcp.read".to_string()),
            expires_at_epoch_s: Some(10),
            client_id: Some("client-id".to_string()),
            client_secret: Some("client-secret".to_string()),
            client_auth_method: ClientAuthMethod::SecretPost,
            redirect_uri: Some("http://127.0.0.1/callback".to_string()),
            authorization_endpoint: Some("https://auth.example.com/authorize".to_string()),
            token_endpoint: Some("https://auth.example.com/token".to_string()),
            revocation_endpoint: Some("https://auth.example.com/revoke".to_string()),
            issuer: Some("https://auth.example.com".to_string()),
            resource: Some("https://mcp.example.com".to_string()),
        };
        let token = OAuthTokenResponse {
            access_token: "new-access".to_string(),
            token_type: None,
            expires_in: Some(120),
            refresh_token: None,
            scope: None,
        };

        let updated = apply_oauth_token_response(&grant, token, 1_000);
        assert_eq!(updated.access_token, "new-access");
        assert_eq!(updated.refresh_token.as_deref(), Some("existing-refresh"));
        assert_eq!(updated.expires_at_epoch_s, Some(1_120));
        assert_eq!(updated.client_id.as_deref(), Some("client-id"));
        assert_eq!(updated.client_secret.as_deref(), Some("client-secret"));
        assert_eq!(updated.client_auth_method, ClientAuthMethod::SecretPost);
    }

    #[test]
    fn test_refresh_token_response_deserializes_expected_fields() {
        let token: OAuthTokenResponse = serde_json::from_str(
            r#"{"access_token":"new-token","refresh_token":"new-refresh","expires_in":120}"#,
        )
        .expect("token response should deserialize");

        assert_eq!(token.access_token, "new-token");
        assert_eq!(token.refresh_token.as_deref(), Some("new-refresh"));
        assert_eq!(token.expires_in, Some(120));
    }

    #[test]
    fn test_validate_oauth_endpoint_url_accepts_https() {
        assert!(validate_oauth_endpoint_url(
            "authorization_endpoint",
            "https://auth.example.com/authorize"
        )
        .is_ok());
    }

    #[test]
    fn test_validate_oauth_endpoint_url_rejects_non_https_non_loopback_http() {
        let err = validate_oauth_endpoint_url("token_endpoint", "http://auth.example.com/token")
            .expect_err("non-loopback HTTP endpoint should be rejected");
        assert!(err
            .to_string()
            .contains("token_endpoint URL 'http://auth.example.com/token'"));
    }

    #[test]
    fn test_validate_oauth_endpoint_url_accepts_loopback_http_hosts() {
        assert!(validate_oauth_endpoint_url(
            "authorization_endpoint",
            "http://127.0.0.1:8080/authorize"
        )
        .is_ok());
        assert!(validate_oauth_endpoint_url(
            "authorization_endpoint",
            "http://127.1.2.3:8080/authorize"
        )
        .is_ok());
        assert!(validate_oauth_endpoint_url(
            "authorization_endpoint",
            "http://localhost:8080/authorize"
        )
        .is_ok());
        assert!(validate_oauth_endpoint_url(
            "authorization_endpoint",
            "http://[::1]:8080/authorize"
        )
        .is_ok());
    }

    #[test]
    fn test_validate_oauth_endpoint_url_rejects_malformed_url() {
        let err = validate_oauth_endpoint_url("token_endpoint", "not a url")
            .expect_err("malformed URL should be rejected");
        assert!(err
            .to_string()
            .contains("Invalid token_endpoint URL 'not a url'"));
    }

    #[test]
    fn test_validate_oauth_endpoint_url_accepts_case_insensitive_localhost() {
        assert!(validate_oauth_endpoint_url(
            "authorization_endpoint",
            "http://LOCALHOST:8080/authorize"
        )
        .is_ok());
    }

    /// Answers requests with prepared JSON, and with status 404 for other paths.
    pub(crate) struct MockServer {
        pub url: String,
        state: std::sync::Arc<std::sync::Mutex<MockState>>,
    }

    #[derive(Default)]
    struct MockState {
        answers: std::collections::HashMap<String, (u16, serde_json::Value)>,
        challenge: String,
        /// The path and body of each request.
        requests: Vec<(String, String)>,
    }

    impl MockServer {
        pub async fn start() -> Self {
            use tokio::io::{AsyncBufReadExt, BufReader};
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let url = format!("http://{}", listener.local_addr().unwrap());
            let state = std::sync::Arc::<std::sync::Mutex<MockState>>::default();
            let shared = state.clone();
            tokio::spawn(async move {
                while let Ok((stream, _)) = listener.accept().await {
                    let mut stream = BufReader::new(stream);
                    let (mut path, mut length) = (String::new(), 0);
                    loop {
                        let mut line = String::new();
                        stream.read_line(&mut line).await.unwrap();
                        if line.trim().is_empty() {
                            break;
                        }
                        if path.is_empty() {
                            path = line.split(' ').nth(1).unwrap().to_owned();
                        }
                        if let Some(value) =
                            line.to_ascii_lowercase().strip_prefix("content-length:")
                        {
                            length = value.trim().parse().unwrap();
                        }
                    }
                    let mut body = vec![0; length];
                    stream.read_exact(&mut body).await.unwrap();
                    let reply = {
                        let mut state = shared.lock().unwrap();
                        let body = String::from_utf8(body).unwrap();
                        // An answer can be for only one method of an MCP server.
                        let method = serde_json::from_str::<serde_json::Value>(&body)
                            .ok()
                            .and_then(|body| Some(format!("{path} {}", body["method"].as_str()?)));
                        let answer = method
                            .and_then(|key| state.answers.get(&key))
                            .or_else(|| state.answers.get(&path))
                            .cloned();
                        let (status, answer) = answer.unwrap_or((404, serde_json::json!({})));
                        state.requests.push((path, body));
                        let answer = answer.to_string();
                        format!(
                            "HTTP/1.1 {status} Status\r\nWWW-Authenticate: {}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{answer}",
                            state.challenge,
                            answer.len()
                        )
                    };
                    let _ = stream.write_all(reply.as_bytes()).await;
                }
            });
            Self { url, state }
        }

        pub fn set(&self, path: &str, status: u16, answer: serde_json::Value) {
            let mut state = self.state.lock().unwrap();
            state.answers.insert(path.to_owned(), (status, answer));
        }

        pub fn set_challenge(&self, challenge: String) {
            self.state.lock().unwrap().challenge = challenge;
        }

        pub fn paths(&self) -> Vec<String> {
            let state = self.state.lock().unwrap();
            state
                .requests
                .iter()
                .map(|(path, _)| path.clone())
                .collect()
        }

        pub fn bodies(&self) -> Vec<String> {
            let state = self.state.lock().unwrap();
            let requests = state.requests.iter();
            requests.map(|(_, body)| body.clone()).collect()
        }

        fn last_form(&self) -> std::collections::HashMap<String, String> {
            let state = self.state.lock().unwrap();
            let (_, body) = state.requests.last().unwrap();
            let url = reqwest::Url::parse(&format!("http://x/?{body}")).unwrap();
            url.query_pairs().into_owned().collect()
        }

        /// Describes an authorization server at this path.
        pub fn metadata(&self, path: &str) -> serde_json::Value {
            let issuer = format!("{}{path}", self.url);
            serde_json::json!({
                "issuer": issuer,
                "authorization_endpoint": format!("{issuer}/authorize"),
                "token_endpoint": format!("{issuer}/token"),
                "code_challenge_methods_supported": ["S256"],
                "token_endpoint_auth_methods_supported": ["client_secret_post"],
            })
        }

        pub fn config(&self) -> crate::core::config::data::McpServerConfig {
            serde_json::from_value(serde_json::json!({
                "id": "alpha",
                "display_name": "Alpha",
                "base_url": format!("{}/mcp", self.url),
            }))
            .unwrap()
        }
    }

    /// Signs in with a browser that answers with these additional parameters.
    async fn sign_in(mock: &MockServer, answer: String) -> Result<McpOAuthGrant, String> {
        let discovery = OAuthDiscovery {
            metadata: serde_json::from_value(mock.metadata("")).unwrap(),
            resource: format!("{}/mcp", mock.url),
            scopes: Vec::new(),
        };
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let redirect_uri = format!("http://{}/callback", listener.local_addr().unwrap());
        let scope = Some("read".to_owned());
        let open = |url: &reqwest::Url| {
            let query: std::collections::HashMap<_, _> = url.query_pairs().into_owned().collect();
            assert_eq!(query["resource"], format!("{}/mcp", mock.url));
            let state = &query["state"];
            let callback = format!("{}?state={state}&{answer}", query["redirect_uri"]);
            tokio::spawn(reqwest::get(callback));
        };
        let client = OAuthClient::new("client", "secret", &discovery.metadata).unwrap();
        authorize(&discovery, &client, scope, listener, &redirect_uri, open)
            .await
            .map_err(|err| err.to_string())
    }

    #[tokio::test]
    async fn tokens_are_requested_for_the_mcp_server() {
        let mock = MockServer::start().await;
        let resource = format!("{}/mcp", mock.url);
        let token = serde_json::json!({"access_token": "a", "refresh_token": "r"});
        mock.set("/token", 200, token);

        let grant = sign_in(&mock, format!("code=c&iss={}", mock.url)).await;
        let grant = grant.unwrap();
        assert_eq!(mock.last_form()["code"], "c");
        assert_eq!(mock.last_form()["resource"], resource);
        assert_eq!(mock.last_form()["client_secret"], "secret");
        assert_eq!(grant.scope.as_deref(), Some("read"));

        let store = McpTokenStore::new_in_memory();
        store.set_oauth_grant("alpha", &grant).unwrap();
        refresh_oauth_grant("alpha", &store).await.unwrap();
        assert_eq!(mock.last_form()["grant_type"], "refresh_token");
        assert_eq!(mock.last_form()["client_secret"], "secret");
        assert_eq!(mock.last_form()["resource"], resource);
    }

    #[tokio::test]
    async fn problems_are_shown_in_the_words_of_the_server() {
        let mock = MockServer::start().await;
        for (answer, expected) in [
            (
                serde_json::json!({"error": "invalid_client", "error_description": "Ask us."}),
                "failed: Ask us. (invalid_client, HTTP 400",
            ),
            (
                serde_json::json!({"error": "invalid_grant"}),
                "failed: invalid_grant (HTTP 400",
            ),
            (serde_json::json!(["?"]), "[\"?\"]"),
        ] {
            mock.set("/token", 400, answer);
            let err = sign_in(&mock, "code=c".to_owned()).await.unwrap_err();
            assert!(err.contains(expected), "{err}");
        }
    }

    #[tokio::test]
    async fn responses_from_other_authorization_servers_are_rejected() {
        let mock = MockServer::start().await;
        let answer = "code=c&error=secret&iss=https://other.example";
        let err = sign_in(&mock, answer.to_owned()).await.unwrap_err();
        assert!(err.contains("different authorization server"), "{err}");
        assert!(mock.paths().is_empty(), "the code must not be sent");
    }

    #[test]
    fn response_issuer_is_required_if_announced() {
        let mut metadata = OAuthMetadata {
            issuer: Some("https://a.example".into()),
            ..Default::default()
        };
        assert!(check_response_issuer(&metadata, None).is_ok());
        assert!(check_response_issuer(&metadata, Some("https://a.example/")).is_err());
        metadata.authorization_response_iss_parameter_supported = true;
        assert!(check_response_issuer(&metadata, None).is_err());
        assert!(check_response_issuer(&metadata, Some("https://a.example")).is_ok());
    }
}

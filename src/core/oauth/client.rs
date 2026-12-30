//! How Chabeau identifies itself to an authorization server.

use super::OAuthMetadata;
use crate::core::mcp_auth::McpOAuthGrant;
use reqwest::RequestBuilder;
use serde::{Deserialize, Serialize};
use std::error::Error;

/// How a client proves to the token endpoint who it is.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum ClientAuthMethod {
    /// Only states the ID.
    #[default]
    #[serde(rename = "none")]
    None,
    /// Sends the secret in the `Authorization` header.
    #[serde(rename = "client_secret_basic")]
    SecretBasic,
    /// Sends the secret as a form field.
    #[serde(rename = "client_secret_post")]
    SecretPost,
}

impl ClientAuthMethod {
    fn name(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::SecretBasic => "client_secret_basic",
            Self::SecretPost => "client_secret_post",
        }
    }

    /// Picks the first of these methods that the server supports.
    fn choose(metadata: &OAuthMetadata, methods: &[Self]) -> Result<Self, String> {
        let Some(supported) = &metadata.token_endpoint_auth_methods_supported else {
            return Ok(methods[0]);
        };
        let is_supported = |method: &&Self| supported.iter().any(|name| name == method.name());
        methods.iter().find(is_supported).copied().ok_or_else(|| {
            format!(
                "The authorization server only accepts sign-in methods that can't be used here: {}.",
                supported.join(", ")
            )
        })
    }
}

/// A registration with an authorization server.
#[derive(Clone, PartialEq, Eq)]
pub struct OAuthClient {
    pub id: String,
    secret: Option<String>,
    auth_method: ClientAuthMethod,
}

impl std::fmt::Debug for OAuthClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OAuthClient")
            .field("id", &self.id)
            .field("auth_method", &self.auth_method)
            .finish_non_exhaustive()
    }
}

impl OAuthClient {
    /// A client that is described by the document at this address. Returns `None` if the
    /// server doesn't support this, or not without a secret.
    pub(super) fn from_document(url: &str, metadata: &OAuthMetadata) -> Option<Self> {
        let auth_method = ClientAuthMethod::choose(metadata, &[ClientAuthMethod::None]).ok()?;
        metadata
            .client_id_metadata_document_supported
            .then(|| Self {
                id: url.to_owned(),
                secret: None,
                auth_method,
            })
    }

    /// A client that the user registered. The secret is optional.
    pub fn new(id: &str, secret: &str, metadata: &OAuthMetadata) -> Result<Self, String> {
        let auth_method = if secret.is_empty() {
            ClientAuthMethod::None
        } else {
            let methods = [ClientAuthMethod::SecretBasic, ClientAuthMethod::SecretPost];
            ClientAuthMethod::choose(metadata, &methods)?
        };
        Ok(Self {
            id: id.to_owned(),
            secret: (!secret.is_empty()).then(|| secret.to_owned()),
            auth_method,
        })
    }

    pub fn from_grant(grant: &McpOAuthGrant) -> Option<Self> {
        let id = grant.client_id.as_deref()?;
        (!id.trim().is_empty()).then(|| Self {
            id: id.to_owned(),
            secret: grant.client_secret.clone(),
            auth_method: grant.client_auth_method,
        })
    }

    pub fn has_secret(&self) -> bool {
        self.secret.is_some()
    }

    pub(super) fn add_to_grant(&self, grant: &mut McpOAuthGrant) {
        grant.client_id = Some(self.id.clone());
        grant.client_secret = self.secret.clone();
        grant.client_auth_method = self.auth_method;
    }

    /// Adds a form to a request, with what the server needs to recognize the client.
    pub fn send_form(&self, request: RequestBuilder, fields: &[(&str, &str)]) -> RequestBuilder {
        let secret = self.secret.as_deref().unwrap_or_default();
        let mut fields = fields.to_vec();
        let request = match self.auth_method {
            ClientAuthMethod::SecretBasic => {
                request.basic_auth(form_encoded(&self.id), Some(form_encoded(secret)))
            }
            ClientAuthMethod::SecretPost => {
                fields.extend([("client_id", self.id.as_str()), ("client_secret", secret)]);
                request
            }
            ClientAuthMethod::None => {
                fields.push(("client_id", &self.id));
                request
            }
        };
        request.form(&fields)
    }
}

/// The ID and the secret are encoded before they go into the header (RFC 6749, 2.3.1).
fn form_encoded(text: &str) -> String {
    let mut url = reqwest::Url::parse("http://localhost").expect("valid URL");
    url.query_pairs_mut().append_key_only(text);
    url.query().unwrap_or_default().to_owned()
}

#[derive(Deserialize)]
struct Registration {
    client_id: String,
    #[serde(default)]
    client_secret: Option<String>,
    #[serde(default)]
    token_endpoint_auth_method: Option<ClientAuthMethod>,
}

/// Registers Chabeau with an authorization server that lets anyone do this.
pub async fn register_oauth_client(
    registration_endpoint: &str,
    metadata: &OAuthMetadata,
    redirect_uri: &str,
) -> Result<OAuthClient, Box<dyn Error>> {
    let methods = [
        ClientAuthMethod::None,
        ClientAuthMethod::SecretBasic,
        ClientAuthMethod::SecretPost,
    ];
    let requested = ClientAuthMethod::choose(metadata, &methods)?;
    let payload = serde_json::json!({
        "client_name": "chabeau",
        "application_type": "native",
        "redirect_uris": [redirect_uri],
        "grant_types": ["authorization_code", "refresh_token"],
        "response_types": ["code"],
        "token_endpoint_auth_method": requested,
    });
    let response = reqwest::Client::new()
        .post(registration_endpoint)
        .json(&payload)
        .send()
        .await?;
    if !response.status().is_success() {
        let problem = super::describe_error(response).await;
        return Err(format!("Automatic registration failed: {problem}").into());
    }
    let registration = response.json::<Registration>().await?;
    let secret = registration.client_secret.filter(|s| !s.is_empty());
    // The server may assign another method than the requested one.
    let auth_method = match registration.token_endpoint_auth_method {
        Some(method) => method,
        None if secret.is_none() => requested,
        // Some servers provide a secret, but don't accept it.
        None => {
            let methods = [
                ClientAuthMethod::SecretBasic,
                ClientAuthMethod::SecretPost,
                ClientAuthMethod::None,
            ];
            ClientAuthMethod::choose(metadata, &methods)?
        }
    };
    if auth_method != ClientAuthMethod::None && secret.is_none() {
        return Err("the server didn't provide a client secret".into());
    }
    Ok(OAuthClient {
        id: registration.client_id,
        secret: secret.filter(|_| auth_method != ClientAuthMethod::None),
        auth_method,
    })
}

#[cfg(test)]
mod tests {
    use super::super::tests::MockServer;
    use super::*;
    use serde_json::json;

    fn metadata(methods: Option<&[&str]>) -> OAuthMetadata {
        let methods = methods.map(|names| names.iter().map(|name| name.to_string()).collect());
        OAuthMetadata {
            token_endpoint_auth_methods_supported: methods,
            ..OAuthMetadata::default()
        }
    }

    fn request(client: &OAuthClient) -> (Option<String>, String) {
        let request = reqwest::Client::new().post("http://localhost");
        let request = client.send_form(request, &[("a", "b")]).build().unwrap();
        let header = request.headers().get("authorization");
        let body = request.body().and_then(|body| body.as_bytes()).unwrap();
        (
            header.map(|value| value.to_str().unwrap().to_owned()),
            String::from_utf8(body.to_vec()).unwrap(),
        )
    }

    #[test]
    fn secrets_are_sent_the_way_the_server_supports() {
        let basic = "client_secret_basic";
        let post = "client_secret_post";
        // "a:b" and "s c/" are encoded, as the colon separates them.
        let header = "Basic YSUzQWI6cytjJTJG";
        for (methods, expected_header, expected_body) in [
            (None, Some(header), "a=b"),
            (Some(&[post, basic][..]), Some(header), "a=b"),
            (
                Some(&["none", post]),
                None,
                "a=b&client_id=a%3Ab&client_secret=s+c%2F",
            ),
        ] {
            let client = OAuthClient::new("a:b", "s c/", &metadata(methods)).unwrap();
            let (header, body) = request(&client);
            assert_eq!(header.as_deref(), expected_header);
            assert_eq!(body, expected_body);
        }

        let client = OAuthClient::new("id", "", &metadata(Some(&[basic]))).unwrap();
        assert_eq!(request(&client), (None, "a=b&client_id=id".to_owned()));
        let err = OAuthClient::new("id", "s", &metadata(Some(&["private_key_jwt"]))).unwrap_err();
        assert!(err.contains("private_key_jwt"), "{err}");
        let client = OAuthClient::new("id", "hidden", &metadata(None)).unwrap();
        assert!(!format!("{client:?}").contains("hidden"));
    }

    #[tokio::test]
    async fn registration_uses_the_method_that_the_server_assigns() {
        use ClientAuthMethod::{None as Public, SecretBasic, SecretPost};
        let basic: &[&str] = &["client_secret_basic"];
        let mock = MockServer::start().await;
        let endpoint = format!("{}/register", mock.url);
        for (methods, answer, requested, expected) in [
            (None, json!({}), "none", Some(Public)),
            (
                Some(&["none"][..]),
                json!({"client_secret": "s"}),
                "none",
                Some(Public),
            ),
            (
                None,
                json!({"client_secret": "s"}),
                "none",
                Some(SecretBasic),
            ),
            (
                None,
                json!({"client_secret": "s", "token_endpoint_auth_method": "none"}),
                "none",
                Some(Public),
            ),
            (
                None,
                json!({"client_secret": "s", "token_endpoint_auth_method": "client_secret_post"}),
                "none",
                Some(SecretPost),
            ),
            (
                Some(basic),
                json!({"client_secret": "s"}),
                "client_secret_basic",
                Some(SecretBasic),
            ),
            (Some(basic), json!({}), "client_secret_basic", None),
        ] {
            let mut answer = answer;
            answer["client_id"] = "id".into();
            mock.set("/register", 201, answer);
            let metadata = metadata(methods);
            let client = register_oauth_client(&endpoint, &metadata, "http://127.0.0.1/").await;
            let body: serde_json::Value =
                serde_json::from_str(mock.bodies().last().unwrap()).unwrap();
            assert_eq!(body["token_endpoint_auth_method"], requested);
            assert_eq!(client.ok().map(|client| client.auth_method), expected);
        }
    }
}

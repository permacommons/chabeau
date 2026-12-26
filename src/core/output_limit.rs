//! Output token limits for protocols that require one in every request.
//!
//! The limit is the model's own maximum, read from the provider's model endpoint
//! and remembered while Chabeau runs.

use std::collections::HashMap;
use std::sync::{LazyLock, Mutex, PoisonError};
use std::time::Duration;

use crate::api::adapters::{AdapterKind, FALLBACK_MAX_TOKENS};
use crate::api::{ChatRequest, ModelInfo};
use crate::utils::url::construct_api_url;

const LOOKUP_TIMEOUT: Duration = Duration::from_secs(5);

/// Limits by base URL and model. Holds the fallback for models whose maximum
/// could not be read, so that a failing lookup delays only one request.
static KNOWN_LIMITS: LazyLock<Mutex<HashMap<(String, String), i64>>> =
    LazyLock::new(Default::default);

/// Sets the limit of a request that has none, if the protocol requires it.
pub(crate) async fn fill_required_limit(
    client: &reqwest::Client,
    base_url: &str,
    api_key: &str,
    auth_mode: &str,
    adapter: AdapterKind,
    request: &mut ChatRequest,
) {
    if request.max_tokens.is_some() || !adapter.adapter().requires_max_tokens() {
        return;
    }
    let key = (base_url.to_string(), request.model.clone());
    let known = KNOWN_LIMITS
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .get(&key)
        .copied();
    let limit = match known {
        Some(limit) => limit,
        None => {
            let limit = fetch_limit(client, base_url, api_key, auth_mode, &request.model)
                .await
                .unwrap_or_else(|| {
                    tracing::warn!(model = %request.model, "unknown output limit, using fallback");
                    FALLBACK_MAX_TOKENS
                });
            KNOWN_LIMITS
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .insert(key, limit);
            limit
        }
    };
    request.max_tokens = Some(limit);
}

async fn fetch_limit(
    client: &reqwest::Client,
    base_url: &str,
    api_key: &str,
    auth_mode: &str,
    model: &str,
) -> Option<i64> {
    let mut url = reqwest::Url::parse(&construct_api_url(base_url, "models")).ok()?;
    url.path_segments_mut().ok()?.push(model);
    let response = crate::utils::auth::provider_request(
        client,
        reqwest::Method::GET,
        url.into(),
        auth_mode,
        api_key,
    )
    .ok()?
    .timeout(LOOKUP_TIMEOUT)
    .send()
    .await
    .ok()?
    .error_for_status()
    .ok()?;
    let info: ModelInfo = response.json().await.ok()?;
    info.max_tokens.filter(|limit| *limit > 0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::ChatMessage;
    use crate::utils::test_utils::{mock_http_ok, reply_to_mock_http_get};
    use tokio::net::TcpListener;

    fn request(max_tokens: Option<i64>) -> ChatRequest {
        ChatRequest {
            model: "vendor/model".into(),
            messages: vec![ChatMessage::user("Hi")],
            stream: true,
            tools: Vec::new(),
            max_tokens,
            temperature: None,
            stop: None,
            cache_prompt: false,
            include_usage: false,
            media_as_files: false,
            effort: None,
            show_thinking: false,
        }
    }

    async fn fill(base_url: &str, adapter: AdapterKind, request: &mut ChatRequest) {
        let client = reqwest::Client::new();
        fill_required_limit(&client, base_url, "key", "anthropic", adapter, request).await;
    }

    #[tokio::test]
    async fn limit_is_looked_up_once_per_model() {
        for (reply, expected) in [
            (
                mock_http_ok(
                    "application/json",
                    r#"{"id":"vendor/model","max_tokens":128000}"#,
                ),
                128_000,
            ),
            (
                mock_http_ok(
                    "application/json",
                    r#"{"id":"vendor/model","max_tokens":null}"#,
                ),
                FALLBACK_MAX_TOKENS,
            ),
            (
                "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".into(),
                FALLBACK_MAX_TOKENS,
            ),
        ] {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let base_url = format!("http://{}/v1", listener.local_addr().unwrap());
            // Answers one request, then stops listening.
            let server =
                tokio::spawn(async move { reply_to_mock_http_get(&listener, &reply).await });
            for _ in 0..2 {
                let mut request = request(None);
                fill(&base_url, AdapterKind::AnthropicMessages, &mut request).await;
                assert_eq!(request.max_tokens, Some(expected));
            }
            let headers = server.await.unwrap();
            assert!(
                headers.starts_with("GET /v1/models/vendor%2Fmodel HTTP/1.1"),
                "{headers}"
            );
        }
    }

    #[tokio::test]
    async fn given_and_optional_limits_are_left_alone() {
        let unreachable = "http://127.0.0.1:9/v1";
        let mut given = request(Some(16));
        fill(unreachable, AdapterKind::AnthropicMessages, &mut given).await;
        assert_eq!(given.max_tokens, Some(16));

        let mut optional = request(None);
        fill(
            unreachable,
            AdapterKind::OpenaiChatCompletions,
            &mut optional,
        )
        .await;
        assert_eq!(optional.max_tokens, None);
    }
}

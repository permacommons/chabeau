//! What Chabeau finds out from providers about their models, remembered while it
//! runs.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{LazyLock, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use reqwest::{Method, RequestBuilder};

use crate::api::adapters::{AdapterKind, FALLBACK_MAX_TOKENS};
use crate::api::models::fetch_models_for_provider;
use crate::api::{ChatRequest, ModelInfo};
use crate::core::provider_quirks::documents_usage_requests;
use crate::utils::auth::provider_request;
use crate::utils::url::construct_api_url;

/// How long a request waits for a lookup.
const LOOKUP_TIMEOUT: Duration = Duration::from_secs(5);
const BACKGROUND_TIMEOUT: Duration = Duration::from_secs(10);

/// A base URL and a model.
type Key = (String, String);

#[derive(Default)]
struct Findings {
    /// Entries of model lists. `None` if the provider doesn't list the model.
    models: HashMap<Key, Option<ModelInfo>>,
    /// Lookups in the background, which aren't repeated even if they fail.
    attempted: HashSet<Key>,
    /// Holds the fallback for models whose maximum could not be read, so that a
    /// failing lookup delays only one request.
    output_limits: HashMap<Key, i64>,
    /// Models whose thinking the provider refused to show.
    hidden_thinking: HashSet<Key>,
    /// Whether providers accept requests for the usage of a stream, by base URL.
    usage_requests: HashMap<String, bool>,
}

static FINDINGS: LazyLock<Mutex<Findings>> = LazyLock::new(Default::default);

/// Changes when a lookup in the background ends, whose result may be on screen.
static GENERATION: AtomicU64 = AtomicU64::new(0);

fn findings() -> MutexGuard<'static, Findings> {
    FINDINGS.lock().unwrap_or_else(PoisonError::into_inner)
}

pub(crate) fn generation() -> u64 {
    GENERATION.load(Ordering::Acquire)
}

/// Keeps a model list, whatever it was fetched for.
pub(crate) fn remember_models(base_url: &str, models: &[ModelInfo]) {
    let mut findings = findings();
    for info in models {
        let key = (base_url.to_owned(), info.id.clone());
        findings.models.insert(key, Some(info.clone()));
    }
}

/// Whether the provider accepts requests for the usage of a stream, if known.
pub(crate) fn accepts_usage_requests(base_url: &str) -> Option<bool> {
    let known = findings().usage_requests.get(base_url).copied();
    known.or_else(|| documents_usage_requests(base_url).then_some(true))
}

pub(crate) fn remember_usage_requests(base_url: &str, are_accepted: bool) {
    let mut findings = findings();
    let requests = &mut findings.usage_requests;
    requests.insert(base_url.to_owned(), are_accepted);
}

/// A model, and how to reach its provider.
#[derive(Clone)]
pub(crate) struct ModelTarget {
    pub client: reqwest::Client,
    pub base_url: String,
    pub api_key: String,
    pub auth_mode: String,
    pub adapter: AdapterKind,
    pub model: String,
}

impl ModelTarget {
    fn key(&self) -> Key {
        (self.base_url.clone(), self.model.clone())
    }

    pub(crate) fn request(
        &self,
        method: Method,
        url: String,
    ) -> Result<RequestBuilder, &'static reqwest::Error> {
        provider_request(&self.client, method, url, &self.auth_mode, &self.api_key)
    }

    /// Reads from the model's entry in the model list. `None` if the list isn't
    /// known, or doesn't have the model.
    pub(crate) fn read_info<T>(&self, read: impl FnOnce(&ModelInfo) -> T) -> Option<T> {
        let findings = findings();
        findings.models.get(&self.key())?.as_ref().map(read)
    }

    /// Fetches the model list, unless it is known whether it has the model.
    pub(crate) async fn look_up(&self) {
        self.look_up_within(LOOKUP_TIMEOUT).await;
    }

    async fn look_up_within(&self, timeout: Duration) {
        if findings().models.contains_key(&self.key()) {
            return;
        }
        let lookup = fetch_models_for_provider(
            &self.client,
            &self.base_url,
            &self.api_key,
            &self.auth_mode,
            None,
        );
        match tokio::time::timeout(timeout, lookup).await {
            Ok(Ok(_)) => {
                findings().models.entry(self.key()).or_default();
            }
            Ok(Err(error)) => tracing::warn!(%error, "could not look up the model"),
            Err(_) => tracing::warn!("looking up the model timed out"),
        }
    }

    /// Like `look_up`, but in the background, and only once.
    pub(crate) fn look_up_in_background(self) {
        let mut findings = findings();
        if findings.models.contains_key(&self.key()) || !findings.attempted.insert(self.key()) {
            return;
        }
        drop(findings);
        tokio::spawn(async move {
            self.look_up_within(BACKGROUND_TIMEOUT).await;
            GENERATION.fetch_add(1, Ordering::Release);
        });
    }

    pub(crate) fn hides_thinking(&self) -> bool {
        findings().hidden_thinking.contains(&self.key())
    }

    pub(crate) fn remember_hidden_thinking(&self) {
        findings().hidden_thinking.insert(self.key());
    }

    /// Sets the output limit of a request that has none, if the protocol requires
    /// it. The limit is the model's own maximum.
    pub(crate) async fn fill_required_limit(&self, request: &mut ChatRequest) {
        if request.max_tokens.is_some() || !self.adapter.adapter().requires_max_tokens() {
            return;
        }
        let known = findings().output_limits.get(&self.key()).copied();
        let limit = match known {
            Some(limit) => limit,
            None => {
                let limit = self.fetch_output_limit().await.unwrap_or_else(|| {
                    tracing::warn!(model = %self.model, "unknown output limit, using fallback");
                    FALLBACK_MAX_TOKENS
                });
                findings().output_limits.insert(self.key(), limit);
                limit
            }
        };
        request.max_tokens = Some(limit);
    }

    async fn fetch_output_limit(&self) -> Option<i64> {
        let mut url = reqwest::Url::parse(&construct_api_url(&self.base_url, "models")).ok()?;
        url.path_segments_mut().ok()?.push(&self.model);
        let response = self
            .request(Method::GET, url.into())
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
            max_tokens,
            ..Default::default()
        }
    }

    async fn fill(base_url: &str, adapter: AdapterKind, request: &mut ChatRequest) {
        let target = ModelTarget {
            client: reqwest::Client::new(),
            base_url: base_url.into(),
            api_key: "key".into(),
            auth_mode: "anthropic".into(),
            adapter,
            model: request.model.clone(),
        };
        target.fill_required_limit(request).await;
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

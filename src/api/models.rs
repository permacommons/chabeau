use crate::api::ModelsResponse;
use crate::core::image_generation::ImageGenerationProtocol;
use crate::utils::url::construct_api_url;

/// Fetch provider models. Anthropic authentication uses a shared client with
/// same-origin redirects. Bearer authentication uses the supplied client.
pub async fn fetch_models(
    client: &reqwest::Client,
    base_url: &str,
    api_key: &str,
    auth_mode: &str,
) -> Result<ModelsResponse, Box<dyn std::error::Error>> {
    fetch_models_for_provider(client, base_url, api_key, auth_mode, None).await
}

pub async fn fetch_models_for_provider(
    client: &reqwest::Client,
    base_url: &str,
    api_key: &str,
    auth_mode: &str,
    image_protocol: Option<ImageGenerationProtocol>,
) -> Result<ModelsResponse, Box<dyn std::error::Error>> {
    let endpoint = image_protocol
        .map(ImageGenerationProtocol::models_endpoint)
        .unwrap_or("models");
    let models_url = construct_api_url(base_url, endpoint);
    let request = crate::utils::auth::provider_request(
        client,
        reqwest::Method::GET,
        models_url,
        auth_mode,
        api_key,
    )?;

    let response = request.send().await?;

    if !response.status().is_success() {
        let status = response.status();
        let error_text = response
            .text()
            .await
            .unwrap_or_else(|_| "Unknown error".to_string());
        return Err(format!("API request failed with status {status}: {error_text}").into());
    }

    let mut models_response = response.json::<ModelsResponse>().await?;
    if let Some(image_protocol) = image_protocol {
        image_protocol.annotate_models(&mut models_response.data);
    }
    Ok(models_response)
}

pub fn sort_models(models: &mut [crate::api::ModelInfo]) {
    // Sort models by creation date (newest first), then by ID for consistent display
    models.sort_by(|a, b| {
        // First sort by creation date (newest first)
        // Handle both created (OpenAI-style) and created_at (Anthropic-style) fields
        match (&a.created, &b.created, &a.created_at, &b.created_at) {
            // Both have created (OpenAI-style)
            (Some(a_created), Some(b_created), _, _) => b_created.cmp(a_created),
            // Only a has created
            (Some(_), None, _, _) => std::cmp::Ordering::Less,
            // Only b has created
            (None, Some(_), _, _) => std::cmp::Ordering::Greater,
            // Neither has created, check created_at (Anthropic-style)
            (None, None, Some(a_created_at), Some(b_created_at)) => {
                // For Anthropic, we want newest first, so we reverse the comparison
                b_created_at.cmp(a_created_at)
            }
            // Only a has created_at
            (None, None, Some(_), None) => std::cmp::Ordering::Less,
            // Only b has created_at
            (None, None, None, Some(_)) => std::cmp::Ordering::Greater,
            // Neither has any creation date, fall back to ID sorting
            (None, None, None, None) => b.id.cmp(&a.id), // Reverse for newest first
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::utils::test_utils::reply_to_mock_http_get;
    use std::time::Duration;
    use tokio::net::TcpListener;

    #[tokio::test]
    async fn api_key_redirects_are_limited_to_the_original_origin() {
        const MODELS: &str = "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 11\r\nConnection: close\r\n\r\n{\"data\":[]}";
        for (auth_mode, same_origin, follow) in [
            ("anthropic", false, false),
            ("anthropic", true, true),
            ("openai", false, true),
        ] {
            let origin = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let other = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let base_url = format!("http://{}/v1", origin.local_addr().unwrap());
            let location = if same_origin {
                "/redirected".into()
            } else {
                format!("http://{}/redirected", other.local_addr().unwrap())
            };
            let redirect = format!(
                "HTTP/1.1 307 Temporary Redirect\r\nLocation: {location}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            );
            let server = tokio::spawn(async move {
                let first = reply_to_mock_http_get(&origin, &redirect).await;
                let destination = if same_origin { &origin } else { &other };
                let second = tokio::time::timeout(
                    Duration::from_secs(2),
                    reply_to_mock_http_get(destination, MODELS),
                )
                .await
                .ok();
                (first, second)
            });
            let client = reqwest::Client::builder()
                .no_proxy()
                .timeout(Duration::from_secs(5))
                .build()
                .unwrap();
            let result = fetch_models(&client, &base_url, "test-key", auth_mode).await;
            let (first, second) = server.await.unwrap();
            assert_eq!(first.contains("x-api-key:"), auth_mode == "anthropic");
            assert_eq!(
                second.is_some(),
                follow,
                "unexpected redirect for {auth_mode} (same origin: {same_origin})"
            );
            assert_eq!(result.is_ok(), follow);
            if let Some(headers) = second {
                assert_eq!(headers.contains("x-api-key:"), auth_mode == "anthropic");
                assert!(!headers.contains("authorization:"));
            }
        }
    }
    #[tokio::test]
    async fn fetch_models_for_provider_requests_all_and_parses_image_metadata() {
        use crate::api::ModelKind;
        use crate::utils::test_utils::reply_to_mock_http_get;
        use std::time::Duration;
        use tokio::net::TcpListener;

        let response_body = r#"{"data":[{"id":"venice-sd35","type":"image","model_spec":{"name":"Stable Diffusion 3.5","description":"Fast image model"}},{"id":"llama-3","type":"text"},{"id":"tts-model","type":"tts"}]}"#;
        let reply = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            response_body.len(),
            response_body
        );
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base_url = format!("http://{}/v1", listener.local_addr().unwrap());
        let server = tokio::spawn(async move { reply_to_mock_http_get(&listener, &reply).await });
        let client = reqwest::Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(5))
            .build()
            .unwrap();

        let response = fetch_models_for_provider(
            &client,
            &base_url,
            "test-key",
            "openai",
            Some(ImageGenerationProtocol::Venice),
        )
        .await
        .expect("models");
        let headers = server.await.unwrap();
        assert!(
            headers.starts_with("GET /v1/models?type=all HTTP/1.1"),
            "{headers}"
        );
        assert_eq!(response.data.len(), 3);
        let image = response
            .data
            .iter()
            .find(|m| m.id == "venice-sd35")
            .unwrap();
        assert_eq!(image.kind(), ModelKind::Image);
        assert_eq!(image.spec_name(), Some("Stable Diffusion 3.5"));
        assert_eq!(image.description(), Some("Fast image model"));
        assert_eq!(
            response
                .data
                .iter()
                .find(|m| m.id == "llama-3")
                .unwrap()
                .kind(),
            ModelKind::Chat
        );
        assert_eq!(
            response
                .data
                .iter()
                .find(|m| m.id == "tts-model")
                .unwrap()
                .kind(),
            ModelKind::Other
        );
    }

    #[tokio::test]
    async fn openai_model_discovery_classifies_image_models_by_id() {
        use crate::api::ModelKind;
        use crate::utils::test_utils::reply_to_mock_http_get;
        use std::time::Duration;
        use tokio::net::TcpListener;

        let response_body = r#"{"data":[{"id":"gpt-image-2.6-flare","created":3},{"id":"gpt-5","created":2},{"id":"dall-e-3","created":1}]}"#;
        let reply = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            response_body.len(),
            response_body
        );
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base_url = format!("http://{}/v1", listener.local_addr().unwrap());
        let server = tokio::spawn(async move { reply_to_mock_http_get(&listener, &reply).await });
        let client = reqwest::Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(5))
            .build()
            .unwrap();

        let response = fetch_models_for_provider(
            &client,
            &base_url,
            "test-key",
            "openai",
            Some(ImageGenerationProtocol::OpenAiImages),
        )
        .await
        .expect("models");
        let headers = server.await.unwrap();
        assert!(headers.starts_with("GET /v1/models HTTP/1.1"), "{headers}");
        let kind = |id: &str| {
            response
                .data
                .iter()
                .find(|model| model.id == id)
                .unwrap()
                .kind()
        };
        assert_eq!(kind("gpt-image-2.6-flare"), ModelKind::Image);
        assert_eq!(kind("dall-e-3"), ModelKind::Image);
        assert_eq!(kind("gpt-5"), ModelKind::Chat);
    }

    #[tokio::test]
    async fn openrouter_model_discovery_fetches_text_and_image_models() {
        use crate::api::ModelKind;
        use crate::utils::test_utils::reply_to_mock_http_get;
        use std::time::Duration;
        use tokio::net::TcpListener;

        let response_body = r#"{"data":[
            {"id":"openai/gpt-image-2.6-sunburst","name":"GPT Image 2.6","description":"Image model","created":2,"architecture":{"output_modalities":["image"]}},
            {"id":"openai/gpt-5","name":"GPT-5","description":"Chat model","created":1,"architecture":{"output_modalities":["text"]}},
            {"id":"openai/embed","architecture":{"output_modalities":["embeddings"]}}
        ]}"#;
        let reply = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            response_body.len(),
            response_body
        );
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base_url = format!("http://{}/v1", listener.local_addr().unwrap());
        let server = tokio::spawn(async move { reply_to_mock_http_get(&listener, &reply).await });
        let client = reqwest::Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(5))
            .build()
            .unwrap();

        let response = fetch_models_for_provider(
            &client,
            &base_url,
            "test-key",
            "openai",
            Some(ImageGenerationProtocol::OpenRouterImages),
        )
        .await
        .expect("models");
        let headers = server.await.unwrap();
        assert!(
            headers.starts_with("GET /v1/models?output_modalities=text,image HTTP/1.1"),
            "{headers}"
        );
        let model = |id: &str| response.data.iter().find(|model| model.id == id).unwrap();
        assert_eq!(
            model("openai/gpt-image-2.6-sunburst").kind(),
            ModelKind::Image
        );
        assert_eq!(
            model("openai/gpt-image-2.6-sunburst")
                .display_name
                .as_deref(),
            Some("GPT Image 2.6")
        );
        assert_eq!(
            model("openai/gpt-image-2.6-sunburst").description(),
            Some("Image model")
        );
        assert_eq!(model("openai/gpt-5").kind(), ModelKind::Chat);
        assert_eq!(model("openai/embed").kind(), ModelKind::Other);
    }
}

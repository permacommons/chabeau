//! Image-generation request types and provider transport helpers.

use serde::Deserialize;
use serde_json::json;
use tokio_util::sync::CancellationToken;

use crate::api::ModelInfo;
use crate::core::chat_stream::format_api_error;
use crate::core::image::{decode_image_bytes, parse_data_uri_image, ImageAttachment};
use crate::utils::auth::provider_request;
use crate::utils::url::construct_api_url;

/// Provider protocol used for image-generation requests.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ImageGenerationProtocol {
    Venice,
    #[serde(rename = "openai-images")]
    OpenAiImages,
    #[serde(rename = "openrouter-images")]
    OpenRouterImages,
}

impl ImageGenerationProtocol {
    /// Query path used to fetch chat and image models for this provider.
    pub fn models_endpoint(self) -> &'static str {
        match self {
            Self::Venice => "models?type=all",
            Self::OpenAiImages => "models",
            Self::OpenRouterImages => "models?output_modalities=text,image",
        }
    }

    /// Apply provider-specific model metadata not present in the API response.
    pub fn annotate_models(self, models: &mut [ModelInfo]) {
        if self != Self::OpenAiImages {
            return;
        }
        for model in models {
            if model.model_type.is_none()
                && model.architecture.is_none()
                && is_openai_image_model_id(&model.id)
            {
                model.model_type = Some("image".to_string());
            }
        }
    }
}

fn is_openai_image_model_id(id: &str) -> bool {
    let id = id.trim().to_ascii_lowercase();
    id.starts_with("gpt-image") || id.starts_with("chatgpt-image") || id.starts_with("dall-e")
}

/// Parameters for one image-generation request.
pub struct ImageGenerationParams {
    pub client: reqwest::Client,
    pub base_url: String,
    pub api_key: String,
    pub auth_mode: String,
    pub protocol: ImageGenerationProtocol,
    pub model: String,
    pub prompt: String,
    pub cancel_token: CancellationToken,
    pub stream_id: u64,
}

/// Send a description-only image-generation request to the selected provider.
pub async fn request_image_generation(
    params: &ImageGenerationParams,
) -> Result<Vec<ImageAttachment>, String> {
    match params.protocol {
        ImageGenerationProtocol::Venice => request_venice_image(params).await,
        ImageGenerationProtocol::OpenAiImages => request_openai_image(params).await,
        ImageGenerationProtocol::OpenRouterImages => request_openrouter_image(params).await,
    }
}

async fn request_json_image_generation(
    params: &ImageGenerationParams,
    endpoint: &str,
    body: &serde_json::Value,
) -> Result<String, String> {
    let url = construct_api_url(&params.base_url, endpoint);
    let request = provider_request(
        &params.client,
        reqwest::Method::POST,
        url,
        &params.auth_mode,
        &params.api_key,
    )
    .map_err(|err| err.to_string())?;

    let response = request
        .json(body)
        .send()
        .await
        .map_err(|err| err.to_string())?;
    let status = response.status();
    let payload = response.text().await.map_err(|err| err.to_string())?;
    if !status.is_success() {
        return Err(format_api_error(&payload));
    }
    Ok(payload)
}

async fn request_venice_image(
    params: &ImageGenerationParams,
) -> Result<Vec<ImageAttachment>, String> {
    let body = json!({
        "model": params.model,
        "prompt": params.prompt,
        "format": "png",
    });
    let payload = request_json_image_generation(params, "image/generate", &body).await?;
    decode_venice_image_response(&payload, &params.model)
}

fn openai_image_request_body(model: &str, prompt: &str) -> serde_json::Value {
    let mut body = json!({
        "model": model,
        "prompt": prompt,
    });
    if model.trim().to_ascii_lowercase().starts_with("dall-e") {
        body["response_format"] = json!("b64_json");
    } else {
        body["output_format"] = json!("png");
    }
    body
}

async fn request_openai_image(
    params: &ImageGenerationParams,
) -> Result<Vec<ImageAttachment>, String> {
    let body = openai_image_request_body(&params.model, &params.prompt);
    let payload = request_json_image_generation(params, "images/generations", &body).await?;
    decode_openai_compatible_image_response(&payload, &params.model)
}

async fn request_openrouter_image(
    params: &ImageGenerationParams,
) -> Result<Vec<ImageAttachment>, String> {
    let body = json!({
        "model": params.model,
        "prompt": params.prompt,
        "response_format": "b64_json",
    });
    let payload = request_json_image_generation(params, "images", &body).await?;
    decode_openai_compatible_image_response(&payload, &params.model)
}

#[derive(Deserialize)]
struct OpenAiImageResponse {
    #[serde(default)]
    data: Vec<OpenAiImageItem>,
    #[serde(default)]
    output_format: Option<String>,
}

#[derive(Deserialize)]
struct OpenAiImageItem {
    #[serde(default)]
    b64_json: Option<String>,
    #[serde(default)]
    url: Option<String>,
    #[serde(default)]
    media_type: Option<String>,
}

fn mime_type_for_image_format(format: &str) -> &'static str {
    match format
        .trim()
        .trim_start_matches('.')
        .to_ascii_lowercase()
        .as_str()
    {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "webp" => "image/webp",
        "gif" => "image/gif",
        "svg" | "svg+xml" => "image/svg+xml",
        _ => "image/png",
    }
}

fn decode_inline_image(raw: &str, mime: &str, alt: &str) -> Option<ImageAttachment> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let attachment = if trimmed
        .get(..5)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("data:"))
    {
        parse_data_uri_image(trimmed, Some(alt))
    } else {
        Some(ImageAttachment::new(mime, trimmed).with_alt(alt))
    }?;
    decode_image_bytes(&attachment).ok().map(|_| attachment)
}

fn decode_openai_compatible_image_response(
    payload: &str,
    model: &str,
) -> Result<Vec<ImageAttachment>, String> {
    let parsed: OpenAiImageResponse =
        serde_json::from_str(payload).map_err(|err| format!("Invalid image response: {err}"))?;
    let default_mime = parsed
        .output_format
        .as_deref()
        .map(mime_type_for_image_format)
        .unwrap_or("image/png");
    let alt = format!("generated with {model}");
    let mut images = Vec::new();
    let mut saw_url = false;
    for item in parsed.data {
        let Some(raw) = item
            .b64_json
            .as_deref()
            .filter(|value| !value.trim().is_empty())
        else {
            if item
                .url
                .as_deref()
                .is_some_and(|url| !url.trim().is_empty())
            {
                saw_url = true;
            }
            continue;
        };
        let mime = item
            .media_type
            .as_deref()
            .map(str::trim)
            .filter(|mime| mime.to_ascii_lowercase().starts_with("image/"))
            .unwrap_or(default_mime);
        if let Some(attachment) = decode_inline_image(raw, mime, &alt) {
            images.push(attachment);
        }
    }
    if images.is_empty() {
        if saw_url {
            return Err("Image response returned a URL instead of inline image data.".to_string());
        }
        return Err("Image response contained no valid images.".to_string());
    }
    Ok(images)
}

#[derive(Deserialize)]
struct ImageGenerationResponse {
    #[serde(default)]
    images: Vec<String>,
}

fn decode_venice_image_response(
    payload: &str,
    model: &str,
) -> Result<Vec<ImageAttachment>, String> {
    let parsed: ImageGenerationResponse =
        serde_json::from_str(payload).map_err(|err| format!("Invalid image response: {err}"))?;
    let alt = format!("generated with {model}");
    let mut images = Vec::new();
    for raw in parsed.images {
        if let Some(attachment) = decode_inline_image(&raw, "image/png", &alt) {
            images.push(attachment);
        }
    }
    if images.is_empty() {
        return Err("Image response contained no valid images.".to_string());
    }
    Ok(images)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::utils::test_utils::test_png_attachment;

    #[test]
    fn decodes_base64_and_data_uri_images() {
        let image = test_png_attachment(32, 16);
        let payload = serde_json::json!({
            "id": "req-1",
            "images": [
                image.data,
                format!("data:image/png;base64,{}", test_png_attachment(8, 8).data),
                "",
            ],
            "timing": {}
        })
        .to_string();
        let images = decode_venice_image_response(&payload, "venice-sd35").expect("images");
        assert_eq!(images.len(), 2);
        assert_eq!(images[0].mime_type, "image/png");
        assert_eq!(images[0].alt.as_deref(), Some("generated with venice-sd35"));
        assert_eq!(images[1].mime_type, "image/png");
    }

    #[test]
    fn rejects_empty_invalid_or_invalid_base64_images() {
        assert!(decode_venice_image_response(r#"{"images":[]}"#, "m").is_err());
        assert!(decode_venice_image_response(r#"{"images":["!!not-base64!!"]}"#, "m").is_err());
        assert!(decode_venice_image_response("not json", "m").is_err());
    }

    #[test]
    fn request_body_is_description_only_and_requests_png() {
        let body = serde_json::json!({
            "model": "venice-sd35",
            "prompt": "a quiet canal",
            "format": "png",
        });
        assert_eq!(body.as_object().unwrap().len(), 3);
    }
    #[tokio::test]
    async fn sends_description_only_request_and_decodes_response() {
        use crate::utils::test_utils::mock_json_http;

        let image = test_png_attachment(16, 16);
        let payload = serde_json::json!({
            "id": "generate-image-1",
            "images": [image.data],
            "timing": {}
        })
        .to_string();
        let payload: &'static str = Box::leak(payload.into_boxed_str());
        let (base_url, server) = mock_json_http("application/json", payload).await;
        let params = ImageGenerationParams {
            client: reqwest::Client::new(),
            base_url,
            api_key: "test-key".into(),
            auth_mode: "openai".into(),
            protocol: ImageGenerationProtocol::Venice,
            model: "venice-sd35".into(),
            prompt: "a quiet canal".into(),
            cancel_token: CancellationToken::new(),
            stream_id: 7,
        };

        let images = request_image_generation(&params)
            .await
            .expect("image response");
        let (headers, body) = server.await.expect("server");
        assert!(headers.starts_with("POST /v1/image/generate HTTP/1.1"));
        assert_eq!(body["model"], "venice-sd35");
        assert_eq!(body["prompt"], "a quiet canal");
        assert_eq!(body["format"], "png");
        assert_eq!(body.as_object().unwrap().len(), 3);
        assert_eq!(images.len(), 1);
        assert_eq!(images[0].mime_type, "image/png");
        assert_eq!(images[0].alt.as_deref(), Some("generated with venice-sd35"));
    }

    #[test]
    fn openai_image_request_body_requests_png_or_dall_e_base64() {
        let gpt = openai_image_request_body("gpt-image-2.6-flare", "a quiet canal");
        assert_eq!(gpt["output_format"], "png");
        assert!(gpt.get("response_format").is_none());
        assert_eq!(gpt.as_object().unwrap().len(), 3);

        let dall_e = openai_image_request_body("dall-e-3", "a quiet canal");
        assert_eq!(dall_e["response_format"], "b64_json");
        assert!(dall_e.get("output_format").is_none());
        assert_eq!(dall_e.as_object().unwrap().len(), 3);
    }

    #[test]
    fn decodes_openai_compatible_base64_and_media_type() {
        let image = test_png_attachment(32, 16);
        let payload = serde_json::json!({
            "created": 1,
            "output_format": "png",
            "data": [{"b64_json": image.data}],
        })
        .to_string();
        let images =
            decode_openai_compatible_image_response(&payload, "gpt-image-1").expect("images");
        assert_eq!(images.len(), 1);
        assert_eq!(images[0].mime_type, "image/png");
        assert_eq!(images[0].alt.as_deref(), Some("generated with gpt-image-1"));

        let payload = serde_json::json!({
            "data": [{"b64_json": test_png_attachment(8, 8).data, "media_type": "image/webp"}],
        })
        .to_string();
        let images =
            decode_openai_compatible_image_response(&payload, "openrouter/model").expect("images");
        assert_eq!(images[0].mime_type, "image/webp");

        let url_only = r#"{"data":[{"url":"https://example.com/image.png"}]}"#;
        let error = decode_openai_compatible_image_response(url_only, "m").unwrap_err();
        assert!(error.contains("URL"));
        assert!(decode_openai_compatible_image_response(r#"{"data":[]}"#, "m").is_err());
        assert!(decode_openai_compatible_image_response("not json", "m").is_err());
    }

    #[tokio::test]
    async fn openai_protocol_posts_images_generations() {
        use crate::utils::test_utils::mock_json_http;

        let image = test_png_attachment(16, 16);
        let payload = serde_json::json!({
            "created": 1,
            "output_format": "png",
            "data": [{"b64_json": image.data}],
        })
        .to_string();
        let payload: &'static str = Box::leak(payload.into_boxed_str());
        let (base_url, server) = mock_json_http("application/json", payload).await;
        let params = ImageGenerationParams {
            client: reqwest::Client::new(),
            base_url,
            api_key: "test-key".into(),
            auth_mode: "openai".into(),
            protocol: ImageGenerationProtocol::OpenAiImages,
            model: "gpt-image-2.6-flare".into(),
            prompt: "a quiet canal".into(),
            cancel_token: CancellationToken::new(),
            stream_id: 8,
        };

        let images = request_image_generation(&params)
            .await
            .expect("image response");
        let (headers, body) = server.await.expect("server");
        assert!(headers.starts_with("POST /v1/images/generations HTTP/1.1"));
        assert_eq!(body["model"], "gpt-image-2.6-flare");
        assert_eq!(body["prompt"], "a quiet canal");
        assert_eq!(body["output_format"], "png");
        assert_eq!(images.len(), 1);
        assert_eq!(
            images[0].alt.as_deref(),
            Some("generated with gpt-image-2.6-flare")
        );
    }

    #[tokio::test]
    async fn openrouter_protocol_posts_images_and_decodes_media_type() {
        use crate::utils::test_utils::mock_json_http;

        let image = test_png_attachment(16, 16);
        let payload = serde_json::json!({
            "created": 1,
            "data": [{"b64_json": image.data, "media_type": "image/png"}],
        })
        .to_string();
        let payload: &'static str = Box::leak(payload.into_boxed_str());
        let (base_url, server) = mock_json_http("application/json", payload).await;
        let params = ImageGenerationParams {
            client: reqwest::Client::new(),
            base_url,
            api_key: "test-key".into(),
            auth_mode: "openai".into(),
            protocol: ImageGenerationProtocol::OpenRouterImages,
            model: "openai/gpt-image-2.6-sunburst".into(),
            prompt: "a quiet canal".into(),
            cancel_token: CancellationToken::new(),
            stream_id: 9,
        };

        let images = request_image_generation(&params)
            .await
            .expect("image response");
        let (headers, body) = server.await.expect("server");
        assert!(headers.starts_with("POST /v1/images HTTP/1.1"));
        assert_eq!(body["model"], "openai/gpt-image-2.6-sunburst");
        assert_eq!(body["prompt"], "a quiet canal");
        assert_eq!(body["response_format"], "b64_json");
        assert!(body.get("output_format").is_none());
        assert_eq!(images.len(), 1);
        assert_eq!(images[0].mime_type, "image/png");
    }
}

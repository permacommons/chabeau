//! Image-generation request types and provider transport helpers.

use serde::Deserialize;
use serde_json::json;
use tokio_util::sync::CancellationToken;

use base64::Engine as _;

use crate::api::{ModelArchitecture, ModelInfo};
use crate::core::chat_stream::format_api_error;
use crate::core::image::{
    decode_image_bytes, inspect_image_bytes, parse_data_uri_image, ImageAttachment,
};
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

    /// Whether a listed model accepts source images for editing.
    pub fn supports_editing(self, model: &ModelInfo) -> bool {
        match self {
            Self::Venice => is_venice_edit_model(model),
            Self::OpenAiImages => {
                is_openai_image_model_id(&model.id) && !is_dall_e_model_id(&model.id)
            }
            Self::OpenRouterImages => {
                model.kind().is_image()
                    && model
                        .architecture
                        .as_ref()
                        .is_some_and(ModelArchitecture::accepts_images)
            }
        }
    }

    /// Whether a listed model can only edit existing images.
    pub fn requires_source_image(self, model: &ModelInfo) -> bool {
        self == Self::Venice && is_venice_edit_model(model)
    }
}

/// Venice lists its editing models separately from text-to-image models.
fn is_venice_edit_model(model: &ModelInfo) -> bool {
    model
        .model_type
        .as_deref()
        .is_some_and(|kind| kind.trim().eq_ignore_ascii_case("inpaint"))
}

fn is_openai_image_model_id(id: &str) -> bool {
    let id = id.trim().to_ascii_lowercase();
    id.starts_with("gpt-image") || id.starts_with("chatgpt-image") || id.starts_with("dall-e")
}

fn is_dall_e_model_id(id: &str) -> bool {
    id.trim().to_ascii_lowercase().starts_with("dall-e")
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
    /// Source images to edit; empty for text-to-image requests.
    pub input_images: Vec<ImageAttachment>,
    pub cancel_token: CancellationToken,
    pub stream_id: u64,
}

const MAX_ALT_PROMPT_CHARS: usize = 80;

/// Describe a generated image by its prompt and model.
fn image_alt(params: &ImageGenerationParams) -> String {
    let prompt = params
        .prompt
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    let mut excerpt: String = prompt.chars().take(MAX_ALT_PROMPT_CHARS).collect();
    if excerpt.len() < prompt.len() {
        excerpt.push('…');
    }
    let verb = if params.input_images.is_empty() {
        "generated"
    } else {
        "edited"
    };
    format!("{excerpt} ({verb} with {})", params.model)
}

/// Send an image request to the selected provider. The provider edits
/// `input_images` when present and otherwise generates from the prompt alone.
pub async fn request_image_generation(
    params: &ImageGenerationParams,
) -> Result<Vec<ImageAttachment>, String> {
    let images = match params.protocol {
        ImageGenerationProtocol::Venice if !params.input_images.is_empty() => {
            request_venice_edit(params).await
        }
        ImageGenerationProtocol::Venice => request_venice_image(params).await,
        ImageGenerationProtocol::OpenAiImages => request_openai_image(params).await,
        ImageGenerationProtocol::OpenRouterImages => request_openrouter_image(params).await,
    }?;
    let alt = image_alt(params);
    Ok(images
        .into_iter()
        .map(|image| image.with_alt(alt.clone()))
        .collect())
}

async fn send_image_request(
    params: &ImageGenerationParams,
    endpoint: &str,
    body: &serde_json::Value,
) -> Result<Vec<u8>, String> {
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
    let payload = response.bytes().await.map_err(|err| err.to_string())?;
    if !status.is_success() {
        return Err(format_api_error(&String::from_utf8_lossy(&payload)));
    }
    Ok(payload.into())
}

async fn request_json_image_generation(
    params: &ImageGenerationParams,
    endpoint: &str,
    body: &serde_json::Value,
) -> Result<String, String> {
    let payload = send_image_request(params, endpoint, body).await?;
    String::from_utf8(payload).map_err(|err| format!("Invalid image response: {err}"))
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
    decode_venice_image_response(&payload)
}

/// Venice has separate endpoints for single- and multi-image edits, which name
/// the model field differently and answer with raw image bytes.
fn venice_edit_request(params: &ImageGenerationParams) -> (&'static str, serde_json::Value) {
    match params.input_images.as_slice() {
        [image] => (
            "image/edit",
            json!({
                "model": params.model,
                "prompt": params.prompt,
                "image": image.compact_data(),
                "output_format": "png",
            }),
        ),
        images => (
            "image/multi-edit",
            json!({
                "modelId": params.model,
                "prompt": params.prompt,
                "images": images
                    .iter()
                    .map(ImageAttachment::compact_data)
                    .collect::<Vec<_>>(),
                "output_format": "png",
            }),
        ),
    }
}

async fn request_venice_edit(
    params: &ImageGenerationParams,
) -> Result<Vec<ImageAttachment>, String> {
    let (endpoint, body) = venice_edit_request(params);
    let bytes = send_image_request(params, endpoint, &body).await?;
    let info = inspect_image_bytes(&bytes, "")
        .map_err(|_| "Image response contained no valid images.".to_string())?;
    Ok(vec![ImageAttachment::from_encoded_with_info(
        info.format.mime_type(),
        base64::prelude::BASE64_STANDARD.encode(&bytes),
        None,
        info,
    )])
}

fn openai_image_request_body(model: &str, prompt: &str) -> serde_json::Value {
    let mut body = json!({
        "model": model,
        "prompt": prompt,
    });
    if is_dall_e_model_id(model) {
        body["response_format"] = json!("b64_json");
    } else {
        body["output_format"] = json!("png");
    }
    body
}

async fn request_openai_image(
    params: &ImageGenerationParams,
) -> Result<Vec<ImageAttachment>, String> {
    let mut body = openai_image_request_body(&params.model, &params.prompt);
    let endpoint = if params.input_images.is_empty() {
        "images/generations"
    } else {
        body["images"] = params
            .input_images
            .iter()
            .map(|image| json!({ "image_url": image.to_data_uri() }))
            .collect();
        "images/edits"
    };
    let payload = request_json_image_generation(params, endpoint, &body).await?;
    decode_openai_compatible_image_response(&payload)
}

async fn request_openrouter_image(
    params: &ImageGenerationParams,
) -> Result<Vec<ImageAttachment>, String> {
    let mut body = json!({
        "model": params.model,
        "prompt": params.prompt,
        "response_format": "b64_json",
    });
    if !params.input_images.is_empty() {
        body["input_references"] = params
            .input_images
            .iter()
            .map(|image| {
                json!({
                    "type": "image_url",
                    "image_url": { "url": image.to_data_uri() },
                })
            })
            .collect();
    }
    let payload = request_json_image_generation(params, "images", &body).await?;
    decode_openai_compatible_image_response(&payload)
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

fn decode_inline_image(raw: &str, mime: &str) -> Option<ImageAttachment> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let attachment = if trimmed
        .get(..5)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("data:"))
    {
        parse_data_uri_image(trimmed, None)
    } else {
        Some(ImageAttachment::new(mime, trimmed))
    }?;
    decode_image_bytes(&attachment).ok().map(|_| attachment)
}

fn decode_openai_compatible_image_response(payload: &str) -> Result<Vec<ImageAttachment>, String> {
    let parsed: OpenAiImageResponse =
        serde_json::from_str(payload).map_err(|err| format!("Invalid image response: {err}"))?;
    let default_mime = parsed
        .output_format
        .as_deref()
        .map(mime_type_for_image_format)
        .unwrap_or("image/png");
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
        if let Some(attachment) = decode_inline_image(raw, mime) {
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

fn decode_venice_image_response(payload: &str) -> Result<Vec<ImageAttachment>, String> {
    let parsed: ImageGenerationResponse =
        serde_json::from_str(payload).map_err(|err| format!("Invalid image response: {err}"))?;
    let mut images = Vec::new();
    for raw in parsed.images {
        if let Some(attachment) = decode_inline_image(&raw, "image/png") {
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
        let images = decode_venice_image_response(&payload).expect("images");
        assert_eq!(images.len(), 2);
        assert_eq!(images[0].mime_type, "image/png");
        assert_eq!(images[1].mime_type, "image/png");
    }

    #[test]
    fn rejects_empty_invalid_or_invalid_base64_images() {
        assert!(decode_venice_image_response(r#"{"images":[]}"#).is_err());
        assert!(decode_venice_image_response(r#"{"images":["!!not-base64!!"]}"#).is_err());
        assert!(decode_venice_image_response("not json").is_err());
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
            input_images: Vec::new(),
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
        assert_eq!(
            images[0].alt.as_deref(),
            Some("a quiet canal (generated with venice-sd35)")
        );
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
        let images = decode_openai_compatible_image_response(&payload).expect("images");
        assert_eq!(images.len(), 1);
        assert_eq!(images[0].mime_type, "image/png");

        let payload = serde_json::json!({
            "data": [{"b64_json": test_png_attachment(8, 8).data, "media_type": "image/webp"}],
        })
        .to_string();
        let images = decode_openai_compatible_image_response(&payload).expect("images");
        assert_eq!(images[0].mime_type, "image/webp");

        let url_only = r#"{"data":[{"url":"https://example.com/image.png"}]}"#;
        let error = decode_openai_compatible_image_response(url_only).unwrap_err();
        assert!(error.contains("URL"));
        assert!(decode_openai_compatible_image_response(r#"{"data":[]}"#).is_err());
        assert!(decode_openai_compatible_image_response("not json").is_err());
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
            input_images: Vec::new(),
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
            Some("a quiet canal (generated with gpt-image-2.6-flare)")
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
            input_images: Vec::new(),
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

    fn edit_params(
        protocol: ImageGenerationProtocol,
        base_url: String,
        model: &str,
        input_images: Vec<ImageAttachment>,
    ) -> ImageGenerationParams {
        ImageGenerationParams {
            client: reqwest::Client::new(),
            base_url,
            api_key: "test-key".into(),
            auth_mode: "openai".into(),
            protocol,
            model: model.into(),
            prompt: "make the\nsky red".into(),
            input_images,
            cancel_token: CancellationToken::new(),
            stream_id: 0,
        }
    }

    #[tokio::test]
    async fn json_protocols_send_source_images_as_data_uris() {
        use crate::utils::test_utils::{mock_json_http, test_jpeg_attachment};

        let sources = vec![test_png_attachment(8, 8), test_jpeg_attachment()];
        let png_uri = format!("data:image/png;base64,{}", sources[0].data);
        let jpeg_uri = format!("data:image/jpeg;base64,{}", sources[1].data);
        for (protocol, path, field, expected) in [
            (
                ImageGenerationProtocol::OpenAiImages,
                "/v1/images/edits",
                "images",
                json!([{"image_url": png_uri}, {"image_url": jpeg_uri}]),
            ),
            (
                ImageGenerationProtocol::OpenRouterImages,
                "/v1/images",
                "input_references",
                json!([
                    {"type": "image_url", "image_url": {"url": png_uri}},
                    {"type": "image_url", "image_url": {"url": jpeg_uri}},
                ]),
            ),
        ] {
            let edited = test_png_attachment(16, 16);
            let payload = json!({"data": [{"b64_json": edited.data}]}).to_string();
            let (base_url, server) = mock_json_http("application/json", payload).await;
            let params = edit_params(protocol, base_url, "gpt-image-2.6-flare", sources.clone());
            let images = request_image_generation(&params).await.expect("edit");
            let (headers, body) = server.await.expect("server");
            assert!(
                headers.starts_with(&format!("POST {path} HTTP/1.1")),
                "{headers}"
            );
            assert_eq!(body[field], expected);
            assert_eq!(body["prompt"], "make the\nsky red");
            assert_eq!(images[0].data, edited.data);
            assert_eq!(
                images[0].alt.as_deref(),
                Some("make the sky red (edited with gpt-image-2.6-flare)")
            );
        }
    }

    #[tokio::test]
    async fn venice_edits_pick_endpoint_and_decode_binary_responses() {
        use crate::utils::test_utils::{mock_json_http, test_webp_attachment};

        let edited = test_webp_attachment();
        let bytes = decode_image_bytes(&edited).expect("bytes");
        let source = test_png_attachment(8, 8);
        for (count, path, model_field) in [
            (1, "/v1/image/edit", "model"),
            (2, "/v1/image/multi-edit", "modelId"),
        ] {
            let (base_url, server) = mock_json_http("image/webp", bytes.clone()).await;
            let params = edit_params(
                ImageGenerationProtocol::Venice,
                base_url,
                "firered-image-edit",
                vec![source.clone(); count],
            );
            let images = request_image_generation(&params).await.expect("edit");
            let (headers, body) = server.await.expect("server");
            assert!(
                headers.starts_with(&format!("POST {path} HTTP/1.1")),
                "{headers}"
            );
            assert_eq!(body[model_field], "firered-image-edit");
            assert_eq!(body["output_format"], "png");
            if count == 1 {
                assert_eq!(body["image"], source.data);
            } else {
                assert_eq!(body["images"], json!([source.data, source.data]));
            }
            assert_eq!(images.len(), 1);
            assert_eq!(images[0].mime_type, "image/webp");
            assert_eq!(images[0].data, edited.data);
        }

        let (base_url, server) = mock_json_http("application/json", "{}").await;
        let params = edit_params(
            ImageGenerationProtocol::Venice,
            base_url,
            "firered-image-edit",
            vec![source],
        );
        let error = request_image_generation(&params).await.unwrap_err();
        assert!(error.contains("no valid images"), "{error}");
        server.await.expect("server");
    }

    #[test]
    fn edit_support_follows_provider_metadata() {
        let model = |value: serde_json::Value| -> ModelInfo {
            serde_json::from_value(value).expect("model")
        };
        let venice = ImageGenerationProtocol::Venice;
        let edit = model(json!({"id": "flux-2-max-edit", "type": "inpaint"}));
        let generate = model(json!({"id": "flux-2-max", "type": "image"}));
        assert!(venice.supports_editing(&edit) && venice.requires_source_image(&edit));
        assert!(!venice.supports_editing(&generate) && !venice.requires_source_image(&generate));

        let openai = ImageGenerationProtocol::OpenAiImages;
        let gpt_image = model(json!({"id": "gpt-image-2.6-flare"}));
        assert!(openai.supports_editing(&gpt_image) && !openai.requires_source_image(&gpt_image));
        assert!(!openai.supports_editing(&model(json!({"id": "dall-e-3"}))));
        assert!(!openai.supports_editing(&model(json!({"id": "gpt-5"}))));

        let openrouter = ImageGenerationProtocol::OpenRouterImages;
        for (input, output, expected) in [
            (json!(["text", "image"]), json!(["image"]), true),
            (json!(["text"]), json!(["image"]), false),
            (json!(["text", "image"]), json!(["text"]), false),
        ] {
            let listed = model(json!({
                "id": "vendor/model",
                "architecture": {"input_modalities": input, "output_modalities": output},
            }));
            assert_eq!(openrouter.supports_editing(&listed), expected);
        }
    }
}

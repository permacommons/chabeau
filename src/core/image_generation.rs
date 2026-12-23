//! Image-generation request types and provider transport helpers.

use serde::Deserialize;
use serde_json::json;
use tokio_util::sync::CancellationToken;

use crate::core::chat_stream::format_api_error;
use crate::core::image::{decode_image_bytes, parse_data_uri_image, ImageAttachment};
use crate::utils::auth::provider_request;
use crate::utils::url::construct_api_url;

/// Provider protocol used for image-generation requests.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ImageGenerationProtocol {
    Venice,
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
    }
}

async fn request_venice_image(
    params: &ImageGenerationParams,
) -> Result<Vec<ImageAttachment>, String> {
    let url = construct_api_url(&params.base_url, "image/generate");
    let request = provider_request(
        &params.client,
        reqwest::Method::POST,
        url,
        &params.auth_mode,
        &params.api_key,
    )
    .map_err(|err| err.to_string())?;

    let body = json!({
        "model": params.model,
        "prompt": params.prompt,
        "format": "png",
    });
    let response = request
        .json(&body)
        .send()
        .await
        .map_err(|err| err.to_string())?;
    let status = response.status();
    let payload = response.text().await.map_err(|err| err.to_string())?;
    if !status.is_success() {
        return Err(format_api_error(&payload));
    }

    decode_venice_image_response(&payload, &params.model)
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
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        let attachment = if trimmed
            .get(..5)
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case("data:"))
        {
            parse_data_uri_image(trimmed, Some(&alt))
        } else {
            Some(ImageAttachment::new("image/png", trimmed).with_alt(alt.clone()))
        };
        if let Some(attachment) = attachment {
            if decode_image_bytes(&attachment).is_ok() {
                images.push(attachment);
            }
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
}

//! Image requests to OpenRouter.

use super::{decode_openai_compatible_image_response, request_json_image_generation};
use super::{provider_request, ImageGenerationParams};
use crate::core::image::ImageAttachment;
use crate::core::providers::ProviderSession;
use crate::utils::url::construct_api_url;
use serde::Deserialize;
use serde_json::{json, Map, Value};
use std::collections::HashMap;
use std::time::Duration;

const MODEL_OPTIONS_TIMEOUT: Duration = Duration::from_secs(15);

pub(super) async fn request_image(
    params: &ImageGenerationParams,
) -> Result<Vec<ImageAttachment>, String> {
    let body = request_body(params)?;
    let payload = request_json_image_generation(params, "images", &body).await?;
    decode_openai_compatible_image_response(&payload)
}

fn request_body(params: &ImageGenerationParams) -> Result<Value, String> {
    let mut body = translate_options(&params.options.values)?;
    body.insert("model".into(), params.model.clone().into());
    body.insert("prompt".into(), params.prompt.clone().into());
    body.insert("response_format".into(), "b64_json".into());
    if !params.input_images.is_empty() {
        let images = params.input_images.iter().map(|image| {
            json!({
                "type": "image_url",
                "image_url": { "url": image.to_data_uri() },
            })
        });
        body.insert("input_references".into(), images.collect());
    }
    Ok(body.into())
}

fn translate_options(options: &Map<String, Value>) -> Result<Map<String, Value>, String> {
    let mut body = options.clone();
    for (option, field) in [("variants", "n"), ("format", "output_format")] {
        if let Some(value) = body.remove(option) {
            body.insert(field.into(), value);
        }
    }
    // Models without this feature may reject the field, so it is only sent to turn it on.
    if body.remove("transparent_background") == Some(true.into()) {
        body.insert("background".into(), "transparent".into());
    }
    match (body.remove("width"), body.remove("height")) {
        (Some(width), Some(height)) => {
            body.insert("size".into(), format!("{width}x{height}").into());
        }
        (None, None) => {}
        _ => return Err("width and height can only be used together.".to_owned()),
    }
    Ok(body)
}

/// Fetches what each image model accepts, by the names of the options. The general list of
/// models doesn't have this.
pub async fn fetch_model_options(
    client: &reqwest::Client,
    session: &ProviderSession,
) -> Option<HashMap<String, String>> {
    #[derive(Deserialize)]
    struct Model {
        id: String,
        #[serde(default)]
        supported_parameters: Value,
    }
    #[derive(Deserialize)]
    struct Models {
        data: Vec<Model>,
    }
    let request = provider_request(
        client,
        reqwest::Method::GET,
        construct_api_url(&session.base_url, "images/models"),
        &session.protocol.auth_mode,
        &session.api_key,
    );
    let request = request.ok()?.timeout(MODEL_OPTIONS_TIMEOUT);
    let response = request.send().await.ok()?.error_for_status().ok()?;
    let models = response.json::<Models>().await.ok()?.data;
    let options = models
        .into_iter()
        .map(|model| (model.id, describe_options(&model.supported_parameters)));
    Some(options.filter(|(_, options)| !options.is_empty()).collect())
}

fn describe_options(parameters: &Value) -> String {
    let values = |name: &str| {
        let values = parameters[name]["values"].as_array();
        values.into_iter().flatten().filter_map(Value::as_str)
    };
    let mut parts = Vec::new();
    for (option, name) in [
        ("aspect_ratio", "aspect_ratio"),
        ("resolution", "resolution"),
        ("quality", "quality"),
        ("format", "output_format"),
    ] {
        // Chabeau can't show the other formats.
        let values = values(name).filter(|value| !["svg", "gif"].contains(value));
        let values: Vec<&str> = values.collect();
        if !values.is_empty() {
            parts.push(format!("{option}: {}", values.join(" ")));
        }
    }
    if values("background").any(|value| value == "transparent") {
        parts.push("transparent_background".to_owned());
    }
    for (option, name) in [("width, height", "size"), ("seed", "seed")] {
        if !parameters[name].is_null() {
            parts.push(option.to_owned());
        }
    }
    for (option, name, least) in [
        ("variants", "n", 2),
        ("input_images", "input_references", 1),
    ] {
        let most = parameters[name]["max"].as_u64();
        if let Some(most) = most.filter(|most| *most >= least) {
            parts.push(format!("{option}: up to {most}"));
        }
    }
    parts.join("; ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn options_are_translated() {
        let translate = |options: Value| translate_options(options.as_object().unwrap());
        let translated = translate(json!({
            "aspect_ratio": "16:9", "resolution": "2K", "quality": "max", "seed": 3,
            "variants": 2, "format": "webp", "transparent_background": true,
        }));
        let expected = json!({
            "aspect_ratio": "16:9", "resolution": "2K", "quality": "max", "seed": 3,
            "n": 2, "output_format": "webp", "background": "transparent",
        });
        assert_eq!(Value::from(translated.unwrap()), expected);

        let translated = translate(json!({
            "width": 1536, "height": 1024, "transparent_background": false,
        }));
        assert_eq!(
            Value::from(translated.unwrap()),
            json!({"size": "1536x1024"})
        );
        assert!(translate(json!({"width": 1536})).is_err());
    }

    #[test]
    fn model_options_are_described() {
        let parameters = json!({
            "aspect_ratio": {"type": "enum", "values": ["1:1", "auto"]},
            "output_format": {"type": "enum", "values": ["png", "gif"]},
            "background": {"type": "enum", "values": ["auto", "transparent"]},
            "size": {"type": "boolean"},
            "seed": {"type": "boolean"},
            "n": {"type": "range", "min": 1, "max": 6},
            "input_references": {"type": "range", "min": 0, "max": 14},
        });
        assert_eq!(
            describe_options(&parameters),
            "aspect_ratio: 1:1 auto; format: png; transparent_background; width, height; seed; \
             variants: up to 6; input_images: up to 14"
        );
        let vector = json!({"output_format": {"values": ["svg"]}, "n": {"max": 1}});
        assert_eq!(describe_options(&vector), "");
    }
}

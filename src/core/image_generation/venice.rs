//! Image requests to Venice, and the options that only Venice has.

use super::{decode_inline_image, request_json_image_generation, send_image_request};
use super::{ImageGenerationParams, ModelInfo};
use crate::core::image::{decode_image_bytes, inspect_image_bytes, ImageAttachment};
use serde::Deserialize;
use serde_json::{json, Map, Value};

/// The option whose images are given as ids, which the caller has to look up.
pub const STYLE_REFERENCES: &str = "style_references";
const STYLE_PRESET: &str = "style_preset";

/// Options that also apply to edits. The others are only for new images.
const EDIT_OPTIONS: [&str; 7] = [
    "aspect_ratio",
    "resolution",
    "quality",
    "format",
    "transparent_background",
    "enhance_prompt",
    "disable_prompt_optimization_thinking",
];

/// What a request to Venice contains besides the model, the prompt and source images.
#[derive(Debug, Clone, Default)]
pub struct VeniceImageSettings {
    /// Whether Venice blurs adult content.
    pub safe_mode: bool,
    /// Options as described by [`options_schema`].
    pub options: Map<String, Value>,
    /// The images of the `style_references` option, in the same order.
    pub style_references: Vec<ImageAttachment>,
}

/// Describes the options to a chat model. Apart from the images in `style_references`, they
/// have the names and values of Venice's API.
pub fn options_schema() -> Value {
    json!({
        "type": "object",
        "additionalProperties": false,
        "description": "Optional settings for image models on Venice AI; other providers don't support them. Values that a model accepts are listed by builtin_models. When editing, only aspect_ratio, resolution, quality, format, transparent_background, enhance_prompt and disable_prompt_optimization_thinking can be used.",
        "properties": {
            "aspect_ratio": {
                "type": "string",
                "description": "Such as \"16:9\". Preferred over width and height if the model lists aspect ratios. \"auto\" follows the source image."
            },
            "resolution": {
                "type": "string",
                "description": "Size tier, such as \"1K\", \"2K\" or \"4K\". Higher tiers can cost more."
            },
            "quality": {
                "type": "string",
                "enum": ["low", "medium", "high"],
                "description": "Higher quality can cost more."
            },
            "width": {
                "type": "integer", "minimum": 1, "maximum": 4096,
                "description": "In pixels, for models without aspect ratios. Those render at most 1280 per side."
            },
            "height": {
                "type": "integer", "minimum": 1, "maximum": 4096,
                "description": "In pixels, like width."
            },
            "variants": {
                "type": "integer", "minimum": 1, "maximum": 4,
                "description": "Number of images to generate. Each one is charged."
            },
            "negative_prompt": {
                "type": "string",
                "description": "What should not be in the image."
            },
            "style_preset": {
                "type": "string",
                "description": "Name of a style, such as \"Photographic\", \"Cinematic\", \"Anime\", \"Watercolor\", \"Line Art\" or \"Pixel Art\"."
            },
            "style_references": {
                "type": "array",
                "minItems": 1,
                "description": "Images in this conversation whose look the new image should follow.",
                "items": {
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["image"],
                    "properties": {
                        "image": {"type": "string", "description": "Image id (`img_...`)."},
                        "strength": {
                            "type": "number", "minimum": 0.1, "maximum": 1,
                            "description": "Default 0.5. Some models ignore it."
                        }
                    }
                }
            },
            "seed": {
                "type": "integer", "minimum": -999999999, "maximum": 999999999,
                "description": "Reuse a seed to get similar images."
            },
            "steps": {
                "type": "integer", "minimum": 1,
                "description": "Number of inference steps."
            },
            "cfg_scale": {
                "type": "number", "minimum": 0, "maximum": 20,
                "description": "Above 0. Higher values follow the prompt more closely."
            },
            "lora_strength": {
                "type": "integer", "minimum": 0, "maximum": 100,
                "description": "Only for models that use LoRAs."
            },
            "format": {
                "type": "string",
                "enum": ["png", "webp", "jpeg"],
                "description": "Default png."
            },
            "transparent_background": {
                "type": "boolean",
                "description": "Not with the jpeg format."
            },
            "enable_web_search": {
                "type": "boolean",
                "description": "Let the model look up current information. Costs extra."
            },
            "enhance_prompt": {
                "type": "boolean",
                "description": "Let Venice add detail to the prompt first. Costs extra and takes longer."
            },
            "disable_prompt_optimization_thinking": {
                "type": "boolean",
                "description": "Skip a thinking step that some models do first, to be faster."
            },
            "hide_watermark": {
                "type": "boolean",
                "description": "Leave out Venice's watermark."
            },
            "embed_exif_metadata": {
                "type": "boolean",
                "description": "Store information about how the image was generated in the file."
            }
        }
    })
}

/// Fails if an option would have no effect.
pub fn check_options(options: &Map<String, Value>, is_edit: bool) -> Result<(), String> {
    let unusable: Vec<&str> = options
        .keys()
        .map(String::as_str)
        .filter(|name| is_edit && !EDIT_OPTIONS.contains(name))
        .collect();
    if unusable.is_empty() {
        return Ok(());
    }
    Err(format!(
        "These venice_options can't be used to edit images: {}. Available: {}.",
        unusable.join(", "),
        EDIT_OPTIONS.join(", ")
    ))
}

/// Lists what an image model accepts, by the names of the options.
pub fn describe_model_options(model: &ModelInfo) -> Option<String> {
    let is_edit = super::is_venice_edit_model(model);
    if !is_edit && !model.kind().is_image() {
        return None;
    }
    let spec = model.model_spec.as_ref()?;
    let constraints = spec.constraints.as_ref()?;
    let list = |name: &str| {
        let values = constraints[name].as_array()?;
        let values: Vec<&str> = values.iter().filter_map(Value::as_str).collect();
        (!values.is_empty()).then(|| values.join(" "))
    };
    let number = |name: &str| constraints[name].as_u64().filter(|number| *number > 0);
    let mut parts = Vec::new();
    match (list("aspectRatios"), number("widthHeightDivisor")) {
        (Some(ratios), _) => parts.push(format!("aspect_ratio: {ratios}")),
        (None, Some(divisor)) => parts.push(format!("width, height: multiples of {divisor}")),
        _ => {}
    }
    for (option, name) in [("resolution", "resolutions"), ("quality", "qualities")] {
        parts.extend(list(name).map(|values| format!("{option}: {values}")));
    }
    if let Some(steps) = constraints["steps"]["max"].as_u64().filter(|max| *max > 0) {
        parts.push(format!("steps: up to {steps}"));
    }
    if constraints["supportsTransparentBackground"] == true {
        parts.push("transparent_background".to_owned());
    }
    if spec.supports_web_search && !is_edit {
        parts.push("enable_web_search".to_owned());
    }
    if spec.supports_style_references && !is_edit {
        parts.push(match number("maxStyleReferences") {
            Some(most) => format!("{STYLE_REFERENCES}: up to {most}"),
            None => STYLE_REFERENCES.to_owned(),
        });
    }
    if is_edit {
        let most = number("maxInputImages");
        parts.extend(most.map(|most| format!("input_images: up to {most}")));
    }
    let longest = number("promptCharacterLimit");
    parts.extend(longest.map(|longest| format!("prompt: up to {longest} characters")));
    (!parts.is_empty()).then(|| parts.join("; "))
}

pub(super) async fn request_image(
    params: &ImageGenerationParams,
) -> Result<Vec<ImageAttachment>, String> {
    check_options(&params.venice.options, !params.input_images.is_empty())?;
    let result = if params.input_images.is_empty() {
        let body = generate_body(params);
        request_json_image_generation(params, "image/generate", &body)
            .await
            .and_then(|payload| decode_response(&payload))
    } else {
        let (endpoint, body) = edit_request(params);
        send_image_request(params, endpoint, &body)
            .await
            .and_then(|bytes| Ok(vec![attachment_from_bytes(&bytes)?]))
    };
    match result {
        Err(err) if is_about_style(&err, &params.venice.options) => {
            let styles = fetch_styles(params).await;
            Err(styles.map_or(err.clone(), |styles| format!("{err}\nStyles: {styles}")))
        }
        result => result,
    }
}

fn generate_body(params: &ImageGenerationParams) -> Value {
    let settings = &params.venice;
    let mut body = settings.options.clone();
    if let Some(references) = body.get_mut(STYLE_REFERENCES).and_then(Value::as_array_mut) {
        for (reference, image) in references.iter_mut().zip(&settings.style_references) {
            reference["image"] = image.to_data_uri().into();
        }
    }
    body.entry("format").or_insert_with(|| "png".into());
    body.insert("model".into(), params.model.clone().into());
    body.insert("prompt".into(), params.prompt.clone().into());
    body.insert("safe_mode".into(), settings.safe_mode.into());
    body.into()
}

/// Venice has separate endpoints for single- and multi-image edits, which name
/// the model field differently and answer with raw image bytes.
fn edit_request(params: &ImageGenerationParams) -> (&'static str, Value) {
    let settings = &params.venice;
    let mut body = settings.options.clone();
    let format = body.remove("format").unwrap_or_else(|| "png".into());
    body.insert("output_format".into(), format);
    body.insert("prompt".into(), params.prompt.clone().into());
    body.insert("safe_mode".into(), settings.safe_mode.into());
    let model = params.model.clone().into();
    match params.input_images.as_slice() {
        // Only the other endpoint has this option. It accepts single images too.
        [image] if !body.contains_key("quality") => {
            body.insert("model".into(), model);
            body.insert("image".into(), image.compact_data().into());
            ("image/edit", body.into())
        }
        images => {
            let images = images.iter().map(ImageAttachment::compact_data);
            body.insert("modelId".into(), model);
            body.insert("images".into(), images.collect());
            ("image/multi-edit", body.into())
        }
    }
}

fn is_about_style(err: &str, options: &Map<String, Value>) -> bool {
    options.contains_key(STYLE_PRESET) && err.to_ascii_lowercase().contains("style")
}

async fn fetch_styles(params: &ImageGenerationParams) -> Option<String> {
    #[derive(Deserialize)]
    struct Styles {
        data: Vec<String>,
    }
    let request = super::provider_request(
        &params.client,
        reqwest::Method::GET,
        super::construct_api_url(&params.base_url, "image/styles"),
        &params.auth_mode,
        &params.api_key,
    );
    let response = request.ok()?.send().await.ok()?;
    let styles = response.error_for_status().ok()?.json::<Styles>().await;
    Some(styles.ok()?.data.join(", "))
}

#[derive(Deserialize)]
struct GenerationResponse {
    #[serde(default)]
    images: Vec<String>,
}

fn attachment_from_bytes(bytes: &[u8]) -> Result<ImageAttachment, String> {
    use base64::Engine as _;
    let info = inspect_image_bytes(bytes, "")
        .map_err(|_| "Image response contained no valid images.".to_string())?;
    Ok(ImageAttachment::from_encoded_with_info(
        info.format.mime_type(),
        base64::prelude::BASE64_STANDARD.encode(bytes),
        None,
        info,
    ))
}

pub(super) fn decode_response(payload: &str) -> Result<Vec<ImageAttachment>, String> {
    let parsed: GenerationResponse =
        serde_json::from_str(payload).map_err(|err| format!("Invalid image response: {err}"))?;
    let images: Vec<_> = parsed
        .images
        .iter()
        .filter_map(|raw| decode_inline_image(raw, "image/png"))
        // The response doesn't say which format the images have.
        .filter_map(|image| attachment_from_bytes(&decode_image_bytes(&image).ok()?).ok())
        .collect();
    if images.is_empty() {
        return Err("Image response contained no valid images.".to_string());
    }
    Ok(images)
}

#[cfg(test)]
mod tests {
    use super::super::ImageGenerationProtocol;
    use super::*;
    use crate::utils::test_utils::test_png_attachment;
    use tokio_util::sync::CancellationToken;

    fn params(options: Value, input_images: Vec<ImageAttachment>) -> ImageGenerationParams {
        ImageGenerationParams {
            client: reqwest::Client::new(),
            base_url: "http://localhost/v1".into(),
            api_key: "key".into(),
            auth_mode: "openai".into(),
            protocol: ImageGenerationProtocol::Venice,
            model: "m".into(),
            prompt: "a canal".into(),
            input_images,
            venice: VeniceImageSettings {
                options: options.as_object().unwrap().clone(),
                ..Default::default()
            },
            cancel_token: CancellationToken::new(),
            stream_id: 0,
        }
    }

    #[test]
    fn new_images_use_all_options() {
        let plain = generate_body(&params(json!({}), Vec::new()));
        let expected =
            json!({"model": "m", "prompt": "a canal", "format": "png", "safe_mode": false});
        assert_eq!(plain, expected);

        let image = test_png_attachment(4, 4);
        let options = json!({
            "aspect_ratio": "16:9", "variants": 2, "format": "webp",
            "style_references": [{"image": "img_1", "strength": 0.4}],
        });
        let mut params = params(options, Vec::new());
        params.venice.safe_mode = true;
        params.venice.style_references = vec![image.clone()];
        let expected = json!({
            "model": "m", "prompt": "a canal", "format": "webp", "safe_mode": true,
            "aspect_ratio": "16:9", "variants": 2,
            "style_references": [{"image": image.to_data_uri(), "strength": 0.4}],
        });
        assert_eq!(generate_body(&params), expected);
    }

    #[test]
    fn edits_use_the_endpoint_that_has_the_options() {
        let image = test_png_attachment(4, 4);
        let single = params(
            json!({"format": "jpeg", "resolution": "2K"}),
            vec![image.clone()],
        );
        let expected = json!({
            "model": "m", "prompt": "a canal", "image": image.data, "output_format": "jpeg",
            "resolution": "2K", "safe_mode": false,
        });
        assert_eq!(edit_request(&single), ("image/edit", expected));

        let with_quality = params(json!({"quality": "low"}), vec![image.clone()]);
        let expected = json!({
            "modelId": "m", "prompt": "a canal", "images": [image.data], "output_format": "png",
            "quality": "low", "safe_mode": false,
        });
        assert_eq!(edit_request(&with_quality), ("image/multi-edit", expected));
    }

    #[test]
    fn options_without_effect_are_rejected() {
        let options = options_schema();
        let all = options["properties"].as_object().unwrap();
        assert!(check_options(all, false).is_ok());
        let err = check_options(all, true).unwrap_err();
        assert!(err.contains("seed") && err.contains("style_references"));
        let editable: Map<_, _> = EDIT_OPTIONS
            .iter()
            .map(|name| (name.to_string(), all[*name].clone()))
            .collect();
        assert!(check_options(&editable, true).is_ok());
    }

    #[test]
    fn model_options_are_described() {
        let describe = |value: Value| {
            describe_model_options(&serde_json::from_value::<ModelInfo>(value).unwrap())
        };
        let model = json!({"id": "a", "type": "image", "model_spec": {
        "supportsWebSearch": true, "supportsStyleReferences": true,
        "constraints": {
            "aspectRatios": ["1:1", "16:9"], "resolutions": ["1K", "2K"],
            "qualities": ["low", "high"], "steps": {"default": 0, "max": 0},
            "widthHeightDivisor": 1, "supportsTransparentBackground": true,
            "maxStyleReferences": 3, "promptCharacterLimit": 5000,
        }}});
        assert_eq!(
            describe(model).unwrap(),
            "aspect_ratio: 1:1 16:9; resolution: 1K 2K; quality: low high; \
             transparent_background; enable_web_search; style_references: up to 3; \
             prompt: up to 5000 characters"
        );
        let old = json!({"id": "a", "type": "image", "model_spec": {
            "constraints": {"widthHeightDivisor": 16, "steps": {"max": 30}}}});
        assert_eq!(
            describe(old).unwrap(),
            "width, height: multiples of 16; steps: up to 30"
        );
        let edit = json!({"id": "a", "type": "inpaint", "model_spec": {
            "constraints": {"aspectRatios": ["auto"], "maxInputImages": 9}}});
        assert_eq!(
            describe(edit).unwrap(),
            "aspect_ratio: auto; input_images: up to 9"
        );
        let chat = json!({"id": "a", "type": "text", "model_spec": {"constraints": {"x": 1}}});
        assert_eq!(describe(chat), None);
    }

    #[test]
    fn decoded_images_have_their_real_format() {
        let webp = crate::utils::test_utils::test_webp_attachment();
        let images = decode_response(&json!({"images": [webp.data]}).to_string()).unwrap();
        assert_eq!(images[0].mime_type, "image/webp");
    }

    #[tokio::test]
    async fn unknown_styles_are_answered_with_the_known_ones() {
        use crate::core::oauth::tests::MockServer;
        let server = MockServer::start().await;
        server.set("/v1/image/generate", 400, json!({"error": "Unknown style"}));
        server.set("/v1/image/styles", 200, json!({"data": ["Anime", "HDR"]}));
        let mut params = params(json!({"style_preset": "x"}), Vec::new());
        params.base_url = format!("{}/v1", server.url);
        let err = request_image(&params).await.unwrap_err();
        assert!(err.ends_with("Styles: Anime, HDR"), "{err}");
    }
}

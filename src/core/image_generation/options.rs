//! Options for images that chat models can set, and what each provider supports.
//!
//! Options have the names of Venice's API. Requests to other providers translate them.

use super::ImageGenerationProtocol::{self, OpenAiImages, OpenRouterImages, Venice};
use crate::core::image::ImageAttachment;
use serde_json::{json, Map, Value};

/// The option whose images are given as ids, which the caller has to look up.
pub const STYLE_REFERENCES: &str = "style_references";

/// Options that all providers have.
const OPENAI_OPTIONS: [&str; 6] = [
    "quality",
    "width",
    "height",
    "variants",
    "format",
    "transparent_background",
];

const OPENROUTER_OPTIONS: [&str; 9] = [
    "aspect_ratio",
    "resolution",
    "seed",
    "quality",
    "width",
    "height",
    "variants",
    "format",
    "transparent_background",
];

/// Options that also apply to edits on Venice.
const VENICE_EDIT_OPTIONS: [&str; 7] = [
    "aspect_ratio",
    "resolution",
    "quality",
    "format",
    "transparent_background",
    "enhance_prompt",
    "disable_prompt_optimization_thinking",
];

/// What a request contains besides the model, the prompt and source images.
#[derive(Debug, Clone, Default)]
pub struct ImageOptions {
    /// Whether Venice blurs adult content.
    pub venice_safe_mode: bool,
    /// Options as described by [`options_schema`].
    pub values: Map<String, Value>,
    /// The images of the `style_references` option, in the same order.
    pub style_references: Vec<ImageAttachment>,
}

/// Describes the options to a chat model: those of one provider, or of all.
pub fn options_schema(protocol: Option<ImageGenerationProtocol>) -> Value {
    let mut schema = json!({
        "type": "object",
        "additionalProperties": false,
        "description": "Optional settings for image models. Values that a model accepts are listed by builtin_models.",
        "properties": {
            "aspect_ratio": {
                "type": "string",
                "description": "Such as \"16:9\", or \"auto\" if the model has it. Preferred over width and height."
            },
            "resolution": {
                "type": "string",
                "description": "Size tier, such as \"1K\", \"2K\" or \"4K\". Higher tiers can cost more."
            },
            "quality": {
                "type": "string",
                "enum": ["auto", "low", "medium", "high", "xhigh", "max"],
                "description": "Higher quality can cost more."
            },
            "width": {
                "type": "integer", "minimum": 1,
                "description": "In pixels. Use width and height without aspect_ratio and resolution. Many models don't support them."
            },
            "height": {
                "type": "integer", "minimum": 1,
                "description": "In pixels, like width."
            },
            "variants": {
                "type": "integer", "minimum": 1, "maximum": 10,
                "description": "Number of images to generate. Each one is charged. Many models only support 1."
            },
            "seed": {
                "type": "integer", "minimum": -999999999, "maximum": 999999999,
                "description": "Reuse a seed to get similar images."
            },
            "format": {
                "type": "string",
                "enum": ["png", "webp", "jpeg"]
            },
            "transparent_background": {
                "type": "boolean",
                "description": "Not with the jpeg format."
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
            "steps": {
                "type": "integer", "minimum": 1,
                "description": "Number of inference steps."
            },
            "cfg_scale": {
                "type": "number", "exclusiveMinimum": 0, "maximum": 20,
                "description": "Higher values follow the prompt more closely."
            },
            "lora_strength": {
                "type": "integer", "minimum": 0, "maximum": 100,
                "description": "Only for models that use LoRAs."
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
    });
    let venice_edits = format!("Edits only support {}.", VENICE_EDIT_OPTIONS.join(", "));
    let properties = schema["properties"].as_object_mut();
    let properties = properties.expect("the schema has properties");
    let note = match protocol {
        Some(Venice) => {
            properties["quality"]["enum"] = json!(["low", "medium", "high"]);
            properties["variants"]["maximum"] = 4.into();
            for side in ["width", "height"] {
                properties[side]["maximum"] = 4096.into();
            }
            venice_edits
        }
        Some(OpenRouterImages) => {
            properties.retain(|name, _| OPENROUTER_OPTIONS.contains(&name.as_str()));
            return schema;
        }
        Some(OpenAiImages) => {
            properties.retain(|name, _| OPENAI_OPTIONS.contains(&name.as_str()));
            properties["width"]["description"] =
                "In pixels, together with height. All models support 1024x1024, 1536x1024 and 1024x1536. Newer ones also support other multiples of 16, up to 3840 per side and an aspect ratio of 3:1.".into();
            properties["variants"]["description"] =
                "Number of images to generate. Each one is charged.".into();
            // The list of models doesn't have the accepted values.
            schema["description"] = "Optional settings for image models.".into();
            return schema;
        }
        None => {
            let openai = OPENAI_OPTIONS.join(", ");
            format!(
                "The provider openai only supports {openai}. The provider openrouter also supports aspect_ratio, resolution and seed. On venice, quality is low, medium or high, and variants is at most 4. {venice_edits}"
            )
        }
    };
    let description = schema["description"].as_str().unwrap_or_default();
    schema["description"] = format!("{description} {note}").into();
    schema
}

/// Fails if a provider doesn't have one of the options or its value.
pub(super) fn check_options(
    protocol: ImageGenerationProtocol,
    options: &Map<String, Value>,
    is_edit: bool,
) -> Result<(), String> {
    if options.is_empty() {
        return Ok(());
    }
    let schema = options_schema(Some(protocol));
    let only_for_edits = is_edit && protocol == Venice;
    let is_usable = |name: &str| {
        schema["properties"].get(name).is_some()
            && (!only_for_edits || VENICE_EDIT_OPTIONS.contains(&name))
    };
    let names = options.keys().map(String::as_str);
    let unusable: Vec<&str> = names.filter(|name| !is_usable(name)).collect();
    if !unusable.is_empty() {
        let available: &[&str] = match protocol {
            Venice if is_edit => &VENICE_EDIT_OPTIONS,
            OpenAiImages => &OPENAI_OPTIONS,
            _ => &OPENROUTER_OPTIONS,
        };
        return Err(format!(
            "These image_options can't be used {}: {}. Available: {}.",
            if only_for_edits {
                "to edit images"
            } else {
                "with this provider"
            },
            unusable.join(", "),
            available.join(", ")
        ));
    }
    let validator = crate::mcp::client::build_tool_schema_validator(&schema)?;
    let options = Value::Object(options.clone());
    let errors = validator.iter_errors(&options);
    let errors: Vec<String> = errors
        .map(|error| format!("{}: {error}", error.instance_path()))
        .collect();
    if errors.is_empty() {
        Ok(())
    } else {
        Err(format!("Invalid image_options: {}", errors.join("; ")))
    }
}

/// Translates the shared options to the fields of OpenAI's API, which OpenRouter has too.
pub(super) fn to_openai_fields(options: &Map<String, Value>) -> Result<Map<String, Value>, String> {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn options_are_translated() {
        let translate = |options: Value| to_openai_fields(options.as_object().unwrap());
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
    fn each_provider_offers_and_accepts_its_own_options() {
        let all = options_schema(None);
        let names = |schema: &Value| schema["properties"].as_object().unwrap().len();
        assert_eq!(names(&options_schema(Some(Venice))), names(&all));
        assert_eq!(
            names(&options_schema(Some(OpenRouterImages))),
            OPENROUTER_OPTIONS.len()
        );
        assert_eq!(
            names(&options_schema(Some(OpenAiImages))),
            OPENAI_OPTIONS.len()
        );
        assert!(OPENAI_OPTIONS
            .iter()
            .all(|name| OPENROUTER_OPTIONS.contains(name)));
        for name in OPENROUTER_OPTIONS.iter().chain(&VENICE_EDIT_OPTIONS) {
            assert!(all["properties"].get(name).is_some(), "{name}");
        }

        let check = |protocol, options: Value, is_edit| {
            check_options(protocol, options.as_object().unwrap(), is_edit)
        };
        let shared = json!({"seed": 1, "variants": 2, "quality": "high"});
        assert!(check(Venice, shared.clone(), false).is_ok());
        assert!(check(OpenRouterImages, shared.clone(), true).is_ok());
        let err = check(Venice, shared.clone(), true).unwrap_err();
        assert!(err.contains("edit images: seed, variants."), "{err}");
        let err = check(OpenAiImages, shared, false).unwrap_err();
        assert!(
            err.contains("with this provider: seed. Available: quality, width"),
            "{err}"
        );

        let more = json!({"variants": 8, "quality": "max"});
        assert!(check(OpenRouterImages, more.clone(), false).is_ok());
        assert!(check(OpenAiImages, more.clone(), true).is_ok());
        let err = check(Venice, more, false).unwrap_err();
        assert!(err.contains("variants") && err.contains("quality"), "{err}");
        let err = check(OpenRouterImages, json!({"steps": 3}), false).unwrap_err();
        assert!(err.contains("with this provider: steps."), "{err}");
    }
}

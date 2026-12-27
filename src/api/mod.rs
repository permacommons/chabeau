//! Types for talking to providers.
//!
//! - [`neutral`]: chat requests and stream events, independent of any provider.
//! - [`adapters`]: how each provider's protocol writes and reads them.
//! - This file: model listings and what they say about a model's abilities.

use crate::core::user_attachments::MediaKind;
use neutral::Effort;
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub use neutral::{ChatMessage, ChatRequest, Role, Tool, ToolCall, ToolCallDelta};

/// The kind of endpoint a provider model serves.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum ModelKind {
    /// Chat-completion model.
    #[default]
    Chat,
    /// Image-generation model.
    Image,
    /// A model type Chabeau does not currently support.
    Other,
}

impl ModelKind {
    pub fn from_api_type(model_type: Option<&str>) -> Self {
        match model_type
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_ascii_lowercase)
            .as_deref()
        {
            Some("image") => Self::Image,
            Some(
                "asr" | "audio" | "decision" | "embedding" | "inpaint" | "music" | "tts"
                | "upscale" | "video",
            ) => Self::Other,
            // "text"/"chat", missing types, and unknown provider-specific values keep
            // existing chat behavior instead of hiding otherwise usable models.
            _ => Self::Chat,
        }
    }

    pub fn is_image(self) -> bool {
        matches!(self, Self::Image)
    }

    pub fn from_output_modalities(modalities: &[String]) -> Self {
        let mut has_image = false;
        let mut has_text = false;
        for modality in modalities {
            match modality.trim().to_ascii_lowercase().as_str() {
                "image" => has_image = true,
                "text" => has_text = true,
                _ => {}
            }
        }
        if has_image {
            Self::Image
        } else if has_text {
            Self::Chat
        } else {
            Self::Other
        }
    }
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct ModelSpecInfo {
    pub name: Option<String>,
    pub description: Option<String>,
    #[serde(default)]
    pub capabilities: Option<Value>,
    /// The size of the context on Venice.
    #[serde(default, rename = "availableContextTokens")]
    pub context_tokens: Option<Value>,
    /// The values that image models on Venice accept.
    #[serde(default)]
    pub constraints: Option<Value>,
    #[serde(default, rename = "supportsWebSearch")]
    pub supports_web_search: bool,
    #[serde(default, rename = "supportsStyleReferences")]
    pub supports_style_references: bool,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct ModelArchitecture {
    #[serde(default)]
    pub input_modalities: Vec<String>,
    #[serde(default)]
    pub output_modalities: Vec<String>,
}

impl ModelArchitecture {
    /// Whether the model lists images among its inputs.
    pub fn accepts_images(&self) -> bool {
        self.accepts("image")
    }

    fn accepts(&self, input: &str) -> bool {
        self.input_modalities
            .iter()
            .any(|modality| modality.trim().eq_ignore_ascii_case(input))
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct ModelInfo {
    pub id: String,
    pub created: Option<u64>,
    pub created_at: Option<String>,
    pub owned_by: Option<String>,
    #[serde(alias = "name")]
    pub display_name: Option<String>,
    #[serde(rename = "type", default)]
    pub model_type: Option<String>,
    #[serde(default)]
    pub model_spec: Option<ModelSpecInfo>,
    #[serde(default)]
    pub architecture: Option<ModelArchitecture>,
    #[serde(rename = "description", default)]
    pub model_description: Option<String>,
    /// Most output tokens the model can generate, if the provider reports it.
    #[serde(default)]
    pub max_tokens: Option<i64>,
    /// The size of the context, under the names that different providers use.
    #[serde(default)]
    pub context_length: Option<Value>,
    #[serde(default)]
    pub context_window: Option<Value>,
    #[serde(default)]
    pub max_input_tokens: Option<Value>,
    #[serde(default)]
    pub max_context_length: Option<Value>,
    #[serde(default)]
    pub max_model_len: Option<Value>,
    #[serde(default)]
    pub limits: Option<Value>,
    /// Prices by kind of token, as reported by OpenRouter.
    #[serde(default)]
    pub pricing: Option<Value>,
    /// Provider-specific capability metadata.
    #[serde(default)]
    pub capabilities: Option<Value>,
    /// Reasoning options, as reported by OpenRouter and Poe.
    #[serde(default)]
    pub reasoning: Option<Value>,
    /// Names of the supported request fields on OpenRouter.
    #[serde(default)]
    pub supported_parameters: Option<Value>,
    /// Schemas of the supported request fields on Poe.
    #[serde(default)]
    pub parameters: Option<Value>,
}

/// The effort levels that a model supports. Empty if it has no such setting.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct EffortLevels {
    /// From least to most effort.
    pub levels: Vec<Effort>,
    /// What the provider uses if none is requested, if it reports that.
    pub default: Option<Effort>,
}

impl EffortLevels {
    fn from_metadata(levels: &Value, default: &Value) -> Self {
        let names = levels.as_array().into_iter().flatten();
        let mut levels: Vec<_> = names
            .filter_map(|name| Effort::parse(name.as_str()?))
            .collect();
        levels.sort();
        levels.dedup();
        Self {
            levels,
            default: default.as_str().and_then(Effort::parse),
        }
    }
}

impl ModelInfo {
    /// Whether writing to the prompt cache has its own price.
    pub fn has_cache_write_price(&self) -> bool {
        let price = self
            .pricing
            .as_ref()
            .map(|pricing| &pricing["input_cache_write"]);
        price.is_some_and(|price| !price.is_null())
    }

    /// Most tokens that fit into the context, if the provider reports it.
    pub fn context_limit(&self) -> Option<u64> {
        let venice = self
            .model_spec
            .as_ref()
            .and_then(|spec| spec.context_tokens.as_ref());
        [
            self.context_length.as_ref(),
            self.context_window.as_ref(),
            self.max_input_tokens.as_ref(),
            self.max_context_length.as_ref(),
            self.max_model_len.as_ref(),
            self.limits.as_ref(),
            venice,
        ]
        .into_iter()
        .flatten()
        .find_map(|value| {
            value
                .as_u64()
                .or_else(|| value["context_length"].as_u64())
                .or_else(|| value["max_context_length"].as_u64())
                .filter(|limit| *limit > 0)
        })
    }

    /// The effort levels of the model, or `None` if the provider doesn't report
    /// them.
    pub fn effort_levels(&self) -> Option<EffortLevels> {
        let anthropic = self.capabilities.as_ref().map(|value| &value["effort"]);
        if let Some(effort) = anthropic.filter(|effort| effort.is_object()) {
            let levels = Effort::ALL
                .into_iter()
                .filter(|level| effort[level.as_str()]["supported"] == true)
                .collect();
            return Some(EffortLevels {
                levels,
                default: None,
            });
        }

        let venice = self
            .model_spec
            .as_ref()
            .and_then(|spec| spec.capabilities.as_ref());
        if let Some(capabilities) = venice {
            return match capabilities["supportsReasoningEffort"].as_bool()? {
                true if capabilities["reasoningEffortOptions"].is_null() => None,
                true => Some(EffortLevels::from_metadata(
                    &capabilities["reasoningEffortOptions"],
                    &capabilities["defaultReasoningEffort"],
                )),
                false => Some(EffortLevels::default()),
            };
        }

        let reasoning = self.reasoning.as_ref().unwrap_or(&Value::Null);
        if let Some(parameters) = self.parameters.as_ref().and_then(Value::as_array) {
            let effort = parameters
                .iter()
                .find(|parameter| parameter["name"] == "reasoning_effort");
            return match effort {
                Some(effort) => Some(EffortLevels::from_metadata(
                    &effort["schema"]["enum"],
                    &effort["default_value"],
                )),
                // Supported, but under another name with its own levels.
                None if reasoning["supports_reasoning_effort"] == true => None,
                None => Some(EffortLevels::default()),
            };
        }

        if reasoning["supported_efforts"].is_array() {
            return Some(EffortLevels::from_metadata(
                &reasoning["supported_efforts"],
                &reasoning["default_effort"],
            ));
        }
        let fields = self.supported_parameters.as_ref()?.as_array()?;
        let is_supported = fields.iter().any(|field| field == "reasoning_effort");
        (!is_supported).then(EffortLevels::default)
    }

    pub fn kind(&self) -> ModelKind {
        if let Some(architecture) = &self.architecture {
            if !architecture.output_modalities.is_empty() {
                return ModelKind::from_output_modalities(&architecture.output_modalities);
            }
        }
        ModelKind::from_api_type(self.model_type.as_deref())
    }

    /// Most images the model accepts in one request: `Some(0)` when it cannot
    /// view images, `None` when the provider does not report a limit.
    pub fn image_input_limit(&self) -> Option<usize> {
        if let Some(architecture) = &self.architecture {
            if !architecture.input_modalities.is_empty() {
                return (!architecture.accepts_images()).then_some(0);
            }
        }
        let venice = self
            .model_spec
            .as_ref()
            .and_then(|spec| spec.capabilities.as_ref());
        if let Some(capabilities) = venice {
            let flag = |name: &str| capabilities.get(name).and_then(Value::as_bool);
            if flag("supportsVision") == Some(false) {
                return Some(0);
            }
            if flag("supportsMultipleImages") == Some(false) {
                return Some(1);
            }
            return capabilities
                .get("maxImages")
                .and_then(Value::as_u64)
                .and_then(|limit| usize::try_from(limit).ok());
        }
        let supported = self
            .capabilities
            .as_ref()?
            .pointer("/image_input/supported")?
            .as_bool()?;
        (!supported).then_some(0)
    }

    /// Whether the model accepts a kind of file, if the provider reports it.
    pub fn accepts_media(&self, kind: MediaKind) -> Option<bool> {
        if let Some(architecture) = &self.architecture {
            if !architecture.input_modalities.is_empty() {
                return Some(architecture.accepts(match kind {
                    MediaKind::Pdf => "file",
                    MediaKind::Audio => "audio",
                    MediaKind::Video => "video",
                }));
            }
        }
        let venice = self
            .model_spec
            .as_ref()
            .and_then(|spec| spec.capabilities.as_ref());
        if let Some(capabilities) = venice {
            return match kind {
                // Venice takes PDFs, but only gives models their text.
                MediaKind::Pdf => Some(false),
                MediaKind::Audio => capabilities["supportsAudioInput"].as_bool(),
                MediaKind::Video => capabilities["supportsVideoInput"].as_bool(),
            };
        }
        match kind {
            MediaKind::Pdf => self
                .capabilities
                .as_ref()?
                .pointer("/pdf_input/supported")?
                .as_bool(),
            _ => None,
        }
    }

    pub fn description(&self) -> Option<&str> {
        self.model_spec
            .as_ref()
            .and_then(|spec| spec.description.as_deref())
            .map(str::trim)
            .filter(|description| !description.is_empty())
            .or_else(|| {
                self.model_description
                    .as_deref()
                    .map(str::trim)
                    .filter(|description| !description.is_empty())
            })
    }

    pub fn spec_name(&self) -> Option<&str> {
        self.model_spec
            .as_ref()
            .and_then(|spec| spec.name.as_deref())
            .map(str::trim)
            .filter(|name| !name.is_empty())
    }
}

#[derive(Deserialize)]
pub struct ModelsResponse {
    pub data: Vec<ModelInfo>,
}

pub mod adapters;
pub mod models;
pub mod neutral;

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn effort_levels_read_each_providers_metadata() {
        use Effort::*;
        let supported = json!({"supported": true});
        let unsupported = json!({"supported": false});
        for (metadata, expected) in [
            (json!({}), None),
            (json!({"capabilities": ["completion"]}), None),
            (json!({"supported_parameters": {"stop": true}}), None),
            (
                json!({"capabilities": {"effort": {
                    "supported": true, "low": supported, "high": supported,
                    "max": unsupported, "xhigh": null
                }}}),
                Some((vec![Low, High], None)),
            ),
            (
                json!({"capabilities": {"effort": {"supported": false, "low": unsupported}}}),
                Some((vec![], None)),
            ),
            (
                json!({"model_spec": {"capabilities": {
                    "supportsReasoningEffort": true,
                    "reasoningEffortOptions": ["none", "low", "max"],
                    "defaultReasoningEffort": "low"
                }}}),
                Some((vec![Off, Low, Max], Some(Low))),
            ),
            (
                json!({"model_spec": {"capabilities": {"supportsReasoningEffort": false}}}),
                Some((vec![], None)),
            ),
            (json!({"model_spec": {"capabilities": {}}}), None),
            (
                json!({"parameters": [{
                    "name": "reasoning_effort",
                    "schema": {"enum": ["low", "medium"]}, "default_value": "medium"
                }]}),
                Some((vec![Low, Medium], Some(Medium))),
            ),
            (
                json!({"parameters": [{"name": "thinking_level"}],
                    "reasoning": {"supports_reasoning_effort": true}}),
                None,
            ),
            (
                json!({"parameters": [], "reasoning": null}),
                Some((vec![], None)),
            ),
            (
                json!({"supported_parameters": ["reasoning", "reasoning_effort"],
                "reasoning": {
                    "supported_efforts": ["xhigh", "minimal", "future"],
                    "default_effort": "xhigh"
                }}),
                Some((vec![Minimal, Xhigh], Some(Xhigh))),
            ),
            (
                json!({"supported_parameters": ["reasoning", "reasoning_effort"],
                    "reasoning": {"mandatory": true}}),
                None,
            ),
            (
                json!({"supported_parameters": ["tools"]}),
                Some((vec![], None)),
            ),
        ] {
            let mut model = metadata.clone();
            model["id"] = json!("model");
            let model: ModelInfo = serde_json::from_value(model).expect("model");
            let expected = expected.map(|(levels, default)| EffortLevels { levels, default });
            assert_eq!(model.effort_levels(), expected, "{metadata}");
        }
    }

    #[test]
    fn accepted_media_is_read_from_each_providers_metadata() {
        for (metadata, expected) in [
            (json!({}), [None, None, None]),
            (
                json!({"architecture": {"input_modalities": ["text", "file", "audio"]}}),
                [Some(true), Some(true), Some(false)],
            ),
            (
                json!({"capabilities": {"pdf_input": {"supported": true}}}),
                [Some(true), None, None],
            ),
            (
                json!({"model_spec": {"capabilities": {
                    "supportsAudioInput": false, "supportsVideoInput": true
                }}}),
                [Some(false), Some(false), Some(true)],
            ),
        ] {
            let mut model = metadata.clone();
            model["id"] = json!("model");
            let model: ModelInfo = serde_json::from_value(model).expect("model");
            let accepted = [MediaKind::Pdf, MediaKind::Audio, MediaKind::Video]
                .map(|kind| model.accepts_media(kind));
            assert_eq!(accepted, expected, "{metadata}");
        }
    }

    #[test]
    fn image_input_limit_reads_each_providers_metadata() {
        for (metadata, expected) in [
            (json!({}), None),
            (json!({"capabilities": ["completion"]}), None),
            (
                json!({"architecture": {"input_modalities": ["text", "image"]}}),
                None,
            ),
            (
                json!({"architecture": {"input_modalities": ["text"]}}),
                Some(0),
            ),
            (
                json!({"capabilities": {"image_input": {"supported": true}}}),
                None,
            ),
            (
                json!({"capabilities": {"image_input": {"supported": false}}}),
                Some(0),
            ),
            (
                json!({"model_spec": {"capabilities": {"supportsVision": false}}}),
                Some(0),
            ),
            (
                json!({"model_spec": {"capabilities": {
                    "supportsVision": true, "supportsMultipleImages": false
                }}}),
                Some(1),
            ),
            (
                json!({"model_spec": {"capabilities": {
                    "supportsVision": true, "supportsMultipleImages": true, "maxImages": 10
                }}}),
                Some(10),
            ),
        ] {
            let mut model = metadata.clone();
            model["id"] = json!("model");
            let model: ModelInfo = serde_json::from_value(model).expect("model");
            assert_eq!(model.image_input_limit(), expected, "{metadata}");
        }
    }

    #[test]
    fn cache_write_prices_are_recognized() {
        for (pricing, expected) in [
            (json!({"prompt":"0.1","input_cache_write":"0.2"}), true),
            (json!({"prompt":"0.1","input_cache_read":"0.02"}), false),
            (json!(null), false),
        ] {
            let info: ModelInfo =
                serde_json::from_value(json!({"id":"m","pricing":pricing})).unwrap();
            assert_eq!(info.has_cache_write_price(), expected, "{pricing}");
        }
    }

    #[test]
    fn limits_are_read_from_each_providers_model_list() {
        for (fields, expected) in [
            (json!({"context_length": 1000}), Some(1000)),
            (
                json!({"max_input_tokens": 1000, "max_tokens": 5}),
                Some(1000),
            ),
            (json!({"context_window": 1000}), Some(1000)),
            (
                json!({"context_window": {"context_length": 1000}, "context_length": 1000}),
                Some(1000),
            ),
            (
                json!({"context_window": null, "context_length": null}),
                None,
            ),
            (json!({"max_context_length": 1000}), Some(1000)),
            (json!({"max_model_len": 1000}), Some(1000)),
            (json!({"limits": {"max_context_length": 1000}}), Some(1000)),
            (
                json!({"model_spec": {"availableContextTokens": 1000}}),
                Some(1000),
            ),
            (json!({"context_length": 0}), None),
            (json!({}), None),
        ] {
            let mut model = fields.clone();
            model["id"] = json!("m");
            let info: ModelInfo = serde_json::from_value(model).unwrap();
            assert_eq!(info.context_limit(), expected, "{fields}");
        }
    }
}

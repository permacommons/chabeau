//! Types for talking to providers.
//!
//! - [`neutral`]: chat requests and stream events, independent of any provider.
//! - [`adapters`]: how each provider's protocol writes and reads them.
//! - This file: model listings and what they say about a model's abilities.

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
        self.input_modalities
            .iter()
            .any(|modality| modality.trim().eq_ignore_ascii_case("image"))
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
    /// Provider-specific capability metadata.
    #[serde(default)]
    pub capabilities: Option<Value>,
}

impl ModelInfo {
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
}

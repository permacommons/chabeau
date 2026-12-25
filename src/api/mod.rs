//! API payload types for chat and model endpoints.
//!
//! This module defines serializable request/response structs used across
//! provider integrations and streaming assembly in [`crate::core::chat_stream`].
//!
//! Key responsibilities include:
//! - chat request envelopes and streamed delta decoding.
//! - tool call schema types shared with command/tool execution flows.
//! - model metadata representations used by provider/model selection UIs.
//!
//! Ownership boundary: this layer is transport-format focused; connection logic
//! belongs to provider/client code in [`crate::core`] while presentation lives
//! in [`crate::ui`].

use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct ChatMessage {
    #[serde(skip)]
    pub anthropic_replay: Option<Vec<Value>>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub tool_result_is_error: bool,
    pub role: String,
    pub content: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_call_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_calls: Option<Vec<ChatToolCall>>,
}

impl ChatMessage {
    pub fn new(role: impl Into<String>, content: impl Into<String>) -> Self {
        Self {
            anthropic_replay: None,
            tool_result_is_error: false,
            role: role.into(),
            content: content.into(),
            name: None,
            tool_call_id: None,
            tool_calls: None,
        }
    }

    pub fn system(content: impl Into<String>) -> Self {
        Self::new("system", content)
    }

    pub fn user(content: impl Into<String>) -> Self {
        Self::new("user", content)
    }

    pub fn assistant(content: impl Into<String>) -> Self {
        Self::new("assistant", content)
    }

    pub fn tool_result(
        tool_call_id: Option<String>,
        content: impl Into<String>,
        is_error: bool,
    ) -> Self {
        Self {
            tool_result_is_error: is_error,
            tool_call_id,
            ..Self::new("tool", content)
        }
    }

    pub fn with_tool_calls(mut self, tool_calls: Vec<ChatToolCall>) -> Self {
        self.tool_calls = Some(tool_calls);
        self
    }
}

#[derive(Serialize)]
pub struct ChatRequest {
    pub model: String,
    pub messages: Vec<ChatMessage>,
    pub stream: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tools: Option<Vec<ChatToolDefinition>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_tokens: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub temperature: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stop: Option<Vec<String>>,
}

#[derive(Deserialize)]
pub struct ChatResponseDelta {
    pub content: Option<Value>,
    #[serde(default)]
    pub tool_calls: Option<Vec<ChatToolCallDelta>>,
}

#[derive(Deserialize)]
pub struct ChatResponseChoice {
    pub delta: ChatResponseDelta,
    #[serde(default)]
    pub finish_reason: Option<String>,
}

#[derive(Deserialize)]
pub struct ChatToolCallFunctionDelta {
    pub name: Option<String>,
    pub arguments: Option<String>,
}

#[derive(Deserialize)]
pub struct ChatToolCallDelta {
    pub index: Option<u32>,
    pub id: Option<String>,
    #[serde(rename = "type")]
    pub kind: Option<String>,
    pub function: Option<ChatToolCallFunctionDelta>,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct ChatToolCall {
    pub id: String,
    #[serde(rename = "type")]
    pub kind: String,
    pub function: ChatToolCallFunction,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct ChatToolCallFunction {
    pub name: String,
    pub arguments: String,
}

#[derive(Serialize, Clone)]
pub struct ChatToolDefinition {
    #[serde(rename = "type")]
    pub kind: String,
    pub function: ChatToolFunction,
}

#[derive(Serialize, Clone)]
pub struct ChatToolFunction {
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    pub parameters: Value,
}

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

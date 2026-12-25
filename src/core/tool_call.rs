//! Requests to run a tool or fetch an MCP prompt, and the output of a tool.
//!
//! Completed calls are stored as described in [`super::tool_history`].

use crate::core::attachments::{extract_files, FileAttachment};
use crate::core::image::{extract_mcp_images_from_payload, ImageAttachment};

/// Output of a completed tool call, tagged by how its payload may be read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ToolCallOutput {
    /// Serialized MCP-style result whose JSON carries `isError` and image blocks.
    Structured(String),
    /// Plain text that is never inspected for error flags or images.
    Text(String),
    /// Text plus images for the model, not the transcript, to view.
    ModelImages {
        text: String,
        images: Vec<ImageAttachment>,
    },
    /// Payload describing a failure reported by the tool.
    Error(String),
}

/// What a [`ToolCallOutput`] contains.
#[derive(Default)]
pub struct ToolCallOutputParts {
    pub payload: String,
    pub is_error: bool,
    /// Images to show in the transcript.
    pub images: Vec<ImageAttachment>,
    /// Images to send to the model.
    pub model_images: Vec<ImageAttachment>,
    /// Other binary files, taken out of the payload.
    pub files: Vec<FileAttachment>,
}

impl ToolCallOutput {
    pub fn into_parts(self) -> ToolCallOutputParts {
        let mut parts = ToolCallOutputParts::default();
        match self {
            Self::Structured(payload) => {
                parts.is_error = serde_json::from_str::<serde_json::Value>(&payload)
                    .ok()
                    .and_then(|value| value.get("isError").and_then(serde_json::Value::as_bool))
                    .unwrap_or(false);
                parts.images = extract_mcp_images_from_payload(&payload);
                (parts.payload, parts.files) = extract_files(payload);
            }
            Self::Text(payload) => parts.payload = payload,
            Self::ModelImages { text, images } => {
                parts.payload = text;
                parts.model_images = images;
            }
            Self::Error(payload) => {
                parts.payload = payload;
                parts.is_error = true;
            }
        }
        parts
    }
}

#[derive(Debug, Clone)]
pub struct ToolCallRequest {
    pub server_id: String,
    pub tool_name: String,
    pub arguments: Option<serde_json::Map<String, serde_json::Value>>,
    pub raw_arguments: String,
    pub tool_call_id: Option<String>,
}

#[derive(Debug, Clone)]
pub struct McpPromptRequest {
    pub server_id: String,
    pub prompt_name: String,
    pub arguments: std::collections::HashMap<String, String>,
}

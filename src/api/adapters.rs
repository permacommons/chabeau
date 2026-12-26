//! Translation boundary between the neutral API model and provider wire formats.

mod anthropic;
mod gemini;
mod openai;
mod responses;
#[cfg(test)]
mod tests;

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::neutral::{
    ChatCompletionResult, ChatRequest, FinishReason, ProviderError, StreamEvent, Usage,
};
use crate::core::image::{parse_data_uri_image, ImageAttachment};
use anthropic::{AnthropicAdapter, AnthropicBlock};
use gemini::ThoughtTags;
use openai::{OpenAiAdapter, OpenAiCalls, OpenAiReasoning};
use responses::{ResponsesAdapter, ResponsesStream};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum AdapterKind {
    #[default]
    OpenaiChatCompletions,
    OpenaiResponses,
    AnthropicMessages,
}

impl AdapterKind {
    pub fn adapter(self) -> &'static dyn ProviderAdapter {
        match self {
            Self::OpenaiChatCompletions => &OpenAiAdapter,
            Self::OpenaiResponses => &ResponsesAdapter,
            Self::AnthropicMessages => &AnthropicAdapter,
        }
    }

    pub fn stream_decoder(self) -> StreamDecoder {
        StreamDecoder {
            adapter: self.adapter(),
            state: StreamState::default(),
            reasoning: false,
        }
    }
}

pub trait ProviderAdapter: Send + Sync {
    fn endpoint(&self) -> &'static str;
    fn encode_request(&self, request: &ChatRequest) -> Value;
    fn decode_completion(&self, payload: &str) -> Result<ChatCompletionResult, String>;
    /// Reads the `usage` of a response.
    fn decode_usage(&self, value: &Value) -> Usage;
    fn decode_stream_event(&self, payload: &str, state: &mut StreamState) -> Vec<StreamEvent>;

    /// Whether requests must state an output limit.
    fn requires_max_tokens(&self) -> bool {
        false
    }

    fn finish_stream(&self, state: &mut StreamState) -> Vec<StreamEvent>;

    fn decode_event(&self, payload: &str) -> Vec<StreamEvent> {
        self.decode_stream_event(payload, &mut StreamState::default())
    }
}

pub struct StreamDecoder {
    adapter: &'static dyn ProviderAdapter,
    state: StreamState,
    /// Whether the last output was reasoning.
    reasoning: bool,
}

impl StreamDecoder {
    /// Takes thinking in `<thought>` tags out of the answer.
    pub fn separate_thought_tags(&mut self) {
        self.state.thought_tags = Some(ThoughtTags::default());
    }

    pub fn decode_event(&mut self, payload: &str) -> Vec<StreamEvent> {
        self.adapter.decode_stream_event(payload, &mut self.state)
    }

    /// Whether an event begins a stretch of reasoning. Must see every event in
    /// order. Other output ends a stretch.
    pub fn starts_reasoning(&mut self, event: &StreamEvent) -> bool {
        match event {
            StreamEvent::ReasoningDelta(_) => !std::mem::replace(&mut self.reasoning, true),
            StreamEvent::TextDelta(text) if text.is_empty() => false,
            StreamEvent::TextDelta(_) | StreamEvent::Image(_) | StreamEvent::ToolCallDelta(_) => {
                self.reasoning = false;
                false
            }
            _ => false,
        }
    }

    pub fn finish(mut self) -> Vec<StreamEvent> {
        self.adapter.finish_stream(&mut self.state)
    }
}

#[derive(Default)]
pub struct StreamState {
    selected_choice: Option<u64>,
    finish_reason: Option<FinishReason>,
    openai_reasoning: OpenAiReasoning,
    openai_calls: OpenAiCalls,
    /// Set if thinking may arrive inside the answer.
    thought_tags: Option<ThoughtTags>,
    responses: ResponsesStream,
    anthropic_blocks: BTreeMap<u32, AnthropicBlock>,
    anthropic_unmatched_block: bool,
}

/// Output limit for models whose own maximum is unknown, when one is required.
pub const FALLBACK_MAX_TOKENS: i64 = 64_000;

/// Unwraps errors that come in an array, as Gemini's do.
pub(crate) fn error_object(value: &Value) -> &Value {
    match value.as_array().map(Vec::as_slice) {
        Some([only]) => only,
        _ => value,
    }
}

pub(crate) fn provider_error(value: &Value, payload: &str) -> ProviderError {
    let error = value.get("error").unwrap_or(value);
    let kind = error
        .get("type")
        .or_else(|| value.get("type"))
        .and_then(Value::as_str);
    ProviderError {
        message: error
            .get("message")
            .and_then(Value::as_str)
            .or_else(|| error.as_str())
            .or_else(|| value.get("message").and_then(Value::as_str))
            .unwrap_or("Provider returned an error")
            .to_string(),
        code: error
            .get("code")
            .or_else(|| error.pointer("/details/error_code"))
            .or_else(|| value.get("code"))
            .and_then(|v| {
                v.as_str()
                    .map(str::to_owned)
                    .or_else(|| v.as_i64().map(|n| n.to_string()))
            }),
        kind: kind.map(str::to_owned),
        raw_payload: Some(payload.to_owned()),
    }
}

fn missing_content(finish_reason: &Value) -> String {
    let notice = finish_reason
        .as_str()
        .and_then(|reason| FinishReason::parse(reason).incomplete_notice());
    match notice {
        Some(notice) => format!("Completion response missing content. {notice}"),
        None => "Completion response missing content.".to_string(),
    }
}

fn stream_error(message: &str) -> StreamEvent {
    StreamEvent::Failed(ProviderError {
        message: message.into(),
        code: None,
        kind: Some("decode_error".into()),
        raw_payload: None,
    })
}

fn image_from_content_part(part: &Value) -> Option<ImageAttachment> {
    let kind = part.get("type").and_then(Value::as_str).unwrap_or_default();
    if matches!(kind, "image_url" | "input_image" | "image") {
        let url = part
            .get("image_url")
            .and_then(|image_url| {
                image_url
                    .as_str()
                    .or_else(|| image_url.get("url").and_then(Value::as_str))
            })
            .or_else(|| part.get("url").and_then(Value::as_str));
        let alt = part.get("alt").and_then(Value::as_str);
        if let Some(url) = url {
            if let Some(attachment) = parse_data_uri_image(url, alt) {
                return Some(attachment);
            }
        }
        let data = part.get("data").and_then(Value::as_str)?;
        let mime = part
            .get("mimeType")
            .or_else(|| part.get("mime_type"))
            .and_then(Value::as_str)
            .filter(|mime| !mime.trim().is_empty())
            .unwrap_or("image/png");
        let mut attachment = ImageAttachment::new(mime.trim(), data.trim());
        if let Some(alt) = alt {
            attachment = attachment.with_alt(alt);
        }
        return Some(attachment);
    }
    None
}

/// Text that introduces an image, so models can tell several apart.
fn image_label(image: &ImageAttachment) -> String {
    let label = image.label.as_deref().or(image.alt.as_deref());
    format!("{}:", label.unwrap_or("Image"))
}

/// The cost as reported by OpenRouter. With the user's own key for the upstream
/// provider, `cost` is only OpenRouter's fee.
fn reported_cost(usage: &Value) -> Option<f64> {
    let cost = usage["cost"].as_f64()?;
    let upstream = usage["cost_details"]["upstream_inference_cost"]
        .as_f64()
        .filter(|_| usage["is_byok"] == true);
    Some(cost + upstream.unwrap_or(0.0))
}

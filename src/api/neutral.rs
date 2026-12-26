//! Provider-neutral chat requests and normalized streaming events.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::core::image::ImageAttachment;
use crate::core::user_attachments::MediaFile;

/// A request to a chat model. Each adapter writes it in its provider's format.
#[derive(Clone, Debug, Default)]
pub struct ChatRequest {
    pub model: String,
    pub messages: Vec<ChatMessage>,
    pub stream: bool,
    pub tools: Vec<Tool>,
    /// Most tokens to generate. `None` leaves the limit to the provider, or uses
    /// the model's own maximum if the protocol requires a value.
    pub max_tokens: Option<i64>,
    pub temperature: Option<f64>,
    pub stop: Option<Vec<String>>,
    /// Ask the provider to cache the prompt for later requests. Only for providers
    /// that need to be asked: cache writes can cost more than plain input.
    pub cache_prompt: bool,
    /// An ID that keeps the requests of a conversation on the same server, where its
    /// prompt is cached, and the field to send it in.
    pub routing_key: Option<(RoutingField, String)>,
    /// Ask for token usage at the end of an OpenAI-style stream.
    pub include_usage: bool,
    /// Send audio and video as generic files in Chat Completions.
    pub media_as_files: bool,
    /// How much to reason. `None` leaves it to the provider.
    pub effort: Option<Effort>,
    /// Ask for the text of the model's thinking. Only for models that think anyway
    /// and providers that need to be asked. Chat Completions uses Gemini's field.
    pub show_thinking: bool,
}

/// A request field for an ID that tells the provider which requests belong together.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RoutingField {
    PromptCacheKey,
    SessionId,
}

impl RoutingField {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::PromptCacheKey => "prompt_cache_key",
            Self::SessionId => "session_id",
        }
    }
}

/// How much a model reasons before it answers, from least to most.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Effort {
    /// No reasoning. The APIs call this `none`.
    Off,
    Minimal,
    Low,
    Medium,
    High,
    Xhigh,
    Max,
}

impl Effort {
    pub const ALL: [Self; 7] = [
        Self::Off,
        Self::Minimal,
        Self::Low,
        Self::Medium,
        Self::High,
        Self::Xhigh,
        Self::Max,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Off => "none",
            Self::Minimal => "minimal",
            Self::Low => "low",
            Self::Medium => "medium",
            Self::High => "high",
            Self::Xhigh => "xhigh",
            Self::Max => "max",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|level| value.eq_ignore_ascii_case(level.as_str()))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    System,
    User,
    Assistant,
    Tool,
}

impl Role {
    pub fn as_str(self) -> &'static str {
        match self {
            Role::System => "system",
            Role::User => "user",
            Role::Assistant => "assistant",
            Role::Tool => "tool",
        }
    }
}

/// A message as sent to a model. The transcript has its own type,
/// [`crate::core::message::Message`].
#[derive(Clone, Debug)]
pub struct ChatMessage {
    pub role: Role,
    pub content: String,
    /// Calls made by an assistant message.
    pub tool_calls: Vec<ToolCall>,
    /// The call that a tool message answers.
    pub tool_call_id: Option<String>,
    pub tool_result_is_error: bool,
    /// Images that a user message or tool result contains.
    pub images: Vec<ImageAttachment>,
    /// Other files that a user message contains.
    pub media: Vec<MediaFile>,
    /// What an assistant message contained besides text and tool calls, to be
    /// sent back while the turn is in progress.
    pub replay: Option<Replay>,
    /// The message is left out of later requests, so a prompt cache should also
    /// end before it.
    pub transient: bool,
}

impl ChatMessage {
    pub fn new(role: Role, content: impl Into<String>) -> Self {
        Self {
            role,
            content: content.into(),
            tool_calls: Vec::new(),
            tool_call_id: None,
            tool_result_is_error: false,
            images: Vec::new(),
            media: Vec::new(),
            replay: None,
            transient: false,
        }
    }

    pub fn system(content: impl Into<String>) -> Self {
        Self::new(Role::System, content)
    }

    pub fn user(content: impl Into<String>) -> Self {
        Self::new(Role::User, content)
    }

    pub fn assistant(content: impl Into<String>) -> Self {
        Self::new(Role::Assistant, content)
    }

    pub fn tool_result(
        tool_call_id: Option<String>,
        content: impl Into<String>,
        is_error: bool,
    ) -> Self {
        Self {
            tool_result_is_error: is_error,
            tool_call_id,
            ..Self::new(Role::Tool, content)
        }
    }

    pub fn with_images(mut self, images: Vec<ImageAttachment>) -> Self {
        self.images = images;
        self
    }

    pub fn with_tool_calls(mut self, tool_calls: Vec<ToolCall>) -> Self {
        self.tool_calls = tool_calls;
        self
    }
}

/// Reasoning in the form a provider sent it. It only makes sense to the provider
/// and model it came from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Replay {
    /// Every content block of an Anthropic message, including text and tool calls.
    AnthropicBlocks(Vec<Value>),
    /// Every output item of an OpenAI response, including text and tool calls.
    ResponseItems(Vec<Value>),
    /// The `reasoning_details` field, used by OpenRouter and Venice.
    ReasoningDetails(Vec<Value>),
    /// The `reasoning` field, used by Cerebras and others.
    ReasoningText(String),
    /// Mistral's `thinking` chunks, which come before the text of the message.
    ThinkingChunks(Vec<Value>),
    /// The `id` and `extra_content` of tool calls. Gemini signs its calls there.
    CallExtras(Vec<Value>),
}

/// The id for a tool call that came without one.
pub fn fallback_call_id(index: u32) -> String {
    format!("tool-call-{index}")
}

impl Replay {
    /// Whether it may be signed, and so be tied to the request that it answered.
    pub fn is_bound_to_request(&self) -> bool {
        matches!(
            self,
            Self::AnthropicBlocks(_)
                | Self::ResponseItems(_)
                | Self::ReasoningDetails(_)
                | Self::CallExtras(_)
        )
    }

    /// Follows a change to the id of a tool call, which the replayed parts can
    /// contain.
    pub fn rename_call(&mut self, from: &str, to: &str) {
        let (parts, field) = match self {
            Self::ReasoningDetails(parts) | Self::CallExtras(parts) => (parts, "id"),
            Self::ResponseItems(items) => (items, "call_id"),
            _ => return,
        };
        for part in parts {
            if part[field] == from {
                part[field] = to.into();
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ToolCall {
    pub id: String,
    pub name: String,
    /// JSON, exactly as the model wrote it.
    pub arguments: String,
}

#[derive(Clone, Debug)]
pub struct ChatCompletionResult {
    pub content: String,
    pub images: Vec<ImageAttachment>,
    pub finish_reason: Option<String>,
}

/// A tool that the model may call.
#[derive(Clone, Debug, PartialEq)]
pub struct Tool {
    pub name: String,
    pub description: Option<String>,
    pub input_schema: Value,
}

#[derive(Clone, Debug, PartialEq)]
pub enum StreamEvent {
    TextDelta(String),
    Image(ImageAttachment),
    ToolCallDelta(ToolCallDelta),
    ReasoningDelta(String),
    Replay(Replay),
    Status {
        status: String,
        message: Option<String>,
    },
    Usage(Usage),
    Completed {
        finish_reason: Option<FinishReason>,
    },
    Failed(ProviderError),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ToolCallDelta {
    pub index: u32,
    pub id: Option<String>,
    pub name: Option<String>,
    pub arguments: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Usage {
    /// All input tokens, including cached ones.
    pub input_tokens: Option<u64>,
    /// Input tokens read from the provider's prompt cache.
    pub cached_input_tokens: Option<u64>,
    /// Input tokens written to the cache, which may cost more than others.
    pub cache_write_tokens: Option<u64>,
    /// All output tokens, including those for reasoning.
    pub output_tokens: Option<u64>,
    pub reasoning_tokens: Option<u64>,
    pub total_tokens: Option<u64>,
    /// What the provider charges for the request, in US dollars.
    pub cost: Option<f64>,
}

impl Usage {
    /// Applies a later report from the same response. Counts are running totals.
    pub fn update(&mut self, later: Usage) {
        self.input_tokens = later.input_tokens.or(self.input_tokens);
        self.cached_input_tokens = later.cached_input_tokens.or(self.cached_input_tokens);
        self.cache_write_tokens = later.cache_write_tokens.or(self.cache_write_tokens);
        self.output_tokens = later.output_tokens.or(self.output_tokens);
        self.reasoning_tokens = later.reasoning_tokens.or(self.reasoning_tokens);
        self.total_tokens = later.total_tokens.or(self.total_tokens);
        self.cost = later.cost.or(self.cost);
    }

    /// Adds the usage of another request.
    pub fn add(&mut self, other: &Usage) {
        fn sum<T: std::ops::Add<Output = T>>(a: Option<T>, b: Option<T>) -> Option<T> {
            match (a, b) {
                (Some(a), Some(b)) => Some(a + b),
                (a, b) => a.or(b),
            }
        }
        self.input_tokens = sum(self.input_tokens, other.input_tokens);
        self.cached_input_tokens = sum(self.cached_input_tokens, other.cached_input_tokens);
        self.cache_write_tokens = sum(self.cache_write_tokens, other.cache_write_tokens);
        self.output_tokens = sum(self.output_tokens, other.output_tokens);
        self.reasoning_tokens = sum(self.reasoning_tokens, other.reasoning_tokens);
        self.total_tokens = sum(self.total_tokens, other.total_tokens);
        self.cost = sum(self.cost, other.cost);
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FinishReason {
    Stop,
    Length,
    ToolCalls,
    ContentFilter,
    ContextWindow,
    Other(String),
}

impl FinishReason {
    /// Reads the value a provider reports.
    pub fn parse(value: &str) -> Self {
        match value {
            "stop" | "end_turn" | "stop_sequence" => Self::Stop,
            "length" | "max_tokens" => Self::Length,
            "tool_calls" | "tool_use" => Self::ToolCalls,
            "content_filter" | "refusal" => Self::ContentFilter,
            "model_context_window_exceeded" | "model_length" => Self::ContextWindow,
            other => Self::Other(other.into()),
        }
    }

    /// What to tell the user when the response is incomplete.
    pub fn incomplete_notice(&self) -> Option<&'static str> {
        match self {
            Self::Length => {
                Some("The response was cut off because it reached the output token limit.")
            }
            Self::ContextWindow => {
                Some("The response was cut off because the model's context window is full.")
            }
            Self::ContentFilter => {
                Some("The response was stopped by a refusal or the provider's content filter.")
            }
            Self::Stop | Self::ToolCalls | Self::Other(_) => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProviderError {
    pub message: String,
    pub code: Option<String>,
    pub kind: Option<String>,
    pub raw_payload: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn renamed_calls_are_renamed_in_replayed_items() {
        let items = |id: &str| {
            Replay::ResponseItems(vec![
                json!({"type":"reasoning","id":"rs_1"}),
                json!({"type":"function_call","id":"fc_1","call_id":id}),
            ])
        };
        let mut replay = items("call-0");
        replay.rename_call("call-0", "call-0-2");
        assert_eq!(replay, items("call-0-2"));
    }
}

//! Provider-neutral chat requests and normalized streaming events.

use serde_json::Value;

use crate::core::image::ImageAttachment;

/// A request to a chat model. Each adapter writes it in its provider's format.
#[derive(Clone, Debug)]
pub struct ChatRequest {
    pub model: String,
    pub messages: Vec<ChatMessage>,
    pub stream: bool,
    pub tools: Vec<Tool>,
    pub max_tokens: Option<i64>,
    pub temperature: Option<f64>,
    pub stop: Option<Vec<String>>,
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
    /// Images a tool returned for the model to view.
    pub images: Vec<ImageAttachment>,
    /// Original content of an assistant message, which Anthropic needs back
    /// unchanged while a tool round is in progress. Replaces the other fields.
    pub anthropic_replay: Option<Vec<Value>>,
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
            anthropic_replay: None,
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

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StreamEvent {
    TextDelta(String),
    Image(ImageAttachment),
    ToolCallDelta(ToolCallDelta),
    ReasoningDelta(String),
    AnthropicReplay(Vec<Value>),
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

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Usage {
    pub input_tokens: Option<u64>,
    pub output_tokens: Option<u64>,
    pub total_tokens: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FinishReason {
    Stop,
    Length,
    ToolCalls,
    ContentFilter,
    Other(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProviderError {
    pub message: String,
    pub code: Option<String>,
    pub kind: Option<String>,
    pub retryable: bool,
    pub raw_payload: Option<String>,
}

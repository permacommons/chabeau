//! SSE streaming pipeline for chat completions.
//!
//! This module provides [`ChatStreamService`], which handles outgoing API
//! requests and processes Server-Sent Events (SSE) streams. Each stream runs
//! in a Tokio task, posts [`StreamMessage`] frames into an unbounded channel,
//! normalizes malformed input, and reports API errors with helpful summaries.
//!
//! Cancellation tokens allow user interrupts to stop streaming promptly.
//!
//! See also: [`spawn_stream`](ChatStreamService::spawn_stream), [`StreamParams`]

use futures_util::StreamExt;
use memchr::memchr2;
use tokio::sync::mpsc;

use crate::api::adapters::{AdapterKind, StreamDecoder};
use crate::api::neutral::{
    ChatCompletionResult, ContentPart, Message, Request, Role, StreamEvent, Tool, Usage,
};
use crate::api::{ChatMessage, ChatRequest, ChatToolDefinition};
use crate::core::image::ImageAttachment;
use crate::core::message::AppMessageKind;
use crate::utils::url::construct_api_url;

/// Messages emitted by the SSE streaming service.
///
/// These messages are sent through the channel returned by
/// [`ChatStreamService::new`] and represent different events
/// during the streaming lifecycle.
#[derive(Clone, Debug)]
pub enum StreamMessage {
    /// A content chunk received from the streaming API response.
    Chunk(String),

    /// An image returned by the streaming API response.
    Image(ImageAttachment),

    /// A tool call delta received from the streaming API response.
    ToolCallDelta(ToolCallDelta),

    /// Token accounting reported by the provider.
    Usage(Usage),

    /// Original assistant content needed by Anthropic tool continuations.
    AnthropicReplay(Vec<serde_json::Value>),

    /// An error occurred during streaming (e.g., API error, network failure).
    Error(String),

    /// An application-level message with metadata for display in the UI.
    ///
    /// See [`AppMessageKind`] for message severity levels.
    App {
        /// The kind of application message (info, warning, error).
        kind: AppMessageKind,
        /// The message content to display.
        content: String,
    },

    /// The stream has ended (received `[DONE]` signal from API).
    End,
}

#[derive(Clone, Debug)]
pub struct ToolCallDelta {
    pub index: u32,
    pub id: Option<String>,
    pub name: Option<String>,
    pub arguments: Option<String>,
}

/// Request a non-streaming completion. Anthropic authentication uses the shared
/// same-origin client. Bearer authentication uses the supplied client.
pub async fn request_chat_completion(
    client: &reqwest::Client,
    base_url: &str,
    api_key: &str,
    auth_mode: &str,
    adapter: AdapterKind,
    request: ChatRequest,
) -> Result<ChatCompletionResult, String> {
    let adapter = adapter.adapter();
    let chat_url = construct_api_url(base_url, adapter.endpoint());
    let http_request = crate::utils::auth::provider_request(
        client,
        reqwest::Method::POST,
        chat_url,
        auth_mode,
        api_key,
    )
    .map_err(|error| error.to_string())?;

    let response = http_request
        .json(&adapter.encode_request(&request.into()))
        .send()
        .await
        .map_err(|err| err.to_string())?;

    if !response.status().is_success() {
        let error_text = response
            .text()
            .await
            .unwrap_or_else(|_| "<no body>".to_string());
        return Err(format_api_error(&error_text));
    }

    let body = response.text().await.map_err(|err| err.to_string())?;
    adapter.decode_completion(&body)
}

impl From<ChatRequest> for Request {
    fn from(request: ChatRequest) -> Self {
        Self {
            model: request.model,
            messages: request.messages.into_iter().map(Message::from).collect(),
            stream: request.stream,
            tools: request
                .tools
                .unwrap_or_default()
                .into_iter()
                .map(|tool| Tool {
                    name: tool.function.name,
                    description: tool.function.description,
                    input_schema: tool.function.parameters,
                })
                .collect(),
            max_tokens: request.max_tokens,
            temperature: request.temperature,
            stop: request.stop,
        }
    }
}

impl From<ChatMessage> for Message {
    fn from(message: ChatMessage) -> Self {
        let role = match message.role.as_str() {
            "system" => Role::System,
            "assistant" => Role::Assistant,
            "tool" => Role::Tool,
            _ => Role::User,
        };
        let content = if let Some(tool_call_id) = message.tool_call_id {
            vec![ContentPart::ToolResult {
                tool_call_id,
                content: message.content,
                is_error: message.tool_result_is_error,
            }]
        } else {
            let mut content = vec![ContentPart::Text {
                text: message.content,
            }];
            content.extend(message.tool_calls.into_iter().flatten().map(|call| {
                ContentPart::ToolCall {
                    id: call.id,
                    name: call.function.name,
                    arguments: call.function.arguments,
                }
            }));
            if let Some(blocks) = message.anthropic_replay {
                content.push(ContentPart::AnthropicReplay { blocks });
            }
            content
        };
        Self {
            role,
            content,
            name: message.name,
        }
    }
}

fn route_normalized_event(
    event: StreamEvent,
    tx: &mpsc::UnboundedSender<(StreamMessage, u64)>,
    stream_id: u64,
) -> bool {
    let message = match event {
        StreamEvent::TextDelta(text) => Some(StreamMessage::Chunk(text)),
        StreamEvent::Image(image) => Some(StreamMessage::Image(image)),
        StreamEvent::ToolCallDelta(delta) => Some(StreamMessage::ToolCallDelta(ToolCallDelta {
            index: delta.index,
            id: delta.id,
            name: delta.name,
            arguments: delta.arguments,
        })),
        StreamEvent::Usage(usage) => Some(StreamMessage::Usage(usage)),
        StreamEvent::AnthropicReplay(blocks) => Some(StreamMessage::AnthropicReplay(blocks)),
        StreamEvent::Warning(content) => Some(StreamMessage::App {
            kind: AppMessageKind::Warning,
            content,
        }),
        StreamEvent::Failed(error) => {
            send_stream_error(
                error.raw_payload.as_deref().unwrap_or(&error.message),
                tx,
                stream_id,
            );
            return true;
        }
        StreamEvent::Completed { .. } => Some(StreamMessage::End),
        StreamEvent::ReasoningDelta(_) | StreamEvent::Status { .. } => None,
    };
    if let Some(message) = message {
        let done = matches!(message, StreamMessage::End);
        let _ = tx.send((message, stream_id));
        done
    } else {
        false
    }
}

fn send_stream_error(
    error: &str,
    tx: &mpsc::UnboundedSender<(StreamMessage, u64)>,
    stream_id: u64,
) {
    let _ = tx.send((StreamMessage::Error(format_api_error(error)), stream_id));
    let _ = tx.send((StreamMessage::End, stream_id));
}

fn process_sse_payload(
    payload: &str,
    decoder: &mut StreamDecoder,
    tx: &mpsc::UnboundedSender<(StreamMessage, u64)>,
    stream_id: u64,
) -> bool {
    decoder
        .decode_event(payload)
        .into_iter()
        .any(|event| route_normalized_event(event, tx, stream_id))
}

fn route_sse_frame(
    frame: SseFrame,
    decoder: &mut StreamDecoder,
    tx: &mpsc::UnboundedSender<(StreamMessage, u64)>,
    stream_id: u64,
) -> bool {
    match frame {
        SseFrame::Data(payload) => process_sse_payload(&payload, decoder, tx, stream_id),
        SseFrame::InterruptedEvent => {
            send_stream_error(
                "Response stream ended in the middle of an SSE event.",
                tx,
                stream_id,
            );
            true
        }
        SseFrame::AppMessage { kind, content } => {
            if !content.trim().is_empty() {
                let _ = tx.send((StreamMessage::App { kind, content }, stream_id));
            }
            false
        }
    }
}

/// Frames parsed from Server-Sent Events stream.
///
/// SSE data can represent either chat content or application-level messages
/// (e.g., warnings about malformed UTF-8).
#[derive(Debug, PartialEq, Eq, Clone)]
pub enum SseFrame {
    /// The joined data fields of a complete SSE event.
    Data(String),

    /// The transport closed with event data still pending.
    InterruptedEvent,

    /// An application message generated during stream processing.
    AppMessage {
        /// Message severity level.
        kind: AppMessageKind,
        /// Message content.
        content: String,
    },
}

/// Parses byte chunks into complete SSE events.
pub trait SseFramer {
    /// Buffers partial lines and emits events after their blank-line delimiter.
    fn push(&mut self, chunk: &[u8]) -> Vec<SseFrame>;

    /// Discards an unfinished event and reports interrupted data at EOF.
    fn finish(&mut self) -> Vec<SseFrame>;
}

/// SSE framer with UTF-8 validation and support for LF, CRLF, and CR.
#[derive(Default)]
pub struct SimpleSseFramer {
    buffer: Vec<u8>,
    data: Option<String>,
    invalid_event: bool,
    saw_first_line: bool,
    skip_lf: bool,
    utf8_warning_emitted: bool,
}

impl SimpleSseFramer {
    /// Creates a new SSE framer with an empty buffer.
    pub fn new() -> Self {
        Self::default()
    }

    fn process_line(&mut self, bytes: &[u8], frames: &mut Vec<SseFrame>) {
        let bytes = if std::mem::replace(&mut self.saw_first_line, true) {
            bytes
        } else {
            bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(bytes)
        };

        if bytes.is_empty() {
            if let Some(data) = self.data.take() {
                if !self.invalid_event {
                    frames.push(SseFrame::Data(data));
                }
            }
            self.invalid_event = false;
            return;
        }

        let line = match std::str::from_utf8(bytes) {
            Ok(line) => line,
            Err(err) => {
                self.invalid_event = true;
                if !self.utf8_warning_emitted {
                    self.utf8_warning_emitted = true;
                    frames.push(SseFrame::AppMessage {
                        kind: AppMessageKind::Warning,
                        content: format!(
                            "Received invalid UTF-8 in response stream: {err}. Bytes were ignored. Additional invalid UTF-8 warnings will be suppressed."
                        ),
                    });
                }
                return;
            }
        };
        let value = match line.split_once(':') {
            Some(("data", value)) => value.strip_prefix(' ').unwrap_or(value),
            None if line == "data" => "",
            _ => return,
        };
        if let Some(data) = &mut self.data {
            data.push('\n');
            data.push_str(value);
        } else {
            self.data = Some(value.to_owned());
        }
    }
}

impl SseFramer for SimpleSseFramer {
    fn push(&mut self, chunk: &[u8]) -> Vec<SseFrame> {
        if chunk.is_empty() {
            return Vec::new();
        }
        let mut buffer = std::mem::take(&mut self.buffer);
        buffer.extend_from_slice(chunk);
        let mut frames = Vec::new();
        let mut line_start = usize::from(std::mem::take(&mut self.skip_lf) && buffer[0] == b'\n');

        while let Some(relative_end) = memchr2(b'\r', b'\n', &buffer[line_start..]) {
            let line_end = line_start + relative_end;
            self.process_line(&buffer[line_start..line_end], &mut frames);

            line_start = line_end + 1;
            if buffer[line_end] == b'\r' {
                match buffer.get(line_start) {
                    Some(b'\n') => line_start += 1,
                    None => self.skip_lf = true,
                    _ => {}
                }
            }
        }

        buffer.drain(..line_start);
        self.buffer = buffer;
        frames
    }

    fn finish(&mut self) -> Vec<SseFrame> {
        let interrupted = self.data.take().is_some()
            || self.buffer.starts_with(b"data:")
            || self.buffer == b"data";
        self.buffer.clear();
        if interrupted {
            vec![SseFrame::InterruptedEvent]
        } else {
            Vec::new()
        }
    }
}

fn extract_error_summary(value: &serde_json::Value) -> Option<String> {
    let summary = value
        .pointer("/error/message")
        .and_then(|v| v.as_str())
        .map(str::to_owned)
        .or_else(|| {
            value.get("error").and_then(|v| match v {
                serde_json::Value::String(s) => Some(s.to_string()),
                serde_json::Value::Object(map) => map
                    .get("message")
                    .and_then(|message| message.as_str().map(str::to_owned)),
                _ => None,
            })
        })
        .or_else(|| {
            value
                .get("message")
                .and_then(|v| v.as_str().map(str::to_owned))
        });

    summary.map(|text| {
        let collapsed = text.split_whitespace().collect::<Vec<_>>().join(" ");
        collapsed.trim().to_string()
    })
}

pub(crate) fn format_api_error(error_text: &str) -> String {
    let trimmed = error_text.trim();

    if trimmed.is_empty() {
        return "API Error:\n```\n<empty>\n```".to_string();
    }

    if let Ok(json_value) = serde_json::from_str::<serde_json::Value>(trimmed) {
        if let Ok(pretty_json) = serde_json::to_string_pretty(&json_value) {
            if let Some(summary) = extract_error_summary(&json_value) {
                if !summary.is_empty() {
                    return format!("API Error: {}\n```json\n{}\n```", summary, pretty_json);
                }
            }
            return format!("API Error:\n```json\n{}\n```", pretty_json);
        }
    }

    if trimmed.starts_with('<') && trimmed.ends_with('>') {
        format!("API Error:\n```xml\n{}\n```", trimmed)
    } else {
        format!("API Error:\n```\n{}\n```", trimmed)
    }
}

/// Parameters for initiating a chat completion stream.
///
/// This struct packages all the necessary information to start a streaming
/// request to a chat API, including authentication, model selection, and
/// cancellation control.
pub struct StreamParams {
    /// HTTP client for bearer authentication. Anthropic authentication uses
    /// the shared same-origin client.
    pub client: reqwest::Client,

    /// Base URL of the API endpoint (e.g., `https://api.openai.com/v1`).
    pub base_url: String,

    /// API key for authentication.
    pub api_key: String,

    /// Provider identifier associated with the request.
    pub provider_name: String,

    /// Resolved authentication header mode.
    pub auth_mode: String,

    /// Wire protocol adapter selected by provider configuration.
    pub adapter: AdapterKind,

    /// Model identifier for the chat completion request.
    pub model: String,

    /// Conversation messages to send to the API.
    pub api_messages: Vec<ChatMessage>,

    /// Optional tool definitions to include with the request.
    pub tools: Option<Vec<ChatToolDefinition>>,

    /// Cancellation token to allow aborting the stream mid-flight.
    pub cancel_token: tokio_util::sync::CancellationToken,

    /// Unique identifier for this stream instance.
    pub stream_id: u64,
}

/// Service for managing SSE-based chat completion streams.
///
/// This service spawns background tasks to handle streaming API requests,
/// parses Server-Sent Events, and sends [`StreamMessage`] events through
/// an unbounded channel for consumption by the UI.
///
/// Each stream runs in its own Tokio task and can be cancelled mid-flight
/// using the provided cancellation token.
#[derive(Clone)]
pub struct ChatStreamService {
    tx: mpsc::UnboundedSender<(StreamMessage, u64)>,
}

impl ChatStreamService {
    /// Creates a new chat stream service and its message receiver.
    ///
    /// Returns a tuple of `(service, receiver)` where the receiver can be
    /// polled for [`StreamMessage`] events emitted by spawned streams.
    ///
    /// # Examples
    ///
    /// ```
    /// use chabeau::core::chat_stream::ChatStreamService;
    ///
    /// let (service, mut rx) = ChatStreamService::new();
    /// // Use service.spawn_stream() to start streams
    /// // Poll rx for incoming messages
    /// ```
    pub fn new() -> (Self, mpsc::UnboundedReceiver<(StreamMessage, u64)>) {
        let (tx, rx) = mpsc::unbounded_channel();
        (Self { tx }, rx)
    }

    /// Spawns a background task to stream chat completions.
    ///
    /// This method starts a new Tokio task that makes an HTTP request to the
    /// chat API, processes the SSE response stream, and sends messages through
    /// the channel returned by [`new`](Self::new).
    ///
    /// The stream automatically handles:
    /// - API authentication headers
    /// - SSE parsing and UTF-8 validation
    /// - Error formatting (JSON, XML, plain text)
    /// - Cancellation via the provided token
    ///
    /// # Arguments
    ///
    /// * `params` - Stream parameters including API credentials, model, and messages
    ///
    /// # Panics
    ///
    /// Does not panic. Errors are sent as [`StreamMessage::Error`] events.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # use chabeau::core::chat_stream::{ChatStreamService, StreamParams, StreamMessage};
    /// # use chabeau::api::ChatMessage;
    /// # use tokio_util::sync::CancellationToken;
    /// # #[tokio::main]
    /// # async fn main() {
    /// let (service, mut rx) = ChatStreamService::new();
    /// let client = reqwest::Client::new();
    /// let cancel_token = CancellationToken::new();
    ///
    /// let params = StreamParams {
    ///     client,
    ///     base_url: "https://api.openai.com/v1".to_string(),
    ///     api_key: "your-api-key".to_string(),
    ///     provider_name: "openai".to_string(),
    ///     auth_mode: "openai".to_string(),
    ///     adapter: chabeau::api::adapters::AdapterKind::OpenaiChatCompletions,
    ///     model: "gpt-4".to_string(),
    ///     api_messages: vec![
    ///         ChatMessage {
    ///             anthropic_replay: None,
    ///             tool_result_is_error: false,
    ///             role: "user".to_string(),
    ///             content: "Hello!".to_string(),
    ///             name: None,
    ///             tool_call_id: None,
    ///             tool_calls: None,
    ///         },
    ///     ],
    ///     tools: None,
    ///     cancel_token: cancel_token.clone(),
    ///     stream_id: 1,
    /// };
    ///
    /// service.spawn_stream(params);
    ///
    /// // Poll for messages
    /// while let Some((message, stream_id)) = rx.recv().await {
    ///     match message {
    ///         StreamMessage::Chunk(content) => println!("{}", content),
    ///         StreamMessage::Image(_image) => {}
    ///         StreamMessage::ToolCallDelta(_delta) => {}
    ///         StreamMessage::Usage(_) | StreamMessage::AnthropicReplay(_) => {}
    ///         StreamMessage::End => break,
    ///         StreamMessage::Error(err) => eprintln!("Error: {}", err),
    ///         StreamMessage::App { kind, content } => {
    ///             eprintln!("[{:?}] {}", kind, content);
    ///         }
    ///     }
    /// }
    /// # }
    /// ```
    pub fn spawn_stream(&self, params: StreamParams) {
        let tx_clone = self.tx.clone();
        tokio::spawn(async move {
            let StreamParams {
                client,
                base_url,
                api_key,
                provider_name: _,
                auth_mode,
                adapter,
                model,
                api_messages,
                tools,
                cancel_token,
                stream_id,
            } = params;

            let request = ChatRequest {
                model,
                messages: api_messages,
                stream: true,
                tools,
                max_tokens: None,
                temperature: None,
                stop: None,
            }
            .into();

            tokio::select! {
                _ = async {
                    let chat_url = construct_api_url(&base_url, adapter.adapter().endpoint());
                    let http_request = match crate::utils::auth::provider_request(
                        &client,
                        reqwest::Method::POST,
                        chat_url,
                        &auth_mode,
                        &api_key,
                    ) {
                        Ok(request) => request,
                        Err(error) => {
                            send_stream_error(&error.to_string(), &tx_clone, stream_id);
                            return;
                        }
                    };

                    match http_request
                        .json(&adapter.adapter().encode_request(&request))
                        .send()
                        .await
                    {
                        Ok(response) => {
                            if !response.status().is_success() {
                                let error_text = response
                                    .text()
                                    .await
                                    .unwrap_or_else(|_| "<no body>".to_string());
                                send_stream_error(&error_text, &tx_clone, stream_id);
                                return;
                            }

                            let mut stream = response.bytes_stream();
                            let mut framer = SimpleSseFramer::new();
                            let mut decoder = adapter.stream_decoder();

                            while let Some(chunk) = stream.next().await {
                                if cancel_token.is_cancelled() {
                                    return;
                                }

                                let chunk_bytes = match chunk {
                                    Ok(bytes) => bytes,
                                    Err(error) => {
                                        send_stream_error(&error.to_string(), &tx_clone, stream_id);
                                        return;
                                    }
                                };
                                for frame in framer.push(&chunk_bytes) {
                                    if route_sse_frame(frame, &mut decoder, &tx_clone, stream_id) {
                                        return;
                                    }
                                }
                            }

                            for frame in framer.finish() {
                                if route_sse_frame(frame, &mut decoder, &tx_clone, stream_id) {
                                    return;
                                }
                            }

                            route_normalized_event(decoder.finish(), &tx_clone, stream_id);
                        }
                        Err(e) => {
                            send_stream_error(&e.to_string(), &tx_clone, stream_id);
                        }
                    }
                } => {}
                _ = cancel_token.cancelled() => {}
            }
        });
    }

    #[cfg(test)]
    pub fn send_for_test(&self, message: StreamMessage, stream_id: u64) {
        let _ = self.tx.send((message, stream_id));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio_util::sync::CancellationToken;

    #[test]
    fn multiline_sse_payload_is_decoded_once_after_its_blank_line() {
        let (service, mut rx) = ChatStreamService::new();
        let mut framer = SimpleSseFramer::new();
        let mut decoder = AdapterKind::AnthropicMessages.stream_decoder();
        for chunk in [
            &b"event: content_block_delta\r\ndata: {\"type\":\"content_block_delta\",\r"[..],
            &b"\n: keepalive\r\ndata: \"index\":0,\r\ndata: \"delta\":{\"type\":\"text_delta\",\"text\":\"Hello\"}}\r\n"[..],
        ] {
            assert!(framer.push(chunk).is_empty());
        }
        let frames = framer.push(b"\r\n");
        assert_eq!(frames.len(), 1);
        for frame in frames {
            assert!(!route_sse_frame(frame, &mut decoder, &service.tx, 1));
        }
        assert!(
            matches!(rx.try_recv().unwrap(), (StreamMessage::Chunk(text), 1) if text == "Hello")
        );
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn malformed_openai_tool_arguments_fail_the_stream() {
        let (service, mut rx) = ChatStreamService::new();
        let mut decoder = AdapterKind::OpenaiChatCompletions.stream_decoder();
        assert!(process_sse_payload(
            r#"{"choices":[{"delta":{"tool_calls":[{"id":"a","function":{"name":"lookup","arguments":{"q":"value"}}}]}}]}"#,
            &mut decoder,
            &service.tx,
            1
        ));
        assert!(matches!(rx.try_recv().unwrap().0, StreamMessage::Error(_)));
        assert!(matches!(rx.try_recv().unwrap().0, StreamMessage::End));
    }

    #[test]
    fn streamed_error_keeps_tool_parameter_for_no_tools_retry() {
        use crate::core::app::{
            apply_actions, AppActionContext, AppActionEnvelope, AppCommand, StreamingAction,
        };
        let (service, mut rx) = ChatStreamService::new();
        let mut decoder = AdapterKind::OpenaiChatCompletions.stream_decoder();
        assert!(process_sse_payload(
            r#"{"error":{"message":"Unsupported parameter","param":"tools"}}"#,
            &mut decoder,
            &service.tx,
            0
        ));
        let (StreamMessage::Error(message), stream_id) = rx.try_recv().unwrap() else {
            panic!("expected provider error");
        };
        let mut app = crate::utils::test_utils::create_test_app();
        app.build_stream_params(Vec::new(), CancellationToken::new(), stream_id);
        app.session.mcp_tools_enabled = true;
        let commands = apply_actions(
            &mut app,
            [AppActionEnvelope {
                action: StreamingAction::StreamErrored { message, stream_id }.into(),
                context: AppActionContext {
                    term_width: 80,
                    term_height: 24,
                },
            }],
        );
        assert!(app.session.mcp_tools_unsupported);
        assert!(
            matches!(commands.as_slice(), [AppCommand::SpawnStream(params)] if params.tools.is_none())
        );
    }

    #[test]
    fn openai_stream_surfaces_unrecognized_json_payloads() {
        let (service, mut rx) = ChatStreamService::new();
        let mut decoder = AdapterKind::OpenaiChatCompletions.stream_decoder();
        assert!(process_sse_payload(
            r#"{"detail":"upstream unavailable"}"#,
            &mut decoder,
            &service.tx,
            1
        ));
        assert!(
            matches!(rx.try_recv().unwrap().0, StreamMessage::Error(text)
            if text.contains("\"detail\": \"upstream unavailable\""))
        );
        assert!(matches!(rx.try_recv().unwrap().0, StreamMessage::End));
    }

    #[test]
    fn openai_stream_keeps_the_first_choice_across_frames() {
        let (service, mut rx) = ChatStreamService::new();
        let mut decoder = AdapterKind::OpenaiChatCompletions.stream_decoder();
        for line in [
            r#"{"choices":[{"index":1,"delta":{"content":"first","tool_calls":[{"index":0,"id":"selected"}]}},{"index":0,"delta":{"content":"other","tool_calls":[{"index":0,"id":"ignored"}]}}]}"#,
            r#"{"choices":[{"index":0,"delta":{"content":"other"}},{"index":1,"delta":{"content":" second"}}]}"#,
            r#"{"choices":[{"index":0,"delta":{"content":"other"}}]}"#,
            r#"{"choices":[],"usage":{"total_tokens":12}}"#,
            "[DONE]",
        ] {
            process_sse_payload(line, &mut decoder, &service.tx, 1);
        }
        let messages: Vec<_> =
            std::iter::from_fn(|| rx.try_recv().ok().map(|(message, _)| message)).collect();
        assert!(
            matches!(
                messages.as_slice(),
                [StreamMessage::Chunk(first), StreamMessage::ToolCallDelta(call), StreamMessage::Chunk(second), StreamMessage::Usage(usage), StreamMessage::End]
                    if first == "first" && call.id.as_deref() == Some("selected") && second == " second" && usage.total_tokens == Some(12)
            ),
            "{messages:?}"
        );
    }

    #[test]
    fn openai_stream_surfaces_gateway_error_messages() {
        for line in [
            r#"{"message":"gateway unavailable","code":"upstream"}"#,
            r#"{"error":"gateway unavailable","code":"upstream"}"#,
        ] {
            let (service, mut rx) = ChatStreamService::new();
            let mut decoder = AdapterKind::OpenaiChatCompletions.stream_decoder();
            assert!(process_sse_payload(line, &mut decoder, &service.tx, 1));
            assert!(
                matches!(rx.try_recv().unwrap().0, StreamMessage::Error(text)
                if text.starts_with("API Error: gateway unavailable\n") && text.contains("upstream"))
            );
            assert!(matches!(rx.try_recv().unwrap().0, StreamMessage::End));
            assert!(rx.try_recv().is_err());
        }
    }

    #[tokio::test]
    async fn anthropic_sampling_uses_native_messages() {
        use crate::utils::test_utils::mock_json_http;
        let (base_url, server) = mock_json_http("application/json", r#"{
            "content":[{"type":"thinking","thinking":"private"},{"type":"text","text":"Hello"},{"type":"text","text":" world"}],
            "stop_reason":"stop_sequence"
        }"#).await;
        let completion = request_chat_completion(
            &reqwest::Client::new(),
            &base_url,
            "test-key",
            "anthropic",
            AdapterKind::AnthropicMessages,
            ChatRequest {
                model: "sampling-model".into(),
                messages: vec![ChatMessage {
                    anthropic_replay: None,
                    tool_result_is_error: false,
                    role: "user".into(),
                    content: "Hi".into(),
                    name: None,
                    tool_call_id: None,
                    tool_calls: None,
                }],
                stream: false,
                tools: None,
                max_tokens: Some(64),
                temperature: Some(0.5),
                stop: Some(vec!["END".into()]),
            },
        )
        .await;
        let (head, body) = server.await.unwrap();
        assert!(head.starts_with("POST /v1/messages HTTP/1.1"), "{head}");
        assert!(head.contains("x-api-key: test-key"), "{head}");
        assert_eq!(body["stream"], false);
        assert_eq!(
            body["messages"][0]["content"],
            serde_json::json!([{"type":"text","text":"Hi"}])
        );
        assert_eq!(body["max_tokens"], 64);
        assert_eq!(body["temperature"], 0.5);
        assert_eq!(body["stop_sequences"], serde_json::json!(["END"]));
        let completion = completion.unwrap();
        assert_eq!(completion.content, "Hello world");
        assert_eq!(
            crate::core::mcp_sampling::map_finish_reason(completion.finish_reason).as_deref(),
            Some("stopSequence")
        );
    }

    #[test]
    fn simple_sse_framer_handles_crlf_and_blank_lines() {
        let mut framer = SimpleSseFramer::new();
        let frames = framer.push(b"data: hello\r\nid:1\r\n\r\n");
        assert_eq!(frames, vec![SseFrame::Data("hello".to_string())]);

        let trailing = framer.finish();
        assert!(trailing.is_empty());
    }

    #[test]
    fn simple_sse_framer_reports_unterminated_events_at_eof() {
        let (service, mut rx) = ChatStreamService::new();
        let mut decoder = AdapterKind::OpenaiChatCompletions.stream_decoder();
        for unfinished in [&b"data: [DONE]"[..], &b"data: [DONE]\n"[..]] {
            let mut framer = SimpleSseFramer::new();
            assert!(framer.push(unfinished).is_empty());
            let frames = framer.finish();
            assert_eq!(frames, vec![SseFrame::InterruptedEvent]);
            for frame in frames {
                assert!(route_sse_frame(frame, &mut decoder, &service.tx, 1));
            }
            assert!(matches!(rx.try_recv().unwrap().0, StreamMessage::Error(_)));
            assert!(matches!(rx.try_recv().unwrap().0, StreamMessage::End));
            assert!(rx.try_recv().is_err());
        }
    }

    #[test]
    fn simple_sse_framer_discards_the_whole_corrupt_event() {
        let mut framer = SimpleSseFramer::new();
        let frames = framer.push(b"data: incomplete\ndata: \xff\n\ndata: next\n\n");
        assert!(
            matches!(frames.as_slice(), [SseFrame::AppMessage { .. }, SseFrame::Data(data)] if data == "next")
        );
    }

    #[test]
    fn simple_sse_framer_reports_invalid_utf8() {
        let mut framer = SimpleSseFramer::new();
        let mut bytes = b"data:".to_vec();
        bytes.extend_from_slice(&[0xF0, 0x28, 0x8C, 0x28]);
        bytes.extend_from_slice(b"\n");

        let frames = framer.push(&bytes);
        match frames.as_slice() {
            [SseFrame::AppMessage { kind, content }] => {
                assert_eq!(*kind, AppMessageKind::Warning);
                assert!(content.contains("Received invalid UTF-8 in response stream"));
                assert!(content.contains("Bytes were ignored."));
                assert!(content.contains("Additional invalid UTF-8 warnings will be suppressed."));
            }
            other => panic!("unexpected frames: {other:?}"),
        }

        assert!(framer.finish().is_empty());
    }

    #[test]
    fn simple_sse_framer_suppresses_repeated_invalid_utf8() {
        let mut framer = SimpleSseFramer::new();

        let mut bytes = b"data:".to_vec();
        bytes.extend_from_slice(&[0xF0, 0x28, 0x8C, 0x28]);
        bytes.extend_from_slice(b"\n");
        assert_eq!(framer.push(&bytes).len(), 1);

        let mut second_bytes = b"data:".to_vec();
        second_bytes.extend_from_slice(&[0xF0, 0x28, 0x8C, 0x28]);
        second_bytes.extend_from_slice(b"\n");
        assert!(framer.push(&second_bytes).is_empty());

        assert!(framer.finish().is_empty());
    }

    #[test]
    fn simple_sse_framer_accepts_bare_cr_and_preserves_data_spacing() {
        let mut framer = SimpleSseFramer::new();
        let frames = framer.push(b"\xef\xbb\xbfdata:hello\rdata\rdata:  world \r\r");
        assert_eq!(frames, vec![SseFrame::Data("hello\n\n world ".into())]);
    }

    #[test]
    fn process_sse_payload_routes_stream_errors() {
        let (service, mut rx) = ChatStreamService::new();
        let error_line = r#"{"error":{"message":"internal server error"}}"#;
        let stream_id = 99;
        let mut decoder = AdapterKind::OpenaiChatCompletions.stream_decoder();

        assert!(process_sse_payload(
            error_line,
            &mut decoder,
            &service.tx,
            stream_id
        ));

        let (message, received_id) = rx.try_recv().expect("expected error message");
        assert_eq!(received_id, stream_id);
        match message {
            StreamMessage::Error(text) => {
                let expected = r#"API Error: internal server error
```json
{
  "error": {
    "message": "internal server error"
  }
}
```"#;
                assert_eq!(text, expected);
            }
            other => panic!("expected error message, got {:?}", other),
        }

        let (message, received_id) = rx.try_recv().expect("expected end message");
        assert_eq!(received_id, stream_id);
        assert!(matches!(message, StreamMessage::End));

        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn format_api_error_prettifies_json_with_summary() {
        let raw = r#"{"error":{"message":"model overloaded","type":"invalid_request_error"}}"#;
        let formatted = format_api_error(raw);

        let expected = r#"API Error: model overloaded
```json
{
  "error": {
    "message": "model overloaded",
    "type": "invalid_request_error"
  }
}
```"#;
        assert_eq!(formatted, expected);
    }

    #[test]
    fn format_api_error_handles_json_without_summary() {
        let raw = r#"{"status":"failed"}"#;
        let formatted = format_api_error(raw);

        let expected = r#"API Error:
```json
{
  "status": "failed"
}
```"#;
        assert_eq!(formatted, expected);
    }

    #[test]
    fn format_api_error_handles_xml_and_plaintext() {
        let xml = "<error>bad</error>";
        let plain = "api failure";

        let formatted_xml = format_api_error(xml);
        let formatted_plain = format_api_error(plain);

        assert_eq!(formatted_xml, "API Error:\n```xml\n<error>bad</error>\n```");
        assert_eq!(formatted_plain, "API Error:\n```\napi failure\n```");
    }
}

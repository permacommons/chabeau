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
use crate::api::neutral::{ChatCompletionResult, Effort, FinishReason, Replay, StreamEvent, Usage};
use crate::api::{ChatMessage, ChatRequest, Tool, ToolCallDelta};
use crate::core::image::ImageAttachment;
use crate::core::input_support::{drop_unsupported_attachments, needs_media_as_files, ModelTarget};
use crate::core::output_limit::fill_required_limit;
use crate::utils::text::collapse_whitespace;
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

    /// The model started to reason. Ends with the next text, image or tool call.
    Thinking,

    /// A tool call delta received from the streaming API response.
    ToolCallDelta(ToolCallDelta),

    /// Token accounting reported by the provider.
    Usage(Usage),

    /// Original assistant content needed by Anthropic tool continuations.
    Replay(Replay),

    /// Something about the request that the user should know, although it was sent.
    Notice(String),

    /// The response is incomplete. Followed by [`StreamMessage::End`].
    Incomplete(FinishReason),

    /// An error occurred during streaming (e.g., API error, network failure).
    Error(String),

    /// The stream has ended (received `[DONE]` signal from API).
    End,
}

/// Request a non-streaming completion. Anthropic authentication uses the shared
/// same-origin client. Bearer authentication uses the supplied client.
pub async fn request_chat_completion(
    client: &reqwest::Client,
    base_url: &str,
    api_key: &str,
    auth_mode: &str,
    adapter: AdapterKind,
    mut request: ChatRequest,
) -> Result<ChatCompletionResult, String> {
    fill_required_limit(client, base_url, api_key, auth_mode, adapter, &mut request).await;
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
        .json(&adapter.encode_request(&request))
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

fn route_normalized_event(
    event: StreamEvent,
    tx: &mpsc::UnboundedSender<(StreamMessage, u64)>,
    stream_id: u64,
) -> bool {
    let message = match event {
        StreamEvent::TextDelta(text) => Some(StreamMessage::Chunk(text)),
        StreamEvent::Image(image) => Some(StreamMessage::Image(image)),
        StreamEvent::ToolCallDelta(delta) => Some(StreamMessage::ToolCallDelta(delta)),
        StreamEvent::Usage(usage) => Some(StreamMessage::Usage(usage)),
        StreamEvent::Replay(replay) => Some(StreamMessage::Replay(replay)),
        StreamEvent::Failed(error) => {
            send_stream_error(
                error.raw_payload.as_deref().unwrap_or(&error.message),
                tx,
                stream_id,
            );
            return true;
        }
        StreamEvent::Completed { finish_reason } => {
            if let Some(reason) =
                finish_reason.filter(|reason| reason.incomplete_notice().is_some())
            {
                let _ = tx.send((StreamMessage::Incomplete(reason), stream_id));
            }
            Some(StreamMessage::End)
        }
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
    decoder.decode_event(payload).into_iter().any(|event| {
        if decoder.starts_reasoning(&event) {
            let _ = tx.send((StreamMessage::Thinking, stream_id));
        }
        route_normalized_event(event, tx, stream_id)
    })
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
        SseFrame::InvalidUtf8 => {
            send_stream_error(
                "The response was cut short because the provider sent invalid data (not UTF-8).",
                tx,
                stream_id,
            );
            true
        }
    }
}

/// Frames parsed from Server-Sent Events stream.
#[derive(Debug, PartialEq, Eq, Clone)]
pub enum SseFrame {
    /// The joined data fields of a complete SSE event.
    Data(String),

    /// The transport closed with event data still pending.
    InterruptedEvent,

    /// A line was not valid UTF-8, so the rest of the stream can't be trusted.
    InvalidUtf8,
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
    saw_first_line: bool,
    skip_lf: bool,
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
                frames.push(SseFrame::Data(data));
            }
            return;
        }

        let Ok(line) = std::str::from_utf8(bytes) else {
            self.data = None;
            frames.push(SseFrame::InvalidUtf8);
            return;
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
    let value = crate::api::adapters::error_object(value);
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

    summary.map(|text| collapse_whitespace(&text))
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

fn host_is(base_url: &str, expected: &str) -> bool {
    reqwest::Url::parse(base_url).is_ok_and(|url| url.host_str() == Some(expected))
}

/// Whether the provider only caches prompts on request. Others do it on their
/// own or not at all, and may reject the field.
fn needs_cache_request(adapter: AdapterKind, base_url: &str, model: &str) -> bool {
    match adapter {
        AdapterKind::AnthropicMessages => true,
        AdapterKind::OpenaiChatCompletions | AdapterKind::OpenaiResponses => {
            host_is(base_url, "openrouter.ai")
                && model.trim_start_matches('~').starts_with("anthropic/")
        }
    }
}

/// Whether the provider only reports the usage of a stream on request. Others
/// may reject the field.
fn needs_usage_request(base_url: &str) -> bool {
    ["api.openai.com", "api.venice.ai"]
        .iter()
        .any(|host| host_is(base_url, host))
}

/// Leaves out reasoning that the provider may not accept. The other forms are
/// only used by providers that take them back.
fn drop_unsupported_replay(base_url: &str, messages: &mut [ChatMessage]) {
    if ["openrouter.ai", "api.cerebras.ai"]
        .iter()
        .any(|host| host_is(base_url, host))
    {
        return;
    }
    for message in messages {
        if matches!(message.replay, Some(Replay::ReasoningText(_))) {
            message.replay = None;
        }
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
    pub tools: Vec<Tool>,

    /// Output limit from the configuration, if any.
    pub max_tokens: Option<i64>,

    /// How much the model should reason. `None` leaves it to the provider.
    pub effort: Option<Effort>,

    /// Whether later requests are likely to repeat this one's messages.
    pub reuse_prompt: bool,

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
    ///         ChatMessage::user("Hello!"),
    ///     ],
    ///     tools: Vec::new(),
    ///     max_tokens: None,
    ///     effort: None,
    ///     reuse_prompt: true,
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
    ///         StreamMessage::Thinking => {}
    ///         StreamMessage::Usage(_) | StreamMessage::Replay(_) => {}
    ///         StreamMessage::Notice(_notice) => {}
    ///         StreamMessage::Incomplete(_reason) => {}
    ///         StreamMessage::End => break,
    ///         StreamMessage::Error(err) => eprintln!("Error: {}", err),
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
                mut api_messages,
                tools,
                max_tokens,
                effort,
                reuse_prompt,
                cancel_token,
                stream_id,
            } = params;

            drop_unsupported_replay(&base_url, &mut api_messages);
            let mut request = ChatRequest {
                cache_prompt: reuse_prompt && needs_cache_request(adapter, &base_url, &model),
                include_usage: needs_usage_request(&base_url),
                media_as_files: needs_media_as_files(&base_url),
                model,
                messages: api_messages,
                stream: true,
                tools,
                max_tokens,
                effort,
                temperature: None,
                stop: None,
            };

            tokio::select! {
                _ = async {
                    let target = ModelTarget {
                        client: client.clone(),
                        base_url: base_url.clone(),
                        api_key: api_key.clone(),
                        auth_mode: auth_mode.clone(),
                        adapter,
                        model: request.model.clone(),
                    };
                    let dropped = drop_unsupported_attachments(&target, &mut request.messages);
                    if let Some(notice) = dropped.await {
                        let _ = tx_clone.send((StreamMessage::Notice(notice), stream_id));
                    }
                    fill_required_limit(
                        &client,
                        &base_url,
                        &api_key,
                        &auth_mode,
                        adapter,
                        &mut request,
                    )
                    .await;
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

                            for event in decoder.finish() {
                                route_normalized_event(event, &tx_clone, stream_id);
                            }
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
    fn incomplete_responses_are_reported_before_the_end() {
        for (kind, payloads, expected) in [
            (
                AdapterKind::OpenaiChatCompletions,
                [
                    r#"{"choices":[{"delta":{},"finish_reason":"length"}]}"#,
                    "[DONE]",
                ],
                Some(FinishReason::Length),
            ),
            (
                AdapterKind::OpenaiChatCompletions,
                [
                    r#"{"choices":[{"delta":{},"finish_reason":"stop"}]}"#,
                    "[DONE]",
                ],
                None,
            ),
            (
                AdapterKind::AnthropicMessages,
                [
                    r#"{"type":"message_delta","delta":{"stop_reason":"refusal"}}"#,
                    r#"{"type":"message_stop"}"#,
                ],
                Some(FinishReason::ContentFilter),
            ),
        ] {
            let (service, mut rx) = ChatStreamService::new();
            let mut decoder = kind.stream_decoder();
            for payload in payloads {
                process_sse_payload(payload, &mut decoder, &service.tx, 1);
            }
            if let Some(expected) = expected {
                assert!(
                    matches!(rx.try_recv().unwrap().0, StreamMessage::Incomplete(reason) if reason == expected)
                );
            }
            assert!(matches!(rx.try_recv().unwrap().0, StreamMessage::End));
            assert!(rx.try_recv().is_err());
        }
    }

    #[test]
    fn finish_reason_survives_a_stream_without_done() {
        let mut decoder = AdapterKind::OpenaiChatCompletions.stream_decoder();
        decoder.decode_event(r#"{"choices":[{"delta":{},"finish_reason":"length"}]}"#);
        assert_eq!(
            decoder.finish(),
            [StreamEvent::Completed {
                finish_reason: Some(FinishReason::Length)
            }]
        );
    }

    #[test]
    fn thinking_is_announced_once_per_stretch() {
        let openai = |delta: serde_json::Value| {
            serde_json::json!({"choices":[{"index":0,"delta":delta}]}).to_string()
        };
        let thinking =
            serde_json::json!({"type":"thinking","thinking":[{"type":"text","text":"a"}]});
        let text = serde_json::json!({"type":"text","text":"Hi"});
        let anthropic = |event: &str| event.to_string();
        for (kind, payloads) in [
            (
                AdapterKind::OpenaiChatCompletions,
                vec![
                    openai(serde_json::json!({"role":"assistant","content":"","reasoning":"a"})),
                    openai(serde_json::json!({"content":"","reasoning":"b"})),
                    openai(serde_json::json!({"content":"Hi","reasoning":""})),
                ],
            ),
            (
                AdapterKind::OpenaiChatCompletions,
                vec![
                    openai(serde_json::json!({"reasoning_content":"a"})),
                    openai(serde_json::json!({"content":"Hi","reasoning_content":null})),
                ],
            ),
            (
                AdapterKind::OpenaiChatCompletions,
                vec![
                    openai(
                        serde_json::json!({"reasoning_details":[{"type":"reasoning.summary","summary":"a"}]}),
                    ),
                    openai(serde_json::json!({"content":"Hi"})),
                    openai(
                        serde_json::json!({"reasoning_details":[{"type":"reasoning.encrypted","data":"x"}]}),
                    ),
                ],
            ),
            (
                AdapterKind::OpenaiChatCompletions,
                vec![
                    openai(serde_json::json!({"content":[thinking]})),
                    openai(serde_json::json!({"content":[thinking, text]})),
                ],
            ),
            (
                AdapterKind::AnthropicMessages,
                vec![
                    anthropic(
                        r#"{"type":"content_block_start","index":0,"content_block":{"type":"thinking","thinking":""}}"#,
                    ),
                    anthropic(
                        r#"{"type":"content_block_delta","index":0,"delta":{"type":"thinking_delta","thinking":""}}"#,
                    ),
                    anthropic(
                        r#"{"type":"content_block_start","index":1,"content_block":{"type":"redacted_thinking","data":"x"}}"#,
                    ),
                    anthropic(
                        r#"{"type":"content_block_delta","index":2,"delta":{"type":"text_delta","text":"Hi"}}"#,
                    ),
                ],
            ),
        ] {
            let mut decoder = kind.stream_decoder();
            let (tx, mut rx) = mpsc::unbounded_channel();
            for payload in &payloads {
                process_sse_payload(payload, &mut decoder, &tx, 1);
            }
            let messages: Vec<_> = std::iter::from_fn(|| rx.try_recv().ok())
                .map(|(message, _)| message)
                .filter(|message| !matches!(message, StreamMessage::Chunk(text) if text.is_empty()))
                .collect();
            assert!(
                matches!(messages.as_slice(), [StreamMessage::Thinking, StreamMessage::Chunk(text)] if text == "Hi"),
                "{payloads:?}: {messages:?}"
            );
        }
    }

    #[test]
    fn plain_reasoning_is_only_returned_where_supported() {
        let details = Replay::ReasoningDetails(Vec::new());
        for (base_url, keeps_text) in [
            ("https://api.cerebras.ai/v1", true),
            ("https://openrouter.ai/api/v1", true),
            ("https://gateway.example/v1", false),
        ] {
            let mut messages =
                [Replay::ReasoningText("why".into()), details.clone()].map(|r| ChatMessage {
                    replay: Some(r),
                    ..ChatMessage::assistant("")
                });
            drop_unsupported_replay(base_url, &mut messages);
            assert_eq!(messages[0].replay.is_some(), keeps_text, "{base_url}");
            assert_eq!(messages[1].replay, Some(details.clone()));
        }
    }

    #[test]
    fn optional_fields_are_only_sent_where_needed() {
        let openai = AdapterKind::OpenaiChatCompletions;
        let openrouter = "https://openrouter.ai/api/v1";
        assert!(needs_cache_request(
            AdapterKind::AnthropicMessages,
            "https://gateway.example/v1",
            "model"
        ));
        assert!(needs_cache_request(
            openai,
            openrouter,
            "anthropic/claude-opus-5.6"
        ));
        assert!(needs_cache_request(
            openai,
            openrouter,
            "~anthropic/claude-sonnet-latest"
        ));
        assert!(needs_cache_request(
            AdapterKind::OpenaiResponses,
            openrouter,
            "anthropic/claude-opus-5.6"
        ));
        assert!(!needs_cache_request(openai, openrouter, "openai/gpt-oss"));
        assert!(!needs_cache_request(
            openai,
            "https://gateway.example/v1",
            "anthropic/claude"
        ));
        assert!(needs_usage_request("https://api.openai.com/v1"));
        assert!(!needs_usage_request("https://api.mistral.ai/v1"));
    }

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
        use crate::app::{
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
            matches!(commands.as_slice(), [AppCommand::SpawnStream(params)] if params.tools.is_empty())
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
            r#"[{"error":{"message":"gateway unavailable","status":"upstream"}}]"#,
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
                messages: vec![ChatMessage::user("Hi")],
                stream: false,
                tools: Vec::new(),
                max_tokens: Some(64),
                temperature: Some(0.5),
                stop: Some(vec!["END".into()]),
                cache_prompt: false,
                include_usage: false,
                media_as_files: false,
                effort: None,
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
        assert!(body.get("temperature").is_none());
        assert!(body["messages"][0]["content"][0]
            .get("cache_control")
            .is_none());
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
    fn invalid_utf8_ends_the_stream_with_an_error() {
        let (service, mut rx) = ChatStreamService::new();
        let mut decoder = AdapterKind::OpenaiChatCompletions.stream_decoder();
        let mut framer = SimpleSseFramer::new();
        let text = |text: &str| {
            format!(
                "data: {{\"choices\":[{{\"index\":0,\"delta\":{{\"content\":\"{text}\"}}}}]}}\n\n"
            )
        };
        let mut bytes = text("before").into_bytes();
        bytes.extend_from_slice(b"data:\xF0\x28\x8C\x28\n\n");
        bytes.extend_from_slice(text("after").as_bytes());

        let ended = framer
            .push(&bytes)
            .into_iter()
            .any(|frame| route_sse_frame(frame, &mut decoder, &service.tx, 7));

        assert!(ended);
        assert!(matches!(rx.try_recv(), Ok((StreamMessage::Chunk(text), 7)) if text == "before"));
        assert!(
            matches!(rx.try_recv(), Ok((StreamMessage::Error(error), 7)) if error.contains("cut short"))
        );
        assert!(matches!(rx.try_recv(), Ok((StreamMessage::End, 7))));
        assert!(rx.try_recv().is_err());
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

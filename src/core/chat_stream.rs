//! SSE streaming pipeline for chat completions.
//!
//! This module provides [`ChatStreamService`], which handles outgoing API
//! requests and processes Server-Sent Events (SSE) streams. Each stream runs
//! in a Tokio task, posts [`StreamMessage`] frames into an unbounded channel,
//! normalizes malformed input, and reports API errors with helpful summaries.
//!
//! Requests that fail for a temporary reason are sent again, unless part of the
//! reply has arrived.
//!
//! Cancellation tokens allow user interrupts to stop streaming promptly.
//!
//! See also: [`spawn_stream`](ChatStreamService::spawn_stream), [`StreamParams`]

use std::collections::HashSet;
use std::sync::{LazyLock, Mutex, PoisonError};

use futures_util::StreamExt;
use memchr::memchr2;
use tokio::sync::mpsc;

use crate::api::adapters::{error_object, provider_error, AdapterKind, StreamDecoder};
use crate::api::neutral::{ChatCompletionResult, Effort, FinishReason, Replay, StreamEvent, Usage};
use crate::api::{ChatMessage, ChatRequest, Tool, ToolCallDelta};
use crate::core::image::ImageAttachment;
use crate::core::input_support::{drop_unsupported_attachments, needs_media_as_files, ModelTarget};
use crate::core::output_limit::fill_required_limit;
use crate::core::retry::Failure;
use crate::core::thinking_text::{needs_thinking_request, remember_refusal, sends_thought_tags};
use crate::core::usage::{RequestUsage, UsageLog};
use crate::utils::text::collapse_whitespace;
use crate::utils::url::{construct_api_url, host_is};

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

    /// Reasoning, or a summary of it. Many models don't send any.
    ThinkingText(String),

    /// A tool call delta received from the streaming API response.
    ToolCallDelta(ToolCallDelta),

    /// Token accounting reported by the provider.
    Usage(Usage),

    /// Original assistant content needed by Anthropic tool continuations.
    Replay(Replay),

    /// Something about the request that the user should know, although it was sent.
    Notice(String),

    /// A failed request will be sent again after a pause. `None` ends the pause.
    Retrying(Option<String>),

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
    mut usage: RequestUsage,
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

    usage.accept();
    let body = response.text().await.map_err(|err| err.to_string())?;
    let value: serde_json::Value = serde_json::from_str(&body).unwrap_or_default();
    usage.update(adapter.decode_usage(&value["usage"]));
    usage.finish();
    adapter.decode_completion(&body)
}

/// Passes on the messages of one attempt to get a response.
struct StreamOutput<'a> {
    tx: &'a mpsc::UnboundedSender<(StreamMessage, u64)>,
    stream_id: u64,
    /// Whether part of the reply was passed on, which another attempt would repeat.
    started: bool,
    /// Why the request should be sent again, if it should.
    failure: Option<Failure>,
    /// Whether an error was passed on.
    failed: bool,
    /// Whether the request asked for thinking, which can be left out.
    asked_for_thinking: bool,
    /// Whether the request asked for usage, which the provider may not know.
    asked_for_usage: bool,
    /// Sent with the first message, unless the attempt fails.
    notice: Option<String>,
    usage: RequestUsage,
}

impl<'a> StreamOutput<'a> {
    fn new(tx: &'a mpsc::UnboundedSender<(StreamMessage, u64)>, stream_id: u64) -> Self {
        Self {
            tx,
            stream_id,
            started: false,
            failure: None,
            failed: false,
            asked_for_thinking: false,
            asked_for_usage: false,
            notice: None,
            usage: RequestUsage::default(),
        }
    }

    fn send(&mut self, message: StreamMessage) {
        if let Some(notice) = self.notice.take() {
            self.send(StreamMessage::Notice(notice));
        }
        self.started |= match &message {
            StreamMessage::Chunk(text) => !text.is_empty(),
            StreamMessage::Image(_) | StreamMessage::ToolCallDelta(_) => true,
            _ => false,
        };
        let _ = self.tx.send((message, self.stream_id));
    }

    fn fail(&mut self, failure: Failure) {
        let can_retry = failure.is_temporary()
            || (self.asked_for_thinking && failure.refuses_thinking)
            || (self.asked_for_usage && failure.is_rejection);
        if can_retry && !self.started {
            self.failure = Some(failure);
        } else {
            self.send_error(&failure.error);
        }
    }

    fn send_error(&mut self, error: &str) {
        self.notice = None;
        self.failed = true;
        self.send(StreamMessage::Error(format_api_error(error)));
        self.send(StreamMessage::End);
    }
}

/// Returns whether the event ends the stream.
fn route_normalized_event(event: StreamEvent, output: &mut StreamOutput<'_>) -> bool {
    let message = match event {
        StreamEvent::TextDelta(text) => StreamMessage::Chunk(text),
        StreamEvent::Image(image) => StreamMessage::Image(image),
        StreamEvent::ToolCallDelta(delta) => StreamMessage::ToolCallDelta(delta),
        StreamEvent::Usage(usage) => {
            output.usage.update(usage.clone());
            StreamMessage::Usage(usage)
        }
        StreamEvent::Replay(replay) => StreamMessage::Replay(replay),
        StreamEvent::Failed(error) => {
            output.fail(Failure::from_provider_error(error));
            return true;
        }
        StreamEvent::Completed { finish_reason } => {
            output.usage.finish();
            if let Some(reason) =
                finish_reason.filter(|reason| reason.incomplete_notice().is_some())
            {
                output.send(StreamMessage::Incomplete(reason));
            }
            output.send(StreamMessage::End);
            return true;
        }
        StreamEvent::ReasoningDelta(text) if !text.is_empty() => StreamMessage::ThinkingText(text),
        StreamEvent::ReasoningDelta(_) | StreamEvent::Status { .. } => return false,
    };
    output.send(message);
    false
}

fn process_sse_payload(
    payload: &str,
    decoder: &mut StreamDecoder,
    output: &mut StreamOutput<'_>,
) -> bool {
    decoder.decode_event(payload).into_iter().any(|event| {
        if decoder.starts_reasoning(&event) {
            output.send(StreamMessage::Thinking);
        }
        route_normalized_event(event, output)
    })
}

fn route_sse_frame(
    frame: SseFrame,
    decoder: &mut StreamDecoder,
    output: &mut StreamOutput<'_>,
) -> bool {
    match frame {
        SseFrame::Data(payload) => process_sse_payload(&payload, decoder, output),
        SseFrame::InterruptedEvent => {
            output.fail(Failure::interrupted(
                "Response stream ended in the middle of an SSE event.",
            ));
            true
        }
        SseFrame::InvalidUtf8 => {
            output.fail(Failure::permanent(
                "The response was cut short because the provider sent invalid data (not UTF-8).",
            ));
            true
        }
    }
}

/// Sends a request and passes on the response. Problems are left in `output`.
async fn stream_response(
    request: reqwest::RequestBuilder,
    mut decoder: StreamDecoder,
    output: &mut StreamOutput<'_>,
) {
    let response = match request.send().await {
        Ok(response) => response,
        Err(error) => return output.fail(Failure::from_send_error(&error)),
    };
    let status = response.status();
    if !status.is_success() {
        let headers = response.headers().clone();
        let body = response
            .text()
            .await
            .unwrap_or_else(|_| "<no body>".to_string());
        return output.fail(Failure::from_response(status.as_u16(), &headers, body));
    }

    output.usage.accept();
    let mut stream = response.bytes_stream();
    let mut framer = SimpleSseFramer::new();
    while let Some(chunk) = stream.next().await {
        let bytes = match chunk {
            Ok(bytes) => bytes,
            Err(error) => return output.fail(Failure::interrupted(error)),
        };
        for frame in framer.push(&bytes) {
            if route_sse_frame(frame, &mut decoder, output) {
                return;
            }
        }
    }
    for frame in framer.finish() {
        if route_sse_frame(frame, &mut decoder, output) {
            return;
        }
    }
    for event in decoder.finish() {
        match event {
            StreamEvent::Failed(error) => output.fail(Failure::interrupted(error.message)),
            event => {
                route_normalized_event(event, output);
            }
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

fn thinking_refusal_notice(error: &str) -> String {
    let value = serde_json::from_str(error).unwrap_or_default();
    let reason = provider_error(error_object(&value), error).message;
    format!("The provider won't show this model's thinking: {reason}")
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

/// Base URLs of providers that rejected requests for the usage of a stream.
static REJECTED_USAGE: LazyLock<Mutex<HashSet<String>>> = LazyLock::new(Default::default);

/// Whether to ask for the usage of a stream. Most providers only report it on
/// request, but some don't know the field. OpenRouter and Mistral always report it.
fn needs_usage_request(adapter: AdapterKind, base_url: &str) -> bool {
    adapter == AdapterKind::OpenaiChatCompletions
        && !host_is(base_url, "openrouter.ai")
        && !host_is(base_url, "api.mistral.ai")
        && !REJECTED_USAGE
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .contains(base_url)
}

fn reject_usage_requests(base_url: &str) {
    REJECTED_USAGE
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .insert(base_url.to_owned());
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

    /// Whether to ask for the text of the model's thinking where that is needed.
    pub show_thinking: bool,

    /// Whether later requests are likely to repeat this one's messages.
    pub reuse_prompt: bool,

    /// Where to add what the request used.
    pub usage_log: UsageLog,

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
    ///     show_thinking: false,
    ///     reuse_prompt: true,
    ///     usage_log: Default::default(),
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
    ///         StreamMessage::Thinking | StreamMessage::ThinkingText(_) => {}
    ///         StreamMessage::Usage(_) | StreamMessage::Replay(_) => {}
    ///         StreamMessage::Notice(_notice) => {}
    ///         StreamMessage::Retrying(_status) => {}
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
                provider_name,
                auth_mode,
                adapter,
                model,
                mut api_messages,
                tools,
                max_tokens,
                effort,
                show_thinking,
                reuse_prompt,
                usage_log,
                cancel_token,
                stream_id,
            } = params;

            drop_unsupported_replay(&base_url, &mut api_messages);
            let mut request = ChatRequest {
                cache_prompt: reuse_prompt && needs_cache_request(adapter, &base_url, &model),
                include_usage: needs_usage_request(adapter, &base_url),
                media_as_files: needs_media_as_files(&base_url),
                show_thinking: show_thinking
                    && effort != Some(Effort::Off)
                    && needs_thinking_request(adapter, &base_url, &model),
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
                    let mut body = adapter.adapter().encode_request(&request);
                    let mut retries = 0;
                    let mut refusal = None;
                    let mut usage_was_rejected = false;
                    loop {
                        let mut output = StreamOutput::new(&tx_clone, stream_id);
                        output.asked_for_thinking = request.show_thinking;
                        output.asked_for_usage = request.include_usage;
                        output.notice = refusal.clone();
                        output.usage = usage_log.track(&provider_name, &request.model);
                        let mut decoder = adapter.stream_decoder();
                        if request.show_thinking && sends_thought_tags(&base_url) {
                            decoder.separate_thought_tags();
                        }
                        match crate::utils::auth::provider_request(
                            &client,
                            reqwest::Method::POST,
                            chat_url.clone(),
                            &auth_mode,
                            &api_key,
                        ) {
                            Ok(request) => {
                                stream_response(request.json(&body), decoder, &mut output).await;
                            }
                            Err(error) => output.fail(Failure::permanent(error)),
                        }
                        let Some(failure) = output.failure.take() else {
                            // The notice was sent if the provider accepted the request.
                            if refusal.is_some() && output.notice.is_none() && !output.failed {
                                remember_refusal(&base_url, &request.model);
                            }
                            if usage_was_rejected && !output.failed {
                                reject_usage_requests(&base_url);
                            }
                            return;
                        };
                        if request.show_thinking && failure.refuses_thinking {
                            tracing::warn!(error = %failure.error, "Asking again without thinking");
                            refusal = Some(thinking_refusal_notice(&failure.error));
                            request.show_thinking = false;
                            body = adapter.adapter().encode_request(&request);
                            continue;
                        }
                        if request.include_usage && failure.is_rejection {
                            request.include_usage = false;
                            usage_was_rejected = true;
                            body = adapter.adapter().encode_request(&request);
                            continue;
                        }
                        let Some(retry) = failure.next_retry(retries) else {
                            return output.send_error(&failure.error);
                        };
                        retries += 1;
                        tracing::warn!(error = %failure.error, "{}", retry.status);
                        output.send(StreamMessage::Retrying(Some(retry.status)));
                        tokio::time::sleep(retry.pause).await;
                        output.send(StreamMessage::Retrying(None));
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
                process_sse_payload(
                    payload,
                    &mut decoder,
                    &mut StreamOutput::new(&service.tx, 1),
                );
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
                process_sse_payload(payload, &mut decoder, &mut StreamOutput::new(&tx, 1));
            }
            let messages: Vec<_> = std::iter::from_fn(|| rx.try_recv().ok())
                .map(|(message, _)| message)
                .filter(|message| !matches!(message, StreamMessage::Chunk(text) if text.is_empty()))
                .filter(|message| !matches!(message, StreamMessage::ThinkingText(_)))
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
        assert!(needs_usage_request(
            AdapterKind::OpenaiChatCompletions,
            "https://api.openai.com/v1"
        ));
        assert!(!needs_usage_request(
            AdapterKind::OpenaiChatCompletions,
            "https://api.mistral.ai/v1"
        ));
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
            assert!(!route_sse_frame(
                frame,
                &mut decoder,
                &mut StreamOutput::new(&service.tx, 1)
            ));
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
            &mut StreamOutput::new(&service.tx, 1)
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
            &mut StreamOutput::new(&service.tx, 0)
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
            &mut StreamOutput::new(&service.tx, 1)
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
            process_sse_payload(line, &mut decoder, &mut StreamOutput::new(&service.tx, 1));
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
            assert!(process_sse_payload(
                line,
                &mut decoder,
                &mut StreamOutput::new(&service.tx, 1)
            ));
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
            "stop_reason":"stop_sequence","usage":{"input_tokens":2,"output_tokens":3}
        }"#).await;
        let log = UsageLog::default();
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
                show_thinking: false,
            },
            log.track("p", "sampling-model"),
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
        let models = log.models();
        assert_eq!((models[0].requests, models[0].incomplete), (1, 0));
        assert_eq!(models[0].usage.output_tokens, Some(3));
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
            let mut output = StreamOutput::new(&service.tx, 1);
            output.started = true;
            for frame in frames {
                assert!(route_sse_frame(frame, &mut decoder, &mut output));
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

        let ended = framer.push(&bytes).into_iter().any(|frame| {
            route_sse_frame(frame, &mut decoder, &mut StreamOutput::new(&service.tx, 7))
        });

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
            &mut StreamOutput::new(&service.tx, stream_id)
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

    async fn mock_attempts(
        replies: Vec<String>,
        adapter: AdapterKind,
    ) -> (Vec<StreamMessage>, usize) {
        use crate::utils::test_utils::reply_to_mock_http_get;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base_url = format!("http://{}/v1", listener.local_addr().unwrap());
        let requests = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counter = requests.clone();
        let server = tokio::spawn(async move {
            for reply in replies {
                reply_to_mock_http_get(&listener, &reply).await;
                counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            }
        });
        let mut app = crate::utils::test_utils::create_test_app();
        app.session.base_url = base_url;
        let mut params =
            app.build_stream_params(vec![ChatMessage::user("Hi")], CancellationToken::new(), 1);
        params.adapter = adapter;
        params.show_thinking = true;
        params.max_tokens = Some(64);
        let (service, mut rx) = ChatStreamService::new();
        service.spawn_stream(params);
        let mut messages = Vec::new();
        loop {
            let (message, _) = rx.recv().await.unwrap();
            let ended = matches!(message, StreamMessage::End);
            messages.push(message);
            if ended {
                server.abort();
                return (messages, requests.load(std::sync::atomic::Ordering::SeqCst));
            }
        }
    }

    fn mock_error(status: u16, headers: &str) -> String {
        let body = r#"{"error":{"message":"Busy"}}"#;
        format!(
            "HTTP/1.1 {status} Error\r\nContent-Length: {}\r\n{headers}Connection: close\r\n\r\n{body}",
            body.len()
        )
    }

    fn mock_stream(events: &str) -> String {
        crate::utils::test_utils::mock_http_ok("text/event-stream", events)
    }

    const HELLO: &str =
        "data: {\"choices\":[{\"delta\":{\"content\":\"Hello\"}}]}\n\ndata: [DONE]\n\n";

    #[tokio::test]
    async fn temporary_failures_are_retried() {
        let no_wait = "retry-after: 0\r\n";
        let (messages, requests) = mock_attempts(
            vec![
                mock_error(529, no_wait),
                mock_error(429, no_wait),
                mock_stream(HELLO),
            ],
            AdapterKind::OpenaiChatCompletions,
        )
        .await;
        assert_eq!(requests, 3);
        assert!(
            matches!(&messages[..], [
                StreamMessage::Retrying(Some(first)), StreamMessage::Retrying(None),
                StreamMessage::Retrying(Some(second)), StreamMessage::Retrying(None),
                StreamMessage::Chunk(text), StreamMessage::End,
            ] if first == "Overloaded, retrying in 0 s (1 of 3)"
                && second == "Rate limited, retrying in 0 s (2 of 3)"
                && text == "Hello"),
            "{messages:?}"
        );
    }

    fn mock_refusal(message: &str) -> String {
        let body = serde_json::json!({"error":{"message":message}}).to_string();
        format!(
            "HTTP/1.1 400 Bad Request\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        )
    }

    #[tokio::test]
    async fn refused_thinking_is_left_out() {
        let refusal = "Your organization must be verified to generate reasoning summaries.";
        let reply = "data: {\"type\":\"response.output_text.delta\",\"delta\":\"Hello\"}\n\n";
        let (messages, requests) = mock_attempts(
            vec![mock_refusal(refusal), mock_stream(reply)],
            AdapterKind::OpenaiResponses,
        )
        .await;
        assert_eq!(requests, 2);
        assert!(
            matches!(&messages[..], [
                StreamMessage::Notice(notice), StreamMessage::Chunk(text), ..,
            ] if notice.ends_with(refusal) && text == "Hello"),
            "{messages:?}"
        );
    }

    #[tokio::test]
    async fn other_errors_are_not_blamed_on_thinking() {
        for (replies, expected) in [
            (vec![mock_refusal("Unknown model"); 3], 1),
            (vec![mock_refusal("Invalid reasoning effort"); 3], 2),
        ] {
            let (messages, requests) = mock_attempts(replies, AdapterKind::OpenaiResponses).await;
            assert_eq!(requests, expected);
            assert!(
                matches!(&messages[..], [StreamMessage::Error(_), StreamMessage::End]),
                "{messages:?}"
            );
        }
    }

    #[tokio::test]
    async fn rejected_usage_requests_are_left_out() {
        let (messages, requests) = mock_attempts(
            vec![mock_refusal("Unknown field"), mock_stream(HELLO)],
            AdapterKind::OpenaiChatCompletions,
        )
        .await;
        assert_eq!(requests, 2);
        assert!(
            matches!(&messages[..], [StreamMessage::Chunk(text), StreamMessage::End] if text == "Hello"),
            "{messages:?}"
        );
        let chat = AdapterKind::OpenaiChatCompletions;
        assert!(needs_usage_request(chat, "https://usage.example/v1"));
        reject_usage_requests("https://usage.example/v1");
        assert!(!needs_usage_request(chat, "https://usage.example/v1"));
    }

    #[tokio::test]
    async fn retries_end_with_the_error() {
        for (status, headers, expected) in [
            (503, "retry-after: 0\r\n", 4),
            (503, "retry-after: 3600\r\n", 1),
            (401, "", 1),
        ] {
            let replies = vec![mock_error(status, headers); 5];
            let (messages, requests) =
                mock_attempts(replies, AdapterKind::OpenaiChatCompletions).await;
            assert_eq!(requests, expected, "{status} {headers}");
            let errors: Vec<_> = messages
                .iter()
                .filter(|message| matches!(message, StreamMessage::Error(text) if text.starts_with("API Error: Busy")))
                .collect();
            assert_eq!(errors.len(), 1, "{messages:?}");
        }
    }

    #[tokio::test(start_paused = true)]
    async fn streams_that_break_before_the_reply_are_retried() {
        let start =
            "data: {\"type\":\"message_start\",\"message\":{\"usage\":{\"input_tokens\":3}}}\n\n";
        let overloaded = "data: {\"type\":\"error\",\"error\":{\"type\":\"overloaded_error\",\"message\":\"Busy\"}}\n\n";
        let text = concat!(
            "data: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n",
            "data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"Hello\"}}\n\n",
        );
        let (messages, requests) = mock_attempts(
            vec![
                mock_stream(&format!("{start}{overloaded}")),
                mock_stream(start),
                mock_stream(&format!("{start}{text}{overloaded}")),
            ],
            AdapterKind::AnthropicMessages,
        )
        .await;
        assert_eq!(requests, 3);
        let statuses: Vec<_> = messages
            .iter()
            .filter_map(|message| match message {
                StreamMessage::Retrying(status) => status.as_deref(),
                _ => None,
            })
            .collect();
        assert_eq!(
            statuses,
            [
                "Overloaded, retrying in 2 s (1 of 3)",
                "Connection lost, retrying in 4 s (2 of 3)"
            ]
        );
        // The third attempt had sent text, which a retry would repeat.
        assert!(
            matches!(&messages[messages.len() - 3..],
                [StreamMessage::Chunk(text), StreamMessage::Error(error), StreamMessage::End]
                    if text == "Hello" && error.starts_with("API Error: Busy")),
            "{messages:?}"
        );
    }

    #[tokio::test]
    async fn cancelling_ends_the_pause() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mut app = crate::utils::test_utils::create_test_app();
        app.session.base_url = format!("http://{}/v1", listener.local_addr().unwrap());
        let cancel_token = CancellationToken::new();
        let params =
            app.build_stream_params(vec![ChatMessage::user("Hi")], cancel_token.clone(), 1);
        let (service, mut rx) = ChatStreamService::new();
        service.spawn_stream(params);
        let reply = mock_error(429, "retry-after: 50\r\n");
        crate::utils::test_utils::reply_to_mock_http_get(&listener, &reply).await;
        assert!(matches!(
            rx.recv().await,
            Some((StreamMessage::Retrying(Some(_)), 1))
        ));
        cancel_token.cancel();
        drop(service);
        // The channel closes when the task ends.
        let next = tokio::time::timeout(std::time::Duration::from_secs(5), rx.recv()).await;
        assert!(next.expect("the task goes on").is_none());
    }
}

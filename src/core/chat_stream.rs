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

use futures_util::StreamExt;
use memchr::memchr2;
use tokio::sync::mpsc;

use crate::api::adapters::{error_object, provider_error, AdapterKind, StreamDecoder};
use crate::api::neutral::{ChatCompletionResult, Effort, FinishReason, Replay, StreamEvent, Usage};
use crate::api::{ChatMessage, ChatRequest, ModelInfo, Tool, ToolCallDelta};
use crate::core::config::data::CacheSettings;
use crate::core::image::ImageAttachment;
use crate::core::input_support::drop_unsupported_attachments;
use crate::core::model_info::{self, ModelTarget};
use crate::core::provider_quirks::{
    accepts_reasoning_text, lists_cache_requests, needs_cache_request, needs_media_as_files,
    needs_thinking_request, needs_usage_request, routing_key_field, sends_thought_tags,
};
use crate::core::retry::Failure;
use crate::core::usage::{RequestKind, RequestUsage, UsageLog};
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
/// same-origin client. Bearer authentication uses the client of `target`.
pub(crate) async fn request_chat_completion(
    target: &ModelTarget,
    mut request: ChatRequest,
    mut usage: RequestUsage,
) -> Result<ChatCompletionResult, String> {
    target.fill_required_limit(&mut request).await;
    let adapter = target.adapter.adapter();
    let chat_url = construct_api_url(&target.base_url, adapter.endpoint());
    let http_request = target
        .request(reqwest::Method::POST, chat_url)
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
        let may_be_avoidable = failure.is_temporary() || failure.is_rejection;
        if may_be_avoidable && !self.started {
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

/// Leaves out reasoning that the provider may not accept. The other forms are
/// only used by providers that take them back.
fn drop_unsupported_replay(base_url: &str, messages: &mut [ChatMessage]) {
    if accepts_reasoning_text(base_url) {
        return;
    }
    for message in messages {
        if matches!(message.replay, Some(Replay::ReasoningText(_))) {
            message.replay = None;
        }
    }
}

/// A chat request, which is sent again as long as that may help.
struct StreamRequest {
    tx: mpsc::UnboundedSender<(StreamMessage, u64)>,
    stream_id: u64,
    provider_name: String,
    usage_log: UsageLog,
    target: ModelTarget,
    request: ChatRequest,
    /// Whether the model list tells if the model has to be asked to cache prompts.
    check_caching: bool,
    /// Tells the user why the request stopped asking for thinking, if it did.
    thinking_refusal: Option<String>,
    /// Whether the request stopped asking for usage.
    usage_was_rejected: bool,
}

impl StreamRequest {
    fn new(params: StreamParams, tx: mpsc::UnboundedSender<(StreamMessage, u64)>) -> Self {
        let target = ModelTarget {
            client: params.client,
            base_url: params.base_url,
            api_key: params.api_key,
            auth_mode: params.auth_mode,
            adapter: params.adapter,
            model: params.model,
        };
        let (adapter, base_url, model) = (target.adapter, &target.base_url, &target.model);
        let caching = params.caching;
        let check_caching = params.conversation_key.is_some()
            && caching.markers.is_none()
            && lists_cache_requests(adapter, base_url, model);
        let mut messages = params.api_messages;
        drop_unsupported_replay(base_url, &mut messages);
        let request = ChatRequest {
            model: model.clone(),
            messages,
            stream: true,
            tools: params.tools,
            max_tokens: params.max_tokens,
            effort: params.effort,
            cache_prompt: params.conversation_key.is_some()
                && caching
                    .markers
                    .unwrap_or_else(|| needs_cache_request(adapter, base_url, model)),
            routing_key: caching
                .id_field
                .or_else(|| routing_key_field(adapter, base_url))
                .zip(params.conversation_key),
            include_usage: needs_usage_request(adapter, base_url)
                && model_info::accepts_usage_requests(base_url) != Some(false),
            media_as_files: needs_media_as_files(base_url),
            show_thinking: params.show_thinking
                && params.effort != Some(Effort::Off)
                && needs_thinking_request(adapter, base_url, model)
                && !target.hides_thinking(),
            ..Default::default()
        };
        Self {
            tx,
            stream_id: params.stream_id,
            provider_name: params.provider_name,
            usage_log: params.usage_log,
            target,
            request,
            check_caching,
            thinking_refusal: None,
            usage_was_rejected: false,
        }
    }

    async fn run(mut self) {
        let messages = &mut self.request.messages;
        if let Some(notice) = drop_unsupported_attachments(&self.target, messages).await {
            self.send(StreamMessage::Notice(notice));
        }
        self.target.fill_required_limit(&mut self.request).await;
        if self.check_caching {
            self.target.look_up().await;
            let has_price = self.target.read_info(ModelInfo::has_cache_write_price);
            self.request.cache_prompt = has_price.unwrap_or(false);
        }

        let mut retries = 0;
        loop {
            let mut output = self.attempt().await;
            let Some(failure) = output.failure.take() else {
                if !output.failed {
                    self.remember_options();
                }
                return;
            };
            drop(output);
            if self.leave_out_option(&failure) {
                continue;
            }
            let Some(retry) = failure.next_retry(retries) else {
                let mut output = StreamOutput::new(&self.tx, self.stream_id);
                return output.send_error(&failure.error);
            };
            retries += 1;
            tracing::warn!(error = %failure.error, "{}", retry.status);
            self.send(StreamMessage::Retrying(Some(retry.status)));
            tokio::time::sleep(retry.pause).await;
            self.send(StreamMessage::Retrying(None));
        }
    }

    fn send(&self, message: StreamMessage) {
        let _ = self.tx.send((message, self.stream_id));
    }

    /// Sends the request once and passes on the response.
    async fn attempt(&self) -> StreamOutput<'_> {
        let mut output = StreamOutput::new(&self.tx, self.stream_id);
        output.notice = self.thinking_refusal.clone();
        output.usage =
            self.usage_log
                .track(&self.provider_name, &self.request.model, RequestKind::Chat);
        let mut decoder = self.target.adapter.stream_decoder();
        if self.request.show_thinking && sends_thought_tags(&self.target.base_url) {
            decoder.separate_thought_tags();
        }
        let adapter = self.target.adapter.adapter();
        let url = construct_api_url(&self.target.base_url, adapter.endpoint());
        match self.target.request(reqwest::Method::POST, url) {
            Ok(request) => {
                let request = request.json(&adapter.encode_request(&self.request));
                stream_response(request, decoder, &mut output).await;
            }
            Err(error) => output.fail(Failure::permanent(error)),
        }
        output
    }

    /// Stops asking for something that the provider seems to reject. Returns
    /// whether that changed the request.
    fn leave_out_option(&mut self, failure: &Failure) -> bool {
        let base_url = &self.target.base_url;
        if self.request.show_thinking && failure.refuses_thinking {
            tracing::warn!(error = %failure.error, "Asking again without thinking");
            self.thinking_refusal = Some(thinking_refusal_notice(&failure.error));
            self.request.show_thinking = false;
        } else if self.request.include_usage
            && failure.is_rejection
            && model_info::accepts_usage_requests(base_url) != Some(true)
        {
            tracing::warn!(error = %failure.error, "Asking again without usage");
            self.usage_was_rejected = true;
            self.request.include_usage = false;
        } else {
            return false;
        }
        true
    }

    /// Keeps what a successful request shows about the provider.
    fn remember_options(&self) {
        if self.thinking_refusal.is_some() {
            self.target.remember_hidden_thinking();
        }
        if self.request.include_usage || self.usage_was_rejected {
            let is_accepted = self.request.include_usage;
            model_info::remember_usage_requests(&self.target.base_url, is_accepted);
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

    /// A random ID of the conversation, if later requests are likely to repeat this
    /// one's messages.
    pub conversation_key: Option<String>,

    /// Settings for prompt caching from the configuration, if any.
    pub caching: CacheSettings,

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
    ///     conversation_key: None,
    ///     caching: Default::default(),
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
        let cancel_token = params.cancel_token.clone();
        let request = StreamRequest::new(params, self.tx.clone());
        tokio::spawn(async move {
            tokio::select! {
                _ = request.run() => {}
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
    use crate::api::neutral::RoutingField;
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
            &ModelTarget {
                client: reqwest::Client::new(),
                base_url,
                api_key: "test-key".into(),
                auth_mode: "anthropic".into(),
                adapter: AdapterKind::AnthropicMessages,
                model: "sampling-model".into(),
            },
            ChatRequest {
                model: "sampling-model".into(),
                messages: vec![ChatMessage::user("Hi")],
                max_tokens: Some(64),
                temperature: Some(0.5),
                stop: Some(vec!["END".into()]),
                ..Default::default()
            },
            log.track("p", "sampling-model", RequestKind::Sampling),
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
        assert_eq!(
            (models[0].totals.requests, models[0].totals.incomplete),
            (1, 0)
        );
        assert_eq!(models[0].totals.usage.output_tokens, Some(3));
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
        mock_turns(replies, adapter, 1).await
    }

    /// Sends several chat requests to one provider, each after the last has ended.
    async fn mock_turns(
        replies: Vec<String>,
        adapter: AdapterKind,
        turns: usize,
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
        let (service, mut rx) = ChatStreamService::new();
        let mut messages = Vec::new();
        for _ in 0..turns {
            let prompt = vec![ChatMessage::user("Hi")];
            let mut params = app.build_stream_params(prompt, CancellationToken::new(), 1);
            params.adapter = adapter;
            params.show_thinking = true;
            params.max_tokens = Some(64);
            service.spawn_stream(params);
            loop {
                let (message, _) = rx.recv().await.unwrap();
                let ended = matches!(message, StreamMessage::End);
                messages.push(message);
                if ended {
                    break;
                }
            }
        }
        server.abort();
        let requests = requests.load(std::sync::atomic::Ordering::SeqCst);
        (messages, requests)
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
    }

    #[test]
    fn conversations_are_only_identified_where_it_helps() {
        let key = |base_url: &str, conversation_key: Option<&str>| {
            let mut app = crate::utils::test_utils::create_test_app();
            app.session.base_url = base_url.into();
            let mut params = app.build_stream_params(Vec::new(), CancellationToken::new(), 1);
            params.conversation_key = conversation_key.map(str::to_owned);
            let (service, _rx) = ChatStreamService::new();
            StreamRequest::new(params, service.tx).request.routing_key
        };
        for (base_url, field) in [
            (
                "https://openrouter.ai/api/v1",
                Some(RoutingField::SessionId),
            ),
            (
                "https://api.mistral.ai/v1",
                Some(RoutingField::PromptCacheKey),
            ),
            (
                "https://api.venice.ai/api/v1",
                Some(RoutingField::PromptCacheKey),
            ),
            ("https://api.openai.com/v1", None),
            ("https://gateway.example/v1", None),
        ] {
            let expected = field.map(|field| (field, "id".to_owned()));
            assert_eq!(key(base_url, Some("id")), expected, "{base_url}");
            assert_eq!(key(base_url, None), None, "{base_url}");
        }
    }

    #[test]
    fn caching_follows_the_configuration() {
        let build = |adapter: AdapterKind, caching: CacheSettings, in_chat: bool| {
            let mut app = crate::utils::test_utils::create_test_app();
            app.session.base_url = "https://gateway.example/v1".into();
            app.session.provider_protocol.adapter = adapter;
            app.session.provider_protocol.caching = caching;
            let mut params = app.build_stream_params(Vec::new(), CancellationToken::new(), 1);
            params.conversation_key = in_chat.then(|| "id".into());
            let (service, _rx) = ChatStreamService::new();
            let request = StreamRequest::new(params, service.tx).request;
            (request.cache_prompt, request.routing_key)
        };
        let (chat, anthropic) = (
            AdapterKind::OpenaiChatCompletions,
            AdapterKind::AnthropicMessages,
        );
        let usual = CacheSettings::default();
        assert_eq!(build(chat, usual, true), (false, None));
        assert_eq!(build(anthropic, usual, true), (true, None));

        let on = CacheSettings {
            markers: Some(true),
            id_field: Some(RoutingField::PromptCacheKey),
        };
        let key = (RoutingField::PromptCacheKey, "id".to_owned());
        assert_eq!(build(chat, on, true), (true, Some(key)));
        assert_eq!(build(chat, on, false), (false, None));

        let off = CacheSettings {
            markers: Some(false),
            id_field: None,
        };
        assert_eq!(build(anthropic, off, true), (false, None));
    }

    #[test]
    fn qwen_models_are_checked_on_openrouter() {
        let is_checked = |base_url: &str, model: &str, markers: Option<bool>| {
            let mut app = crate::utils::test_utils::create_test_app();
            app.session.base_url = base_url.into();
            app.session.model = model.into();
            app.session.provider_protocol.caching.markers = markers;
            let params = app.build_stream_params(Vec::new(), CancellationToken::new(), 1);
            let (service, _rx) = ChatStreamService::new();
            StreamRequest::new(params, service.tx).check_caching
        };
        let openrouter = "https://openrouter.ai/api/v1";
        assert!(is_checked(openrouter, "qwen/qwen4-max", None));
        assert!(!is_checked(openrouter, "qwen/qwen4-max", Some(false)));
        assert!(!is_checked(openrouter, "openai/gpt-5.6", None));
        assert!(!is_checked(
            "https://gateway.example/v1",
            "qwen/qwen4-max",
            None
        ));
    }

    #[tokio::test]
    async fn answers_about_usage_are_remembered() {
        let chat = AdapterKind::OpenaiChatCompletions;
        let refusal = || mock_refusal("Too long");
        for (replies, expected) in [
            (vec![mock_stream(HELLO), refusal(), mock_stream(HELLO)], 2),
            (
                vec![refusal(), mock_stream(HELLO), refusal(), mock_stream(HELLO)],
                3,
            ),
        ] {
            let (messages, requests) = mock_turns(replies, chat, 2).await;
            assert_eq!(requests, expected);
            assert!(
                matches!(
                    &messages[..],
                    [
                        StreamMessage::Chunk(_),
                        StreamMessage::End,
                        StreamMessage::Error(_),
                        StreamMessage::End,
                    ]
                ),
                "{messages:?}"
            );
        }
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

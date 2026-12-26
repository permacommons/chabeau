//! Translation boundary between the neutral API model and provider wire formats.

mod responses;

use crate::core::user_attachments::{MediaFile, MediaKind};
use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::core::image::{parse_data_uri_image, ImageAttachment};

use super::neutral::{
    fallback_call_id, ChatCompletionResult, ChatMessage, ChatRequest, FinishReason, ProviderError,
    Replay, Role, StreamEvent, ToolCallDelta, Usage,
};
use crate::api::Effort;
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

/// Gemini's settings for thinking with its text. They can't be combined with
/// `reasoning_effort`, so they include the effort, as documented by Google.
/// Returns `None` if there is no equivalent.
fn gemini_thinking_config(model: &str, effort: Option<Effort>) -> Option<Value> {
    let mut config = json!({"include_thoughts":true});
    match effort {
        None => {}
        Some(Effort::Off) => return None,
        Some(effort) if model.contains("gemini-2.5") => {
            config["thinking_budget"] = match effort {
                Effort::Minimal | Effort::Low => json!(1024),
                Effort::Medium => json!(8192),
                Effort::High => json!(24576),
                _ => return None,
            };
        }
        Some(effort) => config["thinking_level"] = json!(effort.as_str()),
    }
    Some(config)
}

/// Separates `<thought>…</thought>` at the start of a stream from the answer.
/// Tags later on belong to the answer.
#[derive(Default)]
struct ThoughtTags {
    position: ThoughtPosition,
    /// Text that may be the beginning of a tag.
    pending: String,
}

#[derive(Default, PartialEq)]
enum ThoughtPosition {
    #[default]
    Start,
    Thought,
    AfterThought,
    Answer,
}

impl ThoughtTags {
    fn split(&mut self, text: &str) -> Vec<StreamEvent> {
        const OPEN: &str = "<thought>";
        const CLOSE: &str = "</thought>";
        let mut out = Vec::new();
        self.pending.push_str(text);
        loop {
            match self.position {
                ThoughtPosition::Start | ThoughtPosition::AfterThought => {
                    let trimmed = self.pending.trim_start();
                    if let Some(rest) = trimmed.strip_prefix(OPEN) {
                        if self.position == ThoughtPosition::AfterThought {
                            out.push(StreamEvent::ReasoningDelta("\n\n".to_owned()));
                        }
                        self.pending = rest.to_owned();
                        self.position = ThoughtPosition::Thought;
                    } else if OPEN.starts_with(trimmed) {
                        return out;
                    } else {
                        if self.position == ThoughtPosition::AfterThought {
                            self.pending = trimmed.to_owned();
                        }
                        self.position = ThoughtPosition::Answer;
                    }
                }
                ThoughtPosition::Thought => {
                    if let Some((thought, rest)) = self.pending.split_once(CLOSE) {
                        out.push(StreamEvent::ReasoningDelta(thought.to_owned()));
                        self.pending = rest.to_owned();
                        self.position = ThoughtPosition::AfterThought;
                        continue;
                    }
                    let kept = (1..CLOSE.len())
                        .rev()
                        .find(|length| self.pending.ends_with(&CLOSE[..*length]))
                        .unwrap_or(0);
                    let rest = self.pending.split_off(self.pending.len() - kept);
                    let thought = std::mem::replace(&mut self.pending, rest);
                    if !thought.is_empty() {
                        out.push(StreamEvent::ReasoningDelta(thought));
                    }
                    return out;
                }
                ThoughtPosition::Answer => {
                    out.push(StreamEvent::TextDelta(std::mem::take(&mut self.pending)));
                    return out;
                }
            }
        }
    }

    /// What is left when the stream ends.
    fn finish(self) -> Option<StreamEvent> {
        match self.position {
            _ if self.pending.is_empty() => None,
            ThoughtPosition::Thought => Some(StreamEvent::ReasoningDelta(self.pending)),
            _ => Some(StreamEvent::TextDelta(self.pending)),
        }
    }
}

/// Tells the tool calls of an OpenAI-style stream apart.
#[derive(Default)]
struct OpenAiCalls {
    ids: BTreeMap<u32, Option<String>>,
    extras: BTreeMap<u32, Value>,
    latest: u32,
}

impl OpenAiCalls {
    /// Finds the index of the call that a delta belongs to. Gemini leaves it out
    /// and sends each call whole, with an id.
    fn locate(&mut self, delta: &OpenAiToolCallDelta) -> u32 {
        let index = delta.index.unwrap_or_else(|| {
            let known = |id| {
                self.ids
                    .iter()
                    .find(|(_, known)| known.as_ref() == Some(id))
            };
            let name = delta.function.as_ref().and_then(|f| f.name.as_deref());
            let is_named = name.is_some_and(|name| !name.is_empty());
            match &delta.id {
                Some(id) => known(id).map(|(index, _)| *index),
                None if is_named => None,
                None => self.ids.contains_key(&self.latest).then_some(self.latest),
            }
            .unwrap_or_else(|| self.ids.last_key_value().map_or(0, |(last, _)| last + 1))
        });
        let id = self.ids.entry(index).or_default();
        if delta.id.is_some() {
            id.clone_from(&delta.id);
        }
        if let Some(extra) = &delta.extra_content {
            self.extras.insert(index, extra.clone());
        }
        self.latest = index;
        index
    }

    fn take_replay(&mut self) -> Option<Replay> {
        let Self {
            mut ids, extras, ..
        } = std::mem::take(self);
        let extras: Vec<Value> = extras
            .into_iter()
            .map(|(index, extra)| {
                let id = ids.remove(&index).flatten();
                let id = id.unwrap_or_else(|| fallback_call_id(index));
                json!({"id": id, "extra_content": extra})
            })
            .collect();
        (!extras.is_empty()).then_some(Replay::CallExtras(extras))
    }
}

/// Collects the reasoning of an OpenAI-style stream, which has no standard form.
#[derive(Default)]
struct OpenAiReasoning {
    details: Vec<Value>,
    text: String,
    thinking_chunks: Vec<Value>,
    called_tools: bool,
}

impl OpenAiReasoning {
    fn add_delta(&mut self, delta: &Value) {
        self.called_tools |= delta["tool_calls"]
            .as_array()
            .is_some_and(|calls| !calls.is_empty());
        if let Some(text) = delta["reasoning"].as_str() {
            self.text.push_str(text);
        }
        for detail in delta["reasoning_details"].as_array().into_iter().flatten() {
            self.add_detail(detail);
        }
        for chunk in delta["content"].as_array().into_iter().flatten() {
            if chunk["type"] == "thinking" {
                self.add_thinking_chunk(chunk);
            }
        }
    }

    /// Text arrives in fragments, and its signature may follow separately.
    fn add_detail(&mut self, detail: &Value) {
        let text_field = match detail["type"].as_str() {
            Some("reasoning.text") => "text",
            Some("reasoning.summary") => "summary",
            _ => {
                self.details.push(detail.clone());
                return;
            }
        };
        let fragment = detail[text_field].as_str().unwrap_or_default();
        let continued = self.details.last_mut().filter(|last| {
            let agrees = |field: &str| {
                last[field].is_null() || detail[field].is_null() || last[field] == detail[field]
            };
            last["type"] == detail["type"]
                && agrees("index")
                && agrees("id")
                && (fragment.is_empty() || last["signature"].is_null())
        });
        let Some(last) = continued else {
            self.details.push(detail.clone());
            return;
        };
        append_text(&mut last[text_field], fragment);
        for (field, value) in detail.as_object().into_iter().flatten() {
            if field != text_field && !value.is_null() {
                last[field] = value.clone();
            }
        }
    }

    fn add_thinking_chunk(&mut self, chunk: &Value) {
        let parts = chunk["thinking"].as_array().into_iter().flatten();
        let last = match self.thinking_chunks.last_mut() {
            Some(last) if last["signature"].is_null() => last,
            _ => {
                self.thinking_chunks
                    .push(json!({"type":"thinking","thinking":[]}));
                self.thinking_chunks.last_mut().expect("just added")
            }
        };
        if !chunk["signature"].is_null() {
            last["signature"] = chunk["signature"].clone();
        }
        let Some(merged) = last["thinking"].as_array_mut() else {
            return;
        };
        for part in parts {
            match (merged.last_mut(), part["text"].as_str()) {
                (Some(previous), Some(text))
                    if part["type"] == "text" && previous["type"] == "text" =>
                {
                    append_text(&mut previous["text"], text);
                }
                _ => merged.push(part.clone()),
            }
        }
    }

    /// The most complete form of the reasoning, if it led to tool calls.
    fn take_replay(&mut self) -> Option<Replay> {
        let reasoning = std::mem::take(self);
        if !reasoning.called_tools {
            None
        } else if !reasoning.details.is_empty() {
            Some(Replay::ReasoningDetails(reasoning.details))
        } else if !reasoning.thinking_chunks.is_empty() {
            Some(Replay::ThinkingChunks(reasoning.thinking_chunks))
        } else if !reasoning.text.is_empty() {
            Some(Replay::ReasoningText(reasoning.text))
        } else {
            None
        }
    }
}

/// The readable reasoning in a delta. Providers may send several forms of the
/// same text, and empty ones along with the answer.
fn openai_reasoning_text(delta: &Value) -> Option<String> {
    let join = |parts: &Value, fields: &[&str]| -> String {
        let parts = parts.as_array().into_iter().flatten();
        parts
            .filter_map(|part| fields.iter().find_map(|field| part[*field].as_str()))
            .collect()
    };
    let thinking = delta["content"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|chunk| join(&chunk["thinking"], &["text"]))
        .collect();
    [
        delta["reasoning_content"].as_str().map(str::to_owned),
        delta["reasoning"].as_str().map(str::to_owned),
        Some(join(&delta["reasoning_details"], &["text", "summary"])),
        Some(thinking),
    ]
    .into_iter()
    .flatten()
    .find(|text| !text.is_empty())
}

fn append_text(value: &mut Value, fragment: &str) {
    match value {
        Value::String(text) => text.push_str(fragment),
        _ => *value = json!(fragment),
    }
}

struct AnthropicBlock {
    content: Value,
    partial_input: Option<String>,
    closed: bool,
}

/// Output limit for models whose own maximum is unknown, when one is required.
pub const FALLBACK_MAX_TOKENS: i64 = 64_000;

struct OpenAiAdapter;
struct AnthropicAdapter;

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

fn parse_openai_content_parts(parts: &[Value]) -> (String, Vec<ImageAttachment>) {
    let mut text = String::new();
    let mut images = Vec::new();
    for part in parts {
        if let Some(image) = image_from_content_part(part) {
            images.push(image);
            continue;
        }
        if let Some(fragment) = part
            .get("text")
            .or_else(|| part.get("content"))
            .and_then(Value::as_str)
        {
            text.push_str(fragment);
        }
    }
    (text, images)
}

/// Text that introduces an image, so models can tell several apart.
fn image_label(image: &ImageAttachment) -> String {
    let label = image.label.as_deref().or(image.alt.as_deref());
    format!("{}:", label.unwrap_or("Image"))
}

fn openai_images(images: &[ImageAttachment]) -> impl Iterator<Item = Value> + '_ {
    images.iter().flat_map(|image| {
        [
            json!({"type":"text","text":image_label(image)}),
            json!({"type":"image_url","image_url":{"url":image.to_data_uri()}}),
        ]
    })
}

fn anthropic_images(images: &[ImageAttachment]) -> impl Iterator<Item = Value> + '_ {
    images.iter().flat_map(|image| {
        [
            json!({"type":"text","text":image_label(image)}),
            json!({
                "type":"image",
                "source":{"type":"base64","media_type":image.mime_type,"data":image.data},
            }),
        ]
    })
}

fn openai_media(file: &MediaFile, as_file: bool) -> Value {
    match file.kind {
        MediaKind::Audio if !as_file => {
            let format = if file.mime_type == "audio/wav" {
                "wav"
            } else {
                "mp3"
            };
            json!({"type":"input_audio","input_audio":{"data":&*file.data,"format":format}})
        }
        MediaKind::Video if !as_file => {
            json!({"type":"video_url","video_url":{"url":file.to_data_uri()}})
        }
        _ => json!({
            "type":"file",
            "file":{"filename":file.name,"file_data":file.to_data_uri()},
        }),
    }
}

/// Anthropic models accept PDFs, but not audio or video.
fn anthropic_media(files: &[MediaFile]) -> impl Iterator<Item = Value> + '_ {
    let pdfs = files.iter().filter(|file| file.kind == MediaKind::Pdf);
    pdfs.flat_map(|file| {
        [
            json!({"type":"text","text":format!("{}:", file.label)}),
            json!({
                "type":"document",
                "source":{"type":"base64","media_type":file.mime_type,"data":&*file.data},
            }),
        ]
    })
}

fn openai_tool_images_message(images: &[ImageAttachment]) -> Value {
    let mut content = vec![
        json!({"type":"text","text":"[System-added: images returned by the tool calls above.]"}),
    ];
    content.extend(openai_images(images));
    json!({"role":"user","content":content})
}

fn anthropic_content(message: &ChatMessage) -> Vec<Value> {
    if let Some(id) = &message.tool_call_id {
        return vec![json!({
            "type": "tool_result",
            "tool_use_id": id,
            "content": anthropic_tool_result_content(&message.content, &message.images),
            "is_error": message.tool_result_is_error,
        })];
    }
    let mut content: Vec<Value> = anthropic_images(&message.images).collect();
    content.extend(anthropic_media(&message.media));
    if !message.content.is_empty() {
        content.push(json!({"type":"text","text":message.content}));
    }
    content.extend(message.tool_calls.iter().map(|call| {
        let input = serde_json::from_str::<Value>(&call.arguments)
            .unwrap_or_else(|_| json!({"raw":call.arguments}));
        json!({"type":"tool_use","id":call.id,"name":call.name,"input":input})
    }));
    content
}

fn anthropic_tool_result_content(text: &str, images: &[ImageAttachment]) -> Value {
    if images.is_empty() {
        return json!(text);
    }
    let mut content = vec![json!({"type":"text","text":text})];
    content.extend(anthropic_images(images));
    json!(content)
}

fn parse_anthropic_image_block(block: &Value) -> Option<ImageAttachment> {
    if block.get("type").and_then(Value::as_str) != Some("image") {
        return None;
    }
    let source = block.get("source")?;
    if source.get("type").and_then(Value::as_str) != Some("base64") {
        return None;
    }
    let mime = source.get("media_type").and_then(Value::as_str)?;
    let data = source.get("data").and_then(Value::as_str)?;
    let mut attachment = ImageAttachment::new(mime.trim(), data.trim());
    if let Some(alt) = block.get("alt").and_then(Value::as_str) {
        attachment = attachment.with_alt(alt);
    }
    Some(attachment)
}

#[derive(Deserialize)]
struct OpenAiChoice {
    delta: OpenAiDelta,
    #[serde(default)]
    finish_reason: Option<String>,
}

#[derive(Deserialize)]
struct OpenAiDelta {
    content: Option<Value>,
    #[serde(default)]
    tool_calls: Option<Vec<OpenAiToolCallDelta>>,
}

#[derive(Deserialize)]
struct OpenAiToolCallDelta {
    index: Option<u32>,
    #[serde(default, deserialize_with = "non_empty")]
    id: Option<String>,
    function: Option<OpenAiFunctionDelta>,
    extra_content: Option<Value>,
}

fn non_empty<'de, D: serde::Deserializer<'de>>(value: D) -> Result<Option<String>, D::Error> {
    let text = Option::<String>::deserialize(value)?;
    Ok(text.filter(|text| !text.is_empty()))
}

#[derive(Deserialize)]
struct OpenAiFunctionDelta {
    name: Option<String>,
    arguments: Option<String>,
}

impl ProviderAdapter for OpenAiAdapter {
    fn endpoint(&self) -> &'static str {
        "chat/completions"
    }
    fn encode_request(&self, request: &ChatRequest) -> Value {
        let mut messages: Vec<Value> = Vec::new();
        // Tool messages only accept text, so images from a run of tool results
        // follow it in a user message.
        let mut tool_images: Vec<ImageAttachment> = Vec::new();
        for m in &request.messages {
            if m.role != Role::Tool && !tool_images.is_empty() {
                messages.push(openai_tool_images_message(&tool_images));
                tool_images.clear();
            }
            let mut value = json!({"role": m.role.as_str(), "content": m.content});
            if !m.tool_calls.is_empty() {
                let calls = m.tool_calls.iter().map(|call| {
                    json!({
                        "id": call.id,
                        "type": "function",
                        "function": {"name": call.name, "arguments": call.arguments},
                    })
                });
                value["tool_calls"] = calls.collect();
            }
            match &m.replay {
                Some(Replay::ReasoningDetails(details)) => {
                    value["reasoning_details"] = json!(details);
                }
                Some(Replay::ReasoningText(text)) => value["reasoning"] = json!(text),
                Some(Replay::ThinkingChunks(chunks)) => {
                    let mut content = chunks.clone();
                    if !m.content.is_empty() {
                        content.push(json!({"type":"text","text":m.content}));
                    }
                    value["content"] = json!(content);
                }
                Some(Replay::CallExtras(extras)) => {
                    let calls = value["tool_calls"].as_array_mut().into_iter().flatten();
                    for call in calls {
                        if let Some(extra) = extras.iter().find(|extra| extra["id"] == call["id"]) {
                            call["extra_content"] = extra["extra_content"].clone();
                        }
                    }
                }
                Some(Replay::AnthropicBlocks(_) | Replay::ResponseItems(_)) | None => {}
            }
            if let Some(id) = &m.tool_call_id {
                value["tool_call_id"] = json!(id);
                tool_images.extend_from_slice(&m.images);
            } else if !m.images.is_empty() || !m.media.is_empty() {
                let mut content: Vec<Value> = openai_images(&m.images).collect();
                for file in &m.media {
                    content.push(json!({"type":"text","text":format!("{}:", file.label)}));
                    content.push(openai_media(file, request.media_as_files));
                }
                content.push(json!({"type":"text","text":m.content}));
                value["content"] = json!(content);
            }
            messages.push(value);
        }
        if !tool_images.is_empty() {
            messages.push(openai_tool_images_message(&tool_images));
        }
        let mut body = json!({"model":request.model,"messages":messages,"stream":request.stream});
        if !request.tools.is_empty() {
            body["tools"] = json!(request.tools.iter().map(|t| json!({"type":"function","function":{"name":t.name,"description":t.description,"parameters":t.input_schema}})).collect::<Vec<_>>());
        }
        if let Some(max_tokens) = request.max_tokens {
            body["max_tokens"] = json!(max_tokens);
        }
        if let Some(temperature) = request.temperature {
            body["temperature"] = json!(temperature);
        }
        if let Some(stop) = &request.stop {
            body["stop"] = json!(stop);
        }
        if request.cache_prompt {
            body["cache_control"] = json!({"type":"ephemeral"});
        }
        if request.stream && request.include_usage {
            body["stream_options"] = json!({"include_usage":true});
        }
        let thinking = request
            .show_thinking
            .then(|| gemini_thinking_config(&request.model, request.effort))
            .flatten();
        if let Some(config) = thinking {
            body["extra_body"] = json!({"google":{"thinking_config":config}});
        } else if let Some(effort) = request.effort {
            body["reasoning_effort"] = json!(effort.as_str());
        }
        body
    }
    fn finish_stream(&self, state: &mut StreamState) -> Vec<StreamEvent> {
        // Signatures are required, unlike reasoning as plain text.
        let replay = match (
            state.openai_reasoning.take_replay(),
            state.openai_calls.take_replay(),
        ) {
            (None | Some(Replay::ReasoningText(_)), Some(extras)) => Some(extras),
            (reasoning, _) => reasoning,
        };
        let finish_reason = state.finish_reason.take();
        let rest = state.thought_tags.take().and_then(ThoughtTags::finish);
        rest.into_iter()
            .chain(replay.map(StreamEvent::Replay))
            .chain([StreamEvent::Completed { finish_reason }])
            .collect()
    }

    fn decode_usage(&self, value: &Value) -> Usage {
        openai_usage(value)
    }

    fn decode_completion(&self, payload: &str) -> Result<ChatCompletionResult, String> {
        let value: Value = serde_json::from_str(payload).map_err(|err| err.to_string())?;
        let first = value["choices"]
            .as_array()
            .and_then(|choices| choices.first())
            .ok_or_else(|| "Completion response missing choices.".to_string())?;
        let content_value = first
            .pointer("/message/content")
            .or_else(|| first.pointer("/delta/content"))
            .or_else(|| first.get("text"));
        let (content, images) = match content_value {
            Some(Value::String(content)) => (content.clone(), Vec::new()),
            Some(Value::Array(parts)) => parse_openai_content_parts(parts),
            _ => return Err(missing_content(&first["finish_reason"])),
        };
        if content.is_empty() && images.is_empty() {
            return Err(missing_content(&first["finish_reason"]));
        }
        Ok(ChatCompletionResult {
            content,
            images,
            finish_reason: first
                .get("finish_reason")
                .and_then(Value::as_str)
                .map(str::to_owned),
        })
    }

    fn decode_stream_event(&self, payload: &str, state: &mut StreamState) -> Vec<StreamEvent> {
        let payload = payload.trim();
        if payload.is_empty() {
            return Vec::new();
        }
        if payload == "[DONE]" {
            return self.finish_stream(state);
        }
        let Ok(v) = serde_json::from_str::<Value>(payload) else {
            return vec![stream_error(payload)];
        };
        let v = error_object(&v);
        let choices = v.get("choices").and_then(Value::as_array);
        let usage = v.get("usage").filter(|usage| usage.is_object());
        if v.get("error").is_some_and(|error| !error.is_null())
            || (usage.is_none()
                && choices.is_none_or(Vec::is_empty)
                && v.get("message").and_then(Value::as_str).is_some())
        {
            return vec![StreamEvent::Failed(provider_error(v, payload))];
        }
        if choices.is_none() && usage.is_none() {
            return vec![stream_error(payload)];
        }
        let mut out = Vec::new();
        if let Some(usage) = usage {
            out.push(StreamEvent::Usage(openai_usage(usage)));
        }
        let choice = choices.and_then(|choices| {
            let (first, rest) = choices.split_first()?;
            let first_index = first.get("index").and_then(Value::as_u64);
            match state.selected_choice {
                Some(index) if first_index != Some(index) => rest
                    .iter()
                    .find(|choice| choice.get("index").and_then(Value::as_u64) == Some(index))
                    .or_else(|| {
                        (first_index.is_none()
                            && rest.iter().all(|choice| choice["index"].is_null()))
                        .then_some(first)
                    }),
                Some(_) => Some(first),
                None => {
                    state.selected_choice = first_index;
                    Some(first)
                }
            }
        });
        if let Some(choice) = choice {
            let reasoning = openai_reasoning_text(&choice["delta"]);
            state.openai_reasoning.add_delta(&choice["delta"]);
            let Ok(choice) = OpenAiChoice::deserialize(choice) else {
                return vec![stream_error(payload)];
            };
            // A delta with both ends the reasoning and starts the answer.
            if let Some(text) = reasoning {
                out.push(StreamEvent::ReasoningDelta(text));
            }
            if let Some(content) = choice.delta.content {
                match content {
                    Value::String(text) => match &mut state.thought_tags {
                        Some(tags) => out.extend(tags.split(&text)),
                        None => out.push(StreamEvent::TextDelta(text)),
                    },
                    Value::Array(parts) => {
                        let (text, images) = parse_openai_content_parts(&parts);
                        if !text.is_empty() {
                            out.push(StreamEvent::TextDelta(text));
                        }
                        for image in images {
                            out.push(StreamEvent::Image(image));
                        }
                    }
                    _ => {}
                }
            }
            for call in choice.delta.tool_calls.into_iter().flatten() {
                let index = state.openai_calls.locate(&call);
                let (name, arguments) = call
                    .function
                    .map_or((None, None), |f| (f.name, f.arguments));
                out.push(StreamEvent::ToolCallDelta(ToolCallDelta {
                    index,
                    id: call.id,
                    name,
                    arguments,
                }));
            }
            if let Some(r) = choice.finish_reason {
                state.finish_reason = Some(FinishReason::parse(&r));
            }
        }
        out
    }
}

impl ProviderAdapter for AnthropicAdapter {
    fn endpoint(&self) -> &'static str {
        "messages"
    }

    fn requires_max_tokens(&self) -> bool {
        true
    }

    fn finish_stream(&self, _state: &mut StreamState) -> Vec<StreamEvent> {
        vec![stream_error("Anthropic stream ended before message_stop.")]
    }

    fn encode_request(&self, request: &ChatRequest) -> Value {
        let mut system = Vec::new();
        let mut messages: Vec<(Role, Vec<Value>)> = Vec::new();
        let mut marked_history = false;
        for m in &request.messages {
            if m.role == Role::System {
                system.push(m.content.as_str());
            } else {
                if request.cache_prompt && m.transient && !marked_history {
                    marked_history = true;
                    mark_cache_end(&mut messages);
                }
                let content = match &m.replay {
                    Some(Replay::AnthropicBlocks(blocks)) => blocks.clone(),
                    _ => anthropic_content(m),
                };
                match messages.last_mut() {
                    Some((Role::Tool, previous)) if m.role == Role::Tool => {
                        previous.extend(content)
                    }
                    _ => messages.push((m.role, content)),
                }
            }
        }
        if request.cache_prompt {
            mark_cache_end(&mut messages);
        }
        let mut body = json!({
            "model": request.model,
            "messages": messages.into_iter().map(|(role, content)| json!({
                "role": if matches!(role, Role::Assistant) { "assistant" } else { "user" },
                "content": content,
            })).collect::<Vec<_>>(),
            "system": system.join("\n\n"),
            "stream": request.stream,
            "max_tokens": request.max_tokens.unwrap_or(FALLBACK_MAX_TOKENS),
        });
        if !request.tools.is_empty() {
            body["tools"] = json!(request
                .tools
                .iter()
                .map(|tool| {
                    let mut value = json!({"name":tool.name,"input_schema":tool.input_schema});
                    if let Some(description) = &tool.description {
                        value["description"] = json!(description);
                    }
                    value
                })
                .collect::<Vec<_>>());
        }
        // `temperature` is left out: current models reject it.
        if let Some(stop) = &request.stop {
            body["stop_sequences"] = json!(stop);
        }
        if let Some(effort) = request.effort {
            body["output_config"] = json!({"effort":effort.as_str()});
        }
        if request.show_thinking {
            body["thinking"] = json!({"type":"adaptive","display":"summarized"});
        }
        body
    }

    fn decode_usage(&self, value: &Value) -> Usage {
        anthropic_usage(value)
    }

    fn decode_completion(&self, payload: &str) -> Result<ChatCompletionResult, String> {
        let value: Value = serde_json::from_str(payload).map_err(|err| err.to_string())?;
        let mut content = String::new();
        let mut images = Vec::new();
        for block in value["content"].as_array().into_iter().flatten() {
            if block["type"] == "text" {
                if let Some(text) = block["text"].as_str() {
                    content.push_str(text);
                }
            } else if let Some(image) = parse_anthropic_image_block(block) {
                images.push(image);
            }
        }
        if content.is_empty() && images.is_empty() {
            return Err(missing_content(&value["stop_reason"]));
        }
        Ok(ChatCompletionResult {
            content,
            images,
            finish_reason: value["stop_reason"].as_str().map(str::to_owned),
        })
    }

    fn decode_stream_event(&self, payload: &str, state: &mut StreamState) -> Vec<StreamEvent> {
        let payload = payload.trim();
        if payload.is_empty() {
            return Vec::new();
        }
        let Ok(v) = serde_json::from_str::<Value>(payload) else {
            return vec![stream_error(payload)];
        };
        match v.get("type").and_then(Value::as_str).unwrap_or_default() {
            "content_block_start" => {
                let Some(index) = anthropic_block_index(&v) else {
                    return Vec::new();
                };
                let content = &v["content_block"];
                if content.is_object() {
                    state.anthropic_blocks.insert(
                        index,
                        AnthropicBlock {
                            content: content.clone(),
                            partial_input: None,
                            closed: false,
                        },
                    );
                }
                if content["type"] == "text" {
                    if let Some(text) = content["text"].as_str().filter(|text| !text.is_empty()) {
                        return vec![StreamEvent::TextDelta(text.into())];
                    }
                }
                // The text may never follow: current models leave it out by default.
                if matches!(
                    content["type"].as_str(),
                    Some("thinking" | "redacted_thinking")
                ) {
                    return vec![StreamEvent::ReasoningDelta(String::new())];
                }
                if let Some(image) = parse_anthropic_image_block(content) {
                    return vec![StreamEvent::Image(image)];
                }
                Vec::new()
            }
            "content_block_delta" => {
                let delta = &v["delta"];
                let delta_type = delta["type"].as_str();
                if let Some(block) = state.anthropic_block_for_event(&v) {
                    block.apply_delta(delta_type, delta);
                }
                match delta_type {
                    Some("text_delta") => delta["text"]
                        .as_str()
                        .map(|s| vec![StreamEvent::TextDelta(s.into())])
                        .unwrap_or_default(),
                    Some("thinking_delta") => delta["thinking"]
                        .as_str()
                        .map(|s| vec![StreamEvent::ReasoningDelta(s.into())])
                        .unwrap_or_default(),
                    Some("input_json_delta" | "signature_delta" | "citations_delta") => Vec::new(),
                    _ => vec![StreamEvent::Status {
                        status: "non_text_content".into(),
                        message: None,
                    }],
                }
            }
            "message_start" => v
                .pointer("/message/usage")
                .map(|usage| vec![StreamEvent::Usage(anthropic_usage(usage))])
                .unwrap_or_default(),
            "message_delta" => {
                let mut out = Vec::new();
                if let Some(u) = v.get("usage") {
                    out.push(StreamEvent::Usage(anthropic_usage(u)));
                }
                if let Some(r) = v.pointer("/delta/stop_reason").and_then(Value::as_str) {
                    state.finish_reason = Some(FinishReason::parse(r));
                }
                out
            }
            "message_stop" => {
                let finish_reason = state.finish_reason.take();
                let unmatched_block = std::mem::take(&mut state.anthropic_unmatched_block);
                let mut out = if finish_reason == Some(FinishReason::ToolCalls) {
                    if unmatched_block {
                        state.anthropic_blocks.clear();
                        return vec![stream_error(
                            "Anthropic tool response contains a block event without a matching content_block_start.",
                        )];
                    }
                    match state.take_anthropic_tools() {
                        Ok(events) => events,
                        Err(error) => return vec![stream_error(error)],
                    }
                } else {
                    state.anthropic_blocks.clear();
                    Vec::new()
                };
                out.push(StreamEvent::Completed { finish_reason });
                out
            }
            "error" => {
                state.anthropic_blocks.clear();
                state.finish_reason = None;
                state.anthropic_unmatched_block = false;
                vec![StreamEvent::Failed(provider_error(&v, payload))]
            }
            "content_block_stop" => {
                if let Some(block) = state.anthropic_block_for_event(&v) {
                    block.closed = true;
                }
                Vec::new()
            }
            "ping" => Vec::new(),
            other => {
                tracing::warn!(event_type = other, "ignored unknown Anthropic stream event");
                Vec::new()
            }
        }
    }
}

/// Ends a cached prefix at the last block, unless it is one that can't be marked.
fn mark_cache_end(messages: &mut [(Role, Vec<Value>)]) {
    let Some(block) = messages
        .last_mut()
        .and_then(|(_, blocks)| blocks.last_mut())
    else {
        return;
    };
    if !matches!(
        block["type"].as_str(),
        Some("thinking" | "redacted_thinking")
    ) {
        block["cache_control"] = json!({"type":"ephemeral"});
    }
}

/// Anthropic counts cached tokens separately from the other input tokens.
/// Gemini and xAI leave reasoning out of `completion_tokens`, but not out of the
/// total. Gemini doesn't mention it otherwise.
fn openai_usage(usage: &Value) -> Usage {
    let input_tokens = usage["prompt_tokens"].as_u64();
    let mut output_tokens = usage["completion_tokens"].as_u64();
    let mut reasoning_tokens = usage["completion_tokens_details"]["reasoning_tokens"].as_u64();
    let total_tokens = usage["total_tokens"].as_u64();
    if let (Some(input), Some(output), Some(total)) = (input_tokens, output_tokens, total_tokens) {
        let missing = total.saturating_sub(input + output);
        if missing > 0 {
            output_tokens = Some(output + missing);
            reasoning_tokens = reasoning_tokens.or(Some(missing));
        }
    }
    Usage {
        input_tokens,
        cached_input_tokens: usage["prompt_tokens_details"]["cached_tokens"].as_u64(),
        output_tokens,
        reasoning_tokens,
        total_tokens,
        cost: reported_cost(usage),
    }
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

fn anthropic_usage(usage: &Value) -> Usage {
    let count = |name: &str| usage.get(name).and_then(Value::as_u64);
    let cached_input_tokens = count("cache_read_input_tokens");
    Usage {
        input_tokens: count("input_tokens").map(|uncached| {
            uncached
                + cached_input_tokens.unwrap_or(0)
                + count("cache_creation_input_tokens").unwrap_or(0)
        }),
        cached_input_tokens,
        output_tokens: count("output_tokens"),
        reasoning_tokens: usage["output_tokens_details"]["thinking_tokens"].as_u64(),
        total_tokens: None,
        cost: None,
    }
}

fn anthropic_block_index(value: &Value) -> Option<u32> {
    u32::try_from(value["index"].as_u64()?).ok()
}

impl StreamState {
    fn anthropic_block_for_event(&mut self, event: &Value) -> Option<&mut AnthropicBlock> {
        let block =
            anthropic_block_index(event).and_then(|index| self.anthropic_blocks.get_mut(&index));
        self.anthropic_unmatched_block |= block.is_none();
        block
    }

    fn take_anthropic_tools(&mut self) -> Result<Vec<StreamEvent>, &'static str> {
        let blocks = std::mem::take(&mut self.anthropic_blocks);
        let mut events = Vec::new();
        let mut content = Vec::with_capacity(blocks.len());
        // Commit the batch only after all of its native tool blocks are complete.
        for (index, mut block) in blocks {
            if !block.closed {
                return Err("Anthropic tool response contains an unfinished content block.");
            }
            if let Some(input) = &block.partial_input {
                block.content["input"] = serde_json::from_str(input)
                    .map_err(|_| "Anthropic tool response contains invalid JSON input.")?;
            }
            if block.content["type"] == "tool_use" {
                let (Some(id), Some(name)) =
                    (block.content["id"].as_str(), block.content["name"].as_str())
                else {
                    return Err("Anthropic tool response is missing a tool ID or name.");
                };
                let input = &block.content["input"];
                if !input.is_object() {
                    return Err("Anthropic tool response input must be a JSON object.");
                }
                events.push(StreamEvent::ToolCallDelta(ToolCallDelta {
                    index,
                    id: Some(id.to_owned()),
                    name: Some(name.to_owned()),
                    arguments: Some(block.partial_input.unwrap_or_else(|| input.to_string())),
                }));
            }
            content.push(block.content);
        }
        if events.is_empty() {
            return Err("Anthropic reported tool_use without any tool calls.");
        }
        events.push(StreamEvent::Replay(Replay::AnthropicBlocks(content)));
        Ok(events)
    }
}

impl AnthropicBlock {
    fn apply_delta(&mut self, kind: Option<&str>, delta: &Value) {
        let key = match kind {
            Some("input_json_delta") => {
                if let Some(input) = delta["partial_json"]
                    .as_str()
                    .filter(|input| !input.is_empty())
                {
                    self.partial_input
                        .get_or_insert_with(String::new)
                        .push_str(input);
                }
                return;
            }
            Some("citations_delta") => {
                if let Some(citation) = delta.get("citation") {
                    let citations = &mut self.content["citations"];
                    if citations.is_null() {
                        *citations = Value::Array(Vec::new());
                    }
                    if let Some(citations) = citations.as_array_mut() {
                        citations.push(citation.clone());
                    }
                }
                return;
            }
            Some("text_delta") => "text",
            Some("thinking_delta") => "thinking",
            Some("signature_delta") => "signature",
            _ => return,
        };
        if let Some(fragment) = delta[key].as_str() {
            if let Some(Value::String(value)) = self.content.get_mut(key) {
                value.push_str(fragment);
            } else {
                self.content[key] = json!(fragment);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::ToolCall;

    const ANTHROPIC_TOOL_START: &str = r#"{"type":"content_block_start","index":1,"content_block":{"type":"tool_use","id":"toolu_1","name":"lookup","input":{}}}"#;
    const ANTHROPIC_TOOL_STOP: &str = r#"{"type":"content_block_stop","index":1}"#;
    const ANTHROPIC_TOOL_FINISH: &str =
        r#"{"type":"message_delta","delta":{"stop_reason":"tool_use"}}"#;

    /// Decodes a stream of deltas that ends with a tool call, and encodes the
    /// message that the next request sends back.
    fn replay_openai_deltas(deltas: &[Value], text: &str) -> Value {
        let mut decoder = AdapterKind::OpenaiChatCompletions.stream_decoder();
        let call = json!({"tool_calls":[{"index":0,"id":"call-1","function":{"name":"lookup","arguments":"{}"}}]});
        for delta in deltas.iter().chain([&call]) {
            decoder.decode_event(&json!({"choices":[{"index":0,"delta":delta}]}).to_string());
        }
        let events = decoder.decode_event("[DONE]");
        let [StreamEvent::Replay(replay), StreamEvent::Completed { .. }] = events.as_slice() else {
            panic!("expected reasoning before the end: {events:?}");
        };
        let message = ChatMessage {
            replay: Some(replay.clone()),
            ..ChatMessage::assistant(text).with_tool_calls(vec![ToolCall {
                id: "call-1".into(),
                name: "lookup".into(),
                arguments: "{}".into(),
            }])
        };
        let mut body = AdapterKind::OpenaiChatCompletions
            .adapter()
            .encode_request(&request(vec![message]));
        assert_eq!(body["messages"][0]["tool_calls"][0]["id"], "call-1");
        body["messages"][0].take()
    }

    /// Decodes streamed tool calls into the request that sends them back.
    fn replay_openai_calls(calls: &[Value]) -> Vec<Value> {
        let mut decoder = AdapterKind::OpenaiChatCompletions.stream_decoder();
        let mut merged: BTreeMap<u32, ToolCall> = BTreeMap::new();
        for call in calls {
            let chunk = json!({"choices":[{"index":0,"delta":{"tool_calls":[call]}}]});
            for event in decoder.decode_event(&chunk.to_string()) {
                let StreamEvent::ToolCallDelta(delta) = event else {
                    panic!("unexpected event: {event:?}");
                };
                let call = merged.entry(delta.index).or_insert_with(|| ToolCall {
                    id: fallback_call_id(delta.index),
                    name: String::new(),
                    arguments: String::new(),
                });
                call.id = delta.id.unwrap_or(call.id.clone());
                call.name.push_str(&delta.name.unwrap_or_default());
                call.arguments
                    .push_str(&delta.arguments.unwrap_or_default());
            }
        }
        let replay = decoder
            .decode_event("[DONE]")
            .into_iter()
            .find_map(|event| match event {
                StreamEvent::Replay(replay) => Some(replay),
                _ => None,
            });
        let message = ChatMessage {
            replay,
            ..ChatMessage::assistant("").with_tool_calls(merged.into_values().collect())
        };
        let body = AdapterKind::OpenaiChatCompletions
            .adapter()
            .encode_request(&request(vec![message]));
        body["messages"][0]["tool_calls"]
            .as_array()
            .unwrap()
            .clone()
    }

    #[test]
    fn gemini_tool_calls_stay_apart_and_keep_their_signatures() {
        let signature = json!({"google":{"thought_signature":"signed"}});
        let function =
            |city: &str| json!({"name":"weather","arguments":format!("{{\"city\":\"{city}\"}}")});
        let mut calls = vec![
            json!({"id":"call-1","type":"function","function":function("Paris"),"extra_content":signature}),
            json!({"id":"call-2","type":"function","function":function("London")}),
        ];
        assert_eq!(replay_openai_calls(&calls), calls);

        // Without ids, and with the signature in a delta of its own
        calls[0]["id"] = json!("");
        calls[0]["extra_content"].take();
        calls[1].as_object_mut().unwrap().remove("id");
        calls.insert(1, json!({"extra_content":signature}));
        let sent = replay_openai_calls(&calls);
        assert_eq!(sent.len(), 2);
        assert_eq!(sent[0]["extra_content"], signature);
        assert_eq!(sent[0]["function"], function("Paris"));
        assert_eq!(sent[1]["function"], function("London"));
        assert!(sent[1].get("extra_content").is_none());
    }

    #[test]
    fn openai_tool_call_fragments_are_joined() {
        for index in [json!({"index":3}), json!({})] {
            let with_index = |mut delta: Value| {
                for (field, value) in index.as_object().unwrap() {
                    delta[field] = value.clone();
                }
                delta
            };
            let sent = replay_openai_calls(&[
                with_index(json!({"id":"a","function":{"name":"lookup","arguments":""}})),
                with_index(json!({"function":{"arguments":"{\"q\":"}})),
                with_index(json!({"id":"a","function":{"arguments":"1}"}})),
            ]);
            let function = json!({"name":"lookup","arguments":"{\"q\":1}"});
            assert_eq!(
                sent,
                [json!({"id":"a","type":"function","function":function})]
            );
        }
    }

    #[test]
    fn openai_reasoning_details_are_joined_and_sent_back() {
        let message = replay_openai_deltas(
            &[
                json!({"reasoning":"Let ","reasoning_details":[{"type":"reasoning.text","text":"Let ","index":0,"format":"f"}]}),
                json!({"reasoning":"me","reasoning_details":[{"type":"reasoning.text","text":"me","index":0,"signature":null}]}),
                json!({"reasoning_details":[{"type":"reasoning.text","signature":"signed","index":0}]}),
                json!({"reasoning_details":[{"type":"reasoning.text","text":"Next","index":0}]}),
                json!({"reasoning_details":[
                    {"type":"reasoning.summary","summary":"A","index":1},
                    {"type":"reasoning.summary","summary":"B","index":2},
                    {"type":"reasoning.encrypted","data":"x","id":"call-1"},
                    {"type":"reasoning.encrypted","data":"y","id":"call-1"}
                ]}),
            ],
            "Checking",
        );
        assert_eq!(message["content"], "Checking");
        assert!(message.get("reasoning").is_none());
        assert_eq!(
            message["reasoning_details"],
            json!([
                {"type":"reasoning.text","text":"Let me","index":0,"format":"f","signature":"signed"},
                {"type":"reasoning.text","text":"Next","index":0},
                {"type":"reasoning.summary","summary":"A","index":1},
                {"type":"reasoning.summary","summary":"B","index":2},
                {"type":"reasoning.encrypted","data":"x","id":"call-1"},
                {"type":"reasoning.encrypted","data":"y","id":"call-1"}
            ])
        );
    }

    #[test]
    fn openai_plain_reasoning_is_sent_back() {
        let message = replay_openai_deltas(
            &[json!({"reasoning":"Let "}), json!({"reasoning":"me"})],
            "",
        );
        assert_eq!(message["reasoning"], "Let me");
        assert_eq!(message["content"], "");
    }

    #[test]
    fn mistral_thinking_is_sent_back_before_the_text() {
        let thinking = |text: &str| json!({"type":"thinking","thinking":[{"type":"text","text":text}],"closed":false});
        let message = replay_openai_deltas(
            &[
                json!({"content":[thinking("Let ")]}),
                json!({"content":[thinking("me"), {"type":"text","text":"Check"}]}),
                json!({"content":"ing"}),
            ],
            "Checking",
        );
        assert_eq!(
            message["content"],
            json!([
                {"type":"thinking","thinking":[{"type":"text","text":"Let me"}]},
                {"type":"text","text":"Checking"}
            ])
        );
    }

    #[test]
    fn openai_reasoning_without_tool_calls_is_not_kept() {
        let mut decoder = AdapterKind::OpenaiChatCompletions.stream_decoder();
        decoder.decode_event(r#"{"choices":[{"delta":{"reasoning":"Hm","content":"Hi"}}]}"#);
        assert!(matches!(
            decoder.finish().as_slice(),
            [StreamEvent::Completed { .. }]
        ));
    }

    #[test]
    fn openai_non_string_reasoning_keeps_text_and_tool_deltas() {
        let adapter = AdapterKind::OpenaiChatCompletions.adapter();
        for reasoning in [json!({"summary":"internal"}), json!(["internal"])] {
            let payload = json!({"choices":[{"delta":{
                "content":"Answer","reasoning_content":reasoning,
                "tool_calls":[{"id":"call-1","function":{"name":"lookup","arguments":"{}"}}]
            }}]})
            .to_string();
            let events = adapter.decode_event(&payload);
            assert!(
                matches!(events.as_slice(), [StreamEvent::TextDelta(text), StreamEvent::ToolCallDelta(call)]
                if text == "Answer" && call.id.as_deref() == Some("call-1")),
                "{events:?}"
            );
        }
        let events =
            adapter.decode_event(r#"{"choices":[{"delta":{"reasoning_content":"thinking"}}]}"#);
        assert!(
            matches!(events.as_slice(), [StreamEvent::ReasoningDelta(text)] if text == "thinking")
        );
    }

    #[test]
    fn anthropic_displays_initial_text_and_keeps_it_for_tool_replay() {
        let fixture = [
            r#"{"type":"content_block_start","index":0,"content_block":{"type":"text","text":"Checking "}}"#,
            r#"{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"now."}}"#,
            r#"{"type":"content_block_stop","index":0}"#,
            ANTHROPIC_TOOL_START, ANTHROPIC_TOOL_STOP, ANTHROPIC_TOOL_FINISH,
            r#"{"type":"message_stop"}"#,
        ].join("\n");
        let events = decode_fixture(AdapterKind::AnthropicMessages, &fixture);
        assert!(
            matches!(&events[..2], [StreamEvent::TextDelta(first), StreamEvent::TextDelta(second)]
            if first == "Checking " && second == "now."),
            "{events:?}"
        );
        assert!(events.iter().any(|e| matches!(e, StreamEvent::Replay(Replay::AnthropicBlocks(blocks)) if blocks[0]["text"] == "Checking now.")));
    }

    #[test]
    fn anthropic_empty_fragments_keep_initial_tool_input() {
        let fixture = [
            r#"{"type":"content_block_start","index":1,"content_block":{"type":"tool_use","id":"toolu_1","name":"lookup","input":{"query":"test"}}}"#,
            r#"{"type":"content_block_delta","index":1,"delta":{"type":"input_json_delta","partial_json":""}}"#,
            r#"{"type":"content_block_delta","index":1,"delta":{"type":"input_json_delta","partial_json":""}}"#,
            ANTHROPIC_TOOL_STOP, ANTHROPIC_TOOL_FINISH, r#"{"type":"message_stop"}"#,
        ].join("\n");
        let events = decode_fixture(AdapterKind::AnthropicMessages, &fixture);
        assert!(
            matches!(events.as_slice(), [StreamEvent::ToolCallDelta(call), StreamEvent::Replay(Replay::AnthropicBlocks(blocks)), StreamEvent::Completed { .. }]
            if call.arguments.as_deref() == Some(r#"{"query":"test"}"#) && blocks[0]["input"] == json!({"query":"test"})),
            "{events:?}"
        );
    }

    #[test]
    fn anthropic_tool_free_requests_omit_tools() {
        let adapter = AdapterKind::AnthropicMessages.adapter();
        let mut request = request(Vec::new());
        request.tools.push(super::super::neutral::Tool {
            name: "lookup".into(),
            description: None,
            input_schema: json!({"type":"object"}),
        });
        assert_eq!(
            adapter.encode_request(&request)["tools"][0]["name"],
            "lookup"
        );
        request.tools.clear();
        assert!(adapter.encode_request(&request).get("tools").is_none());
    }

    #[test]
    fn anthropic_unmatched_block_events_fail_the_whole_tool_batch() {
        for unmatched in [
            r#"{"type":"content_block_delta","index":0,"delta":{"type":"input_json_delta","partial_json":"{}"}}"#,
            r#"{"type":"content_block_stop","index":0}"#,
        ] {
            let events = decode_fixture(
                AdapterKind::AnthropicMessages,
                &[
                    unmatched,
                    ANTHROPIC_TOOL_START,
                    ANTHROPIC_TOOL_STOP,
                    ANTHROPIC_TOOL_FINISH,
                    r#"{"type":"message_stop"}"#,
                ]
                .join("\n"),
            );
            assert!(
                matches!(events.as_slice(), [StreamEvent::Failed(error)]
                if error.message.contains("content_block_start")),
                "{events:?}"
            );
        }
    }

    #[test]
    fn anthropic_error_before_message_stop_prevents_tool_dispatch() {
        let events = decode_fixture(
            AdapterKind::AnthropicMessages,
            &[
                ANTHROPIC_TOOL_START,
                ANTHROPIC_TOOL_STOP,
                ANTHROPIC_TOOL_FINISH,
                r#"{"type":"error","error":{"type":"overloaded_error","message":"Try again"}}"#,
            ]
            .join("\n"),
        );
        assert!(
            matches!(events.as_slice(), [StreamEvent::Failed(error)] if error.message == "Try again")
        );
    }

    #[test]
    fn anthropic_invalid_tool_batch_fails_the_stream() {
        let events = decode_fixture(AdapterKind::AnthropicMessages, &[
            ANTHROPIC_TOOL_START,
            r#"{"type":"content_block_delta","index":1,"delta":{"type":"input_json_delta","partial_json":"{"}}"#,
            ANTHROPIC_TOOL_STOP, ANTHROPIC_TOOL_FINISH, r#"{"type":"message_stop"}"#,
        ].join("\n"));
        assert!(matches!(events.first(), Some(StreamEvent::Failed(_))));
        assert!(!events.iter().any(|e| matches!(
            e,
            StreamEvent::ToolCallDelta(_) | StreamEvent::Completed { .. }
        )));
    }

    #[test]
    fn anthropic_tool_replay_contains_assistant_text_in_order() {
        let events = decode_fixture(AdapterKind::AnthropicMessages, &[
            r#"{"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}"#,
            r#"{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"Checking."}}"#,
            r#"{"type":"content_block_stop","index":0}"#,
            ANTHROPIC_TOOL_START, ANTHROPIC_TOOL_STOP, ANTHROPIC_TOOL_FINISH, r#"{"type":"message_stop"}"#,
        ].join("\n"));
        assert!(events.iter().any(
            |event| matches!(event, StreamEvent::Replay(Replay::AnthropicBlocks(blocks)) if *blocks == [
                json!({"type":"text","text":"Checking."}),
                json!({"type":"tool_use","id":"toolu_1","name":"lookup","input":{}}),
            ])
        ));
    }

    #[test]
    fn user_images_come_before_the_text() {
        let image = ImageAttachment::new("image/png", "AAAA")
            .with_alt("chart.png")
            .with_label("[Image #1]");
        let message = ChatMessage::user("Read [Image #1]").with_images(vec![image]);
        for (kind, messages, content) in [
            (
                AdapterKind::OpenaiChatCompletions,
                "messages",
                json!([
                    {"type":"text","text":"[Image #1]:"},
                    {"type":"image_url","image_url":{"url":"data:image/png;base64,AAAA"}},
                    {"type":"text","text":"Read [Image #1]"},
                ]),
            ),
            (
                AdapterKind::OpenaiResponses,
                "input",
                json!([
                    {"type":"input_text","text":"[Image #1]:"},
                    {"type":"input_image","detail":"auto","image_url":"data:image/png;base64,AAAA"},
                    {"type":"input_text","text":"Read [Image #1]"},
                ]),
            ),
            (
                AdapterKind::AnthropicMessages,
                "messages",
                json!([
                    {"type":"text","text":"[Image #1]:"},
                    {"type":"image","source":{
                        "type":"base64","media_type":"image/png","data":"AAAA"
                    }},
                    {"type":"text","text":"Read [Image #1]"},
                ]),
            ),
        ] {
            let body = kind
                .adapter()
                .encode_request(&request(vec![message.clone()]));
            assert_eq!(body[messages].as_array().unwrap().len(), 1);
            assert_eq!(body[messages][0]["role"], "user");
            assert_eq!(body[messages][0]["content"], content);
        }
    }

    #[test]
    fn media_uses_each_providers_format() {
        let file = |bytes: &[u8], name: &str| {
            let mut file = MediaFile::from_bytes(bytes, name.into()).expect("media");
            file.label = format!("[{name}]");
            file
        };
        let mut message = ChatMessage::user("Compare");
        message.media = vec![
            file(b"%PDF-", "a.pdf"),
            file(b"ID3", "b.mp3"),
            file(b"\0\0\x01\xBA", "c.mpg"),
        ];
        let mut request = request(vec![message]);
        let parts = |kind: AdapterKind, request: &ChatRequest| {
            let body = kind.adapter().encode_request(request);
            let message = body.get("messages").or(body.get("input")).unwrap()[0].clone();
            message["content"].as_array().unwrap().clone()
        };
        let pdf = "data:application/pdf;base64,JVBERi0=";
        let video = "data:video/mpeg;base64,AAABug==";
        let as_file = |name: &str, data: &str| json!({"type":"file","file":{"filename":name,"file_data":data}});

        let chat = parts(AdapterKind::OpenaiChatCompletions, &request);
        assert_eq!(chat[0], json!({"type":"text","text":"[a.pdf]:"}));
        assert_eq!(chat[1], as_file("a.pdf", pdf));
        assert_eq!(
            chat[3],
            json!({"type":"input_audio","input_audio":{"data":"SUQz","format":"mp3"}})
        );
        assert_eq!(
            chat[5],
            json!({"type":"video_url","video_url":{"url":video}})
        );
        assert_eq!(chat[6], json!({"type":"text","text":"Compare"}));

        let responses = parts(AdapterKind::OpenaiResponses, &request);
        assert_eq!(
            responses[1],
            json!({"type":"input_file","filename":"a.pdf","file_data":pdf})
        );
        assert_eq!(
            responses[3],
            json!({"type":"input_audio","audio_url":"data:audio/mpeg;base64,SUQz"})
        );
        assert_eq!(
            responses[5],
            json!({"type":"input_video","video_url":video})
        );
        assert_eq!(responses.len(), 7);

        assert_eq!(
            parts(AdapterKind::AnthropicMessages, &request),
            [
                json!({"type":"text","text":"[a.pdf]:"}),
                json!({"type":"document","source":{
                    "type":"base64","media_type":"application/pdf","data":"JVBERi0="
                }}),
                json!({"type":"text","text":"Compare"}),
            ]
        );

        request.media_as_files = true;
        let files = parts(AdapterKind::OpenaiChatCompletions, &request);
        assert_eq!(files[3], as_file("b.mp3", "data:audio/mpeg;base64,SUQz"));
        assert_eq!(files[5], as_file("c.mpg", video));
    }

    #[test]
    fn tool_result_images_use_each_providers_placement() {
        let tool = |id: &str, images: Vec<ImageAttachment>| {
            ChatMessage::tool_result(Some(id.into()), id, false).with_images(images)
        };
        let image = crate::utils::test_utils::test_png_attachment(4, 4).with_alt("img_1");
        let request = request(vec![
            tool("first", vec![image.clone()]),
            tool("second", Vec::new()),
            ChatMessage::assistant("Looks good."),
            tool("third", vec![image.clone()]),
        ]);

        let body = AdapterKind::OpenaiChatCompletions
            .adapter()
            .encode_request(&request);
        let images = json!({"role":"user","content":[
            {"type":"text","text":"[System-added: images returned by the tool calls above.]"},
            {"type":"text","text":"img_1:"},
            {"type":"image_url","image_url":{"url":format!("data:image/png;base64,{}", image.data)}},
        ]});
        assert_eq!(
            body["messages"],
            json!([
                {"role":"tool","content":"first","tool_call_id":"first"},
                {"role":"tool","content":"second","tool_call_id":"second"},
                images,
                {"role":"assistant","content":"Looks good."},
                {"role":"tool","content":"third","tool_call_id":"third"},
                images,
            ])
        );

        let body = AdapterKind::AnthropicMessages
            .adapter()
            .encode_request(&request);
        assert_eq!(
            body["messages"][0]["content"],
            json!([
                {"type":"tool_result","tool_use_id":"first","is_error":false,"content":[
                    {"type":"text","text":"first"},
                    {"type":"text","text":"img_1:"},
                    {"type":"image","source":{"type":"base64","media_type":"image/png","data":image.data}},
                ]},
                {"type":"tool_result","tool_use_id":"second","is_error":false,"content":"second"},
            ])
        );
    }

    #[test]
    fn tool_rounds_are_written_in_each_providers_format() {
        let call = |id: &str, arguments: &str| ToolCall {
            id: id.into(),
            name: "lookup".into(),
            arguments: arguments.into(),
        };
        let mut replayed = ChatMessage::assistant("ignored").with_tool_calls(vec![call("b", "{}")]);
        replayed.replay = Some(Replay::AnthropicBlocks(vec![
            json!({"type":"thinking","signature":"s"}),
        ]));
        let request = request(vec![
            ChatMessage::system("Be brief."),
            ChatMessage::assistant("Checking.").with_tool_calls(vec![call("a", "{\"q\":1}")]),
            ChatMessage::tool_result(Some("a".into()), "failed", true),
            replayed,
        ]);

        let body = AdapterKind::OpenaiChatCompletions
            .adapter()
            .encode_request(&request);
        let function = |arguments: &str| json!({"name":"lookup","arguments":arguments});
        assert_eq!(
            body["messages"],
            json!([
                {"role":"system","content":"Be brief."},
                {"role":"assistant","content":"Checking.","tool_calls":[
                    {"id":"a","type":"function","function":function("{\"q\":1}")},
                ]},
                {"role":"tool","content":"failed","tool_call_id":"a"},
                {"role":"assistant","content":"ignored","tool_calls":[
                    {"id":"b","type":"function","function":function("{}")},
                ]},
            ])
        );

        let body = AdapterKind::AnthropicMessages
            .adapter()
            .encode_request(&request);
        assert_eq!(body["system"], "Be brief.");
        assert_eq!(
            body["messages"],
            json!([
                {"role":"assistant","content":[
                    {"type":"text","text":"Checking."},
                    {"type":"tool_use","id":"a","name":"lookup","input":{"q":1}},
                ]},
                {"role":"user","content":[
                    {"type":"tool_result","tool_use_id":"a","content":"failed","is_error":true},
                ]},
                {"role":"assistant","content":[{"type":"thinking","signature":"s"}]},
            ])
        );
    }

    #[test]
    fn anthropic_groups_consecutive_tool_results() {
        let mut messages: Vec<_> = ["first", "second"]
            .into_iter()
            .map(|id| ChatMessage::tool_result(Some(id.into()), id, false))
            .collect();
        messages.push(ChatMessage::user("Next question"));
        let body = AdapterKind::AnthropicMessages
            .adapter()
            .encode_request(&request(messages));
        assert_eq!(
            body["messages"],
            json!([
                {"role":"user","content":[
                    {"type":"tool_result","tool_use_id":"first","content":"first","is_error":false},
                    {"type":"tool_result","tool_use_id":"second","content":"second","is_error":false}
                ]},
                {"role":"user","content":[{"type":"text","text":"Next question"}]}
            ])
        );
    }

    #[test]
    fn anthropic_truncated_tool_calls_are_never_emitted() {
        let token_limit = r#"{"type":"message_delta","delta":{"stop_reason":"max_tokens"}}"#;
        let incomplete_input = r#"{"type":"content_block_delta","index":1,"delta":{"type":"input_json_delta","partial_json":"{"}}"#;
        let message_stop = r#"{"type":"message_stop"}"#;
        let endings: &[&[&str]] = &[
            &[],
            &[ANTHROPIC_TOOL_STOP],
            &[token_limit],
            &[ANTHROPIC_TOOL_STOP, token_limit],
            &[ANTHROPIC_TOOL_STOP, message_stop],
            &[ANTHROPIC_TOOL_FINISH],
            &[incomplete_input, ANTHROPIC_TOOL_STOP, ANTHROPIC_TOOL_FINISH],
        ];
        for ending in endings {
            let mut decoder = AdapterKind::AnthropicMessages.stream_decoder();
            let events = std::iter::once(ANTHROPIC_TOOL_START)
                .chain(ending.iter().copied())
                .flat_map(|frame| decoder.decode_event(frame))
                .collect::<Vec<_>>();
            assert!(
                !events
                    .iter()
                    .any(|e| matches!(e, StreamEvent::ToolCallDelta(_) | StreamEvent::Replay(_))),
                "{ending:?}: {events:?}"
            );
            if !ending.contains(&message_stop) {
                assert!(
                    matches!(decoder.finish().as_slice(), [StreamEvent::Failed(error)] if error.message.contains("message_stop"))
                );
            }
        }
    }

    #[test]
    fn anthropic_committed_tool_uses_initial_or_streamed_input() {
        for (frames, expected) in [
            (&[][..], "{}"),
            (
                &[
                    r#"{"type":"content_block_delta","index":1,"delta":{"type":"input_json_delta","partial_json":"{\"query\":"}}"#,
                    r#"{"type":"content_block_delta","index":1,"delta":{"type":"input_json_delta","partial_json":"\"test\"}"}}"#,
                ][..],
                r#"{"query":"test"}"#,
            ),
        ] {
            let mut decoder = AdapterKind::AnthropicMessages.stream_decoder();
            for frame in [ANTHROPIC_TOOL_START]
                .into_iter()
                .chain(frames.iter().copied())
                .chain([ANTHROPIC_TOOL_STOP])
            {
                assert!(decoder.decode_event(frame).is_empty(), "{frame}");
            }
            assert!(decoder.decode_event(ANTHROPIC_TOOL_FINISH).is_empty());
            assert!(matches!(
                decoder.decode_event(r#"{"type":"message_stop"}"#).as_slice(),
                [StreamEvent::ToolCallDelta(call), StreamEvent::Replay(_), StreamEvent::Completed { finish_reason: Some(FinishReason::ToolCalls) }]
                    if call.index == 1 && call.id.as_deref() == Some("toolu_1") && call.name.as_deref() == Some("lookup") && call.arguments.as_deref() == Some(expected)
            ));
        }
    }

    fn request(messages: Vec<ChatMessage>) -> ChatRequest {
        ChatRequest {
            model: "test-model".into(),
            messages,
            stream: true,
            tools: Vec::new(),
            max_tokens: None,
            temperature: None,
            stop: None,
            cache_prompt: false,
            include_usage: false,
            media_as_files: false,
            effort: None,
            show_thinking: false,
        }
    }

    fn decode_fixture(kind: AdapterKind, fixture: &str) -> Vec<StreamEvent> {
        let mut decoder = kind.stream_decoder();
        fixture
            .lines()
            .flat_map(|line| decoder.decode_event(line))
            .collect()
    }

    #[test]
    fn openai_fixture_decodes_fragmented_text_tools_usage_and_completion() {
        let events = decode_fixture(
            AdapterKind::OpenaiChatCompletions,
            include_str!("fixtures/openai_stream.jsonl"),
        );
        assert!(matches!(&events[0], StreamEvent::TextDelta(text) if text == "Hel"));
        assert_eq!(
            events
                .iter()
                .filter(|e| matches!(e, StreamEvent::ToolCallDelta(_)))
                .count(),
            2
        );
        assert!(events.iter().any(|e| matches!(
            e,
            StreamEvent::Usage(Usage {
                total_tokens: Some(13),
                ..
            })
        )));
    }

    #[test]
    fn anthropic_fixture_decodes_non_text_usage_and_completion_without_done() {
        let events = decode_fixture(
            AdapterKind::AnthropicMessages,
            concat!(
                include_str!("fixtures/anthropic_stream.jsonl"),
                "{\"type\":\"message_stop\"}"
            ),
        );
        assert!(events
            .iter()
            .any(|e| matches!(e, StreamEvent::ReasoningDelta(text) if text == "checking")));
        assert!(events.iter().any(|e| matches!(e, StreamEvent::Usage(_))));
        assert!(matches!(
            events.last(),
            Some(StreamEvent::Completed {
                finish_reason: Some(FinishReason::Stop)
            })
        ));
    }

    #[test]
    fn provider_error_fixture_is_normalized() {
        let events = decode_fixture(
            AdapterKind::AnthropicMessages,
            include_str!("fixtures/provider_error.json"),
        );
        assert!(
            matches!(&events[0], StreamEvent::Failed(error) if error.message == "Try again" && error.kind.as_deref() == Some("overloaded_error"))
        );
    }

    #[test]
    fn effort_is_sent_in_each_protocols_field() {
        for (kind, field, expected) in [
            (
                AdapterKind::OpenaiChatCompletions,
                "reasoning_effort",
                json!("none"),
            ),
            (
                AdapterKind::OpenaiResponses,
                "reasoning",
                json!({"effort":"none"}),
            ),
            (
                AdapterKind::AnthropicMessages,
                "output_config",
                json!({"effort":"none"}),
            ),
        ] {
            let mut request = request(vec![ChatMessage::user("Hi")]);
            let body = kind.adapter().encode_request(&request);
            assert!(body.get(field).is_none(), "{field}");
            request.effort = Some(Effort::Off);
            assert_eq!(kind.adapter().encode_request(&request)[field], expected);
        }
    }

    #[test]
    fn thinking_is_requested_in_each_protocols_field() {
        let mut request = request(vec![ChatMessage::user("Hi")]);
        request.show_thinking = true;
        request.effort = Some(Effort::High);
        request.model = "gemini-3-pro".into();

        let body = AnthropicAdapter.encode_request(&request);
        assert_eq!(
            body["thinking"],
            json!({"type":"adaptive","display":"summarized"})
        );
        let body = ResponsesAdapter.encode_request(&request);
        assert_eq!(body["reasoning"], json!({"effort":"high","summary":"auto"}));

        let config = |body: &Value| body["extra_body"]["google"]["thinking_config"].clone();
        let body = OpenAiAdapter.encode_request(&request);
        assert_eq!(
            config(&body),
            json!({"include_thoughts":true,"thinking_level":"high"})
        );
        assert!(body.get("reasoning_effort").is_none());

        request.model = "gemini-2.5-flash".into();
        assert_eq!(
            config(&OpenAiAdapter.encode_request(&request)),
            json!({"include_thoughts":true,"thinking_budget":24576})
        );
        request.effort = Some(Effort::Max);
        let body = OpenAiAdapter.encode_request(&request);
        assert_eq!(body["reasoning_effort"], "max");
        assert!(body.get("extra_body").is_none());

        request.show_thinking = false;
        for kind in [
            AdapterKind::AnthropicMessages,
            AdapterKind::OpenaiResponses,
            AdapterKind::OpenaiChatCompletions,
        ] {
            let body = kind.adapter().encode_request(&request);
            assert!(body.get("thinking").is_none() && body.get("extra_body").is_none());
            assert!(body["reasoning"].get("summary").is_none());
        }
    }

    /// Streams the parts and returns the thinking and the answer.
    fn separate_thoughts(parts: &[&str]) -> (String, String) {
        let mut decoder = AdapterKind::OpenaiChatCompletions.stream_decoder();
        decoder.separate_thought_tags();
        let mut events = Vec::new();
        for part in parts {
            let chunk = json!({"choices":[{"index":0,"delta":{"content":part}}]});
            events.extend(decoder.decode_event(&chunk.to_string()));
        }
        events.extend(decoder.finish());
        let (mut thinking, mut answer) = (String::new(), String::new());
        for event in events {
            match event {
                StreamEvent::ReasoningDelta(text) => thinking.push_str(&text),
                StreamEvent::TextDelta(text) => answer.push_str(&text),
                _ => {}
            }
        }
        (thinking, answer)
    }

    #[test]
    fn thought_tags_are_separated_from_the_answer() {
        for (text, thinking, answer) in [
            ("<thought>a < b é</thought>\n\nYes", "a < b é", "Yes"),
            (
                "<thought>one</thought><thought>two</thought>Yes",
                "one\n\ntwo",
                "Yes",
            ),
            ("Use <thought>x</thought>", "", "Use <thought>x</thought>"),
            (
                "<thought>a</thought>See <thought>b</thought>",
                "a",
                "See <thought>b</thought>",
            ),
            ("  indented", "", "  indented"),
            ("<thou", "", "<thou"),
            ("<thought>cut off</tho", "cut off</tho", ""),
        ] {
            let expected = (thinking.to_owned(), answer.to_owned());
            assert_eq!(separate_thoughts(&[text]), expected, "{text}");
            let characters: Vec<_> = text.split_inclusive(|_| true).collect();
            assert_eq!(separate_thoughts(&characters), expected, "{text}");
            for (split, _) in text.char_indices() {
                let (first, second) = text.split_at(split);
                assert_eq!(separate_thoughts(&[first, second]), expected, "{text}");
            }
        }
    }

    #[test]
    fn openai_request_omits_empty_tools_and_unset_options() {
        let body = AdapterKind::OpenaiChatCompletions
            .adapter()
            .encode_request(&request(Vec::new()));

        for key in [
            "tools",
            "tool_choice",
            "max_tokens",
            "temperature",
            "stop",
            "stream_options",
            "cache_control",
        ] {
            assert!(body.get(key).is_none(), "unexpected key: {key}");
        }
    }

    #[test]
    fn anthropic_default_request_omits_unset_options() {
        let body = AdapterKind::AnthropicMessages
            .adapter()
            .encode_request(&request(Vec::new()));

        assert_eq!(body["max_tokens"], FALLBACK_MAX_TOKENS);
        for key in ["temperature", "stop_sequences", "cache_control"] {
            assert!(body.get(key).is_none(), "unexpected key: {key}");
        }
    }

    #[test]
    fn anthropic_cache_ends_before_transient_notes_and_at_the_last_message() {
        let note = ChatMessage {
            transient: true,
            ..ChatMessage::assistant("Image list")
        };
        let mut request = request(vec![
            ChatMessage::system("Be brief"),
            ChatMessage::user("Hi"),
            ChatMessage::assistant("Hello"),
            note,
            ChatMessage::user("Next"),
        ]);
        request.cache_prompt = true;
        let marked = |request: &ChatRequest| {
            let body = AdapterKind::AnthropicMessages
                .adapter()
                .encode_request(request);
            body["messages"]
                .as_array()
                .unwrap()
                .iter()
                .map(|message| message["content"][0].get("cache_control").is_some())
                .collect::<Vec<_>>()
        };
        assert_eq!(marked(&request), [false, true, false, true]);

        request.messages[3].transient = false;
        assert_eq!(marked(&request), [false, false, false, true]);
        request.cache_prompt = false;
        assert_eq!(marked(&request), [false; 4]);
    }

    #[test]
    fn usage_counts_cached_tokens_as_input() {
        let mut usage = Usage::default();
        let mut decoder = AdapterKind::AnthropicMessages.stream_decoder();
        for payload in [
            r#"{"type":"message_start","message":{"usage":{"input_tokens":10,"cache_read_input_tokens":80,"cache_creation_input_tokens":10,"output_tokens":1}}}"#,
            r#"{"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":7}}"#,
        ] {
            for event in decoder.decode_event(payload) {
                if let StreamEvent::Usage(later) = event {
                    usage.update(later);
                }
            }
        }
        let expected = Usage {
            input_tokens: Some(100),
            cached_input_tokens: Some(80),
            output_tokens: Some(7),
            ..Default::default()
        };
        assert_eq!(usage, expected);

        let events = AdapterKind::OpenaiChatCompletions.adapter().decode_event(
            r#"{"choices":[],"usage":{"prompt_tokens":100,"completion_tokens":7,"prompt_tokens_details":{"cached_tokens":80}}}"#,
        );
        assert_eq!(events, [StreamEvent::Usage(expected)]);
    }

    #[test]
    fn reasoning_and_cost_are_read_from_each_format() {
        let read = |kind: AdapterKind, value| {
            let usage = kind.adapter().decode_usage(&value);
            (usage.output_tokens, usage.reasoning_tokens, usage.cost)
        };
        for (value, expected) in [
            (
                json!({"prompt_tokens":10,"completion_tokens":15,"total_tokens":25,
                    "completion_tokens_details":{"reasoning_tokens":5},"cost":0.5}),
                (Some(15), Some(5), Some(0.5)),
            ),
            (
                json!({"prompt_tokens":758,"completion_tokens":102,"total_tokens":1725}),
                (Some(967), Some(865), None),
            ),
            (
                json!({"prompt_tokens":10,"completion_tokens":5,"total_tokens":35,
                    "completion_tokens_details":{"reasoning_tokens":20}}),
                (Some(25), Some(20), None),
            ),
            (
                json!({"prompt_tokens":1,"completion_tokens":1,"total_tokens":2,"cost":0.25,
                    "is_byok":true,"cost_details":{"upstream_inference_cost":1.0}}),
                (Some(1), None, Some(1.25)),
            ),
        ] {
            assert_eq!(read(AdapterKind::OpenaiChatCompletions, value), expected);
        }
        let value = json!({"input_tokens":1,"output_tokens":9,
            "output_tokens_details":{"thinking_tokens":4}});
        assert_eq!(
            read(AdapterKind::AnthropicMessages, value),
            (Some(9), Some(4), None)
        );
        let value = json!({"input_tokens":1,"output_tokens":9,"cost":0.5,
            "output_tokens_details":{"reasoning_tokens":4}});
        assert_eq!(
            read(AdapterKind::OpenaiResponses, value),
            (Some(9), Some(4), Some(0.5))
        );
    }

    #[test]
    fn anthropic_tool_call_omits_empty_text_block() {
        let message = ChatMessage::assistant("").with_tool_calls(vec![ToolCall {
            id: "call_1".into(),
            name: "lookup".into(),
            arguments: "{}".into(),
        }]);
        let body = AdapterKind::AnthropicMessages
            .adapter()
            .encode_request(&request(vec![message]));
        let content = body
            .pointer("/messages/0/content")
            .unwrap()
            .as_array()
            .unwrap();

        assert_eq!(content.len(), 1);
        assert_eq!(content[0]["type"], "tool_use");
    }

    #[test]
    fn normal_anthropic_sequence_has_no_failures() {
        let fixture = concat!(
            "{\"type\":\"message_start\",\"message\":{\"usage\":{\"input_tokens\":1,\"output_tokens\":0}}}\n",
            "{\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n",
            "{\"type\":\"ping\"}\n",
            "{\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"hi\"}}\n",
            "{\"type\":\"content_block_stop\",\"index\":0}\n",
            "{\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"},\"usage\":{\"output_tokens\":1}}\n",
            "{\"type\":\"message_stop\"}"
        );
        let events = decode_fixture(AdapterKind::AnthropicMessages, fixture);
        assert!(!events
            .iter()
            .any(|event| matches!(event, StreamEvent::Failed(_))));
    }

    #[test]
    fn openai_decoder_skips_empty_payloads() {
        let mut adapter = AdapterKind::OpenaiChatCompletions.stream_decoder();
        assert!(adapter.decode_event("  \t").is_empty());
    }

    #[test]
    fn openai_decoder_preserves_raw_errors() {
        let mut adapter = AdapterKind::OpenaiChatCompletions.stream_decoder();
        assert!(
            matches!(adapter.decode_event("upstream unavailable").as_slice(), [StreamEvent::Failed(error)] if error.message == "upstream unavailable")
        );
    }

    #[test]
    fn openai_finish_reason_does_not_complete_before_usage() {
        let mut adapter = AdapterKind::OpenaiChatCompletions.stream_decoder();
        let finish = adapter.decode_event(r#"{"choices":[{"delta":{},"finish_reason":"stop"}]}"#);
        let usage = adapter.decode_event(r#"{"choices":[],"usage":{"total_tokens":3}}"#);

        assert!(!finish
            .iter()
            .any(|event| matches!(event, StreamEvent::Completed { .. })));
        assert!(usage.iter().any(|event| matches!(
            event,
            StreamEvent::Usage(Usage {
                total_tokens: Some(3),
                ..
            })
        )));
        assert!(matches!(
            adapter.decode_event("[DONE]").as_slice(),
            [StreamEvent::Completed { .. }]
        ));
    }
    #[test]
    fn openai_completion_extracts_content_array_images() {
        let adapter = AdapterKind::OpenaiChatCompletions.adapter();
        let payload = json!({
            "choices": [{
                "message": {
                    "role": "assistant",
                    "content": [
                        {"type": "text", "text": "Rendered"},
                        {
                            "type": "image_url",
                            "image_url": {"url": "data:image/png;base64,AAAA"},
                            "alt": "chart"
                        }
                    ]
                },
                "finish_reason": "stop"
            }]
        })
        .to_string();
        let result = adapter.decode_completion(&payload).expect("completion");
        assert_eq!(result.content, "Rendered");
        assert_eq!(result.images.len(), 1);
        assert_eq!(result.images[0].mime_type, "image/png");
        assert_eq!(result.images[0].data, "AAAA");
        assert_eq!(result.images[0].alt.as_deref(), Some("chart"));
    }

    #[test]
    fn openai_completion_accepts_image_only_content_array() {
        let adapter = AdapterKind::OpenaiChatCompletions.adapter();
        let payload = json!({
            "choices": [{
                "message": {
                    "content": [{"type": "image_url", "image_url": "data:image/png;base64,BBBB"}]
                }
            }]
        })
        .to_string();
        let result = adapter.decode_completion(&payload).expect("completion");
        assert!(result.content.is_empty());
        assert_eq!(result.images.len(), 1);
        assert_eq!(result.images[0].data, "BBBB");
    }

    #[test]
    fn openai_stream_content_array_emits_text_and_image_events() {
        let payload = json!({
            "choices": [{
                "delta": {
                    "content": [
                        {"type": "text", "text": "Hi"},
                        {"type": "image_url", "image_url": {"url": "data:image/png;base64,AAAA"}}
                    ]
                }
            }]
        })
        .to_string();
        let events = AdapterKind::OpenaiChatCompletions
            .adapter()
            .decode_event(&payload);
        assert!(
            matches!(events.as_slice(), [StreamEvent::TextDelta(text), StreamEvent::Image(image)]
                if text == "Hi" && image.data == "AAAA" && image.mime_type == "image/png"),
            "{events:?}"
        );
    }

    #[test]
    fn anthropic_completion_and_stream_extract_image_blocks() {
        let adapter = AdapterKind::AnthropicMessages.adapter();
        let payload = json!({
            "content": [
                {"type": "text", "text": "Done"},
                {
                    "type": "image",
                    "source": {
                        "type": "base64",
                        "media_type": "image/png",
                        "data": "CCCC"
                    },
                    "alt": "diagram"
                }
            ],
            "stop_reason": "end_turn"
        })
        .to_string();
        let result = adapter.decode_completion(&payload).expect("completion");
        assert_eq!(result.content, "Done");
        assert_eq!(result.images.len(), 1);
        assert_eq!(result.images[0].data, "CCCC");
        assert_eq!(result.images[0].alt.as_deref(), Some("diagram"));

        let start = json!({
            "type": "content_block_start",
            "index": 0,
            "content_block": {
                "type": "image",
                "source": {
                    "type": "base64",
                    "media_type": "image/png",
                    "data": "DDDD"
                }
            }
        })
        .to_string();
        let events = adapter.decode_event(&start);
        assert!(
            matches!(events.as_slice(), [StreamEvent::Image(image)] if image.data == "DDDD"),
            "{events:?}"
        );
    }
}

//! Anthropic's Messages API.

use serde_json::{json, Value};

use super::{
    image_label, missing_content, provider_error, stream_error, ProviderAdapter, StreamState,
    FALLBACK_MAX_TOKENS,
};
use crate::api::neutral::{
    ChatCompletionResult, ChatMessage, ChatRequest, FinishReason, Replay, Role, StreamEvent,
    ToolCallDelta, Usage,
};
use crate::core::image::ImageAttachment;
use crate::core::user_attachments::{MediaFile, MediaKind};

pub(super) struct AnthropicBlock {
    content: Value,
    partial_input: Option<String>,
    closed: bool,
}

pub(super) struct AnthropicAdapter;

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
        if let Some((field, key)) = &request.routing_key {
            body[field.as_str()] = json!(key);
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
fn anthropic_usage(usage: &Value) -> Usage {
    let count = |name: &str| usage.get(name).and_then(Value::as_u64);
    let cached_input_tokens = count("cache_read_input_tokens");
    let cache_write_tokens = count("cache_creation_input_tokens");
    Usage {
        input_tokens: count("input_tokens").map(|uncached| {
            uncached + cached_input_tokens.unwrap_or(0) + cache_write_tokens.unwrap_or(0)
        }),
        cached_input_tokens,
        cache_write_tokens,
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

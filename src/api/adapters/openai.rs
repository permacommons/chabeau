//! OpenAI's Chat Completions API, which most providers offer.

use std::collections::BTreeMap;

use serde::Deserialize;
use serde_json::{json, Value};

use super::gemini::{gemini_thinking_config, ThoughtTags};
use super::{
    error_object, image_from_content_part, image_label, missing_content, provider_error,
    reported_cost, stream_error, ProviderAdapter, StreamState,
};
use crate::api::neutral::{
    fallback_call_id, ChatCompletionResult, ChatRequest, FinishReason, Replay, Role, StreamEvent,
    ToolCallDelta, Usage,
};
use crate::core::image::ImageAttachment;
use crate::core::user_attachments::{MediaFile, MediaKind};

/// Tells the tool calls of an OpenAI-style stream apart.
#[derive(Default)]
pub(super) struct OpenAiCalls {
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
pub(super) struct OpenAiReasoning {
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

pub(super) struct OpenAiAdapter;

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

fn openai_images(images: &[ImageAttachment]) -> impl Iterator<Item = Value> + '_ {
    images.iter().flat_map(|image| {
        [
            json!({"type":"text","text":image_label(image)}),
            json!({"type":"image_url","image_url":{"url":image.to_data_uri()}}),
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

fn openai_tool_images_message(images: &[ImageAttachment]) -> Value {
    let mut content = vec![
        json!({"type":"text","text":"[System-added: images returned by the tool calls above.]"}),
    ];
    content.extend(openai_images(images));
    json!({"role":"user","content":content})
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

/// Ends a cached prefix at the last message with text, except for tool results.
fn mark_cache_end(messages: &mut [Value]) {
    let content = messages.iter_mut().rev().find_map(|message| {
        let has_text = match &message["content"] {
            Value::String(text) => !text.is_empty(),
            content => content
                .as_array()
                .and_then(|parts| parts.last())
                .is_some_and(|part| part["type"] == "text"),
        };
        (has_text && message["role"] != "tool").then(|| &mut message["content"])
    });
    let Some(content) = content else {
        return;
    };
    if content.is_string() {
        *content = json!([{"type":"text","text":content.take()}]);
    }
    if let Some(part) = content.as_array_mut().and_then(|parts| parts.last_mut()) {
        part["cache_control"] = json!({"type":"ephemeral"});
    }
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
        let mut marked_history = false;
        for m in &request.messages {
            if request.cache_prompt && m.transient && !marked_history {
                marked_history = true;
                mark_cache_end(&mut messages);
            }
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
        // For Claude, a field of the request ends the cached prefix at the last message,
        // including tool results. It is only known to work with Claude.
        let is_claude = request.model.contains("claude");
        if request.cache_prompt && !is_claude {
            mark_cache_end(&mut messages);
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
        if request.cache_prompt && is_claude {
            body["cache_control"] = json!({"type":"ephemeral"});
        }
        if let Some((field, key)) = &request.routing_key {
            body[field.as_str()] = json!(key);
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
        cache_write_tokens: usage["prompt_tokens_details"]["cache_write_tokens"].as_u64(),
        output_tokens,
        reasoning_tokens,
        total_tokens,
        cost: reported_cost(usage),
    }
}

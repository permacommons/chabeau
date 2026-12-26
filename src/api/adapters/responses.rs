//! OpenAI's Responses API, which other providers offer as well.

use std::collections::BTreeMap;

use crate::core::user_attachments::MediaKind;
use serde_json::{json, Value};

use super::{
    image_label, missing_content, provider_error, reported_cost, stream_error, ProviderAdapter,
    StreamState,
};
use crate::api::neutral::{
    ChatCompletionResult, ChatMessage, ChatRequest, FinishReason, Replay, Role, StreamEvent,
    ToolCallDelta, Usage,
};

/// The API rejects limits below this.
const MIN_OUTPUT_TOKENS: i64 = 16;

pub(super) struct ResponsesAdapter;

#[derive(Default)]
pub(super) struct ResponsesStream {
    /// Finished output items by their position in the response.
    items: BTreeMap<u64, Value>,
    /// Position of the item that the last text came from.
    text_item: Option<u64>,
    refused: bool,
    /// Whether the last text was reasoning.
    after_reasoning: bool,
}

impl ResponsesStream {
    /// A response can contain several messages, such as a remark before the answer.
    fn text(&mut self, event: &Value) -> Vec<StreamEvent> {
        let Some(delta) = event["delta"].as_str().filter(|delta| !delta.is_empty()) else {
            return Vec::new();
        };
        let item = event["output_index"].as_u64().unwrap_or(0);
        let previous = self.text_item.replace(item);
        self.after_reasoning = false;
        let separator = if previous.is_some_and(|previous| previous != item) {
            "\n\n"
        } else {
            ""
        };
        vec![StreamEvent::TextDelta(format!("{separator}{delta}"))]
    }

    fn finish(&mut self, response: &Value) -> Vec<StreamEvent> {
        let stream = std::mem::take(self);
        let mut items: Vec<Value> = stream.items.into_values().collect();
        if items.is_empty() {
            items = output_items(response).cloned().collect();
        }
        let mut out = Vec::new();
        if response["usage"].is_object() {
            out.push(StreamEvent::Usage(usage(&response["usage"])));
        }
        let mut reason = finish_reason(response, stream.refused);
        // An incomplete response can contain unfinished calls.
        if reason == "stop" {
            for (index, item) in (0..).zip(&items) {
                if item["type"] != "function_call" {
                    continue;
                }
                let (Some(id), Some(name), Some(arguments)) = (
                    item["call_id"].as_str(),
                    item["name"].as_str(),
                    item["arguments"].as_str(),
                ) else {
                    return vec![stream_error("The response contains an invalid tool call.")];
                };
                reason = "tool_calls";
                out.push(StreamEvent::ToolCallDelta(ToolCallDelta {
                    index,
                    id: Some(id.to_owned()),
                    name: Some(name.to_owned()),
                    arguments: Some(arguments.to_owned()),
                }));
            }
        }
        if reason == "tool_calls" {
            out.push(StreamEvent::Replay(Replay::ResponseItems(items)));
        }
        out.push(StreamEvent::Completed {
            finish_reason: Some(FinishReason::parse(reason)),
        });
        out
    }
}

fn output_items(response: &Value) -> impl Iterator<Item = &Value> {
    response["output"].as_array().into_iter().flatten()
}

/// Why a response without tool calls ended, in the terms of Chat Completions.
fn finish_reason(response: &Value, refused: bool) -> &str {
    if response["status"] == "incomplete" {
        match response["incomplete_details"]["reason"].as_str() {
            Some("max_output_tokens") => "length",
            Some(reason) => reason,
            None => "incomplete",
        }
    } else if refused {
        "content_filter"
    } else {
        "stop"
    }
}

fn usage(usage: &Value) -> Usage {
    Usage {
        input_tokens: usage["input_tokens"].as_u64(),
        cached_input_tokens: usage["input_tokens_details"]["cached_tokens"].as_u64(),
        output_tokens: usage["output_tokens"].as_u64(),
        reasoning_tokens: usage["output_tokens_details"]["reasoning_tokens"].as_u64(),
        total_tokens: usage["total_tokens"].as_u64(),
        cost: reported_cost(usage),
    }
}

fn input_items(message: &ChatMessage) -> Vec<Value> {
    if let Some(Replay::ResponseItems(items)) = &message.replay {
        return items.clone();
    }
    if message.role == Role::Tool {
        return vec![json!({
            "type": "function_call_output",
            "call_id": message.tool_call_id.as_deref().unwrap_or_default(),
            "output": content_with_attachments(message),
        })];
    }
    let mut items = Vec::new();
    if !message.content.is_empty() || message.tool_calls.is_empty() {
        items.push(json!({
            "type": "message",
            "role": message.role.as_str(),
            "content": content_with_attachments(message),
        }));
    }
    items.extend(message.tool_calls.iter().map(|call| {
        json!({
            "type": "function_call",
            "call_id": call.id,
            "name": call.name,
            "arguments": call.arguments,
        })
    }));
    items
}

/// Plain text if there are no attachments. They come before the text of a user, and
/// after that of a tool.
fn content_with_attachments(message: &ChatMessage) -> Value {
    if message.images.is_empty() && message.media.is_empty() {
        return json!(message.content);
    }
    let text = json!({"type":"input_text","text":message.content});
    let mut parts = Vec::new();
    if message.role == Role::Tool {
        parts.push(text.clone());
    }
    for image in &message.images {
        parts.push(json!({"type":"input_text","text":image_label(image)}));
        parts.push(json!({"type":"input_image","detail":"auto","image_url":image.to_data_uri()}));
    }
    for file in &message.media {
        let data = file.to_data_uri();
        parts.push(json!({"type":"input_text","text":format!("{}:", file.label)}));
        parts.push(match file.kind {
            MediaKind::Pdf => json!({"type":"input_file","filename":file.name,"file_data":data}),
            MediaKind::Audio => json!({"type":"input_audio","audio_url":data}),
            MediaKind::Video => json!({"type":"input_video","video_url":data}),
        });
    }
    if message.role != Role::Tool {
        parts.push(text);
    }
    json!(parts)
}

impl ProviderAdapter for ResponsesAdapter {
    fn endpoint(&self) -> &'static str {
        "responses"
    }

    fn encode_request(&self, request: &ChatRequest) -> Value {
        let input: Vec<Value> = request.messages.iter().flat_map(input_items).collect();
        let mut body = json!({
            "model": request.model,
            "input": input,
            "stream": request.stream,
            // Responses are kept on the server unless this is off. Reasoning then
            // has to be returned in encrypted form to be sent back.
            "store": false,
            "include": ["reasoning.encrypted_content"],
        });
        if !request.tools.is_empty() {
            let tools = request.tools.iter().map(|tool| {
                let mut value = json!({
                    "type": "function",
                    "name": tool.name,
                    "parameters": tool.input_schema,
                    // By default, the API makes optional parameters required.
                    "strict": false,
                });
                if let Some(description) = &tool.description {
                    value["description"] = json!(description);
                }
                value
            });
            body["tools"] = tools.collect();
        }
        if let Some(max_tokens) = request.max_tokens {
            body["max_output_tokens"] = json!(max_tokens.max(MIN_OUTPUT_TOKENS));
        }
        if request.cache_prompt {
            body["cache_control"] = json!({"type":"ephemeral"});
        }
        if let Some(effort) = request.effort {
            body["reasoning"] = json!({"effort":effort.as_str()});
        }
        if request.show_thinking {
            body["reasoning"]["summary"] = json!("auto");
        }
        // `stop` is left out because the API has no such field, and `temperature`
        // because reasoning models reject it.
        body
    }

    fn finish_stream(&self, _state: &mut StreamState) -> Vec<StreamEvent> {
        vec![stream_error(
            "The response stream ended before the response was complete.",
        )]
    }

    fn decode_usage(&self, value: &Value) -> Usage {
        usage(value)
    }

    fn decode_completion(&self, payload: &str) -> Result<ChatCompletionResult, String> {
        let response: Value = serde_json::from_str(payload).map_err(|err| err.to_string())?;
        if response["error"].is_object() {
            return Err(provider_error(&response, payload).message);
        }
        let mut refused = false;
        let mut messages = Vec::new();
        for item in output_items(&response).filter(|item| item["type"] == "message") {
            let mut text = String::new();
            for part in item["content"].as_array().into_iter().flatten() {
                refused |= part["type"] == "refusal";
                let fragment = part["text"].as_str().or_else(|| part["refusal"].as_str());
                text.push_str(fragment.unwrap_or_default());
            }
            if !text.is_empty() {
                messages.push(text);
            }
        }
        let finish_reason = finish_reason(&response, refused);
        if messages.is_empty() {
            return Err(missing_content(&json!(finish_reason)));
        }
        Ok(ChatCompletionResult {
            content: messages.join("\n\n"),
            images: Vec::new(),
            finish_reason: Some(finish_reason.to_owned()),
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
        let Ok(event) = serde_json::from_str::<Value>(payload) else {
            return vec![stream_error(payload)];
        };
        let stream = &mut state.responses;
        match event["type"].as_str().unwrap_or_default() {
            "response.output_text.delta" => stream.text(&event),
            "response.refusal.delta" => {
                stream.refused = true;
                stream.text(&event)
            }
            // The text may never follow, because it has to be requested.
            "response.output_item.added" if event["item"]["type"] == "reasoning" => {
                vec![StreamEvent::ReasoningDelta(String::new())]
            }
            "response.reasoning_summary_part.added" if stream.after_reasoning => {
                vec![StreamEvent::ReasoningDelta("\n\n".to_owned())]
            }
            "response.reasoning_summary_text.delta" | "response.reasoning_text.delta" => {
                let text = event["delta"].as_str().unwrap_or_default();
                stream.after_reasoning = true;
                vec![StreamEvent::ReasoningDelta(text.to_owned())]
            }
            "response.output_item.done" => {
                let next = stream.items.keys().last().map_or(0, |last| last + 1);
                let index = event["output_index"].as_u64().unwrap_or(next);
                stream.items.insert(index, event["item"].clone());
                Vec::new()
            }
            "response.completed" | "response.incomplete" => stream.finish(&event["response"]),
            "response.failed" => {
                // The event repeats the whole request, so only the error is shown.
                let error = json!({"error": event["response"]["error"]});
                vec![StreamEvent::Failed(provider_error(
                    &error,
                    &error.to_string(),
                ))]
            }
            "error" => vec![StreamEvent::Failed(provider_error(&event, payload))],
            _ if event["error"].is_object() => {
                vec![StreamEvent::Failed(provider_error(&event, payload))]
            }
            _ => Vec::new(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::adapters::AdapterKind;
    use crate::api::{Tool, ToolCall};
    use crate::core::image::ImageAttachment;

    fn request(messages: Vec<ChatMessage>) -> ChatRequest {
        ChatRequest {
            model: "model".into(),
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

    #[test]
    fn parts_of_a_reasoning_summary_are_separate_paragraphs() {
        let part = json!({"type":"response.reasoning_summary_part.added"});
        let text = |text| json!({"type":"response.reasoning_summary_text.delta","delta":text});
        let answer = json!({"type":"response.output_text.delta","delta":"Hi"});
        let events = decode(&[
            part.clone(),
            text("One"),
            part.clone(),
            text("Two"),
            answer,
            part,
            text("Three"),
        ]);
        let reasoning: Vec<_> = events
            .iter()
            .filter_map(|event| match event {
                StreamEvent::ReasoningDelta(text) => Some(text.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(reasoning, ["One", "\n\n", "Two", "Three"]);
    }

    fn encode(request: &ChatRequest) -> Value {
        ResponsesAdapter.encode_request(request)
    }

    fn decode(events: &[Value]) -> Vec<StreamEvent> {
        let mut decoder = AdapterKind::OpenaiResponses.stream_decoder();
        events
            .iter()
            .flat_map(|event| decoder.decode_event(&event.to_string()))
            .collect()
    }

    #[test]
    fn stream_with_reasoning_and_tools_is_decoded_and_sent_back_unchanged() {
        let fixture = include_str!("../fixtures/responses_stream.jsonl");
        let mut decoder = AdapterKind::OpenaiResponses.stream_decoder();
        let events: Vec<_> = fixture
            .lines()
            .flat_map(|line| decoder.decode_event(line))
            .collect();
        let call = |index, id: &str, name: &str, arguments: &str| {
            StreamEvent::ToolCallDelta(ToolCallDelta {
                index,
                id: Some(id.into()),
                name: Some(name.into()),
                arguments: Some(arguments.into()),
            })
        };
        let items: Vec<Value> = fixture
            .lines()
            .map(|line| serde_json::from_str::<Value>(line).unwrap())
            .filter(|event| event["type"] == "response.output_item.done")
            .map(|event| event["item"].clone())
            .collect();
        assert_eq!(items.len(), 4);
        assert_eq!(
            events,
            [
                StreamEvent::ReasoningDelta(String::new()),
                StreamEvent::ReasoningDelta("Two lookups".into()),
                StreamEvent::TextDelta("Let me ".into()),
                StreamEvent::TextDelta("check.".into()),
                StreamEvent::Usage(Usage {
                    input_tokens: Some(80),
                    cached_input_tokens: Some(64),
                    output_tokens: Some(40),
                    total_tokens: Some(120),
                    reasoning_tokens: Some(12),
                    cost: None,
                }),
                call(2, "call_a", "weather", r#"{"city":"Paris"}"#),
                call(3, "call_b", "clock", "{}"),
                StreamEvent::Replay(Replay::ResponseItems(items.clone())),
                StreamEvent::Completed {
                    finish_reason: Some(FinishReason::ToolCalls)
                },
            ]
        );

        let body = encode(&request(vec![
            ChatMessage::user("Hi"),
            ChatMessage {
                replay: Some(Replay::ResponseItems(items.clone())),
                ..ChatMessage::assistant("Let me check.").with_tool_calls(vec![ToolCall {
                    id: "call_a".into(),
                    name: "weather".into(),
                    arguments: "{}".into(),
                }])
            },
            ChatMessage::tool_result(Some("call_a".into()), "Sunny", false),
        ]));
        let input = body["input"].as_array().unwrap();
        assert_eq!(input[1..5], items);
        assert_eq!(
            input[5],
            json!({"type":"function_call_output","call_id":"call_a","output":"Sunny"})
        );
    }

    #[test]
    fn request_is_stateless_and_leaves_out_unset_options() {
        let body = encode(&request(vec![
            ChatMessage::system("Be brief"),
            ChatMessage::user("Hi"),
        ]));
        assert_eq!(
            body,
            json!({
                "model": "model",
                "input": [
                    {"type":"message","role":"system","content":"Be brief"},
                    {"type":"message","role":"user","content":"Hi"},
                ],
                "stream": true,
                "store": false,
                "include": ["reasoning.encrypted_content"],
            })
        );
    }

    #[test]
    fn request_options_use_supported_fields() {
        let body = encode(&ChatRequest {
            max_tokens: Some(5),
            temperature: Some(0.5),
            stop: Some(vec!["END".into()]),
            cache_prompt: true,
            tools: vec![Tool {
                name: "lookup".into(),
                description: None,
                input_schema: json!({"type":"object"}),
            }],
            ..request(vec![ChatMessage::user("Hi")])
        });
        assert_eq!(body["max_output_tokens"], 16);
        assert_eq!(body["cache_control"], json!({"type":"ephemeral"}));
        assert_eq!(
            body["tools"],
            json!([{"type":"function","name":"lookup","parameters":{"type":"object"},"strict":false}])
        );
        assert!(body.get("temperature").is_none());
        assert!(body.get("stop").is_none());
    }

    #[test]
    fn earlier_tool_calls_and_images_become_input_items() {
        let image = ImageAttachment::new("image/png", "AAAA").with_alt("chart.png");
        let body = encode(&request(vec![
            ChatMessage::assistant("Checking").with_tool_calls(vec![ToolCall {
                id: "call-1".into(),
                name: "view".into(),
                arguments: "{}".into(),
            }]),
            ChatMessage::tool_result(Some("call-1".into()), "Done", false).with_images(vec![image]),
        ]));
        assert_eq!(
            body["input"],
            json!([
                {"type":"message","role":"assistant","content":"Checking"},
                {"type":"function_call","call_id":"call-1","name":"view","arguments":"{}"},
                {"type":"function_call_output","call_id":"call-1","output":[
                    {"type":"input_text","text":"Done"},
                    {"type":"input_text","text":"chart.png:"},
                    {"type":"input_image","detail":"auto","image_url":"data:image/png;base64,AAAA"},
                ]},
            ])
        );
    }

    #[test]
    fn separate_messages_are_separate_paragraphs() {
        let delta = |index: u64, text: &str| json!({"type":"response.output_text.delta","output_index":index,"delta":text});
        let events = decode(&[delta(0, "Look"), delta(0, "ing."), delta(2, "Found it.")]);
        let text: String = events
            .iter()
            .map(|event| match event {
                StreamEvent::TextDelta(text) => text.as_str(),
                other => panic!("unexpected event: {other:?}"),
            })
            .collect();
        assert_eq!(text, "Looking.\n\nFound it.");
    }

    #[test]
    fn incomplete_responses_do_not_run_tools() {
        for (reason, expected) in [
            ("max_output_tokens", FinishReason::Length),
            ("content_filter", FinishReason::ContentFilter),
        ] {
            let events = decode(&[
                json!({"type":"response.output_item.done","output_index":0,"item":{
                    "type":"function_call","call_id":"call-1","name":"lookup","arguments":"{\"a","status":"incomplete"}}),
                json!({"type":"response.incomplete","response":{
                    "status":"incomplete","incomplete_details":{"reason":reason}}}),
            ]);
            assert_eq!(
                events,
                [StreamEvent::Completed {
                    finish_reason: Some(expected)
                }]
            );
        }
    }

    #[test]
    fn refusals_are_shown_and_reported() {
        let events = decode(&[
            json!({"type":"response.refusal.delta","output_index":0,"delta":"I can't."}),
            json!({"type":"response.completed","response":{"status":"completed","output":[]}}),
        ]);
        assert_eq!(
            events,
            [
                StreamEvent::TextDelta("I can't.".into()),
                StreamEvent::Completed {
                    finish_reason: Some(FinishReason::ContentFilter)
                },
            ]
        );
    }

    #[test]
    fn tool_calls_are_read_from_the_final_response_if_needed() {
        let item =
            json!({"type":"function_call","call_id":"call-1","name":"lookup","arguments":"{}"});
        let events = decode(&[
            json!({"type":"response.completed","response":{"status":"completed","output":[item]}}),
        ]);
        assert!(
            matches!(&events[..], [
                StreamEvent::ToolCallDelta(call),
                StreamEvent::Replay(Replay::ResponseItems(items)),
                StreamEvent::Completed { finish_reason: Some(FinishReason::ToolCalls) },
            ] if call.id.as_deref() == Some("call-1") && items == &[item]),
            "{events:?}"
        );
    }

    #[test]
    fn errors_and_interrupted_streams_fail() {
        for event in [
            json!({"type":"error","code":"server_error","message":"Try again"}),
            json!({"error":{"code":500,"message":"Try again"}}),
            json!({"type":"response.failed","response":{
                "status":"failed","instructions":"long","error":{"code":"server_error","message":"Try again"}}}),
        ] {
            let events = decode(std::slice::from_ref(&event));
            assert!(
                matches!(&events[..], [StreamEvent::Failed(error)]
                    if error.message == "Try again"
                        && !error.raw_payload.as_ref().unwrap().contains("long")),
                "{events:?}"
            );
        }
        let decoder = AdapterKind::OpenaiResponses.stream_decoder();
        assert!(matches!(&decoder.finish()[..], [StreamEvent::Failed(_)]));
    }

    #[test]
    fn completions_are_decoded() {
        let message = |part: Value| json!({"type":"message","content":[part]});
        let decode = |response: Value| ResponsesAdapter.decode_completion(&response.to_string());

        let result = decode(json!({"status":"completed","error":null,"output":[
            {"type":"reasoning","summary":[{"type":"summary_text","text":"Hm"}]},
            message(json!({"type":"output_text","text":"Looking."})),
            message(json!({"type":"output_text","text":"PONG"})),
        ]}))
        .unwrap();
        assert_eq!(result.content, "Looking.\n\nPONG");
        assert_eq!(result.finish_reason.as_deref(), Some("stop"));

        let refusal = decode(json!({"status":"completed","output":[
            message(json!({"type":"refusal","refusal":"No"}))
        ]}))
        .unwrap();
        assert_eq!(refusal.content, "No");
        assert_eq!(refusal.finish_reason.as_deref(), Some("content_filter"));

        let cut_off = json!({"status":"incomplete","output":[],
            "incomplete_details":{"reason":"max_output_tokens"}});
        assert!(decode(cut_off).unwrap_err().contains("output token limit"));

        let failed = json!({"status":"failed","output":[],"error":{"message":"Try again"}});
        assert_eq!(decode(failed).unwrap_err(), "Try again");
    }
}

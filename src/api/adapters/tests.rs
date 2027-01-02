use serde_json::json;

use super::*;
use crate::api::neutral::{fallback_call_id, ChatMessage, Effort, Replay, RoutingField, ToolCall};
use crate::core::user_attachments::MediaFile;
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
    assert!(matches!(events.as_slice(), [StreamEvent::ReasoningDelta(text)] if text == "thinking"));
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
    let as_file =
        |name: &str, data: &str| json!({"type":"file","file":{"filename":name,"file_data":data}});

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
        ..Default::default()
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
        include_str!("../fixtures/openai_stream.jsonl"),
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
            include_str!("../fixtures/anthropic_stream.jsonl"),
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
        include_str!("../fixtures/provider_error.json"),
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
        cache_write_tokens: Some(10),
        output_tokens: Some(7),
        ..Default::default()
    };
    assert_eq!(usage, expected);

    let events = AdapterKind::OpenaiChatCompletions.adapter().decode_event(
        r#"{"choices":[],"usage":{"prompt_tokens":100,"completion_tokens":7,"prompt_tokens_details":{"cached_tokens":80,"cache_write_tokens":10}}}"#,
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
    assert_eq!(result.images[0].data.as_ref(), "AAAA");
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
    assert_eq!(result.images[0].data.as_ref(), "BBBB");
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
            if text == "Hi" && image.data.as_ref() == "AAAA" && image.mime_type == "image/png"),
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
    assert_eq!(result.images[0].data.as_ref(), "CCCC");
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
        matches!(events.as_slice(), [StreamEvent::Image(image)] if image.data.as_ref() == "DDDD"),
        "{events:?}"
    );
}

#[test]
fn routing_keys_use_the_providers_field() {
    let mut request = request(vec![ChatMessage::user("Hi")]);
    let kinds = [
        AdapterKind::OpenaiChatCompletions,
        AdapterKind::OpenaiResponses,
        AdapterKind::AnthropicMessages,
    ];
    for kind in kinds {
        assert!(kind.adapter().encode_request(&request)["session_id"].is_null());
    }
    request.routing_key = Some((RoutingField::SessionId, "id".into()));
    for kind in kinds {
        assert_eq!(kind.adapter().encode_request(&request)["session_id"], "id");
    }
}

#[test]
fn chat_completions_cache_ends_before_transient_notes() {
    let note = ChatMessage {
        transient: true,
        ..ChatMessage::assistant("Images: ...")
    };
    let call = ChatMessage::assistant("").with_tool_calls(vec![ToolCall {
        id: "call-1".into(),
        name: "lookup".into(),
        arguments: "{}".into(),
    }]);
    let mut request = request(vec![
        ChatMessage::system("Be brief"),
        ChatMessage::user("Hi"),
        ChatMessage::assistant("Hello"),
        call,
        note,
        ChatMessage::user("Next"),
    ]);
    request.model = "anthropic/claude-opus-5.6".into();
    let encode = |request: &ChatRequest| {
        let adapter = AdapterKind::OpenaiChatCompletions.adapter();
        adapter.encode_request(request)
    };
    let plain = encode(&request);
    assert!(plain.get("cache_control").is_none());

    request.cache_prompt = true;
    let mut marked = encode(&request);
    let marker = json!({"type":"ephemeral"});
    assert_eq!(marked["cache_control"], marker);
    assert_eq!(
        marked["messages"][2]["content"],
        json!([{"type":"text","text":"Hello","cache_control":marker}])
    );
    marked["messages"][2]["content"] = json!("Hello");
    assert_eq!(marked["messages"], plain["messages"]);

    // In the first turn, only the system prompt comes before the note.
    request.messages.drain(1..4);
    let first = encode(&request);
    assert_eq!(first["messages"][0]["content"][0]["cache_control"], marker);

    // Other models need a marker in the last message.
    request.model = "qwen/qwen4-max".into();
    let other = encode(&request);
    assert!(other.get("cache_control").is_none());
    for index in [0, 2] {
        let content = &other["messages"][index]["content"];
        assert_eq!(content[0]["cache_control"], marker);
    }
}

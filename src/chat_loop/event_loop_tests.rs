use super::*;
use crate::app::actions::{
    apply_action, apply_actions, AppAction, AppActionContext, AppActionDispatcher,
    AppActionEnvelope, AppCommand, InputAction, StreamingAction,
};
use crate::app::{ActivityKind, App};
use crate::core::message::{Message, TranscriptRole};
use crate::ui::theme::Theme;
use std::time::{Duration, Instant};
use tokio::runtime::Runtime;

const TERM_WIDTH: u16 = 80;
const TERM_HEIGHT: u16 = 24;

mod test_helpers {
    use super::*;

    pub(super) fn default_context() -> AppActionContext {
        AppActionContext {
            term_width: TERM_WIDTH,
            term_height: TERM_HEIGHT,
        }
    }
}

use test_helpers::default_context;

fn setup_service() -> (
    ChatStreamService,
    tokio::sync::mpsc::UnboundedReceiver<(StreamMessage, u64)>,
) {
    ChatStreamService::new()
}

fn setup_app() -> App {
    App::new_test_app(Theme::dark_default(), true, true)
}

#[tokio::test]
async fn anthropic_continuation_replays_signed_blocks_and_marks_tool_failure() {
    use crate::utils::test_utils::mock_json_http;
    use serde_json::json;

    let (base_url, initial_server) = mock_json_http("text/event-stream", concat!(
        "data: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"thinking\",\"thinking\":\"\",\"signature\":\"\"}}\n\n",
        "data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"thinking_delta\",\"thinking\":\"keep \"}}\n\n",
        "data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"thinking_delta\",\"thinking\":\"spacing\"}}\n\n",
        "data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"signature_delta\",\"signature\":\"signed\"}}\n\n",
        "data: {\"type\":\"content_block_stop\",\"index\":0}\n\n",
        "data: {\"type\":\"content_block_start\",\"index\":1,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n",
        "data: {\"type\":\"content_block_delta\",\"index\":1,\"delta\":{\"type\":\"text_delta\",\"text\":\"Looking up\"}}\n\n",
        "data: {\"type\":\"content_block_stop\",\"index\":1}\n\n",
        "data: {\"type\":\"content_block_start\",\"index\":2,\"content_block\":{\"type\":\"redacted_thinking\",\"data\":\"opaque\"}}\n\n",
        "data: {\"type\":\"content_block_stop\",\"index\":2}\n\n",
        "data: {\"type\":\"content_block_start\",\"index\":3,\"content_block\":{\"type\":\"tool_use\",\"id\":\"toolu_1\",\"name\":\"missing_tool\",\"input\":{}}}\n\n",
        "data: {\"type\":\"content_block_delta\",\"index\":3,\"delta\":{\"type\":\"input_json_delta\",\"partial_json\":\"{\\\"q\\\":1}\"}}\n\n",
        "data: {\"type\":\"content_block_stop\",\"index\":3}\n\n",
        "data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"tool_use\"}}\n\n",
        "data: {\"type\":\"message_stop\"}\n\n",
    )).await;
    let mut app = setup_app();
    app.session = crate::app::session::SessionContext::for_test("anthropic", "claude");
    app.session.base_url = base_url;
    // The mock servers don't answer a lookup of the model's limit.
    app.session.provider_protocol.max_output_tokens = Some(1024);
    app.session.mcp_init.complete = true;
    let Some(AppCommand::SpawnStream(params)) = apply_action(
        &mut app,
        StreamingAction::SubmitMessage {
            message: "Look it up".into(),
        }
        .into(),
        default_context(),
    ) else {
        panic!("expected initial stream")
    };
    let stream_id = params.stream_id;
    let (service, mut stream_rx) = setup_service();
    let (action_tx, mut action_rx) = mpsc::unbounded_channel();
    let dispatcher = AppActionDispatcher::new(action_tx);
    service.spawn_stream(params);
    let mut commands = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            process_stream_updates(
                &dispatcher,
                &mut stream_rx,
                TERM_WIDTH,
                TERM_HEIGHT,
                stream_id,
            );
            let commands =
                apply_actions(&mut app, std::iter::from_fn(|| action_rx.try_recv().ok()));
            if !commands.is_empty() {
                break commands;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("expected tool continuation");
    let AppCommand::SpawnStream(mut params) = commands.pop().unwrap() else {
        panic!("expected continuation stream")
    };

    let (base_url, continuation_server) =
        mock_json_http("text/event-stream", "data: {\"type\":\"message_stop\"}\n\n").await;
    params.base_url = base_url;
    service.spawn_stream(params);
    let (_, mut initial_body) = initial_server.await.unwrap();
    let (_, mut body) = tokio::time::timeout(Duration::from_secs(5), continuation_server)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(body["max_tokens"], 1024);
    // Cache markers move to the newest message and are not part of the content.
    for body in [&mut initial_body, &mut body] {
        let last = body["messages"].as_array_mut().unwrap().last_mut().unwrap();
        let block = last["content"].as_array_mut().unwrap().last_mut().unwrap();
        assert!(block
            .as_object_mut()
            .unwrap()
            .remove("cache_control")
            .is_some());
    }
    let initial_messages = initial_body["messages"].as_array().unwrap();
    let messages = body["messages"].as_array().unwrap();
    let followup = &messages[messages.len() - 2..];
    assert_eq!(
        (
            &followup[0]["content"],
            &followup[1]["content"][0]["is_error"]
        ),
        (
            &json!([
                {"type":"thinking","thinking":"keep spacing","signature":"signed"},
                {"type":"text","text":"Looking up"},
                {"type":"redacted_thinking","data":"opaque"},
                {"type":"tool_use","id":"toolu_1","name":"missing_tool","input":{"q":1}}
            ]),
            &json!(true)
        )
    );
    assert_eq!(&messages[..messages.len() - 2], initial_messages);
    assert_eq!(body["system"], initial_body["system"]);
    assert_eq!(body["tools"], initial_body["tools"]);
    assert_eq!(followup[1]["content"][0]["tool_use_id"], "toolu_1");
    assert!(app
        .ui
        .messages
        .iter()
        .any(|message| message.content == "Looking up"));
    assert!(app
        .ui
        .messages
        .iter()
        .all(|message| !message.content.contains("keep spacing")));
}

#[test]
fn openai_tool_rounds_keep_reasoning_until_the_next_user_message() {
    use crate::api::neutral::Replay;
    use crate::api::ToolCallDelta;
    use serde_json::json;

    let mut app = setup_app();
    app.session.mcp_init.complete = true;
    let submit = |app: &mut App, message: &str| {
        let action = StreamingAction::SubmitMessage {
            message: message.into(),
        };
        match apply_action(app, action.into(), default_context()) {
            Some(AppCommand::SpawnStream(params)) => params,
            _ => panic!("expected a stream"),
        }
    };
    let mut params = submit(&mut app, "Look it up");

    // The provider reuses its call id, so the second one has to be renamed.
    for round in 1..=2 {
        let stream_id = params.stream_id;
        let actions = [
            StreamingAction::AppendResponseChunk {
                content: format!("Step {round}"),
                stream_id,
            },
            StreamingAction::StreamToolCallDelta {
                delta: ToolCallDelta {
                    index: 0,
                    id: Some("call_0".into()),
                    name: Some("missing_tool".into()),
                    arguments: Some("{}".into()),
                },
                stream_id,
            },
            StreamingAction::StreamReplay {
                replay: Replay::ReasoningDetails(vec![
                    json!({"type":"reasoning.encrypted","data":round,"id":"call_0"}),
                ]),
                stream_id,
            },
        ];
        for action in actions {
            apply_action(&mut app, action.into(), default_context());
        }
        let done = StreamingAction::StreamCompleted { stream_id };
        let Some(AppCommand::SpawnStream(next)) =
            apply_action(&mut app, done.into(), default_context())
        else {
            panic!("expected a continuation")
        };
        params = next;
    }

    let rounds: Vec<_> = params
        .api_messages
        .iter()
        .filter(|message| !message.tool_calls.is_empty())
        .collect();
    assert_eq!(rounds.len(), 2);
    for (index, message) in rounds.into_iter().enumerate() {
        assert_eq!(message.content, format!("Step {}", index + 1));
        let id = message.tool_calls[0].id.as_str();
        assert_eq!(id, ["call_0", "call_0-2"][index]);
        assert_eq!(
            message.replay,
            Some(Replay::ReasoningDetails(vec![
                json!({"type":"reasoning.encrypted","data":index + 1,"id":id})
            ]))
        );
    }

    let params = submit(&mut app, "Thanks");
    assert!(params
        .api_messages
        .iter()
        .all(|message| message.replay.is_none()));
}

#[test]
fn tool_rounds_only_append_to_the_request() {
    use crate::api::adapters::AdapterKind;
    use crate::api::neutral::Replay;
    use crate::api::{ChatRequest, ToolCallDelta};
    use crate::core::chat_stream::StreamParams;
    use crate::core::tool_history::{
        ToolCallRecord, ToolEntry, ToolResultRecord, ToolResultStatus,
    };
    use serde_json::{json, Value};

    let encode = |params: &StreamParams| -> Value {
        params.adapter.adapter().encode_request(&ChatRequest {
            model: params.model.clone(),
            messages: params.api_messages.clone(),
            stream: true,
            tools: params.tools.clone(),
            max_tokens: Some(1024),
            temperature: None,
            stop: None,
            cache_prompt: false,
            include_usage: false,
            media_as_files: false,
            effort: params.effort,
            show_thinking: false,
        })
    };

    for adapter in [
        AdapterKind::OpenaiChatCompletions,
        AdapterKind::AnthropicMessages,
    ] {
        let mut app = setup_app();
        app.session.mcp_init.complete = true;
        app.session.provider_protocol.adapter = adapter;
        app.config.builtin_tools.enabled = vec!["read_file".into()];
        let earlier_call = ToolCallRecord {
            id: "earlier".into(),
            name: "lookup".into(),
            arguments: "{}".into(),
            provider: app.session.provider_name.clone(),
        };
        let earlier_result = ToolResultRecord {
            tool_name: "lookup".into(),
            server_name: None,
            server_id: Some("alpha".into()),
            status: ToolResultStatus::Success,
            failure_kind: None,
            content: "long result ".repeat(500),
            tool_call_id: Some("earlier".into()),
            files: Vec::new(),
        };
        app.ui.messages.extend([
            Message::new(TranscriptRole::User, "First question"),
            Message::tool_call("").with_tool(ToolEntry::Call(earlier_call)),
            Message::tool_result("").with_tool(ToolEntry::Result(earlier_result)),
            Message::new(TranscriptRole::Assistant, "First answer"),
        ]);

        let submit = StreamingAction::SubmitMessage {
            message: "Second question".into(),
        };
        let Some(AppCommand::SpawnStream(mut params)) =
            apply_action(&mut app, submit.into(), default_context())
        else {
            panic!("expected a stream")
        };
        let mut previous = encode(&params);
        let shortened = |body: &Value| body.to_string().matches("to read it]").count();
        assert_eq!(shortened(&previous), 1);

        for round in 1..=3 {
            let stream_id = params.stream_id;
            let id = format!("call_{round}");
            let mut actions = vec![StreamingAction::StreamToolCallDelta {
                delta: ToolCallDelta {
                    index: 0,
                    id: Some(id.clone()),
                    name: Some("missing_tool".into()),
                    arguments: Some("{}".into()),
                },
                stream_id,
            }];
            if adapter == AdapterKind::AnthropicMessages {
                actions.push(StreamingAction::StreamReplay {
                    replay: Replay::AnthropicBlocks(vec![
                        json!({"type":"thinking","thinking":"","signature":"signed"}),
                        json!({"type":"tool_use","id":id,"name":"missing_tool","input":{}}),
                    ]),
                    stream_id,
                });
            }
            for action in actions {
                apply_action(&mut app, action.into(), default_context());
            }
            let done = StreamingAction::StreamCompleted { stream_id };
            let Some(AppCommand::SpawnStream(next)) =
                apply_action(&mut app, done.into(), default_context())
            else {
                panic!("expected a continuation")
            };
            params = next;

            let body = encode(&params);
            let messages = body["messages"].as_array().unwrap();
            let earlier = previous["messages"].as_array().unwrap();
            assert_eq!(messages.len(), earlier.len() + 2, "one call and its result");
            assert_eq!(&messages[..earlier.len()], earlier);
            assert_eq!(body["system"], previous["system"]);
            assert_eq!(body["tools"], previous["tools"]);
            assert_eq!(shortened(&body), 1);
            previous = body;
        }
    }
}

#[test]
fn sanitize_paste_text_removes_control_characters() {
    let input = "Hello\tworld\r\nThis is\x01fine";
    let sanitized = sanitize_pasted_text(input);
    assert_eq!(sanitized, "Hello    world\nThis isfine");
}

#[test]
fn handle_paste_event_dispatches_insert_action() {
    let runtime = Runtime::new().expect("runtime");
    runtime.block_on(async {
        let (dispatcher, mut rx) = {
            let (tx, rx) = mpsc::unbounded_channel();
            (AppActionDispatcher::new(tx), rx)
        };

        handle_paste_event(&dispatcher, TERM_WIDTH, TERM_HEIGHT, "paste\tinput".into()).await;

        let envelopes: Vec<_> = std::iter::from_fn(|| rx.try_recv().ok()).collect();
        assert!(envelopes.iter().any(|env| matches!(
            env.action,
            AppAction::Input(InputAction::Compose(ComposeAction::Paste { .. }))
        )));

        let mut app = setup_app();
        let commands = apply_actions(&mut app, envelopes);
        assert!(commands.is_empty());
        assert_eq!(app.ui.get_input_text(), "paste    input");
    });
}

#[test]
fn process_stream_updates_dispatches_actions() {
    let (service, mut rx) = setup_service();
    service.send_for_test(StreamMessage::Chunk("Hello".into()), 42);
    service.send_for_test(StreamMessage::Chunk(" world".into()), 42);
    service.send_for_test(StreamMessage::Error(" failure ".into()), 99);
    service.send_for_test(StreamMessage::End, 42);

    let mut app = setup_app();
    let (action_tx, mut action_rx) = mpsc::unbounded_channel::<AppActionEnvelope>();
    app.session.current_stream_id = 42;
    app.ui
        .messages
        .push_back(Message::new(TranscriptRole::Assistant, String::new()));
    app.ui.is_streaming = true;

    let dispatcher = AppActionDispatcher::new(action_tx);

    let processed = process_stream_updates(&dispatcher, &mut rx, TERM_WIDTH, TERM_HEIGHT, 42);
    assert!(processed);

    let mut envelopes = Vec::new();
    while let Ok(envelope) = action_rx.try_recv() {
        envelopes.push(envelope);
    }
    let commands = apply_actions(&mut app, envelopes);
    assert!(commands.is_empty());

    assert_eq!(app.ui.messages.back().unwrap().content, "Hello world");
    assert!(!app.ui.is_streaming);

    let last_message = app.ui.messages.iter().rev().find(|msg| msg.role.is_app());
    assert!(last_message.is_none(), "non-matching error message ignored");
}

#[test]
fn thinking_ends_with_the_next_output() {
    let (service, mut rx) = setup_service();
    let mut app = setup_app();
    let (action_tx, mut action_rx) = mpsc::unbounded_channel::<AppActionEnvelope>();
    let dispatcher = AppActionDispatcher::new(action_tx);
    app.session.current_stream_id = 42;
    app.ui
        .messages
        .push_back(Message::new(TranscriptRole::Assistant, String::new()));
    app.ui.begin_streaming();

    let call = StreamMessage::ToolCallDelta(crate::api::ToolCallDelta {
        index: 0,
        id: None,
        name: None,
        arguments: None,
    });
    let text = || StreamMessage::Chunk("Hi".into());
    for (batch, expected) in [
        (vec![StreamMessage::Thinking], ActivityKind::Thinking),
        (
            vec![StreamMessage::Chunk(String::new())],
            ActivityKind::Thinking,
        ),
        (vec![text()], ActivityKind::ChatStream),
        (
            vec![StreamMessage::Thinking, text()],
            ActivityKind::ChatStream,
        ),
        (
            vec![text(), StreamMessage::Thinking],
            ActivityKind::Thinking,
        ),
        (vec![call], ActivityKind::ChatStream),
    ] {
        for message in batch {
            service.send_for_test(message, 42);
        }
        process_stream_updates(&dispatcher, &mut rx, TERM_WIDTH, TERM_HEIGHT, 42);
        apply_actions(&mut app, std::iter::from_fn(|| action_rx.try_recv().ok()));
        assert_eq!(app.ui.activity_kind(), Some(expected));
    }
}

#[test]
fn error_messages_add_system_entries_and_stop_streaming() {
    let mut app = setup_app();
    app.ui.is_streaming = true;
    app.session.current_stream_id = 42;

    let ctx = default_context();
    apply_action(
        &mut app,
        AppAction::Streaming(StreamingAction::StreamErrored {
            message: "API Error:\n```\napi failure\n```\n".into(),
            stream_id: 42,
        }),
        ctx,
    );

    assert!(!app.ui.is_streaming);
    let last_message = app.ui.messages.back().expect("app message added");
    assert_eq!(last_message.role, TranscriptRole::AppError);
    assert_eq!(last_message.content, "API Error:\n```\napi failure\n```");
}

#[test]
fn end_messages_finalize_responses() {
    let mut app = setup_app();
    app.ui.is_streaming = true;
    app.session.retrying_message_index = Some(0);
    app.session.current_stream_id = 7;
    app.ui.current_response = "partial".into();

    let ctx = default_context();
    apply_action(
        &mut app,
        AppAction::Streaming(StreamingAction::StreamCompleted { stream_id: 7 }),
        ctx,
    );

    assert!(!app.ui.is_streaming);
    assert!(app.session.retrying_message_index.is_none());
}

#[test]
fn submit_message_returns_spawn_command() {
    let mut app = setup_app();
    let ctx = default_context();
    let result = apply_action(
        &mut app,
        AppAction::Streaming(StreamingAction::SubmitMessage {
            message: "Hello".into(),
        }),
        ctx,
    );
    assert!(matches!(result, Some(AppCommand::SpawnStream(_))));
}

#[test]
fn retry_last_message_returns_none_without_history() {
    let mut app = setup_app();
    let ctx = default_context();
    let result = apply_action(
        &mut app,
        AppAction::Streaming(StreamingAction::RetryLastMessage),
        ctx,
    );
    assert!(result.is_none());
}

#[test]
fn retry_last_message_emits_command_with_history() {
    let mut app = setup_app();
    app.ui
        .messages
        .push_back(Message::new(TranscriptRole::User, "Hi"));
    app.ui
        .messages
        .push_back(Message::new(TranscriptRole::Assistant, "Hello"));
    app.session.last_retry_time = Instant::now() - Duration::from_millis(500);

    let ctx = default_context();
    let result = apply_action(
        &mut app,
        AppAction::Streaming(StreamingAction::RetryLastMessage),
        ctx,
    );
    assert!(matches!(result, Some(AppCommand::SpawnStream(_))));
}

#[tokio::test]
async fn quitting_completes_the_actions_that_came_before() {
    use crate::app::CommandAction;
    use std::sync::Arc;

    let dir = tempfile::tempdir().expect("tempdir");
    let dump = dir.path().join("dump.txt");
    let log = dir.path().join("chat.log");
    let mut app = setup_app();
    app.ui
        .messages
        .push_back(Message::new(TranscriptRole::User, "keep this"));
    let app = AppHandle::new(Arc::new(tokio::sync::Mutex::new(app)));
    let (tx, mut rx) = mpsc::unbounded_channel();
    let dispatcher = AppActionDispatcher::new(tx);
    dispatcher.dispatch_input_many(
        [
            format!("/log {}", log.display()),
            format!("/dump {}", dump.display()),
        ]
        .map(|input| CommandAction::ProcessCommand { input }),
        default_context(),
    );

    finish_pending_work(&app, &dispatcher, &mut rx, &mut ActionQueue::default()).await;

    let dumped = std::fs::read_to_string(&dump).expect("dump");
    assert!(dumped.contains("keep this"));
    let logged = std::fs::read_to_string(&log).expect("log");
    assert!(logged.contains("Logging started at"));
}

#[test]
fn thinking_goes_to_the_panel_in_sections() {
    let mut app = setup_app();
    let (_, stream_id) = app.conversation().start_new_stream();
    let (service, mut stream_rx) = setup_service();
    let (action_tx, mut action_rx) = mpsc::unbounded_channel();
    let dispatcher = AppActionDispatcher::new(action_tx);
    for message in [
        StreamMessage::Thinking,
        StreamMessage::ThinkingText("One ".into()),
        StreamMessage::ThinkingText("two".into()),
        StreamMessage::Chunk("Reply".into()),
        StreamMessage::Thinking,
        StreamMessage::ThinkingText("Three".into()),
    ] {
        service.send_for_test(message, stream_id);
    }
    process_stream_updates(
        &dispatcher,
        &mut stream_rx,
        TERM_WIDTH,
        TERM_HEIGHT,
        stream_id,
    );
    apply_actions(&mut app, std::iter::from_fn(|| action_rx.try_recv().ok()));
    assert_eq!(
        app.ui.thinking.visible_lines(20, 10),
        ["One two", "", "· · ·", "", "Three"]
    );

    app.conversation().start_new_stream();
    assert!(app.ui.thinking.is_empty());
}

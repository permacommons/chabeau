//! Runs the tool calls of a response one after another, then continues the turn.

use super::recall::{handle_instant_recall_tool_request, is_instant_recall_tool};
use super::tool_resolution::{resolve_tool_call, RawToolCall};
use super::{
    is_mcp_yolo_enabled, resolve_server_label, tool_calls, App, AppActionContext, AppCommand,
};
use crate::api::neutral::Replay;
use crate::api::{ChatMessage, ToolCall};
use crate::app::session::PendingToolCall;
use crate::app::ui_state::{ToolPromptRequest, UiFocus};
use crate::core::builtin_tools;
use crate::core::image::ImageAttachment;
use crate::core::tool_call::ToolCallRequest;
use crate::core::tool_history::{
    summarize_arguments, ToolFailureKind, ToolResultRecord, ToolResultStatus,
};
use crate::mcp::permissions::ToolPermissionDecision;
use crate::mcp::tools::McpToolHint;
use crate::ui::tool_calls::question_text;
use std::collections::VecDeque;

pub(super) fn prepare_tool_flow(
    app: &mut App,
    pending_tool_calls: Vec<(u32, PendingToolCall)>,
    ctx: AppActionContext,
) -> Option<AppCommand> {
    let mut tool_call_records = Vec::new();
    let mut pending_queue = VecDeque::new();
    let mut pending_errors: Vec<tool_calls::PendingToolError> = Vec::new();

    for (index, pending) in pending_tool_calls {
        let has_name = pending.name.is_some();
        let call = RawToolCall {
            tool_name: pending.name.unwrap_or_else(|| "unknown".to_string()),
            tool_call_id: pending
                .id
                .unwrap_or_else(|| crate::api::neutral::fallback_call_id(index)),
            raw_arguments: pending.arguments.trim().to_string(),
        };
        tool_call_records.push(ToolCall {
            id: call.tool_call_id.clone(),
            name: call.tool_name.clone(),
            arguments: call.raw_arguments.clone(),
        });

        let resolution = if has_name {
            resolve_tool_call(app, call)
        } else {
            Err(call.error(None, "Missing tool name.", ToolFailureKind::ToolCallFailure))
        };
        match resolution {
            Ok(request) => pending_queue.push_back(request),
            Err(error) => pending_errors.push(*error),
        }
    }

    app.session.tool_pipeline.tool_call_records = tool_call_records;
    app.session.tool_pipeline.pending_tool_queue = pending_queue;
    app.session.tool_pipeline.active_tool_request = None;
    app.session.tool_pipeline.tool_results.clear();

    for error in pending_errors {
        let result = ToolResultRecord {
            tool_name: error.tool_name,
            server_name: error
                .server_id
                .as_ref()
                .map(|id| resolve_server_label(app, id)),
            server_id: error.server_id,
            status: ToolResultStatus::Error,
            failure_kind: Some(error.failure_kind),
            content: error.error,
            tool_call_id: Some(error.tool_call_id),
            files: Vec::new(),
        };
        record_tool_result(app, result, Vec::new(), Vec::new(), ctx);
    }

    advance_tool_queue(app, ctx)
}

pub(super) fn advance_tool_queue(app: &mut App, ctx: AppActionContext) -> Option<AppCommand> {
    if discard_stale_tool_flow(app) {
        return None;
    }
    if app.session.tool_pipeline.active_tool_request.is_some() {
        return None;
    }

    let Some(request) = app.session.tool_pipeline.pending_tool_queue.pop_front() else {
        return spawn_stream_after_tools(app, ctx);
    };

    if is_instant_recall_tool(&request.tool_name) {
        app.session.tool_pipeline.active_tool_request = Some(request.clone());
        return handle_instant_recall_tool_request(app, request, ctx);
    }

    let interactive = builtin_tools::is_interactive_command_request(&request);

    if is_mcp_yolo_enabled(app, &request.server_id) {
        app.session.tool_pipeline.active_tool_request = Some(request.clone());
        set_status_for_tool_run(app, &request, ctx);
        return Some(run_tool_command(request, app.session.current_stream_id));
    }

    let decision =
        app.mcp_permissions
            .decision_for(&request.server_id, &request.tool_name)
            .or(is_allowed_as_read_only(app, &request)
                .then_some(ToolPermissionDecision::AllowReadOnly));
    if let Some(decision) = decision {
        if decision == ToolPermissionDecision::Block {
            tool_calls::record_refusal(app, request, ToolResultStatus::Blocked, ctx);
            return advance_tool_queue(app, ctx);
        }

        app.session.tool_pipeline.active_tool_request = Some(request.clone());
        set_status_for_tool_run(app, &request, ctx);
        return Some(run_tool_command(request, app.session.current_stream_id));
    }

    let server_name = resolve_server_label(app, &request.server_id);

    let hint = tool_hint(app, &request);
    let args_summary = summarize_arguments(&request.raw_arguments);
    let server_id = request.server_id.clone();
    let tool_name = request.tool_name.clone();
    let raw_arguments = request.raw_arguments.clone();
    let batch_index = request
        .tool_call_id
        .as_ref()
        .and_then(|id| {
            app.session
                .tool_pipeline
                .tool_call_records
                .iter()
                .position(|record| record.id.as_str() == id.as_str())
        })
        .unwrap_or(0);
    let display_name = if request.server_id == builtin_tools::BUILTIN_TOOLS_SERVER_ID {
        let label = builtin_tools::find_spec_by_model_name(&tool_name)
            .map(|spec| spec.label)
            .unwrap_or(tool_name.as_str());
        if interactive {
            format!("Allow {label} (terminal handoff)?")
        } else {
            format!("Allow {label}?")
        }
    } else {
        let hint = hint.map_or_else(String::new, |hint| format!(", marked {}", hint.label()));
        format!("Allow {server_name} to run {tool_name}{hint}?")
    };
    if app.ui.tool_questions.is_empty() {
        let queue = &app.session.tool_pipeline.pending_tool_queue;
        let questions = std::iter::once(&request).chain(queue.iter().filter(|it| asks(app, it)));
        let questions = questions.map(|it| question_text(&it.tool_name, &it.raw_arguments));
        app.ui.tool_questions = questions.collect();
    }
    app.session.tool_pipeline.active_tool_request = Some(request);
    app.ui.start_tool_prompt(ToolPromptRequest {
        server_id,
        server_name,
        tool_name,
        display_name: Some(display_name),
        args_summary,
        raw_arguments,
        batch_index,
        hint,
    });
    app.scroll_to_latest(ctx.term_width, ctx.term_height);
    None
}

fn tool_hint(app: &App, request: &ToolCallRequest) -> Option<McpToolHint> {
    app.mcp
        .server(&request.server_id)?
        .tool_hint(&request.tool_name)
}

/// Whether the user allowed all tools that the server marks as read-only, and this is one.
fn is_allowed_as_read_only(app: &App, request: &ToolCallRequest) -> bool {
    tool_hint(app, request) == Some(McpToolHint::ReadOnly)
        && app.mcp_permissions.allows_read_only(&request.server_id)
}

/// Whether the user will have to allow a call that is still waiting.
fn asks(app: &App, request: &ToolCallRequest) -> bool {
    !is_instant_recall_tool(&request.tool_name)
        && !is_mcp_yolo_enabled(app, &request.server_id)
        && !app
            .mcp_permissions
            .has_decision(&request.server_id, &request.tool_name)
        && !is_allowed_as_read_only(app, request)
}

pub(super) fn discard_stale_tool_flow(app: &mut App) -> bool {
    let stale = app.session.has_stale_stream_origin();
    if stale {
        app.session.tool_pipeline.reset();
        app.ui.cancel_tool_prompt();
    }
    stale
}

fn spawn_stream_after_tools(app: &mut App, ctx: AppActionContext) -> Option<AppCommand> {
    if discard_stale_tool_flow(app) || ctx.term_width == 0 || ctx.term_height == 0 {
        return None;
    }
    let pipeline = &mut app.session.tool_pipeline;
    let continuation = pipeline.take_continuation()?;

    let mut api_messages = continuation.api_messages;
    if !pipeline.tool_call_records.is_empty() {
        api_messages.push(ChatMessage {
            replay: pipeline.replay.take(),
            ..ChatMessage::assistant(std::mem::take(&mut pipeline.response_text))
                .with_tool_calls(pipeline.tool_call_records.clone())
        });
    }

    api_messages.extend(pipeline.tool_results.iter().cloned());
    let keep_prefix = api_messages
        .iter()
        .filter_map(|message| message.replay.as_ref())
        .any(Replay::is_bound_to_request);

    // The panel shows the whole turn, and someone may be reading it.
    let thinking = std::mem::take(&mut app.ui.thinking);
    let focus = app.ui.focus;
    app.ui.focus_transcript();
    app.enable_auto_scroll();

    let (cancel_token, stream_id) = {
        let mut conversation = app.conversation();
        let (cancel_token, stream_id) = conversation.start_new_stream();
        conversation.add_assistant_placeholder();
        app.scroll_to_latest(ctx.term_width, ctx.term_height);
        (cancel_token, stream_id)
    };
    app.ui.thinking = thinking;
    if focus == UiFocus::Thinking {
        app.ui.focus = focus;
    }

    let params = if keep_prefix {
        // Signed reasoning can be bound to the original request prefix.
        app.build_stream_params_from_prefix(
            api_messages,
            continuation.api_messages_base,
            continuation.tools,
            continuation.effort,
            cancel_token,
            stream_id,
        )
    } else {
        app.build_stream_params(api_messages, cancel_token, stream_id)
    };
    Some(AppCommand::SpawnStream(params))
}

pub(super) fn run_tool_command(request: ToolCallRequest, stream_id: u64) -> AppCommand {
    if request.server_id == builtin_tools::BUILTIN_TOOLS_SERVER_ID {
        AppCommand::RunBuiltinTool(request, stream_id)
    } else {
        AppCommand::RunMcpTool(request, stream_id)
    }
}

/// Adds a result to the transcript and to the request that follows the tool
/// round. `images` are shown to the user, `model_images` to the model.
pub(super) fn record_tool_result(
    app: &mut App,
    mut result: ToolResultRecord,
    images: Vec<ImageAttachment>,
    model_images: Vec<ImageAttachment>,
    ctx: AppActionContext,
) {
    result.content = crate::core::image::sanitize_tool_payload_images(&result.content);
    app.session.tool_pipeline.tool_results.push(
        ChatMessage::tool_result(
            result.tool_call_id.clone(),
            result.content.clone(),
            result.status != ToolResultStatus::Success,
        )
        .with_images(model_images),
    );
    app.conversation().add_tool_result(result, images);
    app.scroll_to_latest(ctx.term_width, ctx.term_height);
}

pub(super) fn set_status_for_tool_run(
    app: &mut App,
    request: &ToolCallRequest,
    ctx: AppActionContext,
) {
    let _token = if request.server_id == builtin_tools::BUILTIN_TOOLS_SERVER_ID {
        app.begin_builtin_operation()
    } else {
        app.begin_mcp_operation()
    };
    let mut queue = app.session.tool_pipeline.pending_tool_queue.iter();
    if !queue.any(|request| asks(app, request)) {
        app.ui.tool_questions.clear();
    }
    app.scroll_to_latest(ctx.term_width, ctx.term_height);
}

#[cfg(test)]
mod tests {
    use super::super::handle_streaming_action;
    use super::super::lifecycle::prepare_stream_params_for_message;
    use super::super::tests::{add_test_tool, default_ctx};
    use super::*;
    use crate::app::StreamingAction;
    use crate::core::INSTANT_RECALL_TOOL;
    use crate::mcp::MCP_SESSION_MEMORY_SERVER_ID;
    use crate::utils::test_utils::{create_test_app, tool_results};
    use rust_mcp_schema::ToolInputSchema;
    use serde_json::{Map, Value};
    use std::collections::BTreeMap;
    use tokio_util::sync::CancellationToken;

    #[test]
    fn tool_continuation_does_not_cross_provider_or_model_switches() {
        for change_provider in [true, false] {
            let mut app = create_test_app();
            app.session.provider_protocol.adapter =
                crate::api::adapters::AdapterKind::AnthropicMessages;
            app.build_stream_params(Vec::new(), CancellationToken::new(), 1);
            app.session.tool_pipeline.replay =
                Some(Replay::AnthropicBlocks(vec![serde_json::json!({
                    "type":"thinking","thinking":"","signature":"original-provider"
                })]));
            app.session.tool_pipeline.tool_call_records.push(ToolCall {
                id: "toolu_1".into(),
                name: "lookup".into(),
                arguments: "{}".into(),
            });
            if change_provider {
                let mut provider = app.session.active_provider();
                provider.provider_id = "other".into();
                provider.base_url = "https://other.example/v1".into();
                app.session.set_active_provider(provider);
            } else {
                app.provider_controller()
                    .apply_model_selection("other-model", crate::api::ModelKind::Chat);
            }
            assert!(spawn_stream_after_tools(&mut app, default_ctx()).is_none());
            assert!(app.session.tool_pipeline.replay.is_none());
        }
    }

    #[test]
    fn prepare_tool_flow_returns_structured_schema_validation_error() {
        let mut app = create_test_app();

        let mut nested_object = Map::new();
        nested_object.insert("type".to_string(), Value::String("object".to_string()));

        let mut properties = BTreeMap::new();
        properties.insert("filters".to_string(), nested_object);
        let input_schema = ToolInputSchema::new(Vec::new(), Some(properties), None);
        add_test_tool(&mut app, "alpha", "search", input_schema);

        let command = prepare_tool_flow(
            &mut app,
            vec![(
                0,
                PendingToolCall {
                    id: Some("call-1".to_string()),
                    name: Some("search".to_string()),
                    arguments: r#"{"filters":"{\"tag\":\"compost\"}"}"#.to_string(),
                },
            )],
            default_ctx(),
        );

        assert!(command.is_none());
        assert!(app.session.tool_pipeline.pending_tool_queue.is_empty());

        let results = tool_results(&app);
        let record = results.last().expect("tool error record");
        assert_eq!(record.failure_kind, Some(ToolFailureKind::ToolError));

        let payload: Value = serde_json::from_str(&record.content).expect("validation payload");
        assert_eq!(payload["isError"], Value::Bool(true));
        assert_eq!(payload["error"]["kind"], "invalid_arguments");
        assert_eq!(payload["error"]["violations"][0]["path"], "/filters");
        assert_eq!(payload["error"]["violations"][0]["expected"], "object");
        assert_eq!(payload["error"]["violations"][0]["actual"], "string");
        assert!(payload["error"]["violations"][0]["hint"]
            .as_str()
            .expect("hint")
            .contains("quoted JSON string"));
    }

    #[test]
    fn prepare_tool_flow_flags_missing_required_arguments_before_dispatch() {
        let mut app = create_test_app();

        let mut query_schema = Map::new();
        query_schema.insert("type".to_string(), Value::String("string".to_string()));

        let mut properties = BTreeMap::new();
        properties.insert("query".to_string(), query_schema);
        let input_schema = ToolInputSchema::new(vec!["query".to_string()], Some(properties), None);
        add_test_tool(&mut app, "alpha", "search", input_schema);

        let command = prepare_tool_flow(
            &mut app,
            vec![(
                0,
                PendingToolCall {
                    id: Some("call-1".to_string()),
                    name: Some("search".to_string()),
                    arguments: String::new(),
                },
            )],
            default_ctx(),
        );

        assert!(command.is_none());
        assert!(app.session.tool_pipeline.pending_tool_queue.is_empty());

        let results = tool_results(&app);
        let record = results.last().expect("tool error record");
        assert_eq!(record.failure_kind, Some(ToolFailureKind::ToolError));

        let payload: Value = serde_json::from_str(&record.content).expect("validation payload");
        assert_eq!(payload["error"]["violations"][0]["path"], "/query");
        assert_eq!(payload["error"]["violations"][0]["expected"], "present");
        assert_eq!(payload["error"]["violations"][0]["actual"], "missing");
    }

    #[test]
    fn prepare_tool_flow_rejects_any_of_union_mismatches() {
        let mut app = create_test_app();

        let mut nullable_object = Map::new();
        nullable_object.insert(
            "anyOf".to_string(),
            Value::Array(vec![
                Value::Object(Map::from_iter([(
                    "type".to_string(),
                    Value::String("object".to_string()),
                )])),
                Value::Object(Map::from_iter([(
                    "type".to_string(),
                    Value::String("null".to_string()),
                )])),
            ]),
        );

        let mut properties = BTreeMap::new();
        properties.insert("filters".to_string(), nullable_object);
        let input_schema = ToolInputSchema::new(Vec::new(), Some(properties), None);
        add_test_tool(&mut app, "alpha", "search", input_schema);

        let command = prepare_tool_flow(
            &mut app,
            vec![(
                0,
                PendingToolCall {
                    id: Some("call-1".to_string()),
                    name: Some("search".to_string()),
                    arguments: r#"{"filters":7}"#.to_string(),
                },
            )],
            default_ctx(),
        );

        assert!(command.is_none());
        assert!(app.session.tool_pipeline.pending_tool_queue.is_empty());

        let results = tool_results(&app);
        let record = results.last().expect("tool error record");
        let payload: Value = serde_json::from_str(&record.content).expect("validation payload");
        assert_eq!(payload["error"]["violations"][0]["path"], "/filters");
        assert_eq!(payload["error"]["violations"][0]["expected"], "anyOf");
    }

    #[test]
    fn prepare_tool_flow_accepts_any_of_union_matches() {
        let mut app = create_test_app();

        let mut nullable_object = Map::new();
        nullable_object.insert(
            "anyOf".to_string(),
            Value::Array(vec![
                Value::Object(Map::from_iter([(
                    "type".to_string(),
                    Value::String("object".to_string()),
                )])),
                Value::Object(Map::from_iter([(
                    "type".to_string(),
                    Value::String("null".to_string()),
                )])),
            ]),
        );

        let mut properties = BTreeMap::new();
        properties.insert("filters".to_string(), nullable_object);
        let input_schema = ToolInputSchema::new(Vec::new(), Some(properties), None);
        add_test_tool(&mut app, "alpha", "search", input_schema);

        let command = prepare_tool_flow(
            &mut app,
            vec![(
                0,
                PendingToolCall {
                    id: Some("call-1".to_string()),
                    name: Some("search".to_string()),
                    arguments: r#"{"filters":null}"#.to_string(),
                },
            )],
            default_ctx(),
        );

        assert!(command.is_none());
        assert!(app.session.tool_pipeline.pending_tool_queue.is_empty());
        assert!(app.session.tool_pipeline.active_tool_request.is_some());
        assert!(app.ui.tool_prompt().is_some());
    }

    #[test]
    fn builtin_tool_calls_require_enablement_and_route_to_builtin_executor() {
        let mut app = create_test_app();
        let call = || {
            vec![(
                0,
                PendingToolCall {
                    id: Some("call-1".to_string()),
                    name: Some(builtin_tools::MODELS_TOOL.to_string()),
                    arguments: "{}".to_string(),
                },
            )]
        };

        let command = prepare_tool_flow(&mut app, call(), default_ctx());
        assert!(command.is_none());
        assert!(app.session.tool_pipeline.pending_tool_queue.is_empty());
        let results = tool_results(&app);
        let record = results.last().expect("disabled tool record");
        assert!(record.content.contains("Built-in tool is disabled"));
        assert_eq!(record.failure_kind, Some(ToolFailureKind::ToolError));

        app.config.builtin_tools.enabled = vec!["models".to_string()];
        let command = prepare_tool_flow(&mut app, call(), default_ctx());
        assert!(command.is_none());
        assert!(app.ui.tool_prompt().is_some());

        let command = handle_streaming_action(
            &mut app,
            StreamingAction::ToolPermissionDecision {
                decision: crate::mcp::permissions::ToolPermissionDecision::AllowOnce,
            },
            default_ctx(),
        );
        assert!(matches!(command, Some(AppCommand::RunBuiltinTool(..))));

        app.config.builtin_tools.yolo = true;
        app.ui.cancel_tool_prompt();
        app.session.tool_pipeline.active_tool_request = None;
        let command = prepare_tool_flow(&mut app, call(), default_ctx());
        assert!(matches!(command, Some(AppCommand::RunBuiltinTool(..))));
    }

    #[test]
    fn the_input_area_keeps_its_height_between_questions() {
        let mut app = create_test_app();
        app.ui.set_terminal_size(ratatui::layout::Size::new(80, 24));
        app.config.builtin_tools.enabled = vec!["execute_command".into(), "models".into()];
        let call = |index: u32, name: &str, arguments: &str| {
            let call = PendingToolCall {
                id: Some(format!("call-{index}")),
                name: Some(name.into()),
                arguments: arguments.into(),
            };
            (index, call)
        };
        let run = builtin_tools::EXECUTE_COMMAND_TOOL;
        let calls = vec![
            call(0, run, r#"{"command": "ls"}"#),
            call(1, builtin_tools::MODELS_TOOL, "{}"),
            call(2, run, r#"{"command": "a\nb\nc"}"#),
            call(3, builtin_tools::MODELS_TOOL, "{}"),
        ];
        let height = |app: &App| app.ui.calculate_input_area_height(80);
        assert_eq!(height(&app), 1);
        prepare_tool_flow(&mut app, calls, default_ctx());

        let mut heights = Vec::new();
        for index in 0..4 {
            assert!(app.ui.tool_prompt().is_some());
            heights.push(height(&app));
            let decision = ToolPermissionDecision::AllowOnce;
            let action = StreamingAction::ToolPermissionDecision { decision };
            let command = handle_streaming_action(&mut app, action, default_ctx());
            assert!(command.is_some());
            heights.push(height(&app));
            let action = StreamingAction::ToolCallCompleted {
                tool_name: run.into(),
                tool_call_id: Some(format!("call-{index}")),
                result: Err("x".into()),
                stream_id: app.session.current_stream_id,
            };
            handle_streaming_action(&mut app, action, default_ctx());
        }
        assert_eq!(heights, [3, 3, 3, 3, 3, 3, 3, 1]);
    }

    #[test]
    fn interactive_execute_command_respects_yolo_and_session_allow() {
        let mut app = create_test_app();
        app.config.builtin_tools.enabled = vec!["execute_command".to_string()];
        app.config.builtin_tools.allow_interactive_commands = true;
        app.config.builtin_tools.yolo = true;
        let call = |arguments: &str| {
            vec![(
                0,
                PendingToolCall {
                    id: Some("call-interactive".to_string()),
                    name: Some(builtin_tools::EXECUTE_COMMAND_TOOL.to_string()),
                    arguments: arguments.to_string(),
                },
            )]
        };

        let command = prepare_tool_flow(
            &mut app,
            call(r#"{"command":"sudo apt update","interactive":true}"#),
            default_ctx(),
        );
        assert!(matches!(command, Some(AppCommand::RunBuiltinTool(..))));
        assert!(app.ui.tool_prompt().is_none());

        app.session.tool_pipeline.active_tool_request = None;
        app.config.builtin_tools.yolo = false;
        app.mcp_permissions.record(
            builtin_tools::BUILTIN_TOOLS_SERVER_ID,
            builtin_tools::EXECUTE_COMMAND_TOOL,
            crate::mcp::permissions::ToolPermissionDecision::AllowSession,
        );
        let command = prepare_tool_flow(
            &mut app,
            call(r#"{"command":"sudo apt update","interactive":true}"#),
            default_ctx(),
        );
        assert!(matches!(command, Some(AppCommand::RunBuiltinTool(..))));
        assert!(app.ui.tool_prompt().is_none());
    }

    #[test]
    fn tool_result_image_payload_is_sanitized_for_model_context() {
        let mut app = create_test_app();
        let payload = serde_json::json!({
            "content": [
                {"type": "text", "text": "Generated 1 image."},
                {"type": "image", "data": "HUGEBASE64IMAGEDATA", "mimeType": "image/png"}
            ],
            "isError": false
        })
        .to_string();
        let result = ToolResultRecord {
            tool_name: builtin_tools::RUN_PROMPT_TOOL.to_string(),
            server_name: Some("Built-in".to_string()),
            server_id: Some(builtin_tools::BUILTIN_TOOLS_SERVER_ID.to_string()),
            status: ToolResultStatus::Success,
            failure_kind: None,
            content: payload.clone(),
            tool_call_id: Some("call-image".to_string()),
            files: Vec::new(),
        };
        record_tool_result(
            &mut app,
            result,
            crate::core::image::extract_mcp_images_from_payload(&payload),
            Vec::new(),
            default_ctx(),
        );

        assert_eq!(app.session.tool_pipeline.tool_results.len(), 1);
        let context = &app.session.tool_pipeline.tool_results[0].content;
        assert!(!context.contains("HUGEBASE64IMAGEDATA"));
        assert!(context.contains("[attachment: image/png"));
        assert!(context.contains("Generated 1 image."));
        assert!(app
            .ui
            .messages
            .back()
            .is_some_and(|message| message.images.len() == 1));
        let results = tool_results(&app);
        assert_eq!(results.len(), 1);
        let history = &results[0].content;
        assert!(!history.contains("HUGEBASE64IMAGEDATA"));
        assert!(history.contains("[attachment: image/png"));
    }

    #[test]
    fn unresolvable_tool_calls_report_origin_and_failure_kind() {
        use ToolFailureKind::{ToolCallFailure, ToolError};
        let builtin = Some(builtin_tools::BUILTIN_TOOLS_SERVER_ID);
        let read_file = Some(builtin_tools::READ_FILE_TOOL);
        let list = Some(crate::mcp::MCP_LIST_RESOURCES_TOOL);
        let read = Some(crate::mcp::MCP_READ_RESOURCE_TOOL);
        let on_ghost = r#"{"server_id":"ghost","uri":"file:///x"}"#;
        let cases = [
            (None, "{}", None, "Missing tool name.", ToolCallFailure),
            (read_file, "{}", builtin, "enable it with /tools", ToolError),
            (list, "{}", None, "requires server_id", ToolCallFailure),
            (
                list,
                on_ghost,
                Some("ghost"),
                "Unknown MCP server id",
                ToolCallFailure,
            ),
            (read, "{}", None, "requires server_id", ToolCallFailure),
            (
                read,
                on_ghost,
                Some("ghost"),
                "Unknown MCP server id",
                ToolCallFailure,
            ),
            (
                Some(INSTANT_RECALL_TOOL),
                "{}",
                Some(MCP_SESSION_MEMORY_SERVER_ID),
                "requires tool_call_id",
                ToolCallFailure,
            ),
        ];
        for (name, arguments, server_id, message, failure_kind) in cases {
            let mut app = create_test_app();
            app.config.builtin_tools.enabled.clear();
            prepare_tool_flow(
                &mut app,
                vec![(
                    3,
                    PendingToolCall {
                        id: None,
                        name: name.map(str::to_string),
                        arguments: arguments.to_string(),
                    },
                )],
                default_ctx(),
            );
            let results = tool_results(&app);
            let record = results.last().expect("error record");
            assert_eq!(record.server_id.as_deref(), server_id, "{name:?}");
            assert_eq!(record.failure_kind, Some(failure_kind), "{name:?}");
            assert_eq!(record.tool_call_id.as_deref(), Some("tool-call-3"));
            assert!(record.content.contains(message), "{}", record.content);
        }
    }

    #[test]
    fn instant_recall_returns_the_requested_part_without_storing_it() {
        let mut app = create_test_app();
        let content = format!("{}needle{}", "a".repeat(5000), "b".repeat(5000));
        crate::utils::test_utils::push_tool_call(&mut app, "call-1", "alpha", "{}", &content);
        let request = ToolCallRequest {
            server_id: MCP_SESSION_MEMORY_SERVER_ID.to_string(),
            tool_name: INSTANT_RECALL_TOOL.to_string(),
            arguments: serde_json::json!({"tool_call_id": "call-1", "query": "NEEDLE"})
                .as_object()
                .cloned(),
            raw_arguments: String::new(),
            tool_call_id: Some("recall-1".to_string()),
        };

        handle_instant_recall_tool_request(&mut app, request, default_ctx());

        let sent = &app.session.tool_pipeline.tool_results[0];
        assert!(!sent.tool_result_is_error);
        assert!(sent.content.contains("aneedleb"));
        assert!(sent.content.len() < 1000);
        assert_eq!(tool_results(&app).len(), 1);
        assert_eq!(tool_results(&app)[0].content, content);
    }

    #[test]
    fn recalls_have_their_place_among_the_calls_but_are_not_sent_again() {
        use crate::core::tool_history::{self, unique_call_id, Retention, ToolEntry, ToolRounds};
        let mut app = create_test_app();
        app.config.builtin_tools.enabled = vec!["models".into()];
        crate::utils::test_utils::push_tool_call(&mut app, "call-1", "alpha", "{}", "secret");
        let call = |name: &str, arguments: &str| PendingToolCall {
            id: Some(format!("id-{name}")),
            name: Some(name.into()),
            arguments: arguments.into(),
        };
        let recall = r#"{"tool_call_id": "call-1", "query": "secret"}"#;
        let calls = &mut app.session.tool_pipeline.pending_tool_calls;
        calls.insert(0, call(INSTANT_RECALL_TOOL, recall));
        calls.insert(1, call(builtin_tools::MODELS_TOOL, "{}"));
        let pending = app.conversation().take_pending_tool_calls();
        prepare_tool_flow(&mut app, pending, default_ctx());

        let Some(ToolEntry::Recall(record)) = app.ui.messages[2].tool.as_deref() else {
            panic!("the recall should be the first new entry");
        };
        assert_eq!(record.outcome.as_ref().unwrap().text, "1 match");
        assert_eq!(app.ui.messages.len(), 4, "only the two calls were added");
        let id = record.call.id.clone();
        assert_ne!(unique_call_id(id.clone(), &app.ui.messages), id);

        let history: Vec<_> = app.ui.messages.iter().collect();
        let mut rounds = ToolRounds::new(&history, "p", |_| Retention::All);
        let mut request = Vec::new();
        for message in &history {
            rounds.add(message.tool.as_deref().unwrap(), &mut request);
        }
        rounds.finish(&mut request);
        let sent = format!("{request:?}");
        assert!(!sent.contains(INSTANT_RECALL_TOOL), "{sent}");

        tool_history::forget_server(&mut app.ui.messages, "alpha");
        let Some(ToolEntry::Recall(record)) = app.ui.messages[2].tool.as_deref() else {
            panic!("the recall should still be there");
        };
        assert_eq!(record.query(), None);
        assert!(!app.ui.messages[2].content.contains("secret"));
    }

    #[test]
    fn builtin_tool_validation_errors_prevent_permission_prompt() {
        let mut app = create_test_app();
        app.config.builtin_tools.enabled = vec!["memory_write".to_string()];
        let command = prepare_tool_flow(
            &mut app,
            vec![(
                0,
                PendingToolCall {
                    id: Some("call-1".to_string()),
                    name: Some(builtin_tools::MEMORY_WRITE_TOOL.to_string()),
                    arguments: r#"{"key":"only-key"}"#.to_string(),
                },
            )],
            default_ctx(),
        );
        assert!(command.is_none());
        assert!(app.ui.tool_prompt().is_none());
        assert!(app.session.tool_pipeline.pending_tool_queue.is_empty());
        let results = tool_results(&app);
        let record = results.last().expect("validation error record");
        assert_eq!(record.failure_kind, Some(ToolFailureKind::ToolError));
        assert!(record.content.contains("Invalid tool arguments"));
    }

    #[test]
    fn usage_after_tool_calls_counts_for_the_same_turn() {
        let mut app = create_test_app();
        let send = |app: &App| {
            let kind = crate::core::usage::RequestKind::Chat;
            app.usage_log.track("p", "m", kind).accept();
        };
        prepare_stream_params_for_message(&mut app, "Hi".into(), default_ctx());
        send(&app);
        app.session.tool_pipeline.tool_call_records.push(ToolCall {
            id: "call-1".into(),
            name: "lookup".into(),
            arguments: "{}".into(),
        });
        assert!(spawn_stream_after_tools(&mut app, default_ctx()).is_some());
        send(&app);
        assert_eq!(app.usage_log.turn().requests, 2);

        prepare_stream_params_for_message(&mut app, "Next".into(), default_ctx());
        assert_eq!(app.usage_log.turn().requests, 0);
    }

    #[test]
    fn read_only_tools_of_a_server_can_be_allowed_together() {
        let mut app = create_test_app();
        let schema = ToolInputSchema::new(vec![], None, None);
        add_test_tool(&mut app, "alpha", "unknown", schema);
        let tool = |name: &str, annotations: Value| {
            serde_json::json!({
                "name": name, "inputSchema": {"type": "object"}, "annotations": annotations,
            })
        };
        let tools = serde_json::json!({"tools": [
            tool("read", serde_json::json!({"readOnlyHint": true, "destructiveHint": true})),
            tool("list", serde_json::json!({"readOnlyHint": true})),
            tool("secrets", serde_json::json!({"readOnlyHint": true})),
            tool("wipe", serde_json::json!({"destructiveHint": true})),
            tool("other", serde_json::json!({"readOnlyHint": false})),
        ]});
        let tools = crate::mcp::tools::McpToolList::parse(&tools).unwrap();
        let server = app.mcp.server_mut("alpha").unwrap();
        server.set_cached_tools(tools);

        // Returns the question, unless the tool runs without one.
        let ask = |app: &mut App, name: &str| {
            app.ui.cancel_tool_prompt();
            let call = PendingToolCall {
                id: Some("call-1".into()),
                name: Some(name.into()),
                arguments: "{}".into(),
            };
            let command = prepare_tool_flow(app, vec![(0, call)], default_ctx());
            let question = app.ui.tool_prompt()?.display_name.clone();
            assert!(command.is_none());
            question
        };
        let decide = |app: &mut App, decision| {
            let action = StreamingAction::ToolPermissionDecision { decision };
            handle_streaming_action(app, action, default_ctx())
        };

        assert!(ask(&mut app, "secrets").is_some());
        decide(&mut app, ToolPermissionDecision::Block);
        let question = ask(&mut app, "read").unwrap();
        assert!(question.ends_with("to run read, marked read-only?"));
        let command = decide(&mut app, ToolPermissionDecision::AllowReadOnly);
        assert!(matches!(command, Some(AppCommand::RunMcpTool(..))));

        assert_eq!(ask(&mut app, "list"), None);
        assert!(app.session.tool_pipeline.active_tool_request.is_some());
        let question = ask(&mut app, "wipe").unwrap();
        assert!(question.ends_with("to run wipe, marked destructive?"));
        assert!(ask(&mut app, "other").unwrap().ends_with("run other?"));

        let blocked = tool_results(&app).len();
        assert_eq!(ask(&mut app, "secrets"), None);
        assert_eq!(tool_results(&app).len(), blocked + 1, "still blocked");

        app.mcp_permissions.clear_server("alpha");
        assert!(ask(&mut app, "list").is_some());
    }
}

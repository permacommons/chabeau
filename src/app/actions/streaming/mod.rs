//! Streaming and MCP action reducer for in-flight assistant turns.
//!
//! # Ownership boundary
//! This module owns routing of [`super::StreamingAction`] variants into focused
//! stream/tool/sampling reducers and validates stream-id freshness before
//! mutating state. It delegates protocol details to helper submodules and MCP
//! execution to commands returned to the app runtime.
//!
//! # Main structures and invariants
//! The reducer ensures stale stream chunks are ignored, stream lifecycle events
//! are sequenced, and tool-call pipelines are normalized before command
//! dispatch.
//!
//! # Call flow entrypoints
//! Called from [`super::apply_action`] for `AppAction::Streaming`. It mutates
//! `App` state and may emit [`super::AppCommand`] values such as `SpawnStream`,
//! `RunMcpTool`, `RunMcpPrompt`, and `RunMcpSampling`.

use super::{image_generation, App, AppActionContext, AppCommand, StreamingAction};
use crate::core::builtin_tools;
use crate::core::message::{AppMessageKind, Message, TranscriptRole};
use crate::core::tool_call::McpPromptRequest;
use crate::mcp::MCP_SESSION_MEMORY_SERVER_ID;
use rust_mcp_schema::{ContentBlock, PromptMessage, Role};

mod elicitation;
mod errors;
mod lifecycle;
mod mcp_gate;
mod recall;
mod sampling;
mod tool_calls;
mod tool_queue;
mod tool_resolution;
mod tool_validation;

pub(crate) use tool_resolution::{parse_resource_list_kind, ResourceListKind};

pub(super) fn handle_streaming_action(
    app: &mut App,
    action: StreamingAction,
    ctx: AppActionContext,
) -> Option<AppCommand> {
    match action {
        StreamingAction::McpInitCompleted { servers } => {
            mcp_gate::handle_mcp_init_completed(app, servers, ctx)
        }
        StreamingAction::McpRefreshCompleted { server, setup } => {
            mcp_gate::handle_mcp_refresh_completed(app, server, setup)
        }
        StreamingAction::McpSignInUpdated { request, update } => {
            app.update_mcp_sign_in(*request, update)
        }
        StreamingAction::McpSendPendingWithoutTools => {
            mcp_gate::handle_mcp_send_without_tools(app, ctx)
        }
        StreamingAction::AppendResponseChunk { content, stream_id } => {
            if !app.is_current_stream(stream_id) {
                return None;
            }
            lifecycle::append_response_chunk(app, &content, ctx);
            None
        }
        StreamingAction::AppendResponseImage { image, stream_id } => {
            if !app.is_current_stream(stream_id) {
                return None;
            }
            lifecycle::append_response_image(app, image, ctx);
            None
        }
        StreamingAction::ImageGenerationCompleted {
            stream_id,
            model,
            images,
        } => image_generation::completed(app, stream_id, model, images, ctx),
        StreamingAction::ImageGenerationFailed {
            stream_id,
            model,
            message,
        } => image_generation::failed(app, stream_id, model, message, ctx),
        StreamingAction::StreamToolCallDelta { delta, stream_id } => {
            if !app.is_current_stream(stream_id) {
                return None;
            }
            lifecycle::append_tool_call_delta(app, delta);
            None
        }
        StreamingAction::StreamThinking { stream_id } => {
            if app.is_current_stream(stream_id) {
                app.ui.set_thinking(true);
            }
            None
        }
        StreamingAction::StreamThinkingText {
            text,
            new_section,
            stream_id,
        } => {
            if app.is_current_stream(stream_id) {
                if new_section {
                    app.ui.thinking.start_section();
                }
                app.ui.thinking.push(&text);
            }
            None
        }
        StreamingAction::StreamReplay { replay, stream_id } => {
            if app.is_current_stream(stream_id) {
                app.session.tool_pipeline.replay = Some(replay);
            }
            None
        }
        StreamingAction::ToolPermissionDecision { decision } => {
            tool_calls::handle_tool_permission_decision(app, decision, ctx)
        }
        StreamingAction::ToolCallCompleted {
            stream_id,
            tool_name,
            tool_call_id,
            result,
        } => {
            if !app.is_current_stream(stream_id) {
                return None;
            }
            tool_calls::handle_tool_call_completed(app, tool_name, tool_call_id, result, ctx)
        }
        StreamingAction::McpPromptCompleted { request, result } => {
            handle_mcp_prompt_completed(app, request, result, ctx)
        }
        StreamingAction::McpServerRequestReceived { request } => {
            sampling::handle_mcp_server_request(app, *request, ctx)
        }
        StreamingAction::McpServerRequestCancelled {
            server_id,
            request_id,
        } => {
            elicitation::handle_cancelled_request(app, &server_id, &request_id, ctx);
            None
        }
        StreamingAction::McpListsChanged { server_id } => {
            mcp_gate::handle_mcp_lists_changed(app, server_id)
        }
        StreamingAction::McpListsReloaded { server, lists } => {
            mcp_gate::handle_mcp_lists_reloaded(app, *server, &lists)
        }
        StreamingAction::McpSamplingFinished => sampling::handle_mcp_sampling_finished(app, ctx),
        StreamingAction::StreamErrored { message, stream_id } => {
            if !app.is_current_stream(stream_id) {
                return None;
            }
            errors::handle_stream_error(app, message, ctx)
        }
        StreamingAction::StreamUsage { usage, stream_id } => {
            if app.is_current_stream(stream_id) {
                app.session
                    .usage
                    .get_or_insert_with(Default::default)
                    .update(usage);
            }
            None
        }
        StreamingAction::StreamNotice { message, stream_id } => {
            if app.is_current_stream(stream_id) {
                app.conversation().set_status(message);
            }
            None
        }
        StreamingAction::StreamRetrying { status, stream_id } => {
            if app.is_current_stream(stream_id) {
                app.ui.set_retry_status(status);
            }
            None
        }
        StreamingAction::StreamIncomplete { reason, stream_id } => {
            if app.is_current_stream(stream_id) {
                lifecycle::report_incomplete_response(app, &reason, ctx);
            }
            None
        }
        StreamingAction::StreamCompleted { stream_id } => {
            if !app.is_current_stream(stream_id) {
                return None;
            }
            lifecycle::finalize_stream(app, ctx)
        }
        StreamingAction::Compacted { pending, result } => {
            pending.finish(app, result, ctx);
            None
        }
        StreamingAction::CancelStreaming => {
            if app.ui.activity_kind() == Some(crate::app::ActivityKind::ImageGeneration) {
                image_generation::cancel(app, ctx);
            } else {
                app.cancel_current_stream();
            }
            None
        }
        StreamingAction::SubmitMessage { message } => {
            lifecycle::spawn_stream_for_message(app, message, ctx)
        }
        StreamingAction::RefineLastMessage { prompt } => {
            lifecycle::refine_last_message(app, prompt, ctx)
        }
        StreamingAction::RetryLastMessage => lifecycle::retry_last_message(app, ctx),
    }
}

fn handle_mcp_prompt_completed(
    app: &mut App,
    request: McpPromptRequest,
    result: Result<rust_mcp_schema::GetPromptResult, String>,
    ctx: AppActionContext,
) -> Option<AppCommand> {
    app.clear_status();

    let prompt_result = match result {
        Ok(result) => result,
        Err(err) => {
            app.conversation().add_command_output(
                AppMessageKind::Error,
                format!(
                    "MCP prompt {}:{} failed: {}",
                    request.server_id, request.prompt_name, err
                ),
            );
            return None;
        }
    };

    if prompt_result.messages.is_empty() {
        app.conversation().add_command_output(
            AppMessageKind::Warning,
            format!(
                "MCP prompt {}:{} returned no messages.",
                request.server_id, request.prompt_name
            ),
        );
        return None;
    }

    app.ui.focus_transcript();
    app.enable_auto_scroll();

    let term_width = ctx.term_width.max(1);
    let term_height = ctx.term_height.max(1);

    {
        let mut conversation = app.conversation();
        conversation.remove_trailing_empty_assistant_messages();
        for message in prompt_result.messages.iter() {
            let content = prompt_message_content_to_string(message);
            let role = match message.role {
                Role::User => TranscriptRole::User,
                Role::Assistant => TranscriptRole::Assistant,
            };
            conversation.add_message(Message::new(role, content));
        }

        conversation.add_app_message(
            AppMessageKind::Info,
            format!(
                "Applied MCP prompt {}:{}.",
                request.server_id, request.prompt_name
            ),
        );
    }

    app.usage_log.start_turn();
    let (cancel_token, stream_id, api_messages) = {
        let mut conversation = app.conversation();
        let (cancel_token, stream_id) = conversation.start_new_stream();
        let api_messages = conversation.api_messages_from_history();
        conversation.add_assistant_placeholder();
        (cancel_token, stream_id, api_messages)
    };
    app.scroll_to_latest(term_width, term_height);

    Some(AppCommand::SpawnStream(app.build_stream_params(
        api_messages,
        cancel_token,
        stream_id,
    )))
}

fn prompt_message_content_to_string(message: &PromptMessage) -> String {
    prompt_content_to_string(&message.content)
}

fn prompt_content_to_string(content: &ContentBlock) -> String {
    match content {
        ContentBlock::TextContent(text) => text.text.clone(),
        _ => serde_json::to_string(content)
            .unwrap_or_else(|_| "Unsupported prompt content.".to_string()),
    }
}

fn is_mcp_yolo_enabled(app: &App, server_id: &str) -> bool {
    if server_id == builtin_tools::BUILTIN_TOOLS_SERVER_ID {
        return app.config.builtin_tools.yolo;
    }
    app.mcp
        .server(server_id)
        .map(|server| server.config.is_yolo())
        .unwrap_or(false)
}

pub(super) fn resolve_server_label(app: &App, server_id: &str) -> String {
    if server_id == builtin_tools::BUILTIN_TOOLS_SERVER_ID {
        return "Built-in tools".to_string();
    }
    if server_id.eq_ignore_ascii_case(MCP_SESSION_MEMORY_SERVER_ID) {
        return "Instant recall".to_string();
    }
    app.mcp
        .server(server_id)
        .map(|server| {
            if server.config.display_name.trim().is_empty() {
                server.config.id.clone()
            } else {
                server.config.display_name.clone()
            }
        })
        .unwrap_or_else(|| server_id.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::config::data::McpServerConfig;
    use crate::core::tool_call::ToolCallRequest;
    use crate::mcp::events::McpList;
    use crate::utils::test_utils::create_test_app;
    use rust_mcp_schema::{ListToolsResult, Tool, ToolInputSchema};

    #[test]
    fn late_tool_result_cannot_attach_to_a_new_stream_with_the_same_call_id() {
        let mut app = create_test_app();
        app.session.current_stream_id = 2;
        app.session.tool_pipeline.active_tool_request = Some(ToolCallRequest {
            server_id: "alpha".into(),
            tool_name: "lookup".into(),
            arguments: None,
            raw_arguments: "{}".into(),
            tool_call_id: Some("reused-id".into()),
        });
        assert!(handle_streaming_action(
            &mut app,
            StreamingAction::ToolCallCompleted {
                stream_id: 1,
                tool_name: "lookup".into(),
                tool_call_id: Some("reused-id".into()),
                result: Ok(crate::core::tool_call::ToolCallOutput::Text(
                    "previous stream result".into()
                )),
            },
            default_ctx(),
        )
        .is_none());
        assert!(app.session.tool_pipeline.active_tool_request.is_some());
        assert!(app.session.tool_pipeline.tool_results.is_empty());
    }

    #[test]
    fn changed_mcp_lists_are_reloaded_once_connected() {
        let mut app = create_test_app();
        add_test_tool(
            &mut app,
            "alpha",
            "lookup",
            ToolInputSchema::new(vec![], None, None),
        );
        let report = |app: &mut App| {
            let action = StreamingAction::McpListsChanged {
                server_id: "alpha".into(),
            };
            handle_streaming_action(app, action, default_ctx())
        };
        let stale = app.mcp.server("alpha").unwrap().stale_lists.clone();
        stale.mark(&[McpList::Tools]);
        assert!(report(&mut app).is_none(), "the server isn't connected yet");

        app.mcp.server_mut("alpha").unwrap().connected = true;
        let command = report(&mut app);
        assert!(matches!(command, Some(AppCommand::ReloadMcpLists { .. })));
        assert!(report(&mut app).is_none(), "a reload is under way");
        let lists = stale.take();

        stale.mark(&[McpList::Prompts]);
        let server = Box::new(app.mcp.server("alpha").unwrap().clone());
        let action = StreamingAction::McpListsReloaded { server, lists };
        let command = handle_streaming_action(&mut app, action, default_ctx());
        assert!(matches!(command, Some(AppCommand::ReloadMcpLists { .. })));
    }

    pub(super) fn default_ctx() -> AppActionContext {
        AppActionContext {
            term_width: 80,
            term_height: 24,
        }
    }

    #[test]
    fn append_response_image_ignores_stale_stream_and_appends_current_response() {
        use crate::utils::test_utils::test_png_attachment;

        let mut app = create_test_app();
        app.session.current_stream_id = 3;
        {
            let mut conversation = app.conversation();
            conversation.add_user_message("Draw".to_string());
        }
        let image = test_png_attachment(16, 16);

        handle_streaming_action(
            &mut app,
            StreamingAction::AppendResponseImage {
                image: image.clone(),
                stream_id: 2,
            },
            default_ctx(),
        );
        assert!(app.ui.messages.back().expect("message").images.is_empty());

        handle_streaming_action(
            &mut app,
            StreamingAction::AppendResponseImage {
                image: image.clone(),
                stream_id: 3,
            },
            default_ctx(),
        );
        assert_eq!(app.ui.messages.back().expect("message").images, vec![image]);
        assert!(app.session.has_received_assistant_message);
    }

    pub(super) fn add_test_tool(
        app: &mut App,
        server_id: &str,
        tool_name: &str,
        input_schema: ToolInputSchema,
    ) {
        app.config.mcp_servers.push(McpServerConfig {
            id: server_id.to_string(),
            display_name: "Alpha MCP".to_string(),
            base_url: Some("https://mcp.example.com".to_string()),
            command: None,
            args: None,
            env: None,
            secret_name: None,
            headers: None,
            transport: Some("streamable-http".to_string()),
            allowed_tools: None,
            protocol_version: None,
            enabled: Some(true),
            tool_payloads: None,
            tool_payload_window: None,
            tool_timeout: None,
            instructions: None,
            yolo: None,
        });
        app.mcp = crate::mcp::client::McpClientManager::from_config(&app.config);

        let tool = Tool {
            annotations: None,
            description: Some("Test tool".to_string()),
            execution: None,
            icons: Vec::new(),
            input_schema,
            meta: None,
            name: tool_name.to_string(),
            output_schema: None,
            title: None,
        };

        if let Some(server) = app.mcp.server_mut(server_id) {
            server.set_cached_tools(ListToolsResult {
                meta: None,
                next_cursor: None,
                tools: vec![tool],
            });
        } else {
            panic!("missing MCP server state");
        }
    }
}

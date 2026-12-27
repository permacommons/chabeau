use super::{is_mcp_yolo_enabled, resolve_server_label, App, AppActionContext, AppCommand};
use crate::app::session::McpSamplingRequest;
use crate::app::ui_state::ToolPromptRequest;
use crate::core::mcp_sampling::{
    build_sampling_messages, serialize_sampling_params, summarize_sampling_request,
};
use crate::mcp::message::ServerRequest;
use crate::mcp::permissions::ToolPermissionDecision;
use rust_mcp_schema::schema_utils::ServerJsonrpcRequest;
use rust_mcp_schema::{ClientCapabilities, ClientSampling, RpcError};
use tracing::debug;

pub(super) fn handle_mcp_server_request(
    app: &mut App,
    request: crate::mcp::events::McpServerRequest,
    ctx: AppActionContext,
) -> Option<AppCommand> {
    debug!(
        server_id = %request.server_id,
        request_id = ?request.request.id(),
        method = %request.request.method(),
        "Received MCP server request"
    );
    if app.session.mcp_disabled {
        return Some(AppCommand::SendMcpServerError {
            server_id: request.server_id,
            request_id: request.request.id().clone(),
            error: RpcError::internal_error().with_message("MCP is disabled."),
        });
    }

    let request_id = request.request.id().clone();
    let incoming = match request.request {
        ServerRequest::Elicitation { params, .. } => {
            return super::elicitation::handle_elicitation(
                app,
                request.server_id,
                request_id,
                &params,
            );
        }
        ServerRequest::Other(incoming) => incoming,
    };

    let capabilities = ClientCapabilities {
        sampling: Some(ClientSampling::default()),
        ..ClientCapabilities::default()
    };
    if let Err(err) = capabilities.can_handle_request(&incoming) {
        return Some(AppCommand::SendMcpServerError {
            server_id: request.server_id,
            request_id,
            error: err,
        });
    }

    let ServerJsonrpcRequest::CreateMessageRequest(create_request) = *incoming else {
        return Some(AppCommand::SendMcpServerError {
            server_id: request.server_id,
            request_id,
            error: RpcError::method_not_found()
                .with_message("Unsupported MCP request from server."),
        });
    };

    let messages = match build_sampling_messages(&create_request) {
        Ok(messages) => messages,
        Err(err) => {
            return Some(AppCommand::SendMcpServerError {
                server_id: request.server_id,
                request_id: create_request.id.clone(),
                error: RpcError::invalid_params().with_message(&err),
            });
        }
    };

    app.session
        .tool_pipeline
        .pending_sampling_queue
        .push_back(McpSamplingRequest {
            server_id: request.server_id,
            request: create_request,
            messages,
        });

    advance_sampling_queue(app, ctx)
}

pub(super) fn handle_sampling_permission_decision(
    app: &mut App,
    request: McpSamplingRequest,
    decision: ToolPermissionDecision,
    ctx: AppActionContext,
) -> Option<AppCommand> {
    app.ui.cancel_tool_prompt();
    app.clear_status();

    match decision {
        ToolPermissionDecision::AllowOnce | ToolPermissionDecision::AllowReadOnly => {}
        ToolPermissionDecision::AllowSession | ToolPermissionDecision::Block => app
            .mcp_permissions
            .record(&request.server_id, crate::mcp::MCP_SAMPLING_TOOL, decision),
        ToolPermissionDecision::DenyOnce => {}
    }

    if matches!(
        decision,
        ToolPermissionDecision::DenyOnce | ToolPermissionDecision::Block
    ) {
        let message = match decision {
            ToolPermissionDecision::Block => "Sampling blocked by user.",
            _ => "Sampling denied by user.",
        };
        return Some(AppCommand::SendMcpServerError {
            server_id: request.server_id,
            request_id: request.request.id.clone(),
            error: RpcError {
                code: crate::mcp::MCP_DECLINED_BY_USER,
                message: message.to_string(),
                data: None,
            },
        });
    }

    app.session.tool_pipeline.active_sampling_request = Some(request.clone());
    set_status_for_sampling_run(app, &request, ctx);
    Some(AppCommand::RunMcpSampling(Box::new(request)))
}

pub(super) fn handle_mcp_sampling_finished(
    app: &mut App,
    ctx: AppActionContext,
) -> Option<AppCommand> {
    app.session.tool_pipeline.active_sampling_request = None;
    if let Some(request) = app.session.tool_pipeline.active_tool_request.clone() {
        super::tool_queue::set_status_for_tool_run(app, &request, ctx);
    } else {
        app.end_tool_operation_if_active();
    }
    advance_sampling_queue(app, ctx)
}

fn advance_sampling_queue(app: &mut App, ctx: AppActionContext) -> Option<AppCommand> {
    debug!(
        pending = app.session.tool_pipeline.pending_sampling_queue.len(),
        active = app.session.tool_pipeline.active_sampling_request.is_some(),
        "Advance MCP sampling queue"
    );
    if app.session.tool_pipeline.active_sampling_request.is_some() {
        return None;
    }

    if app.ui.tool_prompt().is_some() {
        return None;
    }

    let request = app
        .session
        .tool_pipeline
        .pending_sampling_queue
        .pop_front()?;
    debug!(
        server_id = %request.server_id,
        request_id = ?request.request.id,
        pending = app.session.tool_pipeline.pending_sampling_queue.len(),
        "Dequeued MCP sampling request"
    );

    if is_mcp_yolo_enabled(app, &request.server_id) {
        app.session.tool_pipeline.active_sampling_request = Some(request.clone());
        set_status_for_sampling_run(app, &request, ctx);
        return Some(AppCommand::RunMcpSampling(Box::new(request)));
    }

    if let Some(decision) = app
        .mcp_permissions
        .decision_for(&request.server_id, crate::mcp::MCP_SAMPLING_TOOL)
    {
        if decision == ToolPermissionDecision::Block {
            return Some(AppCommand::SendMcpServerError {
                server_id: request.server_id,
                request_id: request.request.id.clone(),
                error: RpcError {
                    code: crate::mcp::MCP_DECLINED_BY_USER,
                    message: "Sampling blocked by user.".to_string(),
                    data: None,
                },
            });
        }

        if decision == ToolPermissionDecision::AllowSession {
            debug!(
                server_id = %request.server_id,
                request_id = ?request.request.id,
                "Auto-allowing sampling for session"
            );
            app.session.tool_pipeline.active_sampling_request = Some(request.clone());
            set_status_for_sampling_run(app, &request, ctx);
            return Some(AppCommand::RunMcpSampling(Box::new(request)));
        }
    }

    let server_name = resolve_server_label(app, &request.server_id);
    let args_summary = summarize_sampling_request(&request.request);
    let raw_arguments = serialize_sampling_params(&request.request);
    debug!(
        server_id = %request.server_id,
        request_id = ?request.request.id,
        "Prompting user for sampling permission"
    );
    app.session.tool_pipeline.active_sampling_request = Some(request.clone());
    let display_name = format!(
        "Allow {} to generate text with {}?",
        server_name, app.session.model
    );
    app.ui.start_tool_prompt(ToolPromptRequest {
        server_id: request.server_id,
        server_name,
        tool_name: crate::mcp::MCP_SAMPLING_TOOL.to_string(),
        display_name: Some(display_name),
        args_summary,
        raw_arguments,
        batch_index: 0,
        hint: None,
    });
    None
}

fn set_status_for_sampling_run(
    app: &mut App,
    _request: &McpSamplingRequest,
    ctx: AppActionContext,
) {
    let _token = app.begin_mcp_operation();
    app.scroll_to_latest(ctx.term_width, ctx.term_height);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::utils::test_utils::create_test_app;

    fn default_ctx() -> AppActionContext {
        AppActionContext {
            term_width: 80,
            term_height: 24,
        }
    }

    #[test]
    fn sampling_finished_clears_active_request() {
        let mut app = create_test_app();
        let params = rust_mcp_schema::CreateMessageRequestParams {
            include_context: None,
            max_tokens: 16,
            messages: vec![],
            meta: None,
            metadata: None,
            model_preferences: None,
            stop_sequences: vec![],
            system_prompt: None,
            task: None,
            temperature: None,
            tool_choice: None,
            tools: vec![],
        };
        app.session.tool_pipeline.active_sampling_request =
            Some(crate::app::session::McpSamplingRequest {
                server_id: "s".into(),
                request: rust_mcp_schema::CreateMessageRequest::new(
                    rust_mcp_schema::RequestId::Integer(1),
                    params,
                ),
                messages: vec![],
            });
        let _ = handle_mcp_sampling_finished(&mut app, default_ctx());
        assert!(app.session.tool_pipeline.active_sampling_request.is_none());
    }
}

use std::time::Duration;

use serde::Serialize;
use tokio_util::sync::CancellationToken;
use tracing::debug;

use crate::api::ChatRequest;
use crate::app::StreamingAction;
use crate::chat_loop::AppHandle;
use crate::core::mcp_auth::McpTokenStore;
use crate::core::mcp_sampling::{build_sampling_result_content, map_finish_reason};
use crate::core::tool_call::{ToolCallOutput, ToolCallRequest};
use crate::mcp::client::McpServerState;
use rust_mcp_schema::schema_utils::ResultFromClient;
use rust_mcp_schema::{CreateMessageResult, Role};

use super::ExecutorContext;

/// How long a tool result may wait for the new list if the call changed the tools.
const MCP_TOOLS_WAIT: Duration = Duration::from_secs(1);
const MCP_SAMPLING_DEFAULT_TIMEOUT: Duration = Duration::from_secs(300);
const MCP_SAMPLING_SEND_TIMEOUT: Duration = Duration::from_secs(10);

pub fn spawn_mcp_tool_call(context: ExecutorContext, request: ToolCallRequest, stream_id: u64) {
    tokio::spawn(async move {
        let ctx = context.action_context();

        let mut call_context = match context
            .app
            .read(|app| {
                app.is_current_stream(stream_id).then(|| {
                    if app.session.has_stale_stream_origin() {
                        None
                    } else {
                        app.mcp.tool_call_context(&request.server_id)
                    }
                })
            })
            .await
        {
            Some(Some(call_context)) => call_context,
            None => return,
            Some(None) => {
                context.dispatcher.dispatch_many(
                    [StreamingAction::ToolCallCompleted {
                        stream_id,
                        tool_name: request.tool_name.clone(),
                        tool_call_id: request.tool_call_id.clone(),
                        result: Err("MCP server not available.".to_string()),
                    }],
                    ctx,
                );
                return;
            }
        };

        let result = if request
            .tool_name
            .eq_ignore_ascii_case(crate::mcp::MCP_READ_RESOURCE_TOOL)
        {
            let uri = match request
                .arguments
                .as_ref()
                .and_then(|args: &serde_json::Map<String, serde_json::Value>| args.get("uri"))
                .and_then(|value: &serde_json::Value| value.as_str())
            {
                Some(uri) => uri.to_string(),
                None => {
                    context.dispatcher.dispatch_many(
                        [StreamingAction::ToolCallCompleted {
                            stream_id,
                            tool_name: request.tool_name.clone(),
                            tool_call_id: request.tool_call_id.clone(),
                            result: Err("Resource read requires uri.".to_string()),
                        }],
                        ctx,
                    );
                    return;
                }
            };

            run_cancellable(
                context.cancel_token.as_ref(),
                crate::mcp::client::execute_resource_read(&mut call_context, &uri),
            )
            .await
            .map(|result| serialize_mcp_result(&result))
        } else if request
            .tool_name
            .eq_ignore_ascii_case(crate::mcp::MCP_LIST_RESOURCES_TOOL)
        {
            let Some(arguments) = request.arguments.as_ref() else {
                context.dispatcher.dispatch_many(
                    [StreamingAction::ToolCallCompleted {
                        stream_id,
                        tool_name: request.tool_name.clone(),
                        tool_call_id: request.tool_call_id.clone(),
                        result: Err("Resource list arguments are required.".to_string()),
                    }],
                    ctx,
                );
                return;
            };

            let (kind, cursor) = match crate::app::actions::parse_resource_list_kind(arguments) {
                Ok(values) => values,
                Err(error) => {
                    context.dispatcher.dispatch_many(
                        [StreamingAction::ToolCallCompleted {
                            stream_id,
                            tool_name: request.tool_name.clone(),
                            tool_call_id: request.tool_call_id.clone(),
                            result: Err(error),
                        }],
                        ctx,
                    );
                    return;
                }
            };

            match kind {
                crate::app::actions::ResourceListKind::Resources => run_cancellable(
                    context.cancel_token.as_ref(),
                    crate::mcp::client::execute_resource_list(&mut call_context, cursor),
                )
                .await
                .map(|result| serialize_mcp_result(&result)),
                crate::app::actions::ResourceListKind::Templates => run_cancellable(
                    context.cancel_token.as_ref(),
                    crate::mcp::client::execute_resource_template_list(&mut call_context, cursor),
                )
                .await
                .map(|result| serialize_mcp_result(&result)),
            }
        } else {
            run_cancellable(
                context.cancel_token.as_ref(),
                crate::mcp::client::execute_tool_call(&mut call_context, &request),
            )
            .await
            .map(|result| serialize_mcp_result(&result))
        };

        if result.is_ok() {
            // Some servers offer more tools after a call. The model should have them when
            // it sees the result.
            let tools = tokio::time::timeout(MCP_TOOLS_WAIT, call_context.wait_for_tools());
            let _ = run_cancellable(context.cancel_token.as_ref(), async { Ok(tools.await) }).await;
        }

        let session_id = call_context.session_id.clone();
        let error = result.as_ref().err().cloned();
        context
            .app
            .update(|app| {
                app.mcp
                    .update_tool_call_session(&call_context.server_id, session_id, error);
            })
            .await;

        context.dispatcher.dispatch_many(
            [StreamingAction::ToolCallCompleted {
                stream_id,
                tool_name: request.tool_name.clone(),
                tool_call_id: request.tool_call_id.clone(),
                result: result.map(ToolCallOutput::Structured),
            }],
            ctx,
        );
    });
}

pub fn spawn_mcp_prompt_call(
    context: ExecutorContext,
    request: crate::core::tool_call::McpPromptRequest,
) {
    tokio::spawn(async move {
        let ctx = context.action_context();

        let mut call_context = match context
            .app
            .read(|app| app.mcp.prompt_call_context(&request.server_id))
            .await
        {
            Some(call_context) => call_context,
            None => {
                context.dispatcher.dispatch_many(
                    [StreamingAction::McpPromptCompleted {
                        request,
                        result: Err("MCP server not available.".to_string()),
                    }],
                    ctx,
                );
                return;
            }
        };

        let result = crate::mcp::client::execute_prompt(&mut call_context, &request).await;

        let session_id = call_context.session_id.clone();
        let error = result.as_ref().err().cloned();
        context
            .app
            .update(|app| {
                app.mcp
                    .update_prompt_session(&call_context.server_id, session_id, error);
            })
            .await;

        context.dispatcher.dispatch_many(
            [StreamingAction::McpPromptCompleted { request, result }],
            ctx,
        );
    });
}

pub fn spawn_mcp_sampling_call(
    context: ExecutorContext,
    request: crate::app::session::McpSamplingRequest,
) {
    tokio::spawn(async move {
        let start = std::time::Instant::now();
        let ctx = context.action_context();

        let (target, usage) = context
            .app
            .read(|app| {
                (
                    app.model_target(),
                    app.usage_log.track(
                        &app.session.provider_name,
                        &app.session.model,
                        crate::core::usage::RequestKind::Sampling,
                    ),
                )
            })
            .await;

        debug!(
            server_id = %request.server_id,
            request_id = ?request.request.id,
            "Starting MCP sampling request"
        );

        let messages = request.messages;
        let stop = if request.request.params.stop_sequences.is_empty() {
            None
        } else {
            Some(request.request.params.stop_sequences.clone())
        };

        let chat_request = ChatRequest {
            model: target.model.clone(),
            messages,
            max_tokens: Some(request.request.params.max_tokens),
            temperature: request.request.params.temperature,
            stop,
            ..Default::default()
        };

        let mut request_context = match context
            .app
            .read(|app| app.mcp.server_request_context(&request.server_id))
            .await
        {
            Some(request_context) => request_context,
            None => {
                context
                    .dispatcher
                    .dispatch_many([StreamingAction::McpSamplingFinished], ctx);
                return;
            }
        };

        let default_sampling_timeout = MCP_SAMPLING_DEFAULT_TIMEOUT;
        let sampling_timeout =
            crate::core::mcp_sampling::sampling_timeout_for_request(&request.request)
                .unwrap_or(default_sampling_timeout);

        let completion = match tokio::time::timeout(
            sampling_timeout,
            crate::core::chat_stream::request_chat_completion(&target, chat_request, usage),
        )
        .await
        {
            Ok(result) => result,
            Err(_) => Err(format!(
                "Sampling timed out after {}s",
                sampling_timeout.as_secs()
            )),
        };

        if context
            .cancel_token
            .as_ref()
            .is_some_and(CancellationToken::is_cancelled)
        {
            let session_id = request_context.session_id.clone();
            context
                .app
                .update(|app| {
                    app.mcp.update_server_request_session(
                        &request_context.server_id,
                        session_id,
                        Some("MCP operation interrupted by user.".to_string()),
                    );
                })
                .await;
            context
                .dispatcher
                .dispatch_many([StreamingAction::McpSamplingFinished], ctx);
            return;
        }

        let send_operation = tokio::time::timeout(MCP_SAMPLING_SEND_TIMEOUT, async {
            match completion {
                Ok(result) => {
                    let content = build_sampling_result_content(result.content, result.images);
                    let create_result = CreateMessageResult {
                        content,
                        meta: None,
                        model: target.model.clone(),
                        role: Role::Assistant,
                        stop_reason: map_finish_reason(result.finish_reason),
                    };
                    crate::mcp::client::send_client_result(
                        &mut request_context,
                        request.request.id.clone(),
                        ResultFromClient::CreateMessageResult(create_result),
                    )
                    .await
                }
                Err(error) => {
                    debug!(
                        server_id = %request.server_id,
                        request_id = ?request.request.id,
                        error = %error,
                        elapsed_ms = start.elapsed().as_millis(),
                        "MCP sampling completion failed"
                    );
                    crate::mcp::client::send_client_error(
                        &mut request_context,
                        request.request.id.clone(),
                        rust_mcp_schema::RpcError::internal_error().with_message(&error),
                    )
                    .await
                }
            }
        });

        let send_result = if let Some(token) = context.cancel_token.as_ref() {
            tokio::select! {
                _ = token.cancelled() => Err("MCP operation interrupted by user.".to_string()),
                timed = send_operation => {
                    match timed {
                        Ok(result) => result,
                        Err(_) => Err("Timed out sending MCP sampling response.".to_string()),
                    }
                }
            }
        } else {
            match send_operation.await {
                Ok(result) => result,
                Err(_) => Err("Timed out sending MCP sampling response.".to_string()),
            }
        };

        let session_id = request_context.session_id.clone();
        let error = send_result.err();
        context
            .app
            .update(|app| {
                app.mcp.update_server_request_session(
                    &request_context.server_id,
                    session_id,
                    error,
                );
            })
            .await;

        context
            .dispatcher
            .dispatch_many([StreamingAction::McpSamplingFinished], ctx);
    });
}

pub fn spawn_mcp_server_error(
    context: ExecutorContext,
    server_id: String,
    request_id: rust_mcp_schema::RequestId,
    error: rust_mcp_schema::RpcError,
) {
    tokio::spawn(async move {
        let ctx = context.action_context();

        let mut request_context = match context
            .app
            .read(|app| app.mcp.server_request_context(&server_id))
            .await
        {
            Some(request_context) => request_context,
            None => {
                context
                    .dispatcher
                    .dispatch_many([StreamingAction::McpSamplingFinished], ctx);
                return;
            }
        };

        let send_result =
            crate::mcp::client::send_client_error(&mut request_context, request_id, error).await;
        let session_id = request_context.session_id.clone();
        let error = send_result.err();
        context
            .app
            .update(|app| {
                app.mcp.update_server_request_session(
                    &request_context.server_id,
                    session_id,
                    error,
                );
            })
            .await;

        context
            .dispatcher
            .dispatch_many([StreamingAction::McpSamplingFinished], ctx);
    });
}

/// Loads the lists again that a server reported as changed.
pub fn spawn_mcp_list_reload(context: ExecutorContext, server_id: String, delay: Duration) {
    tokio::spawn(async move {
        tokio::time::sleep(delay).await;
        let copy = context
            .app
            .read(|app| app.mcp.copy_with_server(&server_id))
            .await;
        let Some(mut mcp) = copy else { return };
        let Some(server) = mcp.server(&server_id) else {
            return;
        };
        let lists = server.stale_lists.take();
        debug!(%server_id, ?lists, "Reloading changed MCP lists");
        mcp.refresh_lists(&server_id, &lists).await;
        if let Some(server) = mcp.server(&server_id) {
            let server = Box::new(server.clone());
            context.dispatcher.dispatch_many(
                [StreamingAction::McpListsReloaded { server, lists }],
                context.action_context(),
            );
        }
    });
}

pub fn spawn_mcp_refresh(context: ExecutorContext, server_id: String) {
    tokio::spawn(async move {
        let ctx = context.action_context();
        let mcp_disabled = context.app.read(|app| app.session.mcp_disabled).await;
        let (server, report) = if mcp_disabled {
            let report = "MCP: **disabled for this session**\nMCP refresh skipped.".to_string();
            (None, report)
        } else {
            refresh_server(&context.app, &server_id).await
        };
        context.dispatcher.dispatch_many(
            [StreamingAction::McpRefreshCompleted { server, report }],
            ctx,
        );
    });
}

/// Reconnects a server on a copy of the MCP state and describes the result.
async fn refresh_server(app: &AppHandle, server_id: &str) -> (Option<Box<McpServerState>>, String) {
    let (mut mcp, env_only) = app
        .read(|app| (app.mcp.clone(), app.session.startup_env_only))
        .await;
    let keyring_enabled = !cfg!(test) && !env_only;
    let token_store = McpTokenStore::new_with_keyring(keyring_enabled);

    mcp.connect_server(server_id, &token_store).await;
    mcp.refresh_tools(server_id).await;
    mcp.refresh_resources(server_id).await;
    mcp.refresh_resource_templates(server_id).await;
    mcp.refresh_prompts(server_id).await;

    match mcp.server(server_id) {
        Some(server) => {
            let report =
                crate::commands::build_mcp_server_output(server, keyring_enabled, &token_store);
            (Some(Box::new(server.clone())), report)
        }
        None => (None, format!("Unknown MCP server: {server_id}")),
    }
}

fn serialize_mcp_result<T: Serialize>(result: &T) -> String {
    serde_json::to_string_pretty(result)
        .unwrap_or_else(|_| "Unable to serialize MCP result.".to_string())
}

pub async fn run_cancellable<F, T>(
    cancel_token: Option<&CancellationToken>,
    operation: F,
) -> Result<T, String>
where
    F: std::future::Future<Output = Result<T, String>>,
{
    if let Some(token) = cancel_token {
        tokio::select! {
            _ = token.cancelled() => Err("MCP operation interrupted by user.".to_string()),
            result = operation => result,
        }
    } else {
        operation.await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::actions::{AppAction, AppActionDispatcher};
    use crate::chat_loop::AppHandle;
    use crate::ui::theme::Theme;
    use ratatui::prelude::Size;
    use serde_json::{Map, Value};
    use std::sync::Arc;
    use std::time::Duration;
    use tokio::sync::Mutex;

    fn app_handle() -> AppHandle {
        let app = crate::app::App::new_test_app(Theme::dark_default(), true, true);
        AppHandle::new(Arc::new(Mutex::new(app)))
    }

    #[tokio::test]
    async fn run_cancellable_returns_cancelled_error() {
        let token = CancellationToken::new();
        token.cancel();

        let result = run_cancellable(Some(&token), async {
            tokio::time::sleep(Duration::from_millis(5)).await;
            Ok::<_, String>(())
        })
        .await;

        assert_eq!(
            result,
            Err("MCP operation interrupted by user.".to_string())
        );
    }

    #[tokio::test]
    async fn spawn_mcp_tool_call_dispatches_missing_server_error() {
        let app = app_handle();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let dispatcher = AppActionDispatcher::new(tx);
        let context = ExecutorContext {
            app,
            dispatcher,
            cancel_token: None,
            term_size: Size::new(80, 24),
        };

        let request = ToolCallRequest {
            server_id: "missing".to_string(),
            tool_name: "tool".to_string(),
            arguments: Some(Map::from_iter([("a".to_string(), Value::from(1))])),
            raw_arguments: "{\"a\":1}".to_string(),
            tool_call_id: Some("call-1".to_string()),
        };

        spawn_mcp_tool_call(context, request, 0);

        let action = tokio::time::timeout(Duration::from_secs(2), rx.recv())
            .await
            .expect("action timeout")
            .expect("action missing");

        assert!(matches!(
            action.action,
            AppAction::Streaming(StreamingAction::ToolCallCompleted { result: Err(_), .. })
        ));
    }
}

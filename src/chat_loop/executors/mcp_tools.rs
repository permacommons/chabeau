use std::time::Duration;

use crate::core::tool_history::CALL_INTERRUPTED;
use serde::Serialize;
use tokio_util::sync::CancellationToken;
use tracing::debug;

use crate::api::ChatRequest;
use crate::app::actions::{parse_resource_list_kind, ResourceListKind};
use crate::app::{App, StreamingAction};
use crate::chat_loop::AppHandle;
use crate::core::mcp_auth::McpTokenStore;
use crate::core::mcp_sampling::{build_sampling_result_content, map_finish_reason};
use crate::core::tool_call::{ToolCallOutput, ToolCallRequest};
use crate::mcp::client::{
    execute_prompt, execute_resource_list, execute_resource_read, execute_resource_template_list,
    execute_tool_call, send_answer, McpConnection, McpServerState,
};
use crate::mcp::{MCP_LIST_RESOURCES_TOOL, MCP_READ_RESOURCE_TOOL};
use rust_mcp_schema::{CreateMessageResult, RequestId, Role, RpcError};

use super::ExecutorContext;

/// How long a tool result may wait for the new list if the call changed the tools.
const MCP_TOOLS_WAIT: Duration = Duration::from_secs(1);
const MCP_SAMPLING_DEFAULT_TIMEOUT: Duration = Duration::from_secs(300);
const MCP_SAMPLING_SEND_TIMEOUT: Duration = Duration::from_secs(10);

pub fn spawn_mcp_tool_call(context: ExecutorContext, request: ToolCallRequest, stream_id: u64) {
    tokio::spawn(async move {
        let connection = context
            .app
            .read(|app| {
                app.is_current_stream(stream_id).then(|| {
                    let is_stale = app.session.has_stale_stream_origin();
                    let connection = app.mcp.connection(&request.server_id);
                    connection.filter(|_| !is_stale)
                })
            })
            .await;
        let result = match connection {
            None => return,
            Some(None) => Err("MCP server not available.".to_string()),
            Some(Some(connection)) => call_mcp_tool(&context, connection, &request).await,
        };

        context.dispatcher.dispatch_many(
            [StreamingAction::ToolCallCompleted {
                stream_id,
                tool_name: request.tool_name,
                tool_call_id: request.tool_call_id,
                result: result.map(ToolCallOutput::Structured),
            }],
            context.action_context(),
        );
    });
}

/// What a tool call asks of a server.
enum McpOperation {
    ReadResource { uri: String },
    ListResources(ResourceListKind, Option<String>),
    CallTool,
}

impl McpOperation {
    fn from_request(request: &ToolCallRequest) -> Result<Self, String> {
        let arguments = request.arguments.as_ref();
        let is_tool = |name| request.tool_name.eq_ignore_ascii_case(name);
        if is_tool(MCP_READ_RESOURCE_TOOL) {
            let uri = arguments.and_then(|arguments| arguments.get("uri")?.as_str());
            let uri = uri.ok_or("Resource read requires uri.")?.to_string();
            Ok(Self::ReadResource { uri })
        } else if is_tool(MCP_LIST_RESOURCES_TOOL) {
            let arguments = arguments.ok_or("Resource list arguments are required.")?;
            let (kind, cursor) = parse_resource_list_kind(arguments)?;
            Ok(Self::ListResources(kind, cursor))
        } else {
            Ok(Self::CallTool)
        }
    }

    async fn run(
        self,
        connection: &mut McpConnection,
        request: &ToolCallRequest,
    ) -> Result<String, String> {
        match self {
            Self::ReadResource { uri } => execute_resource_read(connection, &uri)
                .await
                .map(|result| serialize_mcp_result(&result)),
            Self::ListResources(ResourceListKind::Resources, cursor) => {
                execute_resource_list(connection, cursor)
                    .await
                    .map(|result| serialize_mcp_result(&result))
            }
            Self::ListResources(ResourceListKind::Templates, cursor) => {
                execute_resource_template_list(connection, cursor)
                    .await
                    .map(|result| serialize_mcp_result(&result))
            }
            Self::CallTool => execute_tool_call(connection, request)
                .await
                .map(|result| serialize_mcp_result(&result)),
        }
    }
}

async fn call_mcp_tool(
    context: &ExecutorContext,
    mut connection: McpConnection,
    request: &ToolCallRequest,
) -> Result<String, String> {
    let operation = McpOperation::from_request(request)?;
    let cancel_token = context.cancel_token.as_ref();
    let result = run_cancellable(cancel_token, operation.run(&mut connection, request)).await;

    if result.is_ok() {
        // Some servers offer more tools after a call. The model should have them when
        // it sees the result.
        let tools = tokio::time::timeout(MCP_TOOLS_WAIT, connection.wait_for_tools());
        let _ = run_cancellable(cancel_token, async { Ok(tools.await) }).await;
    }

    let error = result.as_ref().err().cloned();
    let update = |app: &mut App| app.mcp.update_session(&connection, error);
    context.app.update(update).await;
    result
}

pub fn spawn_mcp_prompt_call(
    context: ExecutorContext,
    request: crate::core::tool_call::McpPromptRequest,
) {
    tokio::spawn(async move {
        let ctx = context.action_context();

        let mut connection = match context
            .app
            .read(|app| app.mcp.connection(&request.server_id))
            .await
        {
            Some(connection) => connection,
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

        let result = execute_prompt(&mut connection, &request).await;

        let error = result.as_ref().err().cloned();
        let update = |app: &mut App| app.mcp.update_session(&connection, error);
        context.app.update(update).await;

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

        let mut connection = match context
            .app
            .read(|app| app.mcp.connection(&request.server_id))
            .await
        {
            Some(connection) => connection,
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
            let error = Some(CALL_INTERRUPTED.to_string());
            let update = |app: &mut App| app.mcp.update_session(&connection, error);
            context.app.update(update).await;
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
                    let answer = serde_json::to_value(create_result)
                        .map_err(|err| RpcError::internal_error().with_message(err.to_string()));
                    send_answer(&mut connection, request.request.id.clone(), answer).await
                }
                Err(error) => {
                    debug!(
                        server_id = %request.server_id,
                        request_id = ?request.request.id,
                        error = %error,
                        elapsed_ms = start.elapsed().as_millis(),
                        "MCP sampling completion failed"
                    );
                    let error = RpcError::internal_error().with_message(&error);
                    let request_id = request.request.id.clone();
                    send_answer(&mut connection, request_id, Err(error)).await
                }
            }
        });

        let send_operation = async {
            let sent = send_operation.await;
            sent.unwrap_or_else(|_| Err("Timed out sending MCP sampling response.".to_string()))
        };
        let send_result = run_cancellable(context.cancel_token.as_ref(), send_operation).await;
        let error = send_result.err();
        let update = |app: &mut App| app.mcp.update_session(&connection, error);
        context.app.update(update).await;

        context
            .dispatcher
            .dispatch_many([StreamingAction::McpSamplingFinished], ctx);
    });
}

pub fn spawn_mcp_server_error(
    context: ExecutorContext,
    server_id: String,
    request_id: RequestId,
    error: RpcError,
) {
    tokio::spawn(async move {
        answer_server(&context, &server_id, request_id, Err(error)).await;
        context.dispatcher.dispatch_many(
            [StreamingAction::McpSamplingFinished],
            context.action_context(),
        );
    });
}

/// Sends the user's answer to a question.
pub fn spawn_mcp_answer(
    context: ExecutorContext,
    server_id: String,
    request_id: RequestId,
    answer: Result<serde_json::Value, RpcError>,
) {
    tokio::spawn(async move { answer_server(&context, &server_id, request_id, answer).await });
}

async fn answer_server(
    context: &ExecutorContext,
    server_id: &str,
    request_id: RequestId,
    answer: Result<serde_json::Value, RpcError>,
) {
    let connection = context.app.read(|app| app.mcp.connection(server_id)).await;
    let Some(mut connection) = connection else {
        return;
    };
    let error = send_answer(&mut connection, request_id, answer).await.err();
    let update = |app: &mut App| app.mcp.update_session(&connection, error);
    context.app.update(update).await;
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

pub fn spawn_mcp_refresh(context: ExecutorContext, server_id: String, has_report: bool) {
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
            [StreamingAction::McpRefreshCompleted {
                server,
                report: has_report.then_some(report),
            }],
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
    // Without a connection, their errors would replace the one that matters.
    if mcp.server(server_id).is_some_and(|server| server.connected) {
        mcp.refresh_tools(server_id).await;
        mcp.refresh_resources(server_id).await;
        mcp.refresh_resource_templates(server_id).await;
        mcp.refresh_prompts(server_id).await;
    }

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
            _ = token.cancelled() => Err(CALL_INTERRUPTED.to_string()),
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

        assert_eq!(result, Err(CALL_INTERRUPTED.to_string()));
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

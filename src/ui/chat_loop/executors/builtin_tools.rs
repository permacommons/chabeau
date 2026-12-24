use crate::core::app::session::ToolCallRequest;
use crate::core::app::StreamingAction;
use crate::core::builtin_tools::{self, BuiltinToolContext, BUILTIN_TOOLS_SERVER_ID};

use super::mcp_tools::run_cancellable;
use super::ExecutorContext;

enum BuiltinToolSnapshot {
    Stale,
    Unavailable(String),
    Ready(Box<BuiltinToolContext>),
}

pub fn spawn_builtin_tool_call(context: ExecutorContext, request: ToolCallRequest, stream_id: u64) {
    tokio::spawn(async move {
        let ctx = context.action_context();

        let snapshot = context
            .app
            .read(|app| {
                if !app.is_current_stream(stream_id) || app.session.has_stale_stream_origin() {
                    return BuiltinToolSnapshot::Stale;
                }
                if app.session.tools_disabled {
                    return BuiltinToolSnapshot::Unavailable(
                        "Built-in tools are disabled for this session.".to_string(),
                    );
                }
                let Some(spec) = builtin_tools::find_spec_by_model_name(&request.tool_name) else {
                    return BuiltinToolSnapshot::Unavailable(format!(
                        "Unknown built-in tool: {}",
                        request.tool_name
                    ));
                };
                if !builtin_tools::is_id_enabled(&app.config.builtin_tools.enabled, spec.id) {
                    return BuiltinToolSnapshot::Unavailable(format!(
                        "Built-in tool is disabled: {} (enable it with /tools).",
                        spec.id
                    ));
                }
                if request.server_id != BUILTIN_TOOLS_SERVER_ID {
                    return BuiltinToolSnapshot::Unavailable(
                        "Built-in tool request has an invalid origin.".to_string(),
                    );
                }
                BuiltinToolSnapshot::Ready(Box::new(BuiltinToolContext {
                    config: app.config.clone(),
                    client: app.session.client.clone(),
                    provider_name: app.session.provider_name.clone(),
                    model: app.session.model.clone(),
                    model_kind: app.session.model_kind,
                    active_provider: app.session.active_provider(),
                }))
            })
            .await;

        let result = match snapshot {
            BuiltinToolSnapshot::Stale => return,
            BuiltinToolSnapshot::Unavailable(message) => Ok(builtin_tools::error_payload(&message)),
            BuiltinToolSnapshot::Ready(tool_context) => {
                run_cancellable(context.cancel_token.as_ref(), async {
                    Ok::<String, String>(builtin_tools::execute_tool(&tool_context, &request).await)
                })
                .await
            }
        };

        context.dispatcher.dispatch_many(
            [StreamingAction::ToolCallCompleted {
                stream_id,
                tool_name: request.tool_name.clone(),
                tool_call_id: request.tool_call_id.clone(),
                result,
            }],
            ctx,
        );
    });
}

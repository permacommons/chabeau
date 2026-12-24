use crate::core::app::session::ToolCallRequest;
use crate::core::app::{App, StreamingAction};
use crate::core::builtin_tools::{
    self, BuiltinToolContext, BuiltinToolUnavailable, BUILTIN_TOOLS_SERVER_ID,
};

use super::mcp_tools::run_cancellable;
use super::ExecutorContext;

pub enum BuiltinToolGate {
    Stale,
    Unavailable(String),
    Ready,
}

/// Decide whether a dispatched built-in tool request may still run.
///
/// Settings can change while a permission prompt is open, so this is checked at
/// execution time as well as when the model's tool calls are resolved.
pub fn check_builtin_tool_gate(
    app: &App,
    request: &ToolCallRequest,
    stream_id: u64,
) -> BuiltinToolGate {
    if !app.is_current_stream(stream_id) || app.session.has_stale_stream_origin() {
        return BuiltinToolGate::Stale;
    }
    let Some(spec) = builtin_tools::find_spec_by_model_name(&request.tool_name) else {
        return BuiltinToolGate::Unavailable(format!(
            "Unknown built-in tool: {}",
            request.tool_name
        ));
    };
    if let Err(reason) =
        builtin_tools::check_available(spec, &app.config, app.session.tools_disabled)
    {
        return BuiltinToolGate::Unavailable(reason.to_string());
    }
    if builtin_tools::is_interactive_command_request(request)
        && !app.config.builtin_tools.allow_interactive_commands
    {
        return BuiltinToolGate::Unavailable(
            BuiltinToolUnavailable::InteractiveDisabled.to_string(),
        );
    }
    if request.server_id != BUILTIN_TOOLS_SERVER_ID {
        return BuiltinToolGate::Unavailable(
            "Built-in tool request has an invalid origin.".to_string(),
        );
    }
    BuiltinToolGate::Ready
}

pub fn spawn_builtin_tool_call(context: ExecutorContext, request: ToolCallRequest, stream_id: u64) {
    tokio::spawn(async move {
        let ctx = context.action_context();

        let (gate, tool_context) = context
            .app
            .read(|app| {
                let gate = check_builtin_tool_gate(app, &request, stream_id);
                let tool_context =
                    matches!(gate, BuiltinToolGate::Ready).then(|| BuiltinToolContext {
                        config: app.config.clone(),
                        client: app.session.client.clone(),
                        provider_name: app.session.provider_name.clone(),
                        model: app.session.model.clone(),
                        model_kind: app.session.model_kind,
                        active_provider: app.session.active_provider(),
                    });
                (gate, tool_context)
            })
            .await;

        let result = match (gate, tool_context) {
            (BuiltinToolGate::Unavailable(message), _) => Ok(builtin_tools::error_output(&message)),
            (BuiltinToolGate::Ready, Some(tool_context)) => {
                run_cancellable(context.cancel_token.as_ref(), async {
                    Ok::<_, String>(builtin_tools::execute_tool(&tool_context, &request).await)
                })
                .await
            }
            (BuiltinToolGate::Stale, _) | (BuiltinToolGate::Ready, None) => return,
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::builtin_tools::EXECUTE_COMMAND_TOOL;
    use crate::utils::test_utils::create_test_app;
    use serde_json::json;

    fn request(interactive: bool) -> ToolCallRequest {
        let arguments = json!({"command": "true", "interactive": interactive});
        ToolCallRequest {
            server_id: BUILTIN_TOOLS_SERVER_ID.to_string(),
            tool_name: EXECUTE_COMMAND_TOOL.to_string(),
            arguments: arguments.as_object().cloned(),
            raw_arguments: arguments.to_string(),
            tool_call_id: Some("call-1".to_string()),
        }
    }

    fn unavailable(app: &App, request: &ToolCallRequest) -> String {
        match check_builtin_tool_gate(app, request, app.session.current_stream_id) {
            BuiltinToolGate::Unavailable(message) => message,
            BuiltinToolGate::Stale => panic!("unexpected stale gate"),
            BuiltinToolGate::Ready => panic!("unexpected ready gate"),
        }
    }

    #[test]
    fn gate_reflects_current_settings() {
        let mut app = create_test_app();
        app.config.builtin_tools.enabled.clear();
        assert!(unavailable(&app, &request(false)).contains("enable it with /tools"));

        app.config.builtin_tools.enabled = vec!["execute_command".to_string()];
        app.config.builtin_tools.allow_interactive_commands = false;
        let stream_id = app.session.current_stream_id;
        assert!(matches!(
            check_builtin_tool_gate(&app, &request(false), stream_id),
            BuiltinToolGate::Ready
        ));
        assert!(unavailable(&app, &request(true)).contains("Interactive commands are disabled"));

        app.config.builtin_tools.allow_interactive_commands = true;
        assert!(matches!(
            check_builtin_tool_gate(&app, &request(true), stream_id),
            BuiltinToolGate::Ready
        ));
        assert!(matches!(
            check_builtin_tool_gate(&app, &request(true), stream_id + 1),
            BuiltinToolGate::Stale
        ));

        app.session.tools_disabled = true;
        assert!(unavailable(&app, &request(false)).contains("disabled for this session"));
    }
}

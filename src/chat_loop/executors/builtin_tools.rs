use crate::app::{App, StreamingAction};
use crate::core::builtin_tools::{
    self, BuiltinToolContext, BuiltinToolUnavailable, BUILTIN_TOOLS_SERVER_ID,
};
use crate::core::tool_call::ToolCallRequest;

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

/// Snapshot what a tool needs from the app so it can run without holding it.
fn build_tool_context(app: &App, request: &ToolCallRequest) -> Result<BuiltinToolContext, String> {
    Ok(BuiltinToolContext {
        config: app.config.clone(),
        client: app.session.client.clone(),
        provider_name: app.session.provider_name.clone(),
        model: app.session.model.clone(),
        model_kind: app.session.model_kind,
        active_provider: app.session.active_provider(),
        input_images: builtin_tools::resolve_input_images(request, app.ui.transcript_images())?,
        style_references: builtin_tools::resolve_style_references(
            request,
            app.ui.transcript_images(),
        )?,
        images_in_context: app.session.tool_pipeline.model_image_count(),
        usage_log: app.usage_log.clone(),
    })
}

pub fn spawn_builtin_tool_call(context: ExecutorContext, request: ToolCallRequest, stream_id: u64) {
    tokio::spawn(async move {
        let ctx = context.action_context();

        enum Prepared {
            Unavailable(String),
            Review(
                Option<crate::app::forms::FormId>,
                tokio::sync::oneshot::Receiver<crate::core::tool_call::ToolCallOutput>,
            ),
            Tool(Box<BuiltinToolContext>),
        }
        let prepared = context
            .app
            .update(
                |app| match check_builtin_tool_gate(app, &request, stream_id) {
                    BuiltinToolGate::Stale => None,
                    BuiltinToolGate::Unavailable(message) => Some(Prepared::Unavailable(message)),
                    BuiltinToolGate::Ready
                        if request
                            .tool_name
                            .trim()
                            .eq_ignore_ascii_case(builtin_tools::MANAGE_MCP_TOOL) =>
                    {
                        let (send, receive) = tokio::sync::oneshot::channel();
                        Some(
                            app.manage_mcp(&request, stream_id, send)
                                .map(|form| Prepared::Review(form, receive))
                                .unwrap_or_else(|message| Prepared::Unavailable(message.into())),
                        )
                    }
                    BuiltinToolGate::Ready => Some(
                        build_tool_context(app, &request)
                            .map(|ctx| Prepared::Tool(Box::new(ctx)))
                            .unwrap_or_else(Prepared::Unavailable),
                    ),
                },
            )
            .await;
        let result = match prepared {
            None => return,
            Some(Prepared::Unavailable(message)) => Ok(builtin_tools::error_output(&message)),
            Some(Prepared::Review(form, receive)) => {
                let outcome = run_cancellable(context.cancel_token.as_ref(), async {
                    receive
                        .await
                        .map_err(|_| "MCP change cancelled.".to_owned())
                })
                .await;
                if let Some(id) = form {
                    context.app.update(|app| app.forms.withdraw(id)).await;
                }
                outcome
            }
            Some(Prepared::Tool(tool_context)) => {
                run_cancellable(context.cancel_token.as_ref(), async {
                    Ok::<_, String>(builtin_tools::execute_tool(&tool_context, &request).await)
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

    #[test]
    fn tool_context_carries_only_requested_images() {
        use crate::core::builtin_tools::RUN_PROMPT_TOOL;
        use crate::core::message::Message;
        use crate::utils::test_utils::test_png_attachment;

        let (first, second) = (test_png_attachment(4, 4), test_png_attachment(5, 5));
        let mut app = create_test_app();
        app.ui.messages.push_back(
            Message::tool_result("run_prompt").with_images(vec![first.clone(), second.clone()]),
        );
        let edit = |id: &str| {
            let arguments = json!({"model": "m", "prompt": "p", "input_images": [id]});
            ToolCallRequest {
                tool_name: RUN_PROMPT_TOOL.to_string(),
                arguments: arguments.as_object().cloned(),
                raw_arguments: arguments.to_string(),
                ..request(false)
            }
        };

        let context =
            build_tool_context(&app, &edit(&second.reference_id().unwrap())).expect("context");
        assert_eq!(context.input_images, vec![second]);
        let error = build_tool_context(&app, &edit("img_unknown"))
            .err()
            .expect("unknown id");
        assert!(error.contains(&first.reference_id().unwrap()));
    }
}

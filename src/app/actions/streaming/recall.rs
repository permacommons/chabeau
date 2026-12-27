//! Lets a model read an earlier tool result again.

use super::tool_queue::advance_tool_queue;
use super::{App, AppActionContext, AppCommand};
use crate::api::ChatMessage;
use crate::core::message::AppMessageKind;
use crate::core::recall::RecallArguments;
use crate::core::tool_call::ToolCallRequest;
use crate::core::tool_history::{self, summarize_arguments};
use crate::core::INSTANT_RECALL_TOOL;

pub(super) fn is_instant_recall_tool(tool_name: &str) -> bool {
    tool_name.eq_ignore_ascii_case(INSTANT_RECALL_TOOL)
}

pub(super) fn handle_instant_recall_tool_request(
    app: &mut App,
    request: ToolCallRequest,
    ctx: AppActionContext,
) -> Option<AppCommand> {
    let tool_call_id = request.tool_call_id.clone();

    let result = recall_tool_payload(app, &request);
    let tool_result_is_error = result.is_err();
    let payload = match result {
        Ok((payload, label)) => {
            app.conversation().add_app_message(
                AppMessageKind::Info,
                format!("Recalling the result of an earlier tool call: {label}"),
            );
            payload
        }
        Err(error) => {
            app.conversation().add_app_message(
                AppMessageKind::Warning,
                format!("Instant recall failed: {error}"),
            );
            error
        }
    };

    let tool_message = ChatMessage::tool_result(tool_call_id, payload, tool_result_is_error);
    app.session.tool_pipeline.tool_results.push(tool_message);

    app.clear_status();
    app.session.tool_pipeline.active_tool_request = None;
    advance_tool_queue(app, ctx)
}

fn recall_tool_payload(app: &App, request: &ToolCallRequest) -> Result<(String, String), String> {
    let arguments = request
        .arguments
        .as_ref()
        .ok_or_else(|| "Instant recall arguments are required.".to_string())?;
    let recall = RecallArguments::parse(arguments)?;
    let tool_call_id = &recall.tool_call_id;
    let results = tool_history::results(&app.ui.messages);
    let (_, record, arguments) = results
        .iter()
        .rev()
        .find(|(_, record, _)| record.tool_call_id.as_ref() == Some(tool_call_id))
        .ok_or_else(|| format!("No tool result found for tool_call_id={tool_call_id}."))?;
    let arguments = summarize_arguments(arguments.unwrap_or_default());
    let label = if arguments.is_empty() {
        record.title()
    } else {
        format!("{} args: {arguments}", record.title())
    };
    Ok((recall.select(&record.content)?, label))
}

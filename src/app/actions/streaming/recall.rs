//! Lets a model read an earlier tool result again.

use super::tool_queue::advance_tool_queue;
use super::{App, AppActionContext, AppCommand};
use crate::api::ChatMessage;
use crate::core::attachments::format_size;
use crate::core::recall::RecallArguments;
use crate::core::tool_call::ToolCallRequest;
use crate::core::tool_history::{self, RecallOutcome};
use crate::utils::text::count_noun;

pub(super) fn is_instant_recall_tool(tool_name: &str) -> bool {
    tool_history::is_recall(tool_name)
}

pub(super) fn handle_instant_recall_tool_request(
    app: &mut App,
    request: ToolCallRequest,
    ctx: AppActionContext,
) -> Option<AppCommand> {
    let tool_call_id = request.tool_call_id.clone();

    let result = recall_tool_payload(app, &request);
    let has_failed = result.is_err();
    let (payload, text) = result.unwrap_or_else(|error| (error.clone(), error));
    if let Some(id) = &tool_call_id {
        let outcome = RecallOutcome { text, has_failed };
        app.conversation().finish_recall(id, outcome);
    }

    let tool_message = ChatMessage::tool_result(tool_call_id, payload, has_failed);
    app.session.tool_pipeline.tool_results.push(tool_message);

    app.clear_status();
    app.session.tool_pipeline.active_tool_request = None;
    advance_tool_queue(app, ctx)
}

/// The text for the model, and how much it is.
fn recall_tool_payload(app: &App, request: &ToolCallRequest) -> Result<(String, String), String> {
    let arguments = request
        .arguments
        .as_ref()
        .ok_or_else(|| "Instant recall arguments are required.".to_string())?;
    let recall = RecallArguments::parse(arguments)?;
    let tool_call_id = &recall.tool_call_id;
    let results = tool_history::results(&app.ui.messages);
    let (_, record, _) = results
        .iter()
        .rev()
        .find(|(_, record, _)| record.tool_call_id.as_ref() == Some(tool_call_id))
        .ok_or_else(|| {
            format!("No such result. There is no call with tool_call_id={tool_call_id}.")
        })?;
    let payload = recall.select(&record.content)?;
    let summary = match recall.count_matches(&record.content) {
        Some(0) => "no matches".to_owned(),
        Some(count) => count_noun(count, "match"),
        None => format_size(payload.len() as u64),
    };
    Ok((payload, summary))
}

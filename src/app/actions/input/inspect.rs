//! Tool-inspection action reducer for request/result introspection views.
//!
//! # Ownership boundary
//! This module owns inspect-mode transitions, snapshot construction for tool
//! request/result history, and clipboard copy helpers for inspect content.
//! It delegates raw inspect rendering to UI renderer code and tool pipeline
//! persistence to session state.
//!
//! # Main structures and invariants
//! `ToolInspectSnapshot` materializes a stable merged view of completed and
//! pending calls for index-based navigation. Inspect view toggles are gated so
//! pending calls expose request-only data.
//!
//! # Call flow entrypoints
//! Called from input action reducers when inspect keybindings are triggered.
//! State changes are applied directly on `App`; only copying to the clipboard
//! returns a command.

use super::{App, AppActionContext, AppCommand, InspectAction};
use crate::app::actions::input::status::set_status_message;
use crate::app::actions::streaming::resolve_server_label;
use crate::app::picker::build_inspect_text;
use crate::app::{InspectMode, ToolInspectKind, ToolInspectView};
use crate::core::attachments::{Attachment, SavedAttachments};
use crate::core::image::ImageAttachment;
use crate::core::tool_call::ToolCallRequest;
use crate::core::tool_history::{self, ToolResultRecord, ToolResultStatus};
use crate::utils::readable_json::readable_json;
use crate::utils::text::plain_text;
use serde_json::Value;

pub(super) fn handle_inspect_action(
    app: &mut App,
    action: InspectAction,
    ctx: AppActionContext,
) -> Option<AppCommand> {
    match action {
        InspectAction::Open => {
            open_latest_tool_call_inspect(app, ctx);
            None
        }
        InspectAction::ToggleView => {
            toggle_tool_call_inspect_view(app, ctx);
            None
        }
        InspectAction::Step { delta } => {
            step_tool_call_inspect(app, delta, ctx);
            None
        }
        InspectAction::Copy => match app.inspected_mcp_server() {
            Some(server) => Some(super::copy_text(
                app.mcp_details(server).text(),
                "Copied details".to_string(),
                "Can't copy".to_string(),
            )),
            None => copy_tool_call_inspect_data(app, ctx),
        },
        InspectAction::ReloadServer => {
            let id = app.inspected_mcp_server()?.config.id.clone();
            let command = app.connect_mcp_server(&id)?;
            set_status_message(app, "Reloading…".to_string(), ctx);
            Some(command)
        }
        InspectAction::ToggleServer => {
            let id = app.inspected_mcp_server()?.config.id.clone();
            crate::commands::toggle_mcp_server(app, &id).map(Into::into)
        }
        InspectAction::SaveAttachments => save_inspected_attachments(app, ctx),
        InspectAction::ToggleDecode => {
            toggle_tool_call_inspect_decode(app, ctx);
            None
        }
    }
}

#[derive(Clone, Copy)]
struct CompletedCall<'a> {
    record: &'a ToolResultRecord,
    /// `None` for a call that was rejected before it became part of the transcript.
    raw_arguments: Option<&'a str>,
    images: &'a [ImageAttachment],
}

impl CompletedCall<'_> {
    fn attachments(&self) -> Vec<Attachment> {
        let images = self.images.iter().cloned().map(Attachment::from);
        let files = self.record.files.iter().cloned().map(Attachment::from);
        images.chain(files).collect()
    }
}

struct ToolInspectSnapshot<'a> {
    results: Vec<CompletedCall<'a>>,
    pending: Vec<&'a ToolCallRequest>,
}

impl ToolInspectSnapshot<'_> {
    fn total(&self) -> usize {
        self.results.len().saturating_add(self.pending.len())
    }
}

fn tool_inspect_snapshot(app: &App) -> ToolInspectSnapshot<'_> {
    let pipeline = &app.session.tool_pipeline;
    ToolInspectSnapshot {
        results: tool_history::results(&app.ui.messages)
            .into_iter()
            .map(|(message, record, raw_arguments)| CompletedCall {
                record,
                raw_arguments,
                images: &message.images,
            })
            .collect(),
        pending: pipeline
            .active_tool_request
            .iter()
            .chain(&pipeline.pending_tool_queue)
            .collect(),
    }
}

/// Exports the images and files of the inspected result.
fn save_inspected_attachments(app: &mut App, ctx: AppActionContext) -> Option<AppCommand> {
    let InspectMode::ToolCalls { index, .. } = app.inspect_state()?.mode else {
        return None;
    };
    let attachments = tool_inspect_snapshot(app)
        .results
        .get(index)
        .map(CompletedCall::attachments)
        .unwrap_or_default();
    let Some(first) = attachments.first() else {
        set_status_message(app, "This tool call has no attachments.".to_string(), ctx);
        return None;
    };
    let filename = format!(
        "chabeau-attachment-{}.{}",
        chrono::Utc::now().format("%Y-%m-%d-%H%M%S"),
        first.extension()
    );
    Some(crate::app::actions::save_new_attachments(filename, attachments).into())
}

fn open_latest_tool_call_inspect(app: &mut App, ctx: AppActionContext) {
    let snapshot = tool_inspect_snapshot(app);
    if snapshot.total() == 0 {
        set_status_message(app, "No tool calls to inspect yet.".to_string(), ctx);
        return;
    }

    let decoded = app
        .inspect_state()
        .map(|state| state.decoded)
        .unwrap_or(true);

    let completed = snapshot.results.len();
    let has_pending = !snapshot.pending.is_empty();
    if app.ui.tool_prompt().is_some() && has_pending {
        let index = completed;
        open_tool_call_inspect_at(app, index, ToolInspectView::Request, decoded, ctx);
        return;
    }

    if completed > 0 {
        let index = completed - 1;
        open_tool_call_inspect_at(app, index, ToolInspectView::Result, decoded, ctx);
        return;
    }

    open_tool_call_inspect_at(app, completed, ToolInspectView::Request, decoded, ctx);
}

fn step_tool_call_inspect(app: &mut App, delta: i32, ctx: AppActionContext) {
    let Some(state) = app.inspect_state() else {
        return;
    };
    let InspectMode::ToolCalls { index, view, .. } = state.mode else {
        return;
    };
    let snapshot = tool_inspect_snapshot(app);
    let total = snapshot.total();
    if total < 2 {
        return;
    }
    let step = if delta >= 0 {
        1usize
    } else {
        total.saturating_sub(1)
    };
    let next = (index + step) % total;
    open_tool_call_inspect_at(app, next, view, state.decoded, ctx);
}

fn toggle_tool_call_inspect_view(app: &mut App, ctx: AppActionContext) {
    let Some(state) = app.inspect_state() else {
        return;
    };
    let InspectMode::ToolCalls { index, view, kind } = state.mode else {
        return;
    };
    if matches!(kind, ToolInspectKind::Pending) {
        set_status_message(
            app,
            "Pending tool calls have no result to show yet.".to_string(),
            ctx,
        );
        return;
    }
    open_tool_call_inspect_at(app, index, view.toggle(), state.decoded, ctx);
}

fn toggle_tool_call_inspect_decode(app: &mut App, ctx: AppActionContext) {
    let Some(state) = app.inspect_state() else {
        return;
    };
    let InspectMode::ToolCalls { index, view, .. } = state.mode else {
        return;
    };
    if !can_decode(app, index, view) {
        set_status_message(app, "This is shown as it is.".to_string(), ctx);
        return;
    }
    open_tool_call_inspect_at(app, index, view, !state.decoded, ctx);
}

fn open_tool_call_inspect_at(
    app: &mut App,
    index: usize,
    view: ToolInspectView,
    decoded: bool,
    ctx: AppActionContext,
) {
    let snapshot = tool_inspect_snapshot(app);
    if snapshot.total() == 0 {
        set_status_message(app, "No tool calls to inspect yet.".to_string(), ctx);
        return;
    }

    let (title, content, kind, view) = if index < snapshot.results.len() {
        let record = snapshot
            .results
            .get(index)
            .copied()
            .unwrap_or_else(|| snapshot.results.last().copied().unwrap());
        let title = match view {
            ToolInspectView::Result => build_tool_result_title(
                record.record,
                index.min(snapshot.results.len().saturating_sub(1)),
                snapshot.results.len(),
            ),
            ToolInspectView::Request => build_tool_request_title(
                record.record,
                index.min(snapshot.results.len().saturating_sub(1)),
                snapshot.results.len(),
            ),
        };
        let content = match view {
            ToolInspectView::Result => {
                build_tool_result_content(&record, decoded, &app.session.saved_attachments)
            }
            ToolInspectView::Request => build_tool_request_content(&record, decoded),
        };
        (title, content, ToolInspectKind::Result, view)
    } else {
        let pending_index = index.saturating_sub(snapshot.results.len());
        let request = snapshot
            .pending
            .get(pending_index)
            .copied()
            .unwrap_or_else(|| snapshot.pending.last().copied().unwrap());
        let title = build_tool_pending_title(
            request,
            pending_index.min(snapshot.pending.len().saturating_sub(1)),
            snapshot.pending.len(),
            app,
        );
        let content = build_tool_pending_content(request, app, decoded);
        (
            title,
            content,
            ToolInspectKind::Pending,
            ToolInspectView::Request,
        )
    };

    app.open_tool_call_inspect(title, content, index, view, kind, decoded);
    app.conversation().clear_status();
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ToolInspectCopyKind {
    Request,
    Response,
}

impl ToolInspectCopyKind {
    fn label(self) -> &'static str {
        match self {
            ToolInspectCopyKind::Request => "request",
            ToolInspectCopyKind::Response => "response",
        }
    }
}

struct ToolInspectCopyData {
    kind: ToolInspectCopyKind,
    content: String,
}

fn copy_tool_call_inspect_data(app: &mut App, ctx: AppActionContext) -> Option<AppCommand> {
    let Some(data) = tool_call_inspect_copy_data(app) else {
        set_status_message(app, "No tool data to copy.".to_string(), ctx);
        return None;
    };

    Some(super::copy_text(
        data.content,
        format!("Copied {} to clipboard.", data.kind.label()),
        "Can't copy".to_string(),
    ))
}

fn tool_call_inspect_copy_data(app: &App) -> Option<ToolInspectCopyData> {
    let state = app.inspect_state()?;
    let InspectMode::ToolCalls { index, view, .. } = state.mode else {
        return None;
    };

    let snapshot = tool_inspect_snapshot(app);
    if snapshot.total() == 0 {
        return None;
    }

    let (kind, content) = if index < snapshot.results.len() {
        let record = snapshot
            .results
            .get(index)
            .copied()
            .or_else(|| snapshot.results.last().copied())?;
        match view {
            ToolInspectView::Result => (
                ToolInspectCopyKind::Response,
                format_tool_payload_for_inspect(&record.record.content, state.decoded),
            ),
            ToolInspectView::Request => {
                let args_text = record
                    .raw_arguments
                    .map(|raw| format_tool_payload_for_inspect(raw, state.decoded))
                    .unwrap_or_default();
                (ToolInspectCopyKind::Request, args_text)
            }
        }
    } else {
        let pending_index = index.saturating_sub(snapshot.results.len());
        let request = snapshot
            .pending
            .get(pending_index)
            .copied()
            .or_else(|| snapshot.pending.last().copied())?;
        (
            ToolInspectCopyKind::Request,
            format_tool_payload_for_inspect(&request.raw_arguments, state.decoded),
        )
    };

    if content.trim().is_empty() {
        return None;
    }

    Some(ToolInspectCopyData { kind, content })
}

fn build_tool_result_title(record: &ToolResultRecord, index: usize, total: usize) -> String {
    let position = format!("{}/{}", index + 1, total.max(1));
    let status = tool_result_status_display(record);
    format!(
        "Tool call (completed, {position}) – {} ({status})",
        record.tool_name
    )
}

fn tool_result_status_display(record: &ToolResultRecord) -> &'static str {
    if record.status == ToolResultStatus::Error {
        if let Some(kind) = record.failure_kind {
            return kind.display();
        }
    }
    record.status.display()
}

fn build_tool_result_content(
    call: &CompletedCall<'_>,
    decoded: bool,
    saved: &SavedAttachments,
) -> String {
    let record = call.record;
    let mut lines = Vec::new();
    lines.push(format!("Tool: {}", record.tool_name));
    lines.push(format!("Status: {}", tool_result_status_display(record)));
    if let Some(server) = record.server_name.as_ref() {
        if !server.trim().is_empty() {
            lines.push(format!("Server: {}", server));
        }
    }
    if let Some(tool_call_id) = record.tool_call_id.as_ref() {
        if !tool_call_id.trim().is_empty() {
            lines.push(format!("Tool call id: {}", tool_call_id));
        }
    }
    lines.push(String::new());
    lines.push(result_label(decoded));

    lines.extend(payload_lines(&record.content, decoded, "(empty)"));

    let attachments = call.attachments();
    if !attachments.is_empty() {
        lines.push(String::new());
        lines.push("Attachments (S=Save):".to_string());
        for attachment in attachments {
            lines.push(format!("  {}", attachment.describe()));
            if let Some(path) = saved.path_of(&attachment) {
                lines.push(format!("    {}", path.display()));
            }
        }
    }

    build_inspect_text(lines)
}

fn build_tool_request_title(record: &ToolResultRecord, index: usize, total: usize) -> String {
    let position = format!("{}/{}", index + 1, total.max(1));
    format!("Tool call (completed, {position}) – {}", record.tool_name)
}

fn build_tool_request_content(call: &CompletedCall<'_>, decoded: bool) -> String {
    let record = call.record;
    let mut lines = Vec::new();
    lines.push(format!("Tool: {}", record.tool_name));

    let server_label = record
        .server_name
        .as_ref()
        .or(record.server_id.as_ref())
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty());

    if let Some(server) = server_label.as_ref() {
        lines.push(format!("Server: {}", server));
    }

    if let (Some(server_id), Some(server_label)) =
        (record.server_id.as_ref(), server_label.as_ref())
    {
        if server_id.trim() != server_label.trim() {
            lines.push(format!("Server ID: {}", server_id));
        }
    }

    if let Some(tool_call_id) = record.tool_call_id.as_ref() {
        if !tool_call_id.trim().is_empty() {
            lines.push(format!("Tool call id: {}", tool_call_id));
        }
    }

    lines.push(String::new());
    lines.push(arguments_label(decoded));

    lines.extend(match call.raw_arguments {
        Some(raw) => payload_lines(raw, decoded, "(none)"),
        None => vec!["  (unavailable)".to_string()],
    });

    build_inspect_text(lines)
}

fn build_tool_pending_title(
    request: &ToolCallRequest,
    index: usize,
    total: usize,
    app: &App,
) -> String {
    let position = format!("{}/{}", index + 1, total.max(1));
    let server_label = resolve_server_label(app, &request.server_id);
    format!(
        "Tool call (pending, {position}) – {} on {} (permission pending)",
        request.tool_name, server_label
    )
}

fn build_tool_pending_content(request: &ToolCallRequest, app: &App, decoded: bool) -> String {
    let mut lines = Vec::new();
    let server_label = resolve_server_label(app, &request.server_id);
    lines.push(format!("Tool: {}", request.tool_name));
    lines.push(format!("Server: {}", server_label));
    if request.server_id.trim() != server_label.trim() {
        lines.push(format!("Server ID: {}", request.server_id));
    }
    if let Some(tool_call_id) = request.tool_call_id.as_ref() {
        if !tool_call_id.trim().is_empty() {
            lines.push(format!("Tool call id: {}", tool_call_id));
        }
    }
    lines.push(String::new());
    lines.push(arguments_label(decoded));
    lines.extend(payload_lines(&request.raw_arguments, decoded, "(none)"));
    build_inspect_text(lines)
}

fn result_label(decoded: bool) -> String {
    if decoded { "Result:" } else { "Result (raw):" }.to_string()
}

fn arguments_label(decoded: bool) -> String {
    if decoded {
        "Arguments:"
    } else {
        "Arguments (raw):"
    }
    .to_string()
}

fn format_tool_payload_for_inspect(payload: &str, decoded: bool) -> String {
    let payload = payload.trim();
    match serde_json::from_str::<Value>(payload) {
        Ok(value) if decoded => readable_json(&value),
        Ok(value) => serde_json::to_string_pretty(&value).unwrap_or_else(|_| payload.to_string()),
        Err(_) => payload.to_string(),
    }
}

/// The lines of a request or result as they are shown, or `empty` if there are none.
fn payload_lines(payload: &str, decoded: bool, empty: &str) -> Vec<String> {
    let text = plain_text(&format_tool_payload_for_inspect(payload, decoded));
    if text.trim().is_empty() {
        return vec![format!("  {empty}")];
    }
    text.lines().map(|line| format!("  {line}")).collect()
}

/// Whether the inspected text looks different when it is decoded.
fn can_decode(app: &App, index: usize, view: ToolInspectView) -> bool {
    let snapshot = tool_inspect_snapshot(app);
    let payload = match snapshot.results.get(index) {
        Some(call) if view == ToolInspectView::Result => Some(call.record.content.as_str()),
        Some(call) => call.raw_arguments,
        None => {
            let request = snapshot.pending.get(index - snapshot.results.len());
            request.map(|request| request.raw_arguments.as_str())
        }
    };
    let value = payload.and_then(|it| serde_json::from_str(it.trim()).ok());
    matches!(
        value,
        Some(Value::Object(_) | Value::Array(_) | Value::String(_))
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::utils::test_utils::{create_test_app, push_tool_call};

    fn default_ctx() -> AppActionContext {
        AppActionContext {
            term_width: 80,
            term_height: 24,
        }
    }

    #[test]
    fn tool_request_inspect_formats_arguments() {
        let mut app = create_test_app();
        push_tool_call(
            &mut app,
            "tool-call-1",
            "example",
            "{\"uri\":\"mcp://example/resource\"}",
            "{\"ok\":true}",
        );

        let content = build_tool_request_content(&tool_inspect_snapshot(&app).results[0], false);
        assert!(content.contains("Arguments (raw):"));
        assert!(content.contains("\"uri\": \"mcp://example/resource\""));
    }

    #[test]
    fn tool_request_inspect_handles_missing_arguments() {
        let mut app = create_test_app();
        push_tool_call(&mut app, "call-1", "example", "{}", "{}");
        app.ui.messages.pop_front();

        let content = build_tool_request_content(&tool_inspect_snapshot(&app).results[0], false);
        assert!(content.contains("(unavailable)"));
    }

    #[test]
    fn inspect_tool_calls_prefers_pending_prompt() {
        let mut app = create_test_app();
        let ctx = default_ctx();
        push_tool_call(&mut app, "call-1", "alpha", "{\"ok\":true}", "{}");
        app.session
            .tool_pipeline
            .pending_tool_queue
            .push_back(ToolCallRequest {
                server_id: "alpha".to_string(),
                tool_name: "pending_tool".to_string(),
                arguments: None,
                raw_arguments: "{\"q\":\"pending\"}".to_string(),
                tool_call_id: Some("call-2".to_string()),
            });
        app.ui
            .start_tool_prompt(crate::app::ui_state::ToolPromptRequest {
                server_id: "alpha".to_string(),
                server_name: "Alpha MCP".to_string(),
                tool_name: "pending_tool".to_string(),
                display_name: None,
                raw_arguments: "{\"q\":\"pending\"}".to_string(),
                hint: None,
            });

        let cmd = handle_inspect_action(&mut app, InspectAction::Open, ctx);

        assert!(cmd.is_none());
        let inspect = app.inspect_state().expect("expected inspect state");
        assert!(inspect.title.contains("pending"));
        assert!(matches!(
            inspect.mode,
            InspectMode::ToolCalls {
                kind: ToolInspectKind::Pending,
                ..
            }
        ));
    }

    #[test]
    fn inspect_tool_calls_labels_completed() {
        let mut app = create_test_app();
        let ctx = default_ctx();
        push_tool_call(&mut app, "call-1", "alpha", "{\"ok\":true}", "{}");

        let cmd = handle_inspect_action(&mut app, InspectAction::Open, ctx);

        assert!(cmd.is_none());
        let inspect = app.inspect_state().expect("expected inspect state");
        assert!(inspect.title.contains("completed"));
        assert!(matches!(
            inspect.mode,
            InspectMode::ToolCalls {
                kind: ToolInspectKind::Result,
                ..
            }
        ));
    }

    #[test]
    fn tool_call_inspect_copy_data_uses_request_payload() {
        let mut app = create_test_app();
        push_tool_call(
            &mut app,
            "call-1",
            "alpha",
            "{\"uri\":\"mcp://alpha/doc\"}",
            "{\"ok\":true}",
        );
        app.open_tool_call_inspect(
            "Inspect".to_string(),
            "Body".to_string(),
            0,
            ToolInspectView::Request,
            ToolInspectKind::Result,
            false,
        );

        let data = tool_call_inspect_copy_data(&app).expect("copy data");
        assert_eq!(data.kind, ToolInspectCopyKind::Request);
        assert!(data.content.contains("\"uri\": \"mcp://alpha/doc\""));
    }

    #[test]
    fn tool_call_inspect_copy_data_uses_response_payload() {
        let mut app = create_test_app();
        push_tool_call(
            &mut app,
            "call-1",
            "alpha",
            "{\"uri\":\"mcp://alpha/doc\"}",
            "{\"ok\":true}",
        );
        app.open_tool_call_inspect(
            "Inspect".to_string(),
            "Body".to_string(),
            0,
            ToolInspectView::Result,
            ToolInspectKind::Result,
            false,
        );

        let data = tool_call_inspect_copy_data(&app).expect("copy data");
        assert_eq!(data.kind, ToolInspectCopyKind::Response);
        assert!(data.content.contains("\"ok\": true"));
    }

    #[test]
    fn tool_call_inspect_copy_data_decodes_nested_json() {
        let mut app = create_test_app();
        push_tool_call(
            &mut app,
            "call-1",
            "alpha",
            "{\"q\":\"nested\"}",
            "{\"content\":[{\"text\":\"{\\\"ok\\\":true}\",\"type\":\"text\"}]}",
        );
        app.open_tool_call_inspect(
            "Inspect".to_string(),
            "Body".to_string(),
            0,
            ToolInspectView::Result,
            ToolInspectKind::Result,
            true,
        );

        let data = tool_call_inspect_copy_data(&app).expect("copy data");
        assert!(data.content.contains("ok: true"), "{}", data.content);
    }

    #[test]
    fn commands_keep_their_lines_until_the_raw_text_is_wanted() {
        let mut app = create_test_app();
        let arguments = r#"{"command": "cat <<EOF\n  \"a\"\nEOF"}"#;
        push_tool_call(&mut app, "call-1", "run", arguments, "plain \u{1b}[31mtext");
        let content = |app: &App| app.inspect_state().expect("inspector").content.clone();
        let act = |app: &mut App, action| handle_inspect_action(app, action, default_ctx());

        act(&mut app, InspectAction::Open);
        assert!(content(&app).ends_with("Result:\n  plain [31mtext"));
        act(&mut app, InspectAction::ToggleDecode);
        assert_eq!(app.ui.status.as_deref(), Some("This is shown as it is."));

        act(&mut app, InspectAction::ToggleView);
        let readable = "Arguments:\n  command:\n    cat <<EOF\n      \"a\"\n    EOF";
        assert!(content(&app).ends_with(readable), "{}", content(&app));
        act(&mut app, InspectAction::ToggleDecode);
        assert!(content(&app).contains("Arguments (raw):"));
        assert!(content(&app).contains(r#""cat <<EOF\n  \"a\"\nEOF""#));
        act(&mut app, InspectAction::ToggleDecode);
        assert!(content(&app).ends_with(readable));
    }

    #[test]
    fn attachments_are_listed_with_their_path_once_saved() {
        use crate::core::attachments::FileAttachment;
        use crate::core::tool_history::ToolEntry;

        let mut app = create_test_app();
        push_tool_call(&mut app, "call-1", "alpha", "{}", "report attached");
        let file = FileAttachment::new("application/pdf", None, b"%PDF".to_vec());
        let Some(ToolEntry::Result(result)) =
            app.ui.messages.back_mut().unwrap().tool.as_deref_mut()
        else {
            panic!("expected a result");
        };
        result.files.push(file.clone());
        let id = file.reference_id();
        let name = Attachment::from(file).stored_name().expect("name");

        handle_inspect_action(&mut app, InspectAction::Open, default_ctx());
        let content = app.inspect_state().expect("inspector").content.clone();
        assert!(content.contains(&format!("{id}: application/pdf, 4 bytes")));
        assert!(!content.contains(&name));

        app.session.saved_attachments = SavedAttachments {
            dir: "/sessions/s/attachments".into(),
            names: [name.clone()].into(),
        };
        handle_inspect_action(&mut app, InspectAction::Open, default_ctx());
        let content = &app.inspect_state().expect("inspector").content;
        assert!(content.contains(&format!("/sessions/s/attachments/{name}")));
        assert!(matches!(
            handle_inspect_action(&mut app, InspectAction::SaveAttachments, default_ctx()),
            Some(AppCommand::Blocking(_))
        ));
    }
}

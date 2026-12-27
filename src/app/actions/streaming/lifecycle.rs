use super::{App, AppActionContext, AppCommand};
use crate::api::neutral::FinishReason;
use crate::core::chat_stream::StreamParams;
use crate::core::image::ImageAttachment;
use crate::core::message::AppMessageKind;
use std::time::Instant;

pub(super) fn spawn_stream_for_message(
    app: &mut App,
    message: String,
    ctx: AppActionContext,
) -> Option<AppCommand> {
    if app.session.is_image_mode() {
        return super::image_generation::submit_description(app, message, ctx);
    }
    if super::mcp_gate::should_defer_for_mcp(app) {
        app.session.mcp_init.deferred_message = Some(message);
        super::mcp_gate::set_status_for_mcp_wait(app, ctx);
        return None;
    }

    let params = prepare_stream_params_for_message(app, message, ctx);
    Some(AppCommand::SpawnStream(params))
}

pub(super) fn retry_last_message(app: &mut App, ctx: AppActionContext) -> Option<AppCommand> {
    if app.session.is_image_mode() {
        return super::image_generation::submit_retry(app, ctx);
    }
    prepare_retry_stream(app, ctx)
}

pub(super) fn refine_last_message(
    app: &mut App,
    prompt: String,
    ctx: AppActionContext,
) -> Option<AppCommand> {
    if app.session.is_image_mode() {
        app.conversation()
            .set_status("Refine is not available in image mode.");
        return None;
    }
    prepare_refine_stream(app, prompt, ctx)
}

pub(super) fn finalize_stream(app: &mut App, ctx: AppActionContext) -> Option<AppCommand> {
    super::tool_queue::discard_stale_tool_flow(app);
    let pending_tool_calls = app.conversation().take_pending_tool_calls();
    if !pending_tool_calls.is_empty() {
        app.scroll_to_latest(ctx.term_width, ctx.term_height);
    }
    if !pending_tool_calls.is_empty() && !app.ui.current_response.trim().is_empty() {
        app.session.tool_pipeline.response_text = app.ui.current_response.clone();
    }
    app.conversation().finalize_response();

    app.end_streaming();

    if pending_tool_calls.is_empty() {
        app.session.tool_pipeline.continuation_messages = None;
        return None;
    }

    super::tool_queue::prepare_tool_flow(app, pending_tool_calls, ctx)
}

/// Tells the user why a response is incomplete. Tool calls in it may be
/// incomplete too, so they are not run.
pub(super) fn report_incomplete_response(
    app: &mut App,
    reason: &FinishReason,
    ctx: AppActionContext,
) {
    let Some(notice) = reason.incomplete_notice() else {
        return;
    };
    let mut conversation = app.conversation();
    conversation.remove_trailing_empty_assistant_messages();
    conversation.clear_pending_tool_calls();
    conversation.add_app_message(AppMessageKind::Warning, notice.to_string());
    app.scroll_to_latest(ctx.term_width, ctx.term_height);
}

pub(super) fn append_response_chunk(app: &mut App, chunk: &str, ctx: AppActionContext) {
    if chunk.is_empty() {
        return;
    }

    app.ui.set_thinking(false);
    let available_height = app.transcript_height(ctx.term_width, ctx.term_height);
    let mut conversation = app.conversation();
    conversation.append_to_response(chunk, available_height, ctx.term_width);
}

pub(super) fn append_response_image(app: &mut App, image: ImageAttachment, ctx: AppActionContext) {
    app.ui.set_thinking(false);
    let available_height = app.transcript_height(ctx.term_width, ctx.term_height);
    let mut conversation = app.conversation();
    conversation.append_image_to_response(image, available_height, ctx.term_width);
}

pub(super) fn append_tool_call_delta(app: &mut App, delta: crate::api::ToolCallDelta) {
    app.ui.set_thinking(false);
    let entry = app
        .session
        .tool_pipeline
        .pending_tool_calls
        .entry(delta.index)
        .or_insert_with(|| crate::app::session::PendingToolCall {
            id: None,
            name: None,
            arguments: String::new(),
        });

    if delta.id.is_some() {
        entry.id = delta.id;
    }
    if delta.name.is_some() {
        entry.name = delta.name;
    }
    if let Some(arguments) = delta.arguments {
        entry.arguments.push_str(&arguments);
    }
}

pub(super) fn prepare_stream_params_for_message(
    app: &mut App,
    message: String,
    ctx: AppActionContext,
) -> StreamParams {
    app.ui.focus_transcript();
    let term_width = ctx.term_width.max(1);
    let term_height = ctx.term_height.max(1);
    app.enable_auto_scroll();
    app.usage_log.start_turn();
    app.mcp.reload_expired_lists();
    let (cancel_token, stream_id, api_messages) = {
        let mut conversation = app.conversation();
        let (cancel_token, stream_id) = conversation.start_new_stream();
        let api_messages = conversation.add_user_message(message);
        app.scroll_to_latest(term_width, term_height);
        (cancel_token, stream_id, api_messages)
    };

    app.build_stream_params(api_messages, cancel_token, stream_id)
}

fn prepare_retry_stream(app: &mut App, ctx: AppActionContext) -> Option<AppCommand> {
    let now = Instant::now();
    if now.duration_since(app.last_retry_time()).as_millis() < 200 {
        return None;
    }

    if ctx.term_width == 0 || ctx.term_height == 0 {
        return None;
    }

    let available_height = app.transcript_height(ctx.term_width, ctx.term_height);
    let maybe_params = {
        let mut conversation = app.conversation();
        conversation
            .prepare_retry(available_height, ctx.term_width)
            .map(|api_messages| {
                let (cancel_token, stream_id) = conversation.start_new_stream();
                (api_messages, cancel_token, stream_id)
            })
    };

    if let Some((api_messages, cancel_token, stream_id)) = maybe_params {
        app.usage_log.start_turn();
        app.update_last_retry_time(now);
        app.ui.focus_transcript();
        Some(AppCommand::SpawnStream(app.build_stream_params(
            api_messages,
            cancel_token,
            stream_id,
        )))
    } else {
        None
    }
}

fn prepare_refine_stream(
    app: &mut App,
    prompt: String,
    ctx: AppActionContext,
) -> Option<AppCommand> {
    if ctx.term_width == 0 || ctx.term_height == 0 {
        return None;
    }

    let available_height = app.transcript_height(ctx.term_width, ctx.term_height);
    let maybe_params = {
        let mut conversation = app.conversation();
        conversation
            .prepare_refine(prompt, available_height, ctx.term_width, false)
            .map(|api_messages| {
                let (cancel_token, stream_id) = conversation.start_new_stream();
                (api_messages, cancel_token, stream_id)
            })
    };

    if let Some((api_messages, cancel_token, stream_id)) = maybe_params {
        app.usage_log.start_turn();
        app.update_last_retry_time(Instant::now());
        app.ui.focus_transcript();
        Some(AppCommand::SpawnStream(app.build_stream_params(
            api_messages,
            cancel_token,
            stream_id,
        )))
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::actions::AppCommand;
    use crate::core::message::TranscriptRole;
    use crate::utils::test_utils::create_test_app;

    fn default_ctx() -> AppActionContext {
        AppActionContext {
            term_width: 80,
            term_height: 24,
        }
    }

    #[test]
    fn stream_tool_call_delta_flushes_on_complete() {
        let mut app = create_test_app();
        let ctx = default_ctx();
        let command = spawn_stream_for_message(&mut app, "Run a tool".into(), ctx);
        assert!(matches!(command, Some(AppCommand::SpawnStream(_))));
        append_tool_call_delta(
            &mut app,
            crate::api::ToolCallDelta {
                index: 0,
                id: Some("call-1".into()),
                name: Some("lookup".into()),
                arguments: Some("{\"q\":".into()),
            },
        );
        append_tool_call_delta(
            &mut app,
            crate::api::ToolCallDelta {
                index: 0,
                id: None,
                name: None,
                arguments: Some("\"mcp\"}".into()),
            },
        );
        let command = finalize_stream(&mut app, ctx);
        assert!(matches!(command, Some(AppCommand::SpawnStream(_))));
        assert!(app
            .ui
            .messages
            .iter()
            .any(|msg| msg.role == TranscriptRole::ToolCall));
        assert!(app
            .ui
            .messages
            .iter()
            .any(|msg| msg.role == TranscriptRole::ToolResult));
    }

    #[test]
    fn incomplete_response_warns_and_drops_its_tool_calls() {
        let mut app = create_test_app();
        let ctx = default_ctx();
        spawn_stream_for_message(&mut app, "Run a tool".into(), ctx);
        append_response_chunk(&mut app, "Partial", ctx);
        append_tool_call_delta(
            &mut app,
            crate::api::ToolCallDelta {
                index: 0,
                id: Some("call-1".into()),
                name: Some("lookup".into()),
                arguments: Some("{\"q\":".into()),
            },
        );

        report_incomplete_response(&mut app, &FinishReason::Length, ctx);
        assert!(finalize_stream(&mut app, ctx).is_none());

        let roles: Vec<_> = app.ui.messages.iter().map(|message| message.role).collect();
        assert_eq!(
            roles,
            [
                TranscriptRole::User,
                TranscriptRole::Assistant,
                TranscriptRole::AppWarning
            ]
        );
        assert_eq!(app.ui.messages[1].content, "Partial");
        assert!(!app.has_interruptible_activity());
    }

    #[test]
    fn finalize_stream_clears_interrupt_token_when_done() {
        let mut app = create_test_app();
        let ctx = default_ctx();

        let command = spawn_stream_for_message(&mut app, "Hello there".into(), ctx);
        assert!(matches!(command, Some(AppCommand::SpawnStream(_))));
        assert!(app.session.stream_cancel_token.is_some());

        let command = finalize_stream(&mut app, ctx);
        assert!(command.is_none());
        assert!(app.session.stream_cancel_token.is_none());
        assert!(!app.has_interruptible_activity());
    }
    #[test]
    fn submit_message_routes_to_image_generation_in_image_mode() {
        use crate::api::ModelKind;
        use crate::app::ActivityKind;
        use crate::core::image_generation::ImageGenerationProtocol;

        let mut app = create_test_app();
        app.session.model = "venice-sd35".into();
        app.session.model_kind = ModelKind::Image;
        app.session.provider_protocol.image_protocol = Some(ImageGenerationProtocol::Venice);
        let ctx = default_ctx();

        let command = spawn_stream_for_message(&mut app, "a quiet canal".into(), ctx);
        let Some(AppCommand::GenerateImage(params)) = command else {
            panic!("expected image generation command");
        };
        assert_eq!(params.model, "venice-sd35");
        assert_eq!(params.prompt, "a quiet canal");
        assert_eq!(params.protocol, ImageGenerationProtocol::Venice);
        assert_eq!(app.ui.activity_kind(), Some(ActivityKind::ImageGeneration));
        assert_eq!(
            app.ui.messages.back().unwrap().role,
            TranscriptRole::Assistant
        );
        assert_eq!(
            app.ui.messages.iter().rev().nth(1).unwrap().content,
            "a quiet canal"
        );
    }
}

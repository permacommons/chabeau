use super::{App, AppActionContext, AppCommand};
use crate::core::image::ImageAttachment;
use crate::core::message::AppMessageKind;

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

    let params = super::prepare_stream_params_for_message(app, message, ctx);
    Some(AppCommand::SpawnStream(params))
}

pub(super) fn retry_last_message(app: &mut App, ctx: AppActionContext) -> Option<AppCommand> {
    if app.session.is_image_mode() {
        return super::image_generation::submit_retry(app, ctx);
    }
    super::prepare_retry_stream(app, ctx)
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
    super::prepare_refine_stream(app, prompt, ctx)
}

pub(super) fn finalize_stream(app: &mut App, ctx: AppActionContext) -> Option<AppCommand> {
    super::discard_stale_tool_flow(app);
    let input_area_height = app.input_area_height(ctx.term_width);
    let pending_tool_calls = {
        let mut conversation = app.conversation();
        let pending = conversation.take_pending_tool_calls();
        if !pending.is_empty() {
            let available_height =
                conversation.calculate_available_height(ctx.term_height, input_area_height);
            conversation.update_scroll_position(available_height, ctx.term_width);
        }
        conversation.finalize_response();
        pending
    };

    app.end_streaming();

    if pending_tool_calls.is_empty() {
        app.session.tool_pipeline.continuation_messages = None;
        return None;
    }

    super::prepare_tool_flow(app, pending_tool_calls, ctx)
}

pub(super) fn append_response_chunk(app: &mut App, chunk: &str, ctx: AppActionContext) {
    if chunk.is_empty() {
        return;
    }

    let input_area_height = app.input_area_height(ctx.term_width);
    let mut conversation = app.conversation();
    let available_height =
        conversation.calculate_available_height(ctx.term_height, input_area_height);
    conversation.append_to_response(chunk, available_height, ctx.term_width);
}

pub(super) fn append_response_image(app: &mut App, image: ImageAttachment, ctx: AppActionContext) {
    let input_area_height = app.input_area_height(ctx.term_width);
    let mut conversation = app.conversation();
    let available_height =
        conversation.calculate_available_height(ctx.term_height, input_area_height);
    conversation.append_image_to_response(image, available_height, ctx.term_width);
}

pub(super) fn append_stream_app_message(
    app: &mut App,
    kind: AppMessageKind,
    message: String,
    ctx: AppActionContext,
) {
    let trimmed = message.trim();
    if trimmed.is_empty() {
        return;
    }

    let input_area_height = app.input_area_height(ctx.term_width);
    let mut conversation = app.conversation();
    conversation.add_app_message(kind, trimmed.to_string());
    let available_height =
        conversation.calculate_available_height(ctx.term_height, input_area_height);
    conversation.update_scroll_position(available_height, ctx.term_width);
}

pub(super) fn append_tool_call_delta(
    app: &mut App,
    delta: crate::core::chat_stream::ToolCallDelta,
) {
    let entry = app
        .session
        .tool_pipeline
        .pending_tool_calls
        .entry(delta.index)
        .or_insert_with(|| crate::core::app::session::PendingToolCall {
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::app::actions::AppCommand;
    use crate::core::message::{AppMessageKind, TranscriptRole};
    use crate::utils::test_utils::create_test_app;

    fn default_ctx() -> AppActionContext {
        AppActionContext {
            term_width: 80,
            term_height: 24,
        }
    }

    #[test]
    fn stream_app_message_adds_trimmed_content_and_keeps_stream_alive() {
        let mut app = create_test_app();
        let ctx = default_ctx();
        let command = spawn_stream_for_message(&mut app, "Hello there".into(), ctx);
        let stream_id = match command {
            Some(AppCommand::SpawnStream(params)) => params.stream_id,
            _ => panic!("expected stream"),
        };
        append_stream_app_message(
            &mut app,
            AppMessageKind::Warning,
            "  invalid utf8  ".into(),
            ctx,
        );
        let result = finalize_stream(&mut app, ctx);
        assert!(result.is_none() || matches!(result, Some(AppCommand::SpawnStream(_))));
        let last = app.ui.messages.back().expect("message");
        assert_eq!(last.role, TranscriptRole::AppWarning);
        assert_eq!(last.content, "invalid utf8");
        assert!(app.ui.is_streaming || stream_id > 0);
    }

    #[test]
    fn stream_tool_call_delta_flushes_on_complete() {
        let mut app = create_test_app();
        let ctx = default_ctx();
        let command = spawn_stream_for_message(&mut app, "Run a tool".into(), ctx);
        assert!(matches!(command, Some(AppCommand::SpawnStream(_))));
        append_tool_call_delta(
            &mut app,
            crate::core::chat_stream::ToolCallDelta {
                index: 0,
                id: Some("call-1".into()),
                name: Some("lookup".into()),
                arguments: Some("{\"q\":".into()),
            },
        );
        append_tool_call_delta(
            &mut app,
            crate::core::chat_stream::ToolCallDelta {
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
        use crate::core::app::ActivityKind;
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

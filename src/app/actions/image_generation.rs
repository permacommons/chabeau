use super::{App, AppActionContext, AppCommand};
use crate::core::image::ImageAttachment;
use crate::core::image_generation::options::ImageOptions;
use crate::core::image_generation::{ImageGenerationParams, ImageGenerationProtocol};
use crate::core::message::AppMessageKind;
use tokio_util::sync::CancellationToken;

/// Returns the image protocol when the session can generate images; otherwise
/// explains why not in the status line.
fn ready_image_protocol(app: &mut App) -> Option<ImageGenerationProtocol> {
    let Some(protocol) = app.session.provider_protocol.image_protocol else {
        app.conversation()
            .set_status("Image generation is not supported by this provider.");
        return None;
    };
    if app.session.model.trim().is_empty() {
        app.conversation()
            .set_status("Select an image model before generating.");
        return None;
    }
    Some(protocol)
}

fn generate_image(
    app: &App,
    protocol: ImageGenerationProtocol,
    prompt: String,
    input_images: Vec<ImageAttachment>,
    cancel_token: CancellationToken,
    stream_id: u64,
) -> AppCommand {
    AppCommand::GenerateImage(ImageGenerationParams {
        client: app.session.client.clone(),
        base_url: app.session.base_url.clone(),
        api_key: app.session.api_key.clone(),
        auth_mode: app.session.provider_protocol.auth_mode.clone(),
        protocol,
        model: app.session.model.clone(),
        prompt,
        input_images,
        options: ImageOptions {
            venice_safe_mode: app.config.venice_safe_mode.unwrap_or(false),
            ..Default::default()
        },
        cancel_token,
        stream_id,
    })
}

pub(super) fn submit_description(
    app: &mut App,
    description: String,
    ctx: AppActionContext,
) -> Option<AppCommand> {
    let protocol = ready_image_protocol(app)?;

    let term_width = ctx.term_width.max(1);
    let term_height = ctx.term_height.max(1);
    app.ui.focus_transcript();
    app.enable_auto_scroll();

    let (cancel_token, stream_id) = {
        let mut conversation = app.conversation();
        let (cancel_token, stream_id) = conversation.start_new_image_generation();
        let _ = conversation.add_user_message(description);
        app.scroll_to_latest(term_width, term_height);
        (cancel_token, stream_id)
    };
    let index = app
        .ui
        .last_selectable_message(crate::app::ui_state::EditSelectTarget::User)?;
    let message = &app.ui.messages[index];
    let (prompt, input_images) = (message.text_with_files(), message.images.clone());
    let left_out: Vec<_> = message.media.iter().map(|f| f.label.as_str()).collect();
    if !left_out.is_empty() {
        let status = format!(
            "Image models only accept images: {} left out",
            left_out.join(", ")
        );
        app.conversation().set_status(status);
    }

    Some(generate_image(
        app,
        protocol,
        prompt,
        input_images,
        cancel_token,
        stream_id,
    ))
}

pub(super) fn submit_retry(app: &mut App, ctx: AppActionContext) -> Option<AppCommand> {
    let protocol = ready_image_protocol(app)?;

    let term_width = ctx.term_width.max(1);
    let term_height = ctx.term_height.max(1);
    let available_height = app.transcript_height(term_width, term_height);
    let prompt = {
        let mut conversation = app.conversation();
        conversation.prepare_image_retry(available_height, term_width)
    };
    let Some((prompt, input_images)) = prompt else {
        app.conversation()
            .set_status("No previous image prompt to retry.");
        return None;
    };

    app.ui.focus_transcript();
    app.enable_auto_scroll();
    let (cancel_token, stream_id) = {
        let mut conversation = app.conversation();
        let (cancel_token, stream_id) = conversation.start_new_image_generation();
        app.scroll_to_latest(term_width, term_height);
        (cancel_token, stream_id)
    };

    Some(generate_image(
        app,
        protocol,
        prompt,
        input_images,
        cancel_token,
        stream_id,
    ))
}

pub(super) fn completed(
    app: &mut App,
    stream_id: u64,
    model: String,
    images: Vec<ImageAttachment>,
    ctx: AppActionContext,
) -> Option<AppCommand> {
    if !app.is_current_stream(stream_id)
        || !app.session.is_image_mode()
        || app.session.model != model
    {
        return None;
    }
    let term_width = ctx.term_width.max(1);
    let term_height = ctx.term_height.max(1);
    let available_height = app.transcript_height(term_width, term_height);
    {
        let mut conversation = app.conversation();
        for image in images {
            conversation.append_image_to_response(image, available_height, term_width);
        }
        conversation.finalize_response();
    }
    app.end_streaming();
    None
}

pub(super) fn failed(
    app: &mut App,
    stream_id: u64,
    model: String,
    message: String,
    ctx: AppActionContext,
) -> Option<AppCommand> {
    if !app.is_current_stream(stream_id)
        || !app.session.is_image_mode()
        || app.session.model != model
    {
        return None;
    }
    let term_width = ctx.term_width.max(1);
    let term_height = ctx.term_height.max(1);
    {
        let mut conversation = app.conversation();
        conversation.remove_trailing_empty_assistant_messages();
        conversation.add_app_message(AppMessageKind::Error, message);
        app.scroll_to_latest(term_width, term_height);
    }
    app.end_streaming();
    None
}

pub(super) fn cancel(app: &mut App, ctx: AppActionContext) {
    app.cancel_image_generation_if_active(ctx);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::ModelKind;
    use crate::app::actions::{
        apply_actions, AppAction, AppActionContext, AppActionEnvelope, StreamingAction,
    };
    use crate::app::ActivityKind;
    use crate::core::image_generation::ImageGenerationProtocol;
    use crate::core::message::TranscriptRole;
    use crate::utils::test_utils::{create_test_app, test_png_attachment};

    fn ctx() -> AppActionContext {
        AppActionContext {
            term_width: 80,
            term_height: 24,
        }
    }

    fn image_app() -> App {
        let mut app = create_test_app();
        app.session.model = "venice-sd35".into();
        app.session.model_kind = ModelKind::Image;
        app.session.provider_name = "venice".into();
        app.session.provider_display_name = "Venice AI".into();
        app.session.base_url = "https://api.venice.ai/api/v1".into();
        app.session.provider_protocol.image_protocol = Some(ImageGenerationProtocol::Venice);
        app
    }

    #[test]
    fn attached_images_are_edited_and_retried() {
        let mut app = image_app();
        let file = crate::core::user_attachments::LoadedFile::Image(test_png_attachment(4, 4));
        let label = app.ui.attach(file);
        let command = submit_description(&mut app, format!("{label} at night"), ctx());
        let Some(AppCommand::GenerateImage(params)) = command else {
            panic!("expected GenerateImage");
        };
        assert_eq!(params.prompt, "[Image #1] at night");
        assert_eq!(params.input_images.len(), 1);

        let Some(AppCommand::GenerateImage(retry)) = submit_retry(&mut app, ctx()) else {
            panic!("expected GenerateImage");
        };
        assert_eq!(retry.input_images, params.input_images);
    }

    fn submit(app: &mut App) -> (u64, String) {
        let command = submit_description(app, "a quiet canal".into(), ctx())
            .expect("image generation command");
        let AppCommand::GenerateImage(params) = command else {
            panic!("expected GenerateImage");
        };
        assert_eq!(params.prompt, "a quiet canal");
        assert_eq!(params.model, "venice-sd35");
        assert_eq!(params.protocol, ImageGenerationProtocol::Venice);
        (params.stream_id, params.model)
    }

    #[test]
    fn submit_description_starts_image_generation_turn() {
        let mut app = image_app();
        let (stream_id, _model) = submit(&mut app);
        assert_eq!(app.session.current_stream_id, stream_id);
        assert!(app.session.stream_cancel_token.is_some());
        assert_eq!(app.ui.activity_kind(), Some(ActivityKind::ImageGeneration));
        assert_eq!(app.ui.messages.len(), 2);
        assert_eq!(app.ui.messages[0].role, TranscriptRole::User);
        assert_eq!(app.ui.messages[0].content, "a quiet canal");
        assert_eq!(app.ui.messages[1].role, TranscriptRole::Assistant);
        assert!(app.ui.messages[1].is_empty_for_history());
    }

    #[test]
    fn completed_action_appends_images_and_finalizes_turn() {
        let mut app = image_app();
        let (stream_id, model) = submit(&mut app);
        let image = test_png_attachment(64, 32).with_alt("generated with venice-sd35");
        let commands = apply_actions(
            &mut app,
            [AppActionEnvelope {
                action: AppAction::Streaming(StreamingAction::ImageGenerationCompleted {
                    stream_id,
                    model,
                    images: vec![image.clone()],
                }),
                context: ctx(),
            }],
        );
        assert!(commands.is_empty());
        assert!(!app.ui.is_streaming);
        assert!(!app.has_interruptible_activity());
        assert_eq!(app.ui.activity_kind(), None);
        assert_eq!(app.ui.messages[1].images, vec![image]);
        assert_eq!(app.ui.messages[1].content, "");
        assert!(app.ui.current_response.is_empty());
    }

    #[test]
    fn failed_action_removes_placeholder_and_adds_error() {
        let mut app = image_app();
        let (stream_id, model) = submit(&mut app);
        let _ = apply_actions(
            &mut app,
            [AppActionEnvelope {
                action: AppAction::Streaming(StreamingAction::ImageGenerationFailed {
                    stream_id,
                    model,
                    message: "API Error: content policy".into(),
                }),
                context: ctx(),
            }],
        );
        assert!(!app.has_interruptible_activity());
        assert_eq!(app.ui.messages.len(), 2);
        assert_eq!(app.ui.messages[0].role, TranscriptRole::User);
        assert_eq!(app.ui.messages[1].role, TranscriptRole::AppError);
        assert_eq!(app.ui.messages[1].content, "API Error: content policy");
    }

    #[test]
    fn stale_completion_is_ignored() {
        let mut app = image_app();
        let (stream_id, model) = submit(&mut app);
        let _ = apply_actions(
            &mut app,
            [AppActionEnvelope {
                action: AppAction::Streaming(StreamingAction::ImageGenerationCompleted {
                    stream_id: stream_id + 1,
                    model,
                    images: vec![test_png_attachment(16, 16)],
                }),
                context: ctx(),
            }],
        );
        assert!(app.ui.messages[1].images.is_empty());
        assert!(app.has_interruptible_activity());
    }

    #[test]
    fn cancel_action_clears_placeholder_and_activity() {
        let mut app = image_app();
        let _ = submit(&mut app);
        let _ = apply_actions(
            &mut app,
            [AppActionEnvelope {
                action: AppAction::Streaming(StreamingAction::CancelStreaming),
                context: ctx(),
            }],
        );
        assert!(!app.has_interruptible_activity());
        assert_eq!(app.ui.activity_kind(), None);
        assert_eq!(app.ui.messages.len(), 1);
        assert_eq!(app.ui.messages[0].role, TranscriptRole::User);
        assert_eq!(
            app.ui.status.as_deref(),
            Some("Image generation cancelled.")
        );
    }

    #[test]
    fn unsupported_provider_rejects_image_submission() {
        let mut app = create_test_app();
        app.session.model_kind = ModelKind::Image;
        assert!(submit_description(&mut app, "a quiet canal".into(), ctx()).is_none());
        assert!(app
            .ui
            .status
            .as_deref()
            .is_some_and(|status| status.contains("not supported")));
    }
    #[test]
    fn retry_regenerates_last_image_prompt_and_replaces_response() {
        let mut app = image_app();
        let (first_stream_id, model) = submit(&mut app);
        let first_image = test_png_attachment(16, 16).with_alt("first");
        let _ = apply_actions(
            &mut app,
            [AppActionEnvelope {
                action: AppAction::Streaming(StreamingAction::ImageGenerationCompleted {
                    stream_id: first_stream_id,
                    model: model.clone(),
                    images: vec![first_image],
                }),
                context: ctx(),
            }],
        );
        assert_eq!(app.ui.messages.len(), 2);
        assert_eq!(app.ui.messages[1].images.len(), 1);
        assert!(app.session.retrying_message_index.is_none());

        let commands = apply_actions(
            &mut app,
            [AppActionEnvelope {
                action: AppAction::Streaming(StreamingAction::RetryLastMessage),
                context: ctx(),
            }],
        );
        assert_eq!(commands.len(), 1);
        let AppCommand::GenerateImage(params) = commands.into_iter().next().unwrap() else {
            panic!("expected GenerateImage");
        };
        assert_eq!(params.prompt, "a quiet canal");
        assert_eq!(params.model, "venice-sd35");
        assert_eq!(params.stream_id, app.session.current_stream_id);
        assert_eq!(app.ui.messages.len(), 2);
        assert_eq!(app.ui.messages[0].content, "a quiet canal");
        assert!(app.ui.messages[1].images.is_empty());
        assert!(app.ui.messages[1].content.is_empty());
        assert_eq!(app.session.retrying_message_index, Some(1));
        assert_eq!(app.session.active_assistant_message_index, Some(1));
        assert_eq!(app.ui.activity_kind(), Some(ActivityKind::ImageGeneration));
        assert!(app.session.stream_cancel_token.is_some());

        let second_image = test_png_attachment(32, 32).with_alt("second");
        let _ = apply_actions(
            &mut app,
            [AppActionEnvelope {
                action: AppAction::Streaming(StreamingAction::ImageGenerationCompleted {
                    stream_id: params.stream_id,
                    model: params.model,
                    images: vec![second_image.clone()],
                }),
                context: ctx(),
            }],
        );
        assert_eq!(app.ui.messages[1].images, vec![second_image]);
        assert!(app.session.retrying_message_index.is_none());
        assert!(!app.has_interruptible_activity());
    }

    #[test]
    fn retry_after_failure_reuses_last_prompt() {
        let mut app = image_app();
        let (stream_id, model) = submit(&mut app);
        let _ = apply_actions(
            &mut app,
            [AppActionEnvelope {
                action: AppAction::Streaming(StreamingAction::ImageGenerationFailed {
                    stream_id,
                    model,
                    message: "API Error: content policy".into(),
                }),
                context: ctx(),
            }],
        );
        assert_eq!(app.ui.messages.len(), 2);
        assert_eq!(app.ui.messages[1].role, TranscriptRole::AppError);

        let commands = apply_actions(
            &mut app,
            [AppActionEnvelope {
                action: AppAction::Streaming(StreamingAction::RetryLastMessage),
                context: ctx(),
            }],
        );
        let Some(AppCommand::GenerateImage(params)) = commands.into_iter().next() else {
            panic!("expected GenerateImage");
        };
        assert_eq!(params.prompt, "a quiet canal");
        assert_eq!(app.ui.messages.len(), 3);
        assert_eq!(app.ui.messages[0].role, TranscriptRole::User);
        assert_eq!(app.ui.messages[1].role, TranscriptRole::AppError);
        assert_eq!(app.ui.messages[2].role, TranscriptRole::Assistant);
        assert_eq!(app.session.retrying_message_index, Some(2));
        assert_eq!(app.session.active_assistant_message_index, Some(2));
    }

    #[test]
    fn retry_without_prompt_reports_status() {
        let mut app = image_app();
        let commands = apply_actions(
            &mut app,
            [AppActionEnvelope {
                action: AppAction::Streaming(StreamingAction::RetryLastMessage),
                context: ctx(),
            }],
        );
        assert!(commands.is_empty());
        assert_eq!(
            app.ui.status.as_deref(),
            Some("No previous image prompt to retry.")
        );
        assert!(!app.has_interruptible_activity());
        assert!(app.session.retrying_message_index.is_none());
    }
}

use crate::core::app::StreamingAction;
use crate::core::image_generation::{request_image_generation, ImageGenerationParams};

use super::ExecutorContext;

pub fn spawn_image_generation(context: ExecutorContext, params: ImageGenerationParams) {
    tokio::spawn(async move {
        let ctx = context.action_context();
        let stream_id = params.stream_id;
        let model = params.model.clone();
        let cancel_token = params.cancel_token.clone();
        let result = tokio::select! {
            _ = cancel_token.cancelled() => return,
            result = request_image_generation(&params) => result,
        };
        let action = match result {
            Ok(images) => StreamingAction::ImageGenerationCompleted {
                stream_id,
                model,
                images,
            },
            Err(message) => StreamingAction::ImageGenerationFailed {
                stream_id,
                model,
                message,
            },
        };
        context.dispatcher.dispatch_streaming_many([action], ctx);
    });
}

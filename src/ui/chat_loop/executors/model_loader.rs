use crate::api::models::fetch_models_with_type;
use crate::core::app::{AppActionContext, AppActionDispatcher, ModelPickerRequest, PickerAction};

pub fn spawn_model_picker_loader(dispatcher: AppActionDispatcher, request: ModelPickerRequest) {
    tokio::spawn(async move {
        let ModelPickerRequest {
            client,
            base_url,
            api_key,
            auth_mode,
            default_model_for_provider,
            include_image_models,
        } = request;

        let fetch_result = fetch_models_with_type(
            &client,
            &base_url,
            &api_key,
            &auth_mode,
            include_image_models.then_some("all"),
        )
        .await
        .map_err(|e| e.to_string());

        let action = match fetch_result {
            Ok(models_response) => PickerAction::ModelPickerLoaded {
                default_model_for_provider,
                models_response,
            },
            Err(error) => PickerAction::ModelPickerLoadFailed { error },
        };

        dispatcher.dispatch_many([action], AppActionContext::default());
    });
}

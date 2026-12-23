use crate::api::models::fetch_models_for_provider;
use crate::core::app::{AppActionContext, AppActionDispatcher, ModelPickerRequest, PickerAction};

async fn fetch_picker_models(
    request: ModelPickerRequest,
) -> Result<(Option<String>, crate::api::ModelsResponse), String> {
    let ModelPickerRequest {
        client,
        base_url,
        api_key,
        auth_mode,
        default_model_for_provider,
        image_protocol,
    } = request;

    fetch_models_for_provider(&client, &base_url, &api_key, &auth_mode, image_protocol)
        .await
        .map(|models| (default_model_for_provider, models))
        .map_err(|e| e.to_string())
}

pub fn spawn_model_picker_loader(dispatcher: AppActionDispatcher, request: ModelPickerRequest) {
    tokio::spawn(async move {
        let action = match fetch_picker_models(request).await {
            Ok((default_model_for_provider, models_response)) => PickerAction::ModelPickerLoaded {
                default_model_for_provider,
                models_response,
            },
            Err(error) => PickerAction::ModelPickerLoadFailed { error },
        };

        dispatcher.dispatch_many([action], AppActionContext::default());
    });
}

pub fn spawn_model_selection_loader(
    dispatcher: AppActionDispatcher,
    request: ModelPickerRequest,
    model_id: String,
) {
    tokio::spawn(async move {
        let action = match fetch_picker_models(request).await {
            Ok((_, models_response)) => PickerAction::ModelSelectionLoaded {
                model_id,
                models_response,
            },
            Err(error) => PickerAction::ModelSelectionLoadFailed { model_id, error },
        };

        dispatcher.dispatch_many([action], AppActionContext::default());
    });
}

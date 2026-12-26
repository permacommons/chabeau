use crate::api::neutral::Effort;
use crate::app::{AppActionContext, AppActionDispatcher, ModelPickerRequest, PickerAction};

pub fn spawn_model_picker_loader(dispatcher: AppActionDispatcher, request: ModelPickerRequest) {
    tokio::spawn(async move {
        let action = match request.fetch().await {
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
        let action = match request.fetch().await {
            Ok((_, models_response)) => PickerAction::ModelSelectionLoaded {
                model_id,
                models_response,
            },
            Err(error) => PickerAction::ModelSelectionLoadFailed { model_id, error },
        };

        dispatcher.dispatch_many([action], AppActionContext::default());
    });
}

pub fn spawn_effort_loader(
    dispatcher: AppActionDispatcher,
    request: ModelPickerRequest,
    model: String,
    requested: Option<Effort>,
) {
    tokio::spawn(async move {
        let provider = request.provider_name.clone();
        let models = request.fetch().await.map(|(_, models)| models);
        let action = PickerAction::EffortLevelsLoaded {
            provider,
            model,
            requested,
            models,
        };
        dispatcher.dispatch_many([action], AppActionContext::default());
    });
}

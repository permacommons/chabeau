//! The reasoning effort of the current model: which levels it supports, which
//! one is active, and how to change it.

use super::actions::set_status_message;
use super::picker::PickerMode;
use super::ui_state::ActivityKind;
use super::{App, AppActionContext, AppCommand, BlockingJob};
use crate::api::adapters::AdapterKind;
use crate::api::neutral::Effort;
use crate::api::{EffortLevels, ModelsResponse};

fn join_levels(levels: &[Effort]) -> String {
    let names: Vec<_> = levels.iter().map(|level| level.as_str()).collect();
    names.join(", ")
}

fn describe(effort: Option<Effort>) -> &'static str {
    effort.map_or("provider default", Effort::as_str)
}

impl App {
    /// The effort to request from the current model. `None` leaves it to the
    /// provider.
    pub fn effort(&self) -> Option<Effort> {
        let session = &self.session;
        let key = (session.provider_name.clone(), session.model.clone());
        match session.effort_choices.get(&key) {
            Some(choice) => *choice,
            None => self
                .config
                .get_default_effort(&session.provider_name, &session.model),
        }
    }

    /// Sets the effort for the current model in this session.
    pub fn set_effort(&mut self, effort: Option<Effort>) {
        let key = (
            self.session.provider_name.clone(),
            self.session.model.clone(),
        );
        self.session.effort_choices.insert(key, effort);
    }

    /// Restores the effort of a saved session. Without one, the saved default
    /// applies.
    pub(crate) fn restore_effort(&mut self, effort: Option<Effort>) {
        if effort.is_some() {
            self.set_effort(effort);
            return;
        }
        let session = &mut self.session;
        let key = (session.provider_name.clone(), session.model.clone());
        session.effort_choices.remove(&key);
    }

    /// Levels to offer when the provider doesn't report any.
    fn standard_effort_levels(&self) -> EffortLevels {
        let messages_api = self.session.provider_protocol.adapter == AdapterKind::AnthropicMessages;
        EffortLevels {
            levels: Effort::ALL
                .into_iter()
                .filter(|level| !messages_api || *level >= Effort::Low)
                .collect(),
            default: None,
        }
    }

    /// Continues `/effort` once the provider's models are known: sets the
    /// requested level if the model supports it, or offers a choice.
    pub(super) fn complete_effort_request(
        &mut self,
        provider: &str,
        model: &str,
        requested: Option<Effort>,
        models: Result<ModelsResponse, String>,
        ctx: AppActionContext,
    ) {
        self.ui.end_activity(ActivityKind::ModelRequest);
        if self.session.provider_name != provider || self.session.model != model {
            return;
        }
        let reported = match models {
            Ok(response) => response
                .data
                .iter()
                .find(|info| info.id == model)
                .and_then(|info| info.effort_levels()),
            Err(error) => {
                tracing::warn!(%error, "could not look up effort levels");
                None
            }
        };
        let is_reported = reported.is_some();
        let supported = reported.unwrap_or_else(|| self.standard_effort_levels());
        if supported.levels.is_empty() {
            let status = format!("{model} has no effort setting");
            set_status_message(self, status, ctx);
            return;
        }
        let Some(level) = requested else {
            self.close_inspect();
            self.open_effort_picker(supported, is_reported);
            return;
        };
        let status = if !supported.levels.contains(&level) {
            format!(
                "{model} doesn't support {} effort. Available: {}",
                level.as_str(),
                join_levels(&supported.levels)
            )
        } else {
            self.set_effort(Some(level));
            let note = if is_reported {
                ""
            } else {
                " (couldn't check whether the model supports it)"
            };
            format!("Effort set: {}{note}", level.as_str())
        };
        set_status_message(self, status, ctx);
    }

    fn open_effort_picker(&mut self, supported: EffortLevels, is_reported: bool) {
        let session = &self.session;
        let saved = self
            .config
            .get_default_effort(&session.provider_name, &session.model);
        let active = self.effort();
        self.picker
            .open_effort_picker(supported, is_reported, active, saved);
    }

    /// Applies the level selected in the picker, which then closes.
    pub(super) fn apply_selected_effort(&mut self, set_as_default: bool) -> Option<AppCommand> {
        let selected = self
            .picker_state()
            .and_then(|state| state.selected_id())
            .map(Effort::parse);
        self.close_picker();
        let effort = selected?;
        self.set_effort(effort);
        if !set_as_default {
            let status = format!("Effort set: {} (session only)", describe(effort));
            self.conversation().set_status(status);
            return None;
        }

        let provider = self.session.provider_name.clone();
        let model = self.session.model.clone();
        let (saved_provider, saved_model) = (provider.clone(), model.clone());
        let job = BlockingJob::save_config(
            move |config| {
                config.set_default_effort(&provider, &model, effort);
                Ok(())
            },
            move |app, saved, ctx| {
                let note = match saved {
                    Ok(()) => {
                        app.config
                            .set_default_effort(&saved_provider, &saved_model, effort);
                        format!("saved as default for {saved_provider}:{saved_model}")
                    }
                    Err(error) => format!("failed to save as default: {error}"),
                };
                let status = format!("Effort set: {} ({note})", describe(effort));
                set_status_message(app, status, ctx);
                None
            },
        );
        Some(job.into())
    }

    /// Forgets the saved default of the current model and updates the picker.
    pub(super) fn default_effort_removed(&mut self) {
        let provider = self.session.provider_name.clone();
        let model = self.session.model.clone();
        self.config.set_default_effort(&provider, &model, None);
        if self.current_picker_mode() != Some(PickerMode::Effort) {
            return;
        }
        let state = self
            .picker
            .active()
            .and_then(|picker| picker.effort_state());
        if let Some((supported, is_reported)) =
            state.map(|state| (state.supported.clone(), state.is_reported))
        {
            self.open_effort_picker(supported, is_reported);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::actions::{apply_action, AppAction, CommandAction, PickerAction};
    use crate::utils::test_utils::{create_test_app, with_test_config_env};
    use serde_json::json;

    fn ctx() -> AppActionContext {
        AppActionContext {
            term_width: 100,
            term_height: 24,
        }
    }

    fn test_app() -> App {
        let mut app = create_test_app();
        app.session.provider_name = "gateway".into();
        app.session.model = "thinker".into();
        app
    }

    fn models(efforts: serde_json::Value) -> Result<ModelsResponse, String> {
        let model = json!({
            "id": "thinker",
            "supported_parameters": ["reasoning"],
            "reasoning": {"supported_efforts": efforts, "default_effort": "medium"},
        });
        Ok(serde_json::from_value(json!({"data": [model]})).unwrap())
    }

    fn run(app: &mut App, command: &str) -> Option<AppCommand> {
        let action = CommandAction::ProcessCommand {
            input: command.into(),
        };
        apply_action(app, AppAction::Input(action.into()), ctx())
    }

    fn pick(app: &mut App, action: PickerAction) {
        let action: AppAction = action.into();
        if let Some(AppCommand::Blocking(job)) = apply_action(app, action, ctx()) {
            app.run_job_inline(job, ctx());
        }
    }

    /// Runs a command that looks up the model, and answers the request.
    fn run_with_models(app: &mut App, command: &str, models: Result<ModelsResponse, String>) {
        let Some(AppCommand::LoadEffortLevels {
            model, requested, ..
        }) = run(app, command)
        else {
            panic!("expected a lookup for {command}");
        };
        let provider = app.session.provider_name.clone();
        pick(
            app,
            PickerAction::EffortLevelsLoaded {
                provider,
                model,
                requested,
                models,
            },
        );
    }

    fn labels(app: &App) -> Vec<&str> {
        let items = &app.picker_state().expect("picker").items;
        items.iter().map(|item| item.label.as_str()).collect()
    }

    #[test]
    fn command_sets_only_supported_levels() {
        let mut app = test_app();
        run_with_models(&mut app, "/effort High", models(json!(["high", "low"])));
        assert_eq!(app.effort(), Some(Effort::High));
        assert_eq!(app.ui.status.as_deref(), Some("Effort set: high"));

        run_with_models(&mut app, "/effort max", models(json!(["high", "low"])));
        assert_eq!(app.effort(), Some(Effort::High));
        assert_eq!(
            app.ui.status.as_deref(),
            Some("thinker doesn't support max effort. Available: low, high")
        );

        run_with_models(&mut app, "/effort max", Err("offline".into()));
        assert_eq!(app.effort(), Some(Effort::Max));
        assert!(app.ui.status.as_deref().unwrap().contains("couldn't check"));

        assert!(run(&mut app, "/effort default").is_none());
        assert_eq!(app.effort(), None);
        assert!(run(&mut app, "/effort loud").is_none());
        assert!(app.ui.status.as_deref().unwrap().contains("Usage"));
    }

    #[test]
    fn models_without_effort_are_reported() {
        let mut app = test_app();
        run_with_models(&mut app, "/effort", models(json!([])));
        assert!(app.picker_state().is_none());
        assert_eq!(
            app.ui.status.as_deref(),
            Some("thinker has no effort setting")
        );
    }

    #[test]
    fn choice_belongs_to_the_model_and_is_sent() {
        let mut app = test_app();
        app.config
            .set_default_effort("gateway", "other", Some(Effort::Low));
        app.set_effort(Some(Effort::High));

        let sent = |app: &mut App| {
            app.build_stream_params(Vec::new(), Default::default(), 1)
                .effort
        };
        assert_eq!(sent(&mut app), Some(Effort::High));
        app.session.model = "other".into();
        assert_eq!(sent(&mut app), Some(Effort::Low));
        app.set_effort(None);
        assert_eq!(sent(&mut app), None);
        app.session.model = "thinker".into();
        assert_eq!(sent(&mut app), Some(Effort::High));
    }

    #[test]
    fn changing_effort_leaves_the_current_turn_alone() {
        let mut app = test_app();
        app.set_effort(Some(Effort::High));
        app.build_stream_params(Vec::new(), Default::default(), 1);
        app.set_effort(Some(Effort::Low));
        let continuation = app.session.tool_pipeline.take_continuation();
        assert_eq!(continuation.expect("turn").effort, Some(Effort::High));
    }

    #[test]
    fn restoring_a_session_without_effort_uses_the_saved_default() {
        let mut app = test_app();
        app.config
            .set_default_effort("gateway", "thinker", Some(Effort::Low));
        app.restore_effort(Some(Effort::High));
        assert_eq!(app.effort(), Some(Effort::High));
        app.restore_effort(None);
        assert_eq!(app.effort(), Some(Effort::Low));
    }

    #[test]
    fn late_answers_for_another_model_are_ignored() {
        let mut app = test_app();
        let request = run(&mut app, "/effort high");
        assert!(matches!(request, Some(AppCommand::LoadEffortLevels { .. })));
        app.session.model = "other".into();
        pick(
            &mut app,
            PickerAction::EffortLevelsLoaded {
                provider: "gateway".into(),
                model: "thinker".into(),
                requested: Some(Effort::High),
                models: models(json!(["high"])),
            },
        );
        assert_eq!(app.effort(), None);
    }

    #[test]
    fn picker_applies_saves_and_removes_a_default() {
        with_test_config_env(|_| {
            let mut app = test_app();
            let levels = json!(["max", "high", "low"]);
            run_with_models(&mut app, "/effort", models(levels.clone()));
            assert_eq!(labels(&app), ["[Provider default]", "low", "high", "max"]);
            let default = &app.picker_state().unwrap().items[0];
            assert_eq!(default.metadata.as_deref(), Some("medium"));

            pick(&mut app, PickerAction::PickerMoveDown);
            pick(
                &mut app,
                PickerAction::PickerApplySelection { persistent: true },
            );
            assert!(app.picker_state().is_none());
            assert_eq!(app.effort(), Some(Effort::Low));
            let saved = |app: &App| {
                let on_disk = crate::core::config::data::Config::load().unwrap();
                let value = on_disk.get_default_effort("gateway", "thinker");
                assert_eq!(app.config.get_default_effort("gateway", "thinker"), value);
                value
            };
            assert_eq!(saved(&app), Some(Effort::Low));

            run_with_models(&mut app, "/effort", models(levels));
            assert_eq!(labels(&app), ["[Provider default]", "low*", "high", "max"]);
            assert_eq!(app.picker_state().unwrap().selected, 1);
            pick(&mut app, PickerAction::PickerDelete);
            assert_eq!(saved(&app), None);
            assert_eq!(labels(&app), ["[Provider default]", "low", "high", "max"]);
        });
    }
}

use super::actions::set_status_message;
use super::blocking::save_config;
use super::picker::{
    self, ActivePicker, CharacterPickerState, CommandPickerState, EffortPickerState,
    McpPickerState, ModelPickerState, PersonaPickerState, PickerController, PickerMode,
    PresetPickerState, ProviderPickerState, ThemePickerState, ToolsPickerState,
};
use super::ui_state::ActivityKind;
use super::{App, AppCommand, BlockingJob};
use crate::api::models::fetch_models_for_provider;
use crate::api::ModelsResponse;
use crate::character::{CharacterCard, CharacterService};
use crate::core::config::data::Config;
use crate::core::image_generation::ImageGenerationProtocol;
use crate::ui::picker::PickerState;
use reqwest::Client;

#[derive(Clone)]
pub struct ModelPickerRequest {
    pub client: Client,
    pub provider_name: String,
    pub base_url: String,
    pub api_key: String,
    pub auth_mode: String,
    pub image_protocol: Option<ImageGenerationProtocol>,
}

impl ModelPickerRequest {
    /// Fetches the provider's models, along with its default model from the
    /// config file.
    pub async fn fetch(self) -> Result<(Option<String>, ModelsResponse), String> {
        let provider_name = self.provider_name;
        let default_model = tokio::task::spawn_blocking(move || {
            Config::load_test_safe()
                .map(|config| config.get_default_model(&provider_name).cloned())
                .map_err(|err| err.to_string())
        })
        .await
        .map_err(|err| err.to_string())??;
        let models = fetch_models_for_provider(
            &self.client,
            &self.base_url,
            &self.api_key,
            &self.auth_mode,
            self.image_protocol,
        )
        .await
        .map_err(|err| err.to_string())?;
        Ok((default_model, models))
    }
}

fn load_character_cards(service: &mut CharacterService) -> Result<Vec<CharacterCard>, String> {
    let metadata = service
        .list_metadata()
        .map_err(|err| format!("Error loading characters: {err}"))?;
    metadata
        .into_iter()
        .map(|entry| {
            service
                .resolve_by_name(&entry.name)
                .map_err(|err| format!("Error loading character '{}': {}", entry.name, err))
        })
        .collect()
}

impl App {
    pub fn active_picker(&self) -> Option<&ActivePicker> {
        self.picker.active()
    }

    #[cfg(test)]
    pub fn active_picker_mut(&mut self) -> Option<&mut ActivePicker> {
        self.picker.active_mut()
    }

    pub fn current_picker_mode(&self) -> Option<PickerMode> {
        self.picker.current_mode()
    }

    pub fn picker_state(&self) -> Option<&PickerState> {
        self.picker.state()
    }

    pub fn picker_state_mut(&mut self) -> Option<&mut PickerState> {
        self.picker.state_mut()
    }

    pub fn theme_picker_state(&self) -> Option<&ThemePickerState> {
        self.picker.active().and_then(ActivePicker::theme_state)
    }

    pub fn theme_picker_state_mut(&mut self) -> Option<&mut ThemePickerState> {
        self.picker
            .active_mut()
            .and_then(ActivePicker::theme_state_mut)
    }

    pub fn model_picker_state(&self) -> Option<&ModelPickerState> {
        self.picker.active().and_then(ActivePicker::model_state)
    }

    pub fn model_picker_state_mut(&mut self) -> Option<&mut ModelPickerState> {
        self.picker
            .active_mut()
            .and_then(ActivePicker::model_state_mut)
    }

    pub fn provider_picker_state(&self) -> Option<&ProviderPickerState> {
        self.picker.active().and_then(ActivePicker::provider_state)
    }

    pub fn provider_picker_state_mut(&mut self) -> Option<&mut ProviderPickerState> {
        self.picker
            .active_mut()
            .and_then(ActivePicker::provider_state_mut)
    }

    pub fn mcp_picker_state_mut(&mut self) -> Option<&mut McpPickerState> {
        self.picker
            .active_mut()
            .and_then(ActivePicker::mcp_state_mut)
    }

    pub fn command_picker_state(&self) -> Option<&CommandPickerState> {
        self.picker.active().and_then(ActivePicker::command_state)
    }

    pub fn command_picker_state_mut(&mut self) -> Option<&mut CommandPickerState> {
        self.picker
            .active_mut()
            .and_then(ActivePicker::command_state_mut)
    }

    pub fn tools_picker_state(&self) -> Option<&ToolsPickerState> {
        self.picker.active().and_then(ActivePicker::tools_state)
    }

    pub fn tools_picker_state_mut(&mut self) -> Option<&mut ToolsPickerState> {
        self.picker
            .active_mut()
            .and_then(ActivePicker::tools_state_mut)
    }

    /// Opens the tools picker.
    pub fn tools_picker_job(&self) -> BlockingJob {
        BlockingJob::new(
            "Loading tools",
            picker::web_search_behavior_summary,
            |app, web_search_behavior, _| {
                app.close_inspect();
                app.picker
                    .open_tools_picker(&app.config, web_search_behavior);
                None
            },
        )
    }

    pub fn filter_tools(&mut self) {
        self.picker.filter_tools();
    }

    pub fn toggle_selected_tool(&mut self) {
        if self.picker.toggle_selected_tool().is_some() {
            self.picker.update_title();
        }
    }

    pub fn close_picker(&mut self) {
        self.picker.close();
        self.close_inspect();
    }

    /// Opens a theme picker with built-in and custom themes.
    pub fn theme_picker_job(&self) -> BlockingJob {
        BlockingJob::new(
            "Loading themes",
            || Config::load_test_safe().map_err(|err| err.to_string()),
            |app, config, ctx| {
                app.close_inspect();
                match config {
                    Ok(config) => app.picker.open_theme_picker(&mut app.ui, config),
                    Err(err) => {
                        set_status_message(app, format!("Theme picker error: {}", err), ctx)
                    }
                }
                None
            },
        )
    }

    /// Apply theme temporarily for preview (does not persist config)
    pub fn preview_theme_by_id(&mut self, id: &str) {
        let mut controller = self.theme_controller();
        controller.preview_theme_by_id(id);
    }

    /// Revert theme to the one before opening picker (on cancel)
    pub fn revert_theme_preview(&mut self) {
        let mut controller = self.theme_controller();
        controller.revert_theme_preview();
    }

    /// Open a model picker modal with available models from current provider
    pub async fn open_model_picker(&mut self) -> Result<(), Box<dyn std::error::Error>> {
        self.close_inspect();
        let (default_model, models_response) = self.prepare_model_picker_request().fetch().await?;
        self.complete_model_picker_request(default_model, models_response)
    }

    pub fn prepare_model_picker_request(&mut self) -> ModelPickerRequest {
        self.ui.begin_activity(ActivityKind::ModelRequest);
        ModelPickerRequest {
            client: self.session.client.clone(),
            provider_name: self.session.provider_name.clone(),
            base_url: self.session.base_url.clone(),
            api_key: self.session.api_key.clone(),
            auth_mode: self.session.provider_protocol.auth_mode.clone(),
            image_protocol: self.session.provider_protocol.image_protocol,
        }
    }

    pub fn complete_model_picker_request(
        &mut self,
        default_model_for_provider: Option<String>,
        models_response: ModelsResponse,
    ) -> Result<(), Box<dyn std::error::Error>> {
        let result = self.picker.populate_model_picker_from_response(
            &self.session,
            default_model_for_provider,
            models_response,
        );
        self.ui.end_activity(ActivityKind::ModelRequest);
        result
    }

    pub fn fail_model_picker_request(&mut self) {
        self.ui.end_activity(ActivityKind::ModelRequest);
    }

    /// Filter models based on search term and update picker
    pub fn filter_models(&mut self) {
        self.picker.filter_models();
    }

    /// Filter themes based on search term and update picker
    pub fn filter_themes(&mut self) {
        self.picker.filter_themes();
    }

    /// Filter providers based on search term and update picker
    pub fn filter_providers(&mut self) {
        self.picker.filter_providers();
    }

    /// Sort picker items based on current sort mode
    pub fn sort_picker_items(&mut self) {
        self.picker.sort_items();
    }

    /// Update picker title to show sort mode
    pub fn update_picker_title(&mut self) {
        self.picker.update_title();
    }

    /// Revert model to the one before opening picker (on cancel)
    pub fn revert_model_preview(&mut self) {
        self.picker.revert_model_preview(&mut self.session);
    }

    /// Opens a provider picker with the providers that have a stored key.
    pub fn provider_picker_job(&self) -> BlockingJob {
        BlockingJob::new(
            "Loading providers",
            PickerController::load_provider_items,
            |app, items, _| {
                app.close_inspect();
                match items {
                    Ok(items) => app.picker.open_provider_picker(items, &app.session),
                    Err(message) => {
                        app.conversation().set_status(message);
                        return None;
                    }
                }
                app.continue_provider_setup()
            },
        )
    }

    /// Revert provider to the one before opening picker (on cancel)
    pub fn revert_provider_preview(&mut self) {
        self.picker.revert_provider_preview(&mut self.session);
    }

    /// Clear provider->model transition state when model is successfully selected
    pub fn complete_provider_model_transition(&mut self) {
        self.picker.complete_provider_model_transition();
    }

    /// Opens a character picker with the available character cards.
    pub fn character_picker_job(&self) -> BlockingJob {
        let mut service = self.character_service.clone();
        BlockingJob::new(
            "Loading characters",
            move || {
                let cards = load_character_cards(&mut service);
                let config = Config::load_test_safe().map_err(|err| err.to_string());
                (service, cards.and_then(|cards| Ok((cards, config?))))
            },
            |app, (service, loaded), _| {
                app.character_service = service;
                app.close_inspect();
                let opened = loaded.and_then(|(cards, config)| {
                    app.picker
                        .open_character_picker(cards, &app.session, &config)
                });
                if let Err(message) = opened {
                    app.conversation().set_status(message);
                }
                None
            },
        )
    }

    /// Open a persona picker modal with available personas
    pub fn open_persona_picker(&mut self) {
        self.close_inspect();
        if let Err(message) = self
            .picker
            .open_persona_picker(&self.persona_manager, &self.session)
        {
            self.conversation().set_status(message);
        }
    }

    /// Applies the character selected in the picker, which then closes.
    pub fn apply_selected_character(&mut self, set_as_default: bool) -> Option<AppCommand> {
        let character_name = self
            .picker
            .active()
            .and_then(|picker| picker.state.selected_id())
            .map(|s| s.to_string());

        let Some(character_name) = character_name else {
            self.close_picker();
            return None;
        };
        if character_name == picker::NEW_ENTRY_ID {
            self.import_character();
            return None;
        }
        if character_name == picker::TURN_OFF_CHARACTER_ID {
            self.turn_off_character();
            self.close_picker();
            return None;
        }

        let mut service = self.character_service.clone();
        let provider = self.session.provider_name.clone();
        let model = self.session.model.clone();
        let job = BlockingJob::new(
            "Loading character",
            move || {
                let loaded = service.resolve_by_name(&character_name).map(|card| {
                    let saved = set_as_default.then(|| {
                        save_config(|config| {
                            config.set_default_character(
                                provider.clone(),
                                model.clone(),
                                character_name,
                            );
                            Ok(())
                        })
                        .map(|()| format!("{provider}:{model}"))
                    });
                    (card, saved)
                });
                (service, loaded.map_err(|err| err.to_string()))
            },
            |app, (service, loaded), _| {
                app.character_service = service;
                let status = match loaded {
                    Ok((card, saved)) => {
                        let name = card.data.name.clone();
                        app.session.set_character(card);
                        // Won't show again if already shown.
                        app.conversation().show_character_greeting_if_needed();
                        match saved {
                            None => format!("Character set: {name}"),
                            Some(Ok(scope)) => {
                                format!("Character set: {name} (saved as default for {scope})")
                            }
                            Some(Err(err)) => {
                                format!("Character set: {name} (failed to save as default: {err})")
                            }
                        }
                    }
                    Err(err) => format!("Error loading character: {err}"),
                };
                app.conversation().set_status(status);
                app.close_picker();
                None
            },
        );
        Some(job.into())
    }

    /// Filter characters based on search term and update picker
    pub fn filter_characters(&mut self) {
        self.picker.filter_characters();
    }

    /// Apply the selected persona from the picker
    pub fn apply_selected_persona(&mut self, set_as_default: bool) -> Option<AppCommand> {
        let mut command = None;
        let persona_id = self
            .picker
            .active()
            .and_then(|picker| picker.state.selected_id())
            .map(|s| s.to_string());

        if let Some(persona_id) = persona_id {
            if persona_id == picker::NEW_ENTRY_ID {
                self.create_entry(PickerMode::Persona);
                return None;
            }
            if persona_id == picker::TURN_OFF_PERSONA_ID {
                self.turn_off_persona();
                self.close_picker();
                return None;
            }

            match self.persona_manager.set_active_persona(&persona_id) {
                Ok(()) => {
                    let persona_name = self
                        .persona_manager
                        .get_active_persona()
                        .map(|p| p.display_name.clone())
                        .unwrap_or_else(|| "Unknown".to_string());
                    self.ui.update_user_display_name(persona_name.clone());

                    if set_as_default {
                        // Set as default for current provider/model
                        let provider = self.session.provider_name.clone();
                        let model = self.session.model.clone();

                        let change = self.persona_manager.set_default_for_provider_model(
                            &provider,
                            &model,
                            &persona_id,
                        );
                        let job = BlockingJob::save_config(change, move |app, saved, _| {
                            let status = match saved {
                                Ok(()) => format!(
                                    "Persona activated: {} (saved as default for {}:{})",
                                    persona_name, provider, model
                                ),
                                Err(e) => format!(
                                    "Persona activated: {} (failed to save as default: {})",
                                    persona_name, e
                                ),
                            };
                            app.conversation().set_status(status);
                            None
                        });
                        command = Some(job.into());
                    } else {
                        self.conversation()
                            .set_status(format!("Persona activated: {}", persona_name));
                    }
                }
                Err(e) => {
                    self.conversation()
                        .set_status(format!("Error activating persona: {}", e));
                }
            }
        }
        self.close_picker();
        command
    }

    pub fn turn_off_character(&mut self) {
        self.session.clear_character();
        self.conversation().set_status("Character mode disabled");
    }

    pub fn turn_off_persona(&mut self) {
        self.persona_manager.clear_active_persona();
        self.ui.update_user_display_name("You".to_string());
        self.conversation().set_status("Persona deactivated");
    }

    /// Filter personas based on search term and update picker
    pub fn filter_personas(&mut self) {
        self.picker.filter_personas();
    }

    /// Open a preset picker modal with available presets
    pub fn open_preset_picker(&mut self) {
        self.close_inspect();
        if let Err(message) = self
            .picker
            .open_preset_picker(&self.preset_manager, &self.session)
        {
            self.conversation().set_status(message);
        }
    }

    /// Apply the selected preset from the picker
    pub fn apply_selected_preset(&mut self, set_as_default: bool) -> Option<AppCommand> {
        let mut command = None;
        let preset_id = self
            .picker
            .active()
            .and_then(|picker| picker.state.selected_id())
            .map(|s| s.to_string());

        if let Some(preset_id) = preset_id {
            if preset_id == picker::NEW_ENTRY_ID {
                self.create_entry(PickerMode::Preset);
                return None;
            }
            if preset_id == picker::TURN_OFF_PRESET_ID {
                self.preset_manager.clear_active_preset();
                self.conversation()
                    .set_status("Preset deactivated".to_string());
                self.close_picker();
                return None;
            }

            match self.preset_manager.set_active_preset(&preset_id) {
                Ok(()) => {
                    if set_as_default {
                        let provider = self.session.provider_name.clone();
                        let model = self.session.model.clone();
                        let change = self
                            .preset_manager
                            .set_default_for_provider_model(&provider, &model, &preset_id);
                        let job = BlockingJob::save_config(change, move |app, saved, _| {
                            let status = match saved {
                                Ok(()) => format!(
                                    "Preset activated: {} (saved as default for {}:{})",
                                    preset_id, provider, model
                                ),
                                Err(e) => format!(
                                    "Preset activated: {} (failed to save as default: {})",
                                    preset_id, e
                                ),
                            };
                            app.conversation().set_status(status);
                            None
                        });
                        command = Some(job.into());
                    } else {
                        self.conversation()
                            .set_status(format!("Preset activated: {}", preset_id));
                    }
                }
                Err(e) => {
                    self.conversation()
                        .set_status(format!("Preset error: {}", e));
                }
            }
        }

        self.close_picker();
        command
    }

    /// Filter presets based on search term and update picker
    pub fn filter_presets(&mut self) {
        self.picker.filter_presets();
    }

    /// Get character picker state accessor
    pub fn character_picker_state(&self) -> Option<&CharacterPickerState> {
        self.picker.active().and_then(ActivePicker::character_state)
    }

    /// Get mutable character picker state accessor
    pub fn character_picker_state_mut(&mut self) -> Option<&mut CharacterPickerState> {
        self.picker
            .active_mut()
            .and_then(ActivePicker::character_state_mut)
    }

    /// Get persona picker state accessor
    pub fn persona_picker_state(&self) -> Option<&PersonaPickerState> {
        self.picker.active().and_then(ActivePicker::persona_state)
    }

    /// Get mutable persona picker state accessor
    pub fn persona_picker_state_mut(&mut self) -> Option<&mut PersonaPickerState> {
        self.picker
            .active_mut()
            .and_then(ActivePicker::persona_state_mut)
    }

    /// Get preset picker state accessor
    pub fn preset_picker_state(&self) -> Option<&PresetPickerState> {
        self.picker.active().and_then(ActivePicker::preset_state)
    }

    /// Get mutable preset picker state accessor
    pub fn preset_picker_state_mut(&mut self) -> Option<&mut PresetPickerState> {
        self.picker
            .active_mut()
            .and_then(ActivePicker::preset_state_mut)
    }

    pub fn effort_picker_state(&self) -> Option<&EffortPickerState> {
        self.picker.active().and_then(ActivePicker::effort_state)
    }

    pub fn effort_picker_state_mut(&mut self) -> Option<&mut EffortPickerState> {
        self.picker
            .active_mut()
            .and_then(ActivePicker::effort_state_mut)
    }

    /// Get saved-session picker state accessor
    pub fn saved_session_picker_state(
        &self,
    ) -> Option<&crate::app::picker::SavedSessionPickerState> {
        self.picker
            .active()
            .and_then(ActivePicker::saved_session_state)
    }

    /// Get mutable saved-session picker state accessor
    pub fn saved_session_picker_state_mut(
        &mut self,
    ) -> Option<&mut crate::app::picker::SavedSessionPickerState> {
        self.picker
            .active_mut()
            .and_then(ActivePicker::saved_session_state_mut)
    }

    /// Filter saved sessions based on search term and update picker
    pub fn filter_saved_sessions(&mut self) {
        self.picker.filter_saved_sessions();
    }
}

/// Opens pickers without an event loop.
#[cfg(test)]
impl App {
    pub fn open_theme_picker(&mut self) {
        let job = self.theme_picker_job();
        self.run_job_inline(job, Default::default());
    }

    pub fn open_tools_picker(&mut self) {
        let job = self.tools_picker_job();
        self.run_job_inline(job, Default::default());
    }
}

use super::{picker::PickerController, session::SessionContext, ui_state::UiState};
use crate::api::ModelKind;
use crate::auth::AuthManager;
use crate::core::config::data::Config;
use crate::ui::builtin_themes::{find_builtin_theme, theme_spec_from_custom};
use crate::ui::theme::Theme;

pub struct ThemeController<'a> {
    ui: &'a mut UiState,
    picker: &'a mut PickerController,
}

impl<'a> ThemeController<'a> {
    pub fn new(ui: &'a mut UiState, picker: &'a mut PickerController) -> Self {
        Self { ui, picker }
    }

    fn apply_theme(&mut self, theme: Theme) {
        self.ui.theme = crate::utils::color::quantize_theme_for_current_terminal(theme);
        self.ui.configure_textarea();
    }

    fn resolve_theme(id: &str, config: &Config) -> Result<Theme, String> {
        if let Some(custom) = config.get_custom_theme(id) {
            Ok(Theme::from_spec(&theme_spec_from_custom(custom)))
        } else if let Some(spec) = find_builtin_theme(id) {
            Ok(Theme::from_spec(&spec))
        } else {
            Err(format!("Unknown theme: {}", id))
        }
    }

    pub fn apply_theme_by_id(&mut self, id: &str) -> Result<(), String> {
        let config = Config::load_test_safe().map_err(|err| err.to_string())?;
        let theme = Self::resolve_theme(id, &config)?;
        self.apply_theme(theme);
        self.ui.current_theme_id = Some(id.to_string());

        let theme_id = id.to_string();
        Config::mutate(move |config| {
            config.theme = Some(theme_id);
            Ok(())
        })
        .map_err(|e| e.to_string())?;

        if let Some(session) = self.picker.active_mut() {
            if let Some(state) = session.theme_state_mut() {
                state.before_theme = None;
                state.before_theme_id = None;
            }
        }

        Ok(())
    }

    pub fn apply_theme_by_id_session_only(&mut self, id: &str) -> Result<(), String> {
        let config = Config::load_test_safe().map_err(|err| err.to_string())?;
        let theme = Self::resolve_theme(id, &config)?;
        self.apply_theme(theme);
        self.ui.current_theme_id = Some(id.to_string());

        if let Some(session) = self.picker.active_mut() {
            if let Some(state) = session.theme_state_mut() {
                state.before_theme = None;
                state.before_theme_id = None;
            }
        }

        Ok(())
    }

    pub fn preview_theme_by_id(&mut self, id: &str) {
        if let Ok(config) = Config::load_test_safe() {
            if let Ok(theme) = Self::resolve_theme(id, &config) {
                self.apply_theme(theme);
            }
        }
    }

    pub fn revert_theme_preview(&mut self) {
        let previous_theme = self
            .picker
            .active()
            .and_then(|session| session.theme_state())
            .and_then(|state| state.before_theme.clone());

        if let Some(session) = self.picker.active_mut() {
            if let Some(state) = session.theme_state_mut() {
                state.before_theme = None;
                state.before_theme_id = None;
                state.search_filter.clear();
                state.all_items.clear();
            }
        }

        if let Some(theme) = previous_theme {
            self.ui.theme = theme;
            self.ui.configure_textarea();
        }
    }

    pub fn unset_default_theme(&mut self) -> Result<(), String> {
        Config::mutate(|config| {
            config.theme = None;
            Ok(())
        })
        .map_err(|e| e.to_string())
    }
}

pub struct ProviderController<'a> {
    session: &'a mut SessionContext,
    picker: &'a mut PickerController,
}

impl<'a> ProviderController<'a> {
    pub fn new(session: &'a mut SessionContext, picker: &'a mut PickerController) -> Self {
        Self { session, picker }
    }

    pub fn apply_model_by_id(&mut self, model_id: &str) {
        self.apply_model_selection(model_id, ModelKind::Chat);
    }

    pub fn apply_model_selection(&mut self, model_id: &str, model_kind: ModelKind) {
        self.session.model = model_id.to_string();
        self.session.model_kind = model_kind;
        self.session.mcp_tools_unsupported = false;
        self.session.mcp_tools_enabled = false;
        if let Some(session) = self.picker.active_mut() {
            if let Some(state) = session.model_state_mut() {
                state.before_model = None;
                state.before_model_kind = None;
            }
        }
        if self.picker.in_provider_model_transition {
            self.picker.in_provider_model_transition = false;
            self.picker.provider_model_transition_state = None;
        }
    }

    pub fn apply_model_by_id_persistent(&mut self, model_id: &str) -> Result<(), String> {
        self.apply_model_selection_persistent(model_id, ModelKind::Chat)
    }

    pub fn apply_model_selection_persistent(
        &mut self,
        model_id: &str,
        model_kind: ModelKind,
    ) -> Result<(), String> {
        self.apply_model_selection(model_id, model_kind);
        let provider = self.session.provider_name.clone();
        let model = model_id.to_string();
        Config::mutate(move |config| {
            config.set_default_model(provider.clone(), model);
            config.set_default_model_kind(provider, model_kind);
            Ok(())
        })
        .map_err(|e| e.to_string())
    }

    pub fn apply_provider_by_id(&mut self, provider_id: &str) -> (Result<(), String>, bool) {
        if provider_id.eq_ignore_ascii_case(self.session.provider_name.as_str())
            && !self.picker.in_provider_model_transition
        {
            self.picker.in_provider_model_transition = false;
            self.picker.provider_model_transition_state = None;

            if let Some(session) = self.picker.active_mut() {
                if let Some(state) = session.provider_state_mut() {
                    state.before_provider = None;
                }
            }

            return (Ok(()), false);
        }

        let config = match Config::load() {
            Ok(config) => config,
            Err(err) => return (Err(err.to_string()), false),
        };

        let auth_manager = AuthManager::from_config(config.clone(), true);
        match auth_manager.resolve_provider_session(Some(provider_id), &config) {
            Ok(provider) => {
                let open_model_picker = if let Some(default_model) =
                    config.get_default_model(&provider.provider_id)
                {
                    self.picker.in_provider_model_transition = false;
                    self.picker.provider_model_transition_state = None;
                    self.session.model = default_model.clone();
                    self.session.model_kind = config.get_default_model_kind(&provider.provider_id);
                    false
                } else {
                    self.picker.in_provider_model_transition = true;
                    self.picker.provider_model_transition_state = Some((
                        self.session.active_provider(),
                        self.session.model.clone(),
                        self.session.model_kind,
                    ));

                    true
                };
                self.session.set_active_provider(provider);

                if let Some(session) = self.picker.active_mut() {
                    if let Some(state) = session.provider_state_mut() {
                        state.before_provider = None;
                    }
                }

                (Ok(()), open_model_picker)
            }
            Err(e) => (Err(e.to_string()), false),
        }
    }

    pub fn apply_provider_by_id_persistent(
        &mut self,
        provider_id: &str,
    ) -> (Result<(), String>, bool) {
        let (result, should_open_model_picker) = self.apply_provider_by_id(provider_id);
        if let Err(e) = result {
            return (Err(e), false);
        }

        let provider_value = provider_id.to_string();
        match Config::mutate(move |config| {
            config.default_provider = Some(provider_value);
            Ok(())
        }) {
            Ok(_) => (Ok(()), should_open_model_picker),
            Err(e) => (Err(e.to_string()), false),
        }
    }

    pub fn unset_default_model(&mut self, provider: &str) -> Result<(), String> {
        let provider = provider.to_string();
        Config::mutate(move |config| {
            config.unset_default_model(&provider);
            Ok(())
        })
        .map_err(|e| e.to_string())
    }

    pub fn unset_default_provider(&mut self) -> Result<(), String> {
        Config::mutate(|config| {
            config.default_provider = None;
            Ok(())
        })
        .map_err(|e| e.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::app::picker::{ActivePicker, PickerData, ProviderPickerState};
    use crate::ui::picker::{PickerItem, PickerState};
    use crate::utils::test_utils::create_test_app;

    #[test]
    fn provider_switch_uses_fresh_protocol_and_restores_it_on_cancel() {
        use crate::api::adapters::AdapterKind;
        use crate::core::config::data::CustomProvider;
        use crate::utils::test_utils::with_test_config_env;
        use tokio_util::sync::CancellationToken;

        with_test_config_env(|_| {
            let mut app = create_test_app();
            let mut provider = CustomProvider::new(
                "new-native".into(),
                "Native Gateway".into(),
                "https://native.example/v1".into(),
                Some("anthropic".into()),
            );
            provider.adapter = AdapterKind::AnthropicMessages;
            Config::mutate(|config| {
                config.add_custom_provider(provider);
                Ok(())
            })
            .unwrap();
            crate::auth::set_test_token("new-native", "native-test-key");
            let (result, opens_models) =
                app.provider_controller().apply_provider_by_id("new-native");
            result.unwrap();
            assert!(opens_models);
            assert!(app.config.get_custom_provider("new-native").is_none());
            let params = app.build_stream_params(Vec::new(), CancellationToken::new(), 1);
            assert_eq!(params.base_url, "https://native.example/v1");
            assert_eq!(params.api_key, "native-test-key");
            assert_eq!(
                (params.adapter, params.auth_mode.as_str()),
                (AdapterKind::AnthropicMessages, "anthropic")
            );

            app.picker
                .revert_provider_model_transition(&mut app.session);
            let params = app.build_stream_params(Vec::new(), CancellationToken::new(), 2);
            assert_eq!(params.base_url, "https://api.test.com");
            assert_eq!(params.api_key, "test-key");
            assert_eq!(
                (params.adapter, params.auth_mode.as_str()),
                (AdapterKind::OpenaiChatCompletions, "openai")
            );
        });
    }

    #[test]
    fn apply_theme_session_only_updates_ui() {
        let mut app = create_test_app();
        let previous_background = app.ui.theme.background_color;
        let mut controller = ThemeController::new(&mut app.ui, &mut app.picker);
        controller
            .apply_theme_by_id_session_only("light")
            .expect("theme should apply");

        assert_eq!(app.ui.current_theme_id.as_deref(), Some("light"));
        assert_ne!(app.ui.theme.background_color, previous_background);
    }

    #[test]
    fn preview_theme_preserves_current_theme_id() {
        let mut app = create_test_app();
        app.ui.current_theme_id = Some("dark".to_string());
        let mut controller = ThemeController::new(&mut app.ui, &mut app.picker);

        controller.preview_theme_by_id("light");

        assert_eq!(app.ui.current_theme_id.as_deref(), Some("dark"));
    }

    #[test]
    fn apply_model_clears_transition_state() {
        let mut app = create_test_app();
        app.picker.in_provider_model_transition = true;
        app.picker.provider_model_transition_state = Some((
            crate::core::providers::ProviderSession {
                provider_id: "prev-provider".into(),
                provider_display_name: "Prev".into(),
                api_key: "prev-key".into(),
                base_url: "https://prev.example".into(),
                protocol: Default::default(),
            },
            "prev-model".into(),
            crate::api::ModelKind::Chat,
        ));

        let mut controller = ProviderController::new(&mut app.session, &mut app.picker);
        controller.apply_model_by_id("new-model");

        assert_eq!(app.session.model, "new-model");
        assert!(!app.picker.in_provider_model_transition);
        assert!(app.picker.provider_model_transition_state.is_none());
    }

    #[test]
    fn apply_provider_reuses_existing_session_credentials() {
        let mut app = create_test_app();
        app.picker.provider_model_transition_state = Some((
            crate::core::providers::ProviderSession {
                provider_id: "prev-provider".into(),
                provider_display_name: "Prev".into(),
                api_key: "prev-key".into(),
                base_url: "https://prev.example".into(),
                protocol: Default::default(),
            },
            "prev-model".into(),
            crate::api::ModelKind::Chat,
        ));
        app.picker.in_provider_model_transition = false;

        let items = vec![PickerItem {
            id: "test".into(),
            label: "Test".into(),
            metadata: None,
            inspect_metadata: None,
            sort_key: None,
        }];

        app.picker.active_picker = Some(ActivePicker {
            state: PickerState::new("Pick Provider", items.clone(), 0),
            data: PickerData::Provider(Box::new(ProviderPickerState {
                search_filter: String::new(),
                all_items: items,
                before_provider: Some(("other".into(), "Other".into())),
            })),
        });

        let (result, should_open_model_picker) = {
            let mut controller = ProviderController::new(&mut app.session, &mut app.picker);
            controller.apply_provider_by_id("TEST")
        };

        assert!(result.is_ok());
        assert!(!should_open_model_picker);
        assert_eq!(app.session.provider_name, "test");
        assert_eq!(app.session.api_key, "test-key");
        assert!(app.picker.provider_model_transition_state.is_none());
        assert!(!app.picker.in_provider_model_transition);

        let provider_state = app
            .picker
            .active()
            .and_then(|session| session.provider_state())
            .expect("provider picker state should exist");
        assert!(provider_state.before_provider.is_none());
    }
    #[test]
    fn apply_model_selection_persistent_remembers_image_kind() {
        use crate::utils::test_utils::with_test_config_env;

        with_test_config_env(|root| {
            let mut app = create_test_app();
            {
                let mut controller = ProviderController::new(&mut app.session, &mut app.picker);
                controller
                    .apply_model_selection_persistent("venice-sd35", ModelKind::Image)
                    .expect("persist model");
            }
            assert_eq!(app.session.model, "venice-sd35");
            assert_eq!(app.session.model_kind, ModelKind::Image);
            let cfg =
                Config::load_from_path(&root.join("chabeau/config.toml")).expect("load config");
            assert_eq!(
                cfg.get_default_model("test").map(String::as_str),
                Some("venice-sd35")
            );
            assert_eq!(cfg.get_default_model_kind("test"), ModelKind::Image);
        });
    }

    #[test]
    fn provider_switch_restores_default_image_model_kind() {
        use crate::utils::test_utils::with_test_config_env;

        with_test_config_env(|_| {
            Config::mutate(|config| {
                config.add_custom_provider(crate::core::config::data::CustomProvider::new(
                    "venice-test".into(),
                    "Venice Test".into(),
                    "https://api.venice.ai/api/v1".into(),
                    Some("openai".into()),
                ));
                config.set_default_model("venice-test".into(), "venice-sd35".into());
                config.set_default_model_kind("venice-test".into(), ModelKind::Image);
                Ok(())
            })
            .expect("config");
            crate::auth::set_test_token("venice-test", "test-key");
            let mut app = create_test_app();
            let (result, should_open_model_picker) = {
                let mut controller = ProviderController::new(&mut app.session, &mut app.picker);
                controller.apply_provider_by_id("venice-test")
            };
            assert!(result.is_ok());
            assert!(!should_open_model_picker);
            assert_eq!(app.session.model, "venice-sd35");
            assert_eq!(app.session.model_kind, ModelKind::Image);
            crate::auth::clear_test_tokens();
        });
    }
}

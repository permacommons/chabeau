use super::blocking::save_config;
use super::{picker::PickerController, session::SessionContext, ui_state::UiState};
use super::{App, BlockingJob};
use crate::api::ModelKind;
use crate::auth::AuthManager;
use crate::core::config::data::{Config, CustomTheme};
use crate::core::providers::ProviderSession;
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
        self.ui.theme = crate::ui::theme::quantize_theme_for_current_terminal(theme);
    }

    fn resolve_theme(id: &str, custom_themes: &[CustomTheme]) -> Result<Theme, String> {
        if let Some(custom) = custom_themes
            .iter()
            .find(|theme| theme.id.eq_ignore_ascii_case(id))
        {
            Ok(Theme::from_spec(&theme_spec_from_custom(custom)))
        } else if let Some(spec) = find_builtin_theme(id) {
            Ok(Theme::from_spec(&spec))
        } else {
            Err(format!("Unknown theme: {}", id))
        }
    }

    /// Makes `theme` current, so closing the theme picker no longer reverts it.
    fn set_theme(&mut self, id: String, theme: Theme) {
        self.apply_theme(theme);
        self.ui.current_theme_id = Some(id);

        if let Some(session) = self.picker.active_mut() {
            if let Some(state) = session.theme_state_mut() {
                state.before_theme = None;
                state.before_theme_id = None;
            }
        }
    }

    /// Shows a theme without making it current. Custom themes are only known
    /// while the theme picker is open.
    pub fn preview_theme_by_id(&mut self, id: &str) {
        let custom_themes = self
            .picker
            .active()
            .and_then(|session| session.theme_state())
            .map(|state| state.custom_themes.as_slice())
            .unwrap_or_default();
        if let Ok(theme) = Self::resolve_theme(id, custom_themes) {
            self.apply_theme(theme);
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
        }
    }
}

/// A provider ready to use, as resolved from the config file and the keyring.
pub(super) struct ResolvedProvider {
    session: ProviderSession,
    default_model: Option<(String, ModelKind)>,
}

impl ResolvedProvider {
    pub(super) fn load(provider_id: &str) -> Result<Self, String> {
        let config = Config::load().map_err(|err| err.to_string())?;
        let auth_manager = AuthManager::from_config(config.clone(), true);
        let session = auth_manager
            .resolve_provider_session(Some(provider_id), &config)
            .map_err(|err| err.to_string())?;
        let default_model = config.get_default_model(&session.provider_id).map(|model| {
            (
                model.clone(),
                config.get_default_model_kind(&session.provider_id),
            )
        });
        Ok(Self {
            session,
            default_model,
        })
    }
}

impl App {
    /// Switches to a theme, and makes it the default if `save` is set. If only
    /// saving fails, the theme still applies.
    pub fn theme_job(&self, id: String, save: bool) -> BlockingJob<Result<(), String>> {
        let theme_id = id.clone();
        BlockingJob::new(
            "Loading theme",
            move || {
                let config = Config::load_test_safe().map_err(|err| err.to_string())?;
                let theme = ThemeController::resolve_theme(&theme_id, &config.custom_themes)?;
                let saved = if save {
                    save_config(|config| {
                        config.theme = Some(theme_id);
                        Ok(())
                    })
                } else {
                    Ok(())
                };
                Ok((theme, saved))
            },
            move |app, loaded: Result<_, String>, _| {
                let (theme, saved) = loaded?;
                app.theme_controller().set_theme(id, theme);
                saved
            },
        )
    }

    /// Switches to a provider, and makes it the default if `save` is set. If
    /// only saving fails, the switch still applies. Yields whether the user has
    /// to pick a model next.
    pub fn provider_job(&mut self, id: String, save: bool) -> BlockingJob<Result<bool, String>> {
        let is_current = self.provider_controller().is_current(&id);
        BlockingJob::new(
            "Loading provider",
            move || {
                let resolved = if is_current {
                    None
                } else {
                    Some(ResolvedProvider::load(&id)?)
                };
                let saved = if save {
                    save_config(|config| {
                        config.default_provider = Some(id);
                        Ok(())
                    })
                } else {
                    Ok(())
                };
                Ok((resolved, saved))
            },
            |app, loaded: Result<_, String>, _| {
                let (resolved, saved) = loaded?;
                let needs_model = app.provider_controller().apply_provider(resolved);
                saved.map(|()| needs_model)
            },
        )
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

    /// Whether switching to `provider_id` would change nothing.
    fn is_current(&self, provider_id: &str) -> bool {
        provider_id.eq_ignore_ascii_case(self.session.provider_name.as_str())
            && !self.picker.in_provider_model_transition
    }

    /// Takes over changed settings of the provider in use. The model stays.
    pub(super) fn refresh_provider(&mut self, resolved: ResolvedProvider) {
        if self.is_current(&resolved.session.provider_id) {
            self.session.set_active_provider(resolved.session);
        }
    }

    /// Applies a provider, or confirms the current one if `resolved` is `None`.
    /// Returns whether the user has to pick a model next.
    fn apply_provider(&mut self, resolved: Option<ResolvedProvider>) -> bool {
        let mut needs_model = false;
        self.picker.in_provider_model_transition = false;
        if let Some(ResolvedProvider {
            session,
            default_model,
        }) = resolved
        {
            if let Some((model, kind)) = default_model {
                self.picker.provider_model_transition_state = None;
                self.session.model = model;
                self.session.model_kind = kind;
            } else {
                needs_model = true;
                self.picker.in_provider_model_transition = true;
                self.picker.provider_model_transition_state = Some((
                    self.session.active_provider(),
                    self.session.model.clone(),
                    self.session.model_kind,
                ));
            }
            self.session.set_active_provider(session);
        } else {
            self.picker.provider_model_transition_state = None;
        }

        if let Some(session) = self.picker.active_mut() {
            if let Some(state) = session.provider_state_mut() {
                state.before_provider = None;
            }
        }
        needs_model
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::AppActionContext;

    fn switch_provider(app: &mut App, id: &str) -> Result<bool, String> {
        app.provider_job(id.into(), false).run()(app, AppActionContext::default())
    }

    use crate::app::picker::{ActivePicker, PickerData, ProviderPickerState};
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
            assert_eq!(switch_provider(&mut app, "new-native"), Ok(true));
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
        app.theme_job("light".into(), false).run()(&mut app, AppActionContext::default())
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
        controller.apply_model_selection("new-model", ModelKind::Chat);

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
            state: PickerState::new("Providers", items.clone(), 0),
            data: PickerData::Provider(Box::new(ProviderPickerState {
                search_filter: String::new(),
                all_items: items,
                before_provider: Some(("other".into(), "Other".into())),
            })),
        });

        assert_eq!(switch_provider(&mut app, "TEST"), Ok(false));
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
            assert_eq!(switch_provider(&mut app, "venice-test"), Ok(false));
            assert_eq!(app.session.model, "venice-sd35");
            assert_eq!(app.session.model_kind, ModelKind::Image);
            crate::auth::clear_test_tokens();
        });
    }
}

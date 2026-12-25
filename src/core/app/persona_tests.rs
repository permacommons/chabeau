// Integration tests for persona workflows
// These tests verify end-to-end functionality across multiple modules

#[cfg(test)]
mod integration_tests {
    use crate::commands::{process_input, CommandResult};
    use crate::core::config::data::{Config, Persona};
    use crate::core::persona::PersonaManager;
    use crate::utils::test_utils::create_test_app;
    use std::fs;
    use tempfile::TempDir;

    /// Helper to create test personas for integration tests
    fn create_test_personas() -> Vec<Persona> {
        vec![
            Persona {
                id: "alice-dev".to_string(),
                display_name: "Alice".to_string(),
                bio: Some("You are talking to Alice, a senior software developer with 10 years of experience in {{char}} development.".to_string()),
            },
            Persona {
                id: "bob-student".to_string(),
                display_name: "Bob".to_string(),
                bio: Some("You are talking to {{user}}, a computer science student learning about AI.".to_string()),
            },
            Persona {
                id: "charlie-no-bio".to_string(),
                display_name: "Charlie".to_string(),
                bio: None,
            },
        ]
    }

    /// Helper to create a test config with personas
    fn create_test_config_with_personas() -> Config {
        Config {
            personas: create_test_personas(),
            ..Default::default()
        }
    }

    #[test]
    fn test_cli_persona_command_updates_ui_and_status() {
        // Test that the persona command wiring updates UI state and status messages

        let mut app = create_test_app();

        // Add test personas to the app's persona manager
        let config = create_test_config_with_personas();
        app.persona_manager =
            PersonaManager::load_personas(&config).expect("Failed to load personas");

        // Initial UI state should reflect no active persona
        assert_eq!(app.ui.user_display_name, "You");
        assert!(app.ui.status.is_none());

        // Activate persona via CLI-style command
        let result = process_input(&mut app, "/persona alice-dev");
        assert!(matches!(result, CommandResult::Continue));

        // Verify UI and persona manager are updated together
        assert_eq!(app.ui.user_display_name, "Alice");
        assert_eq!(app.ui.status.as_deref(), Some("Persona activated: Alice"));
        assert_eq!(
            app.persona_manager
                .get_active_persona()
                .expect("Persona should be active")
                .id,
            "alice-dev"
        );

        // Switching replaces the active persona
        let result = process_input(&mut app, "/persona bob-student");
        assert!(matches!(result, CommandResult::Continue));
        assert_eq!(app.ui.user_display_name, "Bob");
        process_input(&mut app, "/persona alice-dev");

        // Invalid persona should keep existing state but surface an error status
        let result = process_input(&mut app, "/persona nonexistent-persona");
        assert!(matches!(result, CommandResult::Continue));

        assert_eq!(app.ui.user_display_name, "Alice");
        assert_eq!(
            app.persona_manager
                .get_active_persona()
                .expect("Persona should remain active")
                .id,
            "alice-dev"
        );
        assert!(app
            .ui
            .status
            .as_deref()
            .unwrap_or_default()
            .starts_with("Persona error: Persona 'nonexistent-persona' not found"));
    }

    #[test]
    fn test_persona_picker_turn_off_updates_ui_state() {
        // Test persona deactivation through the picker flow and ensure UI is updated

        let mut app = create_test_app();

        // Set up personas and activate one so the "turn off" option is present
        let config = create_test_config_with_personas();
        app.persona_manager =
            PersonaManager::load_personas(&config).expect("Failed to load personas");
        app.persona_manager
            .set_active_persona("alice-dev")
            .expect("Failed to activate persona");

        // Mirror the active persona in the UI like the command handler does
        let active_display_name = app.persona_manager.get_display_name();
        app.ui.update_user_display_name(active_display_name.clone());
        assert_eq!(app.ui.user_display_name, "Alice");

        // Opening the picker should include the "turn off persona" entry
        app.open_persona_picker();

        {
            let picker_state = app.picker_state().expect("Persona picker should be opened");
            assert!(
                picker_state
                    .items
                    .iter()
                    .any(|item| item.id == "[turn_off_persona]"),
                "Turn off persona entry should be present in picker"
            );
        }

        {
            let picker_state = app
                .picker_state_mut()
                .expect("Persona picker state should be mutable");
            let turn_off_index = picker_state
                .items
                .iter()
                .position(|item| item.id == "[turn_off_persona]")
                .expect("Turn off persona entry missing");
            picker_state.selected = turn_off_index;
        }

        // Apply the currently selected option to deactivate the persona
        app.apply_selected_persona(false);

        assert!(app.persona_manager.get_active_persona().is_none());
        assert_eq!(app.ui.user_display_name, "You");
        assert_eq!(app.ui.status.as_deref(), Some("Persona deactivated"));
        assert!(app.picker_state().is_none());
    }

    #[test]
    fn test_persona_config_persistence() {
        // Test persona configuration persistence across save/load

        let temp_dir = TempDir::new().unwrap();
        let config_path = temp_dir.path().join("test_personas.toml");

        // Create config with personas and defaults
        let mut config = create_test_config_with_personas();
        config.set_default_persona(
            "openai".to_string(),
            "gpt-4".to_string(),
            "alice-dev".to_string(),
        );
        config.set_default_persona(
            "anthropic".to_string(),
            "claude-3-opus".to_string(),
            "bob-student".to_string(),
        );

        // Save config
        let toml_str = toml::to_string(&config).unwrap();
        fs::write(&config_path, toml_str).unwrap();

        // Load config
        let loaded_toml = fs::read_to_string(&config_path).unwrap();
        let loaded_config: Config = toml::from_str(&loaded_toml).unwrap();

        // Verify personas are preserved
        assert_eq!(loaded_config.personas.len(), 3);
        assert!(loaded_config.personas.iter().any(|p| p.id == "alice-dev"));
        assert!(loaded_config.personas.iter().any(|p| p.id == "bob-student"));
        assert!(loaded_config
            .personas
            .iter()
            .any(|p| p.id == "charlie-no-bio"));

        // Verify defaults are preserved
        let persona_manager =
            PersonaManager::load_personas(&loaded_config).expect("Failed to load personas");
        assert_eq!(
            persona_manager
                .get_default_for_provider_model("openai", "gpt-4")
                .unwrap(),
            "alice-dev"
        );
        assert_eq!(
            persona_manager
                .get_default_for_provider_model("anthropic", "claude-3-opus")
                .unwrap(),
            "bob-student"
        );
    }

    #[test]
    fn test_ui_display_name_integration() {
        use crate::core::app::ui_state::UiState;
        use crate::ui::theme::Theme;

        let config = create_test_config_with_personas();
        let mut manager = PersonaManager::load_personas(&config).expect("Failed to load personas");
        let mut ui = UiState::new_basic(Theme::dark_default(), true, true, None);

        // Initially should show "You"
        assert_eq!(ui.user_display_name, "You");

        // Activate a persona and update UI
        manager
            .set_active_persona("alice-dev")
            .expect("Failed to activate persona");
        let display_name = manager.get_display_name();
        ui.update_user_display_name(display_name);

        // Should now show persona name
        assert_eq!(ui.user_display_name, "Alice");

        // Deactivate persona and update UI
        manager.clear_active_persona();
        let display_name = manager.get_display_name();
        ui.update_user_display_name(display_name);

        // Should be back to "You"
        assert_eq!(ui.user_display_name, "You");
    }

    #[test]
    fn test_message_rendering_with_persona_display_name() {
        use crate::core::message::{Message, TranscriptRole};
        use crate::ui::markdown::{render_message_with_config, MessageRenderConfig};
        use crate::ui::theme::Theme;

        let theme = Theme::dark_default();
        let message = Message::new(TranscriptRole::User, "Hello world");

        // Test with default "You:"
        let config_default = MessageRenderConfig::markdown(false, false);
        let rendered_default = render_message_with_config(&message, &theme, config_default);
        let first_line_default = rendered_default.lines.first().unwrap().to_string();
        assert!(first_line_default.starts_with("You: "));

        // Test with persona display name
        let config_persona = MessageRenderConfig::markdown(false, false)
            .with_user_display_name(Some("Alice".to_string()));
        let rendered_persona = render_message_with_config(&message, &theme, config_persona);
        let first_line_persona = rendered_persona.lines.first().unwrap().to_string();
        assert!(first_line_persona.starts_with("Alice: "));
    }
}

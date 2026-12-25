// Integration tests for character card workflows
// These tests verify end-to-end functionality across multiple modules

#[cfg(test)]
mod integration_tests {
    use crate::api::Role;
    use crate::app::conversation::ConversationController;
    use crate::app::session::load_character_for_session;
    use crate::character::card::{CharacterCard, CharacterData};
    use crate::character::import::{import_card, ImportError};
    use crate::character::test_helpers::helpers::{create_temp_cards_dir, create_test_character};
    use crate::core::config::data::Config;
    use crate::utils::test_utils::{create_test_app, TestEnvVarGuard};
    use std::fs;

    #[test]
    fn test_import_set_default_start_session_workflow() {
        // This test simulates: import card → set as default → start session → verify auto-loaded

        let (temp_dir, cards_dir) = create_temp_cards_dir();

        // Step 1: Import a card
        let character = create_test_character("DefaultChar", "Hello by default!");
        let card_json = serde_json::to_string(&character).unwrap();
        let card_path = cards_dir.join("defaultchar.json");
        fs::write(&card_path, card_json).unwrap();

        // Step 2: Set as default in config
        let mut config = Config::default();
        config.set_default_character(
            "openai".to_string(),
            "gpt-4".to_string(),
            "defaultchar".to_string(),
        );

        // Verify default is set
        assert_eq!(
            config.get_default_character("openai", "gpt-4"),
            Some(&"defaultchar".to_string())
        );

        // Step 3: Start session without CLI flag (should load default)
        let mut env_guard = TestEnvVarGuard::new();
        env_guard.set_var("CHABEAU_CONFIG_DIR", temp_dir.path().as_os_str());
        let mut service = crate::character::CharacterService::new();
        let result = load_character_for_session(None, "openai", "gpt-4", &config, &mut service);

        let outcome = result.expect("default load result");
        assert!(outcome.errors.is_empty());
        assert_eq!(outcome.character.unwrap().data.name, "DefaultChar");
    }

    #[test]
    fn test_character_switching_during_session() {
        // This test simulates: start with character A → switch to character B → verify state

        let mut app = create_test_app();

        // Start with character A
        let char_a = create_test_character("CharA", "Hello from A!");
        app.session.set_character(char_a.clone());

        assert_eq!(app.session.get_character().unwrap().data.name, "CharA");
        assert!(!app.session.character_greeting_shown);

        // Show greeting for character A
        {
            let mut conversation = ConversationController::new(
                &mut app.session,
                &mut app.ui,
                &app.persona_manager,
                &app.preset_manager,
            );
            conversation.show_character_greeting_if_needed();
        }

        assert_eq!(app.ui.messages.len(), 1);
        assert_eq!(app.ui.messages.front().unwrap().content, "Hello from A!");
        assert!(app.session.character_greeting_shown);

        // Switch to character B
        let char_b = create_test_character("CharB", "Hello from B!");
        app.session.set_character(char_b.clone());

        // Greeting flag should be reset for new character
        assert_eq!(app.session.get_character().unwrap().data.name, "CharB");
        assert!(!app.session.character_greeting_shown);

        // Show greeting for character B
        {
            let mut conversation = ConversationController::new(
                &mut app.session,
                &mut app.ui,
                &app.persona_manager,
                &app.preset_manager,
            );
            conversation.show_character_greeting_if_needed();
        }

        // Should have both greetings now
        assert_eq!(app.ui.messages.len(), 2);
        assert_eq!(app.ui.messages.back().unwrap().content, "Hello from B!");
        assert!(app.session.character_greeting_shown);
    }

    #[test]
    fn test_error_case_missing_card_file() {
        // Test loading a non-existent card file

        let config = Config::default();
        let mut service = crate::character::CharacterService::new();
        let result = load_character_for_session(
            Some("/nonexistent/path/to/card.json"),
            "openai",
            "gpt-4",
            &config,
            &mut service,
        );

        assert!(result.is_err());
        let err = result.unwrap_err();
        let err_str = err.to_string();
        // The error message should indicate the file wasn't found
        assert!(
            err_str.contains("File not found")
                || err_str.contains("No such file")
                || err_str.contains("not found")
                || err_str.contains("Failed to load"),
            "Unexpected error message: {}",
            err_str
        );
    }

    #[test]
    fn test_full_conversation_flow_with_character() {
        // Test a complete conversation flow with character active

        let mut app = create_test_app();

        // Set up character
        let character = create_test_character("ConvoBot", "Hello! How can I help?");
        app.session.set_character(character);

        // Show greeting
        {
            let mut conversation = ConversationController::new(
                &mut app.session,
                &mut app.ui,
                &app.persona_manager,
                &app.preset_manager,
            );
            conversation.show_character_greeting_if_needed();
        }

        assert_eq!(app.ui.messages.len(), 1);
        assert_eq!(
            app.ui.messages.front().unwrap().content,
            "Hello! How can I help?"
        );

        // User sends first message
        let api_messages = {
            let mut conversation = ConversationController::new(
                &mut app.session,
                &mut app.ui,
                &app.persona_manager,
                &app.preset_manager,
            );
            conversation.add_user_message("What's the weather?".to_string())
        };

        // Verify API messages include character system prompt, greeting, and user message
        assert!(api_messages.len() >= 3);
        assert_eq!(api_messages[0].role, Role::System);
        assert!(api_messages[0].content.contains("You are ConvoBot"));
        assert_eq!(api_messages[1].role, Role::Assistant);
        assert_eq!(api_messages[1].content, "Hello! How can I help?");
        assert_eq!(api_messages[2].role, Role::User);
        assert_eq!(api_messages[2].content, "What's the weather?");

        // Last message should be post-history instructions
        assert_eq!(api_messages.last().unwrap().role, Role::System);
        assert_eq!(api_messages.last().unwrap().content, "Always be polite.");
    }

    #[test]
    fn test_character_precedence_cli_over_default() {
        // Test that CLI-specified character takes precedence over default

        let (_temp_dir, cards_dir) = create_temp_cards_dir();

        // Create two cards
        let default_char = create_test_character("DefaultChar", "I'm the default");
        let cli_char = create_test_character("CLIChar", "I'm from CLI");

        let default_json = serde_json::to_string(&default_char).unwrap();
        let cli_json = serde_json::to_string(&cli_char).unwrap();

        let default_path = cards_dir.join("default.json");
        let cli_path = cards_dir.join("cli.json");

        fs::write(&default_path, default_json).unwrap();
        fs::write(&cli_path, cli_json).unwrap();

        // Set up config with default
        let mut config = Config::default();
        config.set_default_character(
            "openai".to_string(),
            "gpt-4".to_string(),
            "default".to_string(),
        );

        // Load with CLI override
        let mut service = crate::character::CharacterService::new();
        let result = load_character_for_session(
            Some(cli_path.to_str().unwrap()),
            "openai",
            "gpt-4",
            &config,
            &mut service,
        );

        assert!(result.is_ok());
        let outcome = result.unwrap();
        assert!(outcome.errors.is_empty());

        // Should load CLI character, not default
        assert_eq!(outcome.character.unwrap().data.name, "CLIChar");
    }

    #[test]
    fn test_character_with_empty_optional_fields() {
        // Test that characters with empty optional fields work correctly

        let mut app = create_test_app();

        let minimal_char = CharacterCard {
            spec: "chara_card_v2".to_string(),
            spec_version: "2.0".to_string(),
            data: CharacterData {
                name: "MinimalChar".to_string(),
                description: "Minimal".to_string(),
                personality: "Simple".to_string(),
                scenario: "Test".to_string(),
                first_mes: "Hi".to_string(),
                mes_example: "".to_string(),
                creator_notes: None,
                system_prompt: None,
                post_history_instructions: None,
                alternate_greetings: None,
                tags: None,
                creator: None,
                character_version: None,
            },
        };

        app.session.set_character(minimal_char);

        // Should work without errors
        let api_messages = {
            let mut conversation = ConversationController::new(
                &mut app.session,
                &mut app.ui,
                &app.persona_manager,
                &app.preset_manager,
            );
            conversation.add_user_message("Test".to_string())
        };

        // Should have system prompt and user message (no post-history)
        assert_eq!(api_messages.len(), 2);
        assert_eq!(api_messages[0].role, Role::System);
        assert_eq!(api_messages[1].role, Role::User);
    }

    #[test]
    fn test_import_overwrite_protection() {
        // Test that import prevents overwriting without force flag

        let (temp_dir, cards_dir) = create_temp_cards_dir();

        // Create initial card
        let char1 = create_test_character("OverwriteTest", "Version 1");
        let card1_json = serde_json::to_string(&char1).unwrap();
        let card_path = cards_dir.join("overwrite.json");
        fs::write(&card_path, card1_json).unwrap();

        // Try to import a different card with same filename
        let char2 = create_test_character("OverwriteTest", "Version 2");
        let temp_card_path = temp_dir.path().join("overwrite.json");
        fs::write(&temp_card_path, serde_json::to_string(&char2).unwrap()).unwrap();

        let result = {
            let mut env_guard = TestEnvVarGuard::new();
            env_guard.set_var("CHABEAU_CONFIG_DIR", temp_dir.path().as_os_str());

            // Import without force should fail and keep existing file intact
            let result = import_card(&temp_card_path, false);
            drop(env_guard);
            result
        };
        assert!(matches!(result, Err(ImportError::AlreadyExists(_))));

        // Verify original content is preserved
        let content = fs::read_to_string(&card_path).unwrap();
        assert!(content.contains("Version 1"));
    }
}

use super::*;
use crate::app::actions::dump_job;
use crate::character::card::{CharacterCard, CharacterData};
use crate::core::config::data::{Config, McpServerConfig, Persona};
use crate::core::export::ExportError;
use crate::core::message::{Message, TranscriptRole};
use crate::core::persona::PersonaManager;
use crate::utils::test_utils::{
    create_test_app, create_test_message, create_test_message_with_role, push_tool_call,
    test_png_attachment, with_test_config_env,
};
use rust_mcp_schema::{
    Implementation, InitializeResult, ListPromptsResult, ListResourceTemplatesResult,
    ListResourcesResult, ListToolsResult, PromptArgument, ServerCapabilities, Tool,
    ToolInputSchema,
};
use std::collections::HashMap;
use std::fs;
use std::fs::File;
use std::io::Read;
use std::path::Path;
use tempfile::tempdir;
use toml::Value;

mod test_helpers {
    use super::*;

    pub(super) fn read_config(path: &Path) -> Value {
        let contents = std::fs::read_to_string(path).unwrap();
        toml::from_str(&contents).unwrap()
    }
}

use test_helpers::read_config;

/// Processes a command along with the blocking jobs it leads to.
fn process_input(app: &mut App, input: &str) -> CommandResult {
    let result = super::process_input(app, input);
    run_jobs(app, result)
}

fn run_jobs(app: &mut App, mut result: CommandResult) -> CommandResult {
    while let CommandResult::Blocking(job) = result {
        result = job.run()(app, Default::default());
    }
    result
}

fn do_load_session(app: &mut App, id: &str) -> Result<(), String> {
    load_session_job(app, id).run()(app, Default::default())
}

fn dump_conversation(app: &mut App, filename: &str, overwrite: bool) -> Result<(), ExportError> {
    let job = dump_job(app, filename.to_string(), overwrite).expect("conversation to dump");
    job.run()(app, Default::default())
}

#[test]
fn clear_command_resets_transcript_state() {
    let mut app = create_test_app();
    app.ui
        .messages
        .push_back(create_test_message("user", "Hello"));
    app.ui
        .messages
        .push_back(create_test_message("assistant", "Hi there!"));
    app.ui.current_response = "partial".to_string();
    app.session.retrying_message_index = Some(1);
    app.session.is_refining = true;
    app.session.original_refining_content = Some("original".to_string());
    app.session.last_refine_prompt = Some("prompt".to_string());
    app.session.has_received_assistant_message = true;
    app.session.character_greeting_shown = true;

    app.get_prewrapped_lines_cached(80);
    assert!(app.ui.prewrap_cache.is_some());

    let result = process_input(&mut app, "/clear");
    assert!(matches!(result, CommandResult::Continue));
    assert!(app.ui.messages.is_empty());
    assert!(app.ui.current_response.is_empty());
    assert_eq!(app.ui.status.as_deref(), Some("Transcript cleared"));
    assert!(app.ui.prewrap_cache.is_none());
    assert!(app.session.retrying_message_index.is_none());
    assert!(!app.session.is_refining);
    assert!(app.session.original_refining_content.is_none());
    assert!(app.session.last_refine_prompt.is_none());
    assert!(!app.session.has_received_assistant_message);
    assert!(!app.session.character_greeting_shown);
}

#[test]
fn clear_command_shows_character_greeting_when_available() {
    let mut app = create_test_app();
    let greeting_text = "Greetings from TestBot!".to_string();
    let character = CharacterCard {
        spec: "chara_card_v2".to_string(),
        spec_version: "2.0".to_string(),
        data: CharacterData {
            name: "TestBot".to_string(),
            description: String::new(),
            personality: String::new(),
            scenario: String::new(),
            first_mes: greeting_text.clone(),
            mes_example: String::new(),
            creator_notes: None,
            system_prompt: None,
            post_history_instructions: None,
            alternate_greetings: None,
            tags: None,
            creator: None,
            character_version: None,
        },
    };

    app.session.set_character(character);
    app.session.character_greeting_shown = true;
    app.session.has_received_assistant_message = true;
    app.ui.messages.push_back(create_test_message_with_role(
        TranscriptRole::Assistant,
        &greeting_text,
    ));
    app.ui
        .messages
        .push_back(create_test_message("user", "Hi!"));

    let result = process_input(&mut app, "/clear");
    assert!(matches!(result, CommandResult::Continue));
    assert_eq!(app.ui.status.as_deref(), Some("Transcript cleared"));
    assert_eq!(app.ui.messages.len(), 1);
    let greeting = app.ui.messages.front().unwrap();
    assert_eq!(greeting.role, TranscriptRole::Assistant);
    assert_eq!(greeting.content, greeting_text);
    assert!(app.session.character_greeting_shown);
    assert!(!app.session.has_received_assistant_message);
}

#[test]
fn registry_lists_commands() {
    let commands = super::all_commands();
    assert!(commands.iter().any(|cmd| cmd.name == "help"));
    assert!(commands.iter().any(|cmd| cmd.name == "markdown"));
    assert!(super::registry::find_command("help").is_some());
}

#[test]
fn help_command_includes_registry_metadata() {
    let mut app = create_test_app();
    let result = process_input(&mut app, "/help");
    assert!(matches!(result, CommandResult::ContinueWithTranscriptFocus));
    let last_message = app.ui.messages.back().expect("help message");
    assert!(last_message
        .content
        .contains("- `/help` — Show available commands"));
}

#[test]
fn commands_dispatch_case_insensitively() {
    with_test_config_env(|_| {
        let mut app = create_test_app();
        app.ui.markdown_enabled = false;
        let result = process_input(&mut app, "/MarkDown On");
        assert!(matches!(result, CommandResult::Continue));
        assert!(app.ui.markdown_enabled);
    });
}

#[test]
fn dispatch_provides_multi_word_arguments() {
    use super::registry::DispatchOutcome;

    let registry = super::registry::registry();
    match registry.dispatch("/character Jean Luc Picard") {
        DispatchOutcome::Invocation(invocation) => {
            assert_eq!(invocation.command.name, "character");
            assert_eq!(invocation.args_text(), "Jean Luc Picard");
            let args: Vec<_> = invocation.args_iter().collect();
            assert_eq!(args, vec!["Jean", "Luc", "Picard"]);
            assert_eq!(invocation.arg(1), Some("Luc"));
        }
        other => panic!("unexpected dispatch outcome: {:?}", other),
    }
}

#[test]
fn dispatch_reports_unknown_commands() {
    use super::registry::DispatchOutcome;

    let registry = super::registry::registry();
    assert!(matches!(
        registry.dispatch("/does-not-exist"),
        DispatchOutcome::UnknownCommand
    ));
}

#[test]
fn markdown_command_rejects_invalid_argument() {
    with_test_config_env(|_| {
        let mut app = create_test_app();
        let result = process_input(&mut app, "/markdown banana");
        assert!(matches!(result, CommandResult::Continue));
        assert_eq!(
            app.ui.status.as_deref(),
            Some("Usage: /markdown [on|off|toggle]")
        );
    });
}

#[test]
fn test_dump_conversation() {
    // Create a mock app with some messages
    let mut app = create_test_app();

    // Add messages
    app.ui
        .messages
        .push_back(create_test_message("user", "Hello"));
    app.ui
        .messages
        .push_back(create_test_message("assistant", "Hi there!"));
    app.ui.messages.push_back(create_test_message_with_role(
        crate::core::message::TranscriptRole::AppInfo,
        "App message",
    ));

    // Create a temporary directory for testing
    let temp_dir = tempdir().unwrap();
    let dump_file_path = temp_dir.path().join("test_dump.txt");

    // Test the dump_conversation function
    assert!(dump_conversation(&mut app, dump_file_path.to_str().unwrap(), false).is_ok());

    // Read the dumped file and verify its contents
    let mut file = File::open(&dump_file_path).unwrap();
    let mut contents = String::new();
    file.read_to_string(&mut contents).unwrap();

    // Check that the contents match what we expect
    assert!(contents.contains("You: Hello"));
    assert!(contents.contains("Hi there!"));
    // App messages should be excluded from dumps
    assert!(!contents.contains("App message"));

    // Clean up
    drop(file);
    fs::remove_file(&dump_file_path).unwrap();
}

#[test]
fn dump_conversation_uses_persona_display_name() {
    let mut app = create_test_app();

    let config = Config {
        personas: vec![Persona {
            id: "captain".to_string(),
            display_name: "Captain".to_string(),
            bio: None,
        }],
        ..Default::default()
    };

    app.persona_manager = PersonaManager::load_personas(&config).unwrap();
    app.persona_manager
        .set_active_persona("captain")
        .expect("Failed to activate persona");

    app.ui
        .messages
        .push_back(create_test_message("user", "Hello"));

    let temp_dir = tempdir().unwrap();
    let dump_file_path = temp_dir.path().join("persona_dump.txt");
    dump_conversation(&mut app, dump_file_path.to_str().unwrap(), true)
        .expect("failed to dump conversation");

    let contents = fs::read_to_string(&dump_file_path).expect("failed to read dump file");
    assert!(
        contents.contains("Captain: Hello"),
        "Dump should include persona display name, contents: {contents}"
    );
}

#[test]
fn markdown_command_updates_state_and_persists() {
    with_test_config_env(|config_root| {
        let config_path = config_root.join("chabeau").join("config.toml");
        let mut app = create_test_app();
        app.ui.markdown_enabled = true;

        let result = process_input(&mut app, "/markdown off");
        assert!(matches!(result, CommandResult::Continue));
        assert!(!app.ui.markdown_enabled);
        assert_eq!(app.ui.status.as_deref(), Some("Markdown disabled"));

        assert!(config_path.exists());
        let config = read_config(&config_path);
        assert_eq!(config["markdown"].as_bool(), Some(false));

        let result = process_input(&mut app, "/markdown toggle");
        assert!(matches!(result, CommandResult::Continue));
        assert!(app.ui.markdown_enabled);
        assert_eq!(app.ui.status.as_deref(), Some("Markdown enabled"));

        let config = read_config(&config_path);
        assert_eq!(config["markdown"].as_bool(), Some(true));
    });
}

#[test]
fn syntax_command_updates_state_and_persists() {
    with_test_config_env(|config_root| {
        let config_path = config_root.join("chabeau").join("config.toml");
        let mut app = create_test_app();
        app.ui.syntax_enabled = true;

        let result = process_input(&mut app, "/syntax off");
        assert!(matches!(result, CommandResult::Continue));
        assert!(!app.ui.syntax_enabled);
        assert_eq!(app.ui.status.as_deref(), Some("Syntax off"));

        assert!(config_path.exists());
        let config = read_config(&config_path);
        assert_eq!(config["syntax"].as_bool(), Some(false));

        let result = process_input(&mut app, "/syntax toggle");
        assert!(matches!(result, CommandResult::Continue));
        assert!(app.ui.syntax_enabled);
        assert_eq!(app.ui.status.as_deref(), Some("Syntax on"));

        let config = read_config(&config_path);
        assert_eq!(config["syntax"].as_bool(), Some(true));
    });
}

#[test]
fn test_dump_conversation_file_exists() {
    // Create a mock app with some messages
    let mut app = create_test_app();

    // Add messages
    app.ui
        .messages
        .push_back(create_test_message("user", "Hello"));
    app.ui
        .messages
        .push_back(create_test_message("assistant", "Hi there!"));

    // Create a temporary directory for testing
    let temp_dir = tempdir().unwrap();
    let dump_file_path = temp_dir.path().join("test_dump.txt");
    let dump_filename = dump_file_path.to_str().unwrap();

    // Create a file that already exists
    fs::write(&dump_file_path, "existing content").unwrap();

    // Test the dump_conversation function with existing file
    // This should fail because the file already exists
    let result = dump_conversation(&mut app, dump_filename, false);
    assert!(result.is_err());
    assert!(result.unwrap_err().to_string().contains("already exists"));

    // Check that the existing file content is still there
    let contents = fs::read_to_string(&dump_file_path).unwrap();
    assert_eq!(contents, "existing content");

    // Clean up
    fs::remove_file(&dump_file_path).unwrap();
}

#[test]
fn test_process_input_dump_with_filename() {
    let mut app = create_test_app();

    // Add a message to test dumping
    app.ui
        .messages
        .push_back(create_test_message("user", "Test message"));

    // Create a temporary directory for testing
    let temp_dir = tempdir().unwrap();
    let dump_file_path = temp_dir.path().join("custom_dump.txt");
    let dump_filename = dump_file_path.to_str().unwrap();

    // Process the /dump command
    let result = process_input(&mut app, &format!("/dump {}", dump_filename));

    // Should continue (not process as message)
    assert!(matches!(result, CommandResult::Continue));

    // Should set a status about the dump
    assert!(app.ui.status.is_some());
    assert!(app.ui.status.as_ref().unwrap().starts_with("Dumped: "));

    // Clean up
    fs::remove_file(dump_filename).ok();
}

#[test]
fn copy_takes_the_latest_reply_with_text() {
    let mut app = create_test_app();
    process_input(&mut app, "/copy");
    assert_eq!(app.ui.status.as_deref(), Some("No reply to copy"));

    let reply = |text: &str| Message::new(TranscriptRole::Assistant, text);
    app.ui.messages.extend([reply("text"), reply("")]);
    process_input(&mut app, "/copy");
    assert_eq!(app.ui.status.as_deref(), Some("Copied reply"));
}

#[test]
fn test_process_input_dump_empty_conversation() {
    let mut app = create_test_app();

    // Create a temporary directory for testing
    let temp_dir = tempdir().unwrap();
    let dump_file_path = temp_dir.path().join("empty_dump.txt");
    let dump_filename = dump_file_path.to_str().unwrap();

    // Process the /dump command with an empty conversation
    let result = process_input(&mut app, &format!("/dump {}", dump_filename));

    // Should continue (not process as message)
    assert!(matches!(result, CommandResult::Continue));

    // Should set a status with an error
    assert!(app.ui.status.is_some());
    assert!(app.ui.status.as_ref().unwrap().starts_with("Dump error:"));
}

#[test]
fn theme_command_opens_picker() {
    let mut app = create_test_app();
    let res = process_input(&mut app, "/theme");
    assert!(matches!(res, CommandResult::OpenThemePicker));
    assert!(app.active_picker().is_none());
}

#[test]
fn model_command_returns_open_picker_result() {
    let mut app = create_test_app();
    let res = process_input(&mut app, "/model");
    assert!(matches!(res, CommandResult::OpenModelPicker));
}

#[test]
fn model_command_with_id_sets_model() {
    let mut app = create_test_app();
    let original_model = app.session.model.clone();
    let res = process_input(&mut app, "/model gpt-4");
    assert!(matches!(res, CommandResult::Continue));
    assert_eq!(app.session.model, "gpt-4");
    assert_ne!(app.session.model, original_model);
    assert_eq!(app.session.model_kind, crate::api::ModelKind::Chat);
}

#[test]
fn model_command_with_known_image_model_enters_image_mode() {
    let mut app = create_test_app();
    app.session.provider_protocol.image_protocol =
        Some(crate::core::image_generation::ImageGenerationProtocol::Venice);
    app.picker.known_model_provider = Some("test".to_string());
    app.picker
        .known_model_kinds
        .insert("venice-sd35".to_string(), crate::api::ModelKind::Image);
    let res = process_input(&mut app, "/model venice-sd35");
    assert!(matches!(res, CommandResult::Continue));
    assert_eq!(app.session.model, "venice-sd35");
    assert_eq!(app.session.model_kind, crate::api::ModelKind::Image);
    assert!(app
        .ui
        .status
        .as_deref()
        .is_some_and(|status| status.contains("image mode")));
}

#[test]
fn model_command_resolves_unknown_kind_on_image_provider() {
    let mut app = create_test_app();
    app.session.provider_protocol.image_protocol =
        Some(crate::core::image_generation::ImageGenerationProtocol::Venice);
    app.picker.known_model_provider = Some("other-provider".to_string());
    app.picker
        .known_model_kinds
        .insert("venice-sd35".to_string(), crate::api::ModelKind::Image);
    let original_model = app.session.model.clone();
    let res = process_input(&mut app, "/model venice-sd35");
    assert!(matches!(
        res,
        CommandResult::ResolveModelSelection { model_id } if model_id == "venice-sd35"
    ));
    assert_eq!(app.session.model, original_model);
}

#[test]
fn provider_command_with_same_id_reuses_session() {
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

    let result = process_input(&mut app, "/provider TEST");

    assert!(matches!(result, CommandResult::Continue));
    assert_eq!(app.session.provider_name, "test");
    assert_eq!(app.session.api_key, "test-key");
    assert_eq!(app.ui.status.as_deref(), Some("Provider set: TEST"));
    assert!(!app.picker.in_provider_model_transition);
    assert!(app.picker.provider_model_transition_state.is_none());
}

#[test]
fn theme_picker_supports_filtering() {
    let mut app = create_test_app();
    app.open_theme_picker();

    // Should store all themes for filtering
    assert!(app
        .theme_picker_state()
        .map(|state| !state.all_items.is_empty())
        .unwrap_or(false));

    // Should start with empty filter
    assert!(app
        .theme_picker_state()
        .map(|state| state.search_filter.is_empty())
        .unwrap_or(true));

    // Add a filter and verify filtering works
    if let Some(state) = app.theme_picker_state_mut() {
        state.search_filter.push_str("dark");
    }
    app.filter_themes();

    if let Some(picker) = app.picker_state() {
        // Should have filtered results
        let total = app
            .theme_picker_state()
            .map(|state| state.all_items.len())
            .unwrap_or(0);
        assert!(picker.items.len() <= total);
        // Title should show filter status
        assert!(picker.title.contains("filter: 'dark'"));
    }
}

#[test]
fn picker_supports_home_end_navigation_and_metadata() {
    let mut app = create_test_app();
    app.open_theme_picker();

    if let Some(picker) = app.picker_state_mut() {
        // Test Home key (move to start)
        picker.selected = picker.items.len() - 1; // Move to last
        picker.move_to_start();
        assert_eq!(picker.selected, 0);

        // Test End key (move to end)
        picker.move_to_end();
        assert_eq!(picker.selected, picker.items.len() - 1);

        // Test metadata is available
        let metadata = picker.get_selected_metadata();
        assert!(metadata.is_some());

        // Test sort mode cycling
        let original_sort = picker.sort_mode.clone();
        picker.cycle_sort_mode();
        assert_ne!(picker.sort_mode, original_sort);

        // Test items have metadata
        assert!(picker.items.iter().any(|item| item.metadata.is_some()));
    }
}

#[test]
fn theme_picker_shows_a_z_sort_indicators() {
    let mut app = create_test_app();

    // Open theme picker - should default to A-Z (Name mode)
    app.open_theme_picker();

    if let Some(picker) = app.picker_state() {
        // Should default to Name mode (A-Z)
        assert_eq!(picker.sort_mode, crate::ui::picker::SortMode::Name);
        // Title should show "Sort by: A-Z"
        assert!(
            picker.title.contains("Sort by: A-Z"),
            "Theme picker should show 'Sort by: A-Z', got: {}",
            picker.title
        );
    }

    // Cycle to Z-A mode
    if let Some(picker) = app.picker_state_mut() {
        picker.cycle_sort_mode();
    }
    app.sort_picker_items();
    app.update_picker_title();

    if let Some(picker) = app.picker_state() {
        // Should now be in Date mode (Z-A for themes)
        assert_eq!(picker.sort_mode, crate::ui::picker::SortMode::Date);
        // Title should show "Sort by: Z-A"
        assert!(
            picker.title.contains("Sort by: Z-A"),
            "Theme picker should show 'Sort by: Z-A', got: {}",
            picker.title
        );
    }
}

#[test]
fn character_command_opens_picker() {
    let mut app = create_test_app();
    let res = process_input(&mut app, "/character");
    assert!(matches!(res, CommandResult::OpenCharacterPicker));
}

#[test]
fn character_command_with_invalid_name_shows_error() {
    let mut app = create_test_app();
    let res = process_input(&mut app, "/character nonexistent_character");
    assert!(matches!(res, CommandResult::Continue));
    assert!(app.ui.status.is_some());
    let status = app.ui.status.as_ref().unwrap();
    assert!(
        status.contains("Character error") || status.contains("not found"),
        "Expected error message, got: {}",
        status
    );
}

#[test]
fn character_command_registered_in_help() {
    let commands = super::all_commands();
    assert!(commands.iter().any(|cmd| cmd.name == "character"));

    let character_cmd = commands.iter().find(|cmd| cmd.name == "character").unwrap();
    assert_eq!(character_cmd.usages.len(), 3);
    assert!(character_cmd.usages[0].syntax.contains("/character"));
    assert!(character_cmd.usages[1].syntax.contains("<name>"));
}

#[test]
fn persona_command_opens_picker() {
    let mut app = create_test_app();
    let res = process_input(&mut app, "/persona");
    assert!(matches!(res, CommandResult::OpenPersonaPicker));
}

#[test]
fn persona_command_with_invalid_id_shows_error() {
    let mut app = create_test_app();
    let res = process_input(&mut app, "/persona nonexistent_persona");
    assert!(matches!(res, CommandResult::Continue));
    assert!(app.ui.status.is_some());
    let status = app.ui.status.as_ref().unwrap();
    assert!(
        status.contains("Persona error") || status.contains("not found"),
        "Expected error message, got: {}",
        status
    );
}

#[test]
fn persona_command_with_valid_id_updates_user_display_name() {
    let mut app = create_test_app();
    let mut config = crate::core::config::data::Config::default();
    config.personas.push(crate::core::config::data::Persona {
        id: "alice-dev".to_string(),
        display_name: "Alice".to_string(),
        bio: Some("A senior software developer".to_string()),
    });
    app.persona_manager = crate::core::persona::PersonaManager::load_personas(&config).unwrap();
    assert_eq!(app.ui.user_display_name, "You");

    let res = process_input(&mut app, "/persona alice-dev");

    assert!(matches!(res, CommandResult::Continue));
    assert_eq!(app.ui.user_display_name, "Alice");
}

#[test]
fn mcp_command_lists_empty_config() {
    let mut app = create_test_app();
    let res = process_input(&mut app, "/mcp");
    assert!(matches!(res, CommandResult::ContinueWithTranscriptFocus));
    let last = app.ui.messages.back().expect("app message");
    assert!(last.content.contains("MCP servers"));
    assert!(last.content.contains("No MCP servers configured"));
}

#[test]
fn mcp_command_highlights_disabled_state() {
    let mut app = create_test_app();
    app.session.mcp_disabled = true;
    let res = process_input(&mut app, "/mcp");
    assert!(matches!(res, CommandResult::ContinueWithTranscriptFocus));
    let last = app.ui.messages.back().expect("app message");
    assert!(last.content.contains("MCP: **disabled for this session**"));
}

#[test]
fn mcp_command_highlights_yolo_servers() {
    let mut app = create_test_app();
    app.config.mcp_servers.push(McpServerConfig {
        id: "alpha".to_string(),
        display_name: "Alpha".to_string(),
        base_url: Some("https://mcp.example.com".to_string()),
        command: None,
        args: None,
        env: None,
        headers: None,
        transport: Some("streamable-http".to_string()),
        allowed_tools: None,
        protocol_version: None,
        enabled: Some(true),
        tool_payloads: None,
        tool_payload_window: None,
        tool_timeout: None,
        instructions: None,
        yolo: Some(true),
    });
    app.mcp = crate::mcp::client::McpClientManager::from_config(&app.config);

    let res = process_input(&mut app, "/mcp");
    assert!(matches!(res, CommandResult::ContinueWithTranscriptFocus));
    let last = app.ui.messages.back().expect("app message");
    assert!(last.content.contains("**YOLO**"));
}

#[test]
fn mcp_command_highlights_disabled_servers() {
    let mut app = create_test_app();
    app.config.mcp_servers.push(McpServerConfig {
        id: "alpha".to_string(),
        display_name: "Alpha".to_string(),
        base_url: Some("https://mcp.example.com".to_string()),
        command: None,
        args: None,
        env: None,
        headers: None,
        transport: Some("streamable-http".to_string()),
        allowed_tools: None,
        protocol_version: None,
        enabled: Some(false),
        tool_payloads: None,
        tool_payload_window: None,
        tool_timeout: None,
        instructions: None,
        yolo: None,
    });
    app.mcp = crate::mcp::client::McpClientManager::from_config(&app.config);

    let res = process_input(&mut app, "/mcp");
    assert!(matches!(res, CommandResult::ContinueWithTranscriptFocus));
    let last = app.ui.messages.back().expect("app message");
    assert!(last.content.contains("**disabled**"));
}

#[test]
fn mcp_command_skips_refresh_for_disabled_server() {
    let mut app = create_test_app();
    app.config
        .mcp_servers
        .push(crate::core::config::data::McpServerConfig {
            id: "alpha".to_string(),
            display_name: "Alpha".to_string(),
            base_url: Some("https://mcp.example.com".to_string()),
            command: None,
            args: None,
            env: None,
            headers: None,
            transport: Some("streamable-http".to_string()),
            allowed_tools: None,
            protocol_version: None,
            enabled: Some(false),
            tool_payloads: None,
            tool_payload_window: None,
            tool_timeout: None,
            instructions: None,
            yolo: None,
        });
    app.mcp = crate::mcp::client::McpClientManager::from_config(&app.config);

    let res = process_input(&mut app, "/mcp alpha");
    assert!(matches!(res, CommandResult::ContinueWithTranscriptFocus));
    let last = app.ui.messages.back().expect("app message");
    assert!(last.content.contains("MCP: **disabled**"));
}

#[test]
fn mcp_command_includes_allowed_tools() {
    let mut app = create_test_app();
    app.config
        .mcp_servers
        .push(crate::core::config::data::McpServerConfig {
            id: "alpha".to_string(),
            display_name: "Alpha".to_string(),
            base_url: Some("https://mcp.example.com".to_string()),
            command: None,
            args: None,
            env: None,
            headers: None,
            transport: Some("streamable-http".to_string()),
            allowed_tools: Some(vec!["weather.lookup".to_string(), "time.now".to_string()]),
            protocol_version: Some("2024-11-05".to_string()),
            enabled: Some(true),
            tool_payloads: None,
            tool_payload_window: None,
            tool_timeout: None,
            instructions: None,
            yolo: None,
        });
    app.mcp = crate::mcp::client::McpClientManager::from_config(&app.config);

    let res = process_input(&mut app, "/mcp alpha");
    assert!(matches!(
        res,
        CommandResult::RefreshMcp {
            server_id: ref id
        } if id == "alpha"
    ));
    assert_eq!(app.ui.status.as_deref(), Some("Refreshing MCP data..."));
    assert_eq!(
        app.ui.activity_indicator,
        Some(crate::app::ActivityKind::McpRefresh)
    );
}

#[test]
fn mcp_command_reports_disabled_client_side_tool_validation() {
    let mut app = create_test_app();
    app.config.mcp_servers.push(McpServerConfig {
        id: "alpha".to_string(),
        display_name: "Alpha".to_string(),
        base_url: Some("https://mcp.example.com".to_string()),
        command: None,
        args: None,
        env: None,
        headers: None,
        transport: Some("streamable-http".to_string()),
        allowed_tools: None,
        protocol_version: None,
        enabled: Some(true),
        tool_payloads: None,
        tool_payload_window: None,
        tool_timeout: None,
        instructions: None,
        yolo: None,
    });
    app.mcp = crate::mcp::client::McpClientManager::from_config(&app.config);

    let input_schema = ToolInputSchema::new(Vec::new(), None, None);
    let tool = Tool {
        annotations: None,
        description: Some("Search".to_string()),
        execution: None,
        icons: Vec::new(),
        input_schema,
        meta: None,
        name: "search".to_string(),
        output_schema: None,
        title: None,
    };

    if let Some(server) = app.mcp.server_mut("alpha") {
        server.set_cached_tools(ListToolsResult {
            meta: None,
            next_cursor: None,
            tools: vec![tool],
        });
        server.cached_tool_validators.insert(
            "search".to_string(),
            crate::mcp::client::CachedToolSchemaValidator {
                validator: None,
                compile_error: Some("unsupported root schema".to_string()),
            },
        );
    } else {
        panic!("missing MCP server state");
    }

    let token_store = crate::core::mcp_auth::McpTokenStore::new_with_keyring(false);
    let output = crate::commands::build_mcp_server_output(
        app.mcp.server("alpha").expect("missing MCP server"),
        false,
        &token_store,
    );
    assert!(output.contains("**Client-side tool validation:** partially disabled."));
    assert!(output.contains("search: schema compilation failed (unsupported root schema)"));
}

#[test]
fn yolo_command_shows_and_persists() {
    with_test_config_env(|config_root| {
        let config_path = config_root.join("chabeau").join("config.toml");
        let mut config = Config::default();
        config.mcp_servers.push(McpServerConfig {
            id: "alpha".to_string(),
            display_name: "Alpha".to_string(),
            base_url: Some("https://mcp.example.com".to_string()),
            command: None,
            args: None,
            env: None,
            headers: None,
            transport: Some("streamable-http".to_string()),
            allowed_tools: None,
            protocol_version: None,
            enabled: Some(true),
            tool_payloads: None,
            tool_payload_window: None,
            tool_timeout: None,
            instructions: None,
            yolo: None,
        });
        config.save().expect("save config");

        let mut app = create_test_app();
        app.config = config.clone();
        app.mcp = crate::mcp::client::McpClientManager::from_config(&app.config);

        let result = process_input(&mut app, "/yolo alpha");
        assert!(matches!(result, CommandResult::ContinueWithTranscriptFocus));
        let last = app.ui.messages.back().expect("app message");
        assert!(last.content.contains("YOLO: disabled"));

        let result = process_input(&mut app, "/yolo alpha on");
        assert!(matches!(result, CommandResult::Continue));
        let status = app.ui.status.as_deref().unwrap_or_default();
        assert!(status.contains("YOLO enabled"));
        assert!(status.contains("saved to config.toml"));

        let config = read_config(&config_path);
        let yolo = config
            .get("mcp_servers")
            .and_then(|servers| servers.as_array())
            .and_then(|servers| servers.first())
            .and_then(|server| server.get("yolo"))
            .and_then(|value| value.as_bool());
        assert_eq!(yolo, Some(true));
    });
}

#[test]
fn mcp_command_toggle_enabled_persists() {
    with_test_config_env(|config_root| {
        let config_path = config_root.join("chabeau").join("config.toml");
        let mut config = Config::default();
        config.mcp_servers.push(McpServerConfig {
            id: "alpha".to_string(),
            display_name: "Alpha".to_string(),
            base_url: Some("https://mcp.example.com".to_string()),
            command: None,
            args: None,
            env: None,
            headers: None,
            transport: Some("streamable-http".to_string()),
            allowed_tools: None,
            protocol_version: None,
            enabled: Some(true),
            tool_payloads: None,
            tool_payload_window: None,
            tool_timeout: None,
            instructions: None,
            yolo: None,
        });
        config.save().expect("save config");

        let mut app = create_test_app();
        app.config = config.clone();
        app.mcp = crate::mcp::client::McpClientManager::from_config(&app.config);

        let result = process_input(&mut app, "/mcp alpha off");
        assert!(matches!(result, CommandResult::Continue));
        let status = app.ui.status.as_deref().unwrap_or_default();
        assert!(status.contains("MCP disabled"));
        assert!(status.contains("saved to config.toml"));

        let config = read_config(&config_path);
        let enabled = config
            .get("mcp_servers")
            .and_then(|servers| servers.as_array())
            .and_then(|servers| servers.first())
            .and_then(|server| server.get("enabled"))
            .and_then(|value| value.as_bool());
        assert_eq!(enabled, Some(false));
    });
}

#[test]
fn mcp_command_toggle_on_triggers_refresh() {
    with_test_config_env(|config_root| {
        let config_path = config_root.join("chabeau").join("config.toml");
        let mut config = Config::default();
        config.mcp_servers.push(McpServerConfig {
            id: "alpha".to_string(),
            display_name: "Alpha".to_string(),
            base_url: Some("https://mcp.example.com".to_string()),
            command: None,
            args: None,
            env: None,
            headers: None,
            transport: Some("streamable-http".to_string()),
            allowed_tools: None,
            protocol_version: None,
            enabled: Some(false),
            tool_payloads: None,
            tool_payload_window: None,
            tool_timeout: None,
            instructions: None,
            yolo: None,
        });
        config.save().expect("save config");

        let mut app = create_test_app();
        app.config = config.clone();
        app.mcp = crate::mcp::client::McpClientManager::from_config(&app.config);

        let result = process_input(&mut app, "/mcp alpha on");
        assert!(matches!(
            result,
            CommandResult::RefreshMcp {
                server_id: ref id
            } if id == "alpha"
        ));
        assert!(app
            .ui
            .status
            .as_deref()
            .unwrap_or_default()
            .contains("Refreshing MCP data for alpha"));
        assert_eq!(
            app.ui.activity_indicator,
            Some(crate::app::ActivityKind::McpRefresh)
        );

        let config = read_config(&config_path);
        let enabled = config
            .get("mcp_servers")
            .and_then(|servers| servers.as_array())
            .and_then(|servers| servers.first())
            .and_then(|server| server.get("enabled"))
            .and_then(|value| value.as_bool());
        assert_eq!(enabled, Some(true));
    });
}

#[test]
fn mcp_command_toggle_off_clears_runtime_state() {
    let mut app = create_test_app();
    app.config.mcp_servers.push(McpServerConfig {
        id: "alpha".to_string(),
        display_name: "Alpha".to_string(),
        base_url: Some("https://mcp.example.com".to_string()),
        command: None,
        args: None,
        env: None,
        headers: None,
        transport: Some("streamable-http".to_string()),
        allowed_tools: None,
        protocol_version: None,
        enabled: Some(true),
        tool_payloads: None,
        tool_payload_window: None,
        tool_timeout: None,
        instructions: None,
        yolo: None,
    });
    app.mcp = crate::mcp::client::McpClientManager::from_config(&app.config);

    if let Some(server) = app.mcp.server_mut("alpha") {
        server.connected = true;
        server.last_error = Some("boom".to_string());
        server.set_cached_tools(ListToolsResult {
            meta: None,
            next_cursor: None,
            tools: Vec::new(),
        });
        server.cached_resources = Some(ListResourcesResult {
            meta: None,
            next_cursor: None,
            resources: Vec::new(),
        });
        server.cached_resource_templates = Some(ListResourceTemplatesResult {
            meta: None,
            next_cursor: None,
            resource_templates: Vec::new(),
        });
        server.cached_prompts = Some(ListPromptsResult {
            meta: None,
            next_cursor: None,
            prompts: Vec::new(),
        });
        server.session_id = Some("session".to_string());
        let token_store = crate::core::mcp_auth::McpTokenStore::new_with_keyring(false);
        server.auth = Some(crate::mcp::client::McpHttpAuth::new("alpha", token_store));
        server.server_details = Some(InitializeResult {
            capabilities: ServerCapabilities::default(),
            instructions: None,
            meta: None,
            protocol_version: "2025-11-25".to_string(),
            server_info: Implementation {
                name: "server".to_string(),
                version: "0.1.0".to_string(),
                title: None,
                description: None,
                icons: Vec::new(),
                website_url: None,
            },
        });
        server.http_request_ids = std::sync::Arc::new(5.into());
        let listener = tokio_util::sync::CancellationToken::new().drop_guard();
        server.http_listener = Some(std::sync::Arc::new(listener));
    } else {
        panic!("missing MCP server state");
    }

    let result = process_input(&mut app, "/mcp alpha off");
    assert!(matches!(result, CommandResult::Continue));

    let server = app.mcp.server("alpha").expect("missing MCP server");
    assert!(!server.connected);
    assert!(server.last_error.is_none());
    assert!(server.cached_tools.is_none());
    assert!(server.cached_tool_validators.is_empty());
    assert!(server.cached_resources.is_none());
    assert!(server.cached_resource_templates.is_none());
    assert!(server.cached_prompts.is_none());
    assert!(server.session_id.is_none());
    assert!(server.auth.is_none());
    assert!(server.server_details.is_none());
    assert_eq!(
        server
            .http_request_ids
            .load(std::sync::atomic::Ordering::Relaxed),
        0
    );
    assert!(server.http_listener.is_none());
}

#[test]
fn mcp_command_forget_clears_permissions_and_history() {
    with_test_config_env(|config_root| {
        let config_path = config_root.join("chabeau").join("config.toml");
        let mut config = Config::default();
        config.mcp_servers.push(McpServerConfig {
            id: "alpha".to_string(),
            display_name: "Alpha".to_string(),
            base_url: Some("https://mcp.example.com".to_string()),
            command: None,
            args: None,
            env: None,
            headers: None,
            transport: Some("streamable-http".to_string()),
            allowed_tools: None,
            protocol_version: None,
            enabled: Some(true),
            tool_payloads: None,
            tool_payload_window: None,
            tool_timeout: None,
            instructions: None,
            yolo: None,
        });
        config.mcp_servers.push(McpServerConfig {
            id: "beta".to_string(),
            display_name: "Beta".to_string(),
            base_url: Some("https://mcp.example.com".to_string()),
            command: None,
            args: None,
            env: None,
            headers: None,
            transport: Some("streamable-http".to_string()),
            allowed_tools: None,
            protocol_version: None,
            enabled: Some(true),
            tool_payloads: None,
            tool_payload_window: None,
            tool_timeout: None,
            instructions: None,
            yolo: None,
        });
        config.save().expect("save config");

        let mut app = create_test_app();
        app.config = config.clone();
        app.mcp = crate::mcp::client::McpClientManager::from_config(&app.config);

        app.mcp_permissions.record(
            "alpha",
            "tool-a",
            crate::mcp::permissions::ToolPermissionDecision::Block,
        );
        app.mcp_permissions.record(
            "beta",
            "tool-b",
            crate::mcp::permissions::ToolPermissionDecision::Block,
        );

        push_tool_call(&mut app, "1", "alpha", r#"{"q":"secret"}"#, "alpha result");
        push_tool_call(&mut app, "2", "beta", "{}", "beta result");

        let result = process_input(&mut app, "/mcp alpha forget");
        assert!(matches!(result, CommandResult::Continue));
        assert!(app
            .mcp_permissions
            .decision_for("alpha", "tool-a")
            .is_none());
        assert!(app.mcp_permissions.decision_for("beta", "tool-b").is_some());
        let contents: Vec<_> = crate::core::tool_history::results(&app.ui.messages)
            .iter()
            .map(|(_, record, arguments)| (record.content.clone(), arguments.map(str::to_string)))
            .collect();
        assert_eq!(
            contents,
            [
                ("[result removed by the user]".into(), Some("{}".into())),
                ("beta result".into(), Some("{}".into())),
            ]
        );

        let config = read_config(&config_path);
        let alpha_enabled = config
            .get("mcp_servers")
            .and_then(|servers| servers.as_array())
            .and_then(|servers| {
                servers
                    .iter()
                    .find(|server| server.get("id").and_then(|id| id.as_str()) == Some("alpha"))
            })
            .and_then(|server| server.get("enabled"))
            .and_then(|value| value.as_bool());
        assert_eq!(alpha_enabled, Some(false));
    });
}

#[test]
fn parse_kv_args_supports_quotes() {
    let args =
        super::mcp_prompt_parser::parse_kv_args("topic=\"soil health\" lang=en").expect("parse");
    assert_eq!(args.get("topic").map(String::as_str), Some("soil health"));
    assert_eq!(args.get("lang").map(String::as_str), Some("en"));
}

#[test]
fn parse_kv_args_rejects_missing_equals() {
    let err = super::mcp_prompt_parser::parse_kv_args("topic").unwrap_err();
    assert!(err.contains("key=value"));
}

#[test]
fn parse_prompt_args_single_argument_accepts_bare_value() {
    let prompt_args = vec![PromptArgument {
        name: "topic".to_string(),
        title: None,
        description: None,
        required: Some(true),
    }];
    let args = super::mcp_prompt_parser::parse_prompt_args("soil", &prompt_args).expect("parse");
    assert_eq!(args.get("topic").map(String::as_str), Some("soil"));
}

#[test]
fn parse_prompt_args_single_argument_accepts_quoted_value() {
    let prompt_args = vec![PromptArgument {
        name: "topic".to_string(),
        title: None,
        description: None,
        required: Some(true),
    }];
    let args = super::mcp_prompt_parser::parse_prompt_args("\"soil health\"", &prompt_args)
        .expect("parse");
    assert_eq!(args.get("topic").map(String::as_str), Some("soil health"));
}

#[test]
fn parse_prompt_args_single_argument_accepts_unquoted_spaces() {
    let prompt_args = vec![PromptArgument {
        name: "topic".to_string(),
        title: None,
        description: None,
        required: Some(true),
    }];
    let args =
        super::mcp_prompt_parser::parse_prompt_args("soil health", &prompt_args).expect("parse");
    assert_eq!(args.get("topic").map(String::as_str), Some("soil health"));
}

#[test]
fn parse_prompt_args_multiple_arguments_requires_key_value() {
    let prompt_args = vec![
        PromptArgument {
            name: "topic".to_string(),
            title: None,
            description: None,
            required: Some(true),
        },
        PromptArgument {
            name: "lang".to_string(),
            title: None,
            description: None,
            required: Some(true),
        },
    ];
    let err = super::mcp_prompt_parser::parse_prompt_args("soil", &prompt_args).unwrap_err();
    assert!(err.contains("key=value"));
}

#[test]
fn validate_prompt_args_rejects_unknown_keys() {
    let prompt_args = vec![PromptArgument {
        name: "topic".to_string(),
        title: None,
        description: None,
        required: Some(true),
    }];
    let mut args = HashMap::new();
    args.insert("foo".to_string(), "bar".to_string());
    let err = super::mcp_prompt_parser::validate_prompt_args(&args, &prompt_args).unwrap_err();
    assert!(err.contains("Unknown prompt argument"));
    assert!(err.contains("topic"));
}

mod session_tests {
    use super::*;
    use crate::core::config::data::{Config, CustomProvider};
    use crate::core::message::Message;
    use crate::core::session_store::save_session;
    use crate::utils::test_utils::{
        create_test_app, create_test_message, with_test_config_env, TestEnvVarGuard,
    };

    struct TestAuthTokenGuard;

    impl TestAuthTokenGuard {
        fn new() -> Self {
            crate::auth::clear_test_tokens();
            Self
        }
    }

    impl Drop for TestAuthTokenGuard {
        fn drop(&mut self) {
            crate::auth::clear_test_tokens();
        }
    }

    fn with_session_dir<F, R>(f: F) -> R
    where
        F: FnOnce(&std::path::Path) -> R,
    {
        let temp_dir = tempfile::tempdir().expect("tempdir");
        let mut guard = TestEnvVarGuard::new();
        guard.set_var("CHABEAU_DATA_DIR", temp_dir.path());
        let _auth_guard = TestAuthTokenGuard::new();
        f(temp_dir.path())
    }

    fn save_session_fixture(
        session_id: &str,
        name: &str,
        provider: &str,
        model: &str,
        base_url: &str,
    ) {
        save_session(crate::core::session_store::SessionSaveData {
            session_id,
            name,
            provider,
            model,
            model_kind: crate::api::ModelKind::Chat,
            base_url,
            provider_protocol: Some(&crate::core::providers::ProviderProtocol::default()),
            ..Default::default()
        })
        .expect("save session fixture");
    }

    fn save_openai_session(session_id: &str, name: &str) {
        crate::auth::set_test_token("openai", "test-openai-key");
        save_session_fixture(
            session_id,
            name,
            "openai",
            "test-model",
            "https://api.openai.com/v1",
        );
    }

    fn assert_loaded_context(
        app: &crate::app::App,
        api_key: &str,
        provider: &str,
        provider_display: &str,
        base_url: &str,
        model: &str,
    ) {
        assert_eq!(app.session.api_key, api_key);
        assert_eq!(app.session.provider_name, provider);
        assert_eq!(app.session.provider_display_name, provider_display);
        assert_eq!(app.session.base_url, base_url);
        assert_eq!(app.session.model, model);
    }

    fn assert_status_contains(app: &crate::app::App, expected: &str) {
        assert!(app.ui.status.as_deref().unwrap_or("").contains(expected));
    }

    fn configure_custom_provider(id: &str, display_name: &str, base_url: &str) {
        Config::mutate(|config| {
            config.add_custom_provider(CustomProvider::new(
                id.to_string(),
                display_name.to_string(),
                base_url.to_string(),
                None,
            ));
            Ok(())
        })
        .expect("configure custom provider");
    }

    fn save_test_session(session_id: &str, name: &str) {
        save_openai_session(session_id, name);
    }

    fn save_settings_session() {
        save_session(crate::core::session_store::SessionSaveData {
            session_id: "sess-settings",
            name: "Settings Test",
            provider: "openai",
            model: "mod",
            model_kind: crate::api::ModelKind::Chat,
            base_url: "https://api.openai.com/v1",
            provider_protocol: Some(&crate::core::providers::ProviderProtocol::default()),
            refine_instructions: "custom refine instructions",
            refine_prefix: "custom refine prefix",
            markdown_enabled: true,
            ..Default::default()
        })
        .expect("save settings session");
    }

    #[test]
    fn save_command_without_name_uses_first_user_message() {
        with_session_dir(|_| {
            let mut app = create_test_app();
            app.session.session_id = "sess-001".to_string();
            app.ui.messages.push_back(create_test_message(
                "user",
                "This is a very long message that should be truncated because it exceeds fifty characters easily",
            ));

            let result = process_input(&mut app, "/save");
            assert!(matches!(result, CommandResult::ContinueWithTranscriptFocus));
            let status = app.ui.status.as_deref().unwrap_or("");
            assert!(status.contains("This is a very long message"));
            assert!(status.contains("sess-001"));
        });
    }

    #[test]
    fn save_command_with_explicit_name() {
        with_session_dir(|_| {
            let mut app = create_test_app();
            app.session.session_id = "sess-002".to_string();
            app.ui
                .messages
                .push_back(create_test_message("user", "Hello"));

            let result = process_input(&mut app, "/save MySession");
            assert!(matches!(result, CommandResult::ContinueWithTranscriptFocus));
            let status = app.ui.status.as_deref().unwrap_or("");
            assert!(status.contains("MySession"));
            assert!(status.contains("sess-002"));
        });
    }

    #[test]
    fn save_command_rejects_too_many_args() {
        let mut app = create_test_app();
        let result = process_input(&mut app, "/save arg1 arg2");
        assert!(matches!(result, CommandResult::Continue));
        assert!(app
            .ui
            .status
            .as_deref()
            .unwrap_or("")
            .contains("Usage: /save"));
    }

    #[test]
    fn save_command_sets_confirmation_status() {
        with_session_dir(|_| {
            let mut app = create_test_app();
            app.session.session_id = "sess-003".to_string();
            app.ui
                .messages
                .push_back(create_test_message("user", "Test"));

            let result = process_input(&mut app, "/save ConfirmTest");
            assert!(matches!(result, CommandResult::ContinueWithTranscriptFocus));
            let status = app.ui.status.as_deref().unwrap_or("");
            assert!(status.contains("Session saved:"));
            assert!(status.contains("ConfirmTest"));
            assert!(status.contains("sess-003"));
        });
    }

    #[test]
    fn load_command_by_id_restores_messages() {
        with_session_dir(|_| {
            let mut app = create_test_app();
            app.session.session_id = "sess-load-msgs".to_string();
            app.session.provider_name = "openai".to_string();
            app.session.api_key = "message-openai-key".to_string();
            app.session.base_url = "https://api.openai.com/v1".to_string();
            app.ui
                .messages
                .push_back(create_test_message("user", "Before save"));
            app.ui
                .messages
                .push_back(create_test_message("assistant", "Response"));

            process_input(&mut app, "/save LoadMsgsTest");
            crate::auth::set_test_token("openai", "message-openai-key");

            let mut app2 = create_test_app();
            app2.session.session_id = "new-session".to_string();

            let result = do_load_session(&mut app2, "sess-load-msgs");
            assert!(result.is_ok());
            assert_eq!(app2.ui.messages.len(), 2);
            assert_eq!(app2.ui.messages[0].content, "Before save");
            assert_eq!(app2.ui.messages[1].content, "Response");
        });
    }

    #[test]
    fn load_command_by_id_restores_session_context() {
        with_session_dir(|_| {
            save_test_session("sess-ctx", "Context Test");

            let mut app = create_test_app();
            let conversation_key = app.session.conversation_key.clone();
            let result = do_load_session(&mut app, "sess-ctx");
            assert!(result.is_ok());
            assert_eq!(app.session.session_id, "sess-ctx");
            assert_ne!(app.session.conversation_key, conversation_key);
            assert_loaded_context(
                &app,
                "test-openai-key",
                "openai",
                "OpenAI",
                "https://api.openai.com/v1",
                "test-model",
            );
        });
    }

    #[test]
    fn load_command_by_id_resolves_provider_credentials() {
        with_test_config_env(|_| {
            with_session_dir(|_| {
                crate::auth::set_test_token("openai", "loaded-openai-key");

                save_session_fixture(
                    "sess-auth",
                    "Auth Test",
                    "openai",
                    "gpt-4o",
                    "https://api.openai.com/v1",
                );

                let mut app = create_test_app();
                app.session.api_key = "stale-provider-key".to_string();
                app.session.provider_display_name = "Stale Provider".to_string();

                let result = do_load_session(&mut app, "sess-auth");

                assert!(result.is_ok());
                assert_loaded_context(
                    &app,
                    "loaded-openai-key",
                    "openai",
                    "OpenAI",
                    "https://api.openai.com/v1",
                    "gpt-4o",
                );
            });
        });
    }

    #[test]
    fn loading_a_session_cancels_the_tool_and_clears_its_activity() {
        with_test_config_env(|_| {
            with_session_dir(|_| {
                save_openai_session("new-session", "New Session");
                let mut app = create_test_app();
                let token = app.begin_mcp_operation();
                do_load_session(&mut app, "new-session").unwrap();
                assert!(token.is_cancelled());
                assert!(app.ui.activity_kind().is_none());
            });
        });
    }

    fn next_request_mentions_old_tool_result(app: &mut App) -> bool {
        let messages = app
            .conversation()
            .add_user_message("a new conversation".into());
        let params =
            app.build_stream_params(messages, tokio_util::sync::CancellationToken::new(), 1);
        params
            .api_messages
            .iter()
            .any(|message| message.content.contains("old server"))
    }

    #[test]
    fn clearing_the_transcript_forgets_its_tool_results() {
        let mut app = create_test_app();
        push_tool_call(&mut app, "call-old", "old", "{}", "old server result");

        process_input(&mut app, "/clear");

        assert!(!next_request_mentions_old_tool_result(&mut app));
    }

    #[test]
    fn loading_a_session_forgets_the_tool_results_of_the_replaced_conversation() {
        with_test_config_env(|_| {
            with_session_dir(|_| {
                save_openai_session("new-session", "New Session");
                let mut app = create_test_app();
                push_tool_call(&mut app, "call-old", "old", "{}", "old server result");

                do_load_session(&mut app, "new-session").unwrap();

                assert!(!next_request_mentions_old_tool_result(&mut app));
            });
        });
    }

    #[test]
    fn retrying_after_loading_a_session_forgets_an_earlier_refine() {
        use crate::app::actions::{apply_action, AppActionContext};
        use crate::app::{AppCommand, StreamingAction};

        let ctx = AppActionContext {
            term_width: 80,
            term_height: 24,
        };
        with_test_config_env(|_| {
            with_session_dir(|_| {
                let conversation = |question: &str, answer: &str| {
                    let mut app = create_test_app();
                    for (role, content) in [("user", question), ("assistant", answer)] {
                        app.ui
                            .messages
                            .push_back(create_test_message(role, content));
                    }
                    app.session.has_received_assistant_message = true;
                    app
                };
                let mut saved = conversation("new question", "new answer");
                saved.session.session_id = "new-session".into();
                process_input(&mut saved, "/save new");

                let mut app = conversation("old question", "old answer");
                let prompt = "shorter".to_string();
                let refine = StreamingAction::RefineLastMessage { prompt };
                apply_action(&mut app, refine.into(), ctx);
                do_load_session(&mut app, "new-session").unwrap();

                app.session.last_retry_time -= std::time::Duration::from_secs(1);
                let retry = StreamingAction::RetryLastMessage;
                let Some(AppCommand::SpawnStream(params)) =
                    apply_action(&mut app, retry.into(), ctx)
                else {
                    panic!("expected a stream");
                };
                let sent: Vec<_> = params.api_messages.iter().map(|m| &m.content).collect();
                assert_eq!(sent, ["new question"]);
            });
        });
    }

    #[test]
    fn loading_a_session_keeps_waiting_for_mcp_servers_to_start() {
        with_test_config_env(|_| {
            with_session_dir(|_| {
                let mut app = create_test_app();
                save_openai_session("loaded", "Loaded");
                app.session.mcp_init.begin();
                app.session.mcp_init.deferred_message = Some("for the old conversation".into());

                do_load_session(&mut app, "loaded").unwrap();
                assert!(app.session.mcp_init.should_defer());
                assert!(app.session.mcp_init.complete().is_none());

                do_load_session(&mut app, "loaded").unwrap();
                assert!(app.session.mcp_init.complete);
            });
        });
    }

    #[test]
    fn loading_a_session_drops_an_edit_of_the_replaced_conversation() {
        with_test_config_env(|_| {
            with_session_dir(|_| {
                save_openai_session("new-session", "New Session");
                let mut app = create_test_app();
                app.ui
                    .messages
                    .push_back(create_test_message("user", "old"));
                app.ui.set_input_text("draft".into());
                let load = load_session_job(&app, "new-session").run();

                app.ui.stash_draft();
                app.ui.set_input_text("edited".into());
                app.ui.start_in_place_edit(0);
                load(&mut app, Default::default()).unwrap();

                assert!(!app.has_in_place_edit());
                assert_eq!(app.ui.get_input_text(), "draft");
            });
        });
    }

    #[test]
    fn saved_gateway_keeps_its_protocol_after_provider_reconfiguration() {
        use crate::api::adapters::AdapterKind;
        with_test_config_env(|_| {
            with_session_dir(|dir| {
                let mut app = create_test_app();
                app.session.session_id = "sess-gateway-protocol".into();
                app.session.provider_name = "moved-gateway".into();
                app.session.base_url = "https://old-gateway.example/v1".into();
                assert!(matches!(
                    process_input(&mut app, "/save Gateway"),
                    CommandResult::ContinueWithTranscriptFocus
                ));
                Config::mutate(|config| {
                    let mut provider = CustomProvider::new(
                        "moved-gateway".into(),
                        "Moved Gateway".into(),
                        "https://new-gateway.example/v1".into(),
                        Some("anthropic".into()),
                    );
                    provider.adapter = AdapterKind::AnthropicMessages;
                    config.add_custom_provider(provider);
                    Ok(())
                })
                .unwrap();
                crate::auth::set_test_token("moved-gateway", "gateway-test-key");

                do_load_session(&mut app, "sess-gateway-protocol").unwrap();
                assert_eq!(app.session.base_url, "https://old-gateway.example/v1");
                assert_eq!(
                    app.session.provider_protocol.adapter,
                    AdapterKind::OpenaiChatCompletions
                );
                assert_eq!(app.session.provider_protocol.auth_mode, "openai");

                let path = dir
                    .join("sessions")
                    .join("sess-gateway-protocol")
                    .join("session.json");
                let mut legacy: serde_json::Value =
                    serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
                let saved = legacy.as_object_mut().unwrap();
                assert!(saved.remove("provider_protocol").is_some());
                assert!(!saved.contains_key("api_key"));
                std::fs::write(&path, serde_json::to_vec(&legacy).unwrap()).unwrap();

                let mut app = create_test_app();
                do_load_session(&mut app, "sess-gateway-protocol").unwrap();
                assert_eq!(app.session.base_url, "https://api.test.com");
                assert_status_contains(&app, "session has no saved protocol");
            });
        });
    }

    #[test]
    fn load_command_by_id_preserves_snapshot_base_url_for_configured_provider() {
        with_test_config_env(|_| {
            with_session_dir(|_| {
                configure_custom_provider(
                    "snapshot-provider",
                    "Snapshot Provider",
                    "https://current.example/v1",
                );
                crate::auth::set_test_token("snapshot-provider", "snapshot-provider-key");

                save_session_fixture(
                    "sess-snapshot-base",
                    "Snapshot Base Test",
                    "snapshot-provider",
                    "custom-model",
                    "https://saved.example/v1",
                );

                let mut app = create_test_app();
                let result = do_load_session(&mut app, "sess-snapshot-base");

                assert!(result.is_ok(), "load failed: {result:?}");
                assert_loaded_context(
                    &app,
                    "snapshot-provider-key",
                    "snapshot-provider",
                    "Snapshot Provider",
                    "https://saved.example/v1",
                    "custom-model",
                );
            });
        });
    }

    #[test]
    fn load_command_by_id_resolves_env_openai_compatible_credentials() {
        with_test_config_env(|_| {
            with_session_dir(|_| {
                let mut env_guard = TestEnvVarGuard::new();
                env_guard.set_var("OPENAI_API_KEY", "env-openai-compatible-key");
                env_guard.remove_var("OPENAI_BASE_URL");

                save_session_fixture(
                    "sess-env-compatible",
                    "Env Compatible Test",
                    "openai-compatible",
                    "custom-model",
                    "https://compatible.example/v1",
                );

                let mut app = create_test_app();
                app.session.api_key = "stale-provider-key".to_string();
                app.session.base_url = "https://stale.example/v1".to_string();
                app.session.provider_display_name = "Stale Provider".to_string();

                let result = do_load_session(&mut app, "sess-env-compatible");

                assert!(result.is_ok(), "load failed: {result:?}");
                assert_loaded_context(
                    &app,
                    "env-openai-compatible-key",
                    "openai-compatible",
                    "OpenAI-compatible",
                    "https://compatible.example/v1",
                    "custom-model",
                );
                assert_status_contains(&app, "using OPENAI_API_KEY fallback");
            });
        });
    }

    #[test]
    fn load_command_by_id_resolves_env_openai_credentials() {
        with_test_config_env(|_| {
            with_session_dir(|_| {
                let mut env_guard = TestEnvVarGuard::new();
                env_guard.set_var("OPENAI_API_KEY", "env-openai-key");
                env_guard.remove_var("OPENAI_BASE_URL");

                save_session_fixture(
                    "sess-env-openai",
                    "Env OpenAI Test",
                    "openai",
                    "gpt-4o",
                    "https://api.openai.com/v1",
                );

                let mut app = create_test_app();
                app.session.api_key = "stale-provider-key".to_string();
                app.session.base_url = "https://stale.example/v1".to_string();
                app.session.provider_display_name = "Stale Provider".to_string();

                let result = do_load_session(&mut app, "sess-env-openai");

                assert!(result.is_ok(), "load failed: {result:?}");
                assert_loaded_context(
                    &app,
                    "env-openai-key",
                    "openai",
                    "OpenAI",
                    "https://api.openai.com/v1",
                    "gpt-4o",
                );
            });
        });
    }

    #[test]
    fn load_command_by_id_warns_when_using_current_credentials_fallback() {
        with_test_config_env(|_| {
            with_session_dir(|_| {
                save_session_fixture(
                    "sess-current-fallback",
                    "Current Fallback Test",
                    "runtime-provider",
                    "runtime-model",
                    "https://saved-runtime.example/v1",
                );

                let mut app = create_test_app();
                app.session.provider_name = "runtime-provider".to_string();
                app.session.provider_display_name = "Runtime Provider".to_string();
                app.session.api_key = "runtime-key".to_string();
                app.session.base_url = "https://current-runtime.example/v1".to_string();

                let result = do_load_session(&mut app, "sess-current-fallback");

                assert!(result.is_ok(), "load failed: {result:?}");
                assert_loaded_context(
                    &app,
                    "runtime-key",
                    "runtime-provider",
                    "Runtime Provider",
                    "https://saved-runtime.example/v1",
                    "runtime-model",
                );
                assert_status_contains(&app, "using current credentials");
            });
        });
    }

    #[test]
    fn load_command_by_id_falls_back_to_current_provider_when_saved_provider_unavailable() {
        with_test_config_env(|_| {
            with_session_dir(|_| {
                save_session_fixture(
                    "sess-different-provider-fallback",
                    "Different Provider Fallback Test",
                    "missing-provider",
                    "saved-model",
                    "https://saved-missing.example/v1",
                );

                let mut app = create_test_app();
                app.session.provider_name = "current-provider".to_string();
                app.session.provider_display_name = "Current Provider".to_string();
                app.session.api_key = "current-key".to_string();
                app.session.base_url = "https://current.example/v1".to_string();
                app.session.model = "current-model".to_string();

                let result = do_load_session(&mut app, "sess-different-provider-fallback");

                assert!(result.is_ok(), "load failed: {result:?}");
                assert_loaded_context(
                    &app,
                    "current-key",
                    "current-provider",
                    "Current Provider",
                    "https://current.example/v1",
                    "current-model",
                );
                assert_status_contains(
                    &app,
                    "provider 'missing-provider' unavailable; using current provider 'current-provider'",
                );
            });
        });
    }

    #[test]
    fn loading_from_the_picker_shows_that_the_saved_provider_is_unavailable() {
        use crate::app::actions::{apply_action, AppCommand, PickerAction};

        with_test_config_env(|_| {
            with_session_dir(|_| {
                save_session_fixture(
                    "sess-picker-warning",
                    "Picker Warning",
                    "missing-provider",
                    "saved-model",
                    "https://saved-missing.example/v1",
                );
                let mut app = create_test_app();
                process_input(&mut app, "/sessions");

                let action = PickerAction::PickerApplySelection { persistent: false };
                let command = apply_action(&mut app, action.into(), Default::default());
                let Some(AppCommand::Blocking(job)) = command else {
                    panic!("expected a load job");
                };
                job.run()(&mut app, Default::default());

                assert!(app.active_picker().is_none());
                assert_eq!(app.session.session_id, "sess-picker-warning");
                assert_status_contains(&app, "Loaded session: Picker Warning");
                assert_status_contains(&app, "provider 'missing-provider' unavailable");
            });
        });
    }

    #[test]
    fn load_command_by_id_rejects_wrong_env_provider_fallback() {
        with_test_config_env(|_| {
            with_session_dir(|_| {
                let mut env_guard = TestEnvVarGuard::new();
                env_guard.set_var("OPENAI_API_KEY", "env-openai-key");
                env_guard.remove_var("OPENAI_BASE_URL");
                crate::auth::set_test_recoverable_keyring_error("anthropic");

                save_session_fixture(
                    "sess-wrong-env-fallback",
                    "Wrong Env Fallback Test",
                    "anthropic",
                    "claude-sonnet-4-20250514",
                    "https://api.anthropic.com",
                );

                let mut app = create_test_app();
                app.session.provider_name = "current-provider".to_string();
                app.session.provider_display_name = "Current Provider".to_string();
                app.session.api_key = "current-key".to_string();
                app.session.base_url = "https://current.example/v1".to_string();
                app.session.model = "current-model".to_string();

                let result = do_load_session(&mut app, "sess-wrong-env-fallback");

                assert!(result.is_ok(), "load failed: {result:?}");
                assert_loaded_context(
                    &app,
                    "current-key",
                    "current-provider",
                    "Current Provider",
                    "https://current.example/v1",
                    "current-model",
                );
                assert_status_contains(
                    &app,
                    "provider 'anthropic' unavailable; using current provider 'current-provider'",
                );
            });
        });
    }

    #[test]
    fn load_command_by_id_restores_ui_settings() {
        with_session_dir(|_| {
            save_settings_session();

            let mut app = create_test_app();
            app.ui.markdown_enabled = false;
            app.ui.syntax_enabled = true;
            crate::auth::set_test_token("openai", "test-openai-key");

            let result = do_load_session(&mut app, "sess-settings");
            assert!(result.is_ok());
            assert!(app.ui.markdown_enabled);
            assert!(!app.ui.syntax_enabled);
            assert_eq!(
                app.session.refine_instructions,
                "custom refine instructions"
            );
            assert_eq!(app.session.refine_prefix, "custom refine prefix");
        });
    }

    #[test]
    fn load_command_no_sessions_shows_message() {
        with_session_dir(|_| {
            let mut app = create_test_app();
            let result = process_input(&mut app, "/load");
            assert!(matches!(result, CommandResult::ContinueWithTranscriptFocus));
            assert!(app
                .ui
                .status
                .as_deref()
                .unwrap_or("")
                .contains("No saved sessions"));
        });
    }

    #[test]
    fn load_command_invalid_id_shows_error() {
        let mut app = create_test_app();
        let result = process_input(&mut app, "/load ../outside");
        assert!(matches!(result, CommandResult::ContinueWithTranscriptFocus));
        let status = app.ui.status.as_deref().unwrap_or("");
        assert!(status.contains("Load error: Invalid session ID '../outside'"));
        assert!(!status.contains("read session file"));
    }

    #[test]
    fn load_command_rejects_too_many_args() {
        let mut app = create_test_app();
        let result = process_input(&mut app, "/load id1 id2");
        assert!(matches!(result, CommandResult::Continue));
        assert!(app
            .ui
            .status
            .as_deref()
            .unwrap_or("")
            .contains("Usage: /load"));
    }

    #[test]
    fn sessions_command_no_sessions_shows_message() {
        with_session_dir(|_| {
            let mut app = create_test_app();
            let result = process_input(&mut app, "/sessions");
            assert!(matches!(result, CommandResult::ContinueWithTranscriptFocus));
            assert!(app
                .ui
                .status
                .as_deref()
                .unwrap_or("")
                .contains("No saved sessions"));
        });
    }

    #[test]
    fn sessions_command_with_sessions_opens_picker() {
        with_session_dir(|_| {
            save_test_session("sess-picker", "Picker Test");

            let mut app = create_test_app();
            let result = process_input(&mut app, "/sessions");
            assert!(matches!(result, CommandResult::Continue));
            assert!(app.active_picker().is_some());
        });
    }

    #[test]
    fn generate_session_name_truncates_long_messages() {
        use crate::commands::handlers::session::handle_save;
        use crate::commands::registry::CommandInvocation;
        use std::collections::VecDeque;

        let long_content = "a".repeat(100);
        let mut messages = VecDeque::new();
        messages.push_back(Message::new(TranscriptRole::User, long_content));

        let mut app = create_test_app();
        app.session.session_id = "sess-trunc".to_string();
        app.ui.messages = messages;

        let save_cmd = super::registry::find_command("save").expect("save command exists");
        let invocation = CommandInvocation::new_for_test(save_cmd, "save", "", vec![]);

        with_session_dir(|_| {
            let result = handle_save(&mut app, invocation);
            let result = run_jobs(&mut app, result);
            assert!(matches!(result, CommandResult::ContinueWithTranscriptFocus));
            let status = app.ui.status.as_deref().unwrap_or("");
            // 47 'a's + "..." = 50 chars
            assert!(status.contains("aaa"));
        });
    }

    #[test]
    fn generate_session_name_fallback_no_user_messages() {
        use crate::commands::handlers::session::handle_save;
        use crate::commands::registry::CommandInvocation;
        use std::collections::VecDeque;

        let mut messages = VecDeque::new();
        messages.push_back(create_test_message("assistant", "Only assistant"));

        let mut app = create_test_app();
        app.session.session_id = "sess-fallback".to_string();
        app.ui.messages = messages;

        let save_cmd = super::registry::find_command("save").expect("save command exists");
        let invocation = CommandInvocation::new_for_test(save_cmd, "save", "", vec![]);

        with_session_dir(|_| {
            let result = handle_save(&mut app, invocation);
            let result = run_jobs(&mut app, result);
            assert!(matches!(result, CommandResult::ContinueWithTranscriptFocus));
            let status = app.ui.status.as_deref().unwrap_or("");
            assert!(status.contains("Untitled session"));
        });
    }

    #[test]
    fn full_save_load_cycle_integration() {
        with_session_dir(|_| {
            let mut app = create_test_app();
            app.session.session_id = "sess-integration".to_string();
            app.session.provider_name = "openai".to_string();
            app.session.api_key = "integration-openai-key".to_string();
            app.session.model = "gpt-4".to_string();
            app.session.base_url = "https://api.openai.com/v1".to_string();
            app.ui.markdown_enabled = true;
            app.ui.syntax_enabled = false;

            app.ui
                .messages
                .push_back(create_test_message("user", "What is Rust?"));
            app.ui.messages.push_back(create_test_message(
                "assistant",
                "Rust is a systems programming language.",
            ));

            process_input(&mut app, "/save IntegrationTest");
            crate::auth::set_test_token("openai", "integration-openai-key");

            let mut app2 = create_test_app();
            app2.session.session_id = "fresh-session".to_string();
            app2.ui.markdown_enabled = false;
            app2.ui.syntax_enabled = true;

            let result = do_load_session(&mut app2, "sess-integration");
            assert!(result.is_ok());

            assert_eq!(app2.session.session_id, "sess-integration");
            assert_eq!(app2.session.provider_name, "openai");
            assert_eq!(app2.session.model, "gpt-4");
            assert_eq!(app2.session.base_url, "https://api.openai.com/v1");
            assert!(app2.ui.markdown_enabled);
            assert!(!app2.ui.syntax_enabled);
            assert_eq!(app2.ui.messages.len(), 2);
            assert_eq!(app2.ui.messages[0].content, "What is Rust?");
            assert_eq!(
                app2.ui.messages[1].content,
                "Rust is a systems programming language."
            );
        });
    }
    #[test]
    fn load_session_restores_image_model_kind() {
        with_session_dir(|_| {
            crate::auth::set_test_token("openai", "test-openai-key");
            save_session(crate::core::session_store::SessionSaveData {
                session_id: "image-kind-session",
                name: "Image Kind",
                provider: "openai",
                model: "venice-sd35",
                model_kind: crate::api::ModelKind::Image,
                base_url: "https://api.openai.com/v1",
                provider_protocol: Some(&crate::core::providers::ProviderProtocol::default()),
                ..Default::default()
            })
            .expect("save session");
            let mut app = create_test_app();
            do_load_session(&mut app, "image-kind-session").expect("load session");
            assert_eq!(app.session.model_kind, crate::api::ModelKind::Image);
            assert_eq!(app.session.model, "venice-sd35");
        });
    }
    #[test]
    fn save_and_load_preserves_message_images() {
        with_session_dir(|_| {
            crate::auth::set_test_token("openai", "test-openai-key");
            let mut app = create_test_app();
            app.session.session_id = "sess-image-save".to_string();
            app.session.provider_name = "openai".to_string();
            app.session.api_key = "test-openai-key".to_string();
            app.session.base_url = "https://api.openai.com/v1".to_string();
            let image = crate::utils::test_utils::test_png_attachment(24, 16).with_alt("chart");
            app.ui
                .messages
                .push_back(create_test_message("user", "Draw"));
            app.ui.messages.push_back(
                Message::new(TranscriptRole::Assistant, "").with_images(vec![image.clone()]),
            );

            let result = process_input(&mut app, "/save ImageBundle");
            assert!(matches!(result, CommandResult::ContinueWithTranscriptFocus));

            let mut app2 = create_test_app();
            do_load_session(&mut app2, "sess-image-save").expect("load");
            assert_eq!(app2.ui.messages.len(), 2);
            assert_eq!(app2.ui.messages[1].images.len(), 1);
            assert_eq!(app2.ui.messages[1].images[0].data, image.data);
            assert_eq!(app2.ui.messages[1].images[0].alt.as_deref(), Some("chart"));
        });
    }
}

#[test]
fn tools_command_opens_picker_and_picker_saves_selection() {
    with_test_config_env(|config_root| {
        let config_path = config_root.join("chabeau").join("config.toml");
        let mut app = create_test_app();
        let result = process_input(&mut app, "/tools");
        assert!(matches!(result, CommandResult::OpenToolsPicker));

        app.open_tools_picker();
        let state = app.tools_picker_state().expect("tools picker");
        assert_eq!(state.enabled_count(), 0);
        let items = &app.picker_state().expect("picker state").items;
        assert_eq!(
            items[0].id,
            crate::core::builtin_tools::PERMISSION_CROSS_PROVIDER_ID
        );
        assert_eq!(
            items[1].id,
            crate::core::builtin_tools::PERMISSION_INTERACTIVE_COMMANDS_ID
        );
        assert!(items.iter().any(|item| item.id == "models"));
        assert!(!items.iter().any(|item| item.id == "list_models"));
        let ctx = crate::app::AppActionContext {
            term_width: 80,
            term_height: 24,
        };
        for id in [
            "read_file",
            crate::core::builtin_tools::PERMISSION_CROSS_PROVIDER_ID,
            crate::core::builtin_tools::PERMISSION_INTERACTIVE_COMMANDS_ID,
        ] {
            let index = app
                .picker_state()
                .expect("picker state")
                .items
                .iter()
                .position(|item| item.id == id)
                .expect("picker item");
            app.picker_state_mut().expect("picker state").selected = index;
            crate::app::actions::apply_action(
                &mut app,
                crate::app::AppAction::Picker(crate::app::PickerAction::PickerToggleSelection),
                ctx,
            );
        }
        let state = app.tools_picker_state().expect("tools picker");
        assert!(state.is_enabled("read_file"));
        assert!(state.is_checked(crate::core::builtin_tools::PERMISSION_CROSS_PROVIDER_ID));
        assert!(state.is_checked(crate::core::builtin_tools::PERMISSION_INTERACTIVE_COMMANDS_ID));
        let command = crate::app::actions::apply_action(
            &mut app,
            crate::app::AppAction::Picker(crate::app::PickerAction::PickerApplySelection {
                persistent: false,
            }),
            ctx,
        );
        let Some(crate::app::AppCommand::Blocking(job)) = command else {
            panic!("expected a job");
        };
        app.run_job_inline(job, ctx);
        assert_eq!(app.config.builtin_tools.enabled, vec!["read_file"]);
        assert!(app.config.builtin_tools.cross_provider_access);
        assert!(app.config.builtin_tools.allow_interactive_commands);
        assert!(app.active_picker().is_none());

        let saved = Config::load_from_path(&config_path).expect("saved config");
        assert_eq!(saved.builtin_tools.enabled, vec!["read_file"]);
        assert!(saved.builtin_tools.cross_provider_access);
        assert!(saved.builtin_tools.allow_interactive_commands);
    });
}

#[test]
fn tools_command_rejects_extra_arguments() {
    let mut app = create_test_app();
    let result = process_input(&mut app, "/tools read_file");
    assert!(matches!(result, CommandResult::Continue));
    assert_eq!(app.ui.status.as_deref(), Some("Usage: /tools"));
}

#[test]
fn yolo_tools_command_shows_and_persists() {
    with_test_config_env(|config_root| {
        let config_path = config_root.join("chabeau").join("config.toml");
        let config = Config::default();
        config.save().expect("save config");

        let mut app = create_test_app();
        app.config = config;
        let result = process_input(&mut app, "/yolo tools");
        assert!(matches!(result, CommandResult::ContinueWithTranscriptFocus));
        let last = app.ui.messages.back().expect("app message");
        assert!(last.content.contains("YOLO: disabled"));

        let result = process_input(&mut app, "/yolo tools on");
        assert!(matches!(result, CommandResult::Continue));
        let status = app.ui.status.as_deref().unwrap_or_default();
        assert!(status.contains("YOLO enabled"));
        assert!(status.contains("built-in tools"));
        assert!(status.contains("saved to config.toml"));
        assert!(app.config.builtin_tools.yolo);

        let saved = Config::load_from_path(&config_path).expect("saved config");
        assert!(saved.builtin_tools.yolo);
    });
}

#[test]
fn tools_picker_escape_warns_only_when_changes_are_unsaved() {
    let ctx = crate::app::AppActionContext {
        term_width: 80,
        term_height: 24,
    };
    let dispatch = |app: &mut crate::app::App, action: crate::app::PickerAction| {
        crate::app::actions::apply_action(app, crate::app::AppAction::Picker(action), ctx);
    };
    let select_item = |app: &mut crate::app::App, id: &str| {
        let index = app
            .picker_state()
            .expect("picker state")
            .items
            .iter()
            .position(|item| item.id == id)
            .expect("picker item");
        app.picker_state_mut().expect("picker state").selected = index;
    };

    let mut app = create_test_app();
    app.open_tools_picker();
    dispatch(&mut app, crate::app::PickerAction::PickerEscape);
    assert!(app.active_picker().is_none());

    app.open_tools_picker();
    select_item(&mut app, "read_file");
    dispatch(&mut app, crate::app::PickerAction::PickerToggleSelection);
    dispatch(&mut app, crate::app::PickerAction::PickerEscape);
    assert!(app.active_picker().is_some());
    assert!(
        app.tools_picker_state()
            .expect("tools state")
            .esc_discard_armed
    );
    assert!(app.config.builtin_tools.enabled.is_empty());

    // Any other picker action clears the discard warning.
    dispatch(&mut app, crate::app::PickerAction::PickerMoveDown);
    assert!(
        !app.tools_picker_state()
            .expect("tools state")
            .esc_discard_armed
    );

    dispatch(&mut app, crate::app::PickerAction::PickerEscape);
    assert!(app.active_picker().is_some());
    assert!(
        app.tools_picker_state()
            .expect("tools state")
            .esc_discard_armed
    );

    dispatch(&mut app, crate::app::PickerAction::PickerEscape);
    assert!(app.active_picker().is_none());
    assert!(app.config.builtin_tools.enabled.is_empty());

    // Toggling back to the original state means Esc closes immediately.
    app.open_tools_picker();
    select_item(&mut app, "read_file");
    dispatch(&mut app, crate::app::PickerAction::PickerToggleSelection);
    dispatch(&mut app, crate::app::PickerAction::PickerToggleSelection);
    assert!(!app
        .tools_picker_state()
        .expect("tools state")
        .has_unsaved_changes());
    dispatch(&mut app, crate::app::PickerAction::PickerEscape);
    assert!(app.active_picker().is_none());
}

mod interrupting_a_response {
    use super::*;
    use crate::app::actions::{apply_action, AppActionContext};
    use crate::app::StreamingAction;

    fn apply(app: &mut App, action: StreamingAction) {
        let ctx = AppActionContext {
            term_width: 80,
            term_height: 24,
        };
        apply_action(app, action.into(), ctx);
    }

    fn chunk(app: &mut App, stream_id: u64, content: &str) {
        let content = content.to_string();
        apply(
            app,
            StreamingAction::AppendResponseChunk { content, stream_id },
        );
    }

    fn app_with_partial_response() -> (App, tokio_util::sync::CancellationToken, u64) {
        let mut app = create_test_app();
        let message = "question".to_string();
        apply(&mut app, StreamingAction::SubmitMessage { message });
        let stream_id = app.session.current_stream_id;
        let token = app.session.stream_cancel_token.clone().expect("stream");
        chunk(&mut app, stream_id, "partial");
        (app, token, stream_id)
    }

    fn contents(app: &App) -> Vec<&str> {
        let messages = app.ui.messages.iter();
        messages.map(|message| message.content.as_str()).collect()
    }

    #[test]
    fn commands_that_write_to_the_chat_interrupt() {
        for command in ["/help", "/mcp", "/yolo tools"] {
            let (mut app, token, stream_id) = app_with_partial_response();
            process_input(&mut app, command);
            chunk(&mut app, stream_id, " late");

            assert!(token.is_cancelled(), "{command}");
            assert!(!app.ui.is_streaming, "{command}");
            assert_eq!(app.ui.messages.len(), 3, "{command}");
            assert_eq!(contents(&app)[..2], ["question", "partial"], "{command}");
        }
    }

    #[test]
    fn commands_that_do_not_write_to_the_chat_leave_the_stream_running() {
        for command in ["/theme", "/theme light", "/tools", "/yolo"] {
            let (mut app, token, stream_id) = app_with_partial_response();
            process_input(&mut app, command);
            chunk(&mut app, stream_id, " and the rest");

            assert!(!token.is_cancelled(), "{command}");
            assert_eq!(contents(&app), ["question", "partial and the rest"]);
        }
    }

    #[test]
    fn clearing_drops_the_rest_of_the_response() {
        let (mut app, token, stream_id) = app_with_partial_response();
        process_input(&mut app, "/clear");
        chunk(&mut app, stream_id, " late");

        assert!(token.is_cancelled());
        assert!(app.ui.messages.is_empty());
    }

    #[test]
    fn a_late_server_report_interrupts_when_it_is_written() {
        let (mut app, token, _) = app_with_partial_response();
        let report = "report".to_string();
        let server = None;
        apply(
            &mut app,
            StreamingAction::McpRefreshCompleted { server, report },
        );

        assert!(token.is_cancelled());
        assert_eq!(contents(&app), ["question", "partial", "report"]);
    }

    #[test]
    fn adding_an_edited_answer_interrupts() {
        let (mut app, token, stream_id) = app_with_partial_response();
        app.ui.set_input_text_for_assistant_edit("edited".into());
        app.complete_assistant_edit("edited".into());
        chunk(&mut app, stream_id, " late");

        assert!(token.is_cancelled());
        assert_eq!(contents(&app), ["question", "partial", "edited"]);
    }

    #[test]
    fn an_empty_placeholder_is_removed() {
        let mut app = create_test_app();
        let message = "question".to_string();
        apply(&mut app, StreamingAction::SubmitMessage { message });
        process_input(&mut app, "/help");

        assert_eq!(app.ui.messages.len(), 2);
        assert!(!app.ui.messages[1].is_assistant());
    }

    #[test]
    fn a_running_tool_is_cancelled() {
        let mut app = create_test_app();
        let token = app.begin_builtin_operation();
        process_input(&mut app, "/help");

        assert!(token.is_cancelled());
        assert!(app.ui.activity_kind().is_none());
    }

    #[test]
    fn a_message_waiting_for_mcp_servers_keeps_waiting() {
        let mut app = create_test_app();
        let token = app.begin_mcp_operation();
        app.session.mcp_init.begin();
        app.session.mcp_init.deferred_message = Some("queued".into());
        process_input(&mut app, "/help");

        assert!(!token.is_cancelled());
        assert_eq!(app.session.mcp_init.complete().as_deref(), Some("queued"));
    }
}

#[test]
fn a_direct_answer_to_an_mcp_prompt_is_shown() {
    use crate::app::actions::{apply_action, AppActionContext};
    use crate::app::{AppCommand, StreamingAction};

    let ctx = AppActionContext {
        term_width: 80,
        term_height: 24,
    };
    let mut app = create_test_app();
    let prompt = serde_json::json!({
        "messages": [{"role": "user", "content": {"type": "text", "text": "prompt"}}]
    });
    let completed = StreamingAction::McpPromptCompleted {
        request: crate::core::tool_call::McpPromptRequest {
            server_id: "alpha".into(),
            prompt_name: "greet".into(),
            arguments: HashMap::new(),
        },
        result: Ok(serde_json::from_value(prompt).unwrap()),
    };
    let Some(AppCommand::SpawnStream(params)) = apply_action(&mut app, completed.into(), ctx)
    else {
        panic!("expected a stream");
    };
    assert_eq!(params.api_messages.last().unwrap().content, "prompt");

    let stream_id = params.stream_id;
    for content in ["the ", "answer"] {
        let content = content.to_string();
        let chunk = StreamingAction::AppendResponseChunk { content, stream_id };
        apply_action(&mut app, chunk.into(), ctx);
    }
    apply_action(
        &mut app,
        StreamingAction::StreamCompleted { stream_id }.into(),
        ctx,
    );

    let last = app.ui.messages.back().unwrap();
    assert!(last.is_assistant());
    assert_eq!(last.content, "the answer");
}

#[test]
fn mcp_command_shows_instructions_and_hints() {
    use crate::utils::test_utils::test_mcp_server;
    let mut manager = crate::mcp::client::McpClientManager::from_config(&Config {
        mcp_servers: vec![test_mcp_server("alpha")],
        ..Config::default()
    });
    let server = manager.server_mut("alpha").unwrap();
    let details = serde_json::json!({
        "protocolVersion": "2025-11-25", "capabilities": {"tools": {}},
        "instructions": "Be nice.\n# Now", "serverInfo": {"name": "a", "version": "1"},
    });
    server.server_details = Some(serde_json::from_value(details).unwrap());
    let tools = serde_json::json!({"tools": [
        {"name": "read", "inputSchema": {}, "annotations": {"readOnlyHint": true}},
        {"name": "other", "inputSchema": {}},
    ]});
    server.set_cached_tools(crate::mcp::tools::McpToolList::parse(&tools).unwrap());
    let store = crate::core::mcp_auth::McpTokenStore::new_with_keyring(false);
    let output = |server: &crate::mcp::client::McpServerState| {
        super::handlers::mcp::build_mcp_server_output(server, false, &store)
    };
    let text = output(server);
    assert!(
        text.contains("- read (marked read-only)\n- other\n"),
        "{text}"
    );
    assert!(text.contains("14 characters, sent to the model with every request"));
    assert!(text.contains("> Be nice.\n> # Now\n"));
    server.config.instructions = Some(false);
    assert!(output(server).contains("not sent to the model"));
}

#[test]
fn mcp_prompts_ask_for_arguments_in_a_form() {
    use crate::app::{AppActionContext, AppCommand};
    use crate::utils::test_utils::test_mcp_server;
    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    let mut app = create_test_app();
    app.config.mcp_servers = vec![test_mcp_server("alpha")];
    app.mcp = crate::mcp::client::McpClientManager::from_config(&app.config);
    let prompts = serde_json::json!({"prompts": [
        {"name": "weather", "arguments": [
            {"name": "city", "required": true}, {"name": "state", "title": "State or region"}
        ]},
        {"name": "optional", "arguments": [{"name": "topic"}]},
        {"name": "simple"}
    ]});
    app.mcp.server_mut("alpha").unwrap().cached_prompts =
        Some(serde_json::from_value(prompts).unwrap());
    let press = |app: &mut App, code: KeyCode| {
        let key = KeyEvent::new(code, KeyModifiers::NONE);
        app.handle_form_key(&key, AppActionContext::default())
    };
    let arguments = |pairs: &[(&str, &str)]| {
        let pairs = pairs.iter();
        pairs
            .map(|(name, value)| (name.to_string(), value.to_string()))
            .collect::<HashMap<_, _>>()
    };

    process_input(&mut app, "/alpha:weather state=CA");
    assert!(app.forms.current().unwrap().title().contains("weather"));
    // The city is required.
    for _ in 0..2 {
        assert!(press(&mut app, KeyCode::Enter).is_none());
    }
    assert!(app.forms.is_open());
    press(&mut app, KeyCode::Char('X'));
    press(&mut app, KeyCode::Enter);
    let Some(AppCommand::RunMcpPrompt(request)) = press(&mut app, KeyCode::Enter) else {
        panic!("expected the prompt to run");
    };
    assert_eq!(request.prompt_name, "weather");
    assert_eq!(
        request.arguments,
        arguments(&[("city", "X"), ("state", "CA")])
    );

    process_input(&mut app, "/alpha:optional");
    let Some(AppCommand::RunMcpPrompt(request)) = press(&mut app, KeyCode::Enter) else {
        panic!("expected the prompt to run");
    };
    assert!(request.arguments.is_empty());
    process_input(&mut app, "/alpha:weather");
    assert!(press(&mut app, KeyCode::Esc).is_none());
    assert!(!app.forms.is_open());

    for (input, expected) in [
        ("/alpha:simple", arguments(&[])),
        ("/alpha:optional tea", arguments(&[("topic", "tea")])),
        ("/alpha:weather city=Rome", arguments(&[("city", "Rome")])),
    ] {
        let CommandResult::RunMcpPrompt(request) = process_input(&mut app, input) else {
            panic!("{input} should run at once");
        };
        assert_eq!(request.arguments, expected);
    }
}

#[test]
fn forgetting_an_mcp_server_leaves_nothing_of_it_on_screen() {
    let mut app = create_test_app();
    for id in ["alpha", "beta"] {
        let server = format!("id = \"{id}\"\ndisplay_name = \"{id}\"\ncommand = \"x\"");
        let server = toml::from_str(&server).expect("server");
        app.config.mcp_servers.push(server);
        push_tool_call(&mut app, id, id, "{}", "result");
    }
    app.mcp = crate::mcp::client::McpClientManager::from_config(&app.config);
    for (index, server) in [(0, "alpha"), (2, "beta")] {
        app.ui.messages[index].content = format!("lookup | Arguments: q={server}-secret");
        app.ui.messages[index + 1].images = vec![test_png_attachment(4, 4)];
    }
    let screen = |app: &mut App| -> String {
        let lines = app.ui.get_prewrapped_lines_cached(80);
        lines.iter().map(|line| line.to_string()).collect()
    };
    assert!(screen(&mut app).contains("alpha-secret"));

    process_input(&mut app, "/mcp alpha forget");

    let after = screen(&mut app);
    assert!(!after.contains("alpha-secret"), "{after}");
    assert!(after.contains("beta-secret"), "{after}");
    let images: Vec<_> = app.ui.messages.iter().map(|it| it.images.len()).collect();
    assert_eq!(images, [0, 0, 0, 1]);
}

#[test]
fn off_ends_the_character_and_the_persona() {
    let mut app = create_test_app();
    process_input(&mut app, "/character off");
    assert_eq!(app.ui.status.as_deref(), Some("Character mode disabled"));
    process_input(&mut app, "/persona OFF");
    assert_eq!(app.ui.status.as_deref(), Some("Persona deactivated"));
}

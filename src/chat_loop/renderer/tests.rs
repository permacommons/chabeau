use super::input::*;
use super::overlays::picker_keys;
use super::*;
use crate::app::picker::{
    ActivePicker, CharacterPickerState, ModelPickerState, PickerData, ProviderPickerState,
    ThemePickerState,
};
use crate::app::StreamingAction;
use crate::app::{apply_actions, AppAction, AppActionContext, AppActionEnvelope};
use crate::chat_loop::title::build_main_title;
use crate::ui::key_bar::Key;
use crate::ui::picker::PickerState;
use crate::ui::theme::Theme;

fn create_test_app() -> App {
    App::new_test_app(Theme::dark_default(), true, false)
}

fn set_model_picker(
    app: &mut App,
    search_filter: &str,
    items: Vec<crate::ui::picker::PickerItem>,
    selected: usize,
    has_dates: bool,
) {
    let picker_state = PickerState::new("Test".to_string(), items.clone(), selected);
    app.picker.active_picker = Some(ActivePicker {
        state: picker_state,
        data: PickerData::Model(Box::new(ModelPickerState {
            search_filter: search_filter.to_string(),
            all_items: items,
            before_model: None,
            before_model_kind: None,
            model_kinds: Default::default(),
            has_dates,
        })),
    });
}

fn set_theme_picker(
    app: &mut App,
    search_filter: &str,
    items: Vec<crate::ui::picker::PickerItem>,
    selected: usize,
) {
    let picker_state = PickerState::new("Test".to_string(), items.clone(), selected);
    app.picker.active_picker = Some(ActivePicker {
        state: picker_state,
        data: PickerData::Theme(Box::new(ThemePickerState {
            search_filter: search_filter.to_string(),
            all_items: items,
            before_theme: None,
            before_theme_id: None,
            custom_themes: Vec::new(),
        })),
    });
}

fn set_provider_picker(
    app: &mut App,
    search_filter: &str,
    items: Vec<crate::ui::picker::PickerItem>,
    selected: usize,
) {
    let picker_state = PickerState::new("Test".to_string(), items.clone(), selected);
    app.picker.active_picker = Some(ActivePicker {
        state: picker_state,
        data: PickerData::Provider(Box::new(ProviderPickerState {
            search_filter: search_filter.to_string(),
            all_items: items,
            before_provider: None,
        })),
    });
}

fn set_character_picker(
    app: &mut App,
    search_filter: &str,
    items: Vec<crate::ui::picker::PickerItem>,
    selected: usize,
) {
    let picker_state = PickerState::new("Test".to_string(), items.clone(), selected);
    app.picker.active_picker = Some(ActivePicker {
        state: picker_state,
        data: PickerData::Character(CharacterPickerState {
            search_filter: search_filter.to_string(),
            all_items: items,
        }),
    });
}

fn find_segment<'a>(title: &'a str, prefix: &str) -> Option<&'a str> {
    title
        .split(" • ")
        .find(|segment| segment.starts_with(prefix))
}

fn find_title_with<F>(app: &App, mut width: u16, predicate: F) -> Option<(u16, String)>
where
    F: Fn(&str) -> bool,
{
    while width > 0 {
        width -= 1;
        let title = build_main_title(app, width);
        if predicate(&title) {
            return Some((width, title));
        }
    }
    None
}

#[test]
fn title_shows_no_model_selected_during_transition() {
    let mut app = create_test_app();
    app.session.provider_display_name = "Cerebras".to_string();
    app.session.model = "foo-model".to_string();
    app.picker.in_provider_model_transition = true;

    let title = build_main_title(&app, 1000);
    assert!(title.contains("(no model selected)"));
    assert!(!title.contains("foo-model"));
    assert!(!title.contains("Preset:"));
}

#[test]
fn title_shows_model_when_not_in_transition() {
    let mut app = create_test_app();
    app.session.provider_display_name = "Cerebras".to_string();
    app.session.model = "foo-model".to_string();
    app.picker.in_provider_model_transition = false;

    let title = build_main_title(&app, 1000);
    assert!(title.contains("foo-model"));
    assert!(!title.contains("(no model selected)"));
    assert!(!title.contains("Preset:"));
}

#[test]
fn activity_indicator_label_marks_mcp_operations() {
    let mut app = create_test_app();
    assert_eq!(activity_indicator_label(&app), "");

    app.begin_mcp_operation();
    assert_eq!(activity_indicator_label(&app), " [MCP]");
}

#[test]
fn activity_indicator_label_marks_builtin_tool_operations() {
    let mut app = create_test_app();

    app.begin_builtin_operation();
    assert_eq!(activity_indicator_label(&app), " [tool]");

    app.end_tool_operation_if_active();
    assert_eq!(activity_indicator_label(&app), "");
}

#[test]
fn activity_indicator_label_marks_thinking_only_while_streaming() {
    let mut app = create_test_app();
    app.ui.set_thinking(true);
    assert_eq!(activity_indicator_label(&app), "");

    app.ui.begin_streaming();
    let started = app.ui.pulse_start;
    app.ui.set_thinking(true);
    assert_eq!(activity_indicator_label(&app), " [thinking]");
    assert_eq!(app.ui.pulse_start, started);
    app.ui.set_thinking(false);
    assert_eq!(activity_indicator_label(&app), "");

    app.ui.set_thinking(true);
    app.ui.end_streaming();
    assert!(!app.ui.is_activity_indicator_visible());
}

#[test]
fn retry_status_ends_with_the_pause_or_the_stream() {
    let mut app = create_test_app();
    app.ui.begin_streaming();
    app.ui.set_thinking(true);
    app.ui.set_retry_status(Some("Overloaded".into()));
    assert_eq!(app.ui.status.as_deref(), Some("Overloaded"));
    assert_eq!(activity_indicator_label(&app), "");
    app.ui.set_retry_status(None);
    assert_eq!(app.ui.status, None);

    app.ui.set_retry_status(Some("Overloaded".into()));
    app.cancel_current_stream();
    assert_eq!(app.ui.status, None);

    app.ui.set_retry_status(Some("Overloaded".into()));
    app.conversation().set_status("Something newer");
    app.ui.set_retry_status(None);
    assert_eq!(app.ui.status.as_deref(), Some("Something newer"));
}

#[test]
fn empty_thinking_panel_says_how_to_hide_it() {
    let mut app = create_test_app();
    app.ui.thinking.enabled = true;
    let backend = ratatui::backend::TestBackend::new(120, 20);
    let mut terminal = ratatui::Terminal::new(backend).unwrap();
    terminal.draw(|f| ui(f, &mut app)).unwrap();
    let screen = terminal.backend().to_string();
    assert!(screen.contains("Type /thinking to hide"), "{screen}");
}

#[test]
fn activity_label_is_left_out_if_it_does_not_fit() {
    assert_eq!(fitting_label(" [thinking]", "Title", 22), " [thinking]");
    assert_eq!(fitting_label(" [thinking]", "Title", 21), "");
}

/// The title of the input and its keys, as in `Message | Enter send, Esc cancel`.
fn input_text(app: &App) -> String {
    let mode = input_mode(app, 80);
    format!("{} | {}", mode.title, key_text(&mode.keys))
}

fn key_text(keys: &[Key]) -> String {
    let keys: Vec<_> = keys.iter().map(ToString::to_string).collect();
    keys.join(", ")
}

#[test]
fn input_shows_what_can_be_done_during_and_after_a_stream() {
    let mut app = create_test_app();
    let ctx = AppActionContext {
        term_width: 80,
        term_height: 24,
    };
    app.ui.focus_input();
    let idle = "Message | Enter send, Alt+Enter new line, Ctrl+P commands, Ctrl+C quit";
    assert_eq!(input_text(&app), idle);

    let apply = |app: &mut App, action| {
        let action = AppAction::Streaming(action);
        apply_actions(
            app,
            [AppActionEnvelope {
                action,
                context: ctx,
            }],
        );
    };
    let message = "hello".to_string();
    apply(&mut app, StreamingAction::SubmitMessage { message });
    let busy = "Message | Esc stop, Ctrl+R retry, Ctrl+P commands, Ctrl+C quit";
    assert_eq!(input_text(&app), busy);
    let stream_id = app.session.current_stream_id;
    apply(&mut app, StreamingAction::StreamCompleted { stream_id });
    let reading = "Message | ↑/↓ scroll, Ctrl+P commands, Ctrl+C quit";
    assert_eq!(input_text(&app), reading);
    app.ui.focus_input();
    assert_eq!(input_text(&app), idle);
}

fn picker_item(id: &str, label: &str) -> crate::ui::picker::PickerItem {
    crate::ui::picker::PickerItem {
        id: id.to_string(),
        label: label.to_string(),
        metadata: None,
        inspect_metadata: None,
        sort_key: None,
    }
}

#[test]
fn lists_offer_the_keys_that_apply_to_the_selected_entry() {
    use crate::app::picker::NEW_ENTRY_ID;
    let mut app = create_test_app();
    assert!(picker_keys(&app).is_empty());

    let common = "Enter use, Alt+Enter make default, Type to search, Ctrl+O read, Esc close";
    set_theme_picker(&mut app, "", vec![picker_item("dark", "Dark")], 0);
    assert_eq!(key_text(&picker_keys(&app)), common);
    set_character_picker(&mut app, "al", vec![picker_item("alice", "Alice")], 0);
    assert_eq!(
        key_text(&picker_keys(&app)),
        "Enter use, Alt+Enter make default, Ctrl+O read, Esc close"
    );
    set_provider_picker(&mut app, "", vec![picker_item("poe", "Poe*")], 0);
    assert_eq!(
        key_text(&picker_keys(&app)),
        "Enter use, Del remove default, Type to search, Ctrl+O read, Esc close"
    );

    app.open_preset_picker();
    let keys = "Enter use, F2 edit, Alt+Enter make default, Type to search, Ctrl+O read, Esc close";
    assert_eq!(key_text(&picker_keys(&app)), keys);
    app.picker.select(NEW_ENTRY_ID);
    assert_eq!(key_text(&picker_keys(&app)), "Enter create, Esc close");

    // Without a config file, there is nothing to save to.
    app.session.startup_env_only = true;
    app.picker.startup_requires_model = true;
    set_model_picker(&mut app, "", vec![picker_item("m", "M")], 0, false);
    let keys = "Enter use, Type to search, Ctrl+O read, Esc quit";
    assert_eq!(key_text(&picker_keys(&app)), keys);
}

#[test]
fn only_the_frame_that_takes_keys_shows_them() {
    let mut app = create_test_app();
    app.ui
        .set_terminal_size(ratatui::layout::Size::new(120, 24));
    app.ui.focus_input();
    app.ui.thinking.enabled = true;
    app.ui.thinking.push("Hmm");
    let input_line = |screen: &str| screen.lines().last().unwrap().to_owned();
    let text = screen(&mut app, 120, 24);
    assert!(input_line(&text).contains("Enter send"), "{text}");

    app.ui.focus = UiFocus::Thinking;
    let text = screen(&mut app, 120, 24);
    assert!(text.contains("› Thinking"), "{text}");
    assert!(input_line(&text).contains("↑/↓ scroll"), "{text}");
    assert_eq!(text.matches("scroll").count(), 1, "{text}");

    app.conversation().set_status("Copied reply");
    app.open_preset_picker();
    let text = screen(&mut app, 120, 24);
    assert!(text.contains("┌ Message ─"), "{text}");
    assert!(text.contains("Presets · A-Z") && text.contains("1 of 3"));
    assert!(!text.contains("↑/↓ scroll"), "{text}");
    assert!(!input_line(&text).contains(' '), "{text}");
    assert_eq!(text.matches("Copied reply").count(), 1);

    // Messages from before the dialog opened are not about it.
    app.ui.dialog_open_since = Some(std::time::Instant::now() + MESSAGE_TIME);
    assert!(!screen(&mut app, 120, 24).contains("Copied reply"));

    // The keys come back after a while, and the input has the message later.
    app.ui.status_set_at = std::time::Instant::now().checked_sub(MESSAGE_TIME);
    let text = screen(&mut app, 120, 24);
    assert!(text.contains("Enter use") && !text.contains("Copied reply"));
    app.close_picker();
    let text = screen(&mut app, 120, 24);
    assert!(input_line(&text).contains("Copied reply"), "{text}");
}

#[test]
fn tool_questions_fit_in_narrow_terminals() {
    use crate::app::ui_state::ToolPromptRequest;
    let mut app = create_test_app();
    app.ui.start_tool_prompt(ToolPromptRequest {
        server_id: "alpha".into(),
        server_name: "Alpha".into(),
        tool_name: "search_everything".into(),
        display_name: None,
        args_summary: String::new(),
        raw_arguments: String::new(),
        batch_index: 0,
        hint: Some(crate::mcp::tools::McpToolHint::ReadOnly),
    });
    let text = screen(&mut app, 80, 12);
    assert!(text.contains("Allow search_everything on Alpha?"), "{text}");
    let keys = "A once  S session  R all read-only  D deny  B block  Ctrl+O inspect";
    assert!(text.contains(keys), "{text}");
    let text = screen(&mut app, 60, 12);
    assert!(text.contains("R all read-only  D deny  B block"), "{text}");
    let text = screen(&mut app, 30, 12);
    assert!(text.contains("search_everything?"), "{text}");
}

#[test]
fn title_shows_character_name_when_active() {
    use crate::character::card::{CharacterCard, CharacterData};

    let mut app = create_test_app();
    app.session.provider_display_name = "OpenAI".to_string();
    app.session.model = "gpt-4".to_string();

    // Set an active character
    let card = CharacterCard {
        spec: "chara_card_v2".to_string(),
        spec_version: "2.0".to_string(),
        data: CharacterData {
            name: "Alice".to_string(),
            description: "A helpful assistant".to_string(),
            personality: "Friendly".to_string(),
            scenario: "Helping users".to_string(),
            first_mes: "Hello!".to_string(),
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
    app.session.active_character = Some(card);

    let title = build_main_title(&app, 1000);
    assert!(title.contains("Character: Alice"));
    assert!(title.contains("OpenAI"));
    assert!(title.contains("gpt-4"));
    assert!(!title.contains("Preset:"));
}

#[test]
fn title_does_not_show_character_when_none() {
    let mut app = create_test_app();
    app.session.provider_display_name = "OpenAI".to_string();
    app.session.model = "gpt-4".to_string();
    app.session.active_character = None;

    let title = build_main_title(&app, 1000);
    assert!(!title.contains("Character:"));
    assert!(title.contains("OpenAI"));
    assert!(title.contains("gpt-4"));
    assert!(!title.contains("Preset:"));
}

#[test]
fn title_shows_active_preset_when_set() {
    let mut app = create_test_app();
    app.session.provider_display_name = "OpenAI".to_string();
    app.session.model = "gpt-4".to_string();
    app.preset_manager
        .set_active_preset("short")
        .expect("preset to activate");

    let title = build_main_title(&app, 1000);
    assert!(title.contains("Preset: short"));
    assert!(title.contains("(gpt-4) • Preset: short"));
}

#[test]
fn title_places_preset_after_character_when_active() {
    use crate::character::card::{CharacterCard, CharacterData};

    let mut app = create_test_app();
    app.session.provider_display_name = "OpenAI".to_string();
    app.session.model = "gpt-4".to_string();
    app.preset_manager
        .set_active_preset("short")
        .expect("preset to activate");

    let card = CharacterCard {
        spec: "chara_card_v2".to_string(),
        spec_version: "2.0".to_string(),
        data: CharacterData {
            name: "Alice".to_string(),
            description: "A helpful assistant".to_string(),
            personality: "Friendly".to_string(),
            scenario: "Helping users".to_string(),
            first_mes: "Hello!".to_string(),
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
    app.session.active_character = Some(card);

    let title = build_main_title(&app, 1000);
    assert!(title.contains("Character: Alice • Preset: short"));
}

#[test]
fn title_abbreviates_and_hides_fields_based_on_width() {
    use crate::character::card::{CharacterCard, CharacterData};

    let mut app = create_test_app();
    app.session.provider_display_name = "OpenAI".to_string();
    app.session.model = "gpt-4".to_string();
    app.preset_manager
        .set_active_preset("roleplay")
        .expect("preset to activate");

    let card = CharacterCard {
        spec: "chara_card_v2".to_string(),
        spec_version: "2.0".to_string(),
        data: CharacterData {
            name: "Jean-Luc Picard".to_string(),
            description: "A starship captain".to_string(),
            personality: "Decisive".to_string(),
            scenario: "Commanding the Enterprise".to_string(),
            first_mes: "Make it so.".to_string(),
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
    app.session.active_character = Some(card);
    let folder = tempfile::tempdir().expect("temporary folder");
    let log = folder.path().join("chat.log").display().to_string();
    app.session.logging.set_log_file(log).expect("log file");

    let wide_title = build_main_title(&app, 1000);
    assert!(matches!(
        find_segment(&wide_title, "Character: "),
        Some(segment) if segment.ends_with("Jean-Luc Picard")
    ));
    assert!(matches!(
        find_segment(&wide_title, "Preset: "),
        Some(segment) if segment.ends_with("roleplay")
    ));

    let (char_width, char_abbrev_title) = find_title_with(&app, 1000, |title| {
        matches!(
            find_segment(title, "Character: "),
            Some(segment) if segment.contains('…') && !segment.ends_with("Picard")
        )
    })
    .expect("character should abbreviate before hiding");
    assert_eq!(
        find_segment(&char_abbrev_title, "Preset: "),
        Some("Preset: roleplay")
    );

    let (preset_width, preset_abbrev_title) = find_title_with(&app, char_width, |title| {
        matches!(
            find_segment(title, "Preset: "),
            Some(segment) if segment.contains('…') && !segment.ends_with("roleplay")
        )
    })
    .expect("preset should abbreviate after character");
    assert!(find_segment(&preset_abbrev_title, "Character: ").is_some());

    let (char_hidden_width, char_hidden_title) = find_title_with(&app, preset_width, |title| {
        find_segment(title, "Character: ").is_none()
    })
    .expect("character should hide before preset");
    assert!(find_segment(&char_hidden_title, "Preset: ").is_some());

    let (_, preset_hidden_title) = find_title_with(&app, char_hidden_width, |title| {
        find_segment(title, "Preset: ").is_none()
    })
    .expect("preset should hide after character");
    assert!(find_segment(&preset_hidden_title, "Character: ").is_none());
    assert!(find_segment(&preset_hidden_title, "Preset: ").is_none());
    assert!(find_segment(&preset_hidden_title, "Logging: ").is_some());
}
#[test]
fn image_mode_uses_image_input_title_and_activity_label() {
    let mut app = create_test_app();
    app.session.model = "venice-sd35".to_string();
    app.session.model_kind = crate::api::ModelKind::Image;
    app.session.provider_protocol.image_protocol =
        Some(crate::core::image_generation::ImageGenerationProtocol::Venice);

    app.ui.focus_input();
    assert!(input_text(&app).starts_with("Image description | Enter generate"));
    let title = build_main_title(&app, 1000);
    assert!(title.contains("venice-sd35 • Image"));

    app.ui.begin_image_generation();
    assert!(input_text(&app).starts_with("Image description | Esc stop"));
    assert_eq!(activity_indicator_label(&app), " [image]");

    app.ui.end_streaming();
    app.ui.focus_input();
    assert!(input_text(&app).starts_with("Image description | Enter generate"));
    assert_eq!(activity_indicator_label(&app), "");
}
#[test]
fn edit_select_title_advertises_image_save() {
    use crate::app::ui_state::EditSelectTarget;
    use crate::core::message::{Message, TranscriptRole};
    use crate::utils::test_utils::test_png_attachment;

    let mut app = create_test_app();
    app.ui.messages.push_back(
        Message::new(TranscriptRole::Assistant, "").with_images(vec![test_png_attachment(16, 16)]),
    );
    app.ui.enter_edit_select_mode(EditSelectTarget::Assistant);
    assert!(input_text(&app).contains("S save image,"));
    assert!(!input_text(&app).contains("S save images,"));

    app.ui
        .messages
        .back_mut()
        .unwrap()
        .images
        .push(test_png_attachment(32, 16));
    assert!(input_text(&app).contains("S save images,"));

    app.ui
        .messages
        .push_back(Message::new(TranscriptRole::User, "draw more"));
    app.ui
        .messages
        .push_back(Message::new(TranscriptRole::Assistant, "calling"));
    app.ui
        .messages
        .push_back(Message::tool_result("tool done").with_images(vec![
            test_png_attachment(16, 16),
            test_png_attachment(32, 16),
            test_png_attachment(8, 8),
        ]));
    app.ui
        .messages
        .push_back(Message::new(TranscriptRole::Assistant, "final"));
    app.ui.enter_edit_select_mode(EditSelectTarget::Assistant);
    assert!(input_text(&app).contains("S save images,"));

    app.ui.start_file_prompt_save_attachments(
        "chart.png".into(),
        vec![test_png_attachment(16, 16).into()],
    );
    assert!(input_text(&app).starts_with("Save image as"));
}

fn screen(app: &mut App, width: u16, height: u16) -> String {
    use ratatui::{backend::TestBackend, Terminal};
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal.draw(|f| ui(f, app)).unwrap();
    let cells = &terminal.backend().buffer().content;
    let rows = cells.chunks(usize::from(width));
    let rows = rows.map(|row| row.iter().map(|cell| cell.symbol()).collect::<String>());
    rows.collect::<Vec<_>>().join("\n")
}

#[test]
fn chats_can_have_more_lines_than_fit_in_16_bits() {
    let mut app = create_test_app();
    app.ui.markdown_enabled = false;
    let text: String = (0..70_000).map(|line| format!("line {line}\n")).collect();
    let message =
        crate::core::message::Message::new(crate::core::message::TranscriptRole::Assistant, text);
    app.ui.messages.push_back(message);
    app.ui.scroll_to_bottom_view(16, 80);
    let bottom = screen(&mut app, 80, 21);
    assert!(bottom.contains("line 69999"), "{bottom}");
    app.ui.page_up(16);
    let above = screen(&mut app, 80, 21);
    assert!(above.contains("line 69980"), "{above}");
}

#[test]
fn permission_note_moves_the_lines_after_it() {
    use crate::app::ui_state::ToolPromptRequest;
    use crate::core::message::{Message, TranscriptRole};
    let mut app = create_test_app();
    for name in ["first", "second", "third"] {
        let message = Message::new(TranscriptRole::ToolCall, name);
        app.ui.messages.push_back(message);
    }
    app.ui.start_tool_prompt(ToolPromptRequest {
        server_id: "alpha".into(),
        server_name: "Alpha".into(),
        tool_name: "second".into(),
        display_name: None,
        args_summary: String::new(),
        raw_arguments: String::new(),
        batch_index: 1,
        hint: None,
    });
    let all = screen(&mut app, 60, 20);
    let mut previous = 0;
    for part in ["first", "second", "(waiting for permission)", "third"] {
        let position = all.find(part).unwrap_or_else(|| panic!("{part}: {all}"));
        assert!(position > previous, "{part}: {all}");
        previous = position;
    }

    // A small window shows a part of the same lines at each position.
    let all: Vec<&str> = all.lines().skip(1).collect();
    let max_scroll = app.ui.calculate_max_scroll_offset(4, 60);
    assert!(max_scroll > 1);
    for offset in 0..=max_scroll {
        app.ui.scroll_offset = offset;
        let part = screen(&mut app, 60, 8);
        let part: Vec<&str> = part.lines().skip(1).take(4).collect();
        assert_eq!(part, all[offset..offset + 4], "at {offset}");
    }
}

#[test]
fn progress_of_tool_calls_is_next_to_the_activity() {
    use crate::core::tool_call::ToolCallRequest;
    let mut app = create_test_app();
    let server = crate::utils::test_utils::test_mcp_server("alpha");
    app.config.mcp_servers.push(server);
    app.mcp = crate::mcp::client::McpClientManager::from_config(&app.config);
    app.session.tool_pipeline.active_tool_request = Some(ToolCallRequest {
        server_id: "alpha".into(),
        tool_name: "index".into(),
        arguments: None,
        raw_arguments: String::new(),
        tool_call_id: None,
    });
    app.begin_mcp_operation();
    let reports = app.mcp.server("alpha").unwrap().progress.clone();
    let _call = reports.track(&rust_mcp_schema::RequestId::Integer(1));
    let mut title = |report: serde_json::Value, width: u16| {
        let mut params = serde_json::json!({"progressToken": 1});
        let fields = report.as_object().unwrap().clone();
        params.as_object_mut().unwrap().extend(fields);
        reports.report(&serde_json::from_value(params).unwrap());
        let screen = screen(&mut app, width, 12);
        let start = screen.find("Message ").expect("title") + "Message".len();
        screen[start..].lines().next().unwrap().to_owned()
    };

    let report = serde_json::json!({"progress": 3, "total": 10, "message": "Indexing files"});
    assert!(title(report.clone(), 100).contains(" [MCP 3/10: Indexing files]"));
    assert!(title(report.clone(), 36).contains(" [MCP 3/10: Inde"));
    assert!(title(report.clone(), 36).contains("…]"));
    assert!(title(report.clone(), 26).contains(" [MCP 3/10]"));
    assert!(title(report, 20).contains(" [MCP]"));
    assert!(title(serde_json::json!({"progress": 4}), 100).contains(" [MCP]"));
}

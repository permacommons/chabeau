use std::error::Error;
use std::time::Instant;

use ratatui::crossterm::event::{self, KeyCode};

use crate::core::app::ui_state::{EditSelectTarget, FilePromptKind};
use crate::core::app::{
    AppActionContext, AppActionDispatcher, CommandAction, ComposeAction, FilePromptAction,
    InputAction, McpPromptAction, PickerAction, StatusAction, StreamingAction,
};
use crate::core::chat_stream::ChatStreamService;
use crate::utils::editor::ExternalEditorOutcome;

use super::keybindings::{
    scroll_block_into_view, wrap_next_index, wrap_previous_index, KeyLoopAction,
};
use super::AppHandle;

fn default_image_filename(images: &[crate::core::image::ImageAttachment]) -> String {
    let extension = images
        .first()
        .map(|image| crate::core::image::extension_for_mime(&image.mime_type))
        .unwrap_or("png");
    format!(
        "chabeau-image-{}.{}",
        chrono::Utc::now().format("%Y-%m-%d-%H%M%S"),
        extension
    )
}

pub fn language_to_extension(lang: Option<&str>) -> &'static str {
    if let Some(l) = lang {
        let l = l.trim().to_ascii_lowercase();
        return match l.as_str() {
            "rs" | "rust" => "rs",
            "py" | "python" => "py",
            "sh" | "bash" | "zsh" => "sh",
            "js" | "javascript" => "js",
            "ts" | "typescript" => "ts",
            "json" => "json",
            "yaml" | "yml" => "yml",
            "toml" => "toml",
            "md" | "markdown" => "md",
            "go" => "go",
            "java" => "java",
            "c" => "c",
            "cpp" | "c++" | "cc" | "cxx" => "cpp",
            "html" => "html",
            "css" => "css",
            "sql" => "sql",
            _ => "txt",
        };
    }
    "txt"
}

pub async fn handle_edit_select_mode_event(
    app: &AppHandle,
    key: &event::KeyEvent,
    term_width: u16,
    term_height: u16,
) -> bool {
    app.update(|app| {
        if !app.ui.in_edit_select_mode() {
            return false;
        }

        let Some(target) = app.ui.edit_select_target() else {
            return false;
        };

        match key.code {
            KeyCode::Esc => {
                app.ui.exit_edit_select_mode();
                true
            }
            KeyCode::Up | KeyCode::Char('k') => {
                match target {
                    EditSelectTarget::User => {
                        if let Some(current) = app.ui.selected_user_message_index() {
                            let prev = {
                                let ui = &app.ui;
                                ui.prev_user_message_index(current)
                                    .or_else(|| ui.last_user_message_index())
                            };
                            if let Some(prev) = prev {
                                app.ui.set_selected_user_message_index(prev);
                                app.conversation().scroll_index_into_view(
                                    prev,
                                    term_width,
                                    term_height,
                                );
                            }
                        } else if let Some(last) = app.ui.last_user_message_index() {
                            app.ui.set_selected_user_message_index(last);
                        }
                    }
                    EditSelectTarget::Assistant => {
                        if let Some(current) = app.ui.selected_assistant_message_index() {
                            let prev = {
                                let ui = &app.ui;
                                ui.prev_assistant_message_index(current)
                                    .or_else(|| ui.last_assistant_message_index())
                            };
                            if let Some(prev) = prev {
                                app.ui.set_selected_assistant_message_index(prev);
                                app.conversation().scroll_index_into_view(
                                    prev,
                                    term_width,
                                    term_height,
                                );
                            }
                        } else if let Some(last) = app.ui.last_assistant_message_index() {
                            app.ui.set_selected_assistant_message_index(last);
                        }
                    }
                }
                true
            }

            KeyCode::Down | KeyCode::Char('j') => {
                match target {
                    EditSelectTarget::User => {
                        if let Some(current) = app.ui.selected_user_message_index() {
                            let next = {
                                let ui = &app.ui;
                                ui.next_user_message_index(current)
                                    .or_else(|| ui.first_user_message_index())
                            };
                            if let Some(next) = next {
                                app.ui.set_selected_user_message_index(next);
                                app.conversation().scroll_index_into_view(
                                    next,
                                    term_width,
                                    term_height,
                                );
                            }
                        } else if let Some(last) = app.ui.last_user_message_index() {
                            app.ui.set_selected_user_message_index(last);
                        }
                    }
                    EditSelectTarget::Assistant => {
                        if let Some(current) = app.ui.selected_assistant_message_index() {
                            let next = {
                                let ui = &app.ui;
                                ui.next_assistant_message_index(current)
                                    .or_else(|| ui.first_assistant_message_index())
                            };
                            if let Some(next) = next {
                                app.ui.set_selected_assistant_message_index(next);
                                app.conversation().scroll_index_into_view(
                                    next,
                                    term_width,
                                    term_height,
                                );
                            }
                        } else if let Some(last) = app.ui.last_assistant_message_index() {
                            app.ui.set_selected_assistant_message_index(last);
                        }
                    }
                }
                true
            }
            KeyCode::Enter => {
                let idx_opt = match target {
                    EditSelectTarget::User => app.ui.selected_user_message_index(),
                    EditSelectTarget::Assistant => app.ui.selected_assistant_message_index(),
                };

                if let Some(idx) = idx_opt {
                    if idx < app.ui.messages.len() {
                        let role_matches = match target {
                            EditSelectTarget::User => app.ui.messages[idx].is_user(),
                            EditSelectTarget::Assistant => app.ui.messages[idx].is_assistant(),
                        };

                        if role_matches {
                            let content = app.ui.messages[idx].content.clone();
                            {
                                let mut conversation = app.conversation();
                                conversation.cancel_current_stream();
                            }
                            app.end_tool_operation_if_active();
                            app.session.tool_pipeline.reset();
                            app.session.tool_pipeline.prune_from_index(idx);
                            if app
                                .session
                                .active_assistant_message_index
                                .is_some_and(|active| active >= idx)
                            {
                                app.session.active_assistant_message_index = None;
                            }
                            app.ui.messages.truncate(idx);
                            app.invalidate_prewrap_cache();
                            let user_display_name = app.persona_manager.get_display_name();
                            let _ = app.session.logging.rewrite_log_without_last_response(
                                &app.ui.messages,
                                &user_display_name,
                            );
                            match target {
                                EditSelectTarget::User => {
                                    app.ui.set_input_text(content);
                                }
                                EditSelectTarget::Assistant => {
                                    app.ui.set_input_text_for_assistant_edit(content);
                                }
                            }
                            app.ui.exit_edit_select_mode();
                            app.ui.focus_input();
                            let input_area_height = app.ui.calculate_input_area_height(term_width);
                            {
                                let mut conversation = app.conversation();
                                let available_height = conversation
                                    .calculate_available_height(term_height, input_area_height);
                                conversation.update_scroll_position(available_height, term_width);
                            }
                        }
                    }
                }
                true
            }
            KeyCode::Char('E') | KeyCode::Char('e') => {
                let idx_opt = match target {
                    EditSelectTarget::User => app.ui.selected_user_message_index(),
                    EditSelectTarget::Assistant => app.ui.selected_assistant_message_index(),
                };

                if let Some(idx) = idx_opt {
                    if idx < app.ui.messages.len() {
                        let role_matches = match target {
                            EditSelectTarget::User => app.ui.messages[idx].is_user(),
                            EditSelectTarget::Assistant => app.ui.messages[idx].is_assistant(),
                        };

                        if role_matches {
                            let content = app.ui.messages[idx].content.clone();
                            app.ui.set_input_text(content);
                            app.ui.start_in_place_edit(idx);
                            app.ui.exit_edit_select_mode();
                        }
                    }
                }
                true
            }
            KeyCode::Delete => {
                let idx_opt = match target {
                    EditSelectTarget::User => app.ui.selected_user_message_index(),
                    EditSelectTarget::Assistant => app.ui.selected_assistant_message_index(),
                };

                if let Some(idx) = idx_opt {
                    if idx < app.ui.messages.len() {
                        let role_matches = match target {
                            EditSelectTarget::User => app.ui.messages[idx].is_user(),
                            EditSelectTarget::Assistant => app.ui.messages[idx].is_assistant(),
                        };

                        if role_matches {
                            {
                                let mut conversation = app.conversation();
                                conversation.cancel_current_stream();
                            }
                            app.end_tool_operation_if_active();
                            app.session.tool_pipeline.reset();
                            app.session.tool_pipeline.prune_from_index(idx);
                            if app
                                .session
                                .active_assistant_message_index
                                .is_some_and(|active| active >= idx)
                            {
                                app.session.active_assistant_message_index = None;
                            }
                            app.ui.messages.truncate(idx);
                            app.invalidate_prewrap_cache();
                            let user_display_name = app.persona_manager.get_display_name();
                            let _ = app.session.logging.rewrite_log_without_last_response(
                                &app.ui.messages,
                                &user_display_name,
                            );
                            app.ui.exit_edit_select_mode();
                            let input_area_height = app.ui.calculate_input_area_height(term_width);
                            {
                                let mut conversation = app.conversation();
                                let available_height = conversation
                                    .calculate_available_height(term_height, input_area_height);
                                conversation.update_scroll_position(available_height, term_width);
                            }
                        }
                    }
                }
                true
            }
            KeyCode::Char('c') | KeyCode::Char('C') => {
                if matches!(target, EditSelectTarget::User) {
                    if let Some(idx) = app.ui.selected_user_message_index() {
                        if let Some(message) = app.ui.messages.get(idx) {
                            if message.is_user() {
                                match crate::utils::clipboard::copy_to_clipboard(&message.content) {
                                    Ok(()) => app.conversation().set_status("Copied message"),
                                    Err(_e) => app.conversation().set_status("Clipboard error"),
                                }
                            }
                        }
                    }
                }
                true
            }
            KeyCode::Char('s') | KeyCode::Char('S') => {
                let idx_opt = match target {
                    EditSelectTarget::User => app.ui.selected_user_message_index(),
                    EditSelectTarget::Assistant => app.ui.selected_assistant_message_index(),
                };
                let Some(idx) = idx_opt else {
                    return true;
                };
                let Some(message) = app.ui.messages.get(idx) else {
                    return true;
                };
                let role_matches = match target {
                    EditSelectTarget::User => message.is_user(),
                    EditSelectTarget::Assistant => message.is_assistant(),
                };
                if !role_matches {
                    return true;
                }
                let images = app.ui.assistant_turn_images(idx);
                if images.is_empty() {
                    app.conversation()
                        .set_status("Selected message has no images");
                    return true;
                }

                let filename = default_image_filename(&images);
                let output_paths = crate::core::image::image_output_paths(&filename, images.len());
                if output_paths
                    .iter()
                    .any(|path| std::path::Path::new(path).exists())
                {
                    app.conversation().set_status("File already exists.");
                    app.ui.start_file_prompt_save_image(filename, images);
                } else {
                    match crate::core::image::save_images_to_files(&filename, &images, false) {
                        Ok(saved_paths) => {
                            let status = if saved_paths.len() == 1 {
                                format!("Saved to {}", saved_paths[0])
                            } else {
                                format!(
                                    "Saved {} images: {}",
                                    saved_paths.len(),
                                    saved_paths.join(", ")
                                )
                            };
                            app.conversation().set_status(status);
                        }
                        Err(crate::core::image::SaveImageError::AlreadyExists) => {
                            app.conversation().set_status("File already exists.");
                        }
                        Err(crate::core::image::SaveImageError::InvalidImage(error)) => {
                            app.conversation()
                                .set_status(format!("Image error: {}", error));
                        }
                        Err(crate::core::image::SaveImageError::Io(error)) => {
                            app.conversation()
                                .set_status(format!("Error saving image: {}", error));
                        }
                    }
                }
                app.ui.exit_edit_select_mode();
                app.ui.auto_scroll = true;
                let input_area_height = app.ui.calculate_input_area_height(term_width);
                {
                    let mut conversation = app.conversation();
                    let available_height =
                        conversation.calculate_available_height(term_height, input_area_height);
                    conversation.update_scroll_position(available_height, term_width);
                }
                true
            }
            _ => false,
        }
    })
    .await
}

pub async fn handle_block_select_mode_event(
    app: &AppHandle,
    key: &event::KeyEvent,
    term_width: u16,
    term_height: u16,
) -> bool {
    app.update(|app| {
        if !app.ui.in_block_select_mode() {
            return false;
        }

        match key.code {
            KeyCode::Esc => {
                app.ui.exit_block_select_mode();
                true
            }
            KeyCode::Up | KeyCode::Char('k') => {
                // Query cached metadata instead of recomputing
                let metadata = app.get_prewrapped_span_metadata_cached(term_width);
                let blocks = crate::ui::span::extract_code_blocks(metadata);

                if let Some(cur) = app.ui.selected_block_index() {
                    let total = blocks.len();
                    if let Some(next) = wrap_previous_index(cur, total) {
                        app.ui.set_selected_block_index(next);
                        if let Some(block) = blocks.get(next) {
                            scroll_block_into_view(app, term_width, term_height, block.start_line);
                        }
                    }
                } else if !blocks.is_empty() {
                    app.ui.set_selected_block_index(0);
                }
                true
            }
            KeyCode::Down | KeyCode::Char('j') => {
                // Query cached metadata instead of recomputing
                let metadata = app.get_prewrapped_span_metadata_cached(term_width);
                let blocks = crate::ui::span::extract_code_blocks(metadata);

                if let Some(cur) = app.ui.selected_block_index() {
                    let total = blocks.len();
                    if let Some(next) = wrap_next_index(cur, total) {
                        app.ui.set_selected_block_index(next);
                        if let Some(block) = blocks.get(next) {
                            scroll_block_into_view(app, term_width, term_height, block.start_line);
                        }
                    }
                } else if !blocks.is_empty() {
                    app.ui.set_selected_block_index(0);
                }
                true
            }

            KeyCode::Char('c') | KeyCode::Char('C') => {
                let cur = app.ui.selected_block_index();
                if let Some(cur) = cur {
                    // Populate cache
                    let _ = app.get_prewrapped_span_metadata_cached(term_width);
                    // Extract content from cache
                    let content = app.ui.prewrap_cache.as_ref().and_then(|cache| {
                        crate::ui::span::extract_code_block_content(
                            &cache.lines,
                            &cache.span_metadata,
                            cur,
                        )
                    });
                    if let Some(content) = content {
                        match crate::utils::clipboard::copy_to_clipboard(&content) {
                            Ok(()) => app.conversation().set_status("Copied code block"),
                            Err(_e) => app.conversation().set_status("Clipboard error"),
                        }
                        app.ui.exit_block_select_mode();
                        app.ui.auto_scroll = true;
                        let input_area_height = app.ui.calculate_input_area_height(term_width);
                        {
                            let mut conversation = app.conversation();
                            let available_height = conversation
                                .calculate_available_height(term_height, input_area_height);
                            conversation.update_scroll_position(available_height, term_width);
                        }
                    }
                }
                true
            }
            KeyCode::Char('s') | KeyCode::Char('S') => {
                let cur = app.ui.selected_block_index();
                if let Some(cur) = cur {
                    // Populate cache
                    let _ = app.get_prewrapped_span_metadata_cached(term_width);
                    // Extract from cache
                    let result = app.ui.prewrap_cache.as_ref().and_then(|cache| {
                        let blocks = crate::ui::span::extract_code_blocks(&cache.span_metadata);
                        let block = blocks.get(cur).cloned()?;
                        let content = crate::ui::span::extract_code_block_content(
                            &cache.lines,
                            &cache.span_metadata,
                            cur,
                        )?;
                        Some((block, content))
                    });
                    if let Some((block, content)) = result {
                        use chrono::Utc;
                        use std::fs;
                        let date = Utc::now().format("%Y-%m-%d");
                        let ext = language_to_extension(block.language.as_deref());
                        let filename = format!("chabeau-block-{}.{}", date, ext);
                        if std::path::Path::new(&filename).exists() {
                            app.conversation().set_status("File already exists.");
                            app.ui.start_file_prompt_save_block(filename, content);
                        } else {
                            match fs::write(&filename, &content) {
                                Ok(()) => app
                                    .conversation()
                                    .set_status(format!("Saved to {}", filename)),
                                Err(_e) => app.conversation().set_status("Error saving code block"),
                            }
                        }
                        app.ui.exit_block_select_mode();
                        app.ui.auto_scroll = true;
                        let input_area_height = app.ui.calculate_input_area_height(term_width);
                        {
                            let mut conversation = app.conversation();
                            let available_height = conversation
                                .calculate_available_height(term_height, input_area_height);
                            conversation.update_scroll_position(available_height, term_width);
                        }
                    }
                }
                true
            }
            _ => false,
        }
    })
    .await
}

fn picker_page_lines(term_height: u16) -> usize {
    term_height.saturating_sub(8).max(1) as usize
}

pub async fn handle_picker_key_event(
    app: &AppHandle,
    dispatcher: &AppActionDispatcher,
    key: &event::KeyEvent,
    term_width: u16,
    term_height: u16,
) {
    let mut actions = Vec::new();

    let inspect_active = app.read(|app| app.inspect_state().is_some()).await;

    if inspect_active {
        let page_lines = picker_page_lines(term_height) as i32;
        match key.code {
            event::KeyCode::Esc => actions.push(PickerAction::PickerEscape),
            event::KeyCode::Up => actions.push(PickerAction::PickerInspectScroll { lines: -1 }),
            event::KeyCode::Down => actions.push(PickerAction::PickerInspectScroll { lines: 1 }),
            event::KeyCode::PageUp => {
                actions.push(PickerAction::PickerInspectScroll { lines: -page_lines })
            }
            event::KeyCode::PageDown => {
                actions.push(PickerAction::PickerInspectScroll { lines: page_lines })
            }
            event::KeyCode::Home => actions.push(PickerAction::PickerInspectScrollToStart),
            event::KeyCode::End => actions.push(PickerAction::PickerInspectScrollToEnd),
            _ => {}
        }
    } else {
        match key.code {
            event::KeyCode::Esc => actions.push(PickerAction::PickerEscape),
            event::KeyCode::Up => actions.push(PickerAction::PickerMoveUp),
            event::KeyCode::Down => actions.push(PickerAction::PickerMoveDown),
            event::KeyCode::Char('k') => actions.push(PickerAction::PickerMoveUp),
            event::KeyCode::Char('j') if key.modifiers.contains(event::KeyModifiers::CONTROL) => {
                actions.push(PickerAction::PickerApplySelection { persistent: true });
            }
            event::KeyCode::Char('j') => actions.push(PickerAction::PickerMoveDown),
            event::KeyCode::PageUp => actions.push(PickerAction::PickerMovePageUp {
                page_lines: picker_page_lines(term_height),
            }),
            event::KeyCode::PageDown => actions.push(PickerAction::PickerMovePageDown {
                page_lines: picker_page_lines(term_height),
            }),
            event::KeyCode::Home => actions.push(PickerAction::PickerMoveToStart),
            event::KeyCode::End => actions.push(PickerAction::PickerMoveToEnd),
            event::KeyCode::F(6) => actions.push(PickerAction::PickerCycleSortMode),
            event::KeyCode::Enter => {
                let persistent = key.modifiers.contains(event::KeyModifiers::ALT);
                actions.push(PickerAction::PickerApplySelection { persistent });
            }
            event::KeyCode::Delete => actions.push(PickerAction::PickerUnsetDefault),
            event::KeyCode::Backspace => actions.push(PickerAction::PickerBackspace),
            event::KeyCode::Char('o') if key.modifiers.contains(event::KeyModifiers::CONTROL) => {
                actions.push(PickerAction::PickerInspectSelection);
            }
            event::KeyCode::Char(' ') if !key.modifiers.contains(event::KeyModifiers::CONTROL) => {
                actions.push(PickerAction::PickerToggleSelection);
            }
            event::KeyCode::Char(c) if !key.modifiers.contains(event::KeyModifiers::CONTROL) => {
                actions.push(PickerAction::PickerTypeChar { ch: c });
            }
            _ => {}
        }
    }

    if !actions.is_empty() {
        dispatcher.dispatch_picker_many(
            actions,
            AppActionContext {
                term_width,
                term_height,
            },
        );
    }
}

pub fn dispatch_external_editor_outcome(
    dispatcher: &AppActionDispatcher,
    outcome: ExternalEditorOutcome,
    term_size: ratatui::prelude::Size,
) {
    let mut input_actions: Vec<InputAction> = Vec::new();
    if let Some(status) = outcome.status {
        input_actions.push(InputAction::Status(StatusAction::SetStatus {
            message: status,
        }));
    }
    if outcome.clear_input {
        input_actions.push(InputAction::Compose(ComposeAction::ClearInput));
    }

    let ctx = AppActionContext {
        term_width: term_size.width,
        term_height: term_size.height,
    };

    if !input_actions.is_empty() {
        dispatcher.dispatch_input_many(input_actions, ctx);
    }

    if let Some(message) = outcome.message {
        dispatcher.dispatch_input_many(
            [InputAction::Command(CommandAction::ProcessCommand {
                input: message,
            })],
            ctx,
        );
    }
}

pub async fn process_input_submission(
    dispatcher: &AppActionDispatcher,
    app: &AppHandle,
    term_width: u16,
    term_height: u16,
) {
    let (input_text, editing_assistant) = app
        .read(|app| {
            let text = app.ui.get_input_text().to_string();
            let editing = app.ui.is_editing_assistant_message();
            if text.trim().is_empty() {
                (None, editing)
            } else {
                (Some(text), editing)
            }
        })
        .await;

    let Some(input_text) = input_text else {
        return;
    };

    let ctx = AppActionContext {
        term_width,
        term_height,
    };

    if editing_assistant {
        dispatcher.dispatch_input_many(
            [
                InputAction::Command(CommandAction::CompleteAssistantEdit {
                    content: input_text,
                }),
                InputAction::Compose(ComposeAction::ClearInput),
            ],
            ctx,
        );
        return;
    }

    dispatcher.dispatch_input_many(
        [
            InputAction::Compose(ComposeAction::ClearInput),
            InputAction::Command(CommandAction::ProcessCommand { input: input_text }),
        ],
        ctx,
    );
}

pub async fn handle_enter_key(
    dispatcher: &AppActionDispatcher,
    app: &AppHandle,
    key: &event::KeyEvent,
    term_width: u16,
    term_height: u16,
    _stream_service: &ChatStreamService,
) -> Result<Option<KeyLoopAction>, Box<dyn Error>> {
    let modifiers = key.modifiers;

    let mcp_prompt_action = app
        .read(|app| {
            app.ui
                .mcp_prompt_input()
                .map(|_| app.ui.get_input_text().to_string())
        })
        .await;

    if let Some(value) = mcp_prompt_action {
        let ctx = AppActionContext {
            term_width,
            term_height,
        };
        dispatcher.dispatch_many([McpPromptAction::CompleteArg { value }], ctx);
        return Ok(Some(KeyLoopAction::Continue));
    }

    let file_prompt_action = app
        .read(|app| {
            app.ui.file_prompt().cloned().map(|prompt| {
                let filename = app.ui.get_input_text().trim().to_string();
                let overwrite = modifiers.contains(event::KeyModifiers::ALT);
                (prompt, filename, overwrite)
            })
        })
        .await;

    if let Some((prompt, filename, overwrite)) = file_prompt_action {
        if filename.is_empty() {
            return Ok(Some(KeyLoopAction::Continue));
        }

        let ctx = AppActionContext {
            term_width,
            term_height,
        };

        match prompt.kind {
            FilePromptKind::Dump => {
                dispatcher.dispatch_many(
                    [FilePromptAction::CompleteDump {
                        filename,
                        overwrite,
                    }],
                    ctx,
                );
            }
            FilePromptKind::SaveCodeBlock => {
                if let Some(content) = prompt.content {
                    dispatcher.dispatch_many(
                        [FilePromptAction::CompleteSaveBlock {
                            filename,
                            content,
                            overwrite,
                        }],
                        ctx,
                    );
                }
            }
            FilePromptKind::SaveImage => {
                if !prompt.images.is_empty() {
                    dispatcher.dispatch_many(
                        [FilePromptAction::CompleteSaveImage {
                            filename,
                            images: prompt.images,
                            overwrite,
                        }],
                        ctx,
                    );
                }
            }
        }

        return Ok(Some(KeyLoopAction::Continue));
    }

    let should_insert_newline = app
        .read(|app| {
            let compose = app.ui.compose_mode;
            let alt = modifiers.contains(event::KeyModifiers::ALT);
            if compose {
                !alt
            } else {
                alt
            }
        })
        .await;

    if should_insert_newline {
        app.update(|app| {
            app.ui.apply_textarea_edit_and_recompute(term_width, |ta| {
                ta.insert_str("\n");
            });
        })
        .await;
        return Ok(Some(KeyLoopAction::Continue));
    }

    let should_send_without_tools = app
        .read(|app| {
            app.session.mcp_init.in_progress
                && app.session.mcp_init.deferred_message.is_some()
                && app.ui.get_input_text().trim().is_empty()
        })
        .await;

    if should_send_without_tools {
        dispatcher.dispatch_many(
            [StreamingAction::McpSendPendingWithoutTools],
            AppActionContext {
                term_width,
                term_height,
            },
        );
        return Ok(Some(KeyLoopAction::Continue));
    }

    let in_place_edit = app
        .read(|app| {
            app.ui
                .in_place_edit_index()
                .map(|idx| (idx, app.ui.get_input_text().to_string()))
        })
        .await;

    if let Some((idx, new_text)) = in_place_edit {
        dispatcher.dispatch_input_many(
            [
                InputAction::Command(CommandAction::CompleteInPlaceEdit {
                    index: idx,
                    new_text,
                }),
                InputAction::Compose(ComposeAction::ClearInput),
            ],
            AppActionContext {
                term_width,
                term_height,
            },
        );
        return Ok(Some(KeyLoopAction::Continue));
    }

    process_input_submission(dispatcher, app, term_width, term_height).await;

    Ok(Some(KeyLoopAction::Continue))
}

pub async fn handle_ctrl_j_shortcut(
    dispatcher: &AppActionDispatcher,
    app: &AppHandle,
    term_width: u16,
    term_height: u16,
    _stream_service: &ChatStreamService,
    last_input_layout_update: &mut Instant,
) -> Result<Option<KeyLoopAction>, Box<dyn Error>> {
    let send_now = app
        .read(|app| app.ui.compose_mode && app.ui.file_prompt().is_none())
        .await;

    if !send_now {
        app.update(|app| {
            app.ui.apply_textarea_edit_and_recompute(term_width, |ta| {
                ta.insert_str("\n");
            });
        })
        .await;
        *last_input_layout_update = Instant::now();
        return Ok(Some(KeyLoopAction::Continue));
    }

    let should_send_without_tools = app
        .read(|app| {
            app.session.mcp_init.in_progress
                && app.session.mcp_init.deferred_message.is_some()
                && app.ui.get_input_text().trim().is_empty()
        })
        .await;

    if should_send_without_tools {
        dispatcher.dispatch_many(
            [StreamingAction::McpSendPendingWithoutTools],
            AppActionContext {
                term_width,
                term_height,
            },
        );
        return Ok(Some(KeyLoopAction::Continue));
    }

    process_input_submission(dispatcher, app, term_width, term_height).await;
    Ok(Some(KeyLoopAction::Continue))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::app::actions::{
        apply_actions, AppAction, AppActionDispatcher, AppActionEnvelope, AppCommand, InputAction,
        PromptAction,
    };
    use crate::core::chat_stream::ChatStreamService;
    use crate::core::message::{Message, TranscriptRole};
    use crate::ui::theme::Theme;
    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use std::sync::Arc;
    use tokio::runtime::Runtime;
    use tokio::sync::{mpsc, Mutex};

    static IMAGE_SAVE_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    struct TestFileCleanup(Vec<std::path::PathBuf>);

    impl Drop for TestFileCleanup {
        fn drop(&mut self) {
            for path in &self.0 {
                let _ = std::fs::remove_file(path);
            }
        }
    }

    fn setup_app() -> AppHandle {
        let app = crate::core::app::App::new_test_app(Theme::dark_default(), true, true);
        AppHandle::new(Arc::new(Mutex::new(app)))
    }

    fn dispatcher() -> (
        AppActionDispatcher,
        mpsc::UnboundedReceiver<AppActionEnvelope>,
    ) {
        let (tx, rx) = mpsc::unbounded_channel();
        (AppActionDispatcher::new(tx), rx)
    }

    #[test]
    fn language_extension_detection() {
        assert_eq!(language_to_extension(Some("rs")), "rs");
        assert_eq!(language_to_extension(Some("unknown")), "txt");
        assert_eq!(language_to_extension(None), "txt");
    }

    #[test]
    fn enter_key_dispatches_process_command_action() {
        let runtime = Runtime::new().expect("runtime");
        runtime.block_on(async {
            let handle = setup_app();
            handle
                .update(|app| {
                    app.ui.set_input_text("hello".into());
                })
                .await;

            let (dispatcher, mut rx) = dispatcher();
            let (stream_service, _rx) = ChatStreamService::new();
            let key = KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE);

            let result = handle_enter_key(&dispatcher, &handle, &key, 80, 24, &stream_service)
                .await
                .expect("enter result");
            assert_eq!(result, Some(KeyLoopAction::Continue));

            let envelopes: Vec<_> = std::iter::from_fn(|| rx.try_recv().ok()).collect();
            assert_eq!(envelopes.len(), 2);
            assert!(matches!(
                envelopes[0].action,
                AppAction::Input(InputAction::Compose(ComposeAction::ClearInput))
            ));
            match &envelopes[1].action {
                AppAction::Input(InputAction::Command(CommandAction::ProcessCommand { input })) => {
                    assert_eq!(input, "hello")
                }
                _ => panic!("unexpected action"),
            }

            let commands = handle.update(|app| apply_actions(app, envelopes)).await;
            assert_eq!(commands.len(), 1);
            assert!(matches!(commands[0], AppCommand::SpawnStream(_)));
        });
    }

    #[test]
    fn enter_key_completes_file_prompt_dump() {
        let runtime = Runtime::new().expect("runtime");
        runtime.block_on(async {
            let handle = setup_app();
            handle
                .update(|app| {
                    app.ui.start_file_prompt_dump("dump.txt".into());
                    app.ui.set_input_text("dump.txt".into());
                })
                .await;

            let (dispatcher, mut rx) = dispatcher();
            let (stream_service, _rx) = ChatStreamService::new();
            let key = KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE);

            let result = handle_enter_key(&dispatcher, &handle, &key, 80, 24, &stream_service)
                .await
                .expect("enter result");
            assert_eq!(result, Some(KeyLoopAction::Continue));

            let envelopes: Vec<_> = std::iter::from_fn(|| rx.try_recv().ok()).collect();
            assert_eq!(envelopes.len(), 1);
            match &envelopes[0].action {
                AppAction::Prompt(PromptAction::File(FilePromptAction::CompleteDump {
                    filename,
                    ..
                })) => assert_eq!(filename, "dump.txt"),
                _ => panic!("unexpected action"),
            }
        });
    }

    #[test]
    fn edit_select_enter_refocuses_input() {
        let runtime = Runtime::new().expect("runtime");
        runtime.block_on(async {
            let handle = setup_app();
            handle
                .update(|app| {
                    app.ui.messages.push_back(Message {
                        images: Vec::new(),
                        role: TranscriptRole::User,
                        content: "rewrite me".into(),
                    });
                    app.ui.enter_edit_select_mode(EditSelectTarget::User);
                })
                .await;

            let key = KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE);
            let handled = handle_edit_select_mode_event(&handle, &key, 80, 24).await;
            assert!(handled);

            let (input_text, focus_is_input, in_edit_select) = handle
                .read(|app| {
                    (
                        app.ui.get_input_text().to_string(),
                        app.ui.is_input_focused(),
                        app.ui.in_edit_select_mode(),
                    )
                })
                .await;

            assert_eq!(input_text, "rewrite me");
            assert!(focus_is_input);
            assert!(!in_edit_select);
        });
    }

    #[test]
    fn assistant_edit_select_enter_loads_message_into_input() {
        let runtime = Runtime::new().expect("runtime");
        runtime.block_on(async {
            let handle = setup_app();
            handle
                .update(|app| {
                    app.ui.messages.push_back(Message {
                        images: Vec::new(),
                        role: TranscriptRole::User,
                        content: "keep".into(),
                    });
                    app.ui.messages.push_back(Message {
                        images: Vec::new(),
                        role: TranscriptRole::Assistant,
                        content: "adjust me".into(),
                    });
                    app.session.active_assistant_message_index = Some(1);
                    app.ui.enter_edit_select_mode(EditSelectTarget::Assistant);
                })
                .await;

            let key = KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE);
            let handled = handle_edit_select_mode_event(&handle, &key, 80, 24).await;
            assert!(handled);

            let (input_text, edit_flag, remaining_messages, active_index) = handle
                .read(|app| {
                    (
                        app.ui.get_input_text().to_string(),
                        app.ui.is_editing_assistant_message(),
                        app.ui.messages.len(),
                        app.session.active_assistant_message_index,
                    )
                })
                .await;

            assert_eq!(input_text, "adjust me");
            assert!(edit_flag);
            assert_eq!(remaining_messages, 1);
            assert!(active_index.is_none());
        });
    }

    #[test]
    fn assistant_edit_select_delete_truncates_without_flag() {
        let runtime = Runtime::new().expect("runtime");
        runtime.block_on(async {
            let handle = setup_app();
            handle
                .update(|app| {
                    app.ui.messages.push_back(Message {
                        images: Vec::new(),
                        role: TranscriptRole::Assistant,
                        content: "to remove".into(),
                    });
                    app.ui.messages.push_back(Message {
                        images: Vec::new(),
                        role: TranscriptRole::User,
                        content: "later".into(),
                    });
                    app.session.active_assistant_message_index = Some(0);
                    app.session.tool_pipeline.active_tool_request =
                        Some(crate::core::app::session::ToolCallRequest {
                            server_id: "alpha".to_string(),
                            tool_name: "lookup".to_string(),
                            arguments: None,
                            raw_arguments: "{\"q\":\"stale\"}".to_string(),
                            tool_call_id: Some("call-stale".to_string()),
                        });
                    app.session.tool_pipeline.pending_sampling_queue.push_back(
                        crate::core::app::session::McpSamplingRequest {
                            server_id: "alpha".to_string(),
                            request: rust_mcp_schema::CreateMessageRequest::new(
                                rust_mcp_schema::RequestId::Integer(1),
                                rust_mcp_schema::CreateMessageRequestParams {
                                    include_context: None,
                                    max_tokens: 8,
                                    messages: vec![],
                                    meta: None,
                                    metadata: None,
                                    model_preferences: None,
                                    stop_sequences: vec![],
                                    system_prompt: None,
                                    task: None,
                                    temperature: None,
                                    tool_choice: None,
                                    tools: vec![],
                                },
                            ),
                            messages: vec![],
                        },
                    );
                    app.ui.enter_edit_select_mode(EditSelectTarget::Assistant);
                })
                .await;

            let key = KeyEvent::new(KeyCode::Delete, KeyModifiers::NONE);
            let handled = handle_edit_select_mode_event(&handle, &key, 80, 24).await;
            assert!(handled);

            let (message_count, edit_flag, active_index, active_tool, pending_sampling) = handle
                .read(|app| {
                    (
                        app.ui.messages.len(),
                        app.ui.is_editing_assistant_message(),
                        app.session.active_assistant_message_index,
                        app.session.tool_pipeline.active_tool_request.is_some(),
                        app.session.tool_pipeline.pending_sampling_queue.len(),
                    )
                })
                .await;

            assert_eq!(message_count, 0);
            assert!(!edit_flag);
            assert!(active_index.is_none());
            assert!(!active_tool);
            assert_eq!(pending_sampling, 0);
        });
    }

    #[test]
    fn assistant_edit_submission_appends_message_without_resend() {
        let runtime = Runtime::new().expect("runtime");
        runtime.block_on(async {
            let handle = setup_app();
            handle
                .update(|app| {
                    app.ui.messages.push_back(Message {
                        images: Vec::new(),
                        role: TranscriptRole::User,
                        content: "keep".into(),
                    });
                    app.ui.messages.push_back(Message {
                        images: Vec::new(),
                        role: TranscriptRole::Assistant,
                        content: "to edit".into(),
                    });
                    app.ui.enter_edit_select_mode(EditSelectTarget::Assistant);
                })
                .await;

            let key = KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE);
            let handled = handle_edit_select_mode_event(&handle, &key, 80, 24).await;
            assert!(handled);

            handle
                .update(|app| {
                    app.ui.set_input_text_for_assistant_edit("revised".into());
                })
                .await;

            let (dispatcher, mut rx) = dispatcher();
            process_input_submission(&dispatcher, &handle, 80, 24).await;

            let envelopes: Vec<_> = std::iter::from_fn(|| rx.try_recv().ok()).collect();
            assert_eq!(envelopes.len(), 2);
            match &envelopes[0].action {
                AppAction::Input(InputAction::Command(CommandAction::CompleteAssistantEdit {
                    content,
                })) => {
                    assert_eq!(content, "revised");
                }
                _ => panic!("unexpected action"),
            }
            assert!(matches!(
                envelopes[1].action,
                AppAction::Input(InputAction::Compose(ComposeAction::ClearInput))
            ));

            let commands = handle.update(|app| apply_actions(app, envelopes)).await;
            assert!(commands.is_empty());

            let (message_count, last_role, last_content, editing_flag) = handle
                .read(|app| {
                    let last = app.ui.messages.back().cloned();
                    (
                        app.ui.messages.len(),
                        last.as_ref().map(|m| m.role),
                        last.map(|m| m.content.clone()),
                        app.ui.is_editing_assistant_message(),
                    )
                })
                .await;

            assert_eq!(message_count, 2);
            assert_eq!(last_role.map(|role| role.as_str()), Some("assistant"));
            assert_eq!(last_content.as_deref(), Some("revised"));
            assert!(!editing_flag);
        });
    }

    #[tokio::test]
    async fn test_block_navigation_cycles_through_multiple_blocks() {
        use crate::ui::markdown::test_fixtures;

        let app_handle = setup_app();

        // Add a message with multiple blocks
        app_handle
            .update(|app| {
                app.ui.messages.push_back(test_fixtures::multiple_blocks());
            })
            .await;

        // Verify we can extract blocks from metadata
        let (block_count, first_block_info) = app_handle
            .update(|app| {
                let metadata = app.get_prewrapped_span_metadata_cached(80);
                let blocks = crate::ui::span::extract_code_blocks(metadata);
                let first = blocks
                    .first()
                    .map(|b| (b.block_index, b.start_line, b.end_line, b.language.clone()));
                (blocks.len(), first)
            })
            .await;

        assert_eq!(block_count, 3, "Should detect 3 blocks from fixture");
        assert!(first_block_info.is_some(), "Should have first block info");

        // Enter block select mode at block 0
        app_handle
            .update(|app| {
                app.ui.enter_block_select_mode(0);
                assert_eq!(app.ui.selected_block_index(), Some(0));
            })
            .await;

        // Press Down - should go to block 1
        let key = KeyEvent::new(KeyCode::Down, KeyModifiers::NONE);
        handle_block_select_mode_event(&app_handle, &key, 80, 24).await;

        let selected = app_handle.read(|app| app.ui.selected_block_index()).await;
        assert_eq!(selected, Some(1), "Should move to block 1");

        // Press Down again - should go to block 2
        handle_block_select_mode_event(&app_handle, &key, 80, 24).await;

        let selected = app_handle.read(|app| app.ui.selected_block_index()).await;
        assert_eq!(selected, Some(2), "Should move to block 2");

        // Press Down again - should wrap to block 0
        handle_block_select_mode_event(&app_handle, &key, 80, 24).await;

        let selected = app_handle.read(|app| app.ui.selected_block_index()).await;
        assert_eq!(selected, Some(0), "Should wrap to block 0");

        // Press Up - should wrap to block 2
        let key_up = KeyEvent::new(KeyCode::Up, KeyModifiers::NONE);
        handle_block_select_mode_event(&app_handle, &key_up, 80, 24).await;

        let selected = app_handle.read(|app| app.ui.selected_block_index()).await;
        assert_eq!(selected, Some(2), "Should wrap backwards to block 2");
    }

    #[tokio::test]
    async fn test_block_extraction_returns_consistent_results() {
        use crate::ui::markdown::test_fixtures;

        let app_handle = setup_app();

        app_handle
            .update(|app| {
                app.ui.messages.push_back(test_fixtures::multiple_blocks());
            })
            .await;

        // Extract blocks multiple times to ensure consistency
        for i in 0..5 {
            let blocks_info = app_handle
                .update(|app| {
                    let metadata = app.get_prewrapped_span_metadata_cached(80);
                    let blocks = crate::ui::span::extract_code_blocks(metadata);
                    blocks
                        .iter()
                        .map(|b| (b.block_index, b.start_line, b.end_line))
                        .collect::<Vec<_>>()
                })
                .await;

            assert_eq!(
                blocks_info.len(),
                3,
                "Iteration {}: Should always find 3 blocks",
                i
            );
            assert_eq!(blocks_info[0].0, 0, "First block should have index 0");
            assert_eq!(blocks_info[1].0, 1, "Second block should have index 1");
            assert_eq!(blocks_info[2].0, 2, "Third block should have index 2");
        }
    }

    #[tokio::test]
    async fn test_blocks_across_messages_have_unique_indices() {
        use crate::ui::markdown::test_fixtures;

        let app_handle = setup_app();

        // Add multiple messages, each with their own code blocks
        for msg in test_fixtures::blocks_across_messages() {
            app_handle
                .update(|app| {
                    app.ui.messages.push_back(msg);
                })
                .await;
        }

        let blocks_info = app_handle
            .update(|app| {
                let metadata = app.get_prewrapped_span_metadata_cached(80);
                let blocks = crate::ui::span::extract_code_blocks(metadata);
                blocks
                    .iter()
                    .map(|b| (b.block_index, b.start_line, b.end_line, b.language.clone()))
                    .collect::<Vec<_>>()
            })
            .await;

        // Should find 2 blocks (one per assistant message)
        assert_eq!(
            blocks_info.len(),
            2,
            "Should find 2 code blocks across messages, found: {:?}",
            blocks_info
        );

        // Block indices should be globally unique (0 and 1), not both 0
        let indices: Vec<usize> = blocks_info.iter().map(|b| b.0).collect();
        assert_eq!(
            indices,
            vec![0, 1],
            "Block indices should be globally unique (0, 1), got: {:?}",
            indices
        );
    }

    #[tokio::test]
    async fn test_interleaved_blocks_have_unique_indices() {
        use crate::core::message::{Message, TranscriptRole};

        let app_handle = setup_app();

        // Add: block -> non-code -> block (exactly what user tested)
        app_handle
            .update(|app| {
                app.ui.messages.push_back(Message {
                    images: Vec::new(),
                    role: TranscriptRole::Assistant,
                    content: "First block:\n```rust\nfn first() {}\n```".to_string(),
                });
                app.ui.messages.push_back(Message {
                    images: Vec::new(),
                    role: TranscriptRole::User,
                    content: "Show me more code".to_string(),
                });
                app.ui.messages.push_back(Message {
                    images: Vec::new(),
                    role: TranscriptRole::Assistant,
                    content: "Second block:\n```python\ndef second():\n    pass\n```".to_string(),
                });
            })
            .await;

        let blocks_info = app_handle
            .update(|app| {
                let metadata = app.get_prewrapped_span_metadata_cached(80);
                let blocks = crate::ui::span::extract_code_blocks(metadata);
                blocks
                    .iter()
                    .map(|b| (b.block_index, b.start_line, b.end_line, b.language.clone()))
                    .collect::<Vec<_>>()
            })
            .await;

        // Should find exactly 2 blocks
        assert_eq!(
            blocks_info.len(),
            2,
            "Should find 2 code blocks, found: {:?}",
            blocks_info
        );

        // CRITICAL: Block indices must be unique (0 and 1)
        let indices: Vec<usize> = blocks_info.iter().map(|b| b.0).collect();
        assert_eq!(
            indices,
            vec![0, 1],
            "Block indices MUST be globally unique! Got: {:?}. If both are 0, navigation will select both blocks simultaneously.",
            indices
        );

        // Verify languages are correct
        assert_eq!(blocks_info[0].3, Some("rust".to_string()));
        assert_eq!(blocks_info[1].3, Some("python".to_string()));
    }

    #[tokio::test]
    async fn test_exact_user_scenario_two_assistant_code_blocks() {
        use crate::core::message::{Message, TranscriptRole};

        let app_handle = setup_app();

        // Exact scenario from user report:
        // Message 1: User request -> Assistant code block
        // Message 2: User non-code -> Assistant non-code
        // Message 3: User request -> Assistant code block
        app_handle
            .update(|app| {
                // Message 1
                app.ui.messages.push_back(Message {
                    images: Vec::new(),
                    role: TranscriptRole::User,
                    content: "Show me Rust code".to_string(),
                });
                app.ui.messages.push_back(Message {
                    images: Vec::new(),
                    role: TranscriptRole::Assistant,
                    content: "Here it is:\n```rust\nfn first() {}\n```".to_string(),
                });
                // Message 2
                app.ui.messages.push_back(Message {
                    images: Vec::new(),
                    role: TranscriptRole::User,
                    content: "Thanks, what about Python?".to_string(),
                });
                app.ui.messages.push_back(Message {
                    images: Vec::new(),
                    role: TranscriptRole::Assistant,
                    content: "Sure, let me explain first...".to_string(),
                });
                // Message 3
                app.ui.messages.push_back(Message {
                    images: Vec::new(),
                    role: TranscriptRole::User,
                    content: "Show me the Python code".to_string(),
                });
                app.ui.messages.push_back(Message {
                    images: Vec::new(),
                    role: TranscriptRole::Assistant,
                    content: "Here you go:\n```python\ndef second():\n    pass\n```".to_string(),
                });
            })
            .await;

        let (blocks_info, all_metadata) = app_handle
            .update(|app| {
                let metadata = app.get_prewrapped_span_metadata_cached(80);
                let blocks = crate::ui::span::extract_code_blocks(metadata);
                let info = blocks
                    .iter()
                    .map(|b| (b.block_index, b.start_line, b.end_line, b.language.clone()))
                    .collect::<Vec<_>>();

                // Also collect ALL metadata to debug
                let all_meta: Vec<_> = metadata
                    .iter()
                    .enumerate()
                    .filter_map(|(line_idx, line_meta)| {
                        for kind in line_meta {
                            if let Some(meta) = kind.code_block_meta() {
                                return Some((
                                    line_idx,
                                    meta.block_index(),
                                    meta.language().map(String::from),
                                ));
                            }
                        }
                        None
                    })
                    .collect();

                (info, all_meta)
            })
            .await;

        eprintln!("Blocks extracted: {:?}", blocks_info);
        eprintln!("All code block metadata: {:?}", all_metadata);

        // CRITICAL: Must find 2 blocks
        assert_eq!(
            blocks_info.len(),
            2,
            "Should find exactly 2 code blocks, found: {:?}",
            blocks_info
        );

        // CRITICAL: Indices MUST be different (0 and 1)
        let indices: Vec<usize> = blocks_info.iter().map(|b| b.0).collect();
        assert_ne!(
            indices[0], indices[1],
            "BOTH BLOCKS HAVE INDEX {:?}! This causes simultaneous selection. Indices must be [0, 1], got {:?}",
            indices[0], indices
        );

        assert_eq!(
            indices,
            vec![0, 1],
            "Block indices must be [0, 1], got: {:?}",
            indices
        );
    }

    #[tokio::test]
    async fn test_incremental_cache_update_preserves_global_indices() {
        use crate::core::message::{Message, TranscriptRole};

        let app_handle = setup_app();

        // Add first two messages with a code block
        app_handle
            .update(|app| {
                app.ui.messages.push_back(Message {
                    images: Vec::new(),
                    role: TranscriptRole::User,
                    content: "Show me code".to_string(),
                });
                app.ui.messages.push_back(Message {
                    images: Vec::new(),
                    role: TranscriptRole::Assistant,
                    content: "```rust\nfn first() {}\n```".to_string(),
                });
            })
            .await;

        // Trigger cache build
        app_handle
            .update(|app| {
                let _ = app.get_prewrapped_span_metadata_cached(80);
            })
            .await;

        // NOW add another message - this triggers incremental update (splice)
        app_handle
            .update(|app| {
                app.ui.messages.push_back(Message {
                    images: Vec::new(),
                    role: TranscriptRole::User,
                    content: "And another".to_string(),
                });
                app.ui.messages.push_back(Message {
                    images: Vec::new(),
                    role: TranscriptRole::Assistant,
                    content: "```python\ndef second():\n    pass\n```".to_string(),
                });
            })
            .await;

        // Get metadata after incremental update
        let indices = app_handle
            .update(|app| {
                let metadata = app.get_prewrapped_span_metadata_cached(80);
                let blocks = crate::ui::span::extract_code_blocks(metadata);
                blocks.iter().map(|b| b.block_index).collect::<Vec<_>>()
            })
            .await;

        // CRITICAL: After incremental update, indices must still be globally unique
        assert_eq!(
            indices,
            vec![0, 1],
            "Incremental cache update MUST preserve global uniqueness! Got: {:?}",
            indices
        );
    }
    #[test]
    fn edit_select_s_saves_single_and_multiple_images() {
        use crate::core::message::TranscriptRole;
        use crate::utils::test_utils::test_png_attachment;
        use std::path::PathBuf;

        let _guard = IMAGE_SAVE_TEST_LOCK.lock().unwrap();
        let runtime = Runtime::new().expect("runtime");
        runtime.block_on(async {
            let handle = setup_app();
            let image = test_png_attachment(16, 16);
            handle
                .update(|app| {
                    app.ui.messages.push_back(Message {
                        images: vec![image.clone()],
                        role: TranscriptRole::Assistant,
                        content: String::new(),
                    });
                    app.ui.enter_edit_select_mode(EditSelectTarget::Assistant);
                })
                .await;

            let key = KeyEvent::new(KeyCode::Char('s'), KeyModifiers::NONE);
            let filename = handle
                .read(|app| {
                    app.ui
                        .messages
                        .back()
                        .map(|message| default_image_filename(&message.images))
                })
                .await
                .expect("filename");
            let path = PathBuf::from(&filename);
            let _ = std::fs::remove_file(&path);
            let cleanup = TestFileCleanup(vec![path.clone()]);
            let handled = handle_edit_select_mode_event(&handle, &key, 80, 24).await;
            assert!(handled);
            assert!(path.exists());
            assert!(!handle.read(|app| app.ui.in_edit_select_mode()).await);
            assert_eq!(
                handle.read(|app| app.ui.status.clone()).await.as_deref(),
                Some(format!("Saved to {}", filename).as_str())
            );
            drop(cleanup);

            let multiple = vec![test_png_attachment(16, 16), test_png_attachment(32, 16)];
            handle
                .update(|app| {
                    app.ui.messages.push_back(Message {
                        images: multiple,
                        role: TranscriptRole::Assistant,
                        content: String::new(),
                    });
                    app.ui.enter_edit_select_mode(EditSelectTarget::Assistant);
                })
                .await;
            let filename = handle
                .read(|app| {
                    app.ui
                        .messages
                        .back()
                        .map(|message| default_image_filename(&message.images))
                })
                .await
                .expect("filename");
            let paths: Vec<PathBuf> = crate::core::image::image_output_paths(&filename, 2)
                .into_iter()
                .map(PathBuf::from)
                .collect();
            for path in &paths {
                let _ = std::fs::remove_file(path);
            }
            let _cleanup = TestFileCleanup(paths.clone());
            let handled = handle_edit_select_mode_event(&handle, &key, 80, 24).await;
            assert!(handled);
            assert!(paths.iter().all(|path| path.exists()));
            assert!(handle
                .read(|app| app.ui.status.clone())
                .await
                .is_some_and(|status| status.starts_with("Saved 2 images:")));
        });
    }

    #[test]
    fn edit_select_s_opens_overwrite_prompt_on_conflict() {
        use crate::core::message::TranscriptRole;
        use crate::utils::test_utils::test_png_attachment;
        use std::path::PathBuf;

        let _guard = IMAGE_SAVE_TEST_LOCK.lock().unwrap();
        let runtime = Runtime::new().expect("runtime");
        runtime.block_on(async {
            let handle = setup_app();
            let image = test_png_attachment(16, 16);
            handle
                .update(|app| {
                    app.ui.messages.push_back(Message {
                        images: vec![image],
                        role: TranscriptRole::Assistant,
                        content: String::new(),
                    });
                    app.ui.enter_edit_select_mode(EditSelectTarget::Assistant);
                })
                .await;
            let filename = handle
                .read(|app| {
                    app.ui
                        .messages
                        .back()
                        .map(|message| default_image_filename(&message.images))
                })
                .await
                .expect("filename");
            let path = PathBuf::from(&filename);
            std::fs::write(&path, b"existing").expect("write existing");
            let _cleanup = TestFileCleanup(vec![path.clone()]);
            let handled = handle_edit_select_mode_event(
                &handle,
                &KeyEvent::new(KeyCode::Char('s'), KeyModifiers::NONE),
                80,
                24,
            )
            .await;
            assert!(handled);
            let (mode_is_prompt, status, prompt_images) = handle
                .read(|app| {
                    (
                        app.ui.file_prompt().is_some(),
                        app.ui.status.clone(),
                        app.ui
                            .file_prompt()
                            .map(|prompt| prompt.images.len())
                            .unwrap_or(0),
                    )
                })
                .await;
            assert!(mode_is_prompt);
            assert_eq!(status.as_deref(), Some("File already exists."));
            assert_eq!(prompt_images, 1);
        });
    }

    #[test]
    fn edit_select_s_saves_tool_result_images_in_assistant_turn() {
        use crate::core::message::{Message, TranscriptRole};
        use crate::utils::test_utils::test_png_attachment;
        use std::path::PathBuf;

        let _guard = IMAGE_SAVE_TEST_LOCK.lock().unwrap();
        let runtime = Runtime::new().expect("runtime");
        runtime.block_on(async {
            let handle = setup_app();
            let images = vec![
                test_png_attachment(16, 16),
                test_png_attachment(32, 16),
                test_png_attachment(8, 8),
            ];
            handle
                .update(|app| {
                    app.ui
                        .messages
                        .push_back(Message::new(TranscriptRole::User, "draw three"));
                    app.ui.messages.push_back(Message::new(
                        TranscriptRole::Assistant,
                        "calling image tool",
                    ));
                    app.ui
                        .messages
                        .push_back(Message::new(TranscriptRole::ToolCall, "run_prompt"));
                    app.ui
                        .messages
                        .push_back(Message::tool_result("done").with_images(images));
                    app.ui
                        .messages
                        .push_back(Message::new(TranscriptRole::Assistant, "final reply"));
                    app.ui.enter_edit_select_mode(EditSelectTarget::Assistant);
                })
                .await;
            let filename = handle
                .read(|app| {
                    let images = app.ui.assistant_turn_images(
                        app.ui
                            .selected_assistant_message_index()
                            .expect("selected assistant"),
                    );
                    default_image_filename(&images)
                })
                .await;
            let paths: Vec<PathBuf> = crate::core::image::image_output_paths(&filename, 3)
                .into_iter()
                .map(PathBuf::from)
                .collect();
            for path in &paths {
                let _ = std::fs::remove_file(path);
            }
            let _cleanup = TestFileCleanup(paths.clone());
            let handled = handle_edit_select_mode_event(
                &handle,
                &KeyEvent::new(KeyCode::Char('s'), KeyModifiers::NONE),
                80,
                24,
            )
            .await;
            assert!(handled);
            assert!(paths.iter().all(|path| path.exists()));
            assert!(handle
                .read(|app| app.ui.status.clone())
                .await
                .is_some_and(|status| status.starts_with("Saved 3 images:")));
        });
    }

    #[test]
    fn edit_select_s_reports_when_selected_message_has_no_images() {
        use crate::core::message::TranscriptRole;

        let _guard = IMAGE_SAVE_TEST_LOCK.lock().unwrap();
        let runtime = Runtime::new().expect("runtime");
        runtime.block_on(async {
            let handle = setup_app();
            handle
                .update(|app| {
                    app.ui.messages.push_back(Message {
                        images: Vec::new(),
                        role: TranscriptRole::Assistant,
                        content: "text only".into(),
                    });
                    app.ui.enter_edit_select_mode(EditSelectTarget::Assistant);
                })
                .await;
            let handled = handle_edit_select_mode_event(
                &handle,
                &KeyEvent::new(KeyCode::Char('s'), KeyModifiers::NONE),
                80,
                24,
            )
            .await;
            assert!(handled);
            assert!(handle.read(|app| app.ui.in_edit_select_mode()).await);
            assert_eq!(
                handle.read(|app| app.ui.status.clone()).await.as_deref(),
                Some("Selected message has no images")
            );
        });
    }
    #[test]
    fn enter_key_completes_file_prompt_save_image() {
        use crate::core::app::actions::FilePromptAction;
        use crate::utils::test_utils::test_png_attachment;

        let runtime = Runtime::new().expect("runtime");
        runtime.block_on(async {
            let handle = setup_app();
            let image = test_png_attachment(16, 16);
            handle
                .update(|app| {
                    app.ui
                        .start_file_prompt_save_image("chart.png".into(), vec![image.clone()]);
                    app.ui.set_input_text("chart.png".into());
                })
                .await;
            let (dispatcher, mut rx) = dispatcher();
            let (stream_service, _rx) = ChatStreamService::new();
            let result = handle_enter_key(
                &dispatcher,
                &handle,
                &KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
                80,
                24,
                &stream_service,
            )
            .await
            .expect("enter result");
            assert_eq!(result, Some(KeyLoopAction::Continue));
            let envelopes: Vec<_> = std::iter::from_fn(|| rx.try_recv().ok()).collect();
            assert_eq!(envelopes.len(), 1);
            match &envelopes[0].action {
                AppAction::Prompt(PromptAction::File(FilePromptAction::CompleteSaveImage {
                    filename,
                    images,
                    overwrite,
                })) => {
                    assert_eq!(filename, "chart.png");
                    assert_eq!(images.len(), 1);
                    assert!(!overwrite);
                }
                _ => panic!("unexpected action"),
            }
        });
    }
}

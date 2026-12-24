//! Picker action reducer for navigation, filtering, and selection apply flows.
//!
//! # Ownership boundary
//! This module owns how picker-related [`super::PickerAction`] intents mutate
//! picker/inspect state and when picker transitions trigger follow-up commands.
//! It delegates concrete picker data storage to `core::app::picker` and status
//! messaging helpers to `input` reducers.
//!
//! # Main structures and invariants
//! Movement and typing reducers are no-ops while inspect mode is active.
//! Selection apply paths keep startup-transition flags consistent when switching
//! provider/model in guided startup.
//! While a saved-session deletion awaits confirmation, key-driven actions either
//! confirm or cancel it and have no other effect.
//!
//! # Call flow entrypoints
//! Called from [`super::apply_action`] for `AppAction::Picker`; may return
//! [`super::AppCommand::LoadModelPicker`] when provider selection requires an
//! async model-list fetch.

use super::{input, App, AppActionContext, AppCommand, PickerAction};
use crate::api::ModelKind;
use crate::core::app::picker::PickerMode;
use crate::core::config::data::Config;
use crate::core::message::AppMessageKind;
use crate::core::session_store::delete_session;

pub(super) fn handle_picker_action(
    app: &mut App,
    action: PickerAction,
    ctx: AppActionContext,
) -> Option<AppCommand> {
    if resolve_pending_session_delete(app, &action, ctx) {
        return None;
    }
    match action {
        PickerAction::PickerEscape => {
            handle_picker_escape(app, ctx);
            None
        }
        PickerAction::PickerMoveUp => {
            handle_picker_movement(app, PickerMovement::Up);
            None
        }
        PickerAction::PickerMoveDown => {
            handle_picker_movement(app, PickerMovement::Down);
            None
        }
        PickerAction::PickerMovePageUp { page_lines } => {
            handle_picker_movement(app, PickerMovement::PageUp { page_lines });
            None
        }
        PickerAction::PickerMovePageDown { page_lines } => {
            handle_picker_movement(app, PickerMovement::PageDown { page_lines });
            None
        }
        PickerAction::PickerMoveToStart => {
            handle_picker_movement(app, PickerMovement::Start);
            None
        }
        PickerAction::PickerMoveToEnd => {
            handle_picker_movement(app, PickerMovement::End);
            None
        }
        PickerAction::PickerCycleSortMode => {
            handle_picker_cycle_sort_mode(app);
            None
        }
        PickerAction::PickerToggleSelection => {
            handle_picker_toggle_selection(app);
            None
        }
        PickerAction::PickerApplySelection { persistent } => {
            handle_picker_apply_selection(app, persistent, ctx)
        }
        PickerAction::PickerDelete => handle_picker_delete(app, ctx),
        PickerAction::PickerBackspace => {
            handle_picker_backspace(app);
            None
        }
        PickerAction::PickerTypeChar { ch } => {
            if !ch.is_control() {
                extend_picker_filter(app, ch.encode_utf8(&mut [0; 4]));
            }
            None
        }
        PickerAction::PickerPaste { text } => {
            // Filters are a single line.
            if let Some(line) = text.lines().map(str::trim).find(|line| !line.is_empty()) {
                extend_picker_filter(app, line);
            }
            None
        }
        PickerAction::PickerInspectSelection => {
            handle_picker_inspect(app, ctx);
            None
        }
        PickerAction::PickerInspectScroll { lines } => {
            app.scroll_inspect(lines);
            None
        }
        PickerAction::PickerInspectScrollToStart => {
            app.scroll_inspect_to_start();
            None
        }
        PickerAction::PickerInspectScrollToEnd => {
            app.scroll_inspect_to_end();
            None
        }
        PickerAction::ModelPickerLoaded {
            default_model_for_provider,
            models_response,
        } => {
            if let Err(e) =
                app.complete_model_picker_request(default_model_for_provider, models_response)
            {
                input::set_status_message(app, format!("Model picker error: {}", e), ctx);
            }
            None
        }
        PickerAction::ModelPickerLoadFailed { error } => {
            app.fail_model_picker_request();
            input::set_status_message(app, format!("Model picker error: {}", error), ctx);
            None
        }
        PickerAction::ModelSelectionLoaded {
            model_id,
            models_response,
        } => {
            handle_model_selection_loaded(app, &model_id, &models_response, ctx);
            None
        }
        PickerAction::ModelSelectionLoadFailed { model_id, error } => {
            let ctx = effective_action_context(app, ctx);
            app.ui
                .end_activity(crate::core::app::ActivityKind::ModelRequest);
            input::set_status_message(app, format!("Model error for {}: {}", model_id, error), ctx);
            None
        }
    }
}

/// Confirms or cancels a pending session deletion. Returns true when the action
/// was consumed. Repeated Delete presses are ignored so that holding the key
/// down can neither confirm nor cancel.
fn resolve_pending_session_delete(
    app: &mut App,
    action: &PickerAction,
    ctx: AppActionContext,
) -> bool {
    if matches!(
        action,
        PickerAction::ModelPickerLoaded { .. }
            | PickerAction::ModelPickerLoadFailed { .. }
            | PickerAction::ModelSelectionLoaded { .. }
            | PickerAction::ModelSelectionLoadFailed { .. }
    ) {
        return false;
    }
    let Some(state) = app.saved_session_picker_state_mut() else {
        return false;
    };
    if state.pending_delete.is_none() {
        return false;
    }
    if matches!(action, PickerAction::PickerDelete) {
        return true;
    }
    let Some(item) = state.pending_delete.take() else {
        return false;
    };

    if !matches!(action, PickerAction::PickerTypeChar { ch: 'y' | 'Y' }) {
        input::set_status_message(app, "Deletion cancelled".to_string(), ctx);
        return true;
    }

    match delete_session(&item.id) {
        Ok(()) => {
            app.picker.remove_saved_session(&item.id);
            if app
                .saved_session_picker_state()
                .is_some_and(|state| state.all_items.is_empty())
            {
                app.close_picker();
            }
            input::set_status_message(app, format!("Deleted session: {}", item.label), ctx);
        }
        Err(err) => input::set_status_message(app, format!("Delete error: {err}"), ctx),
    }
    true
}

fn request_session_delete(app: &mut App) {
    if app.inspect_state().is_some() {
        return;
    }
    let selected = app
        .picker_state()
        .and_then(|state| state.get_selected_item())
        .cloned();
    if let Some(state) = app.saved_session_picker_state_mut() {
        state.pending_delete = selected;
    }
}

enum PickerMovement {
    Up,
    Down,
    PageUp { page_lines: usize },
    PageDown { page_lines: usize },
    Start,
    End,
}

fn handle_picker_movement(app: &mut App, movement: PickerMovement) {
    if app.inspect_state().is_some() {
        return;
    }
    clear_tools_discard_warning(app);
    let mode = app.current_picker_mode();
    let selected_theme = {
        let mut selected = None;
        if let Some(state) = app.picker_state_mut() {
            match movement {
                PickerMovement::Up => state.move_up(),
                PickerMovement::Down => state.move_down(),
                PickerMovement::PageUp { page_lines } => state.move_page_up(page_lines),
                PickerMovement::PageDown { page_lines } => state.move_page_down(page_lines),
                PickerMovement::Start => state.move_to_start(),
                PickerMovement::End => state.move_to_end(),
            }
            if mode == Some(PickerMode::Theme) {
                selected = state.selected_id().map(|s| s.to_string());
            }
        }
        selected
    };
    if let Some(id) = selected_theme {
        app.preview_theme_by_id(&id);
    }
}

fn clear_tools_discard_warning(app: &mut App) {
    if let Some(state) = app.tools_picker_state_mut() {
        state.clear_esc_warning();
    }
}

fn handle_picker_toggle_selection(app: &mut App) {
    if app.inspect_state().is_some() {
        return;
    }
    if app.current_picker_mode() == Some(PickerMode::Tools) {
        clear_tools_discard_warning(app);
        app.toggle_selected_tool();
    } else {
        extend_picker_filter(app, " ");
    }
}

fn handle_picker_cycle_sort_mode(app: &mut App) {
    if app.inspect_state().is_some() {
        return;
    }
    clear_tools_discard_warning(app);
    if let Some(state) = app.picker_state_mut() {
        state.cycle_sort_mode();
    }
    app.sort_picker_items();
    app.update_picker_title();
}

fn handle_picker_backspace(app: &mut App) {
    if app.inspect_state().is_some() {
        return;
    }
    clear_tools_discard_warning(app);
    match app.current_picker_mode() {
        Some(PickerMode::Model) => {
            if let Some(state) = app.model_picker_state_mut() {
                if !state.search_filter.is_empty() {
                    state.search_filter.pop();
                    app.filter_models();
                }
            }
        }
        Some(PickerMode::Theme) => {
            if let Some(state) = app.theme_picker_state_mut() {
                if !state.search_filter.is_empty() {
                    state.search_filter.pop();
                    app.filter_themes();
                }
            }
        }
        Some(PickerMode::Provider) => {
            if let Some(state) = app.provider_picker_state_mut() {
                if !state.search_filter.is_empty() {
                    state.search_filter.pop();
                    app.filter_providers();
                }
            }
        }
        Some(PickerMode::Character) => {
            if let Some(state) = app.character_picker_state_mut() {
                if !state.search_filter.is_empty() {
                    state.search_filter.pop();
                    app.filter_characters();
                }
            }
        }
        Some(PickerMode::Persona) => {
            if let Some(state) = app.persona_picker_state_mut() {
                if !state.search_filter.is_empty() {
                    state.search_filter.pop();
                    app.filter_personas();
                }
            }
        }
        Some(PickerMode::Preset) => {
            if let Some(state) = app.preset_picker_state_mut() {
                if !state.search_filter.is_empty() {
                    state.search_filter.pop();
                    app.filter_presets();
                }
            }
        }
        Some(PickerMode::SavedSession) => {
            if let Some(state) = app.saved_session_picker_state_mut() {
                if !state.search_filter.is_empty() {
                    state.search_filter.pop();
                    app.filter_saved_sessions();
                }
            }
        }
        Some(PickerMode::Tools) => {
            if let Some(state) = app.tools_picker_state_mut() {
                if !state.search_filter.is_empty() {
                    state.search_filter.pop();
                    app.filter_tools();
                }
            }
        }
        None => {}
    }
}

fn extend_picker_filter(app: &mut App, text: &str) {
    if app.inspect_state().is_some() {
        return;
    }
    clear_tools_discard_warning(app);

    match app.current_picker_mode() {
        Some(PickerMode::Model) => {
            if let Some(state) = app.model_picker_state_mut() {
                state.search_filter.push_str(text);
                app.filter_models();
            }
        }
        Some(PickerMode::Theme) => {
            if let Some(state) = app.theme_picker_state_mut() {
                state.search_filter.push_str(text);
                app.filter_themes();
            }
        }
        Some(PickerMode::Provider) => {
            if let Some(state) = app.provider_picker_state_mut() {
                state.search_filter.push_str(text);
                app.filter_providers();
            }
        }
        Some(PickerMode::Character) => {
            if let Some(state) = app.character_picker_state_mut() {
                state.search_filter.push_str(text);
                app.filter_characters();
            }
        }
        Some(PickerMode::Persona) => {
            if let Some(state) = app.persona_picker_state_mut() {
                state.search_filter.push_str(text);
                app.filter_personas();
            }
        }
        Some(PickerMode::Preset) => {
            if let Some(state) = app.preset_picker_state_mut() {
                state.search_filter.push_str(text);
                app.filter_presets();
            }
        }
        Some(PickerMode::SavedSession) => {
            if let Some(state) = app.saved_session_picker_state_mut() {
                state.search_filter.push_str(text);
                app.filter_saved_sessions();
            }
        }
        Some(PickerMode::Tools) => {
            if let Some(state) = app.tools_picker_state_mut() {
                state.search_filter.push_str(text);
                app.filter_tools();
            }
        }
        None => {}
    }
}

fn handle_picker_inspect(app: &mut App, ctx: AppActionContext) {
    clear_tools_discard_warning(app);
    let (title, metadata) = {
        let Some(session) = app.active_picker() else {
            return;
        };
        let state = &session.state;

        let Some(item) = state.get_selected_item() else {
            return;
        };

        let mut display_label = item.label.clone();
        if display_label.ends_with('*') {
            display_label.pop();
            display_label = display_label.trim_end().to_string();
        }

        let title = format!("{} – {}", session.base_title(), display_label);
        (
            title,
            state
                .get_selected_inspect_metadata()
                .map(|text| text.to_string()),
        )
    };

    match metadata {
        Some(text) if text.trim().is_empty() => {
            input::set_status_message(app, "Nothing to inspect for this item".to_string(), ctx);
        }
        Some(text) => {
            app.open_inspect(title, text);
            input::set_status_message(
                app,
                "Inspecting selection (Esc=Back to picker)".to_string(),
                ctx,
            );
        }
        None => {
            input::set_status_message(app, "Nothing to inspect for this item".to_string(), ctx);
        }
    }
}

fn handle_picker_escape(app: &mut App, ctx: AppActionContext) {
    if app.inspect_state().is_some() {
        app.close_inspect();
        if app.active_picker().is_some() {
            input::set_status_message(
                app,
                "Returned to picker (Ctrl+O=Inspect again)".to_string(),
                ctx,
            );
        } else {
            input::set_status_message(app, "Closed inspection".to_string(), ctx);
        }
        return;
    }
    match app.current_picker_mode() {
        Some(PickerMode::Theme) => {
            app.revert_theme_preview();
            app.close_picker();
        }
        Some(PickerMode::Model) => {
            if app.picker.startup_requires_model {
                app.close_picker();
                if app.picker.startup_multiple_providers_available {
                    app.picker.startup_requires_model = false;
                    app.picker.startup_requires_provider = true;
                    app.session.provider_name.clear();
                    app.session.provider_display_name = "(no provider selected)".to_string();
                    app.session.api_key.clear();
                    app.session.base_url.clear();
                    app.open_provider_picker();
                } else {
                    app.request_exit();
                }
            } else {
                let was_transitioning = app.picker.in_provider_model_transition;
                app.revert_model_preview();
                if was_transitioning {
                    input::set_status_message(app, "Selection cancelled".to_string(), ctx);
                }
                app.close_picker();
            }
        }
        Some(PickerMode::Provider) => {
            if app.picker.startup_requires_provider {
                app.close_picker();
                app.request_exit();
            } else {
                app.revert_provider_preview();
                app.close_picker();
            }
        }
        Some(PickerMode::Character) => {
            app.close_picker();
        }
        Some(PickerMode::Persona) => {
            app.close_picker();
        }
        Some(PickerMode::Preset) => {
            app.close_picker();
        }
        Some(PickerMode::SavedSession) => {
            app.close_picker();
        }
        Some(PickerMode::Tools) => {
            let has_changes = app
                .tools_picker_state()
                .is_some_and(|state| state.has_unsaved_changes());
            if !has_changes {
                app.close_picker();
            } else if app
                .tools_picker_state()
                .is_some_and(|state| state.esc_discard_armed)
            {
                app.close_picker();
                input::set_status_message(app, "Discarded built-in tool changes".to_string(), ctx);
            } else if let Some(state) = app.tools_picker_state_mut() {
                state.esc_discard_armed = true;
                input::set_status_message(
                    app,
                    "Unsaved changes — Esc again to discard, Enter to save".to_string(),
                    ctx,
                );
            }
        }
        None => {}
    }
}

fn handle_picker_apply_selection(
    app: &mut App,
    persistent: bool,
    ctx: AppActionContext,
) -> Option<AppCommand> {
    match app.current_picker_mode() {
        Some(PickerMode::Theme) => {
            let Some(id) = selected_picker_id(app) else {
                app.close_picker();
                return None;
            };
            let mut controller = app.theme_controller();
            if persistent {
                match controller.apply_theme_by_id(&id) {
                    Ok(_) => input::set_status_message(
                        app,
                        format!("Theme set: {} (saved to config)", id),
                        ctx,
                    ),
                    Err(e) => input::set_status_message(app, format!("Theme error: {}", e), ctx),
                }
            } else {
                match controller.apply_theme_by_id_session_only(&id) {
                    Ok(_) => input::set_status_message(
                        app,
                        format!("Theme set: {} (session only)", id),
                        ctx,
                    ),
                    Err(e) => input::set_status_message(app, format!("Theme error: {}", e), ctx),
                }
            }
            app.close_picker();
            None
        }
        Some(PickerMode::Model) => {
            let Some((id, model_kind)) = selected_model_selection(app) else {
                app.close_picker();
                return None;
            };
            app.cancel_image_generation_if_active(ctx);
            let persist_to_config = persistent && !app.session.startup_env_only;
            let result = {
                let mut controller = app.provider_controller();
                if persist_to_config {
                    controller.apply_model_selection_persistent(&id, model_kind)
                } else {
                    controller.apply_model_selection(&id, model_kind);
                    Ok(())
                }
            };
            match result {
                Ok(_) => {
                    let mode_suffix = if model_kind.is_image() {
                        " (image mode)"
                    } else {
                        ""
                    };
                    input::set_status_message(
                        app,
                        format!(
                            "Model set: {}{}{}",
                            id,
                            mode_suffix,
                            picker_status_suffix(persist_to_config)
                        ),
                        ctx,
                    );
                    if app.picker.in_provider_model_transition {
                        app.complete_provider_model_transition();
                    }
                    if app.picker.startup_requires_model {
                        app.picker.startup_requires_model = false;
                    }
                    if !model_kind.is_image() {
                        load_default_character_if_configured(app, ctx);
                        load_default_persona_if_configured(app, ctx);
                        load_default_preset_if_configured(app, ctx);
                    }
                }
                Err(e) => input::set_status_message(app, format!("Model error: {}", e), ctx),
            }
            app.close_picker();
            None
        }
        Some(PickerMode::Provider) => {
            let Some(id) = selected_picker_id(app) else {
                app.close_picker();
                return None;
            };
            app.cancel_image_generation_if_active(ctx);
            let (result, should_open_model_picker) = {
                let mut controller = app.provider_controller();
                if persistent {
                    controller.apply_provider_by_id_persistent(&id)
                } else {
                    controller.apply_provider_by_id(&id)
                }
            };

            let mut followup = None;
            match result {
                Ok(_) => {
                    input::set_status_message(
                        app,
                        format!("Provider set: {}{}", id, picker_status_suffix(persistent)),
                        ctx,
                    );
                    app.close_picker();
                    if should_open_model_picker {
                        if app.picker.startup_requires_provider {
                            app.picker.startup_requires_provider = false;
                            app.picker.startup_requires_model = true;
                        }
                        match app.prepare_model_picker_request() {
                            Ok(request) => {
                                followup = Some(AppCommand::LoadModelPicker(request));
                            }
                            Err(err) => {
                                input::set_status_message(
                                    app,
                                    format!("Model picker error: {}", err),
                                    ctx,
                                );
                            }
                        }
                    } else {
                        load_default_character_if_configured(app, ctx);
                        load_default_persona_if_configured(app, ctx);
                        load_default_preset_if_configured(app, ctx);
                    }
                }
                Err(e) => {
                    input::set_status_message(app, format!("Provider error: {}", e), ctx);
                    app.close_picker();
                }
            }

            followup
        }
        Some(PickerMode::Character) => {
            app.apply_selected_character(persistent);
            None
        }
        Some(PickerMode::Persona) => {
            app.apply_selected_persona(persistent);
            None
        }
        Some(PickerMode::Preset) => {
            app.apply_selected_preset(persistent);
            None
        }
        Some(PickerMode::SavedSession) => {
            let Some(id) = selected_picker_id(app) else {
                app.close_picker();
                return None;
            };
            match crate::commands::do_load_session(app, &id) {
                Ok(()) => input::set_status_message(app, format!("Loaded session: {}", id), ctx),
                Err(e) => input::set_status_message(app, format!("Load error: {}", e), ctx),
            }
            app.close_picker();
            None
        }
        Some(PickerMode::Tools) => {
            let enabled = app.picker.selected_tool_ids();
            let (cross_provider_access, allow_interactive_commands) =
                app.picker.selected_permission_scopes();
            let count = enabled.len();
            let saved = Config::mutate({
                let enabled = enabled.clone();
                move |config| {
                    config.builtin_tools.enabled = enabled;
                    config.builtin_tools.cross_provider_access = cross_provider_access;
                    config.builtin_tools.allow_interactive_commands = allow_interactive_commands;
                    Ok(())
                }
            })
            .is_ok();
            app.config.builtin_tools.enabled = enabled;
            app.config.builtin_tools.cross_provider_access = cross_provider_access;
            app.config.builtin_tools.allow_interactive_commands = allow_interactive_commands;
            let persist_note = if saved {
                "saved to config.toml"
            } else {
                "config.toml not saved"
            };
            input::set_status_message(
                app,
                format!(
                    "Built-in tools: {count} enabled • cross-provider: {} • interactive commands: {} ({persist_note})",
                    if cross_provider_access { "on" } else { "off" },
                    if allow_interactive_commands { "on" } else { "off" },
                ),
                ctx,
            );
            app.close_picker();
            None
        }
        None => None,
    }
}

fn handle_picker_delete(app: &mut App, ctx: AppActionContext) -> Option<AppCommand> {
    let mode = app.current_picker_mode();
    if mode == Some(PickerMode::SavedSession) {
        request_session_delete(app);
        return None;
    }
    let (selected_id, selected_label) = app.picker_state().and_then(|state| {
        state
            .get_selected_item()
            .map(|item| (item.id.clone(), item.label.clone()))
    })?;

    if !selected_label.ends_with('*') {
        input::set_status_message(
            app,
            "Del key only works on default items (marked with *)".to_string(),
            ctx,
        );
        return None;
    }

    match mode {
        Some(PickerMode::Model) => {
            let provider_name = app.session.provider_name.clone();
            let mut controller = app.provider_controller();
            match controller.unset_default_model(&provider_name) {
                Ok(_) => {
                    input::set_status_message(
                        app,
                        format!("Removed default: {}", selected_id),
                        ctx,
                    );
                    match app.prepare_model_picker_request() {
                        Ok(request) => Some(AppCommand::LoadModelPicker(request)),
                        Err(err) => {
                            input::set_status_message(
                                app,
                                format!("Model picker error: {}", err),
                                ctx,
                            );
                            None
                        }
                    }
                }
                Err(e) => {
                    input::set_status_message(app, format!("Error removing default: {}", e), ctx);
                    None
                }
            }
        }
        Some(PickerMode::Theme) => {
            let mut controller = app.theme_controller();
            match controller.unset_default_theme() {
                Ok(_) => {
                    input::set_status_message(
                        app,
                        format!("Removed default: {}", selected_id),
                        ctx,
                    );
                    if let Err(err) = app.open_theme_picker() {
                        input::set_status_message(app, format!("Theme picker error: {}", err), ctx);
                    }
                    None
                }
                Err(e) => {
                    input::set_status_message(app, format!("Error removing default: {}", e), ctx);
                    None
                }
            }
        }
        Some(PickerMode::Provider) => {
            let mut controller = app.provider_controller();
            match controller.unset_default_provider() {
                Ok(_) => {
                    input::set_status_message(
                        app,
                        format!("Removed default: {}", selected_id),
                        ctx,
                    );
                    app.open_provider_picker();
                    None
                }
                Err(e) => {
                    input::set_status_message(app, format!("Error removing default: {}", e), ctx);
                    None
                }
            }
        }
        Some(PickerMode::Character) => {
            let provider_name = app.session.provider_name.clone();
            let model = app.session.model.clone();
            match Config::mutate(move |config| {
                config.unset_default_character(&provider_name, &model);
                Ok(())
            }) {
                Ok(_) => {
                    input::set_status_message(
                        app,
                        format!("Removed default: {}", selected_id),
                        ctx,
                    );
                    app.open_character_picker();
                    None
                }
                Err(e) => {
                    input::set_status_message(app, format!("Error removing default: {}", e), ctx);
                    None
                }
            }
        }
        Some(PickerMode::Persona) => {
            let provider_name = app.session.provider_name.clone();
            let model = app.session.model.clone();
            match app
                .persona_manager
                .unset_default_for_provider_model_persistent(&provider_name, &model)
            {
                Ok(()) => {
                    input::set_status_message(
                        app,
                        format!("Removed default: {}", selected_id),
                        ctx,
                    );
                    app.open_persona_picker();
                    None
                }
                Err(e) => {
                    input::set_status_message(app, format!("Error removing default: {}", e), ctx);
                    None
                }
            }
        }
        Some(PickerMode::Preset) => {
            let provider_name = app.session.provider_name.clone();
            let model = app.session.model.clone();
            match app
                .preset_manager
                .unset_default_for_provider_model_persistent(&provider_name, &model)
            {
                Ok(()) => {
                    input::set_status_message(
                        app,
                        format!("Removed default: {}", selected_id),
                        ctx,
                    );
                    app.open_preset_picker();
                    None
                }
                Err(e) => {
                    input::set_status_message(app, format!("Error removing default: {}", e), ctx);
                    None
                }
            }
        }
        _ => None,
    }
}

fn picker_status_suffix(is_persistent: bool) -> &'static str {
    if is_persistent {
        " (saved to config)"
    } else {
        " (session only)"
    }
}

fn effective_action_context(app: &App, ctx: AppActionContext) -> AppActionContext {
    if ctx.term_width > 0 && ctx.term_height > 0 {
        return ctx;
    }
    let size = app.ui.last_term_size;
    AppActionContext {
        term_width: size.width,
        term_height: size.height,
    }
}

fn handle_model_selection_loaded(
    app: &mut App,
    model_id: &str,
    models_response: &crate::api::ModelsResponse,
    ctx: AppActionContext,
) {
    let ctx = effective_action_context(app, ctx);
    app.ui
        .end_activity(crate::core::app::ActivityKind::ModelRequest);
    app.picker
        .remember_model_kinds(&app.session.provider_name, models_response);
    let model_kind = app
        .picker
        .known_model_kind(&app.session.provider_name, model_id)
        .unwrap_or_default();
    app.cancel_image_generation_if_active(ctx);
    {
        let mut controller = app.provider_controller();
        controller.apply_model_selection(model_id, model_kind);
    }
    let mode_suffix = if model_kind.is_image() {
        " (image mode)"
    } else {
        ""
    };
    input::set_status_message(app, format!("Model set: {}{}", model_id, mode_suffix), ctx);
}

fn selected_picker_id(app: &App) -> Option<String> {
    app.picker_state()
        .and_then(|state| state.selected_id().map(|id| id.to_string()))
}

fn selected_model_selection(app: &App) -> Option<(String, ModelKind)> {
    let id = selected_picker_id(app)?;
    let kind = app
        .model_picker_state()
        .and_then(|state| state.model_kinds.get(&id).copied())
        .unwrap_or(ModelKind::Chat);
    Some((id, kind))
}

fn push_error_app_message(app: &mut App, message: String, ctx: AppActionContext) {
    if ctx.term_width > 0 && ctx.term_height > 0 {
        let mut conversation = app.conversation();
        conversation.add_app_message(AppMessageKind::Error, message);
        app.scroll_to_latest(ctx.term_width, ctx.term_height);
    } else {
        app.conversation()
            .add_app_message(AppMessageKind::Error, message);
    }
}

fn load_default_character_if_configured(app: &mut App, ctx: AppActionContext) {
    if app.session.is_image_mode() {
        return;
    }
    let cfg = match Config::load_test_safe() {
        Ok(cfg) => cfg,
        Err(err) => {
            push_error_app_message(app, format!("Failed to load configuration: {}", err), ctx);
            return;
        }
    };
    if let Some(default_name) =
        cfg.get_default_character(&app.session.provider_name, &app.session.model)
    {
        match app.character_service.load_default_for_session(
            &app.session.provider_name,
            &app.session.model,
            &cfg,
        ) {
            Ok(Some((_name, card))) => {
                app.session.set_character(card);
                app.conversation().show_character_greeting_if_needed();
            }
            Ok(None) => {}
            Err(e) => {
                push_error_app_message(
                    app,
                    format!("Could not load default character '{}': {}", default_name, e),
                    ctx,
                );
            }
        }
    }
}

fn load_default_persona_if_configured(app: &mut App, ctx: AppActionContext) {
    if app.session.is_image_mode() || app.persona_manager.get_active_persona().is_some() {
        return;
    }

    if let Some(persona_id) = app
        .persona_manager
        .get_default_for_provider_model(&app.session.provider_name, &app.session.model)
    {
        let persona_id = persona_id.to_string();
        match app.persona_manager.set_active_persona(&persona_id) {
            Ok(()) => {
                if let Some(persona) = app.persona_manager.get_active_persona() {
                    app.update_user_display_name(persona.display_name.clone());
                }
            }
            Err(e) => {
                push_error_app_message(
                    app,
                    format!("Could not load default persona '{}': {}", persona_id, e),
                    ctx,
                );
            }
        }
    }
}

fn load_default_preset_if_configured(app: &mut App, ctx: AppActionContext) {
    if app.session.is_image_mode() || app.preset_manager.get_active_preset().is_some() {
        return;
    }

    if let Some(preset_id) = app
        .preset_manager
        .get_default_for_provider_model(&app.session.provider_name, &app.session.model)
    {
        let preset_id = preset_id.to_string();
        if let Err(e) = app.preset_manager.set_active_preset(&preset_id) {
            push_error_app_message(
                app,
                format!("Could not load default preset '{}': {}", preset_id, e),
                ctx,
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::character::card::{CharacterCard, CharacterData};
    use crate::core::app::picker::{
        ActivePicker, CharacterPickerState, ModelPickerState, PickerData,
    };
    use crate::core::config::data::{Config, Persona, Preset};
    use crate::ui::picker::{PickerItem, PickerState};
    use crate::utils::test_utils::{create_test_app, TestEnvVarGuard};
    use std::fs;
    use tempfile::tempdir;

    fn default_ctx() -> AppActionContext {
        AppActionContext {
            term_width: 80,
            term_height: 24,
        }
    }

    #[test]
    fn theme_picker_escape_reverts_preview() {
        let mut app = create_test_app();
        let ctx = default_ctx();
        let original_color = app.ui.theme.background_color;

        app.open_theme_picker().expect("theme picker opens");
        handle_picker_action(&mut app, PickerAction::PickerMoveDown, ctx);

        assert_ne!(app.ui.theme.background_color, original_color);

        handle_picker_action(&mut app, PickerAction::PickerEscape, ctx);

        assert_eq!(app.ui.theme.background_color, original_color);
        assert!(app.active_picker().is_none());
    }

    #[test]
    fn model_picker_escape_reverts_provider_transition() {
        let mut app = create_test_app();
        let ctx = default_ctx();

        app.session.provider_name = "new-prov".into();
        app.session.provider_display_name = "New Provider".into();
        app.session.model = "new-model".into();
        app.session.api_key = "new-key".into();
        app.session.base_url = "https://api.new".into();

        app.picker.in_provider_model_transition = true;
        app.picker.provider_model_transition_state = Some((
            crate::core::providers::ProviderSession {
                provider_id: "old-prov".into(),
                provider_display_name: "Old Provider".into(),
                api_key: "old-key".into(),
                base_url: "https://api.old".into(),
                protocol: Default::default(),
            },
            "old-model".into(),
            crate::api::ModelKind::Chat,
        ));

        let items = vec![PickerItem {
            id: "new-model".into(),
            label: "New Model".into(),
            metadata: None,
            inspect_metadata: None,
            sort_key: None,
        }];

        let picker_state = PickerState::new("Pick Model", items.clone(), 0);

        app.picker.active_picker = Some(ActivePicker {
            state: picker_state,
            data: PickerData::Model(Box::new(ModelPickerState {
                search_filter: String::new(),
                all_items: items,
                before_model: Some("old-model".into()),
                before_model_kind: None,
                model_kinds: Default::default(),
                has_dates: false,
            })),
        });

        handle_picker_action(&mut app, PickerAction::PickerEscape, ctx);

        assert_eq!(app.session.provider_name, "old-prov");
        assert_eq!(app.session.provider_display_name, "Old Provider");
        assert_eq!(app.session.model, "old-model");
        assert_eq!(app.session.api_key, "old-key");
        assert_eq!(app.session.base_url, "https://api.old");
        assert!(!app.picker.in_provider_model_transition);
        assert!(app.picker.provider_model_transition_state.is_none());
        assert!(app.active_picker().is_none());
        assert_eq!(app.ui.status.as_deref(), Some("Selection cancelled"));
    }

    #[test]
    fn character_picker_closes_after_selection() {
        let mut app = create_test_app();
        let ctx = default_ctx();

        let items = vec![PickerItem {
            id: "alice".to_string(),
            label: "Alice".to_string(),
            metadata: Some("A helpful assistant".to_string()),
            inspect_metadata: Some("A helpful assistant".to_string()),
            sort_key: Some("Alice".to_string()),
        }];

        let picker_state = PickerState::new("Pick Character", items.clone(), 0);
        app.picker.active_picker = Some(ActivePicker {
            state: picker_state,
            data: PickerData::Character(CharacterPickerState {
                search_filter: String::new(),
                all_items: items,
            }),
        });

        assert!(app.active_picker().is_some());
        handle_picker_action(
            &mut app,
            PickerAction::PickerApplySelection { persistent: false },
            ctx,
        );
        assert!(app.active_picker().is_none());
    }

    #[test]
    fn character_picker_marks_default_with_asterisk() {
        let mut app = create_test_app();

        let items = vec![
            PickerItem {
                id: "alice".to_string(),
                label: "alice*".to_string(),
                metadata: Some("A helpful assistant".to_string()),
                inspect_metadata: Some("A helpful assistant".to_string()),
                sort_key: Some("alice".to_string()),
            },
            PickerItem {
                id: "bob".to_string(),
                label: "bob".to_string(),
                metadata: Some("Another character".to_string()),
                inspect_metadata: Some("Another character".to_string()),
                sort_key: Some("bob".to_string()),
            },
        ];

        let picker_state = PickerState::new("Pick Character", items.clone(), 0);
        app.picker.active_picker = Some(ActivePicker {
            state: picker_state,
            data: PickerData::Character(CharacterPickerState {
                search_filter: String::new(),
                all_items: items,
            }),
        });

        let selected_item = app.picker_state().unwrap().get_selected_item().unwrap();
        assert_eq!(selected_item.label, "alice*");
    }

    #[test]
    fn model_selection_loads_default_character() {
        let mut app = create_test_app();

        let temp_dir = tempdir().unwrap();
        let cards_dir = temp_dir.path().join("cards");
        fs::create_dir_all(&cards_dir).unwrap();

        let test_card = CharacterCard {
            spec: "chara_card_v2".to_string(),
            spec_version: "2.0".to_string(),
            data: CharacterData {
                name: "alice".to_string(),
                description: "A helpful assistant".to_string(),
                personality: "Friendly".to_string(),
                scenario: "Helping users".to_string(),
                first_mes: "Hello!".to_string(),
                mes_example: "Example".to_string(),
                creator_notes: None,
                system_prompt: None,
                post_history_instructions: None,
                alternate_greetings: None,
                tags: None,
                creator: None,
                character_version: None,
            },
        };

        let card_path = cards_dir.join("alice.json");
        fs::write(&card_path, serde_json::to_string(&test_card).unwrap()).unwrap();

        let mut env_guard = TestEnvVarGuard::new();
        env_guard.set_var("CHABEAU_CONFIG_DIR", temp_dir.path());

        assert!(app.session.active_character.is_none());

        load_default_character_if_configured(&mut app, AppActionContext::default());
        load_default_persona_if_configured(&mut app, AppActionContext::default());

        assert!(app.session.active_character.is_none());
        assert!(app.persona_manager.get_active_persona().is_none());
    }

    #[test]
    fn test_load_default_persona_if_configured() {
        let mut config = Config {
            personas: vec![
                Persona {
                    id: "alice-dev".to_string(),
                    display_name: "Alice".to_string(),
                    bio: Some("A developer persona".to_string()),
                },
                Persona {
                    id: "bob-student".to_string(),
                    display_name: "Bob".to_string(),
                    bio: Some("A student persona".to_string()),
                },
            ],
            ..Default::default()
        };

        config.set_default_persona(
            "test".to_string(),
            "test-model".to_string(),
            "alice-dev".to_string(),
        );

        let mut app = create_test_app();
        app.persona_manager = crate::core::persona::PersonaManager::load_personas(&config)
            .expect("Failed to load personas");

        assert!(app.persona_manager.get_active_persona().is_none());

        load_default_persona_if_configured(&mut app, AppActionContext::default());

        let active_persona = app.persona_manager.get_active_persona();
        assert!(active_persona.is_some());
        assert_eq!(active_persona.unwrap().id, "alice-dev");
        assert_eq!(app.ui.user_display_name, "Alice");
    }

    #[test]
    fn test_load_default_persona_respects_existing_active_persona() {
        let mut config = Config {
            personas: vec![
                Persona {
                    id: "alice-dev".to_string(),
                    display_name: "Alice".to_string(),
                    bio: Some("A developer persona".to_string()),
                },
                Persona {
                    id: "bob-student".to_string(),
                    display_name: "Bob".to_string(),
                    bio: Some("A student persona".to_string()),
                },
            ],
            ..Default::default()
        };

        config.set_default_persona(
            "test".to_string(),
            "test-model".to_string(),
            "alice-dev".to_string(),
        );

        let mut app = create_test_app();
        app.persona_manager = crate::core::persona::PersonaManager::load_personas(&config)
            .expect("Failed to load personas");

        app.persona_manager
            .set_active_persona("bob-student")
            .unwrap();
        app.update_user_display_name("Bob".to_string());

        load_default_persona_if_configured(&mut app, AppActionContext::default());

        let active_persona = app.persona_manager.get_active_persona();
        assert!(active_persona.is_some());
        assert_eq!(active_persona.unwrap().id, "bob-student");
        assert_eq!(app.ui.user_display_name, "Bob");
    }

    #[test]
    fn test_load_default_preset_if_configured() {
        let mut config = Config {
            presets: vec![
                Preset {
                    id: "focus".to_string(),
                    pre: "Focus on details.".to_string(),
                    post: String::new(),
                },
                Preset {
                    id: "summary".to_string(),
                    pre: String::new(),
                    post: "Summarize at the end.".to_string(),
                },
            ],
            ..Default::default()
        };

        config.set_default_preset(
            "test".to_string(),
            "test-model".to_string(),
            "focus".to_string(),
        );

        let mut app = create_test_app();
        app.preset_manager = crate::core::preset::PresetManager::load_presets(&config)
            .expect("Failed to load presets");

        assert!(app.preset_manager.get_active_preset().is_none());

        load_default_preset_if_configured(&mut app, AppActionContext::default());

        let active = app
            .preset_manager
            .get_active_preset()
            .expect("preset active");
        assert_eq!(active.id, "focus");
    }

    #[test]
    fn test_load_default_preset_respects_existing_active_preset() {
        let mut config = Config {
            presets: vec![
                Preset {
                    id: "focus".to_string(),
                    pre: "Focus on details.".to_string(),
                    post: String::new(),
                },
                Preset {
                    id: "summary".to_string(),
                    pre: String::new(),
                    post: "Summarize at the end.".to_string(),
                },
            ],
            ..Default::default()
        };

        config.set_default_preset(
            "test".to_string(),
            "test-model".to_string(),
            "focus".to_string(),
        );

        let mut app = create_test_app();
        app.preset_manager = crate::core::preset::PresetManager::load_presets(&config)
            .expect("Failed to load presets");
        app.preset_manager
            .set_active_preset("summary")
            .expect("activate preset");

        load_default_preset_if_configured(&mut app, AppActionContext::default());

        let active = app
            .preset_manager
            .get_active_preset()
            .expect("preset active");
        assert_eq!(active.id, "summary");
    }
    #[test]
    fn model_selection_loaded_applies_discovered_model_kind() {
        use crate::core::app::ActivityKind;

        let mut app = create_test_app();
        app.session.provider_protocol.image_protocol =
            Some(crate::core::image_generation::ImageGenerationProtocol::Venice);
        app.ui.begin_activity(ActivityKind::ModelRequest);
        let models_response =
            serde_json::from_str(r#"{"data":[{"id":"venice-sd35","type":"image"}]}"#)
                .expect("models");
        handle_picker_action(
            &mut app,
            PickerAction::ModelSelectionLoaded {
                model_id: "venice-sd35".into(),
                models_response,
            },
            default_ctx(),
        );
        assert_eq!(app.session.model, "venice-sd35");
        assert_eq!(app.session.model_kind, ModelKind::Image);
        assert_eq!(app.ui.activity_kind(), None);
        assert_eq!(
            app.picker.known_model_kind("test", "venice-sd35"),
            Some(ModelKind::Image)
        );
        assert!(app
            .ui
            .status
            .as_deref()
            .is_some_and(|status| status.contains("image mode")));
    }

    #[test]
    fn model_picker_selection_switches_image_mode_and_back() {
        let mut app = create_test_app();
        let ctx = default_ctx();
        let items = vec![
            PickerItem {
                id: "venice-sd35".into(),
                label: "venice-sd35 [image]".into(),
                metadata: Some("Image generation".into()),
                inspect_metadata: None,
                sort_key: None,
            },
            PickerItem {
                id: "llama-3".into(),
                label: "llama-3".into(),
                metadata: None,
                inspect_metadata: None,
                sort_key: None,
            },
        ];
        app.picker.active_picker = Some(ActivePicker {
            state: PickerState::new("Pick Model", items.clone(), 0),
            data: PickerData::Model(Box::new(ModelPickerState {
                search_filter: String::new(),
                all_items: items.clone(),
                before_model: Some("test-model".into()),
                before_model_kind: Some(ModelKind::Chat),
                model_kinds: std::collections::HashMap::from([
                    ("venice-sd35".to_string(), ModelKind::Image),
                    ("llama-3".to_string(), ModelKind::Chat),
                ]),
                has_dates: false,
            })),
        });

        handle_picker_action(
            &mut app,
            PickerAction::PickerApplySelection { persistent: false },
            ctx,
        );
        assert_eq!(app.session.model, "venice-sd35");
        assert_eq!(app.session.model_kind, ModelKind::Image);
        assert!(app
            .ui
            .status
            .as_deref()
            .is_some_and(|status| status.contains("image mode")));

        app.picker.active_picker = Some(ActivePicker {
            state: PickerState::new("Pick Model", items.clone(), 1),
            data: PickerData::Model(Box::new(ModelPickerState {
                search_filter: String::new(),
                all_items: items,
                before_model: Some("venice-sd35".into()),
                before_model_kind: Some(ModelKind::Image),
                model_kinds: std::collections::HashMap::from([
                    ("venice-sd35".to_string(), ModelKind::Image),
                    ("llama-3".to_string(), ModelKind::Chat),
                ]),
                has_dates: false,
            })),
        });
        handle_picker_action(
            &mut app,
            PickerAction::PickerApplySelection { persistent: false },
            ctx,
        );
        assert_eq!(app.session.model, "llama-3");
        assert_eq!(app.session.model_kind, ModelKind::Chat);
        assert!(!app
            .ui
            .status
            .as_deref()
            .unwrap_or_default()
            .contains("image mode"));
    }

    #[test]
    fn model_picker_escape_restores_previous_model_kind() {
        let mut app = create_test_app();
        let ctx = default_ctx();
        app.session.model = "venice-sd35".into();
        app.session.model_kind = ModelKind::Image;
        let items = vec![PickerItem {
            id: "venice-sd35".into(),
            label: "venice-sd35 [image]".into(),
            metadata: None,
            inspect_metadata: None,
            sort_key: None,
        }];
        app.picker.active_picker = Some(ActivePicker {
            state: PickerState::new("Pick Model", items.clone(), 0),
            data: PickerData::Model(Box::new(ModelPickerState {
                search_filter: String::new(),
                all_items: items,
                before_model: Some("llama-3".into()),
                before_model_kind: Some(ModelKind::Chat),
                model_kinds: Default::default(),
                has_dates: false,
            })),
        });

        handle_picker_action(&mut app, PickerAction::PickerEscape, ctx);

        assert_eq!(app.session.model, "llama-3");
        assert_eq!(app.session.model_kind, ModelKind::Chat);
    }
}

//! Picker action reducer for navigation, filtering, and selection apply flows.
//!
//! # Ownership boundary
//! This module owns how picker-related [`super::PickerAction`] intents mutate
//! picker/inspect state and when picker transitions trigger follow-up commands.
//! It delegates concrete picker data storage to `app::picker` and status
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
//! Called from [`super::apply_action`] for `AppAction::Picker`; returns
//! jobs for whatever touches files or the keyring, and
//! [`super::AppCommand::LoadModelPicker`] when provider selection requires an
//! async model-list fetch.

use super::{input, App, AppActionContext, AppCommand, BlockingJob, PickerAction};
use crate::api::ModelKind;
use crate::app::picker::{PickerMode, NEW_ENTRY_ID};
use crate::character::{CharacterCard, CharacterService};
use crate::core::config::data::Config;
use crate::core::config::ConfigChange;
use crate::core::message::AppMessageKind;
use crate::core::session_store::delete_session;

pub(super) fn handle_picker_action(
    app: &mut App,
    action: PickerAction,
    ctx: AppActionContext,
) -> Option<AppCommand> {
    if app
        .saved_session_picker_state()
        .is_some_and(|state| state.pending_delete.is_some())
        && !is_model_load_result(&action)
    {
        return resolve_pending_session_delete(app, &action, ctx);
    }
    match action {
        PickerAction::PickerEscape => handle_picker_escape(app, ctx),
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
        PickerAction::PickerToggleSelection => handle_picker_toggle_selection(app),
        PickerAction::PickerApplySelection { persistent } => {
            handle_picker_apply_selection(app, persistent, ctx)
        }
        PickerAction::PickerDelete => handle_picker_delete(app, ctx),
        PickerAction::PickerEdit => {
            match app.current_picker_mode()? {
                PickerMode::Provider => return app.edit_selected_provider(),
                PickerMode::Mcp => return app.edit_selected_mcp_server(),
                PickerMode::Tools => return app.edit_selected_tool(),
                _ => app.edit_selected_entry(),
            }
            None
        }
        PickerAction::PickerCreate(mode) => {
            match mode {
                PickerMode::Provider => return app.create_provider(),
                PickerMode::Mcp => return app.create_mcp_server(),
                _ => app.create_entry(mode),
            }
            None
        }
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
            if app.current_picker_mode() == Some(PickerMode::Mcp) {
                let id = selected_picker_id(app)?;
                return app.open_mcp_details(&id);
            }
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
                return report_missing_models(app, &e.to_string(), ctx);
            }
            None
        }
        PickerAction::ModelPickerLoadFailed { error } => {
            app.fail_model_picker_request();
            report_missing_models(app, &error, ctx)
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
            app.ui.end_activity(crate::app::ActivityKind::ModelRequest);
            input::set_status_message(app, format!("Model error for {}: {}", model_id, error), ctx);
            None
        }
        PickerAction::EffortLevelsLoaded {
            provider,
            model,
            requested,
            models,
        } => {
            let ctx = effective_action_context(app, ctx);
            app.complete_effort_request(&provider, &model, requested, models, ctx);
            None
        }
    }
}

fn report_missing_models(app: &mut App, error: &str, ctx: AppActionContext) -> Option<AppCommand> {
    if !app.ask_for_model(error) {
        input::set_status_message(app, format!("Model picker error: {error}"), ctx);
    }
    None
}

fn is_model_load_result(action: &PickerAction) -> bool {
    matches!(
        action,
        PickerAction::ModelPickerLoaded { .. }
            | PickerAction::ModelPickerLoadFailed { .. }
            | PickerAction::ModelSelectionLoaded { .. }
            | PickerAction::ModelSelectionLoadFailed { .. }
            | PickerAction::EffortLevelsLoaded { .. }
    )
}

/// Confirms or cancels a pending session deletion. Repeated Delete presses are
/// ignored so that holding the key down can neither confirm nor cancel.
fn resolve_pending_session_delete(
    app: &mut App,
    action: &PickerAction,
    ctx: AppActionContext,
) -> Option<AppCommand> {
    if matches!(action, PickerAction::PickerDelete) {
        return None;
    }
    let item = app
        .saved_session_picker_state_mut()?
        .pending_delete
        .take()?;

    if !matches!(action, PickerAction::PickerTypeChar { ch: 'y' | 'Y' }) {
        input::set_status_message(app, "Deletion cancelled".to_string(), ctx);
        return None;
    }

    let id = item.id.clone();
    let job = BlockingJob::new(
        "Deleting session",
        move || delete_session(&id).map_err(|err| err.to_string()),
        move |app, deleted, ctx| {
            if let Err(err) = deleted {
                input::set_status_message(app, format!("Delete error: {err}"), ctx);
                return None;
            }
            if app.session.session_id == item.id {
                app.session.saved_attachments = Default::default();
                app.session.saved_conversation = None;
            }
            app.picker.remove_saved_session(&item.id);
            let is_empty = app
                .saved_session_picker_state()
                .is_some_and(|state| state.all_items.is_empty());
            input::set_status_message(app, format!("Deleted session: {}", item.label), ctx);
            if is_empty {
                close_session_picker(app)
            } else {
                None
            }
        },
    );
    Some(job.into())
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

fn handle_picker_toggle_selection(app: &mut App) -> Option<AppCommand> {
    if app.inspect_state().is_some() {
        return None;
    }
    match app.current_picker_mode() {
        Some(PickerMode::Tools) => {
            clear_tools_discard_warning(app);
            app.toggle_selected_tool();
        }
        Some(PickerMode::Mcp) => {
            let id = selected_picker_id(app)?;
            return crate::commands::toggle_mcp_server(app, &id).map(Into::into);
        }
        _ => extend_picker_filter(app, " "),
    }
    None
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
        Some(PickerMode::Mcp) => {
            if let Some(state) = app.mcp_picker_state_mut() {
                state.search_filter.pop();
                app.picker.filter_mcp_servers();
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
        Some(PickerMode::Effort) => {
            if let Some(state) = app.effort_picker_state_mut() {
                state.search_filter.pop();
                app.picker.filter_efforts();
            }
        }
        Some(PickerMode::Commands) => {
            if let Some(state) = app.command_picker_state_mut() {
                state.search_filter.pop();
                app.picker.filter_commands();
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
        Some(PickerMode::Mcp) => {
            if let Some(state) = app.mcp_picker_state_mut() {
                state.search_filter.push_str(text);
                app.picker.filter_mcp_servers();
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
        Some(PickerMode::Effort) => {
            if let Some(state) = app.effort_picker_state_mut() {
                state.search_filter.push_str(text);
                app.picker.filter_efforts();
            }
        }
        Some(PickerMode::Commands) => {
            if let Some(state) = app.command_picker_state_mut() {
                state.search_filter.push_str(text);
                app.picker.filter_commands();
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
            app.conversation().clear_status();
        }
        None => {
            input::set_status_message(app, "Nothing to inspect for this item".to_string(), ctx);
        }
    }
}

fn handle_picker_escape(app: &mut App, ctx: AppActionContext) -> Option<AppCommand> {
    if app.inspect_state().is_some() {
        app.close_inspect();
        if app.active_picker().is_some() {
            app.conversation().clear_status();
        } else {
            input::set_status_message(app, "Closed inspection".to_string(), ctx);
        }
        return None;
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
                    return Some(app.return_to_providers().into());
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
        Some(PickerMode::Preset | PickerMode::Mcp | PickerMode::Effort | PickerMode::Commands) => {
            app.close_picker();
        }
        Some(PickerMode::SavedSession) => return close_session_picker(app),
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
            }
        }
        None => {}
    }
    None
}

/// Uses the selected entry, and makes it the default if that should be `persistent`.
pub(crate) fn handle_picker_apply_selection(
    app: &mut App,
    persistent: bool,
    ctx: AppActionContext,
) -> Option<AppCommand> {
    match app.current_picker_mode()? {
        PickerMode::Theme => {
            let Some(id) = selected_picker_id(app) else {
                app.close_picker();
                return None;
            };
            let job = app
                .theme_job(id.clone(), persistent)
                .then(move |app, applied, ctx| {
                    let status = match applied {
                        Ok(()) => {
                            format!("Theme set: {}{}", id, picker_status_suffix(persistent))
                        }
                        Err(e) => format!("Theme error: {}", e),
                    };
                    input::set_status_message(app, status, ctx);
                    app.close_picker();
                    None
                });
            Some(job.into())
        }
        PickerMode::Model => {
            let Some((id, model_kind)) = selected_model_selection(app) else {
                app.close_picker();
                return None;
            };
            app.cancel_image_generation_if_active(ctx);
            app.provider_controller()
                .apply_model_selection(&id, model_kind);
            app.picker.startup_requires_model = false;
            app.close_picker();

            if !persistent || app.session.startup_env_only {
                return finish_model_selection(app, &id, model_kind, false, ctx);
            }
            let provider = app.session.provider_name.clone();
            let model = id.clone();
            let job = BlockingJob::save_config(
                move |config| {
                    config.set_default_model(provider.clone(), model);
                    config.set_default_model_kind(provider, model_kind);
                    Ok(())
                },
                move |app, saved, ctx| match saved {
                    Ok(()) => finish_model_selection(app, &id, model_kind, true, ctx),
                    Err(e) => {
                        input::set_status_message(app, format!("Model error: {}", e), ctx);
                        None
                    }
                },
            );
            Some(job.into())
        }
        PickerMode::Provider => {
            let Some(id) = selected_picker_id(app) else {
                app.close_picker();
                return None;
            };
            if id == NEW_ENTRY_ID {
                return app.create_provider();
            }
            app.cancel_image_generation_if_active(ctx);
            let job = app
                .provider_job(id.clone(), persistent)
                .then(move |app, applied, ctx| {
                    app.close_picker();
                    let needs_model = match applied {
                        Ok(needs_model) => needs_model,
                        Err(e) => {
                            let status = format!("Provider error: {}", e);
                            input::set_status_message(app, status, ctx);
                            return None;
                        }
                    };
                    let status =
                        format!("Provider set: {}{}", id, picker_status_suffix(persistent));
                    input::set_status_message(app, status, ctx);
                    if !needs_model {
                        return load_roleplay_defaults(app);
                    }
                    if app.picker.startup_requires_provider {
                        app.picker.startup_requires_provider = false;
                        app.picker.startup_requires_model = true;
                    }
                    open_model_picker(app)
                });
            Some(job.into())
        }
        PickerMode::Mcp => {
            let id = selected_picker_id(app)?;
            if id == NEW_ENTRY_ID {
                return app.create_mcp_server();
            }
            app.open_mcp_details(&id)
        }
        PickerMode::Character => app.apply_selected_character(persistent),
        PickerMode::Persona => app.apply_selected_persona(persistent),
        PickerMode::Preset => app.apply_selected_preset(persistent),
        PickerMode::Effort => app.apply_selected_effort(persistent),
        PickerMode::SavedSession => {
            let Some(id) = selected_picker_id(app) else {
                app.close_picker();
                return None;
            };
            let job = crate::commands::load_session_job(app, &id).then(move |app, loaded, ctx| {
                match loaded {
                    // Loading has already set a status, which may carry a warning.
                    Ok(()) if ctx.term_width > 0 && ctx.term_height > 0 => {
                        app.scroll_to_latest(ctx.term_width, ctx.term_height);
                    }
                    Ok(()) => {}
                    Err(e) => input::set_status_message(app, format!("Load error: {e}"), ctx),
                }
                close_session_picker(app)
            });
            Some(job.into())
        }
        PickerMode::Tools => Some(save_tools_selection(app).into()),
        // The event loop runs these, since some of them stand for a key.
        PickerMode::Commands => None,
    }
}

/// Closes the saved-session picker. After `chabeau resume`, a provider or model
/// may still have to be chosen, unless the loaded session came with both.
fn close_session_picker(app: &mut App) -> Option<AppCommand> {
    app.close_picker();
    if !app.session.base_url.is_empty() && !app.session.model.is_empty() {
        app.picker.startup_requires_provider = false;
        app.picker.startup_requires_model = false;
        None
    } else if app.picker.startup_requires_provider {
        Some(app.provider_picker_job().into())
    } else if app.picker.startup_requires_model {
        open_model_picker(app)
    } else {
        None
    }
}

fn save_tools_selection(app: &App) -> BlockingJob {
    let enabled = app.picker.selected_tool_ids();
    let (cross_provider_access, allow_interactive_commands, allow_local_addresses) =
        app.picker.selected_permission_scopes();
    let apply = move |config: &mut Config| {
        config.builtin_tools.enabled = enabled;
        config.builtin_tools.cross_provider_access = cross_provider_access;
        config.builtin_tools.allow_interactive_commands = allow_interactive_commands;
        config.builtin_tools.allow_local_addresses = allow_local_addresses;
    };
    let save = apply.clone();
    BlockingJob::save_config(
        move |config| {
            save(config);
            Ok(())
        },
        move |app, saved, ctx| {
            apply(&mut app.config);
            let persist_note = if saved.is_ok() {
                "saved to config.toml"
            } else {
                "config.toml not saved"
            };
            let mut message = format!(
                "Built-in tools: {} enabled",
                app.config.builtin_tools.enabled.len()
            );
            let scopes = [
                ("cross-provider access", cross_provider_access),
                ("interactive commands", allow_interactive_commands),
                ("local addresses", allow_local_addresses),
            ];
            let allowed = scopes.iter().filter(|(_, allowed)| *allowed);
            let allowed: Vec<_> = allowed.map(|(name, _)| *name).collect();
            if !allowed.is_empty() {
                message.push_str(&format!(" • allowed: {}", allowed.join(", ")));
            }
            input::set_status_message(app, format!("{message} ({persist_note})"), ctx);
            app.close_picker();
            None
        },
    )
}

pub(crate) fn finish_model_selection(
    app: &mut App,
    id: &str,
    model_kind: ModelKind,
    saved: bool,
    ctx: AppActionContext,
) -> Option<AppCommand> {
    let mode_suffix = if model_kind.is_image() {
        " (image mode)"
    } else {
        ""
    };
    let status = format!(
        "Model set: {}{}{}",
        id,
        mode_suffix,
        picker_status_suffix(saved)
    );
    input::set_status_message(app, status, ctx);
    load_roleplay_defaults(app)
}

fn open_model_picker(app: &mut App) -> Option<AppCommand> {
    Some(AppCommand::LoadModelPicker(
        app.prepare_model_picker_request(),
    ))
}

fn handle_picker_delete(app: &mut App, ctx: AppActionContext) -> Option<AppCommand> {
    let mode = app.current_picker_mode()?;
    if matches!(mode, PickerMode::Commands | PickerMode::Mcp) {
        return None;
    }
    if mode == PickerMode::SavedSession {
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
            "Not the default, so nothing to remove".to_string(),
            ctx,
        );
        return None;
    }

    let provider = app.session.provider_name.clone();
    let model = app.session.model.clone();
    type Reopen = fn(&mut App) -> Option<AppCommand>;
    let (change, reopen): (ConfigChange, Reopen) = match mode {
        PickerMode::Model => (
            Box::new(move |config| {
                config.unset_default_model(&provider);
                Ok(())
            }),
            open_model_picker,
        ),
        PickerMode::Theme => (
            Box::new(|config| {
                config.theme = None;
                Ok(())
            }),
            |app| Some(app.theme_picker_job().into()),
        ),
        PickerMode::Provider => (
            Box::new(|config| {
                config.default_provider = None;
                Ok(())
            }),
            |app| Some(app.provider_picker_job().into()),
        ),
        PickerMode::Character => (
            Box::new(move |config| {
                config.unset_default_character(&provider, &model);
                Ok(())
            }),
            |app| Some(app.character_picker_job().into()),
        ),
        PickerMode::Persona => (
            app.persona_manager
                .unset_default_for_provider_model(&provider, &model),
            |app| {
                app.open_persona_picker();
                None
            },
        ),
        PickerMode::Preset => (
            app.preset_manager
                .unset_default_for_provider_model(&provider, &model),
            |app| {
                app.open_preset_picker();
                None
            },
        ),
        PickerMode::Effort => (
            Box::new(move |config| {
                config.set_default_effort(&provider, &model, None);
                Ok(())
            }),
            |app| {
                app.default_effort_removed();
                None
            },
        ),
        PickerMode::SavedSession | PickerMode::Tools | PickerMode::Commands | PickerMode::Mcp => {
            return None
        }
    };

    let job = BlockingJob::save_config(change, move |app, saved, ctx| match saved {
        Ok(()) => {
            input::set_status_message(app, format!("Removed default: {}", selected_id), ctx);
            reopen(app)
        }
        Err(e) => {
            input::set_status_message(app, format!("Error removing default: {}", e), ctx);
            None
        }
    });
    Some(job.into())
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
    app.ui.end_activity(crate::app::ActivityKind::ModelRequest);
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
        conversation.add_command_output(AppMessageKind::Error, message);
        app.scroll_to_latest(ctx.term_width, ctx.term_height);
    } else {
        app.conversation()
            .add_command_output(AppMessageKind::Error, message);
    }
}

/// Activates the default character, persona and preset for the current provider
/// and model.
fn load_roleplay_defaults(app: &App) -> Option<AppCommand> {
    if app.session.is_image_mode() {
        return None;
    }
    let mut service = app.character_service.clone();
    let provider = app.session.provider_name.clone();
    let model = app.session.model.clone();
    let job = BlockingJob::new(
        "Loading character",
        move || {
            let card = load_default_character(&mut service, &provider, &model);
            (service, card)
        },
        |app, (service, card), ctx| {
            app.character_service = service;
            match card {
                Ok(Some(card)) => {
                    app.session.set_character(card);
                    app.conversation().show_character_greeting_if_needed();
                }
                Ok(None) => {}
                Err(err) => push_error_app_message(app, err, ctx),
            }
            load_default_persona_if_configured(app, ctx);
            load_default_preset_if_configured(app, ctx);
            None
        },
    );
    Some(job.into())
}

fn load_default_character(
    service: &mut CharacterService,
    provider: &str,
    model: &str,
) -> Result<Option<CharacterCard>, String> {
    let config =
        Config::load_test_safe().map_err(|err| format!("Failed to load configuration: {}", err))?;
    let Some(name) = config.get_default_character(provider, model) else {
        return Ok(None);
    };
    service
        .resolve_by_name(name)
        .map(Some)
        .map_err(|err| format!("Could not load default character '{}': {}", name, err))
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
    use crate::app::picker::{ActivePicker, CharacterPickerState, ModelPickerState, PickerData};
    use crate::character::card::{CharacterCard, CharacterData};
    use crate::core::config::data::{Config, Persona, Preset};
    use crate::ui::picker::{PickerItem, PickerState};
    use crate::utils::test_utils::{create_test_app, TestEnvVarGuard};
    use std::fs;
    use tempfile::tempdir;

    /// Applies a picker action along with the blocking jobs it leads to.
    fn handle_picker_action(
        app: &mut App,
        action: PickerAction,
        ctx: AppActionContext,
    ) -> Option<AppCommand> {
        match super::handle_picker_action(app, action, ctx) {
            Some(AppCommand::Blocking(job)) => app.run_job_inline(job, ctx),
            command => command,
        }
    }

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

        app.open_theme_picker();
        handle_picker_action(&mut app, PickerAction::PickerMoveToEnd, ctx);

        assert_ne!(app.ui.theme.background_color, original_color);

        handle_picker_action(&mut app, PickerAction::PickerEscape, ctx);

        assert_eq!(app.ui.theme.background_color, original_color);
        assert!(app.active_picker().is_none());
    }

    #[test]
    fn closing_the_session_picker_returns_to_a_needed_startup_picker() {
        for (base_url, model, expected) in [
            ("", "", Some("Loading providers")),
            ("https://example.invalid", "test-model", None),
        ] {
            let mut app = create_test_app();
            app.session.base_url = base_url.to_string();
            app.session.model = model.to_string();
            app.picker.startup_requires_provider = true;
            app.picker.open_saved_session_picker(Vec::new());

            // The job is not run, because it would read the keyring.
            let command =
                super::handle_picker_action(&mut app, PickerAction::PickerEscape, default_ctx());

            assert!(app.active_picker().is_none());
            let next = match &command {
                Some(AppCommand::Blocking(job)) => Some(job.description()),
                Some(_) => panic!("expected a job"),
                None => None,
            };
            assert_eq!(next, expected);
            assert_eq!(app.picker.startup_requires_provider, expected.is_some());
        }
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

        let picker_state = PickerState::new("Models", items.clone(), 0);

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

        let picker_state = PickerState::new("Characters", items.clone(), 0);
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

        let picker_state = PickerState::new("Characters", items.clone(), 0);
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

        let Some(AppCommand::Blocking(job)) = load_roleplay_defaults(&app) else {
            panic!("expected a job");
        };
        app.run_job_inline(job, AppActionContext::default());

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
        use crate::app::ActivityKind;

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
            state: PickerState::new("Models", items.clone(), 0),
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
            state: PickerState::new("Models", items.clone(), 1),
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
    fn saving_a_model_selection_remembers_its_kind() {
        use crate::utils::test_utils::with_test_config_env;

        with_test_config_env(|root| {
            let mut app = create_test_app();
            let items = vec![PickerItem {
                id: "venice-sd35".into(),
                label: "venice-sd35 [image]".into(),
                metadata: None,
                inspect_metadata: None,
                sort_key: None,
            }];
            app.picker.active_picker = Some(ActivePicker {
                state: PickerState::new("Models", items.clone(), 0),
                data: PickerData::Model(Box::new(ModelPickerState {
                    search_filter: String::new(),
                    all_items: items,
                    before_model: Some("test-model".into()),
                    before_model_kind: Some(ModelKind::Chat),
                    model_kinds: std::collections::HashMap::from([(
                        "venice-sd35".to_string(),
                        ModelKind::Image,
                    )]),
                    has_dates: false,
                })),
            });

            handle_picker_action(
                &mut app,
                PickerAction::PickerApplySelection { persistent: true },
                default_ctx(),
            );

            assert_eq!(app.session.model, "venice-sd35");
            assert!(app
                .ui
                .status
                .as_deref()
                .is_some_and(|status| status.contains("saved to config")));
            let config =
                Config::load_from_path(&root.join("chabeau/config.toml")).expect("load config");
            assert_eq!(
                config.get_default_model("test").map(String::as_str),
                Some("venice-sd35")
            );
            assert_eq!(config.get_default_model_kind("test"), ModelKind::Image);
        });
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
            state: PickerState::new("Models", items.clone(), 0),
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

use super::{update_scroll_after_command, App, AppActionContext, AppCommand, CommandAction};
use crate::app::actions::streaming;
use crate::app::{BlockingJob, StreamingAction};
use crate::commands::{is_command, process_input, save_session_job, CommandResult};
use crate::core::message::Message;

pub(super) fn handle_command_action(
    app: &mut App,
    action: CommandAction,
    ctx: AppActionContext,
) -> Option<AppCommand> {
    match action {
        CommandAction::ProcessCommand { input } => handle_process_command(app, input, ctx),
        CommandAction::CompleteInPlaceEdit { index, new_text } => {
            app.complete_in_place_edit(index, new_text);
            None
        }
        CommandAction::CompleteAssistantEdit { content } => {
            app.complete_assistant_edit(content);
            update_scroll_after_command(app, ctx);
            None
        }
        CommandAction::DeleteFromMessage { index } => {
            cut_history(app, index, ctx);
            None
        }
        CommandAction::EditFromMessage { index } => {
            edit_from_message(app, index, ctx);
            None
        }
        CommandAction::CopyText {
            text,
            copied,
            failed,
        } => Some(super::copy_text(text, copied, failed)),
        CommandAction::SaveAndQuit => Some(save_and_quit(app).into()),
    }
}

fn save_and_quit(app: &App) -> BlockingJob {
    save_session_job(app, None).then(|app, saved, _| {
        match saved {
            Ok(_) => {
                app.ui.print_transcript_on_exit = true;
                app.request_exit();
            }
            Err(e) => app.conversation().set_status(e),
        }
        None
    })
}

/// Removes a user or assistant message and everything after it. Returns the
/// message, or `None` if there is none at `index`.
fn cut_history(app: &mut App, index: usize, ctx: AppActionContext) -> Option<Message> {
    let message = app
        .ui
        .messages
        .get(index)
        .filter(|message| message.is_user() || message.is_assistant())?
        .clone();
    app.conversation().cut_history(index);
    app.end_tool_operation_if_active();
    app.ui.exit_edit_select_mode();
    app.scroll_to_latest(ctx.term_width, ctx.term_height);
    Some(message)
}

fn edit_from_message(app: &mut App, index: usize, ctx: AppActionContext) {
    let Some(message) = cut_history(app, index, ctx) else {
        return;
    };
    app.ui.stash_draft();
    app.ui.restore_attachments(&message);
    if message.is_user() {
        app.ui.set_input_text(message.content);
    } else {
        app.ui.set_input_text_for_assistant_edit(message.content);
    }
    app.ui.focus_input();
    app.scroll_to_latest(ctx.term_width, ctx.term_height);
}

fn handle_process_command(
    app: &mut App,
    input: String,
    ctx: AppActionContext,
) -> Option<AppCommand> {
    if input.trim().is_empty() {
        return None;
    }

    // Attachments before a command stay in the input for the next message.
    let leading = app.ui.leading_placeholders(&input);
    let (placeholders, command) = input.split_at(leading);
    let input = if leading > 0 && is_command(command) {
        app.ui.insert_input_text(placeholders);
        command
    } else {
        &input
    };

    let result = process_input(app, input);
    apply_command_result(app, result, ctx)
}

fn apply_command_result(
    app: &mut App,
    result: CommandResult,
    ctx: AppActionContext,
) -> Option<AppCommand> {
    match result {
        CommandResult::Blocking(job) => Some(job.then(apply_command_result).into()),
        CommandResult::Continue => {
            app.conversation().show_character_greeting_if_needed();
            update_scroll_after_command(app, ctx);
            None
        }
        CommandResult::ContinueWithTranscriptFocus => {
            app.conversation().show_character_greeting_if_needed();
            app.ui.focus_transcript();
            update_scroll_after_command(app, ctx);
            None
        }
        CommandResult::ProcessAsMessage(message) => {
            let action = StreamingAction::SubmitMessage { message };
            streaming::handle_streaming_action(app, action, ctx)
        }
        CommandResult::OpenModelPicker => Some(AppCommand::LoadModelPicker(
            app.prepare_model_picker_request(),
        )),
        CommandResult::ResolveModelSelection { model_id } => Some(
            AppCommand::ResolveModelSelection(app.prepare_model_picker_request(), model_id),
        ),
        CommandResult::LoadEffortLevels { requested } => Some(AppCommand::LoadEffortLevels {
            request: app.prepare_model_picker_request(),
            model: app.session.model.clone(),
            requested,
        }),
        CommandResult::OpenProviderPicker => Some(app.provider_picker_job().into()),
        CommandResult::OpenThemePicker => Some(app.theme_picker_job().into()),
        CommandResult::OpenToolsPicker => Some(app.tools_picker_job().into()),
        CommandResult::OpenCharacterPicker => Some(app.character_picker_job().into()),
        CommandResult::OpenPersonaPicker => {
            app.open_persona_picker();
            None
        }
        CommandResult::OpenPresetPicker => {
            app.open_preset_picker();
            None
        }
        CommandResult::Compact(job) => Some(AppCommand::Compact(job, ctx)),
        CommandResult::Refine(prompt) => {
            let action = StreamingAction::RefineLastMessage { prompt };
            streaming::handle_streaming_action(app, action, ctx)
        }
        CommandResult::RunMcpPrompt(request) => Some(AppCommand::RunMcpPrompt(request)),
        CommandResult::SignInMcp { server_id } => Some(app.start_mcp_sign_in(&server_id).into()),
        CommandResult::RefreshMcp { server_id } => Some(AppCommand::RefreshMcp {
            server_id,
            setup: None,
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::utils::test_utils::create_test_app;

    fn default_ctx() -> AppActionContext {
        AppActionContext {
            term_width: 80,
            term_height: 24,
        }
    }

    #[test]
    fn process_command_submits_message() {
        let mut app = create_test_app();
        let ctx = default_ctx();
        let cmd = handle_command_action(
            &mut app,
            CommandAction::ProcessCommand {
                input: "hello there".into(),
            },
            ctx,
        );

        assert!(matches!(cmd, Some(AppCommand::SpawnStream(_))));
    }

    #[test]
    fn process_command_opens_theme_picker() {
        let mut app = create_test_app();
        let ctx = default_ctx();

        let Some(AppCommand::Blocking(job)) = handle_command_action(
            &mut app,
            CommandAction::ProcessCommand {
                input: "/theme".into(),
            },
            ctx,
        ) else {
            panic!("expected a job");
        };
        app.run_job_inline(job, ctx);

        assert!(app.active_picker().is_some());
    }

    #[test]
    fn help_command_focuses_transcript() {
        let mut app = create_test_app();
        let ctx = default_ctx();
        app.ui.focus_input();

        let cmd = handle_command_action(
            &mut app,
            CommandAction::ProcessCommand {
                input: "/help".into(),
            },
            ctx,
        );

        assert!(cmd.is_none());
        assert!(app.ui.is_transcript_focused());
    }

    #[test]
    fn mcp_command_opens_a_window() {
        let mut app = create_test_app();
        let ctx = default_ctx();
        app.ui.focus_input();
        app.config
            .mcp_servers
            .push(crate::core::config::data::McpServerConfig {
                id: "alpha".to_string(),
                display_name: "Alpha MCP".to_string(),
                transport: None,
                base_url: Some("https://mcp.example.com".to_string()),
                command: None,
                args: None,
                env: None,
                secret_name: None,
                headers: None,
                enabled: Some(true),
                allowed_tools: None,
                protocol_version: None,
                tool_payloads: None,
                tool_payload_window: None,
                tool_timeout: None,
                instructions: None,
                yolo: None,
            });
        app.mcp = crate::mcp::client::McpClientManager::from_config(&app.config);

        let cmd = handle_command_action(
            &mut app,
            CommandAction::ProcessCommand {
                input: "/mcp alpha".into(),
            },
            ctx,
        );

        assert!(matches!(cmd, Some(AppCommand::RefreshMcp { .. })));
        assert_eq!(app.inspect_state().unwrap().title, "Alpha MCP");
    }
}

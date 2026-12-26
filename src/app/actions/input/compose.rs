use super::super::{picker, PickerAction};
use super::{App, AppActionContext, AppCommand, ComposeAction};

pub(super) fn handle_compose_action(
    app: &mut App,
    action: ComposeAction,
    ctx: AppActionContext,
) -> Option<AppCommand> {
    match action {
        ComposeAction::ToggleComposeMode => {
            app.toggle_compose_mode();
            None
        }
        ComposeAction::CancelFilePrompt => {
            app.cancel_file_prompt();
            None
        }
        ComposeAction::CancelMcpPromptInput => {
            app.ui.cancel_mcp_prompt_input();
            None
        }
        ComposeAction::CancelInPlaceEdit => {
            if app.has_in_place_edit() {
                app.cancel_in_place_edit();
                app.ui.finish_input();
            }
            None
        }
        ComposeAction::FinishInput => {
            app.ui.finish_input();
            None
        }
        ComposeAction::CompletePath => crate::commands::complete_path_job(app).map(Into::into),
        ComposeAction::Paste { text } => {
            if app.active_picker().is_some() {
                return picker::handle_picker_action(app, PickerAction::PickerPaste { text }, ctx);
            }
            if app.ui.accepts_text() && app.inspect_state().is_none() {
                app.insert_into_input(&text);
            }
            None
        }
    }
}

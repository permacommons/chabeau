use super::{App, AppCommand, ComposeAction};

pub(super) fn handle_compose_action(app: &mut App, action: ComposeAction) -> Option<AppCommand> {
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
        ComposeAction::InsertIntoInput { text } => {
            if !text.is_empty() {
                app.insert_into_input(&text);
            }
            None
        }
    }
}

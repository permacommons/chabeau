mod command;
mod compose;
mod inspect;
mod status;

use super::{App, AppAction, AppActionContext, AppCommand, BlockingJob};

pub(crate) use status::set_status_message;

pub enum InputAction {
    Compose(ComposeAction),
    Command(CommandAction),
    Inspect(InspectAction),
    Status(StatusAction),
}

pub enum ComposeAction {
    ToggleComposeMode,
    CancelFilePrompt,
    CancelInPlaceEdit,
    FinishInput,
    /// Pasted text, for whichever part of the interface takes text right now.
    Paste {
        text: String,
    },
    /// Pastes the system clipboard, attaching an image or copied files.
    PasteClipboard {
        image_only: bool,
    },
    /// Completes a file name for `/attach`.
    CompletePath,
}

pub enum CommandAction {
    ProcessCommand {
        input: String,
    },
    CompleteInPlaceEdit {
        index: usize,
        new_text: String,
    },
    CompleteAssistantEdit {
        content: String,
    },
    /// Removes a message and everything after it.
    DeleteFromMessage {
        index: usize,
    },
    /// Like `DeleteFromMessage`, and puts the message's text in the input.
    EditFromMessage {
        index: usize,
    },
    /// Copies text to the system clipboard and shows how it went.
    CopyText {
        text: String,
        copied: String,
        failed: String,
    },
    /// Saves the session and quits, or stays open if saving fails.
    SaveAndQuit,
}

pub enum InspectAction {
    Open,
    ToggleView,
    Step {
        delta: i32,
    },
    Copy,
    ToggleDecode,
    /// Connects to the MCP server in the window again, and loads its lists.
    ReloadServer,
    /// Turns the MCP server in the window on or off.
    ToggleServer,
    /// Exports the images and files that came with the inspected result.
    SaveAttachments,
}

pub enum StatusAction {
    SetStatus { message: String },
    ClearStatus,
}

pub(super) fn handle_input_action(
    app: &mut App,
    action: InputAction,
    ctx: AppActionContext,
) -> Option<AppCommand> {
    match action {
        InputAction::Compose(action) => compose::handle_compose_action(app, action, ctx),
        InputAction::Command(action) => command::handle_command_action(app, action, ctx),
        InputAction::Inspect(action) => inspect::handle_inspect_action(app, action, ctx),
        InputAction::Status(action) => status::handle_status_action(app, action, ctx),
    }
}

/// Copies text in the background, then shows `copied`, or `failed` and the reason.
pub(crate) fn copy_text(text: String, copied: String, failed: String) -> AppCommand {
    BlockingJob::new(
        "Copying to clipboard",
        move || crate::utils::clipboard::copy_to_clipboard(&text),
        move |app, result, ctx| {
            let status = match result {
                Ok(()) => copied,
                Err(reason) => format!("{failed}: {reason}"),
            };
            set_status_message(app, status, ctx);
            None
        },
    )
    .into()
}

pub(super) fn update_scroll_after_command(app: &mut App, ctx: AppActionContext) {
    if ctx.term_width == 0 || ctx.term_height == 0 {
        return;
    }

    app.scroll_to_latest(ctx.term_width, ctx.term_height);
}

impl From<ComposeAction> for InputAction {
    fn from(value: ComposeAction) -> Self {
        Self::Compose(value)
    }
}

impl From<CommandAction> for InputAction {
    fn from(value: CommandAction) -> Self {
        Self::Command(value)
    }
}

impl From<InspectAction> for InputAction {
    fn from(value: InspectAction) -> Self {
        Self::Inspect(value)
    }
}

impl From<StatusAction> for InputAction {
    fn from(value: StatusAction) -> Self {
        Self::Status(value)
    }
}

impl From<InputAction> for AppAction {
    fn from(value: InputAction) -> Self {
        Self::Input(value)
    }
}

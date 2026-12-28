//! Slash command processing and routing.

mod handlers;
mod mcp_prompt_parser;
mod refine;
mod registry;

pub(crate) use handlers::attach::{
    attach_files, complete_path_job, path_argument, read_file, single_path,
};
pub(crate) use handlers::mcp::toggle_mcp_server;
pub(crate) use handlers::session::{load_session_job, save_session_job, session_picker_job};
pub use registry::{all_commands, matching_commands, CommandInvocation};

use crate::api::neutral::Effort;
use crate::app::{App, BlockingJob};
use registry::DispatchOutcome;

/// Result of processing a command or user input.
pub enum CommandResult {
    Continue,
    /// Work that has to happen without the app lock before the result is known.
    Blocking(BlockingJob<CommandResult>),
    ContinueWithTranscriptFocus,
    ProcessAsMessage(String),
    OpenModelPicker,
    OpenToolsPicker,
    ResolveModelSelection {
        model_id: String,
    },
    OpenProviderPicker,
    OpenThemePicker,
    OpenCharacterPicker,
    OpenPersonaPicker,
    OpenPresetPicker,
    /// Find out which effort levels the model supports, then set the requested one
    /// or offer a choice.
    LoadEffortLevels {
        requested: Option<Effort>,
    },
    Refine(String),
    RunMcpPrompt(crate::core::tool_call::McpPromptRequest),
    SignInMcp {
        server_id: String,
    },
    RefreshMcp {
        server_id: String,
    },
}

/// Whether the input runs one of Chabeau's commands.
pub fn is_command(input: &str) -> bool {
    matches!(
        registry::registry().dispatch(input),
        DispatchOutcome::Invocation(_)
    )
}

/// Processes user input and dispatches commands.
pub fn process_input(app: &mut App, input: &str) -> CommandResult {
    match registry::registry().dispatch(input) {
        DispatchOutcome::NotACommand | DispatchOutcome::UnknownCommand => {
            if let Some(result) = handlers::mcp::handle_prompt_invocation(app, input) {
                return result;
            }
            CommandResult::ProcessAsMessage(input.to_string())
        }
        DispatchOutcome::Invocation(invocation) => {
            let handler = invocation.command.handler;
            handler(app, invocation)
        }
    }
}

#[cfg(test)]
mod tests;

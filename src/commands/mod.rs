//! Slash command processing and routing.

mod compact;
mod handlers;
mod mcp_prompt_parser;
mod refine;
mod registry;

pub(crate) use handlers::attach::{
    attach_files, complete_path_job, path_argument, read_file, single_path,
};
pub(crate) use handlers::mcp::toggle_mcp_server;
pub(crate) use handlers::session::{load_session_job, save_session_job, session_picker_job};
use ratatui::{
    crossterm::style::Colored,
    style::{Modifier, Style},
    text::{Line, Span},
};
pub use registry::{all_commands, matching_commands};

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
    Compact(Box<crate::app::compaction::Job>),
    Refine(String),
    RunMcpPrompt(crate::core::tool_call::McpPromptRequest),
    SignInMcp {
        server_id: String,
    },
    RefreshMcp {
        server_id: String,
    },
}

/// Highlight command names and literal arguments in plain UI hints. Keep the
/// text intact so wrapping, clipping and copying use the same visible widths.
pub(crate) fn hint_line(text: String, style: Style, accent: Style) -> Line<'static> {
    if !text.contains('/') {
        return Line::from(Span::styled(text, style));
    }
    let command_style = if accent.fg == style.fg || Colored::ansi_color_disabled_memoized() {
        // Keep the surrounding colors so a color reset cannot clear the underline.
        style.add_modifier(Modifier::UNDERLINED)
    } else {
        style.patch(accent)
    };
    let mut line = Line::default();
    let mut start = 0;
    for (index, _) in text.match_indices('/') {
        if index < start || (index != 0 && !text[..index].ends_with(char::is_whitespace)) {
            continue;
        }
        let tail = &text[index..];
        let len = registry::hint_command_len(tail);
        if len == 0 {
            continue;
        }
        let len = if text[..index].trim() == "Usage:" {
            tail.trim_end().len()
        } else {
            len
        };
        if start < index {
            line.push_span(Span::styled(text[start..index].to_owned(), style));
        }
        line.push_span(Span::styled(tail[..len].to_owned(), command_style));
        start = index + len;
    }
    if start < text.len() {
        line.push_span(Span::styled(text[start..].to_owned(), style));
    }
    line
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

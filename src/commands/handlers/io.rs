use super::{required_arg, usage_status};
use crate::app::actions::dump_job;
use crate::app::{App, BlockingJob};
use crate::commands::registry::CommandInvocation;
use crate::commands::CommandResult;
use crate::core::export::ExportError;
use crate::core::message::AppMessageKind;
use crate::utils::logging::LoggingState;
use chrono::Utc;

const USAGE_LOG: &str = "Usage: /log [filename]";
const USAGE_DUMP: &str = "Usage: /dump [filename]";

pub(crate) fn handle_log(app: &mut App, invocation: CommandInvocation<'_>) -> CommandResult {
    match invocation.args_len() {
        0 => {
            let timestamp = chrono::Local::now()
                .format("%Y-%m-%d %H:%M:%S %Z")
                .to_string();
            let was_active = app.session.logging.is_active();
            let log_message = if was_active {
                format!("Logging paused at {}", timestamp)
            } else {
                format!("Logging resumed at {}", timestamp)
            };

            match app.session.logging.toggle_logging(&log_message) {
                Ok(message) => {
                    app.conversation()
                        .add_command_output(AppMessageKind::Log, log_message);
                    app.conversation().set_status(message);
                    CommandResult::Continue
                }
                Err(e) => {
                    app.conversation().set_status(format!("Log error: {}", e));
                    CommandResult::Continue
                }
            }
        }
        1 => {
            let Some(filename) = required_arg(app, &invocation, 0, USAGE_LOG) else {
                return CommandResult::Continue;
            };
            let path = filename.to_string();
            CommandResult::Blocking(BlockingJob::new(
                "Opening log file",
                move || {
                    let writable = LoggingState::check_writable(&path);
                    writable.map(|()| path).map_err(|e| e.to_string())
                },
                |app, checked, _| {
                    let status = match checked {
                        Ok(path) => {
                            let status = app.session.logging.start(path);
                            let timestamp = chrono::Local::now().format("%Y-%m-%d %H:%M:%S %Z");
                            app.conversation().add_command_output(
                                AppMessageKind::Log,
                                format!("Logging started at {}", timestamp),
                            );
                            status
                        }
                        Err(e) => format!("Logfile error: {}", e),
                    };
                    app.conversation().set_status(status);
                    CommandResult::Continue
                },
            ))
        }
        _ => usage_status(app, USAGE_LOG),
    }
}

pub(crate) fn handle_copy(app: &mut App, _invocation: CommandInvocation<'_>) -> CommandResult {
    let replies = app.ui.messages.iter().rev();
    let mut replies = replies.filter(|message| message.is_assistant());
    let Some(reply) = replies.find(|reply| !reply.content.trim().is_empty()) else {
        app.conversation().set_status("No reply to copy");
        return CommandResult::Continue;
    };
    let text = reply.content.clone();
    CommandResult::Blocking(BlockingJob::new(
        "Copying to clipboard",
        move || crate::utils::clipboard::copy_to_clipboard(&text),
        |app, result, _| {
            let status = match result {
                Ok(()) => "Copied reply".to_string(),
                Err(reason) => format!("Can't copy: {reason}"),
            };
            app.conversation().set_status(status);
            CommandResult::Continue
        },
    ))
}

pub(crate) fn handle_dump(app: &mut App, invocation: CommandInvocation<'_>) -> CommandResult {
    let (filename, is_default_name) = match invocation.args_len() {
        0 => {
            let timestamp = Utc::now().format("%Y-%m-%d");
            (format!("chabeau-log-{}.txt", timestamp), true)
        }
        1 => {
            let Some(filename) = required_arg(app, &invocation, 0, USAGE_DUMP) else {
                return CommandResult::Continue;
            };
            (filename.to_string(), false)
        }
        _ => return usage_status(app, USAGE_DUMP),
    };

    let job = match dump_job(app, filename.clone(), false) {
        Ok(job) => job,
        Err(e) => {
            app.conversation().set_status(format!("Dump error: {}", e));
            return CommandResult::Continue;
        }
    };
    CommandResult::Blocking(job.then(move |app, dumped, _| {
        let status = match dumped {
            Ok(()) => format!("Dumped: {}", filename),
            Err(ExportError::AlreadyExists) if is_default_name => {
                app.ui.start_file_prompt_dump(filename);
                "Log file already exists.".to_string()
            }
            Err(ExportError::AlreadyExists) => format!(
                "Dump error: File '{}' already exists. Please specify a different filename with /dump <filename>.",
                filename
            ),
            Err(e) => format!("Dump error: {}", e),
        };
        app.conversation().set_status(status);
        CommandResult::Continue
    }))
}

//! External editor integration
//!
//! This module handles integration with external text editors for composing longer messages.

use std::error::Error;
use std::fmt;
use std::fs;
use std::io;

use tempfile::NamedTempFile;
use tokio::process::Command;

use crate::utils::terminal_handoff::{HandoffError, RawMode, TerminalHandoffGuard};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExternalEditorOutcome {
    pub message: Option<String>,
    pub status: Option<String>,
    pub clear_input: bool,
}

impl ExternalEditorOutcome {
    fn with_status<S: Into<String>>(status: S) -> Self {
        Self {
            message: None,
            status: Some(status.into()),
            clear_input: false,
        }
    }

    fn with_message(message: String) -> Self {
        Self {
            message: Some(message),
            status: None,
            clear_input: true,
        }
    }
}

#[derive(Debug)]
pub enum ExternalEditorError {
    /// The editor could not be launched or its output could not be read.
    Editor(Box<dyn Error>),
    /// The terminal could not be restored after handing it to the editor.
    Terminal(Box<dyn Error>),
}

impl ExternalEditorError {
    fn editor<E: Into<Box<dyn Error>>>(error: E) -> Self {
        Self::Editor(error.into())
    }

    fn terminal<E: Into<Box<dyn Error>>>(error: E) -> Self {
        Self::Terminal(error.into())
    }
}

impl fmt::Display for ExternalEditorError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Editor(error) | Self::Terminal(error) => write!(f, "{error}"),
        }
    }
}

impl Error for ExternalEditorError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Editor(error) | Self::Terminal(error) => Some(error.as_ref()),
        }
    }
}

impl From<io::Error> for ExternalEditorError {
    fn from(error: io::Error) -> Self {
        Self::editor(error)
    }
}

impl From<HandoffError> for ExternalEditorError {
    fn from(error: HandoffError) -> Self {
        match error {
            HandoffError::Suspend(error) => Self::editor(error),
            HandoffError::Restore(error) => Self::terminal(error),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct EditorCommand {
    program: String,
    args: Vec<String>,
}

fn parse_editor_command(value: &str) -> Result<EditorCommand, String> {
    let parts = split_editor_command(value)?;
    let (program, args) = parts
        .split_first()
        .ok_or_else(|| "EDITOR command is empty".to_string())?;
    if program.is_empty() {
        return Err("EDITOR command is empty".to_string());
    }
    Ok(EditorCommand {
        program: program.clone(),
        args: args.to_vec(),
    })
}

#[cfg(not(windows))]
fn split_editor_command(value: &str) -> Result<Vec<String>, String> {
    shell_words::split(value).map_err(|error| format!("Invalid EDITOR: {error}"))
}

#[cfg(windows)]
fn split_editor_command(value: &str) -> Result<Vec<String>, String> {
    split_windows_editor_command(value)
}

#[cfg(any(windows, test))]
fn split_windows_editor_command(value: &str) -> Result<Vec<String>, String> {
    let trimmed = value.trim();
    if std::path::Path::new(trimmed).is_file() {
        return Ok(vec![trimmed.to_string()]);
    }
    split_windows_command_line(value).map_err(|error| format!("Invalid EDITOR: {error}"))
}

#[cfg(any(windows, test))]
fn split_windows_command_line(value: &str) -> Result<Vec<String>, String> {
    let mut args = Vec::new();
    let mut arg = String::new();
    let mut in_quotes = false;
    let mut arg_started = false;
    let mut chars = value.chars().peekable();

    while let Some(character) = chars.next() {
        match character {
            '"' => {
                in_quotes = !in_quotes;
                arg_started = true;
            }
            '\\' => {
                let mut backslash_count = 1;
                while chars.peek() == Some(&'\\') {
                    chars.next();
                    backslash_count += 1;
                }
                if chars.peek() == Some(&'"') {
                    chars.next();
                    for _ in 0..backslash_count / 2 {
                        arg.push('\\');
                    }
                    if backslash_count % 2 == 1 {
                        arg.push('"');
                    } else {
                        in_quotes = !in_quotes;
                    }
                } else {
                    for _ in 0..backslash_count {
                        arg.push('\\');
                    }
                }
                arg_started = true;
            }
            ' ' | '\t' if !in_quotes => {
                if arg_started {
                    args.push(std::mem::take(&mut arg));
                    arg_started = false;
                }
            }
            _ => {
                arg.push(character);
                arg_started = true;
            }
        }
    }

    if in_quotes {
        return Err("missing closing quote".to_string());
    }
    if arg_started {
        args.push(arg);
    }
    Ok(args)
}

/// Lets the user write a message in the external editor.
pub async fn launch_external_editor(
    initial_text: &str,
) -> Result<ExternalEditorOutcome, ExternalEditorError> {
    Ok(match edit_text(initial_text).await? {
        Err(status) => ExternalEditorOutcome::with_status(status),
        Ok(text) if text.trim().is_empty() => {
            ExternalEditorOutcome::with_status("Editor file empty — no message")
        }
        Ok(text) => ExternalEditorOutcome::with_message(text.trim_end().to_string()),
    })
}

/// Opens a text in the external editor, and returns it as it was saved. The inner error
/// says why there is no text.
pub async fn edit_text(initial_text: &str) -> Result<Result<String, String>, ExternalEditorError> {
    let editor = match std::env::var("EDITOR") {
        Ok(editor) if !editor.trim().is_empty() => parse_editor_command(&editor)
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error))?,
        _ => {
            return Ok(Err(
                "EDITOR not set. Configure $EDITOR (e.g., nano)".to_string()
            ));
        }
    };

    let temp_file = NamedTempFile::new()?;
    let temp_path = temp_file.path().to_path_buf();
    if !initial_text.is_empty() {
        fs::write(&temp_path, initial_text)?;
    }

    let mut command = Command::new(&editor.program);
    command
        .args(&editor.args)
        .arg(&temp_path)
        .kill_on_drop(true);

    let terminal_guard = TerminalHandoffGuard::suspend(RawMode::Disable)?;
    let status_result = command.status().await;
    let resume_result = terminal_guard.resume();
    let status = match (status_result, resume_result) {
        (Ok(status), Ok(())) => status,
        (Err(editor_error), Ok(())) => return Err(ExternalEditorError::editor(editor_error)),
        (Ok(_), Err(resume_error)) => return Err(ExternalEditorError::terminal(resume_error)),
        (Err(editor_error), Err(resume_error)) => {
            return Err(ExternalEditorError::terminal(io::Error::other(format!(
                "{editor_error}; terminal restore also failed: {resume_error}"
            ))));
        }
    };

    if !status.success() {
        return Ok(Err(format!("Editor exited with status: {status}")));
    }

    Ok(Ok(fs::read_to_string(&temp_path)?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_editor_program_and_arguments() {
        let command = parse_editor_command("code --wait").expect("valid editor");
        assert_eq!(command.program, "code");
        assert_eq!(command.args, ["--wait"]);
    }

    #[test]
    fn parses_quoted_editor_arguments() {
        let command =
            parse_editor_command("\"/opt/My Editor/code\" --profile \"Development Work\" --wait")
                .expect("valid quoted editor");
        assert_eq!(command.program, "/opt/My Editor/code");
        assert_eq!(command.args, ["--profile", "Development Work", "--wait"]);
    }

    #[test]
    fn rejects_unterminated_editor_quote() {
        let error = parse_editor_command("vim -c \"set textwidth=80")
            .expect_err("unterminated quote should fail");
        assert!(error.contains("Invalid EDITOR"));
    }

    #[test]
    fn rejects_empty_editor_commands() {
        assert!(parse_editor_command("").is_err());
        assert!(parse_editor_command("   ").is_err());
        assert!(parse_editor_command("\"\"").is_err());
    }

    #[test]
    fn windows_parser_preserves_unquoted_backslash_paths() {
        let args =
            split_windows_command_line(r"C:\Tools\nano.exe --wait").expect("valid Windows command");
        assert_eq!(args, [r"C:\Tools\nano.exe", "--wait"]);
    }

    #[test]
    fn windows_parser_handles_quoted_paths_with_spaces() {
        let args = split_windows_command_line(
            r#""C:\Program Files\My Editor\code.exe" --profile "Development Work""#,
        )
        .expect("valid Windows command");
        assert_eq!(
            args,
            [
                r"C:\Program Files\My Editor\code.exe",
                "--profile",
                "Development Work"
            ]
        );
    }

    #[test]
    fn windows_editor_command_keeps_existing_unquoted_path_with_spaces() {
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join("My Editor.exe");
        fs::write(&path, b"").expect("temp editor");
        let path = path.to_string_lossy().into_owned();

        let args =
            split_windows_editor_command(&path).expect("existing editor path should not be split");
        assert_eq!(args, [path]);
    }

    #[test]
    fn windows_editor_command_still_splits_commands_and_arguments() {
        let args = split_windows_editor_command(r"C:\Tools\nano.exe --wait")
            .expect("valid Windows command");
        assert_eq!(args, [r"C:\Tools\nano.exe", "--wait"]);
    }
}

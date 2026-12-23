//! External editor integration
//!
//! This module handles integration with external text editors for composing longer messages.

use std::error::Error;
use std::fmt;
use std::fs;
use std::io::{self, Write};

use ratatui::crossterm::{
    cursor::{SetCursorStyle, Show},
    event::{DisableBracketedPaste, EnableBracketedPaste},
    queue,
    terminal::{disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen},
};
use tempfile::NamedTempFile;
use tokio::process::Command;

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

struct EditorTerminalGuard {
    active: bool,
}

impl EditorTerminalGuard {
    fn suspend() -> Result<Self, ExternalEditorError> {
        let mut guard = Self { active: true };
        let result = suspend_terminal_state(&mut io::stdout(), disable_raw_mode);
        if let Err(suspend_error) = result {
            guard.active = false;
            return match resume_terminal_state(&mut io::stdout(), enable_raw_mode) {
                Ok(()) => Err(ExternalEditorError::editor(suspend_error)),
                Err(restore_error) => Err(ExternalEditorError::terminal(io::Error::other(
                    format!("{suspend_error}; terminal restore also failed: {restore_error}"),
                ))),
            };
        }
        Ok(guard)
    }

    fn resume(mut self) -> Result<(), ExternalEditorError> {
        self.active = false;
        resume_terminal_state(&mut io::stdout(), enable_raw_mode)
            .map_err(ExternalEditorError::terminal)
    }
}

impl Drop for EditorTerminalGuard {
    fn drop(&mut self) {
        if self.active {
            let _ = resume_terminal_state(&mut io::stdout(), enable_raw_mode);
            self.active = false;
        }
    }
}

fn suspend_terminal_state<W, F>(writer: &mut W, mut disable_raw: F) -> io::Result<()>
where
    W: Write,
    F: FnMut() -> io::Result<()>,
{
    let mut errors = Vec::new();
    record_cleanup_error(&mut errors, "disable raw mode", disable_raw());
    record_cleanup_error(
        &mut errors,
        "disable bracketed paste",
        queue!(writer, DisableBracketedPaste),
    );
    record_cleanup_error(
        &mut errors,
        "reset cursor style",
        queue!(writer, SetCursorStyle::DefaultUserShape),
    );
    record_cleanup_error(&mut errors, "show cursor", queue!(writer, Show));
    record_cleanup_error(
        &mut errors,
        "leave alternate screen",
        queue!(writer, LeaveAlternateScreen),
    );
    record_cleanup_error(&mut errors, "flush terminal", writer.flush());

    if errors.is_empty() {
        Ok(())
    } else {
        Err(io::Error::other(errors.join("; ")))
    }
}

fn resume_terminal_state<W, F>(writer: &mut W, mut enable_raw: F) -> io::Result<()>
where
    W: Write,
    F: FnMut() -> io::Result<()>,
{
    let mut errors = Vec::new();
    record_cleanup_error(
        &mut errors,
        "enter alternate screen",
        queue!(writer, EnterAlternateScreen),
    );
    record_cleanup_error(
        &mut errors,
        "enable bracketed paste",
        queue!(writer, EnableBracketedPaste),
    );
    record_cleanup_error(
        &mut errors,
        "set input cursor style",
        queue!(writer, SetCursorStyle::SteadyBar),
    );
    record_cleanup_error(&mut errors, "show cursor", queue!(writer, Show));
    record_cleanup_error(&mut errors, "flush terminal", writer.flush());
    record_cleanup_error(&mut errors, "enable raw mode", enable_raw());

    if errors.is_empty() {
        Ok(())
    } else {
        Err(io::Error::other(errors.join("; ")))
    }
}

fn record_cleanup_error(errors: &mut Vec<String>, operation: &str, result: io::Result<()>) {
    if let Err(error) = result {
        errors.push(format!("{operation}: {error}"));
    }
}

pub async fn launch_external_editor(
    initial_text: &str,
) -> Result<ExternalEditorOutcome, ExternalEditorError> {
    let editor = match std::env::var("EDITOR") {
        Ok(editor) if !editor.trim().is_empty() => parse_editor_command(&editor)
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error))?,
        _ => {
            return Ok(ExternalEditorOutcome::with_status(
                "EDITOR not set. Configure $EDITOR (e.g., nano)",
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

    let terminal_guard = EditorTerminalGuard::suspend()?;
    let status_result = command.status().await;
    let resume_result = terminal_guard.resume();
    let status = match (status_result, resume_result) {
        (Ok(status), Ok(())) => status,
        (Err(editor_error), Ok(())) => return Err(ExternalEditorError::editor(editor_error)),
        (Ok(_), Err(resume_error)) => return Err(resume_error),
        (Err(editor_error), Err(resume_error)) => {
            return Err(ExternalEditorError::terminal(io::Error::other(format!(
                "{editor_error}; terminal restore also failed: {resume_error}"
            ))));
        }
    };

    if !status.success() {
        return Ok(ExternalEditorOutcome::with_status(format!(
            "Editor exited with status: {status}"
        )));
    }

    let content = fs::read_to_string(&temp_path)?;
    if content.trim().is_empty() {
        Ok(ExternalEditorOutcome::with_status(
            "Editor file empty — no message",
        ))
    } else {
        let message = content.trim_end().to_string();
        Ok(ExternalEditorOutcome::with_message(message))
    }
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

    #[test]
    fn suspend_terminal_state_disables_tui_features() {
        let mut output = Vec::new();
        let mut raw_disabled = false;
        suspend_terminal_state(&mut output, || {
            raw_disabled = true;
            Ok(())
        })
        .expect("terminal suspend");

        assert!(raw_disabled);
        assert!(output
            .windows(b"\x1b[?2004l".len())
            .any(|window| window == b"\x1b[?2004l"));
        assert!(output
            .windows(b"\x1b[?25h".len())
            .any(|window| window == b"\x1b[?25h"));
        assert!(output
            .windows(b"\x1b[?1049l".len())
            .any(|window| window == b"\x1b[?1049l"));
    }

    #[test]
    fn suspend_terminal_state_attempts_every_operation_after_failures() {
        struct FailingWriter;

        impl Write for FailingWriter {
            fn write(&mut self, _buf: &[u8]) -> io::Result<usize> {
                Err(io::Error::other("write failed"))
            }

            fn flush(&mut self) -> io::Result<()> {
                Err(io::Error::other("flush failed"))
            }
        }

        let error = suspend_terminal_state(&mut FailingWriter, || {
            Err(io::Error::other("raw mode failed"))
        })
        .expect_err("all suspend operations fail");
        let message = error.to_string();
        for operation in [
            "disable raw mode",
            "disable bracketed paste",
            "reset cursor style",
            "show cursor",
            "leave alternate screen",
            "flush terminal",
        ] {
            assert!(
                message.contains(operation),
                "missing {operation}: {message}"
            );
        }
    }

    #[test]
    fn terminal_resume_attempts_every_operation_after_failures() {
        struct FailingWriter;

        impl Write for FailingWriter {
            fn write(&mut self, _buf: &[u8]) -> io::Result<usize> {
                Err(io::Error::other("write failed"))
            }

            fn flush(&mut self) -> io::Result<()> {
                Err(io::Error::other("flush failed"))
            }
        }

        let error = resume_terminal_state(&mut FailingWriter, || {
            Err(io::Error::other("raw mode failed"))
        })
        .expect_err("all resume operations fail");
        let message = error.to_string();
        for operation in [
            "enter alternate screen",
            "enable bracketed paste",
            "set input cursor style",
            "show cursor",
            "flush terminal",
            "enable raw mode",
        ] {
            assert!(
                message.contains(operation),
                "missing {operation}: {message}"
            );
        }
    }
}

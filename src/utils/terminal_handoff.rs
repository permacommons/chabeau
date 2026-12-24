//! Temporary handoff of the terminal from the TUI to another program.

use std::fmt;
use std::io::{self, Write};

use ratatui::crossterm::{
    cursor::{SetCursorStyle, Show},
    event::{DisableBracketedPaste, EnableBracketedPaste},
    queue,
    terminal::{disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen},
};

/// How raw mode is treated while another program owns the terminal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RawMode {
    /// Leave raw mode so a child can use the terminal directly.
    Disable,
    /// Stay in raw mode so input can be relayed byte for byte to a PTY.
    Keep,
}

impl RawMode {
    fn suspend(self) -> io::Result<()> {
        match self {
            Self::Disable => disable_raw_mode(),
            Self::Keep => Ok(()),
        }
    }

    fn resume(self) -> io::Result<()> {
        match self {
            Self::Disable => enable_raw_mode(),
            Self::Keep => Ok(()),
        }
    }
}

/// Failure to hand the terminal over.
#[derive(Debug)]
pub enum HandoffError {
    /// Suspending failed, but the TUI terminal state was restored.
    Suspend(io::Error),
    /// Suspending failed and the TUI terminal state could not be restored.
    Restore(io::Error),
}

impl fmt::Display for HandoffError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Suspend(error) | Self::Restore(error) => write!(f, "{error}"),
        }
    }
}

impl std::error::Error for HandoffError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Suspend(error) | Self::Restore(error) => Some(error),
        }
    }
}

/// Suspends TUI terminal state and restores it on [`resume`](Self::resume) or drop.
#[must_use = "the guard restores terminal state when dropped"]
pub struct TerminalHandoffGuard {
    active: bool,
    raw_mode: RawMode,
}

impl TerminalHandoffGuard {
    pub fn suspend(raw_mode: RawMode) -> Result<Self, HandoffError> {
        let suspended = suspend_terminal_state(&mut io::stdout(), || raw_mode.suspend());
        let Err(suspend_error) = suspended else {
            return Ok(Self {
                active: true,
                raw_mode,
            });
        };
        match resume_terminal_state(&mut io::stdout(), || raw_mode.resume()) {
            Ok(()) => Err(HandoffError::Suspend(suspend_error)),
            Err(restore_error) => Err(HandoffError::Restore(io::Error::other(format!(
                "{suspend_error}; terminal restore also failed: {restore_error}"
            )))),
        }
    }

    pub fn resume(mut self) -> io::Result<()> {
        self.active = false;
        resume_terminal_state(&mut io::stdout(), || self.raw_mode.resume())
    }
}

impl Drop for TerminalHandoffGuard {
    fn drop(&mut self) {
        if self.active {
            let _ = resume_terminal_state(&mut io::stdout(), || self.raw_mode.resume());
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

/// Record a failed cleanup step so the remaining steps can still run.
pub(crate) fn record_cleanup_error(
    errors: &mut Vec<String>,
    operation: &str,
    result: io::Result<()>,
) {
    if let Err(error) = result {
        errors.push(format!("{operation}: {error}"));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct FailingWriter;

    impl Write for FailingWriter {
        fn write(&mut self, _buf: &[u8]) -> io::Result<usize> {
            Err(io::Error::other("write failed"))
        }

        fn flush(&mut self) -> io::Result<()> {
            Err(io::Error::other("flush failed"))
        }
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

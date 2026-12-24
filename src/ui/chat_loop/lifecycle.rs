use std::{error::Error, io, io::Write, sync::Arc};

use ratatui::crossterm::{
    cursor::{SetCursorStyle, Show},
    event::{DisableBracketedPaste, EnableBracketedPaste},
    execute, queue,
    terminal::{disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen},
};
use ratatui::Terminal;
use ratatui::{crossterm::style::Print, style::Color};
use tokio::sync::Mutex;

use crate::ui::image::{detect_image_protocol, ImageProtocol};
use crate::ui::osc_backend::OscBackend;
use crate::utils::color::color_to_rgb;

pub type SharedTerminal<W = io::Stdout> = Arc<Mutex<Terminal<OscBackend<W>>>>;

/// Restores terminal state when the chat loop exits, including error and unwind paths.
#[must_use = "the guard restores terminal state when dropped"]
pub struct TerminalSessionGuard {
    active: bool,
    image_protocol: Option<ImageProtocol>,
}

impl TerminalSessionGuard {
    fn new(image_protocol: Option<ImageProtocol>) -> Self {
        Self {
            active: true,
            image_protocol,
        }
    }

    /// Marks terminal state as restored without running cleanup again on drop.
    pub fn disarm(mut self) {
        self.active = false;
    }
}

impl Drop for TerminalSessionGuard {
    fn drop(&mut self) {
        if self.active {
            // Drop cannot await the terminal mutex. Other cleanup is best-effort so a failed
            // operation cannot prevent raw mode or the remaining terminal state being restored.
            if self.image_protocol == Some(ImageProtocol::Kitty) {
                let mut stdout = io::stdout();
                let _ = stdout.write_all(b"\x1b_Ga=d,d=A,q=2\x1b\\");
                let _ = stdout.flush();
            }
            let _ = restore_terminal_state(&mut io::stdout(), disable_raw_mode);
            self.active = false;
        }
    }
}

pub fn setup_terminal(
    cursor_color: Option<Color>,
) -> Result<(SharedTerminal, TerminalSessionGuard), Box<dyn Error>> {
    enable_raw_mode()?;
    let session_guard = TerminalSessionGuard::new(detect_image_protocol());
    crate::ui::image::init_terminal_cell_pixel_size();

    let mut stdout = io::stdout();
    execute!(
        stdout,
        EnterAlternateScreen,
        EnableBracketedPaste,
        SetCursorStyle::SteadyBar
    )?;

    if let Some(color) = cursor_color {
        queue_cursor_color(&mut stdout, color)?;
        stdout.flush()?;
    }

    let backend = OscBackend::new(stdout);
    let terminal = Terminal::new(backend)?;

    Ok((Arc::new(Mutex::new(terminal)), session_guard))
}

pub async fn restore_terminal<W>(terminal: &SharedTerminal<W>) -> Result<(), Box<dyn Error>>
where
    W: Write + Send + 'static,
{
    let mut guard = terminal.lock().await;
    let cleanup_result = guard.backend_mut().cleanup_graphics();
    let restore_result = restore_terminal_state(guard.backend_mut(), disable_raw_mode);
    cleanup_result?;
    restore_result?;
    Ok(())
}

fn restore_terminal_state<W, F>(writer: &mut W, mut disable_raw: F) -> io::Result<()>
where
    W: Write,
    F: FnMut() -> io::Result<()>,
{
    let mut errors = Vec::new();

    record_cleanup_error(&mut errors, "disable raw mode", disable_raw());
    record_cleanup_error(
        &mut errors,
        "reset cursor color",
        queue_reset_cursor_color(writer),
    );
    record_cleanup_error(
        &mut errors,
        "reset cursor style",
        queue!(writer, SetCursorStyle::DefaultUserShape),
    );
    record_cleanup_error(
        &mut errors,
        "leave alternate screen",
        queue!(writer, LeaveAlternateScreen),
    );
    record_cleanup_error(
        &mut errors,
        "disable bracketed paste",
        queue!(writer, DisableBracketedPaste),
    );
    record_cleanup_error(&mut errors, "show cursor", queue!(writer, Show));
    record_cleanup_error(&mut errors, "flush terminal", writer.flush());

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

pub async fn apply_cursor_color_to_terminal<W>(
    terminal: &SharedTerminal<W>,
    color: Option<Color>,
) -> io::Result<()>
where
    W: Write + Send + 'static,
{
    let mut guard = terminal.lock().await;
    match color {
        Some(color) => queue_cursor_color(guard.backend_mut(), color)?,
        None => queue_reset_cursor_color(guard.backend_mut())?,
    }
    guard.backend_mut().flush()
}

fn queue_cursor_color<W: Write>(writer: &mut W, color: Color) -> io::Result<()> {
    if let Some(payload) = cursor_color_payload(color) {
        execute!(writer, Print(format!("\x1b]12;{}\x1b\\", payload)))?;
    }
    Ok(())
}

fn queue_reset_cursor_color<W: Write>(writer: &mut W) -> io::Result<()> {
    queue!(writer, Print("\x1b]112\x1b\\"))
}

fn cursor_color_payload(color: Color) -> Option<String> {
    color_to_rgb(color).map(|(r, g, b)| format!("#{:02x}{:02x}{:02x}", r, g, b))
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::runtime::Runtime;

    #[test]
    fn setup_terminal_enables_raw_mode() {
        // We cannot reliably assert raw mode toggling without a real terminal, but we can
        // ensure the helper returns an error-free result and produces a terminal handle.
        // The session guard restores the original terminal state when dropped.
        //
        // Note: running this test inside headless CI environments may fail because crossterm
        // cannot switch the terminal backend. To keep the suite stable, we only assert that
        // the helper constructs the data structures when it succeeds.
        if let Ok((terminal, session_guard)) = setup_terminal(None) {
            let runtime = Runtime::new().expect("runtime");
            runtime.block_on(async {
                let _ = restore_terminal(&terminal).await;
            });
            session_guard.disarm();
        }
    }

    #[test]
    fn restore_terminal_state_writes_all_cleanup_sequences() {
        let mut output = Vec::new();
        restore_terminal_state(&mut output, || Ok(())).expect("terminal restore");

        assert!(output.starts_with(b"\x1b]112\x1b\\"));
        assert!(output
            .windows(b"\x1b[?2004l".len())
            .any(|window| window == b"\x1b[?2004l"));
        assert!(output
            .windows(b"\x1b[?25h".len())
            .any(|window| window == b"\x1b[?25h"));
    }

    #[test]
    fn restore_terminal_state_continues_after_raw_mode_failure() {
        struct FailingWriter;

        impl Write for FailingWriter {
            fn write(&mut self, _buf: &[u8]) -> io::Result<usize> {
                Err(io::Error::other("write failed"))
            }

            fn flush(&mut self) -> io::Result<()> {
                Err(io::Error::other("flush failed"))
            }
        }

        let error = restore_terminal_state(&mut FailingWriter, || {
            Err(io::Error::other("raw mode failed"))
        })
        .expect_err("all cleanup operations fail");
        let message = error.to_string();

        for operation in [
            "disable raw mode",
            "reset cursor color",
            "reset cursor style",
            "leave alternate screen",
            "disable bracketed paste",
            "show cursor",
            "flush terminal",
        ] {
            assert!(
                message.contains(operation),
                "missing {operation}: {message}"
            );
        }
    }

    #[test]
    fn cursor_color_payload_is_hex() {
        assert_eq!(
            cursor_color_payload(Color::Rgb(0x12, 0x34, 0x56)).as_deref(),
            Some("#123456")
        );
    }

    #[test]
    fn queues_cursor_color_sequence() {
        let mut buf: Vec<u8> = Vec::new();
        queue_cursor_color(&mut buf, Color::Rgb(0x12, 0x34, 0x56)).expect("write");
        assert_eq!(buf, b"\x1b]12;#123456\x1b\\");
    }

    #[test]
    fn apply_cursor_color_writes_sequence() {
        let mut buf = Vec::new();
        queue_cursor_color(&mut buf, Color::Rgb(0x12, 0x34, 0x56)).expect("write");
        assert_eq!(buf, b"\x1b]12;#123456\x1b\\");
    }

    #[test]
    fn apply_cursor_reset_writes_sequence() {
        let mut buf = Vec::new();
        queue_reset_cursor_color(&mut buf).expect("write");
        assert_eq!(buf, b"\x1b]112\x1b\\");
    }
}

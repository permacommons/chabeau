//! Interactive command execution through a pseudo-terminal terminal handoff.

#[cfg(unix)]
use std::io::{self, Write};

#[cfg(unix)]
const MAX_INTERACTIVE_CAPTURE_BYTES: usize = 64 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InteractiveCommandRequest {
    pub command: String,
    pub cwd: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InteractiveCommandOutcome {
    pub exit_code: Option<i32>,
    pub success: bool,
    pub output: String,
    pub output_truncated: bool,
}

#[cfg(unix)]
struct InteractiveTerminalGuard {
    active: bool,
}

#[cfg(unix)]
impl InteractiveTerminalGuard {
    fn suspend() -> io::Result<Self> {
        use ratatui::crossterm::{
            cursor::{SetCursorStyle, Show},
            event::DisableBracketedPaste,
            execute,
            terminal::LeaveAlternateScreen,
        };

        let mut stdout = io::stdout();
        let suspend_result = execute!(
            stdout,
            DisableBracketedPaste,
            SetCursorStyle::DefaultUserShape,
            Show,
            LeaveAlternateScreen
        )
        .and_then(|_| stdout.flush());
        if let Err(error) = suspend_result {
            let _ = resume_terminal();
            return Err(error);
        }
        Ok(Self { active: true })
    }

    fn resume(mut self) -> io::Result<()> {
        self.active = false;
        resume_terminal()
    }
}

#[cfg(unix)]
impl Drop for InteractiveTerminalGuard {
    fn drop(&mut self) {
        if self.active {
            let _ = resume_terminal();
            self.active = false;
        }
    }
}

#[cfg(unix)]
fn resume_terminal() -> io::Result<()> {
    use ratatui::crossterm::{
        cursor::{SetCursorStyle, Show},
        event::EnableBracketedPaste,
        execute,
        terminal::EnterAlternateScreen,
    };

    let mut stdout = io::stdout();
    execute!(
        stdout,
        EnterAlternateScreen,
        EnableBracketedPaste,
        SetCursorStyle::SteadyBar,
        Show
    )?;
    stdout.flush()
}

/// Run a command with the terminal handed over through a PTY.
///
/// The caller is responsible for pausing the UI event reader and restoring or
/// redrawing the terminal after this future completes.
pub async fn run_interactive_command(
    request: InteractiveCommandRequest,
    term_width: u16,
    term_height: u16,
) -> Result<InteractiveCommandOutcome, String> {
    #[cfg(unix)]
    {
        let guard = InteractiveTerminalGuard::suspend()
            .map_err(|err| format!("Failed to suspend terminal for interactive command: {err}"))?;
        let outcome =
            tokio::task::spawn_blocking(move || run_pty_command(&request, term_width, term_height))
                .await
                .map_err(|err| format!("Interactive command task failed: {err}"))?;
        let resume_result = guard.resume();
        match (outcome, resume_result) {
            (Ok(outcome), Ok(())) => Ok(outcome),
            (Err(err), Ok(())) => Err(err),
            (Ok(_), Err(err)) => Err(format!(
                "Failed to restore terminal after interactive command: {err}"
            )),
            (Err(err), Err(resume_err)) => {
                Err(format!("{err}; failed to restore terminal: {resume_err}"))
            }
        }
    }
    #[cfg(not(unix))]
    {
        let _ = (request, term_width, term_height);
        Err("Interactive commands are only supported on Unix terminals.".to_string())
    }
}

/// Convert captured terminal output into readable plain text.
pub fn sanitize_terminal_output(bytes: &[u8]) -> String {
    let text = String::from_utf8_lossy(bytes);
    let chars: Vec<char> = text.chars().collect();
    let mut output = String::new();
    let mut index = 0usize;
    while index < chars.len() {
        let ch = chars[index];
        if ch == '\x1b' {
            index += 1;
            if index < chars.len() && chars[index] == '[' {
                index += 1;
                while index < chars.len() {
                    let current = chars[index];
                    index += 1;
                    if ('@'..='~').contains(&current) {
                        break;
                    }
                }
            } else if index < chars.len() && chars[index] == ']' {
                index += 1;
                while index < chars.len() {
                    if chars[index] == '\x07' {
                        index += 1;
                        break;
                    }
                    if chars[index] == '\x1b' && index + 1 < chars.len() && chars[index + 1] == '\\'
                    {
                        index += 2;
                        break;
                    }
                    index += 1;
                }
            } else if index < chars.len() {
                index += 1;
            }
            continue;
        }
        match ch {
            '\r' => {
                if index + 1 >= chars.len() || chars[index + 1] != '\n' {
                    output.push('\n');
                }
            }
            '\n' | '\t' => output.push(ch),
            '\u{8}' => {
                output.pop();
            }
            c if c.is_control() => {}
            c => output.push(c),
        }
        index += 1;
    }
    output.trim_end().to_string()
}

#[cfg(unix)]
fn resolve_cwd(cwd: Option<&str>) -> Result<Option<std::path::PathBuf>, String> {
    match cwd.map(str::trim).filter(|value| !value.is_empty()) {
        Some(raw) => {
            let path = std::path::PathBuf::from(raw);
            if path.is_absolute() {
                Ok(Some(path))
            } else {
                let current = std::env::current_dir()
                    .map_err(|err| format!("Unable to determine working directory: {err}"))?;
                Ok(Some(current.join(path)))
            }
        }
        None => Ok(None),
    }
}

#[cfg(unix)]
fn set_winsize(fd: libc::c_int, width: u16, height: u16) {
    let ws = libc::winsize {
        ws_row: height.max(1),
        ws_col: width.max(1),
        ws_xpixel: 0,
        ws_ypixel: 0,
    };
    unsafe {
        libc::ioctl(fd, libc::TIOCSWINSZ, &ws);
    }
}

#[cfg(unix)]
fn update_winsize_from_terminal(fd: libc::c_int, last: &mut (u16, u16)) {
    let mut ws: libc::winsize = unsafe { std::mem::zeroed() };
    let result = unsafe { libc::ioctl(libc::STDOUT_FILENO, libc::TIOCGWINSZ, &mut ws) };
    if result == 0 && ws.ws_col > 0 && ws.ws_row > 0 {
        let size = (ws.ws_col, ws.ws_row);
        if size != *last {
            *last = size;
            set_winsize(fd, size.0, size.1);
        }
    }
}

#[cfg(unix)]
fn append_capture(capture: &mut Vec<u8>, truncated: &mut bool, bytes: &[u8]) {
    let remaining = MAX_INTERACTIVE_CAPTURE_BYTES.saturating_sub(capture.len());
    if remaining == 0 {
        *truncated = true;
        return;
    }
    if bytes.len() > remaining {
        capture.extend_from_slice(&bytes[..remaining]);
        *truncated = true;
    } else {
        capture.extend_from_slice(bytes);
    }
}

#[cfg(unix)]
fn read_master_output(
    master: libc::c_int,
    capture: &mut Vec<u8>,
    truncated: &mut bool,
) -> io::Result<bool> {
    let mut stdout = io::stdout();
    let mut buffer = [0u8; 4096];
    loop {
        let read = unsafe {
            libc::read(
                master,
                buffer.as_mut_ptr().cast::<libc::c_void>(),
                buffer.len(),
            )
        };
        if read > 0 {
            let bytes = &buffer[..read as usize];
            let _ = stdout.write_all(bytes);
            let _ = stdout.flush();
            append_capture(capture, truncated, bytes);
            continue;
        }
        if read == 0 {
            return Ok(false);
        }
        let error = io::Error::last_os_error();
        match error.raw_os_error() {
            Some(libc::EAGAIN) => return Ok(true),
            Some(libc::EINTR) => continue,
            Some(libc::EIO) => return Ok(false),
            _ => return Err(error),
        }
    }
}

#[cfg(unix)]
fn flush_pending_input(master: libc::c_int, pending: &mut Vec<u8>) -> io::Result<()> {
    while !pending.is_empty() {
        let written = unsafe {
            libc::write(
                master,
                pending.as_ptr().cast::<libc::c_void>(),
                pending.len(),
            )
        };
        if written > 0 {
            pending.drain(..written as usize);
            continue;
        }
        if written == 0 {
            return Ok(());
        }
        let error = io::Error::last_os_error();
        match error.raw_os_error() {
            Some(libc::EAGAIN) => return Ok(()),
            Some(libc::EINTR) => continue,
            Some(libc::EIO) => {
                pending.clear();
                return Ok(());
            }
            _ => return Err(error),
        }
    }
    Ok(())
}

#[cfg(unix)]
fn run_pty_command(
    request: &InteractiveCommandRequest,
    term_width: u16,
    term_height: u16,
) -> Result<InteractiveCommandOutcome, String> {
    use std::io::Read;
    use std::os::unix::process::CommandExt;

    if request.command.trim().is_empty() {
        return Err("command cannot be empty.".to_string());
    }
    let cwd = resolve_cwd(request.cwd.as_deref())?;

    let mut master: libc::c_int = -1;
    let mut slave: libc::c_int = -1;
    let open_result = unsafe {
        libc::openpty(
            &mut master,
            &mut slave,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    };
    if open_result != 0 {
        return Err(format!(
            "Failed to create pseudo-terminal: {}",
            io::Error::last_os_error()
        ));
    }
    set_winsize(master, term_width, term_height);

    let master_flags = unsafe { libc::fcntl(master, libc::F_GETFL) };
    if master_flags >= 0 {
        unsafe {
            libc::fcntl(master, libc::F_SETFL, master_flags | libc::O_NONBLOCK);
        }
    }

    let mut command = std::process::Command::new("sh");
    command.arg("-c").arg(&request.command);
    if let Some(cwd) = cwd.as_ref() {
        command.current_dir(cwd);
    }
    unsafe {
        command.pre_exec(move || {
            if libc::setsid() < 0 {
                return Err(io::Error::last_os_error());
            }
            if libc::ioctl(slave, libc::TIOCSCTTY, 0) < 0 {
                return Err(io::Error::last_os_error());
            }
            for fd in 0..=2 {
                if libc::dup2(slave, fd) < 0 {
                    return Err(io::Error::last_os_error());
                }
            }
            if slave > 2 {
                libc::close(slave);
            }
            Ok(())
        });
    }

    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(err) => {
            unsafe {
                libc::close(master);
                libc::close(slave);
            }
            return Err(format!("Failed to start interactive command: {err}"));
        }
    };
    unsafe {
        libc::close(slave);
    }

    let mut capture = Vec::new();
    let mut capture_truncated = false;
    let mut pending_input = Vec::new();
    let mut stdin_open = true;
    let mut master_open = true;
    let mut stdin = io::stdin();
    let mut child_status: Option<std::process::ExitStatus> = None;
    let mut last_size = (term_width, term_height);

    let run_result: io::Result<()> = (|| {
        loop {
            if child_status.is_none() {
                child_status = child.try_wait()?;
            }
            if child_status.is_some() {
                if master_open {
                    master_open = read_master_output(master, &mut capture, &mut capture_truncated)?;
                }
                break;
            }
            if master_open {
                update_winsize_from_terminal(master, &mut last_size);
            }

            let mut fds: Vec<libc::pollfd> = Vec::with_capacity(2);
            if master_open {
                let mut events = libc::POLLIN;
                if !pending_input.is_empty() {
                    events |= libc::POLLOUT;
                }
                fds.push(libc::pollfd {
                    fd: master,
                    events,
                    revents: 0,
                });
            }
            if stdin_open {
                fds.push(libc::pollfd {
                    fd: libc::STDIN_FILENO,
                    events: libc::POLLIN,
                    revents: 0,
                });
            }
            if fds.is_empty() {
                std::thread::sleep(std::time::Duration::from_millis(20));
                continue;
            }
            let timeout = if master_open { 50 } else { 20 };
            let polled =
                unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, timeout) };
            if polled < 0 {
                let err = io::Error::last_os_error();
                if err.raw_os_error() == Some(libc::EINTR) {
                    continue;
                }
                return Err(err);
            }
            if polled == 0 {
                continue;
            }

            if master_open && !fds.is_empty() && fds[0].fd == master {
                let revents = fds[0].revents;
                if revents & (libc::POLLIN | libc::POLLHUP | libc::POLLERR) != 0 {
                    master_open = read_master_output(master, &mut capture, &mut capture_truncated)?;
                }
            }
            if master_open {
                flush_pending_input(master, &mut pending_input)?;
            }

            if stdin_open {
                let stdin_event = fds
                    .iter()
                    .find(|fd| fd.fd == libc::STDIN_FILENO)
                    .map(|fd| fd.revents)
                    .unwrap_or(0);
                if stdin_event & (libc::POLLIN | libc::POLLHUP | libc::POLLERR) != 0 {
                    let mut buffer = [0u8; 4096];
                    match stdin.read(&mut buffer) {
                        Ok(0) => stdin_open = false,
                        Ok(read) => {
                            if master_open {
                                pending_input.extend_from_slice(&buffer[..read]);
                                flush_pending_input(master, &mut pending_input)?;
                            }
                        }
                        Err(err) if err.kind() == io::ErrorKind::Interrupted => {}
                        Err(err) if err.kind() == io::ErrorKind::WouldBlock => {}
                        Err(_) => stdin_open = false,
                    }
                }
            }
            if !master_open {
                pending_input.clear();
                stdin_open = false;
            }
        }
        Ok(())
    })();

    if run_result.is_err() {
        let _ = child.kill();
    }
    let status = match child_status {
        Some(status) => status,
        None => child.wait().map_err(|err| {
            unsafe {
                libc::close(master);
            }
            format!("Failed to wait for interactive command: {err}")
        })?,
    };
    unsafe {
        libc::close(master);
    }
    run_result.map_err(|err| format!("Interactive command I/O failed: {err}"))?;

    let output = sanitize_terminal_output(&capture);
    Ok(InteractiveCommandOutcome {
        exit_code: status.code(),
        success: status.success(),
        output,
        output_truncated: capture_truncated,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitize_terminal_output_strips_ansi_and_normalizes_cr() {
        let text = b"\x1b[31mHello\x1b[0m\r\nWorld\r!\x1b]0;title\x07\n";
        assert_eq!(sanitize_terminal_output(text), "Hello\nWorld\n!");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn pty_command_captures_output_and_exit_code() {
        let outcome = tokio::task::spawn_blocking(|| {
            run_pty_command(
                &InteractiveCommandRequest {
                    command: "printf 'hello\\n'; printf 'warn\\n' >&2".to_string(),
                    cwd: None,
                },
                80,
                24,
            )
        })
        .await
        .expect("join")
        .expect("pty command");
        assert!(outcome.success);
        assert_eq!(outcome.exit_code, Some(0));
        assert!(outcome.output.contains("hello"));
        assert!(outcome.output.contains("warn"));
    }
}

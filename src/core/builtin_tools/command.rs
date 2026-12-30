//! Runs shell commands for the Execute command tool.

use super::operations::{optional_positive_u64, require_string, resolve_path};
use super::MAX_TOOL_OUTPUT_BYTES;
use serde_json::{Map, Value};
use std::collections::VecDeque;
use std::process::Stdio;
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::process::{Child, Command};

/// The schema of the tool states this too.
const DEFAULT_TIMEOUT_SECONDS: u64 = 120;
/// How long to wait for the rest of the output once the command is over. Programs that it
/// left running can keep the output open.
const OUTPUT_GRACE: Duration = Duration::from_millis(500);
/// The space for output. The rest is for the exit code and notes.
const MAX_OUTPUT_BYTES: usize = MAX_TOOL_OUTPUT_BYTES - 1024;

pub(crate) async fn execute_command(arguments: &Map<String, Value>) -> Result<String, String> {
    if arguments.get("interactive").and_then(Value::as_bool) == Some(true) {
        return Err("interactive commands require terminal handoff from the UI.".to_string());
    }
    let command = require_string(arguments, "command")?;
    if command.trim().is_empty() {
        return Err("command cannot be empty.".to_string());
    }
    let seconds =
        optional_positive_u64(arguments, "timeout_seconds")?.unwrap_or(DEFAULT_TIMEOUT_SECONDS);
    let mut shell = shell(command);
    if let Some(cwd) = arguments.get("cwd").and_then(Value::as_str) {
        if !cwd.trim().is_empty() {
            shell.current_dir(resolve_path(cwd)?);
        }
    }

    let failed = |err| format!("Failed to execute command: {err}");
    let mut running = RunningCommand(shell.spawn().map_err(failed)?);
    let mut stdout = Output::new(running.0.stdout.take());
    let mut stderr = Output::new(running.0.stderr.take());
    let limit = tokio::time::sleep(Duration::from_secs(seconds));
    tokio::pin!(limit);
    let status = loop {
        tokio::select! {
            _ = stdout.read(), if stdout.is_open() => {}
            _ = stderr.read(), if stderr.is_open() => {}
            status = running.0.wait() => break Some(status.map_err(failed)?),
            _ = &mut limit => {
                running.stop();
                break None;
            }
        }
    };
    let rest = async {
        while stdout.is_open() || stderr.is_open() {
            tokio::select! {
                _ = stdout.read(), if stdout.is_open() => {}
                _ = stderr.read(), if stderr.is_open() => {}
            }
        }
    };
    let is_complete = tokio::time::timeout(OUTPUT_GRACE, rest).await.is_ok();

    let (for_stdout, for_stderr) = share_space(stdout.total, stderr.total);
    let mut result = match status {
        Some(status) => match status.code() {
            Some(code) => format!("Exit code: {code}"),
            None => "Exit code: terminated by signal".to_string(),
        },
        None => format!(
            "Timed out after {seconds} s\nThe command was stopped. If it needs longer, set `timeout_seconds`."
        ),
    };
    result.push_str(&format!(
        "\nStdout:\n{}\nStderr:\n{}",
        stdout.excerpt(for_stdout),
        stderr.excerpt(for_stderr)
    ));
    if !is_complete {
        if status.is_some() {
            result.push_str(
                "\n[A program that the command started is still running. Its further output is lost.]",
            );
        }
        stdout.discard_rest();
        stderr.discard_rest();
    }
    match status {
        Some(status) if status.success() => Ok(result),
        _ => Err(result),
    }
}

fn shell(command: &str) -> Command {
    #[cfg(windows)]
    let mut shell = {
        let mut shell = Command::new("cmd");
        shell.arg("/C").arg(command);
        shell
    };
    #[cfg(not(windows))]
    let mut shell = {
        let mut shell = Command::new("sh");
        shell.arg("-c").arg(command);
        shell
    };
    // In a session of its own, everything the command starts can be stopped together. It also
    // has no terminal then, so that `sudo` fails instead of asking for a password there.
    #[cfg(unix)]
    unsafe {
        shell.pre_exec(|| match libc::setsid() {
            -1 => Err(std::io::Error::last_os_error()),
            _ => Ok(()),
        });
    }
    shell
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    shell
}

/// Stops the command and everything it started if it is dropped before the command is over,
/// for example because the user cancelled the call.
struct RunningCommand(Child);

impl RunningCommand {
    fn stop(&self) {
        // There is no ID any more once the command is over.
        let Some(id) = self.0.id() else {
            return;
        };
        #[cfg(unix)]
        unsafe {
            libc::killpg(id as libc::pid_t, libc::SIGKILL);
        }
        #[cfg(windows)]
        {
            let id = id.to_string();
            let _ = std::process::Command::new("taskkill")
                .args(["/T", "/F", "/PID", &id])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
        }
    }
}

impl Drop for RunningCommand {
    fn drop(&mut self) {
        self.stop();
    }
}

/// The start and the end of what a command writes.
struct Output<R> {
    pipe: Option<R>,
    start: Vec<u8>,
    end: VecDeque<u8>,
    total: usize,
}

impl<R: AsyncRead + Unpin + Send + 'static> Output<R> {
    fn new(pipe: Option<R>) -> Self {
        Self {
            pipe,
            start: Vec::new(),
            end: VecDeque::new(),
            total: 0,
        }
    }

    fn is_open(&self) -> bool {
        self.pipe.is_some()
    }

    async fn read(&mut self) {
        let Some(pipe) = self.pipe.as_mut() else {
            return;
        };
        let mut buffer = [0; 8 * 1024];
        match pipe.read(&mut buffer).await {
            Ok(0) | Err(_) => self.pipe = None,
            Ok(length) => self.push(&buffer[..length]),
        }
    }

    fn push(&mut self, bytes: &[u8]) {
        self.total += bytes.len();
        let for_start = bytes.len().min(MAX_OUTPUT_BYTES - self.start.len());
        self.start.extend_from_slice(&bytes[..for_start]);
        self.end.extend(&bytes[for_start..]);
        let excess = self.end.len().saturating_sub(MAX_OUTPUT_BYTES);
        self.end.drain(..excess);
    }

    /// Leaves out the middle if there is more than `max_bytes`.
    fn excerpt(&self, max_bytes: usize) -> String {
        let mut kept = self.start.clone();
        kept.extend(&self.end);
        let text = if self.total <= max_bytes {
            String::from_utf8_lossy(&kept).into_owned()
        } else {
            let start = cut_position(&kept, max_bytes / 2);
            let end = cut_position(&kept, kept.len() - max_bytes / 2);
            let left_out = self.total - start - (kept.len() - end);
            format!(
                "{}\n[… {left_out} bytes left out …]\n{}",
                String::from_utf8_lossy(&kept[..start]).trim_end(),
                String::from_utf8_lossy(&kept[end..])
            )
        };
        match text.trim_end() {
            "" => "(empty)".to_string(),
            text => text.to_string(),
        }
    }

    /// A program that is still running would fail if nobody read its output.
    fn discard_rest(&mut self) {
        if let Some(mut pipe) = self.pipe.take() {
            tokio::spawn(async move {
                let _ = tokio::io::copy(&mut pipe, &mut tokio::io::sink()).await;
            });
        }
    }
}

/// Finds the end of a line near this position, or at least of a character.
fn cut_position(bytes: &[u8], position: usize) -> usize {
    const NEARBY: usize = 1024;
    let nearby = position.saturating_sub(NEARBY)..position;
    if let Some(index) = bytes[nearby.clone()].iter().rposition(|b| *b == b'\n') {
        return nearby.start + index + 1;
    }
    let is_inside_character = |index: &usize| bytes.get(*index).is_some_and(|b| b & 0xc0 == 0x80);
    let candidates = (position.saturating_sub(3)..=position).rev();
    let mut candidates = candidates.skip_while(is_inside_character);
    candidates.next().unwrap_or(position)
}

/// Divides the space between two outputs. What one doesn't need goes to the other.
fn share_space(first: usize, second: usize) -> (usize, usize) {
    // The part after the cut can be longer than half, and the note needs space.
    const MAX: usize = MAX_OUTPUT_BYTES - 3 * 1024;
    let half = MAX / 2;
    if first <= half {
        (first, MAX - first)
    } else if second <= half {
        (MAX - second, second)
    } else {
        (half, half)
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use serde_json::json;

    async fn run(arguments: Value) -> Result<String, String> {
        execute_command(arguments.as_object().unwrap()).await
    }

    fn is_running(id: &str) -> bool {
        unsafe { libc::kill(id.trim().parse().unwrap(), 0) == 0 }
    }

    async fn wait_until_stopped(id: &str) {
        for _ in 0..100 {
            if !is_running(id) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("process {id} is still running");
    }

    #[tokio::test]
    async fn output_and_exit_code_are_returned() {
        let result = run(json!({"command": "printf hello; printf oops >&2"})).await;
        assert_eq!(
            result.unwrap(),
            "Exit code: 0\nStdout:\nhello\nStderr:\noops"
        );
        let failed = run(json!({"command": "exit 7", "cwd": "/"})).await;
        assert_eq!(
            failed.unwrap_err(),
            "Exit code: 7\nStdout:\n(empty)\nStderr:\n(empty)"
        );
    }

    #[tokio::test]
    async fn a_timeout_stops_everything_and_keeps_the_output() {
        let command = "sleep 60 & echo $!; sleep 60; true";
        let result = run(json!({"command": command, "timeout_seconds": 1})).await;
        let result = result.unwrap_err();
        assert!(result.starts_with("Timed out after 1 s\n"), "{result}");
        let (_, output) = result.split_once("Stdout:\n").unwrap();
        wait_until_stopped(output.lines().next().unwrap()).await;
    }

    #[tokio::test]
    async fn a_cancelled_call_stops_everything() {
        let file = tempfile::NamedTempFile::new().unwrap();
        let command = format!("sleep 60 & echo $! > '{}'; wait", file.path().display());
        let call = tokio::spawn(async move { run(json!({"command": command})).await });
        let mut id = String::new();
        while !id.ends_with('\n') {
            tokio::time::sleep(Duration::from_millis(20)).await;
            id = std::fs::read_to_string(&file).unwrap();
        }
        assert!(is_running(&id));
        call.abort();
        wait_until_stopped(&id).await;
    }

    #[tokio::test]
    async fn background_programs_keep_running() {
        let command = "(while true; do echo x; sleep 0.05; done) & echo $!";
        let result = run(json!({"command": command, "timeout_seconds": 20}))
            .await
            .unwrap();
        assert!(result.contains("still running"), "{result}");
        let output = result.split_once("Stdout:\n").unwrap().1;
        let id = output.lines().find(|line| *line != "x").unwrap();
        // It would end when it writes something that nobody reads.
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(is_running(id));
        unsafe { libc::kill(id.parse().unwrap(), libc::SIGKILL) };
    }

    #[tokio::test]
    async fn long_output_keeps_its_start_and_end() {
        let command = "seq 1 50000; echo ä problem >&2";
        let result = run(json!({"command": command})).await.unwrap();
        assert!(result.len() <= MAX_TOOL_OUTPUT_BYTES);
        assert!(result.len() > MAX_TOOL_OUTPUT_BYTES * 3 / 4);
        assert!(result.starts_with("Exit code: 0\nStdout:\n1\n2\n"));
        assert!(result.ends_with("\n49999\n50000\nStderr:\nä problem"));
        assert!(result.contains(" bytes left out …]\n"));

        let one_line = "head -c 200000 /dev/zero | sed 's/./ä/g' | tee /dev/stderr";
        let result = run(json!({"command": one_line})).await.unwrap();
        assert!(result.len() <= MAX_TOOL_OUTPUT_BYTES);
        assert!(!result.contains('\u{fffd}'));
    }
}

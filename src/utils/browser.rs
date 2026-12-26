//! Opens web pages in the user's browser.

use std::io;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

/// How long a launcher gets to report a problem.
const PATIENCE: Duration = Duration::from_secs(2);
const POLL_INTERVAL: Duration = Duration::from_millis(50);

/// Opens a page in the default browser, without using the terminal. Blocks for up to two
/// seconds.
pub fn open_in_browser(url: &reqwest::Url) -> io::Result<()> {
    let mut command = launcher();
    command
        .arg(url.as_str())
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(unix)]
    {
        // Lets a browser that the launcher starts outlive Chabeau.
        use std::os::unix::process::CommandExt;
        command.process_group(0);
    }
    check(command.spawn()?)
}

#[cfg(target_os = "macos")]
fn launcher() -> Command {
    Command::new("open")
}

/// Doesn't use a shell, which would run commands that are part of the address.
#[cfg(target_os = "windows")]
fn launcher() -> Command {
    let mut command = Command::new("rundll32");
    command.arg("url.dll,FileProtocolHandler");
    command
}

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
fn launcher() -> Command {
    Command::new("xdg-open")
}

/// Waits for a problem. Some launchers run for as long as the browser does.
fn check(mut child: Child) -> io::Result<()> {
    let started = Instant::now();
    while started.elapsed() < PATIENCE {
        if let Some(status) = child.try_wait()? {
            return if status.success() {
                Ok(())
            } else {
                Err(io::Error::other(format!("the launcher failed ({status})")))
            };
        }
        std::thread::sleep(POLL_INTERVAL);
    }
    std::thread::spawn(move || child.wait());
    Ok(())
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn launchers_that_keep_running_have_not_failed() {
        let run = |script: &str| {
            let child = Command::new("sh").args(["-c", script]).spawn();
            check(child.unwrap())
        };
        assert!(run("exit 0").is_ok());
        assert!(run("exit 3").is_err());
        assert!(run("sleep 4").is_ok());
    }
}

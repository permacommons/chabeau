//! Conversation logging.
//!
//! [`LoggingState`] is used while the app lock is held, so it only queues text;
//! a background thread writes it, in order. A failed write is therefore
//! reported by the next [`LoggingState::log_message`], or by
//! [`LoggingState::finish`] at exit.

use crate::core::message::{Message, TranscriptRole};
use std::collections::VecDeque;
use std::fmt::Write as _;
use std::fs::OpenOptions;
use std::io::Write as _;
use std::path::Path;
use std::sync::{mpsc, Arc, Mutex, PoisonError};
use std::thread::JoinHandle;
use tempfile::NamedTempFile;

#[derive(Default)]
pub struct LoggingState {
    file_path: Option<String>,
    is_active: bool,
    writer: Option<LogWriter>,
}

enum LogWrite {
    Append {
        path: String,
        text: String,
    },
    /// Atomically replaces the whole file.
    Replace {
        path: String,
        text: String,
    },
    #[cfg(test)]
    Flush(mpsc::Sender<()>),
}

impl LogWrite {
    fn run(self) -> std::io::Result<()> {
        match self {
            LogWrite::Append { path, text } => OpenOptions::new()
                .create(true)
                .append(true)
                .open(path)?
                .write_all(text.as_bytes()),
            LogWrite::Replace { path, text } => {
                let parent = Path::new(&path)
                    .parent()
                    .filter(|dir| !dir.as_os_str().is_empty())
                    .unwrap_or_else(|| Path::new("."));
                // In the same directory, so that the rename is atomic.
                let mut temp_file = NamedTempFile::new_in(parent)?;
                temp_file.write_all(text.as_bytes())?;
                temp_file.as_file().sync_all()?;
                temp_file.persist(&path)?;
                Ok(())
            }
            #[cfg(test)]
            LogWrite::Flush(done) => {
                let _ = done.send(());
                Ok(())
            }
        }
    }
}

/// The thread that writes the log. Dropping it waits for queued writes.
struct LogWriter {
    queue: Option<mpsc::Sender<LogWrite>>,
    thread: Option<JoinHandle<()>>,
    error: Arc<Mutex<Option<String>>>,
}

impl LogWriter {
    fn spawn() -> std::io::Result<Self> {
        let (queue, writes) = mpsc::channel::<LogWrite>();
        let error = Arc::new(Mutex::new(None));
        let thread_error = error.clone();
        let thread = std::thread::Builder::new()
            .name("log-writer".into())
            .spawn(move || {
                for write in writes {
                    if let Err(err) = write.run() {
                        *thread_error.lock().unwrap_or_else(PoisonError::into_inner) =
                            Some(err.to_string());
                    }
                }
            })?;
        Ok(Self {
            queue: Some(queue),
            thread: Some(thread),
            error,
        })
    }

    fn send(&self, write: LogWrite) {
        if let Some(queue) = &self.queue {
            let _ = queue.send(write);
        }
    }

    fn take_error(&self) -> Option<String> {
        self.error
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
    }

    fn wait(&mut self) {
        self.queue = None;
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

impl Drop for LogWriter {
    fn drop(&mut self) {
        self.wait();
    }
}

impl LoggingState {
    pub fn new(log_file: Option<String>) -> Result<Self, Box<dyn std::error::Error>> {
        Ok(LoggingState {
            file_path: log_file,
            is_active: false,
            writer: None,
        })
    }

    /// Checks that `path` can be written to and starts logging there.
    pub fn set_log_file(&mut self, path: String) -> Result<String, Box<dyn std::error::Error>> {
        Self::check_writable(&path)?;
        Ok(self.start(path))
    }

    /// Creates the file if needed, to find out whether it can be written to.
    pub fn check_writable(path: &str) -> std::io::Result<()> {
        OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
            .map(|_| ())
    }

    /// Starts logging to a path that passed [`check_writable`](Self::check_writable).
    pub fn start(&mut self, path: String) -> String {
        let status = format!("Logging enabled to: {path}");
        self.file_path = Some(path);
        self.is_active = true;
        status
    }

    pub fn toggle_logging(
        &mut self,
        pause_message: &str,
    ) -> Result<String, Box<dyn std::error::Error>> {
        let Some(path) = self.file_path.clone() else {
            return Err(
                "No log file specified. Use /log <filename> to enable logging first.".into(),
            );
        };
        if self.is_active {
            // Write pause message to log BEFORE pausing
            self.log_message(&format!("## {}", pause_message))?;
            self.is_active = false;
            Ok(format!("Logging paused (file: {path})"))
        } else {
            self.is_active = true;
            Ok(format!("Logging resumed to: {path}"))
        }
    }

    /// Queues a message for the log. An error means that an earlier write
    /// failed; this message is queued either way.
    pub fn log_message(&mut self, content: &str) -> Result<(), Box<dyn std::error::Error>> {
        let Some(path) = self.active_path() else {
            return Ok(());
        };
        let mut text = String::with_capacity(content.len() + 2);
        push_entry(&mut text, content);
        let writer = self.writer()?;
        // Taken first, so that this message's own failure is always left for the
        // next call.
        let earlier_error = writer.take_error();
        writer.send(LogWrite::Append { path, text });
        match earlier_error {
            Some(err) => Err(err.into()),
            None => Ok(()),
        }
    }

    fn active_path(&self) -> Option<String> {
        self.file_path.clone().filter(|_| self.is_active)
    }

    fn writer(&mut self) -> std::io::Result<&LogWriter> {
        if self.writer.is_none() {
            self.writer = Some(LogWriter::spawn()?);
        }
        Ok(self.writer.as_ref().expect("writer was just started"))
    }

    pub fn has_file(&self) -> bool {
        self.file_path.is_some()
    }

    pub fn is_active(&self) -> bool {
        self.is_active
    }

    /// Waits for queued writes. Returns the last error that hasn't been
    /// reported yet.
    pub fn finish(&mut self) -> Result<(), String> {
        let Some(mut writer) = self.writer.take() else {
            return Ok(());
        };
        writer.wait();
        writer.take_error().map_or(Ok(()), Err)
    }

    /// Waits until everything queued so far is in the file.
    #[cfg(test)]
    pub fn flush(&self) {
        if let Some(writer) = &self.writer {
            let (done, wait) = mpsc::channel();
            writer.send(LogWrite::Flush(done));
            let _ = wait.recv();
        }
    }

    pub fn get_status_string(&self) -> String {
        match (&self.file_path, self.is_active) {
            (None, _) => "disabled".to_string(),
            (Some(path), true) => format!(
                "active ({})",
                Path::new(path)
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
            ),
            (Some(path), false) => format!(
                "paused ({})",
                Path::new(path)
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
            ),
        }
    }

    /// Queues a rewrite of the whole log from the transcript.
    pub fn rewrite_log(&mut self, messages: &VecDeque<Message>, user_display_name: &str) {
        self.rewrite_log_skip_index(messages, user_display_name, None);
    }

    /// Like [`rewrite_log`](Self::rewrite_log), without the message at
    /// `skip_index`.
    pub fn rewrite_log_skip_index(
        &mut self,
        messages: &VecDeque<Message>,
        user_display_name: &str,
        skip_index: Option<usize>,
    ) {
        let Some(path) = self.active_path() else {
            return;
        };
        let mut text = String::new();
        for (i, msg) in messages.iter().enumerate() {
            if Some(i) == skip_index {
                continue;
            }
            // Other app messages are left out, as in conversation dumps.
            match msg.role {
                TranscriptRole::User => {
                    push_entry(&mut text, &format!("{user_display_name}: {}", msg.content))
                }
                TranscriptRole::Assistant if !msg.is_empty_for_history() => {
                    let content = if msg.content.is_empty() {
                        "[Image]"
                    } else {
                        msg.content.as_str()
                    };
                    push_entry(&mut text, content);
                }
                TranscriptRole::AppLog => push_entry(&mut text, &format!("## {}", msg.content)),
                _ => {}
            }
        }
        // If the thread can't be started, the next `log_message` says so.
        if let Ok(writer) = self.writer() {
            writer.send(LogWrite::Replace { path, text });
        }
    }
}

/// Appends an entry followed by an empty line, matching the screen display.
fn push_entry(text: &mut String, content: &str) {
    for line in content.lines() {
        let _ = writeln!(text, "{line}");
    }
    text.push('\n');
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn appends_and_rewrites_reach_the_file_in_order() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("chat.log");
        let mut logging = LoggingState::new(None).unwrap();
        logging
            .set_log_file(path.to_str().unwrap().to_string())
            .unwrap();

        logging.log_message("You: old").unwrap();
        let messages = VecDeque::from([Message::new(TranscriptRole::User, "new".to_string())]);
        logging.rewrite_log(&messages, "You");
        logging.log_message("reply\nline two").unwrap();

        assert_eq!(logging.finish(), Ok(()));
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "You: new\n\nreply\nline two\n\n"
        );
    }

    #[test]
    fn a_failed_write_is_reported_once() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("missing").join("chat.log");
        let mut logging = LoggingState::new(None).unwrap();
        logging.start(path.to_str().unwrap().to_string());

        logging.log_message("one").unwrap();
        logging.flush();
        assert!(logging.log_message("two").is_err());
        assert!(logging.finish().is_err(), "the second write failed too");
        assert_eq!(logging.finish(), Ok(()));
    }
}

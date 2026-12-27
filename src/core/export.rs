//! Writing conversations, code blocks and attachments to files the user names.

use std::collections::VecDeque;
use std::fmt::Write as _;
use std::fs::OpenOptions;
use std::io::{ErrorKind, Write as _};

use crate::core::message::{Message, TranscriptRole};

#[derive(Debug)]
pub enum ExportError {
    AlreadyExists,
    Io(std::io::Error),
}

impl std::fmt::Display for ExportError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ExportError::AlreadyExists => write!(f, "file already exists"),
            ExportError::Io(error) => write!(f, "{error}"),
        }
    }
}

impl std::error::Error for ExportError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            ExportError::AlreadyExists => None,
            ExportError::Io(error) => Some(error),
        }
    }
}

/// Writes `contents` to `filename`. An existing file is only replaced when
/// `overwrite` is set.
pub fn write_file(
    filename: &str,
    contents: impl AsRef<[u8]>,
    overwrite: bool,
) -> Result<(), ExportError> {
    let mut options = OpenOptions::new();
    options.write(true);
    if overwrite {
        options.create(true).truncate(true);
    } else {
        options.create_new(true);
    }
    options
        .open(filename)
        .and_then(|mut file| file.write_all(contents.as_ref()))
        .map_err(|error| match error.kind() {
            ErrorKind::AlreadyExists => ExportError::AlreadyExists,
            _ => ExportError::Io(error),
        })
}

/// Whether a message is part of the exported conversation.
pub fn is_exported(message: &Message) -> bool {
    !message.role.is_app() || message.role == TranscriptRole::AppLog
}

/// The conversation as plain text, or `None` if there is nothing to export.
/// Of the app's own messages, only log entries are included.
pub fn conversation_text(messages: &VecDeque<Message>, user_display_name: &str) -> Option<String> {
    let mut text = String::new();
    for msg in messages {
        if !is_exported(msg) {
            continue;
        }
        let content = if msg.content.is_empty() && msg.has_images() {
            "[Image]"
        } else {
            msg.content.as_str()
        };
        let _ = match msg.role {
            TranscriptRole::User => writeln!(text, "{user_display_name}: {content}\n"),
            TranscriptRole::AppLog => writeln!(text, "## {content}\n"),
            TranscriptRole::ToolCall => writeln!(text, "Tool call: {content}\n"),
            TranscriptRole::ToolResult => writeln!(text, "Tool result: {content}\n"),
            _ => writeln!(text, "{content}\n"),
        };
    }
    (!text.is_empty()).then_some(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn write_file_replaces_an_existing_file_only_when_asked() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("out.txt");
        let name = path.to_str().unwrap();

        write_file(name, "first, longer", false).unwrap();
        assert!(matches!(
            write_file(name, "second", false),
            Err(ExportError::AlreadyExists)
        ));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "first, longer");

        write_file(name, "second", true).unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "second");
    }

    #[test]
    fn write_file_reports_other_errors() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("missing").join("out.txt");
        assert!(matches!(
            write_file(path.to_str().unwrap(), "text", false),
            Err(ExportError::Io(_))
        ));
    }
}

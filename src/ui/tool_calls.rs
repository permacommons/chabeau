//! Tool calls in the transcript: one line for each call, which its result completes.
//!
//! Calls that a model makes together appear at once and run one after the other. Their
//! lines never wrap, so nothing in the list moves while that happens.

use crate::core::builtin_tools::{find_spec_by_model_name, BUILTIN_TOOLS_SERVER_ID};
use crate::core::message::{AppMessageKind, Message};
use crate::core::tool_history::{
    ToolCallRecord, ToolEntry, ToolResultRecord, ToolResultStatus, CALL_INTERRUPTED,
};
use crate::ui::span::SpanKind;
use crate::ui::theme::Theme;
use crate::utils::text::{collapse_whitespace, plain_text, truncate_to_width};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use unicode_width::UnicodeWidthStr;

/// Arguments that say the most about what a built-in tool does.
const MAIN_ARGUMENTS: [&str; 5] = ["path", "command", "url", "query", "prompt"];
/// Longer texts are only shown in part, which also keeps drawing them quick.
const MAX_QUESTION_CHARS: usize = 8_000;
const MAX_LINE_CHARS: usize = 1_000;
/// Columns for arguments that a long result leaves.
const MIN_ARGUMENT_WIDTH: usize = 16;

/// How far a call has come.
#[derive(Debug, Clone, Copy)]
pub enum CallState<'a> {
    Queued,
    Asking,
    /// Running, with the current frame of the activity indicator.
    Running(&'static str),
    /// Interrupted while it was running or waiting.
    Cancelled,
    /// Done, with the number of images that came back.
    Done(&'a ToolResultRecord, usize),
}

/// Finds the results of the calls in a transcript.
pub struct ToolResults<'a> {
    by_call: HashMap<&'a str, (&'a ToolResultRecord, usize)>,
    calls: HashSet<&'a str>,
}

impl<'a> ToolResults<'a> {
    pub fn new(messages: impl IntoIterator<Item = &'a Message>) -> Self {
        let mut results = Self {
            by_call: HashMap::new(),
            calls: HashSet::new(),
        };
        for message in messages {
            match message.tool.as_deref() {
                Some(ToolEntry::Call(call)) => {
                    results.calls.insert(&call.id);
                }
                Some(ToolEntry::Result(result)) => {
                    if let Some(id) = &result.tool_call_id {
                        results.by_call.insert(id, (result, message.images.len()));
                    }
                }
                None => {}
            }
        }
        results
    }

    pub fn state(&self, call: &ToolCallRecord) -> CallState<'a> {
        match self.by_call.get(call.id.as_str()) {
            Some((result, _)) if result.content.ends_with(CALL_INTERRUPTED) => CallState::Cancelled,
            Some((result, images)) => CallState::Done(result, *images),
            None => CallState::Cancelled,
        }
    }

    /// Whether the line of a call shows this result.
    pub fn is_shown_by_call(&self, result: &ToolResultRecord) -> bool {
        let id = result.tool_call_id.as_deref();
        id.is_some_and(|id| self.calls.contains(id))
    }
}

/// The line of a call, which fits in `width` columns.
pub fn call_line(
    call: &ToolCallRecord,
    state: CallState,
    width: usize,
    theme: &Theme,
) -> (Line<'static>, Vec<SpanKind>) {
    let text = theme.app_message_style(AppMessageKind::Info).text_style;
    let muted = text.add_modifier(Modifier::DIM);
    let strong = text.add_modifier(Modifier::BOLD);
    let error = theme.error_text_style;
    let (mark, mark_style) = match state {
        CallState::Queued => ("·", muted),
        CallState::Asking => ("?", strong),
        CallState::Running(frame) => (frame, theme.streaming_indicator_style),
        CallState::Cancelled => ("–", muted),
        CallState::Done(result, _) => match result.status {
            ToolResultStatus::Success => ("✓", muted),
            ToolResultStatus::Error => ("✗", error),
            ToolResultStatus::Denied | ToolResultStatus::Blocked => ("–", muted),
        },
    };
    let (outcome, outcome_style) = match state {
        CallState::Cancelled => ("cancelled".to_owned(), muted),
        CallState::Done(result, images) => {
            let outcome = outcome(result, images);
            let has_failed = result.status == ToolResultStatus::Error;
            (outcome, if has_failed { error } else { muted })
        }
        _ => (String::new(), muted),
    };
    let server = match state {
        CallState::Done(result, _) => server_label(result),
        _ => None,
    };

    let name = tool_label(&call.name, server.is_some());
    let name = truncate_to_width(&name, width.saturating_sub(2));
    let mut room = width.saturating_sub(2 + name.width());
    let server = server.filter(|server| server.width() + 2 + MIN_ARGUMENT_WIDTH * 2 <= room);
    if let Some(server) = &server {
        room -= server.width() + 2;
    }
    let arguments = short_arguments(&call.name, &call.arguments);
    const ARROW: &str = " → ";
    let wanted = match arguments.width() {
        0 => 0,
        width => width + 1,
    };
    let outcome_room = room
        .saturating_sub(wanted.min(MIN_ARGUMENT_WIDTH.max(room / 2)))
        .saturating_sub(ARROW.width());
    let outcome = truncate_to_width(&outcome, outcome_room);
    if !outcome.is_empty() {
        room -= ARROW.width() + outcome.width();
    }
    let arguments = truncate_to_width(&arguments, room.saturating_sub(1));

    let mut spans = vec![
        (
            Span::styled(format!("{mark} "), mark_style),
            SpanKind::AppPrefix,
        ),
        (Span::styled(name, text), SpanKind::Text),
    ];
    if !arguments.is_empty() {
        spans.push((Span::styled(format!(" {arguments}"), muted), SpanKind::Text));
    }
    if !outcome.is_empty() {
        spans.push((Span::styled(ARROW, muted), SpanKind::Text));
        spans.push((Span::styled(outcome, outcome_style), SpanKind::Text));
    }
    if let Some(server) = server {
        let used: usize = spans.iter().map(|(span, _)| span.width()).sum();
        let gap = width.saturating_sub(used + server.width());
        spans.push((
            Span::styled(" ".repeat(gap), Style::default()),
            SpanKind::Text,
        ));
        spans.push((Span::styled(server, muted), SpanKind::Text));
    }
    let (spans, kinds): (Vec<_>, Vec<_>) = spans.into_iter().unzip();
    (Line::from(spans), kinds)
}

/// The server of a tool, unless it is built in.
fn server_label(result: &ToolResultRecord) -> Option<String> {
    if result.server_id.as_deref() == Some(BUILTIN_TOOLS_SERVER_ID) {
        return None;
    }
    let name = result.server_name.as_deref()?;
    Some(one_line(name)).filter(|name| !name.is_empty())
}

fn tool_label(name: &str, is_from_server: bool) -> String {
    match find_spec_by_model_name(name) {
        Some(spec) if !is_from_server => spec.label.to_owned(),
        _ => one_line(name),
    }
}

fn one_line(text: &str) -> String {
    let start = text.char_indices().nth(MAX_LINE_CHARS);
    let start = start.map_or(text, |(end, _)| &text[..end]);
    collapse_whitespace(&plain_text(start))
}

/// The arguments with the most telling one first. `None` if they aren't an object.
fn sorted_arguments(tool: &str, raw: &str) -> Option<Vec<(String, Value, bool)>> {
    let Ok(Value::Object(arguments)) = serde_json::from_str(raw) else {
        return None;
    };
    let is_builtin = find_spec_by_model_name(tool).is_some();
    let main = MAIN_ARGUMENTS
        .iter()
        .find(|name| is_builtin && arguments.contains_key(**name));
    let mut arguments: Vec<_> = arguments
        .into_iter()
        .map(|(name, value)| {
            let is_main = main.is_some_and(|main| *main == name);
            (name, value, is_main)
        })
        .collect();
    arguments.sort_by_key(|(_, _, is_main)| !is_main);
    Some(arguments)
}

fn value_text(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        value => value.to_string(),
    }
}

fn short_arguments(tool: &str, raw: &str) -> String {
    let Some(arguments) = sorted_arguments(tool, raw) else {
        return one_line(raw);
    };
    let is_single = arguments.len() == 1;
    let parts = arguments.iter().map(|(name, value, is_main)| {
        if is_single || *is_main {
            one_line(&value_text(value))
        } else {
            one_line(&format!("{name}={value}"))
        }
    });
    parts.collect::<Vec<_>>().join(", ")
}

/// The arguments as they are shown when asking for permission.
pub fn question_text(tool: &str, raw: &str) -> String {
    let text = match sorted_arguments(tool, raw) {
        Some(arguments) if arguments.is_empty() => "No arguments".to_owned(),
        Some(arguments) => {
            let parts = arguments.iter().map(|(name, value, is_main)| {
                let value = value_text(value);
                if *is_main {
                    value
                } else if value.contains('\n') {
                    format!("{name}:\n{value}")
                } else {
                    format!("{name}: {value}")
                }
            });
            parts.collect::<Vec<_>>().join("\n")
        }
        None if raw.trim().is_empty() => "No arguments".to_owned(),
        None => raw.to_owned(),
    };
    let text = plain_text(&text);
    match text.char_indices().nth(MAX_QUESTION_CHARS) {
        // Always more than what fits on the screen, so it is marked as incomplete.
        Some((end, _)) => format!("{}…", &text[..end]),
        None => text,
    }
}

/// What came back: short results as they are, and the size of others.
fn outcome(result: &ToolResultRecord, images: usize) -> String {
    match result.status {
        ToolResultStatus::Denied => return "not allowed".to_owned(),
        ToolResultStatus::Blocked => return "blocked".to_owned(),
        ToolResultStatus::Success | ToolResultStatus::Error => {}
    }
    let text = payload_text(&result.content);
    let is_builtin = result.server_id.as_deref() == Some(BUILTIN_TOOLS_SERVER_ID);
    if let Some(outcome) = builtin_outcome(&text).filter(|_| is_builtin) {
        return outcome;
    }
    let mut lines = text.lines().filter(|line| !line.trim().is_empty());
    if result.status == ToolResultStatus::Error {
        return lines.next().map_or_else(|| "failed".to_owned(), one_line);
    }
    let attached: Vec<_> = [(images, "image"), (result.files.len(), "file")]
        .into_iter()
        .filter(|(number, _)| *number > 0)
        .map(|(number, noun)| count(number, noun))
        .collect();
    if !attached.is_empty() {
        return attached.join(", ");
    }
    match (lines.next(), lines.next()) {
        (None, _) => "nothing".to_owned(),
        (Some(line), None) => one_line(line),
        (Some(_), Some(_)) => count(text.trim_end().lines().count(), "line"),
    }
}

fn count(count: usize, noun: &str) -> String {
    let ending = if count == 1 { "" } else { "s" };
    format!("{count} {noun}{ending}")
}

/// What the headers of built-in tools say, which are written for models.
fn builtin_outcome(text: &str) -> Option<String> {
    let first = text.lines().next()?;
    if let Some(code) = first.strip_prefix("Exit code: ") {
        return Some(format!("exit {}", one_line(code)));
    }
    if first.starts_with("File: ") {
        let range = text.lines().nth(1)?.strip_prefix("Lines ")?;
        let (range, total) = range.split_once(" of ")?;
        let total: usize = total.parse().ok()?;
        return Some(if range == format!("1-{total}") {
            count(total, "line")
        } else {
            format!("lines {range} of {total}")
        });
    }
    if first.starts_with("URL: ") {
        let (_, body) = text.split_once("\n\n")?;
        return Some(count(body.trim_end().lines().count(), "line"));
    }
    if first.starts_with("Title: ") {
        let results = text.lines().filter(|line| line.starts_with("Title: "));
        return Some(count(results.count(), "result"));
    }
    None
}

/// The text in a result or error, or everything if it has another form.
fn payload_text(content: &str) -> String {
    let payload = serde_json::from_str::<Value>(content).ok();
    let error = payload.as_ref().and_then(|payload| payload.get("error"));
    let message = error.and_then(|error| error.get("message").or(Some(error))?.as_str());
    if let Some(message) = message {
        return message.to_owned();
    }
    let blocks = payload.as_ref().and_then(|payload| payload.get("content"));
    let texts: Vec<&str> = blocks
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|block| block.get("text")?.as_str())
        .collect();
    if texts.is_empty() {
        content.to_owned()
    } else {
        texts.join("\n")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::builtin_tools::{EXECUTE_COMMAND_TOOL, READ_FILE_TOOL};

    fn call(name: &str, arguments: &str) -> ToolCallRecord {
        ToolCallRecord {
            id: "1".into(),
            name: name.into(),
            arguments: arguments.into(),
            provider: "p".into(),
        }
    }

    fn result(server: &str, status: ToolResultStatus, content: &str) -> ToolResultRecord {
        ToolResultRecord {
            tool_name: "t".into(),
            server_name: Some(server.into()),
            server_id: Some(server.into()),
            status,
            failure_kind: None,
            content: content.into(),
            tool_call_id: Some("1".into()),
            files: Vec::new(),
        }
    }

    fn line(call: &ToolCallRecord, state: CallState, width: usize) -> String {
        let (line, kinds) = call_line(call, state, width, &Theme::dark_default());
        assert_eq!(line.spans.len(), kinds.len());
        assert!(line.width() <= width, "{line}");
        line.to_string()
    }

    #[test]
    fn lines_say_what_came_back() {
        use ToolResultStatus::*;
        let read = call(READ_FILE_TOOL, r#"{"head": 20, "path": "src/main.rs"}"#);
        let run = call(EXECUTE_COMMAND_TOOL, r#"{"command": "cargo check"}"#);
        for (call, status, content, expected) in [
            (
                &read,
                Success,
                "a\nb\n",
                "✓ Read file src/main.rs, head=20 → 2 lines",
            ),
            (
                &read,
                Success,
                "",
                "✓ Read file src/main.rs, head=20 → nothing",
            ),
            (
                &read,
                Error,
                "\nNo such file\nx",
                "✗ Read file src/main.rs, head=20 → No such file",
            ),
            (
                &run,
                Success,
                "Exit code: 101\nx",
                "✓ Execute command cargo check → exit 101",
            ),
            (
                &run,
                Denied,
                "",
                "– Execute command cargo check → not allowed",
            ),
        ] {
            let result = result(BUILTIN_TOOLS_SERVER_ID, status, content);
            assert_eq!(line(call, CallState::Done(&result, 0), 80), expected);
        }
        assert_eq!(
            line(&run, CallState::Queued, 80),
            "· Execute command cargo check"
        );
        let image = result(BUILTIN_TOOLS_SERVER_ID, Success, "x");
        assert!(line(&run, CallState::Done(&image, 2), 80).ends_with("→ 2 images"));
    }

    #[test]
    fn servers_are_named_at_the_right() {
        let sum = call("sum", r#"{"a": 2, "b": "x"}"#);
        let content = r#"{"content": [{"type": "text", "text": "42"}]}"#;
        let result = result("Alpha", ToolResultStatus::Success, content);
        let text = line(&sum, CallState::Done(&result, 0), 60);
        assert!(text.starts_with(r#"✓ sum a=2, b="x" → 42  "#), "{text}");
        assert!(text.ends_with("  Alpha") && text.width() == 60, "{text}");
        assert!(!line(&sum, CallState::Done(&result, 0), 30).contains("Alpha"));

        // A server can't pass its tool off as a built-in one.
        let read = call(READ_FILE_TOOL, "{}");
        assert!(line(&read, CallState::Done(&result, 0), 60)
            .starts_with(&format!("✓ {READ_FILE_TOOL} → 42")));
    }

    #[test]
    fn lines_always_fit_and_hide_nothing() {
        let long = "word \u{1b}[31m\u{202e}界\n".repeat(200);
        let arguments = serde_json::json!({ "x": long }).to_string();
        let call = call("lookup", &arguments);
        let result = result("Alpha", ToolResultStatus::Error, &long);
        for width in 2..100 {
            let text = line(&call, CallState::Done(&result, 0), width);
            assert!(!text.contains(['\u{1b}', '\u{202e}', '\n']));
            if width > 45 {
                assert!(text.contains("lookup word") && text.contains("→ word"));
            }
        }
    }

    #[test]
    fn questions_show_all_arguments() {
        let raw = r#"{"interactive": true, "command": "ls\nrm x"}"#;
        assert_eq!(
            question_text(EXECUTE_COMMAND_TOOL, raw),
            "ls\nrm x\ninteractive: true"
        );
        assert_eq!(
            question_text("sum", r#"{"a": 2, "b": "x\ny"}"#),
            "a: 2\nb:\nx\ny"
        );
        assert_eq!(question_text("sum", "{}"), "No arguments");
        assert_eq!(question_text("sum", "{broken"), "{broken");
    }
}

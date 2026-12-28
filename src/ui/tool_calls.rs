//! Tool calls in the transcript: one line for each call, which its result completes.
//!
//! Calls that a model makes together appear at once and run one after the other. Their
//! lines never wrap and their columns are fixed, so nothing in the list moves while that
//! happens or when more calls follow.

use crate::core::attachments::format_size;
use crate::core::builtin_tools::{find_spec_by_model_name, BUILTIN_TOOLS_SERVER_ID};
use crate::core::message::{AppMessageKind, Message};
use crate::core::tool_history::{
    RecallOutcome, RecallRecord, ToolCallRecord, ToolEntry, ToolResultRecord, ToolResultStatus,
    CALL_INTERRUPTED,
};
use crate::ui::span::SpanKind;
use crate::ui::theme::Theme;
use crate::utils::text::{collapse_whitespace, count_noun, plain_text, truncate_to_width};
use ratatui::style::Modifier;
use ratatui::text::{Line, Span};
use serde_json::Value;
use std::collections::HashMap;
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

/// Arguments that say the most about what a built-in tool does.
const MAIN_ARGUMENTS: [&str; 5] = ["path", "command", "url", "query", "prompt"];
/// Longer texts are only shown in part, which also keeps drawing them quick.
const MAX_QUESTION_CHARS: usize = 8_000;
const MAX_LINE_CHARS: usize = 1_000;
/// Space for the name. Longer ones only push the rest of their own line.
const NAME_WIDTH: usize = 18;
/// Narrower lines don't align what follows the name.
const MIN_WIDTH_FOR_COLUMNS: usize = 60;
/// Space that is kept for results from the start, so that they don't shorten arguments.
const RESULT_WIDTH: usize = 12;
const GAP: usize = 2;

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
    /// An earlier result was read again.
    Recalled(&'a RecallOutcome),
}

/// Finds the results of the calls in a transcript.
pub struct ToolResults<'a> {
    by_call: HashMap<&'a str, (&'a ToolResultRecord, usize)>,
    calls: HashMap<&'a str, &'a ToolCallRecord>,
    recalls: HashMap<&'a str, &'a RecallRecord>,
}

impl<'a> ToolResults<'a> {
    pub fn new(messages: impl IntoIterator<Item = &'a Message>) -> Self {
        let mut results = Self {
            by_call: HashMap::new(),
            calls: HashMap::new(),
            recalls: HashMap::new(),
        };
        for message in messages {
            match message.tool.as_deref() {
                Some(ToolEntry::Call(call)) => {
                    results.calls.insert(&call.id, call);
                }
                Some(ToolEntry::Result(result)) => {
                    if let Some(id) = &result.tool_call_id {
                        results.by_call.insert(id, (result, message.images.len()));
                    }
                }
                Some(ToolEntry::Recall(recall)) => {
                    results.recalls.insert(&recall.call.id, recall);
                }
                None => {}
            }
        }
        results
    }

    pub fn state(&self, call: &ToolCallRecord) -> CallState<'a> {
        let recall = self.recalls.get(call.id.as_str());
        if let Some(outcome) = recall.and_then(|recall| recall.outcome.as_ref()) {
            return CallState::Recalled(outcome);
        }
        match self.by_call.get(call.id.as_str()) {
            Some((result, _)) if result.content.ends_with(CALL_INTERRUPTED) => CallState::Cancelled,
            Some((result, images)) => CallState::Done(result, *images),
            None => CallState::Cancelled,
        }
    }

    /// Whether the line of a call shows this result.
    pub fn is_shown_by_call(&self, result: &ToolResultRecord) -> bool {
        let id = result.tool_call_id.as_deref();
        id.is_some_and(|id| self.calls.contains_key(id) || self.recalls.contains_key(id))
    }

    /// The name of the tool and what it works on.
    fn describe(&self, call: &ToolCallRecord) -> (String, String) {
        if let Some(recall) = self.recalls.get(call.id.as_str()) {
            return ("Recall".to_owned(), self.recalled_call(recall));
        }
        let result = self.by_call.get(call.id.as_str());
        let is_from_server = result.is_some_and(|(result, _)| {
            result.server_id.as_deref() != Some(BUILTIN_TOOLS_SERVER_ID)
        });
        (
            tool_label(&call.name, is_from_server),
            short_arguments(&call.name, &call.arguments),
        )
    }

    fn recalled_call(&self, recall: &RecallRecord) -> String {
        let target = recall.target().unwrap_or_default();
        let subject = match self.calls.get(target.as_str()) {
            Some(call) => {
                let (name, arguments) = self.describe(call);
                format!("{name} {arguments}").trim_end().to_owned()
            }
            None => one_line(&target),
        };
        match recall.query() {
            Some(query) => format!("\"{}\" in {subject}", one_line(&query)),
            None => subject,
        }
    }
}

/// Results are at the end of the line. In wide terminals, that is before the edge, so that
/// they aren't too far away from the rest.
fn line_width(width: usize) -> usize {
    width.min((width * 3 / 4).clamp(100, 140))
}

/// The line of a call, which fits in `width` columns: what ran, on what, and what came
/// back.
pub fn call_line(
    call: &ToolCallRecord,
    state: CallState,
    results: &ToolResults,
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
        CallState::Recalled(outcome) if outcome.has_failed => ("✗", error),
        CallState::Recalled(_) => ("✓", muted),
    };
    let (name_style, argument_style) = match state {
        CallState::Asking => (strong, strong),
        _ => (muted, text),
    };
    let (outcome, has_failed) = match state {
        CallState::Cancelled => ("cancelled".to_owned(), false),
        CallState::Recalled(outcome) if outcome.has_failed => (short_error(&outcome.text), true),
        CallState::Recalled(outcome) => (one_line(&outcome.text), false),
        CallState::Done(result, images) => (
            outcome(result, images),
            result.status == ToolResultStatus::Error,
        ),
        _ => (String::new(), false),
    };
    let outcome_style = if has_failed { error } else { muted };

    let width = line_width(width);
    let (name, arguments) = results.describe(call);
    let mut name = truncate_to_width(&name, width.saturating_sub(2));
    let column = if width < MIN_WIDTH_FOR_COLUMNS {
        0
    } else {
        NAME_WIDTH
    };
    let padding = column.saturating_sub(name.width()).max(1);
    name.push_str(&" ".repeat(padding.min(width.saturating_sub(2 + name.width()))));

    let room = width.saturating_sub(2 + name.width());
    let outcome_room = match arguments.len() {
        0 => room,
        _ if has_failed => (room / 2).max(RESULT_WIDTH).min(room),
        _ => (width * 3 / 10).max(RESULT_WIDTH).min(room),
    };
    let outcome = truncate_to_width(&outcome, outcome_room);
    let kept = outcome.width().max(RESULT_WIDTH.min(room / 3)) + GAP;
    let arguments = shorten(&arguments, room.saturating_sub(kept));
    let gap = room.saturating_sub(arguments.width() + outcome.width());

    let mut spans = vec![
        (
            Span::styled(format!("{mark} "), mark_style),
            SpanKind::AppPrefix,
        ),
        (Span::styled(name, name_style), SpanKind::Text),
        (Span::styled(arguments, argument_style), SpanKind::Text),
    ];
    if !outcome.is_empty() {
        spans.push((Span::raw(" ".repeat(gap)), SpanKind::Text));
        spans.push((Span::styled(outcome, outcome_style), SpanKind::Text));
    }
    let (spans, kinds): (Vec<_>, Vec<_>) = spans.into_iter().unzip();
    (Line::from(spans), kinds)
}

/// Shortens addresses and paths in the middle, as their end says the most, and other
/// text at the end.
fn shorten(text: &str, width: usize) -> String {
    let is_path = text.contains('/') && !text.contains(' ');
    if !is_path || text.width() <= width || width < 8 {
        return truncate_to_width(text, width);
    }
    let end_width = width / 2;
    let mut end = text.len();
    for (index, grapheme) in text.grapheme_indices(true).rev() {
        if text[index..].width() > end_width {
            break;
        }
        debug_assert_eq!(index + grapheme.len(), end);
        end = index;
    }
    let start = truncate_to_width(text, width - text[end..].width());
    format!("{start}{}", &text[end..])
}

/// Leaves out what most addresses have in common.
fn without_scheme(text: &str) -> &str {
    match text.strip_prefix("https://") {
        Some(rest) if !rest.contains(' ') => {
            let rest = rest.strip_prefix("www.").unwrap_or(rest);
            rest.strip_suffix('/').unwrap_or(rest)
        }
        _ => text,
    }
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
    if let [(_, value, _)] | [(_, value, true), ..] = arguments.as_slice() {
        return without_scheme(&one_line(&value_text(value))).to_owned();
    }
    let parts = arguments
        .iter()
        .map(|(name, value, _)| one_line(&format!("{name}={value}")));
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
        return lines
            .next()
            .map_or_else(|| "failed".to_owned(), short_error);
    }
    let attached: Vec<_> = [(images, "image"), (result.files.len(), "file")]
        .into_iter()
        .filter(|(number, _)| *number > 0)
        .map(|(number, noun)| count_noun(number, noun))
        .collect();
    if !attached.is_empty() {
        return attached.join(", ");
    }
    if let Ok(value) = serde_json::from_str::<Value>(&text) {
        return match &value {
            value if is_empty(value) => "empty".to_owned(),
            Value::Array(items) => count_noun(items.len(), "item"),
            Value::Object(_) => format_size(text.len() as u64),
            value => one_line(&value_text(value)),
        };
    }
    match (lines.next(), lines.next()) {
        (None, _) => "empty".to_owned(),
        (Some(line), None) => one_line(line),
        (Some(_), Some(_)) => count_noun(text.trim_end().lines().count(), "line"),
    }
}

/// The first sentence, without what the mark says already.
fn short_error(line: &str) -> String {
    let mut line = line;
    for start in ["Tool call failure: ", "Request failed: "] {
        line = line.strip_prefix(start).unwrap_or(line);
    }
    let sentence = line.split(". ").next().unwrap_or(line);
    one_line(sentence.strip_suffix('.').unwrap_or(sentence))
}

fn is_empty(value: &Value) -> bool {
    match value {
        Value::Null => true,
        Value::String(text) => text.trim().is_empty(),
        Value::Array(items) => items.is_empty(),
        Value::Object(fields) => fields.values().all(is_empty),
        Value::Bool(_) | Value::Number(_) => false,
    }
}

/// What the headers of built-in tools say, which are written for models.
fn builtin_outcome(text: &str) -> Option<String> {
    let first = text.lines().next()?;
    if let Some(code) = first.strip_prefix("Exit code: ") {
        return Some(format!("exit {}", one_line(code)));
    }
    if first.starts_with("File: ") {
        let range = text.lines().nth(1)?.strip_prefix("Lines ")?;
        let (start, end) = range.split_once(" of ")?.0.split_once('-')?;
        let (start, end) = (start.parse::<usize>().ok()?, end.parse::<usize>().ok()?);
        return Some(count_noun((end + 1).saturating_sub(start), "line"));
    }
    if first.starts_with("Failed to ") {
        // The line shows already what the first part names.
        let (_, reason) = first.rsplit_once(": ")?;
        return Some(one_line(reason.split(" (os error").next()?));
    }
    if first.starts_with("URL: ") {
        let (_, body) = text.split_once("\n\n")?;
        return Some(count_noun(body.trim_end().lines().count(), "line"));
    }
    if first.starts_with("Title: ") {
        let results = text.lines().filter(|line| line.starts_with("Title: "));
        return Some(count_noun(results.count(), "result"));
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
        let mut messages = vec![Message::tool_call("").with_tool(ToolEntry::Call(call.clone()))];
        if let CallState::Done(result, _) = state {
            let entry = ToolEntry::Result(result.clone());
            messages.push(Message::tool_result("").with_tool(entry));
        }
        let results = ToolResults::new(&messages);
        let (line, kinds) = call_line(call, state, &results, width, &Theme::dark_default());
        assert_eq!(line.spans.len(), kinds.len());
        assert!(line.width() <= width, "{line}");
        line.to_string()
    }

    fn columns(call: &ToolCallRecord, state: CallState) -> (String, String, String) {
        let text = line(call, state, 100);
        let (name, rest) = text.split_at_checked(18 + 2 + "✓".len() - 1).unwrap();
        let (arguments, result) = rest.rsplit_once("  ").unwrap_or((rest, ""));
        let [name, arguments, result] = [name, arguments, result].map(|it| it.trim().to_owned());
        (name, arguments, result)
    }

    #[test]
    fn lines_say_what_came_back() {
        use ToolResultStatus::*;
        let read = call(READ_FILE_TOOL, r#"{"head": 20, "path": "src/main.rs"}"#);
        for (status, content, mark, expected) in [
            (Success, "a\nb\n", '✓', "2 lines"),
            (Success, "", '✓', "empty"),
            (
                Success,
                "File: /x\nLines 1-94 of 94\n\nx\ny",
                '✓',
                "94 lines",
            ),
            (Success, "File: /x\nLines 1-20 of 94\n\nx", '✓', "20 lines"),
            (Success, "42", '✓', "42"),
            (Success, r#"{"a": [], "b": {"c": null}}"#, '✓', "empty"),
            (Success, r#"[1, 2]"#, '✓', "2 items"),
            (Success, r#"{"id": 12345}"#, '✓', "13 bytes"),
            (Error, "\nNo such file\nx", '✗', "No such file"),
            (
                Error,
                "Failed to read /x: No such file or directory (os error 2)",
                '✗',
                "No such file or directory",
            ),
            (Error, r#"{"error": "Exit code: 101\nx"}"#, '✗', "exit 101"),
            (
                Error,
                r#"{"error": "Request failed: HTTP 404 Not Found. The site responded: Oh"}"#,
                '✗',
                "HTTP 404 Not Found",
            ),
            (Denied, "", '–', "not allowed"),
        ] {
            let result = result(BUILTIN_TOOLS_SERVER_ID, status, content);
            let (name, arguments, result) = columns(&read, CallState::Done(&result, 0));
            assert_eq!(name, format!("{mark} Read file"));
            assert_eq!(
                (arguments.as_str(), result.as_str()),
                ("src/main.rs", expected)
            );
        }
        let image = result(BUILTIN_TOOLS_SERVER_ID, Success, "x");
        assert_eq!(columns(&read, CallState::Done(&image, 2)).2, "2 images");
    }

    #[test]
    fn columns_stay_where_they_are() {
        let done = result("Alpha", ToolResultStatus::Success, "x\ny");
        let long = format!(
            r#"{{"url": "https://www.example.org/{}/last-part/"}}"#,
            "a/b".repeat(60)
        );
        for width in [60, 80, 100, 160, 200] {
            let (short, long) = (call("sum", r#"{"a": 42}"#), call("sum", &long));
            let queued = line(&long, CallState::Queued, width);
            let finished = line(&long, CallState::Done(&done, 0), width);
            assert!(
                finished["✓".len()..].starts_with(&queued["·".len()..]),
                "{queued}\n{finished}"
            );
            assert!(queued.contains(" example.org/") && queued.ends_with("/last-part"));
            assert_eq!(finished.width(), line_width(width));
            let short = line(&short, CallState::Done(&done, 0), width);
            assert_eq!(short.width(), line_width(width));
            assert_eq!(short.find("42"), finished.find("example"));
        }

        for (terminal, line) in [(60, 60), (120, 100), (160, 120), (190, 140), (300, 140)] {
            assert_eq!(line_width(terminal), line);
        }

        // A server can't pass its tool off as a built-in one.
        let read = call(READ_FILE_TOOL, "{}");
        let text = line(&read, CallState::Done(&done, 0), 60);
        assert!(text.contains(READ_FILE_TOOL), "{text}");
    }

    #[test]
    fn lines_always_fit_and_hide_nothing() {
        let long = "word \u{1b}[31m\u{202e}界\n".repeat(200);
        let arguments = serde_json::json!({ "x": long }).to_string();
        let call = call("lookup", &arguments);
        let result = result("Alpha", ToolResultStatus::Error, &long);
        for width in 2..120 {
            let text = line(&call, CallState::Done(&result, 0), width);
            assert!(!text.contains(['\u{1b}', '\u{202e}', '\n']));
            if width > 45 {
                assert!(text.matches("word").count() >= 2, "{text}");
            }
        }
        let http = without_scheme("http://www.example.org/");
        assert_eq!(http, "http://www.example.org/");
    }

    #[test]
    fn recalls_name_the_call_that_they_read() {
        let entry = |id: &str, name: &str, arguments: &str| ToolCallRecord {
            id: id.into(),
            ..call(name, arguments)
        };
        let message = |entry| Message::tool_call("").with_tool(entry);
        let recall = |id: &str, arguments: &str, text: &str, has_failed| RecallRecord {
            call: entry(id, crate::core::INSTANT_RECALL_TOOL, arguments),
            outcome: Some(RecallOutcome {
                text: text.into(),
                has_failed,
            }),
        };
        let read = entry("read", READ_FILE_TOOL, r#"{"path": "a.txt"}"#);
        let recalls = [
            recall("1", r#"{"tool_call_id": "read"}"#, "12 KB", false),
            recall(
                "2",
                r#"{"tool_call_id": "read", "query": "x y"}"#,
                "3 matches",
                false,
            ),
            recall("3", r#"{"tool_call_id": "gone"}"#, "No result. Oh", true),
        ];
        let mut messages = vec![message(ToolEntry::Call(read))];
        messages.extend(
            recalls
                .iter()
                .cloned()
                .map(|it| message(ToolEntry::Recall(it))),
        );
        let results = ToolResults::new(&messages);
        let lines = recalls.each_ref().map(|recall| {
            let state = results.state(&recall.call);
            let theme = Theme::dark_default();
            let line = call_line(&recall.call, state, &results, 80, &theme).0;
            collapse_whitespace(&line.to_string())
        });
        assert_eq!(
            lines,
            [
                "✓ Recall Read file a.txt 12 KB",
                "✓ Recall \"x y\" in Read file a.txt 3 matches",
                "✗ Recall gone No result",
            ]
        );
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

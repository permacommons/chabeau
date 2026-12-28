//! Fields of a form, and the checks of their values.

use super::{one_line, CursorMotion, InputEdit};
use crate::core::text_wrapping::display_text;
use crate::ui::key_bar::Key;
use crate::ui::text_editor::{TextEditor, Viewport};
use crate::utils::text::{plain_text, sanitize_pasted_text};
use serde_json::Number;
use std::fmt;
use std::time::{Duration, Instant};

#[derive(Debug, Clone, PartialEq)]
pub enum FieldValue {
    Text(String),
    Secret(Secret),
    Number(Number),
    Bool(bool),
    /// The value of the selected [`Choice`].
    Choice(String),
    /// The values of the checked [`Choice`]s, in the order of the choices.
    Choices(Vec<String>),
}

/// A text that debug output leaves out.
#[derive(Clone, PartialEq, Eq)]
pub struct Secret(pub String);

impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Secret(…)")
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Choice {
    pub value: String,
    pub label: String,
}

impl Choice {
    pub fn new(value: impl Into<String>, label: impl AsRef<str>) -> Self {
        Self {
            value: value.into(),
            label: one_line(label),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextFormat {
    Email,
    Uri,
    /// Such as 2026-12-31.
    Date,
    /// Such as 2026-12-31T18:30:00Z.
    DateTime,
    /// The name of something in commands.
    Id,
    /// An ID that only has characters that are safe everywhere.
    PlainId,
    /// Where to find something on the web.
    WebAddress,
}

impl TextFormat {
    fn hint(self) -> &'static str {
        match self {
            Self::Email => "An email address",
            Self::Uri => "A full address, such as https://example.com",
            Self::Date => "A date, such as 2026-12-31",
            Self::DateTime => "A date and time, such as 2026-12-31T18:30:00Z",
            Self::Id => "An ID without spaces",
            Self::PlainId => "An ID with only a-z, 0-9, - and _",
            Self::WebAddress => "An address that starts with https:// or http://",
        }
    }

    fn accepts(self, text: &str) -> bool {
        match self {
            Self::Email => text.split_once('@').is_some_and(|(name, domain)| {
                let is_valid = |c: char| !c.is_whitespace() && c != '@';
                !name.is_empty()
                    && !domain.is_empty()
                    && (name.chars().chain(domain.chars())).all(is_valid)
            }),
            Self::Uri => reqwest::Url::parse(text).is_ok() && !text.contains(char::is_whitespace),
            // The parser also takes dates without leading zeros.
            Self::Date => {
                text.len() == 10 && chrono::NaiveDate::parse_from_str(text, "%Y-%m-%d").is_ok()
            }
            Self::DateTime => chrono::DateTime::parse_from_rfc3339(text).is_ok(),
            Self::Id => !text.contains(char::is_whitespace),
            Self::PlainId => {
                let is_plain = |c| matches!(c, 'a'..='z' | '0'..='9' | '-' | '_');
                text.chars().all(is_plain)
            }
            Self::WebAddress => {
                let is_web = |url: reqwest::Url| matches!(url.scheme(), "https" | "http");
                Self::Uri.accepts(text) && reqwest::Url::parse(text).is_ok_and(is_web)
            }
        }
    }
}

const NOTHING_SELECTED: &str = "nothing selected";

/// Returns what is wrong with a text.
type Check = fn(&str) -> Result<(), String>;

#[derive(Debug, Clone)]
pub(super) enum FieldKind {
    Text {
        input: TextEditor,
        min_length: Option<u64>,
        max_length: Option<u64>,
        format: Option<TextFormat>,
        is_one_line: bool,
        /// Values that other things have already.
        taken: Vec<String>,
        /// Says what else is wrong with a text, unless it is still the one that comes second.
        verify: Option<(Check, String)>,
    },
    /// A text that is never shown or copied, such as a password.
    Secret {
        input: TextEditor,
        /// Whether there is one already, which stays if nothing is entered.
        is_stored: bool,
    },
    Number {
        input: TextEditor,
        is_integer: bool,
        min: Option<f64>,
        max: Option<f64>,
    },
    Toggle(bool),
    Choice {
        choices: Vec<Choice>,
        selected: Option<usize>,
    },
    Choices {
        /// With whether they are checked.
        choices: Vec<(Choice, bool)>,
        cursor: usize,
        min: Option<u64>,
        max: Option<u64>,
    },
    /// Shows or hides the fields after it. It has no value.
    Section {
        is_open: bool,
    },
}

#[derive(Debug, Clone)]
pub struct Field {
    pub(super) id: String,
    pub(super) label: String,
    pub(super) description: String,
    pub(super) required: bool,
    pub(super) kind: FieldKind,
    /// What a list shows if nothing is selected.
    pub(super) empty_label: String,
    /// The choice that the field belongs to, and the values with which it is needed.
    pub(super) condition: Option<(String, Vec<String>)>,
    search: Search,
    /// What is wrong with the value, found when the focus left the field.
    pub(super) problem: Option<String>,
    /// The first line shown of a long text. Kept in range when the form is drawn.
    pub(super) scroll: usize,
}

impl Field {
    fn new(id: impl Into<String>, label: impl AsRef<str>, kind: FieldKind) -> Self {
        Self {
            id: id.into(),
            label: one_line(label),
            description: String::new(),
            required: false,
            kind,
            empty_label: NOTHING_SELECTED.to_owned(),
            condition: None,
            search: Search::default(),
            problem: None,
            scroll: 0,
        }
    }

    pub fn text(id: impl Into<String>, label: impl AsRef<str>, value: &str) -> Self {
        let kind = FieldKind::Text {
            input: TextEditor::new(text_input(value)),
            min_length: None,
            max_length: None,
            format: None,
            is_one_line: false,
            taken: Vec::new(),
            verify: None,
        };
        Self::new(id, label, kind)
    }

    /// A text that is hidden. If one `is_stored`, leaving the field empty keeps it.
    pub fn secret(
        id: impl Into<String>,
        label: impl AsRef<str>,
        value: &str,
        is_stored: bool,
    ) -> Self {
        let input = TextEditor::new(text_input(value));
        Self::new(id, label, FieldKind::Secret { input, is_stored })
    }

    pub fn number(id: impl Into<String>, label: impl AsRef<str>, value: Option<Number>) -> Self {
        let value = value.map(|value| value.to_string()).unwrap_or_default();
        let kind = FieldKind::Number {
            input: TextEditor::new(value),
            is_integer: false,
            min: None,
            max: None,
        };
        Self::new(id, label, kind)
    }

    pub fn toggle(id: impl Into<String>, label: impl AsRef<str>, value: bool) -> Self {
        Self::new(id, label, FieldKind::Toggle(value))
    }

    /// A line that shows or hides the fields from there to the next section.
    pub(super) fn section(label: impl AsRef<str>, is_open: bool) -> Self {
        Self::new("", label, FieldKind::Section { is_open })
    }

    /// A list of which one is selected. `value` is ignored if it isn't one of them.
    pub fn choice(
        id: impl Into<String>,
        label: impl AsRef<str>,
        choices: Vec<Choice>,
        value: Option<&str>,
    ) -> Self {
        let selected = choices.iter().position(|c| Some(c.value.as_str()) == value);
        Self::new(id, label, FieldKind::Choice { choices, selected })
    }

    /// A list of which any number can be checked.
    pub fn choices(
        id: impl Into<String>,
        label: impl AsRef<str>,
        choices: Vec<Choice>,
        values: &[String],
    ) -> Self {
        let with_state = choices.into_iter().map(|choice| {
            let is_checked = values.contains(&choice.value);
            (choice, is_checked)
        });
        let kind = FieldKind::Choices {
            choices: with_state.collect(),
            cursor: 0,
            min: None,
            max: None,
        };
        Self::new(id, label, kind)
    }

    pub fn description(mut self, description: &str) -> Self {
        self.description = plain_text(description).trim().to_owned();
        self
    }

    /// Says what it means if nothing is selected, such as "automatic".
    pub fn empty_label(mut self, label: &str) -> Self {
        self.empty_label = one_line(label);
        self
    }

    /// Only asks for this if one of the `values` is selected in the choice with this ID.
    /// Otherwise, there is no value, whatever it was before.
    pub fn only_with(mut self, choice: &str, values: &[&str]) -> Self {
        let values = values.iter().map(|value| value.to_string()).collect();
        self.condition = Some((choice.to_owned(), values));
        self
    }

    pub fn required(mut self, required: bool) -> Self {
        self.required = required;
        self
    }

    pub fn format(mut self, value: Option<TextFormat>) -> Self {
        if let FieldKind::Text { format, .. } = &mut self.kind {
            *format = value;
        }
        self
    }

    /// Keeps a text on one line, without space around it.
    pub fn one_line(mut self) -> Self {
        if let FieldKind::Text { is_one_line, .. } = &mut self.kind {
            *is_one_line = true;
        }
        self
    }

    /// Refuses these texts, as they are in use.
    pub fn unique(mut self, values: Vec<String>) -> Self {
        if let FieldKind::Text { taken, .. } = &mut self.kind {
            *taken = values;
        }
        self
    }

    /// Checks a text with a function, which returns what is wrong with it. The text so far
    /// is always accepted.
    pub fn verify(mut self, check: Check) -> Self {
        if let FieldKind::Text { verify, input, .. } = &mut self.kind {
            *verify = Some((check, input.text().to_owned()));
        }
        self
    }

    /// Limits the length of a text, or how many choices may be checked.
    pub fn length(mut self, shortest: Option<u64>, longest: Option<u64>) -> Self {
        match &mut self.kind {
            FieldKind::Text {
                min_length: min,
                max_length: max,
                ..
            }
            | FieldKind::Choices { min, max, .. } => (*min, *max) = (shortest, longest),
            _ => {}
        }
        self
    }

    /// Limits a number.
    pub fn range(mut self, integer: bool, lowest: Option<f64>, highest: Option<f64>) -> Self {
        if let FieldKind::Number {
            is_integer,
            min,
            max,
            ..
        } = &mut self.kind
        {
            (*is_integer, *min, *max) = (integer, lowest, highest);
        }
        self
    }

    /// The value in a form that shows whether it has changed.
    pub(super) fn content(&self) -> String {
        match &self.kind {
            FieldKind::Text { input, .. }
            | FieldKind::Secret { input, .. }
            | FieldKind::Number { input, .. } => input.text().to_owned(),
            FieldKind::Section { .. } => String::new(),
            FieldKind::Toggle(value) => value.to_string(),
            FieldKind::Choice { selected, .. } => format!("{selected:?}"),
            FieldKind::Choices { choices, .. } => choices
                .iter()
                .map(|(_, is_checked)| if *is_checked { 'x' } else { ' ' })
                .collect(),
        }
    }

    /// The keys that are special to the field.
    pub(super) fn keys(&self) -> Vec<Key> {
        match &self.kind {
            FieldKind::Text { .. } | FieldKind::Number { .. } if !self.accepts_lines() => {
                Vec::new()
            }
            FieldKind::Text { .. } | FieldKind::Number { .. } => vec![
                Key::new("Alt+Enter", "new line"),
                Key::new("Ctrl+T", "editor"),
            ],
            FieldKind::Secret { .. } => Vec::new(),
            FieldKind::Section { is_open } => {
                vec![Key::new("Space", if *is_open { "hide" } else { "show" })]
            }
            FieldKind::Toggle(_) => vec![Key::new("Space", "change")],
            FieldKind::Choice { .. } => vec![Key::new("←/→", "choose")],
            FieldKind::Choices { .. } => {
                vec![Key::new("Space", "select"), Key::new("←/→", "move")]
            }
        }
    }

    /// The limits of the value.
    pub(super) fn hint(&self) -> String {
        match &self.kind {
            FieldKind::Text {
                min_length,
                max_length,
                format,
                ..
            } => {
                let format = format.map(|format| format.hint().to_owned());
                let length = limits(*min_length, *max_length);
                let length = length.map(|limits| format!("{limits} characters"));
                let parts: Vec<_> = [format, length].into_iter().flatten().collect();
                parts.join(". ")
            }
            FieldKind::Number {
                is_integer,
                min,
                max,
                ..
            } => {
                let kind = if *is_integer {
                    "A whole number"
                } else {
                    "A number"
                };
                match limits(*min, *max) {
                    Some(limits) => format!("{kind}, {}", limits.to_lowercase()),
                    None => kind.to_owned(),
                }
            }
            FieldKind::Toggle(_) | FieldKind::Secret { .. } | FieldKind::Section { .. } => {
                String::new()
            }
            FieldKind::Choice { choices, .. } => {
                let empty = (self.empty_label != NOTHING_SELECTED && !self.required)
                    .then_some(self.empty_label.as_str());
                let labels = choices.iter().map(|choice| choice.label.as_str());
                let labels: Vec<_> = empty.into_iter().chain(labels).collect();
                format!("One of: {}", labels.join(", "))
            }
            FieldKind::Choices { min, max, .. } => limits(*min, *max)
                .map(|limits| format!("{limits} can be selected"))
                .unwrap_or_default(),
        }
    }

    /// Returns the value if there is one, and notes what is wrong with it.
    pub(super) fn check(&mut self) -> Option<FieldValue> {
        let result = self.value();
        self.problem = match &result {
            Ok(None) if self.needs_value() => Some("This is required".to_owned()),
            Ok(_) => None,
            Err(problem) => Some(problem.clone()),
        };
        result.ok().flatten()
    }

    /// Whether it can't stay empty.
    pub(super) fn needs_value(&self) -> bool {
        let has_stored = matches!(self.kind, FieldKind::Secret { is_stored, .. } if is_stored);
        self.required && !has_stored
    }

    /// The selected value, if this is a list with one.
    pub(super) fn selected(&self) -> Option<&str> {
        match &self.kind {
            FieldKind::Choice { choices, selected } => {
                selected.map(|index| choices[index].value.as_str())
            }
            _ => None,
        }
    }

    fn value(&self) -> Result<Option<FieldValue>, String> {
        Ok(Some(match &self.kind {
            FieldKind::Section { .. } => return Ok(None),
            FieldKind::Secret { input, .. } => match input.text().trim() {
                "" => return Ok(None),
                text => FieldValue::Secret(Secret(text.to_owned())),
            },
            FieldKind::Text {
                input,
                min_length,
                max_length,
                format,
                is_one_line,
                taken,
                verify,
            } => {
                let mut text = input.text();
                if *is_one_line {
                    text = text.trim();
                }
                if text.is_empty() {
                    return Ok(None);
                }
                if let Some(format) = format.filter(|format| !format.accepts(text)) {
                    return Err(format!("Enter {}", lower_first(format.hint())));
                }
                if taken.iter().any(|value| value == text) {
                    return Err(format!("'{text}' is in use already"));
                }
                if let Some((verify, _)) = verify.as_ref().filter(|(_, first)| first != text) {
                    verify(text)?;
                }
                let length = text.chars().count() as u64;
                if let Some(limits) = broken_limits(length, *min_length, *max_length) {
                    return Err(format!("Enter {limits} characters, not {length}"));
                }
                FieldValue::Text(text.to_owned())
            }
            FieldKind::Number {
                input,
                is_integer,
                min,
                max,
            } => {
                let text = input.text().trim();
                if text.is_empty() {
                    return Ok(None);
                }
                let whole = text.parse::<i64>().ok().map(Number::from);
                let number = whole.or_else(|| {
                    let number = text.parse::<f64>().ok().filter(|_| !is_integer)?;
                    Number::from_f64(number)
                });
                let Some(number) = number else {
                    let kind = if *is_integer {
                        "whole number"
                    } else {
                        "number"
                    };
                    return Err(format!("Enter a {kind}"));
                };
                let value = number.as_f64().unwrap_or_default();
                if let Some(limits) = broken_limits(value, *min, *max) {
                    return Err(format!("Enter a number, {limits}"));
                }
                FieldValue::Number(number)
            }
            FieldKind::Toggle(value) => FieldValue::Bool(*value),
            FieldKind::Choice { choices, selected } => match selected {
                Some(selected) => FieldValue::Choice(choices[*selected].value.clone()),
                None => return Ok(None),
            },
            FieldKind::Choices {
                choices, min, max, ..
            } => {
                let checked = choices.iter().filter(|(_, is_checked)| *is_checked);
                let values: Vec<_> = checked.map(|(choice, _)| choice.value.clone()).collect();
                if values.is_empty() && !self.required {
                    return Ok(None);
                }
                if let Some(limits) = broken_limits(values.len() as u64, *min, *max) {
                    return Err(format!("Select {limits}"));
                }
                FieldValue::Choices(values)
            }
        }))
    }

    pub(super) fn paste(&mut self, text: &str) {
        let mut text = text_input(text);
        if !self.accepts_lines() {
            text = text.trim_matches('\n').replace('\n', " ");
        }
        if let Some(input) = self.text_editor_mut() {
            input.insert(&text);
            self.problem = None;
        }
    }

    /// Whether the value can have several lines, unlike a number or an email address.
    fn accepts_lines(&self) -> bool {
        matches!(
            self.kind,
            FieldKind::Text {
                format: None,
                is_one_line: false,
                ..
            }
        )
    }

    pub(super) fn text_editor(&self) -> Option<&TextEditor> {
        match &self.kind {
            FieldKind::Text { input, .. }
            | FieldKind::Secret { input, .. }
            | FieldKind::Number { input, .. } => Some(input),
            _ => None,
        }
    }

    pub(super) fn text_editor_mut(&mut self) -> Option<&mut TextEditor> {
        match &mut self.kind {
            FieldKind::Text { input, .. }
            | FieldKind::Secret { input, .. }
            | FieldKind::Number { input, .. } => Some(input),
            _ => None,
        }
    }

    pub(super) fn edit(&mut self, edit: InputEdit, viewport: Viewport) {
        if edit == InputEdit::Insert('\n') && !self.accepts_lines() {
            return;
        }
        let step = match edit {
            InputEdit::Move { motion, .. } => match motion {
                CursorMotion::Left => Some(-1),
                CursorMotion::Right => Some(1),
                _ => None,
            },
            _ => None,
        };
        match &mut self.kind {
            FieldKind::Text { input, .. }
            | FieldKind::Secret { input, .. }
            | FieldKind::Number { input, .. } => {
                input.apply(edit, viewport);
            }
            FieldKind::Section { is_open } => match edit {
                InputEdit::Insert(' ') => *is_open = !*is_open,
                _ if step.is_some() => *is_open = !*is_open,
                _ => return,
            },
            FieldKind::Toggle(value) => match edit {
                InputEdit::Insert(' ') => *value = !*value,
                _ if step.is_some() => *value = !*value,
                InputEdit::Insert('y' | 'Y') => *value = true,
                InputEdit::Insert('n' | 'N') => *value = false,
                _ => return,
            },
            FieldKind::Choice { choices, .. } if choices.is_empty() => return,
            FieldKind::Choices { choices, .. } if choices.is_empty() => return,
            FieldKind::Choice { choices, selected } => match (edit, step) {
                (_, Some(step)) => {
                    // An optional field can go back to having no value.
                    let has_none = !self.required || selected.is_none();
                    let count = choices.len() + usize::from(has_none);
                    let current = selected.unwrap_or(choices.len());
                    let next = moved(current, step, count);
                    *selected = (next < choices.len()).then_some(next);
                }
                (InputEdit::Insert(' '), _) if !self.search.can_add(' ', choices.iter()) => {
                    *selected = Some(moved(
                        selected.unwrap_or(choices.len() - 1),
                        1,
                        choices.len(),
                    ));
                }
                (InputEdit::Insert(letter), _) => {
                    match self.search.add(letter, choices.iter(), *selected) {
                        Some(found) => *selected = Some(found),
                        None => return,
                    }
                }
                (InputEdit::DeleteBack | InputEdit::DeleteForward, _) => *selected = None,
                _ => return,
            },
            FieldKind::Choices {
                choices, cursor, ..
            } => match (edit, step) {
                (_, Some(step)) => {
                    *cursor = moved(*cursor, step, choices.len());
                    return;
                }
                (InputEdit::Insert(' '), _) => choices[*cursor].1 ^= true,
                (InputEdit::Insert(letter), _) => {
                    let choices = choices.iter().map(|(choice, _)| choice);
                    if let Some(found) = self.search.add(letter, choices, Some(*cursor)) {
                        *cursor = found;
                    }
                    return;
                }
                _ => return,
            },
        }
        if !matches!(edit, InputEdit::Move { .. }) || step.is_some() {
            self.problem = None;
        }
    }
}

/// Text from elsewhere as it can go into a field.
fn text_input(text: &str) -> String {
    display_text(&sanitize_pasted_text(text))
}

fn moved(position: usize, step: isize, count: usize) -> usize {
    (position + count).saturating_add_signed(step) % count
}

/// The start of a label that the user is typing to find it.
#[derive(Debug, Clone, Default)]
struct Search {
    text: String,
    last_key: Option<Instant>,
}

impl Search {
    /// A longer pause starts a new search.
    const PAUSE: Duration = Duration::from_millis(1500);

    fn text(&self) -> &str {
        let is_recent = self.last_key.is_some_and(|key| key.elapsed() < Self::PAUSE);
        if is_recent {
            &self.text
        } else {
            ""
        }
    }

    fn can_add<'a>(&self, letter: char, choices: impl Iterator<Item = &'a Choice>) -> bool {
        let text = self.text();
        !text.is_empty() && find(choices, 0, &format!("{text}{letter}")).is_some()
    }

    /// Returns the next choice that starts with what was typed. If there is none, only the
    /// new letter counts, so the same letter goes through all choices that start with it.
    fn add<'a>(
        &mut self,
        letter: char,
        choices: impl Iterator<Item = &'a Choice> + Clone,
        current: Option<usize>,
    ) -> Option<usize> {
        let text = format!("{}{letter}", self.text());
        let longer = (text.chars().count() > 1)
            .then(|| find(choices.clone(), current.unwrap_or(0), &text))
            .flatten();
        self.last_key = Some(Instant::now());
        if longer.is_some() {
            self.text = text;
            return longer;
        }
        self.text = letter.to_string();
        find(
            choices,
            current.map_or(0, |current| current + 1),
            &self.text,
        )
    }
}

/// The next label that starts with a text, from `start` on and then from the top.
fn find<'a>(choices: impl Iterator<Item = &'a Choice>, start: usize, text: &str) -> Option<usize> {
    let text = text.to_lowercase();
    let matches = choices.enumerate().filter_map(|(position, choice)| {
        let is_match = choice.label.to_lowercase().starts_with(&text);
        is_match.then_some(position)
    });
    // Those before the start come last.
    matches.min_by_key(|position| (*position < start, *position))
}

fn limits<T: ToString + PartialEq>(min: Option<T>, max: Option<T>) -> Option<String> {
    Some(match (min, max) {
        (Some(min), Some(max)) if min == max => format!("Exactly {}", min.to_string()),
        (Some(min), Some(max)) => format!("{} to {}", min.to_string(), max.to_string()),
        (Some(min), None) => format!("At least {}", min.to_string()),
        (None, Some(max)) => format!("At most {}", max.to_string()),
        (None, None) => return None,
    })
}

/// Describes the limits if the value is outside of them.
fn broken_limits<T: ToString + PartialOrd>(
    value: T,
    min: Option<T>,
    max: Option<T>,
) -> Option<String> {
    let is_low = min.as_ref().is_some_and(|min| value < *min);
    let is_high = max.as_ref().is_some_and(|max| value > *max);
    let limits = (is_low || is_high).then(|| limits(min, max))?;
    limits.as_deref().map(lower_first)
}

fn lower_first(text: &str) -> String {
    let mut chars = text.chars();
    let first = chars.next().map(|c| c.to_ascii_lowercase());
    first.into_iter().chain(chars).collect()
}

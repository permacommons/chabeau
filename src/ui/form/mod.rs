//! Windows that ask for values.
//!
//! A [`Form`] shows text and [`Field`]s, takes keys and pasted text, and checks the
//! values. It knows nothing about who asks or what happens with the answers: keys lead to
//! a [`FormOutcome`], which [`crate::app::forms`] passes on to whoever opened the form.

mod field;
mod render;

use field::FieldKind;
pub use field::{Choice, Field, FieldValue, Secret, TextFormat};
pub use render::render_form;

use crate::ui::input_edit::{input_edit_for_key, CursorMotion, InputEdit};
use crate::ui::text_editor::{TextEditor, Viewport};
use crate::utils::text::{collapse_whitespace, plain_text, sanitize_pasted_text};
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

/// How a form ends.
#[derive(Debug, Clone, PartialEq)]
pub enum FormOutcome {
    /// The IDs of the fields and their values, in order. Optional fields without a value
    /// are missing.
    Submitted(Vec<(String, FieldValue)>),
    Declined,
    /// Closed without a decision.
    Cancelled,
    /// The key of a [`Form::shortcut`].
    Shortcut(char),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum NoteKind {
    Text,
    Hint,
    Strong,
    Link,
    Warning,
}

#[derive(Debug, Clone)]
struct Note {
    kind: NoteKind,
    text: String,
    /// Where a link leads.
    target: Option<String>,
}

/// A way to end the form that waits for the same key again.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Pending {
    Cancel,
    Decline,
}

#[derive(Debug, Clone)]
pub struct Form {
    title: String,
    notes: Vec<Note>,
    fields: Vec<Field>,
    /// The values that the fields had at first.
    original: Vec<String>,
    /// Whether the first values are unsaved changes themselves.
    starts_changed: bool,
    /// The field that takes keys, if there are any fields.
    focus: usize,
    submit: Option<String>,
    cancel: String,
    decline: Option<String>,
    /// Asked before declining, if at all.
    decline_question: Option<String>,
    pending: Option<Pending>,
    shortcuts: Vec<(char, String)>,
    /// The first line shown. Kept in range when the form is drawn.
    scroll: usize,
    /// Whether the field with the focus must be visible. Otherwise, a form with a long
    /// text would open at the end of it.
    follows_focus: bool,
    /// The columns for text in fields when the form was last drawn.
    text_width: usize,
}

impl Form {
    pub fn new(title: impl AsRef<str>) -> Self {
        Self {
            title: one_line(title),
            notes: Vec::new(),
            fields: Vec::new(),
            original: Vec::new(),
            starts_changed: false,
            focus: 0,
            submit: Some("send".into()),
            cancel: "cancel".into(),
            decline: None,
            decline_question: None,
            pending: None,
            shortcuts: Vec::new(),
            scroll: 0,
            follows_focus: false,
            text_width: 0,
        }
    }

    fn note(mut self, kind: NoteKind, text: &str) -> Self {
        let text = plain_text(text).trim_end().to_owned();
        if !text.is_empty() {
            self.notes.push(Note {
                kind,
                text,
                target: None,
            });
        }
        self
    }

    /// Adds a paragraph above the fields.
    pub fn text(self, text: &str) -> Self {
        self.note(NoteKind::Text, text)
    }

    /// Adds a paragraph in the background, such as advice.
    pub fn hint(self, text: &str) -> Self {
        self.note(NoteKind::Hint, text)
    }

    /// Adds a paragraph that stands out.
    pub fn strong(self, text: &str) -> Self {
        self.note(NoteKind::Strong, text)
    }

    /// Adds a link to click, if the terminal supports it.
    pub fn link(self, text: &str, target: &str) -> Self {
        let mut form = self.note(NoteKind::Link, text);
        if let Some(note) = form.notes.last_mut().filter(|it| it.kind == NoteKind::Link) {
            note.target = Some(target.to_owned());
        }
        form
    }

    pub fn warning(self, text: &str) -> Self {
        self.note(NoteKind::Warning, text)
    }

    pub fn field(mut self, field: Field) -> Self {
        self.original.push(field.content());
        self.fields.push(field);
        self
    }

    /// Puts the fields after this into a part that can be hidden, such as "More settings".
    /// They keep their values while they are hidden.
    pub fn section(self, label: &str, is_open: bool) -> Self {
        self.field(Field::section(label, is_open))
    }

    /// Treats the values that the form starts with as changes that would get lost.
    pub fn starts_changed(mut self, starts_changed: bool) -> Self {
        self.starts_changed = starts_changed;
        self
    }

    /// Names what Enter does at the end, such as "save". `None` turns it off.
    pub fn submit_label(mut self, label: Option<&str>) -> Self {
        self.submit = label.map(one_line);
        self
    }

    /// Names what Esc does, such as "close".
    pub fn cancel_label(mut self, label: &str) -> Self {
        self.cancel = one_line(label);
        self
    }

    /// Lets the user refuse, which is different from closing the form.
    pub fn decline_label(mut self, label: &str) -> Self {
        self.decline = Some(one_line(label));
        self
    }

    /// Asks this when the user refuses, which then takes the same key again.
    pub fn decline_question(mut self, question: &str) -> Self {
        self.decline_question = Some(one_line(question));
        self
    }

    /// Adds a letter that ends the form. Only for forms without fields, as letters are
    /// input otherwise.
    pub fn shortcut(mut self, key: char, label: &str) -> Self {
        self.shortcuts.push((key, one_line(label)));
        self
    }

    #[cfg(test)]
    pub fn title(&self) -> &str {
        &self.title
    }

    /// Which fields are needed with the choices made so far.
    fn needed(&self) -> Vec<bool> {
        let has_choice = |(id, values): &(String, Vec<String>)| {
            let mut choices = self.fields.iter().filter(|field| field.id == *id);
            let selected = choices.find_map(Field::selected);
            selected.is_some_and(|selected| values.iter().any(|value| value == selected))
        };
        let conditions = self.fields.iter().map(|field| field.condition.as_ref());
        let mut needed: Vec<bool> = conditions.map(|it| it.is_none_or(has_choice)).collect();
        // A section without fields is pointless.
        let mut has_fields = false;
        for (field, needed) in self.fields.iter().zip(&mut needed).rev() {
            if matches!(field.kind, FieldKind::Section { .. }) {
                *needed = has_fields;
                has_fields = false;
            } else {
                has_fields |= *needed;
            }
        }
        needed
    }

    /// Which fields can be seen and have the focus.
    fn shown(&self) -> Vec<bool> {
        let mut is_open = true;
        let mut shown = self.needed();
        for (field, shown) in self.fields.iter().zip(&mut shown) {
            match field.kind {
                FieldKind::Section { is_open: open } => is_open = open,
                _ => *shown &= is_open,
            }
        }
        shown
    }

    fn next_field(&self) -> Option<usize> {
        let mut fields = self.shown().into_iter().enumerate().skip(self.focus + 1);
        fields.find_map(|(index, is_shown)| is_shown.then_some(index))
    }

    fn previous_field(&self) -> Option<usize> {
        self.shown()[..self.focus].iter().rposition(|shown| *shown)
    }

    fn is_changed(&self) -> bool {
        let content = self.fields.iter().map(Field::content);
        self.starts_changed || !content.eq(self.original.iter().cloned())
    }

    /// Handles a key, and returns how the form ends if it does.
    pub fn handle_key(&mut self, key: &KeyEvent) -> Option<FormOutcome> {
        let modifiers = key.modifiers - KeyModifiers::SHIFT;
        let is_ctrl = modifiers == KeyModifiers::CONTROL;
        let declines = key.code == KeyCode::Char('d') && is_ctrl && self.decline.is_some();
        if let Some(pending) = self.pending.take() {
            // Other keys only answer the question.
            return match pending {
                Pending::Cancel if key.code == KeyCode::Esc => Some(FormOutcome::Cancelled),
                Pending::Decline if declines => Some(FormOutcome::Declined),
                _ => None,
            };
        }
        match key.code {
            KeyCode::Esc if self.is_changed() => self.pending = Some(Pending::Cancel),
            KeyCode::Esc => return Some(FormOutcome::Cancelled),
            _ if declines && self.decline_question.is_some() => {
                self.pending = Some(Pending::Decline);
            }
            _ if declines => return Some(FormOutcome::Declined),
            KeyCode::Char('s') if is_ctrl => return self.submit(),
            KeyCode::Enter | KeyCode::Char('j')
                if Self::starts_line(key) && !self.fields.is_empty() =>
            {
                self.edit(InputEdit::Insert('\n'));
            }
            KeyCode::Enter if self.next_field().is_some() => self.focus_next(),
            KeyCode::Enter => return self.submit(),
            KeyCode::Tab => {
                let first = self.shown().iter().position(|shown| *shown);
                self.set_focus(self.next_field().or(first).unwrap_or(0));
            }
            KeyCode::BackTab => {
                let last = self.shown().iter().rposition(|shown| *shown);
                self.set_focus(self.previous_field().or(last).unwrap_or(0));
            }
            KeyCode::PageUp => self.scroll_by(-5),
            KeyCode::PageDown => self.scroll_by(5),
            KeyCode::Up if self.fields.is_empty() => self.scroll_by(-1),
            KeyCode::Down if self.fields.is_empty() => self.scroll_by(1),
            KeyCode::Up | KeyCode::Down => {
                let has_moved = input_edit_for_key(key).is_some_and(|edit| self.edit(edit));
                // Other keys for these directions select text or move by paragraph.
                let leaves = key.modifiers.is_empty() || self.edited_text().is_none();
                match key.code {
                    _ if has_moved || !leaves => {}
                    KeyCode::Up => self.set_focus(self.previous_field().unwrap_or(self.focus)),
                    _ => self.focus_next(),
                }
            }
            KeyCode::Char(c) if self.fields.is_empty() && modifiers.is_empty() => {
                return self.handle_letter(c.to_ascii_lowercase());
            }
            _ => {
                self.follows_focus = !self.fields.is_empty();
                if let Some(edit) = input_edit_for_key(key) {
                    self.edit(edit);
                }
            }
        }
        None
    }

    /// Whether a key starts a new line, as in the main input.
    fn starts_line(key: &KeyEvent) -> bool {
        match key.code {
            KeyCode::Enter => key.modifiers == KeyModifiers::ALT,
            _ => key.modifiers == KeyModifiers::CONTROL,
        }
    }

    /// Passes a command to the field with the focus. Returns whether that has moved the
    /// text cursor to another place on screen.
    fn edit(&mut self, edit: InputEdit) -> bool {
        let Some(field) = self.fields.get_mut(self.focus) else {
            return false;
        };
        self.follows_focus = true;
        let width = self.text_width;
        let cursor = |field: &Field| field.text_editor().map(|text| text.cursor_place(width));
        let before = cursor(field);
        field.edit(edit, Viewport { width, page: 1 });
        cursor(field) != before
    }

    fn handle_letter(&self, letter: char) -> Option<FormOutcome> {
        if self.shortcuts.iter().any(|(key, _)| *key == letter) {
            return Some(FormOutcome::Shortcut(letter));
        }
        (letter == 'd' && self.decline.is_some()).then_some(FormOutcome::Declined)
    }

    /// Adds text to the field with the focus, if it takes text.
    pub fn paste(&mut self, text: &str) {
        self.pending = None;
        if let Some(field) = self.fields.get_mut(self.focus) {
            self.follows_focus = true;
            field.paste(text);
        }
    }

    /// Replaces the text of the field with the focus. Undo brings it back.
    pub fn replace_text(&mut self, text: &str) {
        let Some(old) = self.edited_text().map(|editor| editor.text().to_owned()) else {
            return;
        };
        let mut text = sanitize_pasted_text(text);
        // Editors end the last line.
        if text.ends_with('\n') && !old.ends_with('\n') {
            text.pop();
        }
        if text == old {
            return;
        }
        self.select_all();
        if text.is_empty() {
            self.take_selection(true);
        } else {
            self.paste(&text);
        }
    }

    /// The text of the field with the focus, if it has any.
    pub fn edited_text(&self) -> Option<&TextEditor> {
        self.fields.get(self.focus)?.text_editor()
    }

    /// Whether the field with the focus has a text that must not be shown elsewhere.
    pub fn hides_text(&self) -> bool {
        let field = self.fields.get(self.focus);
        field.is_some_and(|field| matches!(field.kind, FieldKind::Secret { .. }))
    }

    pub fn select_all(&mut self) {
        self.pending = None;
        self.follows_focus = true;
        let field = self.fields.get_mut(self.focus);
        if let Some(editor) = field.and_then(Field::text_editor_mut) {
            editor.select_all();
        }
    }

    /// Returns the selected text and drops the selection. Cutting also deletes the text.
    /// Hidden text stays as it is.
    pub fn take_selection(&mut self, cut: bool) -> Option<String> {
        self.pending = None;
        self.follows_focus = true;
        if self.hides_text() {
            return None;
        }
        let field = self.fields.get_mut(self.focus)?;
        let text = field.text_editor_mut()?.take_selection(cut)?;
        if cut {
            field.problem = None;
        }
        Some(text)
    }

    /// Checks all values, and returns them if they are valid. Otherwise, the first field
    /// with a problem gets the focus.
    pub fn submit(&mut self) -> Option<FormOutcome> {
        self.submit.as_ref()?;
        let mut values = Vec::new();
        let needed = self.needed();
        for (field, is_needed) in self.fields.iter_mut().zip(needed) {
            if !is_needed {
                field.problem = None;
            } else if let Some(value) = field.check() {
                values.push((field.id.clone(), value));
            }
        }
        if let Some(problem) = self.fields.iter().position(|f| f.problem.is_some()) {
            let mut before = self.fields[..problem].iter_mut().rev();
            let section = before.find_map(|field| match &mut field.kind {
                FieldKind::Section { is_open } => Some(is_open),
                _ => None,
            });
            if let Some(is_open) = section {
                *is_open = true;
            }
            self.focus = problem;
            self.follows_focus = true;
            return None;
        }
        Some(FormOutcome::Submitted(values))
    }

    fn focus_next(&mut self) {
        self.set_focus(self.next_field().unwrap_or(self.focus));
    }

    fn set_focus(&mut self, focus: usize) {
        self.follows_focus = true;
        if focus != self.focus {
            self.fields[self.focus].check();
            self.focus = focus;
        }
    }

    fn scroll_by(&mut self, lines: isize) {
        self.follows_focus = false;
        self.scroll = self.scroll.saturating_add_signed(lines);
    }
}

fn one_line(text: impl AsRef<str>) -> String {
    collapse_whitespace(&plain_text(text.as_ref()))
}

#[cfg(test)]
mod tests;

//! A text that can be edited, for everything in Chabeau that accepts text.
//!
//! [`TextEditor`] holds a text with its cursor, selection and undo steps. It doesn't know
//! where it is shown: its owner maps keys to [`InputEdit`]s with
//! [`input_edit_for_key`](crate::ui::input_edit::input_edit_for_key), passes them to
//! [`TextEditor::apply`], and draws [`TextEditor::lines`].
//!
//! - All positions are byte offsets into the text.
//! - Each change replaces one part of the text, which is one undo step.
//! - The cursor never stops inside a character made of several parts, or inside a
//!   placeholder such as `[Image #1]`.

mod history;
mod movement;
#[cfg(test)]
mod tests;
mod view;

pub use view::EditorStyles;

use crate::core::text_wrapping::WrappedCursorLayout;
use crate::core::user_attachments::placeholder_ranges;
use crate::ui::input_edit::{CursorMotion, InputEdit};
use history::{Edit, History, Run};
use std::cell::RefCell;
use std::ops::Range;
use std::sync::Arc;

/// The space in which a text is shown, for movements that depend on it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Viewport {
    /// Columns before the text wraps.
    pub width: usize,
    /// Lines to move by with Page Up and Page Down.
    pub page: usize,
}

#[derive(Debug, Clone, Default)]
pub struct TextEditor {
    text: String,
    cursor: usize,
    /// Where the selection starts. It ends at the cursor, which can be on either side.
    anchor: Option<usize>,
    /// The cursor rests at the end of a split line rather than the start of the next one.
    /// Both are the same position.
    at_line_end: bool,
    /// The column that moving up and down returns to after shorter lines.
    preferred_column: Option<usize>,
    /// Texts that are moved over and deleted as a whole.
    placeholders: Vec<String>,
    history: History,
    layout: RefCell<Option<(usize, Arc<WrappedCursorLayout>)>>,
}

impl TextEditor {
    /// Starts with a text and the cursor at its end.
    pub fn new(text: impl Into<String>) -> Self {
        let text = text.into();
        Self {
            cursor: text.len(),
            text,
            ..Self::default()
        }
    }

    /// Replaces everything, including the undo steps.
    pub fn set_text(&mut self, text: impl Into<String>) {
        let placeholders = std::mem::take(&mut self.placeholders);
        *self = Self::new(text);
        self.placeholders = placeholders;
    }

    pub fn text(&self) -> &str {
        &self.text
    }

    pub fn cursor(&self) -> usize {
        self.cursor
    }

    /// Moves the cursor, or the end of the selection if one was started. It ends up at the
    /// end of the text or next to a placeholder if the position is not a place for it.
    pub fn set_cursor(&mut self, position: usize) {
        let position = self.text.floor_char_boundary(position);
        self.cursor = self.allowed_position(position);
        self.at_line_end = false;
        self.preferred_column = None;
    }

    /// Names the texts that count as one character, wherever they are in the text.
    pub fn set_placeholders(&mut self, placeholders: Vec<String>) {
        self.placeholders = placeholders;
    }

    pub fn placeholder_ranges(&self) -> Vec<Range<usize>> {
        placeholder_ranges(&self.text, self.placeholders.iter().map(String::as_str))
    }

    /// The selected part, unless it is empty.
    pub fn selection(&self) -> Option<Range<usize>> {
        let anchor = self.anchor.filter(|anchor| *anchor != self.cursor)?;
        Some(anchor.min(self.cursor)..anchor.max(self.cursor))
    }

    pub fn selected_text(&self) -> Option<&str> {
        self.selection().map(|range| &self.text[range])
    }

    /// Selects from the cursor on, unless there already is a selection to extend.
    pub fn start_selection(&mut self) {
        self.anchor.get_or_insert(self.cursor);
    }

    pub fn clear_selection(&mut self) {
        self.anchor = None;
    }

    pub fn select_all(&mut self) {
        self.set_cursor(self.text.len());
        self.anchor = Some(0);
    }

    /// Returns the selected text and drops the selection. Cutting also deletes the text.
    pub fn take_selection(&mut self, cut: bool) -> Option<String> {
        let text = self.selected_text()?.to_string();
        if cut {
            self.delete_selection();
        } else {
            self.clear_selection();
        }
        Some(text)
    }

    /// Inserts a text at the cursor in place of the selection, as one undo step.
    pub fn insert(&mut self, text: &str) {
        if !text.is_empty() {
            self.replace(self.selection_or_cursor(), text, None);
        }
    }

    pub fn delete_selection(&mut self) {
        self.replace(self.selection_or_cursor(), "", None);
    }

    /// Carries out a command, and returns whether that made a difference. If not, its key
    /// can do something else, such as leaving the text at its first line.
    pub fn apply(&mut self, edit: InputEdit, viewport: Viewport) -> bool {
        let state = |editor: &Self| (editor.cursor, editor.at_line_end, editor.selection());
        let before = state(self);
        let changed = match edit {
            InputEdit::Insert(c) => {
                let text = c.encode_utf8(&mut [0; 4]).to_string();
                self.replace(self.selection_or_cursor(), &text, Some(Run::Typing))
            }
            InputEdit::DeleteBack => self.delete_to(self.position_left(), Some(Run::DeletingBack)),
            InputEdit::DeleteForward => {
                self.delete_to(self.position_right(), Some(Run::DeletingForward))
            }
            InputEdit::DeleteWordBack => {
                self.delete_to(movement::deleted_word_start(&self.text, self.cursor), None)
            }
            InputEdit::DeleteWordForward => {
                self.delete_to(movement::deleted_word_end(&self.text, self.cursor), None)
            }
            InputEdit::DeleteToLineStart => {
                let start = movement::line_at(&self.text, self.cursor).start;
                let joins_lines = start == self.cursor;
                self.delete_to(start.saturating_sub(usize::from(joins_lines)), None)
            }
            InputEdit::DeleteToLineEnd => {
                let end = movement::line_at(&self.text, self.cursor).end;
                let joins_lines = end == self.cursor;
                self.delete_to((end + usize::from(joins_lines)).min(self.text.len()), None)
            }
            InputEdit::Undo => {
                let cursor = self.history.undo(&mut self.text);
                self.after_change(cursor)
            }
            InputEdit::Redo => {
                let cursor = self.history.redo(&mut self.text);
                self.after_change(cursor)
            }
            InputEdit::Move { motion, select } => {
                self.move_cursor(motion, select, viewport);
                false
            }
        };
        changed || before != state(self)
    }

    fn selection_or_cursor(&self) -> Range<usize> {
        self.selection().unwrap_or(self.cursor..self.cursor)
    }

    /// Deletes the selection, or else the text between the cursor and a position.
    fn delete_to(&mut self, position: usize, run: Option<Run>) -> bool {
        if let Some(selection) = self.selection() {
            return self.replace(selection, "", None);
        }
        let position = self.allowed_position(position);
        let range = position.min(self.cursor)..position.max(self.cursor);
        self.replace(range, "", run)
    }

    /// Makes a change. All of them go through here, except for undo and redo.
    fn replace(&mut self, range: Range<usize>, inserted: &str, run: Option<Run>) -> bool {
        self.anchor = None;
        if range.is_empty() && inserted.is_empty() {
            return false;
        }
        let edit = Edit {
            start: range.start,
            removed: self.text[range].to_string(),
            inserted: inserted.to_string(),
            cursor: self.cursor,
        };
        edit.apply(&mut self.text);
        let cursor = edit.cursor_after();
        self.history.record(edit, run);
        self.after_change(Some(cursor))
    }

    fn after_change(&mut self, cursor: Option<usize>) -> bool {
        let Some(cursor) = cursor else {
            return false;
        };
        self.anchor = None;
        self.layout.take();
        // This also moves it out of a placeholder that the change has completed.
        self.set_cursor(cursor);
        true
    }

    fn move_cursor(&mut self, motion: CursorMotion, select: bool, viewport: Viewport) {
        if select {
            self.start_selection();
        } else if let Some(selection) = self.selection() {
            self.clear_selection();
            // Leaving a selection sideways lands on the edge in that direction.
            match motion {
                CursorMotion::Left => return self.set_cursor(selection.start),
                CursorMotion::Right => return self.set_cursor(selection.end),
                _ => {}
            }
        } else {
            self.clear_selection();
        }

        let text = &self.text;
        let position = match motion {
            CursorMotion::Left => self.position_left(),
            CursorMotion::Right => self.position_right(),
            CursorMotion::WordLeft => movement::word_left(text, self.cursor),
            CursorMotion::WordRight => movement::word_right(text, self.cursor),
            CursorMotion::ParagraphUp => movement::paragraph_up(text, self.cursor),
            CursorMotion::ParagraphDown => movement::paragraph_down(text, self.cursor),
            CursorMotion::TextStart => 0,
            CursorMotion::TextEnd => text.len(),
            CursorMotion::Up => return self.move_by_lines(-1, viewport.width),
            CursorMotion::Down => return self.move_by_lines(1, viewport.width),
            CursorMotion::PageUp | CursorMotion::PageDown => {
                let page = viewport.page.max(1) as isize;
                let lines = if motion == CursorMotion::PageUp {
                    -page
                } else {
                    page
                };
                return self.move_by_lines(lines, viewport.width);
            }
            CursorMotion::LineStart | CursorMotion::LineEnd => {
                return self.move_in_line(motion == CursorMotion::LineEnd, viewport.width);
            }
        };
        self.set_cursor(position);
    }

    /// Moves up or down by lines as they are on screen, as far as there are any.
    fn move_by_lines(&mut self, lines: isize, width: usize) {
        let layout = self.layout(width);
        let column = self
            .preferred_column
            .unwrap_or_else(|| self.cursor_place(width).1);
        self.preferred_column = Some(column);
        for _ in 0..lines.unsigned_abs() {
            let (line, _) = self.cursor_place(width);
            let target = line.checked_add_signed(lines.signum());
            let Some((position, at_line_end)) =
                target.and_then(|line| layout.find_position_on_line(line, column))
            else {
                break;
            };
            self.place_cursor(position, at_line_end, column);
        }
    }

    fn move_in_line(&mut self, to_end: bool, width: usize) {
        let layout = self.layout(width);
        let line = &layout.lines()[self.cursor_place(width).0];
        if to_end {
            self.place_cursor(line.range.end, line.continues, line.width);
        } else {
            self.place_cursor(line.range.start, false, 0);
        }
    }

    fn place_cursor(&mut self, position: usize, at_line_end: bool, column: usize) {
        self.set_cursor(position);
        self.at_line_end = at_line_end && self.cursor == position;
        self.preferred_column = Some(column);
    }

    fn position_left(&self) -> usize {
        let mut placeholders = self.placeholder_ranges().into_iter();
        placeholders
            .find(|range| range.end == self.cursor)
            .map_or_else(
                || movement::left(&self.text, self.cursor),
                |range| range.start,
            )
    }

    fn position_right(&self) -> usize {
        let mut placeholders = self.placeholder_ranges().into_iter();
        placeholders
            .find(|range| range.start == self.cursor)
            .map_or_else(
                || movement::right(&self.text, self.cursor),
                |range| range.end,
            )
    }

    /// Moves a position out of a character or placeholder, onward from the cursor.
    fn allowed_position(&self, position: usize) -> usize {
        let character = movement::whole_character(&self.text, position);
        let mut placeholders = self.placeholder_ranges().into_iter();
        let is_inside = |range: &Range<usize>| range.start < position && position < range.end;
        placeholders
            .find(is_inside)
            .or(Some(character).filter(is_inside))
            .map_or(position, |range| {
                if position > self.cursor {
                    range.end
                } else {
                    range.start
                }
            })
    }
}

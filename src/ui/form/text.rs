//! Editable text of a form field.

use crate::core::text_wrapping::display_text;
use crate::ui::input_edit::{CursorMotion, InputEdit};
use crate::utils::text::sanitize_pasted_text;
use ratatui_textarea::{CursorMove, TextArea};
use std::ops::Range;
use unicode_segmentation::UnicodeSegmentation;

#[derive(Debug, Clone, Default)]
pub(super) struct TextInput {
    area: TextArea<'static>,
}

impl TextInput {
    pub(super) fn new(text: &str) -> Self {
        let text = display_text(&sanitize_pasted_text(text));
        let mut area = TextArea::from(text.split('\n'));
        area.move_cursor(CursorMove::Bottom);
        area.move_cursor(CursorMove::End);
        Self { area }
    }

    pub(super) fn text(&self) -> String {
        self.area.lines().join("\n")
    }

    pub(super) fn paste(&mut self, text: &str) {
        self.area
            .insert_str(display_text(&sanitize_pasted_text(text)));
    }

    /// The cursor as a number of characters from the start.
    pub(super) fn cursor(&self) -> usize {
        let cursor = self.area.cursor();
        self.index_of((cursor.0, cursor.1))
    }

    /// The selected characters.
    pub(super) fn selection(&self) -> Option<Range<usize>> {
        let (start, end) = self.area.selection_range()?;
        (start != end).then(|| self.index_of(start)..self.index_of(end))
    }

    fn index_of(&self, (row, column): (usize, usize)) -> usize {
        let before = self.area.lines().iter().take(row);
        before.map(|line| line.chars().count() + 1).sum::<usize>() + column
    }

    /// Moves up and down leave the field, so they do nothing here.
    pub(super) fn edit(&mut self, edit: InputEdit) {
        let area = &mut self.area;
        match edit {
            InputEdit::Insert(c) => {
                area.insert_str(c.to_string());
            }
            InputEdit::DeleteBack => self.delete_grapheme(CursorMotion::Left),
            InputEdit::DeleteForward => self.delete_grapheme(CursorMotion::Right),
            InputEdit::DeleteWordBack => {
                area.delete_word();
            }
            InputEdit::DeleteWordForward => {
                area.delete_next_word();
            }
            InputEdit::DeleteToLineStart => {
                area.delete_line_by_head();
            }
            InputEdit::DeleteToLineEnd => {
                area.delete_line_by_end();
            }
            InputEdit::Undo => {
                area.undo();
            }
            InputEdit::Redo => {
                area.redo();
            }
            InputEdit::Move { motion, select } => self.move_cursor(motion, select),
        }
    }

    fn delete_grapheme(&mut self, direction: CursorMotion) {
        if self.selection().is_none() {
            self.area.cancel_selection();
            self.area.start_selection();
            self.move_by_grapheme(direction);
        }
        if self.selection().is_some() {
            self.area.delete_char();
        }
        self.area.cancel_selection();
    }

    fn move_cursor(&mut self, motion: CursorMotion, select: bool) {
        if !select {
            self.area.cancel_selection();
        } else if !self.area.is_selecting() {
            self.area.start_selection();
        }
        let movement = match motion {
            CursorMotion::Left | CursorMotion::Right => return self.move_by_grapheme(motion),
            CursorMotion::WordLeft => CursorMove::WordBack,
            CursorMotion::WordRight => CursorMove::WordForward,
            CursorMotion::LineStart => CursorMove::Head,
            CursorMotion::LineEnd => CursorMove::End,
            CursorMotion::TextStart => CursorMove::Jump(0, 0),
            CursorMotion::TextEnd => CursorMove::Jump(u16::MAX, u16::MAX),
            CursorMotion::Up
            | CursorMotion::Down
            | CursorMotion::PageUp
            | CursorMotion::PageDown
            | CursorMotion::ParagraphUp
            | CursorMotion::ParagraphDown => return,
        };
        self.area.move_cursor(movement);
    }

    /// Moves over a whole character as it is seen, such as an emoji with several parts.
    fn move_by_grapheme(&mut self, direction: CursorMotion) {
        let cursor = self.area.cursor();
        let line = &self.area.lines()[cursor.0];
        let mut start = 0;
        let mut length = 0;
        for grapheme in line.graphemes(true) {
            length = grapheme.chars().count();
            let is_reached = match direction {
                CursorMotion::Left => start + length >= cursor.1,
                _ => start + length > cursor.1,
            };
            if is_reached {
                break;
            }
            start += length;
        }
        let (movement, count) = match direction {
            CursorMotion::Left => (CursorMove::Back, cursor.1.saturating_sub(start)),
            _ => (
                CursorMove::Forward,
                (start + length).saturating_sub(cursor.1),
            ),
        };
        // At the end of a line, one step leads to the next one.
        for _ in 0..count.max(1) {
            self.area.move_cursor(movement);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn moving(motion: CursorMotion, select: bool) -> InputEdit {
        InputEdit::Move { motion, select }
    }

    #[test]
    fn visible_characters_stay_whole() {
        let mut input = TextInput::new("a👩‍👩‍👧é");
        assert_eq!(input.cursor(), 7);
        input.edit(moving(CursorMotion::Left, false));
        assert_eq!(input.cursor(), 6);
        input.edit(InputEdit::DeleteBack);
        assert_eq!(input.text(), "aé");
        input.edit(moving(CursorMotion::TextStart, false));
        input.edit(InputEdit::DeleteForward);
        assert_eq!(input.text(), "é");
        input.edit(InputEdit::Undo);
        assert_eq!(input.text(), "aé");
        input.edit(moving(CursorMotion::TextStart, false));
        input.edit(InputEdit::DeleteBack);
        input.edit(moving(CursorMotion::TextEnd, false));
        input.edit(InputEdit::DeleteForward);
        assert_eq!(input.text(), "aé");
    }

    #[test]
    fn typing_replaces_the_selection() {
        let mut input = TextInput::new("one two");
        input.edit(moving(CursorMotion::WordLeft, true));
        assert_eq!(input.selection(), Some(4..7));
        input.edit(InputEdit::Insert('3'));
        assert_eq!(input.text(), "one 3");
        assert_eq!(input.selection(), None);
        input.edit(moving(CursorMotion::LineStart, true));
        input.edit(InputEdit::DeleteBack);
        assert_eq!(input.text(), "");
    }

    #[test]
    fn values_can_have_several_lines() {
        let mut input = TextInput::new("a\r\nb\u{1b}");
        assert_eq!(input.text(), "a\nb");
        assert_eq!(input.cursor(), 3);
        input.edit(moving(CursorMotion::Left, false));
        input.edit(InputEdit::DeleteBack);
        assert_eq!(input.text(), "ab");
        input.paste("1\n2");
        assert_eq!(input.text(), "a1\n2b");
    }
}

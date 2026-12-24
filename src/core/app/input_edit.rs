//! Editing commands for the text input.
//!
//! Every mode that accepts text maps keys to [`InputEdit`] and applies it here,
//! so editing behaves the same while composing, editing a message, or answering
//! a prompt.

use super::ui_state::{UiState, VerticalCursorDirection};
use ratatui_textarea::CursorMove;

/// A cursor movement, in terms of the text as wrapped on screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CursorMotion {
    Left,
    Right,
    WordLeft,
    WordRight,
    Up,
    Down,
    PageUp,
    PageDown,
    LineStart,
    LineEnd,
    ParagraphUp,
    ParagraphDown,
    TextStart,
    TextEnd,
}

/// A change to the input text, cursor, or selection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InputEdit {
    Insert(char),
    DeleteBack,
    DeleteForward,
    DeleteWordBack,
    DeleteWordForward,
    DeleteToLineStart,
    DeleteToLineEnd,
    Undo,
    Redo,
    /// Moves the cursor; `select` extends the selection instead of dropping it.
    Move {
        motion: CursorMotion,
        select: bool,
    },
}

impl UiState {
    /// Applies an editing command to the input. Deletions and insertions replace
    /// the selection when there is one.
    pub fn apply_input_edit(&mut self, edit: InputEdit, term_width: u16) {
        match edit {
            InputEdit::Insert(c) => self.apply_textarea_edit(|ta| ta.insert_char(c)),
            InputEdit::DeleteBack => self.delete_input_grapheme(CursorMotion::Left),
            InputEdit::DeleteForward => self.delete_input_grapheme(CursorMotion::Right),
            InputEdit::DeleteWordBack => self.apply_textarea_edit(|ta| {
                ta.delete_word();
            }),
            InputEdit::DeleteWordForward => self.apply_textarea_edit(|ta| {
                ta.delete_next_word();
            }),
            InputEdit::DeleteToLineStart => self.apply_textarea_edit(|ta| {
                ta.delete_line_by_head();
            }),
            InputEdit::DeleteToLineEnd => self.apply_textarea_edit(|ta| {
                ta.delete_line_by_end();
            }),
            InputEdit::Undo => self.apply_textarea_edit(|ta| {
                ta.undo();
            }),
            InputEdit::Redo => self.apply_textarea_edit(|ta| {
                ta.redo();
            }),
            InputEdit::Move { motion, select } => {
                self.move_input_cursor(motion, select, term_width)
            }
        }
    }

    fn delete_input_grapheme(&mut self, direction: CursorMotion) {
        if self.input_selection().is_none() {
            // Deleting through a selection removes the whole grapheme as one undo step.
            self.start_input_selection();
            self.move_input_grapheme(direction);
        }
        self.delete_input_selection();
    }

    fn move_input_grapheme(&mut self, direction: CursorMotion) {
        let target = self.adjacent_grapheme_boundary(direction == CursorMotion::Right);
        self.set_cursor_position(target);
    }

    fn move_input_cursor(&mut self, motion: CursorMotion, select: bool, term_width: u16) {
        if select {
            self.start_input_selection();
        } else {
            let selection = self.input_selection();
            self.clear_input_selection();
            // Leaving a selection sideways lands on the edge in that direction.
            if let Some(selection) = selection {
                match motion {
                    CursorMotion::Left => return self.set_cursor_position(selection.start),
                    CursorMotion::Right => return self.set_cursor_position(selection.end),
                    _ => {}
                }
            }
        }

        let page = usize::from(
            self.calculate_input_area_height(term_width)
                .saturating_sub(1)
                .max(1),
        );
        match motion {
            CursorMotion::Left | CursorMotion::Right => self.move_input_grapheme(motion),
            CursorMotion::WordLeft => {
                self.apply_textarea_edit(|ta| ta.move_cursor(CursorMove::WordBack))
            }
            CursorMotion::WordRight => {
                self.apply_textarea_edit(|ta| ta.move_cursor(CursorMove::WordForward))
            }
            CursorMotion::ParagraphUp => {
                self.apply_textarea_edit(|ta| ta.move_cursor(CursorMove::ParagraphBack))
            }
            CursorMotion::ParagraphDown => {
                self.apply_textarea_edit(|ta| ta.move_cursor(CursorMove::ParagraphForward))
            }
            CursorMotion::Up => {
                self.move_cursor_in_wrapped_input(term_width, VerticalCursorDirection::Up);
            }
            CursorMotion::Down => {
                self.move_cursor_in_wrapped_input(term_width, VerticalCursorDirection::Down);
            }
            CursorMotion::PageUp => {
                self.move_cursor_page_in_wrapped_input(
                    term_width,
                    VerticalCursorDirection::Up,
                    page,
                );
            }
            CursorMotion::PageDown => {
                self.move_cursor_page_in_wrapped_input(
                    term_width,
                    VerticalCursorDirection::Down,
                    page,
                );
            }
            CursorMotion::LineStart => {
                self.move_cursor_to_visual_line_start(term_width);
            }
            CursorMotion::LineEnd => {
                self.move_cursor_to_visual_line_end(term_width);
            }
            CursorMotion::TextStart => self.set_cursor_position(0),
            CursorMotion::TextEnd => self.set_cursor_position(usize::MAX),
        }
    }
}

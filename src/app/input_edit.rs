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

/// A run of single-character edits that share an undo step.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EditRun {
    Typing,
    DeletingBack,
    DeletingForward,
}

/// Groups the text area's edits into undo steps.
///
/// The text area undoes one edit at a time and records one per typed character.
/// This keeps the number of edits in each step, so that undo and redo move by
/// word. Once the text area drops its oldest edits, their steps do nothing.
#[derive(Debug, Clone, Default)]
pub(super) struct UndoSteps {
    done: Vec<usize>,
    undone: Vec<usize>,
    /// The run in progress, the cursor position it left, and its last character.
    run: Option<(EditRun, usize, char)>,
}

impl UndoSteps {
    /// Records one text area edit as its own step.
    pub(super) fn record(&mut self) {
        self.done.push(1);
        self.undone.clear();
        self.run = None;
    }

    /// Merges the latest step into the one before it.
    fn join_last(&mut self) {
        if let Some(edits) = self.done.pop() {
            match self.done.last_mut() {
                Some(previous) => *previous += edits,
                None => self.done.push(edits),
            }
        }
    }

    /// Whether editing `c` at `cursor` belongs to the run in progress. Typed words
    /// form steps together with the separators before them.
    fn continues(&self, run: EditRun, cursor: usize, c: char) -> bool {
        let Some((last_run, last_cursor, last)) = self.run else {
            return false;
        };
        let new_word = if run == EditRun::Typing {
            is_separator(c) && !is_separator(last)
        } else {
            !is_separator(c) && is_separator(last)
        };
        last_run == run && last_cursor == cursor && c != '\n' && !new_word
    }
}

/// Whether a character ends a word for undo. Chinese and Japanese text has no
/// spaces, so its punctuation counts too.
fn is_separator(c: char) -> bool {
    c.is_whitespace() || "。、，！？；：".contains(c)
}

impl UiState {
    /// Applies an editing command to the input. Deletions and insertions replace
    /// the selection when there is one.
    pub fn apply_input_edit(&mut self, edit: InputEdit, term_width: u16) {
        match edit {
            InputEdit::Insert(c) => self.type_input_char(c),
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
            InputEdit::Undo => self.undo_input_step(),
            InputEdit::Redo => self.redo_input_step(),
            InputEdit::Move { motion, select } => {
                self.move_input_cursor(motion, select, term_width)
            }
        }
    }

    fn delete_input_grapheme(&mut self, direction: CursorMotion) {
        if self.input_selection().is_some() {
            self.delete_input_selection();
            return;
        }

        let cursor = self.get_input_cursor_position();
        // Deleting through a selection removes the whole grapheme as one edit.
        self.clear_input_selection();
        self.start_input_selection();
        self.move_input_grapheme(direction);
        let deleted = self
            .input_selection_bytes()
            .and_then(|range| self.get_input_text()[range].chars().next());
        let run = if direction == CursorMotion::Left {
            EditRun::DeletingBack
        } else {
            EditRun::DeletingForward
        };
        let continues = deleted.is_some_and(|c| self.undo_steps.continues(run, cursor, c));
        self.delete_input_selection();

        if let Some(c) = deleted {
            self.finish_run_edit(run, c, continues);
        }
    }

    fn type_input_char(&mut self, c: char) {
        let continues = self.input_selection().is_none()
            && self
                .undo_steps
                .continues(EditRun::Typing, self.get_input_cursor_position(), c);
        self.insert_input_text(c.encode_utf8(&mut [0; 4]));
        self.finish_run_edit(EditRun::Typing, c, continues);
    }

    fn finish_run_edit(&mut self, run: EditRun, c: char, continues: bool) {
        if continues {
            self.undo_steps.join_last();
        }
        self.undo_steps.run = Some((run, self.get_input_cursor_position(), c));
    }

    /// Inserts text at the cursor as one undo step, replacing the selection.
    pub fn insert_input_text(&mut self, text: &str) {
        if text.is_empty() {
            return;
        }
        let replaces = self.input_selection().is_some();
        self.delete_input_selection();
        self.apply_textarea_edit(|ta| {
            ta.insert_str(text);
        });
        if replaces {
            self.undo_steps.join_last();
        }
    }

    fn undo_input_step(&mut self) {
        self.undo_steps.run = None;
        if let Some(edits) = self.undo_steps.done.pop() {
            self.undo_steps.undone.push(edits);
            self.update_textarea(|ta| {
                for _ in 0..edits {
                    ta.undo();
                }
            });
        }
    }

    fn redo_input_step(&mut self) {
        self.undo_steps.run = None;
        if let Some(edits) = self.undo_steps.undone.pop() {
            self.undo_steps.done.push(edits);
            self.update_textarea(|ta| {
                for _ in 0..edits {
                    ta.redo();
                }
            });
        }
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

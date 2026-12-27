//! Editing commands for text, and the keys for them.
//!
//! Everything that accepts text uses this key map, so that editing works the same
//! everywhere.

use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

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

/// Maps a key to its editing command. Keys that Chabeau uses for something else,
/// such as Ctrl+R, are handled by the registry before this map is consulted.
pub fn input_edit_for_key(key: &KeyEvent) -> Option<InputEdit> {
    use CursorMotion::*;
    use InputEdit::*;

    let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
    let alt = key.modifiers.contains(KeyModifiers::ALT);
    let by_word = ctrl || alt;

    let motion = match key.code {
        KeyCode::Char(c) => {
            return match (c, ctrl, alt) {
                (_, false, false) => Some(Insert(c)),
                ('h', true, false) => Some(DeleteBack),
                ('d', true, false) => Some(DeleteForward),
                ('w', true, false) | ('h', false, true) => Some(DeleteWordBack),
                ('d', false, true) => Some(DeleteWordForward),
                ('u', true, false) => Some(DeleteToLineStart),
                ('k', true, false) => Some(DeleteToLineEnd),
                ('z', true, false) => Some(Undo),
                ('y', true, false) => Some(Redo),
                _ => {
                    let motion = match (c, ctrl, alt) {
                        ('a', true, false) => LineStart,
                        ('e', true, false) => LineEnd,
                        ('f', true, false) => Right,
                        ('b', false, true) => WordLeft,
                        ('f', false, true) => WordRight,
                        ('p' | '[', false, true) => ParagraphUp,
                        ('n' | ']', false, true) => ParagraphDown,
                        ('<', false, true) => TextStart,
                        ('>', false, true) => TextEnd,
                        _ => return None,
                    };
                    Some(Move {
                        motion,
                        select: false,
                    })
                }
            };
        }
        KeyCode::Backspace if by_word => return Some(DeleteWordBack),
        KeyCode::Backspace => return Some(DeleteBack),
        KeyCode::Delete if by_word => return Some(DeleteWordForward),
        KeyCode::Delete => return Some(DeleteForward),
        KeyCode::Left if by_word => WordLeft,
        KeyCode::Left => Left,
        KeyCode::Right if by_word => WordRight,
        KeyCode::Right => Right,
        KeyCode::Up if by_word => ParagraphUp,
        KeyCode::Up => Up,
        KeyCode::Down if by_word => ParagraphDown,
        KeyCode::Down => Down,
        KeyCode::Home if ctrl => TextStart,
        KeyCode::Home => LineStart,
        KeyCode::End if ctrl => TextEnd,
        KeyCode::End => LineEnd,
        KeyCode::PageUp => PageUp,
        KeyCode::PageDown => PageDown,
        _ => return None,
    };

    Some(Move {
        motion,
        select: key.modifiers.contains(KeyModifiers::SHIFT),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unassigned_keys_do_not_edit() {
        for (code, modifiers) in [
            (KeyCode::BackTab, KeyModifiers::SHIFT),
            (KeyCode::Char('v'), KeyModifiers::CONTROL),
            (KeyCode::Char('v'), KeyModifiers::ALT),
            (KeyCode::Char('r'), KeyModifiers::CONTROL),
            (KeyCode::Esc, KeyModifiers::NONE),
        ] {
            assert_eq!(input_edit_for_key(&KeyEvent::new(code, modifiers)), None);
        }
    }
}

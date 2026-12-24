//! Key map shared by every mode that accepts text.

use crate::core::app::{CursorMotion, InputEdit};
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

/// Maps a key to its editing command. Keys that Chabeau uses for something else,
/// such as Ctrl+P, are handled by the registry before this map is consulted.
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

/// Whether a key belongs to the input even while the transcript has focus. Arrow
/// and paging keys act on the focused pane instead.
pub fn key_focuses_input(key: &KeyEvent) -> bool {
    matches!(
        key.code,
        KeyCode::Char(_) | KeyCode::Backspace | KeyCode::Delete
    )
}

/// A command run by the key pressed after Ctrl+G.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InputCommand {
    Copy,
    Cut,
    Paste,
    SelectAll,
}

impl InputCommand {
    /// Maps the key after Ctrl+G. Ctrl may still be held from the first key.
    pub fn for_key(key: &KeyEvent) -> Option<Self> {
        if key.modifiers.contains(KeyModifiers::ALT) {
            return None;
        }
        match key.code {
            KeyCode::Char('c' | 'C') => Some(Self::Copy),
            KeyCode::Char('x' | 'X') => Some(Self::Cut),
            KeyCode::Char('v' | 'V') => Some(Self::Paste),
            KeyCode::Char('a' | 'A') => Some(Self::SelectAll),
            _ => None,
        }
    }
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

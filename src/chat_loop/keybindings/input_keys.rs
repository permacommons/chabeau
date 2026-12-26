//! Keys for the text input besides those that edit it.

use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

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

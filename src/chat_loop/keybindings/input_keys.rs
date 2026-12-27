//! Keys for the text input besides those that edit it.

use ratatui::crossterm::event::{KeyCode, KeyEvent};

/// Whether a key belongs to the input even while the transcript has focus. Arrow
/// and paging keys act on the focused pane instead.
pub fn key_focuses_input(key: &KeyEvent) -> bool {
    matches!(
        key.code,
        KeyCode::Char(_) | KeyCode::Backspace | KeyCode::Delete
    )
}

//! Editing commands for the text input.
//!
//! Every mode that accepts text maps keys to [`InputEdit`] and applies it here,
//! so editing behaves the same while composing, editing a message, or answering
//! a prompt. The editing itself is up to [`crate::ui::text_editor`].

use super::ui_state::UiState;
use crate::ui::input_edit::InputEdit;
use crate::ui::text_editor::Viewport;

impl UiState {
    pub fn apply_input_edit(&mut self, edit: InputEdit, chat_width: u16) {
        let area_width = self.input_width(chat_width);
        let height = usize::from(self.calculate_input_area_height(area_width));
        let viewport = Viewport {
            width: Self::input_text_width(area_width),
            // One line stays in view.
            page: height.saturating_sub(1).max(1),
        };
        self.edit_input(|input| input.apply(edit, viewport));
    }
}

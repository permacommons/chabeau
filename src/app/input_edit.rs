//! Editing commands for the text input.
//!
//! Every mode that accepts text maps keys to [`InputEdit`] and applies it here,
//! so editing behaves the same while composing, editing a message, or answering
//! a prompt. The editing itself is up to [`crate::ui::text_editor`].
//!
//! Commands for the selection also apply to the text field of an open form.

use super::ui_state::UiState;
use super::App;
use crate::ui::input_edit::InputEdit;
use crate::ui::text_editor::{TextEditor, Viewport};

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

impl App {
    /// The text that editing commands apply to, if there is one.
    pub fn edited_text(&self) -> Option<&TextEditor> {
        match self.forms.current() {
            Some(form) => form.edited_text(),
            None => self.ui.accepts_text().then(|| self.ui.input()),
        }
    }

    /// Whether this text must not be copied or shown elsewhere, such as a password.
    pub fn hides_text(&self) -> bool {
        self.forms.current().is_some_and(|form| form.hides_text())
    }

    pub fn select_all(&mut self) {
        match self.forms.current_mut() {
            Some(form) => form.select_all(),
            None => {
                self.ui.focus_input();
                self.ui.edit_input(TextEditor::select_all);
            }
        }
    }

    /// Takes the selected text for pasting later and returns it. Copying drops the
    /// selection, and cutting also deletes the text.
    pub fn take_selection(&mut self, cut: bool) -> Option<String> {
        let text = match self.forms.current_mut() {
            Some(form) => form.take_selection(cut),
            None => self.ui.edit_input(|input| input.take_selection(cut)),
        }?;
        self.ui.own_clipboard = text.clone();
        Some(text)
    }

    /// Inserts the text last copied or cut within Chabeau. Returns whether there was any,
    /// and a place for it.
    pub fn paste_own_clipboard(&mut self) -> bool {
        if self.ui.own_clipboard.is_empty() || self.edited_text().is_none() {
            return false;
        }
        let text = self.ui.own_clipboard.clone();
        if self.forms.is_open() {
            self.forms.paste(&text);
        } else {
            self.ui.insert_input_text(&text);
        }
        true
    }
}

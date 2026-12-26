//! Attachments in the text input.
//!
//! An attachment is shown as a placeholder such as `[Image #1]`. The cursor can't
//! enter a placeholder, so it can be moved past, selected or deleted, but not
//! edited. Attachments stay available after their placeholder is deleted, so that
//! undo and paste can bring it back. The text decides which ones are sent.

use super::ui_state::{UiMode, UiState};
use super::App;
use crate::core::input_support::ModelTarget;
use crate::core::message::Message;
use crate::core::user_attachments::{placeholder_ranges, used_in, LoadedFile, UserAttachment};
use ratatui_textarea::TextArea;
use std::ops::Range;
use std::time::Instant;

impl UiState {
    /// Whether the input holds a user message, which files can be attached to.
    pub fn accepts_attachments(&self) -> bool {
        if self.is_editing_assistant_message() {
            return false;
        }
        match self.mode {
            UiMode::Typing => true,
            UiMode::InPlaceEdit { index } => self.messages.get(index).is_some_and(Message::is_user),
            _ => false,
        }
    }

    /// Adds a file to the input at the cursor and returns its placeholder.
    pub fn attach(&mut self, file: LoadedFile) -> String {
        let attachment = {
            let sent = self.messages.iter().flat_map(message_labels);
            let unsent = self.attachments.iter().map(UserAttachment::label);
            file.into_attachment(sent.chain(unsent))
        };
        let label = attachment.label().to_string();
        self.attachments.push(attachment);

        self.focus_input();
        let selection = self.input_selection_bytes();
        let start = selection.map_or_else(
            || byte_offset(self.get_input_text(), self.get_input_cursor_position()),
            |range| range.start,
        );
        let before = self.get_input_text()[..start].chars().next_back();
        let space = before.map_or("", |c| if c.is_whitespace() { "" } else { " " });
        self.insert_input_text(&format!("{space}{label} "));
        label
    }

    /// Reports attached files until one of them is removed from the input.
    pub fn set_attached_status(&mut self, status: String, labels: Vec<String>) {
        self.status = Some(status.clone());
        self.status_set_at = Some(Instant::now());
        self.attached_status = Some((status, labels));
    }

    pub(super) fn clear_outdated_attached_status(&mut self) {
        let outdated = self
            .attached_status
            .as_ref()
            .is_some_and(|(_, labels)| labels.iter().any(|label| !self.input_contains(label)));
        if !outdated {
            return;
        }
        // Another status may have replaced it.
        if let Some((status, _)) = self.attached_status.take() {
            if self.status.as_ref() == Some(&status) {
                self.status = None;
                self.status_set_at = None;
            }
        }
    }

    fn input_contains(&self, label: &str) -> bool {
        self.get_input_text().contains(label)
    }

    /// Gives unsent attachments new placeholders if the conversation, which was just
    /// replaced, already uses theirs.
    pub fn renumber_attachments(&mut self) {
        for index in 0..self.attachments.len() {
            let old = self.attachments[index].label().to_string();
            let sent = || self.messages.iter().flat_map(message_labels);
            if !sent().any(|label| label == old) {
                continue;
            }
            let unsent = self.attachments.iter().map(UserAttachment::label);
            let renamed = self.attachments[index]
                .clone()
                .relabel(sent().chain(unsent));
            let input = self.get_input_text().replace(&old, renamed.label());
            self.attachments[index] = renamed;
            if input != self.get_input_text() {
                self.set_input_text(input);
            }
        }
    }

    /// Makes the attachments of a message available for editing it.
    pub fn restore_attachments(&mut self, message: &Message) {
        for attachment in message.attachments() {
            let known = self.attachments.iter_mut();
            match known
                .into_iter()
                .find(|known| known.label() == attachment.label())
            {
                Some(known) => *known = attachment,
                None => self.attachments.push(attachment),
            }
        }
    }

    /// Takes the attachments whose placeholders are in a text that is sent.
    pub fn take_attachments(&mut self, text: &str) -> Vec<UserAttachment> {
        let used = used_in(text, &self.attachments);
        self.attachments
            .retain(|attachment| !text.contains(attachment.label()));
        used
    }

    /// Length in bytes of the placeholders that a text starts with, including the
    /// space after them.
    pub fn leading_placeholders(&self, text: &str) -> usize {
        let mut end = 0;
        for range in self.placeholders_in(text) {
            if !text[end..range.start].trim().is_empty() {
                break;
            }
            end = range.end;
        }
        if end == 0 {
            return 0;
        }
        text.len() - text[end..].trim_start().len()
    }

    fn placeholders_in(&self, text: &str) -> Vec<Range<usize>> {
        placeholder_ranges(text, self.attachments.iter().map(UserAttachment::label))
    }

    /// Byte ranges of the placeholders in the input.
    pub fn input_placeholder_bytes(&self) -> Vec<Range<usize>> {
        self.placeholders_in(self.get_input_text())
    }

    /// Cursor positions around each placeholder in the input.
    fn input_placeholders(&self) -> Vec<Range<usize>> {
        let text = self.get_input_text();
        let position = |byte: usize| text[..byte].chars().count();
        self.input_placeholder_bytes()
            .into_iter()
            .map(|range| position(range.start)..position(range.end))
            .collect()
    }

    /// The other side of a placeholder next to the cursor.
    pub(super) fn position_past_placeholder(&self, cursor: usize, forward: bool) -> Option<usize> {
        self.input_placeholders().into_iter().find_map(|range| {
            if forward {
                (range.start == cursor).then_some(range.end)
            } else {
                (range.end == cursor).then_some(range.start)
            }
        })
    }

    /// Moves a target out of a placeholder, onward from where the cursor was.
    pub(super) fn position_outside_placeholder(&self, target: usize, previous: usize) -> usize {
        self.input_placeholders()
            .into_iter()
            .find(|range| range.start < target && target < range.end)
            .map_or(target, |range| {
                if target > previous {
                    range.end
                } else {
                    range.start
                }
            })
    }

    /// Deletes a word, and all of a placeholder that it is part of.
    pub(super) fn delete_input_word(&mut self, forward: bool) {
        let delete = move |textarea: &mut TextArea<'static>| {
            if forward {
                textarea.delete_next_word();
            } else {
                textarea.delete_word();
            }
        };
        let placeholders = self.input_placeholders();
        if placeholders.is_empty() || self.input_selection().is_some() {
            self.apply_textarea_edit(delete);
            return;
        }

        let cursor = self.get_input_cursor_position();
        let deleted =
            self.get_input_text().chars().count() - self.input_after(delete).chars().count();
        let target = if forward {
            cursor + deleted
        } else {
            cursor - deleted
        };
        let target = self.position_outside_placeholder(target, cursor);
        self.clear_input_selection();
        self.start_input_selection();
        self.set_cursor_position(target);
        self.delete_input_selection();
    }
}

impl App {
    /// The current model, for finding out which attachments it accepts.
    pub(crate) fn attachment_target(&self) -> ModelTarget {
        ModelTarget {
            client: self.session.client.clone(),
            base_url: self.session.base_url.clone(),
            api_key: self.session.api_key.clone(),
            auth_mode: self.session.provider_protocol.auth_mode.clone(),
            adapter: self.session.provider_protocol.adapter,
            model: self.session.model.clone(),
        }
    }

    /// Attachments in the input other than text files, which every model accepts.
    pub(crate) fn drafted_attachments(&self) -> Vec<UserAttachment> {
        if self.ui.attachments.is_empty()
            || self.session.model.is_empty()
            || !self.ui.accepts_attachments()
        {
            return Vec::new();
        }
        let mut drafted = used_in(self.ui.get_input_text(), &self.ui.attachments);
        drafted.retain(|attachment| !matches!(attachment, UserAttachment::Text(_)));
        drafted
    }

    /// Finds out in the background whether the model accepts what is attached.
    pub(crate) fn check_drafted_attachments(&self) {
        if !self.session.is_image_mode() && !self.drafted_attachments().is_empty() {
            self.attachment_target().look_up_for_draft();
        }
    }

    /// Attachments in the input that would not be sent, with the reason.
    pub(crate) fn rejected_attachments(&self) -> Vec<(String, String)> {
        let drafted = self.drafted_attachments();
        if drafted.is_empty() {
            return Vec::new();
        }
        if !self.session.is_image_mode() {
            return self.attachment_target().known_rejections(&drafted);
        }
        drafted
            .iter()
            .filter(|attachment| matches!(attachment, UserAttachment::Media(_)))
            .map(|attachment| {
                let reason = "image models only accept images".to_string();
                (attachment.label().to_string(), reason)
            })
            .collect()
    }
}

fn message_labels(message: &Message) -> impl Iterator<Item = &str> {
    let images = message
        .images
        .iter()
        .filter_map(|image| image.label.as_deref());
    images
        .chain(message.files.iter().map(|file| file.label.as_str()))
        .chain(message.media.iter().map(|file| file.label.as_str()))
}

fn byte_offset(text: &str, position: usize) -> usize {
    text.char_indices()
        .nth(position)
        .map_or(text.len(), |(offset, _)| offset)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::input_edit::{CursorMotion, InputEdit};
    use crate::core::message::TranscriptRole;
    use crate::ui::theme::Theme;
    use crate::utils::test_utils::test_png_attachment;

    const WIDTH: u16 = 80;

    fn image() -> LoadedFile {
        LoadedFile::Image(test_png_attachment(4, 4))
    }

    fn file() -> LoadedFile {
        LoadedFile::Text {
            name: "notes.txt".into(),
            text: "notes".into(),
        }
    }

    fn ui() -> UiState {
        UiState::new_basic(Theme::dark_default(), true, true, None)
    }

    fn step(motion: CursorMotion) -> InputEdit {
        InputEdit::Move {
            motion,
            select: false,
        }
    }

    /// `see [Image #1] now`, with the cursor after the placeholder.
    fn ui_with_image() -> UiState {
        let mut ui = ui();
        ui.set_input_text("see now".into());
        ui.set_cursor_position(3);
        assert_eq!(ui.attach(image()), "[Image #1]");
        assert_eq!(ui.get_input_text(), "see [Image #1]  now");
        ui.set_cursor_position(14);
        ui
    }

    #[test]
    fn cursor_steps_over_placeholders() {
        for (from, motion, to) in [
            (14, CursorMotion::Left, 4),
            (4, CursorMotion::Right, 14),
            (14, CursorMotion::WordLeft, 4),
            (4, CursorMotion::WordRight, 14),
        ] {
            let mut ui = ui_with_image();
            ui.set_cursor_position(from);
            ui.apply_input_edit(step(motion), WIDTH);
            assert_eq!(ui.get_input_cursor_position(), to, "{motion:?}");
        }
    }

    #[test]
    fn vertical_and_line_moves_never_end_inside() {
        // Narrow enough to split the placeholder over two lines.
        for width in [15, WIDTH] {
            for motion in [
                CursorMotion::Up,
                CursorMotion::Down,
                CursorMotion::LineStart,
                CursorMotion::LineEnd,
                CursorMotion::PageDown,
                CursorMotion::ParagraphUp,
                CursorMotion::ParagraphDown,
            ] {
                let mut ui = ui();
                ui.set_input_text("0123456789\n0 ".into());
                ui.attach(image());
                ui.insert_input_text("\n0123456789");
                let inside = ui.input_placeholders()[0].clone();
                let end = ui.get_input_text().chars().count();
                for start in (0..=end).filter(|p| *p <= inside.start || *p >= inside.end) {
                    ui.set_cursor_position(start);
                    ui.apply_input_edit(step(motion), width);
                    let position = ui.get_input_cursor_position();
                    assert!(
                        position <= inside.start || position >= inside.end,
                        "{motion:?} from {start} to {position} at width {width}"
                    );
                }
            }
        }
    }

    #[test]
    fn down_gets_past_a_wrapped_placeholder() {
        let mut ui = ui();
        ui.set_input_text("0 ".into());
        ui.attach(image());
        ui.insert_input_text("tail and more text");
        ui.set_cursor_position(0);
        for _ in 0..10 {
            ui.apply_input_edit(step(CursorMotion::Down), 12);
        }
        assert!(ui.get_input_cursor_position() > 12);
    }

    #[test]
    fn any_deletion_takes_the_whole_placeholder() {
        for (from, edit, expected) in [
            (14, InputEdit::DeleteBack, "see   now"),
            (4, InputEdit::DeleteForward, "see   now"),
            (14, InputEdit::DeleteWordBack, "see   now"),
            (15, InputEdit::DeleteWordBack, "see  now"),
            (4, InputEdit::DeleteWordForward, "see   now"),
            (14, InputEdit::DeleteToLineStart, "  now"),
        ] {
            let mut ui = ui_with_image();
            ui.set_cursor_position(from);
            ui.apply_input_edit(edit, WIDTH);
            assert_eq!(ui.get_input_text(), expected, "{edit:?} from {from}");
            assert!(ui.take_attachments(expected).is_empty());

            ui.apply_input_edit(InputEdit::Undo, WIDTH);
            assert_eq!(ui.get_input_text(), "see [Image #1]  now", "{edit:?}");
            assert_eq!(ui.input_placeholders(), vec![4..14]);
        }
    }

    #[test]
    fn words_next_to_placeholders_are_deleted_as_usual() {
        let mut ui = ui_with_image();
        ui.set_cursor_position(3);
        ui.apply_input_edit(InputEdit::DeleteWordBack, WIDTH);
        assert_eq!(ui.get_input_text(), " [Image #1]  now");
    }

    #[test]
    fn numbers_continue_from_the_conversation() {
        let mut ui = ui();
        ui.attach(image());
        ui.attach(file());
        assert_eq!(ui.get_input_text(), "[Image #1] [File #1: notes.txt] ");
        let text = ui.get_input_text().to_string();
        let attachments = ui.take_attachments(&text);
        assert_eq!(attachments.len(), 2);
        assert!(ui.input_placeholder_bytes().is_empty());

        let message = Message::new(TranscriptRole::User, text).with_attachments(attachments);
        ui.messages.push_back(message.clone());
        ui.clear_input();
        assert_eq!(ui.attach(image()), "[Image #2]");
        assert_eq!(ui.attach(file()), "[File #2: notes.txt]");

        ui.restore_attachments(&message);
        ui.set_input_text(message.content.clone());
        assert_eq!(ui.input_placeholders().len(), 2);
    }

    #[test]
    fn prepared_attachments_are_renumbered_for_a_loaded_conversation() {
        let mut other = ui();
        other.attach(image());
        other.attach(file());
        let text = other.get_input_text().to_string();
        let attachments = other.take_attachments(&text);

        let mut ui = ui();
        ui.attach(file());
        ui.attach(image());
        ui.attach(image());
        ui.insert_input_text("compare");
        ui.messages
            .push_back(Message::new(TranscriptRole::User, text).with_attachments(attachments));
        ui.renumber_attachments();
        let input = ui.get_input_text().to_string();
        assert_eq!(input, "[File #2: notes.txt] [Image #3] [Image #2] compare");
        assert_eq!(ui.take_attachments(&input).len(), 3);
    }

    #[test]
    fn leading_placeholders_are_measured_with_their_space() {
        let mut ui = ui();
        ui.attach(image());
        ui.attach(image());
        for (text, expected) in [
            ("[Image #1] [Image #2] /attach a", "/attach a"),
            ("[Image #1] and [Image #2]", "and [Image #2]"),
            ("/attach [Image #1]", "/attach [Image #1]"),
            ("[Image #9] x", "[Image #9] x"),
        ] {
            assert_eq!(&text[ui.leading_placeholders(text)..], expected);
        }
    }
}

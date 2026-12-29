//! Attachments in the text input.
//!
//! An attachment is shown as a placeholder such as `[Image #1]`. The text editor
//! treats it as one character: it can be moved past, selected or deleted, but not
//! edited. Attachments stay available after their placeholder is deleted, so that
//! undo and paste can bring it back. The text decides which ones are sent.

use super::ui_state::{UiMode, UiState};
use super::App;
use crate::core::message::Message;
use crate::core::model_info::ModelTarget;
use crate::core::user_attachments::{placeholder_ranges, used_in, LoadedFile, UserAttachment};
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
        self.update_input_placeholders();

        self.focus_input();
        let input = self.input();
        let start = input
            .selection()
            .map_or(input.cursor(), |range| range.start);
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

    /// Tells the input which texts are placeholders.
    pub(super) fn update_input_placeholders(&mut self) {
        let labels = self.attachments.iter().map(UserAttachment::label);
        let labels = labels.map(str::to_string).collect();
        self.edit_input(|input| input.set_placeholders(labels));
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
        self.update_input_placeholders();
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
        self.update_input_placeholders();
    }

    /// Takes the attachments whose placeholders are in a text that is sent.
    pub fn take_attachments(&mut self, text: &str) -> Vec<UserAttachment> {
        let used = used_in(text, &self.attachments);
        self.attachments
            .retain(|attachment| !text.contains(attachment.label()));
        self.update_input_placeholders();
        used
    }

    /// Length in bytes of the placeholders that a text starts with, including the
    /// space after them.
    pub fn leading_placeholders(&self, text: &str) -> usize {
        let mut end = 0;
        let labels = self.attachments.iter().map(UserAttachment::label);
        for range in placeholder_ranges(text, labels) {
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
}

impl App {
    /// The current model, for finding out more about it.
    pub(crate) fn model_target(&self) -> ModelTarget {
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
            self.model_target().look_up_in_background();
        }
    }

    /// Attachments in the input that would not be sent, with the reason.
    pub(crate) fn rejected_attachments(&self) -> Vec<(String, String)> {
        let drafted = self.drafted_attachments();
        if drafted.is_empty() {
            return Vec::new();
        }
        if !self.session.is_image_mode() {
            return self.model_target().known_rejections(&drafted);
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::message::TranscriptRole;
    use crate::ui::input_edit::{CursorMotion, InputEdit};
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
        ui.edit_input(|input| input.set_cursor(3));
        assert_eq!(ui.attach(image()), "[Image #1]");
        assert_eq!(ui.get_input_text(), "see [Image #1]  now");
        ui.edit_input(|input| input.set_cursor(14));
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
            ui.edit_input(|input| input.set_cursor(from));
            ui.apply_input_edit(step(motion), WIDTH);
            assert_eq!(ui.input().cursor(), to, "{motion:?}");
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
                let inside = ui.input().placeholder_ranges()[0].clone();
                let end = ui.get_input_text().len();
                for start in (0..=end).filter(|p| *p <= inside.start || *p >= inside.end) {
                    ui.edit_input(|input| input.set_cursor(start));
                    ui.apply_input_edit(step(motion), width);
                    let position = ui.input().cursor();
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
        ui.edit_input(|input| input.set_cursor(0));
        for _ in 0..10 {
            ui.apply_input_edit(step(CursorMotion::Down), 12);
        }
        assert!(ui.input().cursor() > 12);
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
            ui.edit_input(|input| input.set_cursor(from));
            ui.apply_input_edit(edit, WIDTH);
            assert_eq!(ui.get_input_text(), expected, "{edit:?} from {from}");
            assert!(ui.take_attachments(expected).is_empty());

            ui.apply_input_edit(InputEdit::Undo, WIDTH);
            assert_eq!(ui.get_input_text(), "see [Image #1]  now", "{edit:?}");
            assert_eq!(ui.input().placeholder_ranges(), vec![4..14]);
        }
    }

    #[test]
    fn words_next_to_placeholders_are_deleted_as_usual() {
        let mut ui = ui_with_image();
        ui.edit_input(|input| input.set_cursor(3));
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
        assert!(ui.input().placeholder_ranges().is_empty());

        let message = Message::new(TranscriptRole::User, text).with_attachments(attachments);
        ui.messages.push_back(message.clone());
        ui.clear_input();
        assert_eq!(ui.attach(image()), "[Image #2]");
        assert_eq!(ui.attach(file()), "[File #2: notes.txt]");

        ui.restore_attachments(&message);
        ui.set_input_text(message.content.clone());
        assert_eq!(ui.input().placeholder_ranges().len(), 2);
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

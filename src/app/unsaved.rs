//! Tracks whether quitting would lose changes to the conversation.

use std::hash::{DefaultHasher, Hash, Hasher};

use super::App;

/// The conversation as it was last saved or loaded.
#[derive(Debug, Clone)]
pub struct SavedConversation {
    pub name: String,
    pub fingerprint: u64,
}

impl App {
    /// Whether there is a conversation that differs from its saved session. A
    /// transcript without user messages, such as a character's greeting, does
    /// not count as one.
    pub fn has_unsaved_conversation(&self) -> bool {
        self.ui.messages.iter().any(|message| message.is_user())
            && self
                .session
                .saved_conversation
                .as_ref()
                .is_none_or(|saved| saved.fingerprint != self.conversation_fingerprint())
    }

    /// Identifies the state that a saved session is meant to preserve. Chabeau's
    /// own messages, such as `/help` output, are left out. Tool entries and images
    /// never change once they are in the transcript, so their text and number are
    /// enough.
    pub fn conversation_fingerprint(&self) -> u64 {
        let mut hasher = DefaultHasher::new();
        for message in self.ui.messages.iter().filter(|m| !m.role.is_app()) {
            message.checkpoint.hash(&mut hasher);
            message.role.hash(&mut hasher);
            message.content.hash(&mut hasher);
            message.images.len().hash(&mut hasher);
        }
        self.session.provider_name.hash(&mut hasher);
        self.session.model.hash(&mut hasher);
        self.session
            .get_character()
            .map(|character| &character.data.name)
            .hash(&mut hasher);
        self.persona_manager
            .get_active_persona()
            .map(|persona| &persona.id)
            .hash(&mut hasher);
        self.preset_manager
            .get_active_preset()
            .map(|preset| &preset.id)
            .hash(&mut hasher);
        hasher.finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::message::{Message, TranscriptRole};
    use crate::utils::test_utils::create_test_app;

    fn push(app: &mut App, role: TranscriptRole, text: &str) {
        app.ui
            .messages
            .push_back(Message::new(role, text.to_string()));
    }

    #[test]
    fn only_conversations_with_user_messages_can_be_unsaved() {
        let mut app = create_test_app();
        assert!(!app.has_unsaved_conversation());
        push(&mut app, TranscriptRole::Assistant, "Greetings!");
        push(&mut app, TranscriptRole::AppInfo, "Help");
        assert!(!app.has_unsaved_conversation());
        push(&mut app, TranscriptRole::User, "Hi");
        assert!(app.has_unsaved_conversation());
    }

    #[test]
    fn changes_after_saving_are_unsaved_except_app_messages() {
        let mut app = create_test_app();
        push(&mut app, TranscriptRole::User, "Hi");
        app.session.saved_conversation = Some(SavedConversation {
            name: "Chat".into(),
            fingerprint: app.conversation_fingerprint(),
        });
        assert!(!app.has_unsaved_conversation());

        push(&mut app, TranscriptRole::AppInfo, "Help");
        assert!(!app.has_unsaved_conversation());

        app.ui.messages[0].content = "Edited".into();
        assert!(app.has_unsaved_conversation());
    }

    #[test]
    fn clearing_the_transcript_starts_a_separate_session() {
        let mut app = create_test_app();
        app.session.session_id = "saved".into();
        app.session.saved_conversation = Some(SavedConversation {
            name: "Chat".into(),
            fingerprint: 0,
        });

        app.conversation().clear_transcript();

        assert_ne!(app.session.session_id, "saved");
        assert!(app.session.saved_conversation.is_none());
    }
}

//! Saved-session picker.

use super::{
    build_inspect_text, sanitize_picker_metadata, ActivePicker, PickerController, PickerData,
    PickerMode, SavedSessionPickerState,
};
use crate::core::session_store::{ExcerptMessage, SessionSummary};
use crate::ui::picker::{PickerItem, PickerState};
use chrono::{Local, SecondsFormat};

impl SessionSummary {
    /// When the session was last saved, in local time.
    pub(crate) fn modified_label(&self) -> String {
        self.modified_at
            .with_timezone(&Local)
            .format("%Y-%m-%d %H:%M")
            .to_string()
    }

    pub(crate) fn model_label(&self) -> String {
        [&self.provider, &self.model]
            .into_iter()
            .filter(|part| !part.is_empty())
            .cloned()
            .collect::<Vec<_>>()
            .join(" · ")
    }

    pub(crate) fn message_count_label(&self) -> String {
        match self.message_count {
            1 => "1 message".to_string(),
            count => format!("{count} messages"),
        }
    }

    /// The character, persona and preset in use, or an empty string.
    pub(crate) fn roleplay_label(&self) -> String {
        [
            ("Character", &self.character),
            ("Persona", &self.persona),
            ("Preset", &self.preset),
        ]
        .into_iter()
        .filter_map(|(kind, name)| Some(format!("{kind}: {}", name.as_ref()?)))
        .collect::<Vec<_>>()
        .join(" · ")
    }

    pub(crate) fn speaker(&self, message: &ExcerptMessage) -> &str {
        if message.role.is_user() {
            "You"
        } else {
            self.character.as_deref().unwrap_or("Assistant")
        }
    }

    fn inspect_text(&self) -> String {
        let mut lines = vec![
            format!("Session ID: {}", self.id),
            format!("Last modified: {}", self.modified_label()),
            format!("Model: {}", self.model_label()),
            format!("Length: {}", self.message_count_label()),
        ];
        let roleplay = self.roleplay_label();
        if !roleplay.is_empty() {
            lines.push(roleplay);
        }
        let excerpt = &self.excerpt;
        for (heading, messages) in [
            ("Started with", excerpt.opening.as_slice()),
            ("Latest messages", excerpt.latest.as_slice()),
        ] {
            if messages.is_empty() {
                continue;
            }
            lines.push(String::new());
            lines.push(format!("── {heading} ──"));
            for message in messages {
                lines.push(String::new());
                lines.push(format!("{}: {}", self.speaker(message), message.text));
            }
        }
        build_inspect_text(lines)
    }

    fn picker_item(&self) -> PickerItem {
        let filter_text = [
            self.model_label(),
            self.roleplay_label(),
            self.modified_label(),
        ]
        .join(" · ");
        PickerItem {
            id: self.id.clone(),
            label: sanitize_picker_metadata(&self.name),
            metadata: Some(sanitize_picker_metadata(&filter_text)),
            inspect_metadata: Some(self.inspect_text()),
            // A fixed number of digits, so that text order is time order.
            sort_key: Some(self.modified_at.to_rfc3339_opts(SecondsFormat::Nanos, true)),
        }
    }
}

impl SavedSessionPickerState {
    pub(crate) fn new(sessions: Vec<SessionSummary>) -> Self {
        Self {
            pending_delete: None,
            search_filter: String::new(),
            all_items: sessions.iter().map(SessionSummary::picker_item).collect(),
            sessions: sessions
                .into_iter()
                .map(|session| (session.id.clone(), session))
                .collect(),
        }
    }
}

impl PickerController {
    /// Start a picker for saved chat sessions.
    pub fn open_saved_session_picker(&mut self, sessions: Vec<SessionSummary>) {
        let state = SavedSessionPickerState::new(sessions);
        let active_picker = ActivePicker {
            state: PickerState::new("Load Session", state.all_items.clone(), 0),
            data: PickerData::SavedSession(state),
        };
        self.start_active_picker(active_picker, None);
    }

    /// Drop a session from the picker, keeping the filter and a nearby selection.
    pub fn remove_saved_session(&mut self, id: &str) {
        let Some(picker) = self.active_mut() else {
            return;
        };
        let Some(state) = picker.saved_session_state_mut() else {
            return;
        };
        state.all_items.retain(|item| item.id != id);
        let last_remaining = picker.state.items.len().saturating_sub(2);
        picker.state.selected = picker.state.selected.min(last_remaining);
        self.filter_saved_sessions();
    }

    pub fn filter_saved_sessions(&mut self) {
        self.filter_session_items(PickerMode::SavedSession, &[]);
    }
}

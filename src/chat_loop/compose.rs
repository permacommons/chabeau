//! Commands run by Ctrl+X and a letter. Each letter does the same thing whatever has
//! the focus.

use std::time::Duration;

use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use super::keybindings::KeyContext;
use crate::app::ui_state::EditSelectTarget;
use crate::app::{App, AppActionContext, CommandAction, ComposeAction, InputAction};
use crate::core::export::{conversation_text, is_exported};

/// The panel stays away from those who know the letter they want.
const PANEL_DELAY: Duration = Duration::from_millis(300);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ComposeCommand {
    Copy,
    Cut,
    Paste,
    SelectAll,
    CopyReply,
    CopyTranscript,
    CopyThinking,
    SelectMessage(EditSelectTarget),
}

pub struct ComposeGroup {
    pub name: &'static str,
    pub commands: &'static [(char, &'static str, ComposeCommand)],
}

/// The commands in the order that the panel shows them.
pub const COMPOSE_GROUPS: [ComposeGroup; 3] = [
    ComposeGroup {
        name: "Input",
        commands: &[
            ('c', "Copy", ComposeCommand::Copy),
            ('x', "Cut", ComposeCommand::Cut),
            ('v', "Paste", ComposeCommand::Paste),
            ('a', "Select all", ComposeCommand::SelectAll),
        ],
    },
    ComposeGroup {
        name: "Copy",
        commands: &[
            ('l', "Last reply", ComposeCommand::CopyReply),
            ('t', "Transcript", ComposeCommand::CopyTranscript),
            ('k', "Thinking", ComposeCommand::CopyThinking),
        ],
    },
    ComposeGroup {
        name: "Select",
        commands: &[
            (
                'p',
                "Your messages",
                ComposeCommand::SelectMessage(EditSelectTarget::User),
            ),
            (
                'r',
                "Replies",
                ComposeCommand::SelectMessage(EditSelectTarget::Assistant),
            ),
            (
                'm',
                "Any message",
                ComposeCommand::SelectMessage(EditSelectTarget::Any),
            ),
        ],
    },
];

impl ComposeCommand {
    /// Maps the key after Ctrl+X. Ctrl may still be held from the first key.
    pub fn for_key(key: &KeyEvent) -> Option<Self> {
        let KeyCode::Char(pressed) = key.code else {
            return None;
        };
        if key.modifiers.contains(KeyModifiers::ALT) {
            return None;
        }
        COMPOSE_GROUPS
            .iter()
            .flat_map(|group| group.commands)
            .find(|(letter, ..)| letter.eq_ignore_ascii_case(&pressed))
            .map(|(.., command)| *command)
    }

    /// Why the command can't be used right now.
    pub fn unavailable(self, app: &App) -> Option<&'static str> {
        let ui = &app.ui;
        let is_form_open = app.forms.is_open();
        let text = app.edited_text();
        let (is_available, reason) = match self {
            Self::Copy | Self::Cut | Self::Paste | Self::SelectAll
                if text.is_none() && !is_form_open =>
            {
                (false, "Finish or cancel the selection first")
            }
            Self::Copy | Self::Cut if app.hides_text() => (false, "Hidden text can't be copied"),
            Self::Copy | Self::Cut => (
                text.is_some_and(|text| text.selection().is_some()),
                "Nothing selected",
            ),
            Self::Paste => (text.is_some(), "Can't paste here"),
            Self::SelectAll => (
                text.is_some_and(|text| !text.text().is_empty()),
                if is_form_open {
                    "No text to select"
                } else {
                    "Input is empty"
                },
            ),
            Self::CopyReply => (ui.latest_reply().is_some(), "No reply to copy"),
            Self::CopyTranscript => (ui.messages.iter().any(is_exported), "Nothing to copy"),
            Self::CopyThinking => (!ui.thinking.text().is_empty(), "No thinking to copy"),
            Self::SelectMessage(_)
                if is_form_open
                    || ui.in_place_edit_index().is_some()
                    || ui.file_prompt().is_some() =>
            {
                (false, "Finish or cancel this first")
            }
            Self::SelectMessage(target) => (
                ui.last_selectable_message(target).is_some(),
                match target {
                    EditSelectTarget::User => "No user messages",
                    EditSelectTarget::Assistant => "No assistant messages",
                    EditSelectTarget::Any => "No messages",
                },
            ),
        };
        (!is_available).then_some(reason)
    }

    /// Runs the command, or says why it can't be used. Returns what is left to do.
    pub fn run(self, app: &mut App, ctx: AppActionContext) -> Option<InputAction> {
        if let Some(reason) = self.unavailable(app) {
            app.conversation().set_status(reason);
            return None;
        }
        let copy = |text: Option<String>, copied: &str, failed: &str| {
            let action = CommandAction::CopyText {
                text: text?,
                copied: copied.to_string(),
                failed: failed.to_string(),
            };
            Some(action.into())
        };
        match self {
            Self::Copy => copy(
                app.take_selection(false),
                "Copied selection",
                "Copied selection, but only within Chabeau",
            ),
            Self::Cut => copy(
                app.take_selection(true),
                "Cut selection",
                "Cut selection, but only within Chabeau",
            ),
            Self::Paste => Some(ComposeAction::PasteClipboard { image_only: false }.into()),
            Self::SelectAll => {
                app.select_all();
                None
            }
            Self::CopyReply => {
                let reply = app.ui.latest_reply().map(|reply| reply.content.clone());
                copy(reply, "Copied reply", "Can't copy")
            }
            Self::CopyTranscript => {
                let name = app.persona_manager.get_display_name();
                let text = conversation_text(&app.ui.messages, &name);
                copy(text, "Copied transcript", "Can't copy")
            }
            Self::CopyThinking => {
                let text = app.ui.thinking.text().to_string();
                copy(Some(text), "Copied thinking", "Can't copy")
            }
            Self::SelectMessage(target) => {
                step_through_messages(app, target, Direction::Back, ctx);
                None
            }
        }
    }
}

/// Whether Ctrl+X can be used. It works in forms, but not in lists or for a tool prompt.
pub fn can_compose(app: &App) -> bool {
    app.forms.is_open() || is_chat_on_top(app)
}

/// Whether nothing but the chat takes keys.
pub fn is_chat_on_top(app: &App) -> bool {
    let picker_open = app.active_picker().is_some();
    let context = KeyContext::from_ui_mode(&app.ui.mode, picker_open);
    !app.forms.is_open()
        && app.inspect_state().is_none()
        && !matches!(context, KeyContext::Picker | KeyContext::ToolPrompt)
}

pub fn is_composing(app: &App) -> bool {
    app.ui.compose_started.is_some() && can_compose(app)
}

pub fn shows_compose_panel(app: &App) -> bool {
    let started = app.ui.compose_started;
    started.is_some_and(|started| started.elapsed() >= PANEL_DELAY) && can_compose(app)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Direction {
    Back,
    Forward,
}

/// Selects the latest message of a kind, or goes on from the selected one if it was
/// selected as that kind. `Any` always goes on from the selected message.
pub fn step_through_messages(
    app: &mut App,
    target: EditSelectTarget,
    direction: Direction,
    ctx: AppActionContext,
) {
    if let Some(reason) = ComposeCommand::SelectMessage(target).unavailable(app) {
        app.conversation().set_status(reason);
        return;
    }
    let ui = &app.ui;
    let goes_on = target == EditSelectTarget::Any || ui.edit_select_target() == Some(target);
    let index = match ui.selected_edit_message_index().filter(|_| goes_on) {
        None => ui.last_selectable_message(target),
        Some(from) if direction == Direction::Back => ui.previous_selectable_message(target, from),
        Some(from) => ui.next_selectable_message(target, from),
    };
    if let Some(index) = index {
        app.ui.select_message(target, index);
        app.conversation()
            .scroll_index_into_view(index, ctx.term_width, ctx.term_height);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_letter_is_used_once() {
        let mut letters: Vec<char> = COMPOSE_GROUPS
            .iter()
            .flat_map(|group| group.commands)
            .map(|(letter, ..)| *letter)
            .collect();
        let count = letters.len();
        letters.sort_unstable();
        letters.dedup();
        assert_eq!(letters.len(), count);
    }
}

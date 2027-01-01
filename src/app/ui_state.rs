//! UI state reducer and mode machine for the chat TUI.
//!
//! # Ownership boundary
//! This module owns mutable presentation state for the active terminal session:
//! transcript buffers, input text/cursor, focus, scrolling offsets, status line
//! metadata, and mode-specific prompt payloads.
//! It delegates business orchestration to higher-level reducers in
//! `app::actions` and domain logic in `conversation`, which call into this
//! module to apply concrete state transitions.
//!
//! # Main structures and invariants
//! - [`UiState`] is the canonical state container for rendering.
//! - [`UiMode`] tracks mutually exclusive interaction modes; only one mode is
//!   active at a time.
//! - [`UiFocus`] tracks which pane receives keyboard input.
//! - Streaming flags (`is_streaming`, `activity_indicator`) are synchronized by
//!   [`UiState::begin_streaming`] and [`UiState::end_streaming`].
//! - The input is a `TextEditor`. Changes go through `edit_input`, which keeps
//!   what depends on the text up to date.
//!
//! # Call flow entrypoints
//! Event-loop handlers dispatch actions that eventually invoke transition methods
//! here (for example, mode/focus changes and stream lifecycle updates). These
//! transitions drive the next render pass directly; command emission is handled
//! by `actions` reducers rather than this module.

use crate::core::attachments::Attachment;
use crate::core::config::data::Config;
use crate::core::image::ImageAttachment;
use crate::core::message::{AppMessageKind, Message, TranscriptRole};
use crate::core::text_wrapping::{TextWrapper, WrapConfig, WrappedCursorLayout};
use crate::core::user_attachments::UserAttachment;
use crate::mcp::tools::McpToolHint;
use crate::ui::span::SpanKind;
use crate::ui::text_editor::TextEditor;
use crate::ui::theme::Theme;
use crate::ui::tool_calls::question_text;
use ratatui::prelude::Size;
use ratatui::text::Line;
use std::collections::VecDeque;
use std::time::Instant;

/// Background activity being performed in the UI.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActivityKind {
    /// Streaming a chat response from the API.
    ChatStream,
    Compaction,

    /// Streaming a chat response while the model is reasoning.
    Thinking,

    /// Fetching the list of available models from the provider.
    ModelRequest,

    /// Refreshing MCP tools/resources/prompts.
    McpRefresh,

    /// Executing MCP operations such as tool calls and sampling.
    McpOperation,

    /// Executing a built-in tool call.
    BuiltinOperation,

    /// Generating an image from the selected image model.
    ImageGeneration,
}

/// Type of file operation prompt being displayed.
#[derive(Debug, Clone)]
pub enum FilePromptKind {
    /// Dumping the full conversation to a file.
    Dump,

    /// Saving a specific code block to a file.
    SaveCodeBlock,

    /// Saving images or other files from the conversation.
    SaveAttachments,
}

/// Payload for file-path prompts used by save and dump flows.
#[derive(Debug, Clone)]
pub struct FilePrompt {
    pub kind: FilePromptKind,
    pub content: Option<String>,
    pub attachments: Vec<Attachment>,
}

/// Tool permission prompt metadata.
/// Active MCP tool permission request shown in a modal prompt.
#[derive(Debug, Clone)]
pub struct ToolPrompt {
    pub server_id: String,
    pub server_name: String,
    pub tool_name: String,
    pub display_name: Option<String>,
    pub hint: Option<McpToolHint>,
    /// What the tool would do, as shown in place of the input.
    pub question: String,
    /// The first line that is shown.
    scroll: usize,
    /// How many lines fit in the input area.
    height: usize,
    /// The lines of the question, for the width that they were made for.
    layout: (usize, WrappedCursorLayout),
}

impl ToolPrompt {
    /// Fits the question into an area, and returns its lines and the first one to show.
    pub fn fit(&mut self, width: usize, height: usize) -> (&WrappedCursorLayout, usize) {
        if self.layout.0 != width {
            let layout = TextWrapper::cursor_layout(&self.question, &WrapConfig::new(width));
            self.layout = (width, layout);
        }
        self.height = height;
        self.scroll = self.scroll.min(self.max_scroll());
        (&self.layout.1, self.scroll)
    }

    pub fn can_scroll(&self) -> bool {
        self.max_scroll() > 0
    }

    fn max_scroll(&self) -> usize {
        self.layout.1.line_count().saturating_sub(self.height)
    }

    pub fn scroll_by(&mut self, lines: isize) {
        self.scroll = self
            .scroll
            .saturating_add_signed(lines)
            .min(self.max_scroll());
    }

    /// Scrolls by the lines that are shown above the note that there are more.
    pub fn scroll_by_page(&mut self, pages: isize) {
        self.scroll_by(pages * self.height.saturating_sub(1).max(1) as isize);
    }

    pub fn scroll_to_start(&mut self) {
        self.scroll = 0;
    }

    pub fn scroll_to_end(&mut self) {
        self.scroll = self.max_scroll();
    }
}

/// Serializable MCP tool permission request captured from stream actions.
#[derive(Debug, Clone)]
pub struct ToolPromptRequest {
    pub server_id: String,
    pub server_name: String,
    pub tool_name: String,
    pub display_name: Option<String>,
    pub raw_arguments: String,
    pub hint: Option<McpToolHint>,
}

/// Target message type for edit-select operations.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EditSelectTarget {
    /// Select a user message for editing.
    User,

    /// Select an assistant message for editing.
    Assistant,

    /// Select a message of either kind.
    Any,
}

impl EditSelectTarget {
    pub fn includes(self, message: &Message) -> bool {
        match self {
            Self::User => message.is_user(),
            Self::Assistant => message.is_assistant(),
            Self::Any => message.is_user() || message.is_assistant(),
        }
    }
}

/// Current UI interaction mode.
#[derive(Debug, Clone)]
pub enum UiMode {
    /// Default typing mode for composing new messages.
    Typing,

    /// Selecting a message to edit (user or assistant).
    EditSelect {
        /// Index of the currently selected message.
        selected_index: usize,
        /// Which messages can be selected.
        target: EditSelectTarget,
    },

    /// Selecting a code block to save.
    BlockSelect {
        /// Index of the selected code block.
        block_index: usize,
    },

    /// Editing a message in place within the transcript.
    InPlaceEdit {
        /// Index of the message being edited.
        index: usize,
    },

    /// Prompting for a file path (save or dump operation).
    FilePrompt(FilePrompt),

    /// Prompting for tool permission approval.
    ToolPrompt(ToolPrompt),
}

/// Which UI pane currently has focus.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UiFocus {
    /// Transcript area has focus (for scrolling).
    Transcript,

    /// Input area has focus (for typing).
    Input,

    /// The panel with the model's thinking has focus (for scrolling).
    Thinking,
}

/// Unsent input set aside while a prompt or message edit uses the input area.
#[derive(Debug, Clone)]
struct StashedDraft {
    input: TextEditor,
    editing_assistant_message: bool,
}

/// A question to answer before quitting with an unsaved conversation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExitPrompt {
    /// Ctrl+D: save the session first? Pressing it again saves.
    Save,
    /// Ctrl+C: press it again to quit without saving.
    ConfirmDiscard,
}

/// Root UI state consumed by renderers and mutated by action reducers.
#[derive(Debug, Clone)]
pub struct UiState {
    pub messages: VecDeque<Message>,
    /// Change it with `edit_input`.
    input: TextEditor,
    pub mode: UiMode,
    pub current_response: String,
    pub scroll_offset: usize,
    pub horizontal_scroll_offset: u16,
    pub auto_scroll: bool,
    pub is_streaming: bool,
    pub activity_indicator: Option<ActivityKind>,
    pub pulse_start: Instant,
    pub stream_interrupted: bool,
    pub input_scroll_offset: usize,
    pub theme: Theme,
    pub current_theme_id: Option<String>,
    pub markdown_enabled: bool,
    pub syntax_enabled: bool,
    pub(crate) inline_images_enabled: bool,
    pub(crate) prewrap_cache: Option<PrewrapCache>,
    pub status: Option<String>,
    pub status_set_at: Option<Instant>,
    pub user_display_name: String,
    pub exit_requested: bool,
    pub print_transcript_on_exit: bool,
    /// Takes the next key while set.
    pub exit_prompt: Option<ExitPrompt>,
    pub compose_mode: bool,
    /// The terminal without the thinking panel. The input can be wider.
    pub last_term_size: Size,
    pub(super) terminal_size: Size,
    pub thinking: super::thinking::ThinkingPanel,
    pub focus: UiFocus,
    /// All questions about calls that were made together, while more may follow. The
    /// input area has space for the longest, so that nothing moves between them.
    pub tool_questions: Vec<String>,
    /// Since when dialogs have been open without a pause.
    pub dialog_open_since: Option<Instant>,
    editing_assistant_message: bool,
    stashed_drafts: Vec<StashedDraft>,
    /// The input holds a command from the palette that needs more text.
    completing_command: bool,
    /// Text last copied or cut from the input or a form.
    pub(super) own_clipboard: String,
    /// When Ctrl+X was pressed, if the next key selects a command.
    pub compose_started: Option<Instant>,
    /// Files that placeholders in unsent text can refer to.
    pub(super) attachments: Vec<UserAttachment>,
    /// The status that reports attached files, and their placeholders.
    pub(super) attached_status: Option<(String, Vec<String>)>,
    /// The status about a failed request, until it is sent again.
    retry_status: Option<String>,
}

impl UiState {
    /// Every image attached to a transcript message, oldest first.
    pub fn transcript_images(
        &self,
    ) -> impl DoubleEndedIterator<Item = &crate::core::image::ImageAttachment> + Clone {
        self.messages.iter().flat_map(|message| &message.images)
    }

    /// Returns whether the current mode accepts text input.
    pub fn is_input_active(&self) -> bool {
        matches!(
            self.mode,
            UiMode::Typing
                | UiMode::InPlaceEdit { .. }
                | UiMode::FilePrompt(_)
                | UiMode::ToolPrompt(_)
        )
    }

    /// Returns whether typed or pasted text goes into the input. A tool prompt
    /// keeps the input on screen but only takes a decision.
    pub fn accepts_text(&self) -> bool {
        self.is_input_active() && self.tool_prompt().is_none()
    }

    /// Moves focus to the transcript pane.
    pub fn focus_transcript(&mut self) {
        self.focus = UiFocus::Transcript;
    }

    /// Moves focus to the input pane.
    pub fn focus_input(&mut self) {
        self.focus = UiFocus::Input;
    }

    /// Moves focus from the transcript to the thinking panel, if it has text, and
    /// on to the input.
    pub fn toggle_focus(&mut self) {
        self.focus = match self.focus {
            UiFocus::Transcript if self.can_focus_thinking() => UiFocus::Thinking,
            UiFocus::Transcript | UiFocus::Thinking => UiFocus::Input,
            UiFocus::Input => UiFocus::Transcript,
        };
    }

    /// Moves focus the other way round.
    pub fn focus_previous(&mut self) {
        self.focus = match self.focus {
            UiFocus::Input if self.can_focus_thinking() => UiFocus::Thinking,
            UiFocus::Input | UiFocus::Thinking => UiFocus::Transcript,
            UiFocus::Transcript => UiFocus::Input,
        };
    }

    /// Returns whether the input pane is currently focused.
    pub fn is_input_focused(&self) -> bool {
        self.focus == UiFocus::Input
    }

    #[cfg(test)]
    pub fn is_transcript_focused(&self) -> bool {
        self.focus == UiFocus::Transcript
    }

    pub fn in_edit_select_mode(&self) -> bool {
        matches!(self.mode, UiMode::EditSelect { .. })
    }

    pub fn edit_select_target(&self) -> Option<EditSelectTarget> {
        if let UiMode::EditSelect { target, .. } = self.mode {
            Some(target)
        } else {
            None
        }
    }

    pub fn selected_edit_message_index(&self) -> Option<usize> {
        if let UiMode::EditSelect { selected_index, .. } = self.mode {
            Some(selected_index)
        } else {
            None
        }
    }

    pub fn in_block_select_mode(&self) -> bool {
        matches!(self.mode, UiMode::BlockSelect { .. })
    }

    pub fn selected_block_index(&self) -> Option<usize> {
        if let UiMode::BlockSelect { block_index } = self.mode {
            Some(block_index)
        } else {
            None
        }
    }

    pub fn set_selected_block_index(&mut self, index: usize) {
        if let UiMode::BlockSelect { block_index } = &mut self.mode {
            *block_index = index;
        }
    }

    fn selectable_messages(
        &self,
        target: EditSelectTarget,
    ) -> impl DoubleEndedIterator<Item = usize> + '_ {
        let messages = self.messages.iter().enumerate();
        messages
            .filter(move |(_, message)| target.includes(message))
            .map(|(index, _)| index)
    }

    pub fn last_selectable_message(&self, target: EditSelectTarget) -> Option<usize> {
        self.selectable_messages(target).next_back()
    }

    /// The message before another one. After the first comes the last.
    pub fn previous_selectable_message(
        &self,
        target: EditSelectTarget,
        from: usize,
    ) -> Option<usize> {
        let mut earlier = self.selectable_messages(target).rev();
        earlier
            .find(|index| *index < from)
            .or_else(|| self.last_selectable_message(target))
    }

    /// The message after another one. After the last comes the first.
    pub fn next_selectable_message(&self, target: EditSelectTarget, from: usize) -> Option<usize> {
        self.selectable_messages(target)
            .find(|index| *index > from)
            .or_else(|| self.selectable_messages(target).next())
    }

    /// The latest reply that has text.
    pub fn latest_reply(&self) -> Option<&Message> {
        let mut replies = self.messages.iter().rev().filter(|it| it.is_assistant());
        replies.find(|reply| !reply.content.trim().is_empty())
    }

    fn assistant_turn_bounds(&self, selected_index: usize) -> Option<(usize, usize)> {
        let message = self.messages.get(selected_index)?;
        if !message.is_assistant() {
            return None;
        }
        let start = self
            .messages
            .iter()
            .enumerate()
            .take(selected_index + 1)
            .rev()
            .find(|(_, message)| message.is_user())
            .map(|(index, _)| index + 1)
            .unwrap_or(0);
        let end = self
            .messages
            .iter()
            .enumerate()
            .skip(selected_index + 1)
            .find(|(_, message)| message.is_user())
            .map(|(index, _)| index)
            .unwrap_or(self.messages.len());
        Some((start, end))
    }

    /// Images that belong to a message. For a reply, that includes those of tools.
    pub fn images_of_message(&self, index: usize) -> Vec<ImageAttachment> {
        match self.messages.get(index) {
            Some(message) if message.is_user() => message.images.clone(),
            _ => self.assistant_turn_images(index),
        }
    }

    /// Count images attached to an assistant message and any tool results in
    /// the same assistant turn.
    pub fn assistant_turn_image_count(&self, selected_index: usize) -> usize {
        let Some((start, end)) = self.assistant_turn_bounds(selected_index) else {
            return 0;
        };
        self.messages
            .iter()
            .enumerate()
            .take(end)
            .skip(start)
            .filter(|(index, message)| {
                *index == selected_index || message.role == TranscriptRole::ToolResult
            })
            .map(|(_, message)| message.images.len())
            .sum()
    }

    /// Collect images attached to an assistant message and any tool results in
    /// the same assistant turn, preserving transcript order.
    pub fn assistant_turn_images(&self, selected_index: usize) -> Vec<ImageAttachment> {
        let Some((start, end)) = self.assistant_turn_bounds(selected_index) else {
            return Vec::new();
        };
        self.messages
            .iter()
            .enumerate()
            .take(end)
            .skip(start)
            .filter(|(index, message)| {
                *index == selected_index || message.role == TranscriptRole::ToolResult
            })
            .flat_map(|(_, message)| message.images.iter().cloned())
            .collect()
    }

    /// Enters edit-select mode for the requested transcript role, if available.
    #[cfg(test)]
    pub fn enter_edit_select_mode(&mut self, target: EditSelectTarget) {
        if let Some(index) = self.last_selectable_message(target) {
            self.select_message(target, index);
        }
    }

    pub fn select_message(&mut self, target: EditSelectTarget, index: usize) {
        self.focus_transcript();
        self.set_mode(UiMode::EditSelect {
            selected_index: index,
            target,
        });
    }

    /// Leaves edit-select mode and returns to typing mode.
    pub fn exit_edit_select_mode(&mut self) {
        if self.in_edit_select_mode() {
            self.set_mode(UiMode::Typing);
        }
    }

    /// Starts in-place editing for a specific transcript message index.
    pub fn start_in_place_edit(&mut self, index: usize) {
        self.focus_input();
        self.clear_assistant_editing();
        self.set_mode(UiMode::InPlaceEdit { index });
    }

    /// Cancels in-place editing and restores typing mode.
    pub fn cancel_in_place_edit(&mut self) {
        if self.in_place_edit_index().is_some() {
            self.set_mode(UiMode::Typing);
            self.clear_assistant_editing();
        }
    }

    /// Enters code-block selection mode for save/export flows.
    pub fn enter_block_select_mode(&mut self, index: usize) {
        self.focus_transcript();
        self.set_mode(UiMode::BlockSelect { block_index: index });
    }

    /// Leaves block-selection mode and restores typing mode.
    pub fn exit_block_select_mode(&mut self) {
        if self.in_block_select_mode() {
            self.set_mode(UiMode::Typing);
        }
    }

    pub fn in_place_edit_index(&self) -> Option<usize> {
        if let UiMode::InPlaceEdit { index } = self.mode {
            Some(index)
        } else {
            None
        }
    }

    pub fn take_in_place_edit_index(&mut self) -> Option<usize> {
        if let UiMode::InPlaceEdit { index } = self.mode {
            self.set_mode(UiMode::Typing);
            Some(index)
        } else {
            None
        }
    }

    /// Toggles compose mode.
    pub fn toggle_compose_mode(&mut self) {
        self.compose_mode = !self.compose_mode;
    }

    /// Starts a named UI activity indicator pulse.
    pub fn begin_activity(&mut self, kind: ActivityKind) {
        self.activity_indicator = Some(kind);
        self.pulse_start = Instant::now();
    }

    /// Ends a named UI activity indicator if it matches the active one.
    pub fn end_activity(&mut self, kind: ActivityKind) {
        if self.activity_indicator == Some(kind) {
            self.activity_indicator = None;
        }
    }

    pub fn is_activity_indicator_visible(&self) -> bool {
        self.activity_indicator.is_some()
    }

    pub fn activity_kind(&self) -> Option<ActivityKind> {
        self.activity_indicator
    }

    /// Marks the start of assistant streaming and updates related UI flags.
    pub fn begin_streaming(&mut self) {
        self.is_streaming = true;
        self.stream_interrupted = false;
        self.begin_activity(ActivityKind::ChatStream);
        self.focus_transcript();
    }

    /// Switches between reasoning and answering, without restarting the pulse.
    /// Has no effect unless a chat response is streaming.
    pub fn set_thinking(&mut self, thinking: bool) {
        if let Some(kind @ (ActivityKind::ChatStream | ActivityKind::Thinking)) =
            &mut self.activity_indicator
        {
            *kind = if thinking {
                ActivityKind::Thinking
            } else {
                ActivityKind::ChatStream
            };
        }
    }

    /// Reports the pause before a failed request is sent again, or its end.
    pub fn set_retry_status(&mut self, status: Option<String>) {
        let previous = self.retry_status.take();
        if status.is_some() {
            self.set_thinking(false);
            self.status = status.clone();
            self.status_set_at = Some(Instant::now());
            self.retry_status = status;
        } else if previous.is_some() && self.status == previous {
            self.status = None;
            self.status_set_at = None;
        }
    }

    /// Marks the start of an image-generation request.
    pub fn begin_image_generation(&mut self) {
        self.is_streaming = true;
        self.stream_interrupted = false;
        self.begin_activity(ActivityKind::ImageGeneration);
        self.focus_transcript();
    }

    /// Marks the end of assistant streaming and clears streaming activity state.
    pub fn end_streaming(&mut self) {
        self.is_streaming = false;
        self.set_retry_status(None);
        if matches!(
            self.activity_indicator,
            Some(
                ActivityKind::ChatStream
                    | ActivityKind::Thinking
                    | ActivityKind::ImageGeneration
                    | ActivityKind::Compaction
            )
        ) {
            self.activity_indicator = None;
        }
    }

    pub(crate) fn new_basic(
        theme: Theme,
        markdown_enabled: bool,
        syntax_enabled: bool,
        current_theme_id: Option<String>,
    ) -> Self {
        Self {
            messages: VecDeque::new(),
            input: TextEditor::default(),
            mode: UiMode::Typing,
            current_response: String::new(),
            scroll_offset: 0,
            horizontal_scroll_offset: 0,
            auto_scroll: true,
            is_streaming: false,
            activity_indicator: None,
            pulse_start: Instant::now(),
            stream_interrupted: false,
            input_scroll_offset: 0,
            theme,
            current_theme_id,
            markdown_enabled,
            syntax_enabled,
            inline_images_enabled: crate::ui::image::supports_inline_images(),
            prewrap_cache: None,
            status: None,
            status_set_at: None,
            user_display_name: "You".to_string(),
            exit_requested: false,
            print_transcript_on_exit: false,
            exit_prompt: None,
            compose_mode: false,
            last_term_size: Size::default(),
            terminal_size: Size::default(),
            thinking: Default::default(),
            focus: UiFocus::Transcript,
            tool_questions: Vec::new(),
            dialog_open_since: None,
            editing_assistant_message: false,
            stashed_drafts: Vec::new(),
            completing_command: false,
            own_clipboard: String::new(),
            compose_started: None,
            attached_status: None,
            retry_status: None,
            attachments: Vec::new(),
        }
    }

    pub(crate) fn from_config(theme: Theme, config: &Config) -> Self {
        let mut ui = Self::new_basic(
            theme,
            config.markdown.unwrap_or(true),
            config.syntax.unwrap_or(true),
            config.theme.clone(),
        );
        ui.thinking.enabled = config.thinking_panel.unwrap_or(false);
        ui
    }

    /// The text being written, with its cursor and selection.
    pub fn input(&self) -> &TextEditor {
        &self.input
    }

    pub fn get_input_text(&self) -> &str {
        self.input.text()
    }

    /// Changes the input. Everything that changes it goes through here.
    pub(crate) fn edit_input<T>(&mut self, edit: impl FnOnce(&mut TextEditor) -> T) -> T {
        let result = edit(&mut self.input);
        self.clear_outdated_attached_status();
        result
    }

    pub fn set_input_text(&mut self, text: String) {
        self.editing_assistant_message = false;
        self.edit_input(|input| input.set_text(text));
    }

    pub fn set_input_text_with_cursor(&mut self, text: String, cursor: usize) {
        self.set_input_text(text);
        self.edit_input(|input| input.set_cursor(cursor));
    }

    /// Inserts text at the cursor as one undo step, replacing the selection.
    pub fn insert_input_text(&mut self, text: &str) {
        self.edit_input(|input| input.insert(text));
    }

    pub fn clear_input(&mut self) {
        self.set_input_text(String::new());
    }

    /// Sets aside unsent input before the input area is reused. Drafts nest, so a
    /// prompt opened during a message edit returns to that edit first.
    pub fn stash_draft(&mut self) {
        self.completing_command = false;
        if self.input.text().is_empty() {
            return;
        }
        self.input.clear_selection();
        self.stashed_drafts.push(StashedDraft {
            input: self.input.clone(),
            editing_assistant_message: self.editing_assistant_message,
        });
    }

    /// Puts the start of a slash command into the input. The draft returns when the
    /// command is run or cancelled.
    pub fn start_command(&mut self, command: &str) {
        if self.completing_command {
            self.finish_input();
        }
        self.stash_draft();
        self.set_input_text(command.to_string());
        self.completing_command = true;
        self.focus_input();
    }

    pub fn is_completing_command(&self) -> bool {
        self.completing_command
    }

    /// Ends the current use of the input: brings back the most recently stashed
    /// draft with its cursor and undo history, or clears the input.
    pub fn finish_input(&mut self) {
        self.completing_command = false;
        let Some(draft) = self.stashed_drafts.pop() else {
            self.clear_input();
            return;
        };
        self.editing_assistant_message = draft.editing_assistant_message;
        self.edit_input(|input| *input = draft.input);
        self.update_input_placeholders();
    }

    pub fn set_input_text_for_assistant_edit(&mut self, text: String) {
        self.set_input_text(text);
        self.editing_assistant_message = true;
    }

    pub fn is_editing_assistant_message(&self) -> bool {
        self.editing_assistant_message
    }

    pub fn clear_assistant_editing(&mut self) {
        self.editing_assistant_message = false;
    }

    /// Columns for text in an input area. The rest is for borders, the focus indicator
    /// with its spacer, and a right margin.
    pub fn input_text_width(input_area_width: u16) -> usize {
        usize::from(input_area_width.saturating_sub(5))
    }

    pub fn calculate_input_area_height(&self, width: u16) -> u16 {
        /// More than what fits in the space for questions. Counting the lines of longer ones
        /// would slow down drawing.
        const MAX_CHARS: usize = 8_000;
        let asked = self.tool_prompt().map(|prompt| &prompt.question);
        let questions = self.tool_questions.iter().chain(asked);
        let text_width = Self::input_text_width(width);
        let question_height = questions
            .map(|text| {
                let end = text.char_indices().nth(MAX_CHARS);
                let start = end.map_or(text.as_str(), |(end, _)| &text[..end]);
                TextWrapper::count_wrapped_lines(start, &WrapConfig::new(text_width))
            })
            .max()
            .unwrap_or(0)
            .min(usize::from(self.terminal_size.height / 3).max(1))
            as u16;
        if self.tool_prompt().is_some() {
            return question_height;
        }
        self.draft_height(width).max(question_height)
    }

    fn draft_height(&self, width: u16) -> u16 {
        let wrapped_lines = self
            .input
            .layout(Self::input_text_width(width))
            .line_count();
        if wrapped_lines <= 1 {
            return 1;
        }

        let max_height = if self.compose_mode {
            let half_height = self.last_term_size.height / 2;
            half_height.saturating_sub(2).max(2)
        } else {
            6
        };
        wrapped_lines.clamp(2, usize::from(max_height)) as u16
    }

    /// Scrolls the input by the least amount that keeps the cursor inside the
    /// drawn text area. The renderer calls this each frame, so the offset always
    /// matches the current text, cursor, and terminal size.
    pub fn update_input_scroll(&mut self, input_area_height: u16, terminal_width: u16) {
        self.input_scroll_offset = self.input.scroll_to_cursor(
            self.input_scroll_offset,
            Self::input_text_width(terminal_width),
            usize::from(input_area_height),
        );
    }

    pub fn file_prompt(&self) -> Option<&FilePrompt> {
        if let UiMode::FilePrompt(ref prompt) = self.mode {
            Some(prompt)
        } else {
            None
        }
    }

    pub fn tool_prompt(&self) -> Option<&ToolPrompt> {
        if let UiMode::ToolPrompt(ref prompt) = self.mode {
            Some(prompt)
        } else {
            None
        }
    }

    pub fn tool_prompt_mut(&mut self) -> Option<&mut ToolPrompt> {
        match &mut self.mode {
            UiMode::ToolPrompt(prompt) => Some(prompt),
            _ => None,
        }
    }

    /// The question about a tool, if the keys for moving scroll it.
    pub fn scrollable_question(&mut self) -> Option<&mut ToolPrompt> {
        let is_focused = self.is_input_focused();
        self.tool_prompt_mut()
            .filter(|prompt| is_focused && prompt.can_scroll())
    }

    pub fn start_file_prompt_dump(&mut self, filename: String) {
        self.focus_input();
        self.set_mode(UiMode::FilePrompt(FilePrompt {
            kind: FilePromptKind::Dump,
            content: None,
            attachments: Vec::new(),
        }));
        self.stash_draft();
        self.set_input_text(filename);
    }

    pub fn start_file_prompt_save_block(&mut self, filename: String, content: String) {
        self.focus_input();
        self.set_mode(UiMode::FilePrompt(FilePrompt {
            kind: FilePromptKind::SaveCodeBlock,
            content: Some(content),
            attachments: Vec::new(),
        }));
        self.stash_draft();
        self.set_input_text(filename);
    }

    pub fn start_file_prompt_save_attachments(
        &mut self,
        filename: String,
        attachments: Vec<Attachment>,
    ) {
        self.focus_input();
        self.set_mode(UiMode::FilePrompt(FilePrompt {
            kind: FilePromptKind::SaveAttachments,
            content: None,
            attachments,
        }));
        self.stash_draft();
        self.set_input_text(filename);
    }

    pub fn cancel_file_prompt(&mut self) {
        if let UiMode::FilePrompt(_) = self.mode {
            self.set_mode(UiMode::Typing);
        }
        self.finish_input();
    }

    pub fn start_tool_prompt(&mut self, request: ToolPromptRequest) {
        let question = question_text(&request.tool_name, &request.raw_arguments);
        let width = Self::input_text_width(self.terminal_size.width);
        let layout = TextWrapper::cursor_layout(&question, &WrapConfig::new(width));
        self.focus_transcript();
        self.pulse_start = Instant::now();
        self.set_mode(UiMode::ToolPrompt(ToolPrompt {
            server_id: request.server_id,
            server_name: request.server_name,
            tool_name: request.tool_name,
            display_name: request.display_name,
            hint: request.hint,
            question,
            scroll: 0,
            height: 0,
            layout: (width, layout),
        }));
        let height = self.calculate_input_area_height(self.terminal_size.width);
        if let Some(prompt) = self.tool_prompt_mut() {
            prompt.height = height.into();
            if prompt.can_scroll() {
                self.focus_input();
            }
        }
    }

    /// Ends the question, and with it the space for those that were to follow.
    pub fn cancel_tool_prompt(&mut self) {
        self.tool_questions.clear();
        self.finish_tool_prompt();
    }

    pub fn finish_tool_prompt(&mut self) {
        if let UiMode::ToolPrompt(_) = self.mode {
            self.set_mode(UiMode::Typing);
        }
        self.focus_input();
    }

    /// Scroll to the very top of the output area and disable auto-scroll.
    pub fn scroll_to_top(&mut self) {
        self.auto_scroll = false;
        self.scroll_offset = 0;
    }

    /// Scroll to the very bottom of the output area and enable auto-scroll.
    pub fn scroll_to_bottom_view(&mut self, available_height: u16, terminal_width: u16) {
        let max_scroll = self.calculate_max_scroll_offset(available_height, terminal_width);
        self.scroll_offset = max_scroll;
        self.auto_scroll = true;
    }

    /// Page up by one full output area (minus one line overlap). Disables auto-scroll.
    pub fn page_up(&mut self, available_height: u16) {
        self.auto_scroll = false;
        let step = usize::from(available_height.saturating_sub(1));
        self.scroll_offset = self.scroll_offset.saturating_sub(step);
    }

    /// Page down by one full output area (minus one line overlap). Disables auto-scroll.
    pub fn page_down(&mut self, available_height: u16, terminal_width: u16) {
        self.auto_scroll = false;
        let step = usize::from(available_height.saturating_sub(1));
        let max_scroll = self.calculate_max_scroll_offset(available_height, terminal_width);
        self.scroll_offset = (self.scroll_offset.saturating_add(step)).min(max_scroll);
    }

    pub fn calculate_wrapped_line_count(&mut self, terminal_width: u16) -> usize {
        self.get_prewrapped_lines_cached(terminal_width).len()
    }

    pub fn calculate_max_scroll_offset(
        &mut self,
        available_height: u16,
        terminal_width: u16,
    ) -> usize {
        self.calculate_wrapped_line_count(terminal_width)
            .saturating_sub(usize::from(available_height))
    }

    pub fn get_prewrapped_lines_cached(&mut self, width: u16) -> &Vec<Line<'static>> {
        let theme_sig = compute_theme_signature(&self.theme);
        let markdown = self.markdown_enabled;
        let syntax = self.syntax_enabled;
        let msg_len = self.messages.len();
        let last_hash = hash_last_message(&self.messages);

        let mut can_reuse = false;
        let mut only_last_changed = false;
        if let Some(c) = &self.prewrap_cache {
            if c.width == width
                && c.markdown_enabled == markdown
                && c.syntax_enabled == syntax
                && c.theme_sig == theme_sig
                && c.messages_len == msg_len
            {
                if c.last_msg_hash == last_hash {
                    can_reuse = true;
                } else {
                    // How tool calls look depends on the messages around them.
                    let is_tool = |message: &Message| message.role.is_tool();
                    only_last_changed =
                        !c.ends_with_tool && !self.messages.back().is_some_and(is_tool);
                }
            }
        }

        let layout_cfg = crate::ui::layout::LayoutConfig {
            width: Some(width as usize),
            markdown_enabled: markdown,
            syntax_enabled: syntax,
            table_overflow_policy: crate::ui::layout::TableOverflowPolicy::WrapCells,
            user_display_name: Some(self.user_display_name.clone()),
            inline_images: self.inline_images_enabled,
        };

        if can_reuse {
            // Up-to-date
        } else if only_last_changed {
            if let (Some(c), Some(last_msg)) = (self.prewrap_cache.as_mut(), self.messages.back()) {
                let mut last_only = VecDeque::with_capacity(1);
                last_only.push_back(last_msg.clone());
                let layout = crate::ui::layout::LayoutEngine::layout_messages(
                    &last_only,
                    &self.theme,
                    &layout_cfg,
                );
                splice_last_message_layout(c, layout, last_hash);
            } else {
                only_last_changed = false;
            }
        }

        if self.prewrap_cache.is_none() || (!can_reuse && !only_last_changed) {
            let layout = crate::ui::layout::LayoutEngine::layout_messages(
                &self.messages,
                &self.theme,
                &layout_cfg,
            );
            let last_span = layout.message_spans.last().cloned();
            let (last_start, last_len) = last_span
                .map(|span| (span.start, span.len))
                .unwrap_or((0, 0));
            let lines = layout.lines;
            let span_metadata = layout.span_metadata;
            let message_spans = layout.message_spans;
            self.prewrap_cache = Some(PrewrapCache {
                width,
                markdown_enabled: markdown,
                syntax_enabled: syntax,
                theme_sig,
                messages_len: msg_len,
                last_msg_hash: last_hash,
                ends_with_tool: self.messages.back().is_some_and(|it| it.role.is_tool()),
                lines,
                span_metadata,
                message_spans,
                last_start,
                last_len,
            });
        }

        &self.prewrap_cache.as_ref().unwrap().lines
    }

    pub fn get_prewrapped_span_metadata_cached(&mut self, width: u16) -> &Vec<Vec<SpanKind>> {
        self.get_prewrapped_lines_cached(width);
        &self.prewrap_cache.as_ref().unwrap().span_metadata
    }

    pub fn get_prewrapped_message_spans_cached(
        &mut self,
        width: u16,
    ) -> &Vec<crate::ui::layout::MessageLineSpan> {
        self.get_prewrapped_lines_cached(width);
        &self.prewrap_cache.as_ref().unwrap().message_spans
    }

    /// The layout that the last call of a `get_prewrapped_…` method made or checked.
    pub(crate) fn prewrap_cache(&self) -> Option<&PrewrapCache> {
        self.prewrap_cache.as_ref()
    }

    pub fn invalidate_prewrap_cache(&mut self) {
        self.prewrap_cache = None;
    }

    pub fn set_inline_images_enabled(&mut self, enabled: bool) {
        if self.inline_images_enabled != enabled {
            self.inline_images_enabled = enabled;
            self.invalidate_prewrap_cache();
        }
    }

    pub fn update_user_display_name(&mut self, display_name: String) {
        if self.user_display_name != display_name {
            self.user_display_name = display_name;
            // Invalidate cache since user display name affects rendering
            self.invalidate_prewrap_cache();
        }
    }

    pub(crate) fn set_mode(&mut self, mode: UiMode) {
        self.mode = mode;
    }
}

#[cfg(test)]
mod tests {
    use super::{EditSelectTarget, UiFocus, UiMode, UiState};
    use crate::ui::theme::Theme;
    use crate::utils::test_utils::create_test_message;

    #[test]
    fn default_focus_is_transcript() {
        let ui = UiState::new_basic(Theme::dark_default(), true, true, None);
        assert_eq!(ui.focus, UiFocus::Transcript);
    }

    #[test]
    fn focus_transitions_round_trip() {
        let mut ui = UiState::new_basic(Theme::dark_default(), true, true, None);
        ui.focus_input();
        assert!(ui.is_input_focused());
        ui.focus_transcript();
        assert!(ui.is_transcript_focused());
        ui.toggle_focus();
        assert!(ui.is_input_focused());
    }

    #[test]
    fn begin_streaming_forces_transcript_focus() {
        let mut ui = UiState::new_basic(Theme::dark_default(), true, true, None);
        ui.focus_input();
        ui.begin_streaming();
        assert!(ui.is_transcript_focused());
    }

    #[test]
    fn enter_edit_select_mode_focuses_last_user_message() {
        let mut ui = UiState::new_basic(Theme::dark_default(), true, true, None);
        ui.messages
            .push_back(create_test_message("assistant", "ignore"));
        ui.messages.push_back(create_test_message("user", "first"));
        ui.messages
            .push_back(create_test_message("assistant", "still ignore"));
        ui.messages.push_back(create_test_message("user", "last"));

        ui.enter_edit_select_mode(EditSelectTarget::User);

        match ui.mode {
            UiMode::EditSelect {
                selected_index,
                target: EditSelectTarget::User,
            } => assert_eq!(selected_index, 3),
            other => panic!("unexpected mode: {other:?}"),
        }
    }

    #[test]
    fn exit_edit_select_mode_returns_to_typing() {
        let mut ui = UiState::new_basic(Theme::dark_default(), true, true, None);
        ui.set_mode(UiMode::EditSelect {
            selected_index: 0,
            target: EditSelectTarget::User,
        });

        ui.exit_edit_select_mode();

        assert!(matches!(ui.mode, UiMode::Typing));
    }

    #[test]
    fn block_select_mode_transitions_round_trip() {
        let mut ui = UiState::new_basic(Theme::dark_default(), true, true, None);

        ui.enter_block_select_mode(2);
        match ui.mode {
            UiMode::BlockSelect { block_index } => assert_eq!(block_index, 2),
            other => panic!("expected block select mode, got {other:?}"),
        }

        ui.exit_block_select_mode();
        assert!(matches!(ui.mode, UiMode::Typing));
    }

    #[test]
    fn cancel_in_place_edit_returns_to_typing() {
        let mut ui = UiState::new_basic(Theme::dark_default(), true, true, None);

        ui.start_in_place_edit(1);
        assert!(matches!(ui.mode, UiMode::InPlaceEdit { index: 1 }));

        ui.cancel_in_place_edit();
        assert!(matches!(ui.mode, UiMode::Typing));
    }

    #[test]
    fn assistant_edit_flag_tracks_input_usage() {
        let mut ui = UiState::new_basic(Theme::dark_default(), true, true, None);

        assert!(!ui.is_editing_assistant_message());
        ui.set_input_text_for_assistant_edit("revise".into());
        assert!(ui.is_editing_assistant_message());

        ui.clear_input();
        assert!(!ui.is_editing_assistant_message());
    }

    #[test]
    fn prewrap_cache_splice_offsets_inline_image_placement_ids() {
        use crate::core::message::{Message, TranscriptRole};
        use crate::utils::test_utils::test_png_attachment;

        let mut ui = UiState::new_basic(Theme::dark_default(), true, true, None);
        ui.set_inline_images_enabled(true);
        ui.messages.push_back(
            Message::new(TranscriptRole::Assistant, "first")
                .with_images(vec![test_png_attachment(64, 32)]),
        );
        ui.messages
            .push_back(Message::new(TranscriptRole::Assistant, "second"));

        let metadata = ui.get_prewrapped_span_metadata_cached(80);
        let mut ids: Vec<u32> = metadata
            .iter()
            .flatten()
            .filter_map(|kind| kind.image_meta())
            .map(|meta| meta.placement_id())
            .collect();
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids, vec![1]);

        ui.messages
            .back_mut()
            .expect("last message")
            .images
            .push(test_png_attachment(32, 16));
        let metadata = ui.get_prewrapped_span_metadata_cached(80);
        let mut ids: Vec<u32> = metadata
            .iter()
            .flatten()
            .filter_map(|kind| kind.image_meta())
            .map(|meta| meta.placement_id())
            .collect();
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids, vec![1, 2]);

        let message_spans = ui.get_prewrapped_message_spans_cached(80).clone();
        assert_eq!(message_spans.len(), 2);
        assert_eq!(message_spans[0].start, 0);
        assert_eq!(message_spans[1].start, message_spans[0].len);
        let total_lines = ui.get_prewrapped_lines_cached(80).len();
        assert_eq!(
            message_spans[1].start + message_spans[1].len,
            total_lines,
            "spliced last message span should match cached line count"
        );

        ui.set_inline_images_enabled(false);
        let metadata = ui.get_prewrapped_span_metadata_cached(80);
        assert!(metadata
            .iter()
            .flatten()
            .all(|kind| kind.image_meta().is_none()));
    }

    #[test]
    fn images_of_a_user_message_are_its_own() {
        use crate::core::message::{Message, TranscriptRole};
        use crate::utils::test_utils::test_png_attachment;

        let mut ui = UiState::new_basic(Theme::dark_default(), true, true, None);
        let own = test_png_attachment(16, 16);
        let message = Message::new(TranscriptRole::User, "look");
        ui.messages.push_back(message.with_images(vec![own]));
        let reply = Message::new(TranscriptRole::Assistant, "here");
        let images = vec![test_png_attachment(8, 8), test_png_attachment(4, 4)];
        ui.messages.push_back(reply.with_images(images));

        assert_eq!(ui.images_of_message(0).len(), 1);
        assert_eq!(ui.images_of_message(1).len(), 2);
    }

    #[test]
    fn assistant_turn_images_include_tool_result_images_within_turn() {
        use crate::core::message::{Message, TranscriptRole};
        use crate::utils::test_utils::test_png_attachment;

        let mut ui = UiState::new_basic(Theme::dark_default(), true, true, None);
        let first = test_png_attachment(16, 16);
        let second = test_png_attachment(32, 16);
        let third = test_png_attachment(8, 8);
        ui.messages
            .push_back(Message::new(TranscriptRole::User, "draw"));
        ui.messages
            .push_back(Message::new(TranscriptRole::Assistant, "calling tool"));
        ui.messages
            .push_back(Message::new(TranscriptRole::ToolCall, "run_prompt"));
        ui.messages.push_back(
            Message::tool_result("done").with_images(vec![first.clone(), second.clone()]),
        );
        ui.messages
            .push_back(Message::new(TranscriptRole::Assistant, "here you go"));
        ui.messages
            .push_back(Message::new(TranscriptRole::User, "again"));
        ui.messages.push_back(
            Message::new(TranscriptRole::Assistant, "next").with_images(vec![third.clone()]),
        );

        assert_eq!(ui.assistant_turn_image_count(1), 2);
        assert_eq!(ui.assistant_turn_image_count(4), 2);
        let images = ui.assistant_turn_images(4);
        assert_eq!(images.len(), 2);
        assert_eq!(images[0].data, first.data);
        assert_eq!(images[1].data, second.data);
        assert_eq!(ui.assistant_turn_image_count(6), 1);
        assert_eq!(ui.assistant_turn_image_count(0), 0);
        assert!(ui.assistant_turn_images(0).is_empty());
    }
}

#[derive(Debug, Clone)]
pub(crate) struct PrewrapCache {
    width: u16,
    markdown_enabled: bool,
    syntax_enabled: bool,
    theme_sig: u64,
    messages_len: usize,
    last_msg_hash: u64,
    ends_with_tool: bool,
    pub(crate) lines: Vec<Line<'static>>,
    pub(crate) span_metadata: Vec<Vec<SpanKind>>,
    pub(crate) message_spans: Vec<crate::ui::layout::MessageLineSpan>,
    last_start: usize,
    last_len: usize,
}

fn splice_last_message_layout(
    cache: &mut PrewrapCache,
    layout: crate::ui::layout::Layout,
    last_msg_hash: u64,
) {
    let start = cache.last_start;
    let mut new_lines: Vec<Line<'static>> = Vec::with_capacity(start + layout.lines.len());
    new_lines.extend_from_slice(&cache.lines[..start]);
    new_lines.extend_from_slice(&layout.lines);
    cache.lines = new_lines;

    // Find the maximum existing block index in the cache
    let mut max_existing_block_index = None;
    for line_meta in &cache.span_metadata[..start] {
        for kind in line_meta {
            if let Some(meta) = kind.code_block_meta() {
                max_existing_block_index = Some(
                    max_existing_block_index
                        .map(|max: usize| max.max(meta.block_index()))
                        .unwrap_or(meta.block_index()),
                );
            }
        }
    }

    // Renumber block indices in the new message to be globally unique
    let mut new_message_metadata = layout.span_metadata;
    if let Some(max_idx) = max_existing_block_index {
        let offset = max_idx + 1;

        for line_meta in &mut new_message_metadata {
            for kind in line_meta {
                if let SpanKind::CodeBlock(ref mut meta) = kind {
                    meta.set_block_index(meta.block_index() + offset);
                }
            }
        }
    }

    let max_existing_image_placement = cache.span_metadata[..start]
        .iter()
        .flatten()
        .filter_map(|kind| kind.image_meta())
        .map(|meta| meta.placement_id())
        .max();
    if let Some(offset) = max_existing_image_placement {
        for line_meta in &mut new_message_metadata {
            for kind in line_meta {
                if let SpanKind::Image(ref mut meta) = kind {
                    *meta = meta.with_placement_id(meta.placement_id().saturating_add(offset));
                }
            }
        }
    }

    let mut new_meta: Vec<Vec<SpanKind>> = Vec::with_capacity(start + new_message_metadata.len());
    new_meta.extend_from_slice(&cache.span_metadata[..start]);
    new_meta.extend_from_slice(&new_message_metadata);
    cache.span_metadata = new_meta;

    let last_span = layout.message_spans.last().cloned().unwrap_or_default();
    cache.last_start = start;
    cache.last_len = last_span.len;
    if cache.message_spans.is_empty() {
        cache
            .message_spans
            .push(crate::ui::layout::MessageLineSpan {
                start,
                len: layout.lines.len(),
            });
    } else {
        let replacement = crate::ui::layout::MessageLineSpan {
            start,
            len: last_span.len,
        };
        if let Some(last) = cache.message_spans.last_mut() {
            *last = replacement;
        }
    }
    cache.last_msg_hash = last_msg_hash;
}

fn hash_last_message(messages: &VecDeque<Message>) -> u64 {
    use std::collections::hash_map::DefaultHasher;
    use std::hash::{Hash, Hasher};
    let mut h = DefaultHasher::new();
    if let Some(m) = messages.back() {
        m.role.hash(&mut h);
        m.content.hash(&mut h);
        m.images.hash(&mut h);
    }
    h.finish()
}

fn compute_theme_signature(theme: &crate::ui::theme::Theme) -> u64 {
    use std::collections::hash_map::DefaultHasher;
    use std::hash::{Hash, Hasher};
    let mut h = DefaultHasher::new();
    format!("{:?}", theme.background_color).hash(&mut h);
    format!("{:?}", theme.md_codeblock_bg_color()).hash(&mut h);
    format!("{:?}", theme.user_text_style).hash(&mut h);
    format!("{:?}", theme.assistant_text_style).hash(&mut h);
    format!("{:?}", theme.app_message_style(AppMessageKind::Info)).hash(&mut h);
    format!("{:?}", theme.app_message_style(AppMessageKind::Warning)).hash(&mut h);
    format!("{:?}", theme.app_message_style(AppMessageKind::Error)).hash(&mut h);
    format!("{:?}", theme.app_message_style(AppMessageKind::Log)).hash(&mut h);
    h.finish()
}

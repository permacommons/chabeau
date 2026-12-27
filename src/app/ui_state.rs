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
//! - Input and textarea representations are kept in sync through
//!   `sync_input_from_textarea` and setter helpers.
//!
//! # Call flow entrypoints
//! Event-loop handlers dispatch actions that eventually invoke transition methods
//! here (for example, mode/focus changes and stream lifecycle updates). These
//! transitions drive the next render pass directly; command emission is handled
//! by `actions` reducers rather than this module.

use super::input_edit::UndoSteps;
use crate::core::attachments::Attachment;
use crate::core::config::data::Config;
use crate::core::image::ImageAttachment;
use crate::core::message::{AppMessageKind, Message, TranscriptRole};
use crate::core::text_wrapping::{TextWrapper, WrapConfig, WrappedCursorLayout};
use crate::core::user_attachments::UserAttachment;
use crate::mcp::tools::McpToolHint;
use crate::ui::span::SpanKind;
use crate::ui::theme::Theme;
use ratatui::prelude::Size;
use ratatui::text::Line;
use ratatui_textarea::{CursorMove, TextArea};
use std::collections::VecDeque;
use std::ops::Range;
use std::sync::Arc;
use std::time::Instant;
use unicode_segmentation::UnicodeSegmentation;

/// Background activity being performed in the UI.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActivityKind {
    /// Streaming a chat response from the API.
    ChatStream,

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
    pub args_summary: String,
    pub raw_arguments: String,
    pub batch_index: usize,
    pub hint: Option<McpToolHint>,
}

/// Serializable MCP tool permission request captured from stream actions.
#[derive(Debug, Clone)]
pub struct ToolPromptRequest {
    pub server_id: String,
    pub server_name: String,
    pub tool_name: String,
    pub display_name: Option<String>,
    pub args_summary: String,
    pub raw_arguments: String,
    pub batch_index: usize,
    pub hint: Option<McpToolHint>,
}

/// Descriptor for one MCP prompt argument collected interactively.
#[derive(Debug, Clone)]
pub struct McpPromptArgument {
    pub name: String,
    pub title: Option<String>,
    pub description: Option<String>,
    pub required: bool,
}

/// Interactive MCP prompt argument collection session.
#[derive(Debug, Clone)]
pub struct McpPromptInput {
    pub server_id: String,
    pub server_name: String,
    pub prompt_name: String,
    pub pending_args: Vec<McpPromptArgument>,
    pub collected: std::collections::HashMap<String, String>,
    pub next_index: usize,
}

/// Target message type for edit-select operations.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EditSelectTarget {
    /// Select a user message for editing.
    User,

    /// Select an assistant message for editing.
    Assistant,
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
        /// Whether selecting user or assistant messages.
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

    /// Prompting for MCP prompt arguments.
    McpPromptInput(McpPromptInput),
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

#[derive(Debug, Clone)]
struct InputLayoutCache {
    width: usize,
    revision: u64,
    layout: Arc<WrappedCursorLayout>,
}

/// Unsent input set aside while a prompt or message edit uses the input area.
#[derive(Debug, Clone)]
struct StashedDraft {
    textarea: TextArea<'static>,
    undo_steps: UndoSteps,
    editing_assistant_message: bool,
}

/// A question to answer before quitting with an unsaved conversation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExitPrompt {
    /// Ctrl+D: save the session first?
    Save,
    /// Ctrl+C: press it again to quit without saving.
    ConfirmDiscard,
}

/// Root UI state consumed by renderers and mutated by action reducers.
#[derive(Debug, Clone)]
pub struct UiState {
    pub messages: VecDeque<Message>,
    input: String,
    input_cursor_position: usize,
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
    textarea: TextArea<'static>,
    pub(super) undo_steps: UndoSteps,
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
    pub input_cursor_preferred_column: Option<usize>,
    editing_assistant_message: bool,
    stashed_drafts: Vec<StashedDraft>,
    input_layout_cache: Option<InputLayoutCache>,
    input_revision: u64,
    /// The cursor rests at the end of a split line rather than the start of the
    /// next one; both share an index.
    input_cursor_at_line_end: bool,
    /// Text last copied or cut from the input.
    input_clipboard: String,
    /// Ctrl+G was pressed and the next key selects an input command.
    pub input_command_pending: bool,
    /// Files that placeholders in unsent text can refer to.
    pub(super) attachments: Vec<UserAttachment>,
    /// The status that reports attached files, and their placeholders.
    pub(super) attached_status: Option<(String, Vec<String>)>,
    /// The status about a failed request, until it is sent again.
    retry_status: Option<String>,
}

/// Edits kept for undo. Typing records one per character.
const INPUT_UNDO_LIMIT: usize = 10_000;

fn new_textarea(lines: Vec<String>) -> TextArea<'static> {
    let mut textarea = TextArea::from(lines);
    textarea.set_max_histories(INPUT_UNDO_LIMIT);
    textarea
}

/// Vertical movement direction for wrapped-input cursor navigation.
#[derive(Debug, Clone, Copy)]
pub enum VerticalCursorDirection {
    Up,
    Down,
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
                | UiMode::McpPromptInput(_)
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

    pub fn is_transcript_focused(&self) -> bool {
        self.focus == UiFocus::Transcript
    }

    fn bump_input_revision(&mut self) {
        self.input_revision = self.input_revision.wrapping_add(1);
        self.input_layout_cache = None;
        self.clear_outdated_attached_status();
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

    pub fn selected_user_message_index(&self) -> Option<usize> {
        match self.mode {
            UiMode::EditSelect {
                selected_index,
                target: EditSelectTarget::User,
            } => Some(selected_index),
            _ => None,
        }
    }

    pub fn set_selected_user_message_index(&mut self, index: usize) {
        if let UiMode::EditSelect {
            selected_index,
            target: EditSelectTarget::User,
        } = &mut self.mode
        {
            *selected_index = index;
        }
    }

    pub fn selected_assistant_message_index(&self) -> Option<usize> {
        match self.mode {
            UiMode::EditSelect {
                selected_index,
                target: EditSelectTarget::Assistant,
            } => Some(selected_index),
            _ => None,
        }
    }

    pub fn set_selected_assistant_message_index(&mut self, index: usize) {
        if let UiMode::EditSelect {
            selected_index,
            target: EditSelectTarget::Assistant,
        } = &mut self.mode
        {
            *selected_index = index;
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

    fn last_message_index_with_role(&self, role: TranscriptRole) -> Option<usize> {
        self.messages
            .iter()
            .enumerate()
            .rev()
            .find(|(_, m)| m.role == role)
            .map(|(i, _)| i)
    }

    fn prev_message_index_with_role(
        &self,
        role: TranscriptRole,
        from_index: usize,
    ) -> Option<usize> {
        if from_index == 0 {
            return None;
        }

        self.messages
            .iter()
            .enumerate()
            .take(from_index)
            .rev()
            .find(|(_, m)| m.role == role)
            .map(|(i, _)| i)
    }

    fn next_message_index_with_role(
        &self,
        role: TranscriptRole,
        from_index: usize,
    ) -> Option<usize> {
        self.messages
            .iter()
            .enumerate()
            .skip(from_index + 1)
            .find(|(_, m)| m.role == role)
            .map(|(i, _)| i)
    }

    fn first_message_index_with_role(&self, role: TranscriptRole) -> Option<usize> {
        self.messages
            .iter()
            .enumerate()
            .find(|(_, m)| m.role == role)
            .map(|(i, _)| i)
    }

    pub fn last_user_message_index(&self) -> Option<usize> {
        self.last_message_index_with_role(TranscriptRole::User)
    }

    pub fn prev_user_message_index(&self, from_index: usize) -> Option<usize> {
        self.prev_message_index_with_role(TranscriptRole::User, from_index)
    }

    pub fn next_user_message_index(&self, from_index: usize) -> Option<usize> {
        self.next_message_index_with_role(TranscriptRole::User, from_index)
    }

    pub fn first_user_message_index(&self) -> Option<usize> {
        self.first_message_index_with_role(TranscriptRole::User)
    }

    pub fn last_assistant_message_index(&self) -> Option<usize> {
        self.last_message_index_with_role(TranscriptRole::Assistant)
    }

    pub fn prev_assistant_message_index(&self, from_index: usize) -> Option<usize> {
        self.prev_message_index_with_role(TranscriptRole::Assistant, from_index)
    }

    pub fn next_assistant_message_index(&self, from_index: usize) -> Option<usize> {
        self.next_message_index_with_role(TranscriptRole::Assistant, from_index)
    }

    pub fn first_assistant_message_index(&self) -> Option<usize> {
        self.first_message_index_with_role(TranscriptRole::Assistant)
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
    pub fn enter_edit_select_mode(&mut self, target: EditSelectTarget) {
        let start_index = match target {
            EditSelectTarget::User => self.last_user_message_index(),
            EditSelectTarget::Assistant => self.last_assistant_message_index(),
        };

        if let Some(idx) = start_index {
            self.focus_transcript();
            self.set_mode(UiMode::EditSelect {
                selected_index: idx,
                target,
            });
        }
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
            Some(ActivityKind::ChatStream | ActivityKind::Thinking | ActivityKind::ImageGeneration)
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
            input: String::new(),
            input_cursor_position: 0,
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
            textarea: new_textarea(Vec::new()),
            undo_steps: UndoSteps::default(),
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
            input_cursor_preferred_column: None,
            editing_assistant_message: false,
            stashed_drafts: Vec::new(),
            input_layout_cache: None,
            input_revision: 0,
            input_cursor_at_line_end: false,
            input_clipboard: String::new(),
            input_command_pending: false,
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

    pub(crate) fn configure_textarea(&mut self) {
        let textarea_style = self
            .theme
            .input_text_style
            .patch(ratatui::style::Style::default().bg(self.theme.background_color));
        self.textarea.set_style(textarea_style);
        self.textarea
            .set_cursor_style(self.theme.input_cursor_style);
        self.textarea
            .set_cursor_line_style(self.theme.input_cursor_line_style);
    }

    pub fn get_input_text(&self) -> &str {
        &self.input
    }

    pub fn get_input_cursor_position(&self) -> usize {
        self.input_cursor_position
    }

    pub fn get_textarea_cursor(&self) -> (usize, usize) {
        let cursor = self.textarea.cursor();
        (cursor.0, cursor.1)
    }

    pub fn get_textarea_line_count(&self) -> usize {
        self.textarea.lines().len()
    }

    pub fn get_textarea_line_len(&self, row: usize) -> usize {
        self.textarea
            .lines()
            .get(row)
            .map(|l| l.chars().count())
            .unwrap_or(0)
    }

    pub fn set_cursor_position(&mut self, pos: usize) {
        self.jump_cursor_to_position(pos);
        self.input_cursor_preferred_column = None;
    }

    pub fn set_input_text(&mut self, text: String) {
        self.editing_assistant_message = false;
        self.input = text;
        let lines: Vec<String> = if self.input.is_empty() {
            Vec::new()
        } else {
            self.input.split('\n').map(|s| s.to_string()).collect()
        };
        self.textarea = new_textarea(lines);
        self.undo_steps = UndoSteps::default();
        self.input_cursor_at_line_end = false;
        self.input_cursor_position = self.input.chars().count();
        self.input_cursor_preferred_column = None;
        self.textarea.move_cursor(CursorMove::Bottom);
        self.textarea.move_cursor(CursorMove::End);
        self.configure_textarea();
        self.bump_input_revision();
    }

    pub fn set_input_text_with_cursor(&mut self, text: String, cursor_pos: usize) {
        self.set_input_text(text);
        self.jump_cursor_to_position(cursor_pos);
        self.input_cursor_preferred_column = None;
    }

    /// Moves the cursor to an index in the whole input, extending the selection
    /// when one was started.
    fn jump_cursor_to_position(&mut self, cursor_pos: usize) {
        let mut row = 0;
        let mut col = cursor_pos;
        let lines = self.textarea.lines();
        for (index, line) in lines.iter().enumerate() {
            let len = line.chars().count();
            row = index;
            if col <= len {
                break;
            }
            if index + 1 == lines.len() {
                col = len;
            } else {
                col -= len + 1;
            }
        }

        // `Jump` takes 16-bit coordinates, so step over whatever they can't reach.
        let near_row = row.min(usize::from(u16::MAX));
        let near_col = if near_row < row {
            0
        } else {
            col.min(usize::from(u16::MAX))
        };
        self.textarea
            .move_cursor(CursorMove::Jump(near_row as u16, near_col as u16));
        for _ in near_row..row {
            self.textarea.move_cursor(CursorMove::Down);
        }
        for _ in near_col..col {
            self.textarea.move_cursor(CursorMove::Forward);
        }
        self.sync_input_from_textarea();
    }

    /// Cursor index and byte offset in the input for a textarea row and column.
    fn input_offsets(&self, (row, col): (usize, usize)) -> (usize, usize) {
        let mut chars = 0;
        let mut bytes = 0;
        for line in &self.textarea.lines()[..row] {
            chars += line.chars().count() + 1;
            bytes += line.len() + 1;
        }
        let before_cursor = self.textarea.lines()[row].chars().take(col);
        (
            chars + col,
            bytes + before_cursor.map(char::len_utf8).sum::<usize>(),
        )
    }

    /// The nearest grapheme boundary before or after the cursor. A placeholder
    /// counts as one grapheme.
    pub fn adjacent_grapheme_boundary(&self, forward: bool) -> usize {
        let (row, col) = self.get_textarea_cursor();
        let position = self.input_cursor_position;
        if let Some(position) = self.position_past_placeholder(position, forward) {
            return position;
        }
        let lines = self.textarea.lines();
        let line_start = position - col;

        let mut start = 0;
        for grapheme in lines[row].graphemes(true) {
            let end = start + grapheme.chars().count();
            if forward && end > col {
                return line_start + end;
            }
            if !forward && end >= col {
                return if col == 0 {
                    position.saturating_sub(1)
                } else {
                    line_start + start
                };
            }
            start = end;
        }

        if forward {
            position + usize::from(row + 1 < lines.len())
        } else {
            position.saturating_sub(1)
        }
    }

    /// Starts selecting from the cursor unless a selection is already under way.
    pub fn start_input_selection(&mut self) {
        if !self.textarea.is_selecting() {
            self.textarea.start_selection();
        }
    }

    pub fn clear_input_selection(&mut self) {
        self.textarea.cancel_selection();
    }

    fn selection_offsets(&self) -> Option<((usize, usize), (usize, usize))> {
        let (start, end) = self.textarea.selection_range()?;
        (start != end).then(|| (self.input_offsets(start), self.input_offsets(end)))
    }

    /// The selected cursor indices, if any text is selected.
    pub fn input_selection(&self) -> Option<Range<usize>> {
        self.selection_offsets().map(|(start, end)| start.0..end.0)
    }

    /// The selected byte range of the input text, if any text is selected.
    pub fn input_selection_bytes(&self) -> Option<Range<usize>> {
        self.selection_offsets().map(|(start, end)| start.1..end.1)
    }

    pub fn delete_input_selection(&mut self) {
        let selected = self.input_selection().is_some();
        self.apply_textarea_edit(|ta| {
            if selected {
                ta.delete_char();
            }
            ta.cancel_selection();
        });
    }

    pub fn select_all_input(&mut self) {
        self.clear_input_selection();
        self.set_cursor_position(0);
        self.start_input_selection();
        self.set_cursor_position(usize::MAX);
    }

    /// Takes the selected text for pasting later and returns it. Copying drops the
    /// selection, and cutting also deletes the text.
    pub fn take_input_selection(&mut self, cut: bool) -> Option<String> {
        let text = self.input[self.input_selection_bytes()?].to_string();
        self.input_clipboard = text.clone();
        if cut {
            self.delete_input_selection();
        } else {
            self.clear_input_selection();
        }
        Some(text)
    }

    /// Inserts the text last copied or cut from the input. Returns whether there
    /// was any.
    pub fn paste_input_clipboard(&mut self) -> bool {
        if self.input_clipboard.is_empty() {
            return false;
        }
        let text = self.input_clipboard.clone();
        self.insert_input_text(&text);
        true
    }

    pub fn clear_input(&mut self) {
        self.set_input_text(String::new());
    }

    /// Sets aside unsent input before the input area is reused. Drafts nest, so a
    /// prompt opened during a message edit returns to that edit first.
    pub fn stash_draft(&mut self) {
        if self.input.is_empty() {
            return;
        }
        self.clear_input_selection();
        self.stashed_drafts.push(StashedDraft {
            textarea: self.textarea.clone(),
            undo_steps: self.undo_steps.clone(),
            editing_assistant_message: self.editing_assistant_message,
        });
    }

    /// Ends the current use of the input: brings back the most recently stashed
    /// draft with its cursor and undo history, or clears the input.
    pub fn finish_input(&mut self) {
        let Some(draft) = self.stashed_drafts.pop() else {
            self.clear_input();
            return;
        };
        self.textarea = draft.textarea;
        self.undo_steps = draft.undo_steps;
        self.editing_assistant_message = draft.editing_assistant_message;
        self.input_cursor_preferred_column = None;
        self.configure_textarea();
        self.sync_input_from_textarea();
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

    pub fn sync_input_from_textarea(&mut self) {
        let new_input = self.textarea.lines().join("\n");
        self.input_cursor_position = self.input_offsets(self.get_textarea_cursor()).0;
        self.input_cursor_at_line_end = false;
        if new_input != self.input {
            self.input = new_input;
            self.bump_input_revision();
        }
    }

    pub fn calculate_input_area_height(&mut self, width: u16) -> u16 {
        let wrapped_lines = self.input_layout(width).line_count();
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
        let height = usize::from(input_area_height.max(1));
        let line_count = self.input_layout(terminal_width).line_count();
        let (cursor_line, _) = self.input_cursor_coordinates(terminal_width);

        self.input_scroll_offset = self
            .input_scroll_offset
            .clamp((cursor_line + 1).saturating_sub(height), cursor_line)
            .min(line_count.saturating_sub(height));
    }

    /// Runs a text area operation that moves the cursor or makes a single edit,
    /// and records the edit as an undo step.
    pub fn apply_textarea_edit<F>(&mut self, f: F)
    where
        F: FnOnce(&mut TextArea<'static>),
    {
        let revision = self.input_revision;
        self.update_textarea(f);
        if self.input_revision != revision {
            self.undo_steps.record();
        }
    }

    pub(super) fn update_textarea<F>(&mut self, f: F)
    where
        F: FnOnce(&mut TextArea<'static>),
    {
        let previous = self.input_cursor_position;
        f(&mut self.textarea);
        self.sync_input_from_textarea();
        let position = self.position_outside_placeholder(self.input_cursor_position, previous);
        if position != self.input_cursor_position {
            self.jump_cursor_to_position(position);
        }
        self.input_cursor_preferred_column = None;
    }

    /// The input as it would be after an edit.
    pub(super) fn input_after(&self, edit: impl FnOnce(&mut TextArea<'static>)) -> String {
        let mut textarea = self.textarea.clone();
        edit(&mut textarea);
        textarea.lines().join("\n")
    }

    /// The wrapped input at a terminal width, computed once per text and width.
    pub fn input_layout(&mut self, terminal_width: u16) -> Arc<WrappedCursorLayout> {
        // Borders, the focus indicator with its spacer, and a one-column right margin.
        let width = usize::from(terminal_width.saturating_sub(5));

        if let Some(cache) = &self.input_layout_cache {
            if cache.width == width && cache.revision == self.input_revision {
                return Arc::clone(&cache.layout);
            }
        }

        let layout = Arc::new(TextWrapper::cursor_layout(
            &self.input,
            &WrapConfig::new(width),
        ));
        self.input_layout_cache = Some(InputLayoutCache {
            width,
            revision: self.input_revision,
            layout: Arc::clone(&layout),
        });
        layout
    }

    /// Visual line and column of the input cursor.
    pub fn input_cursor_coordinates(&mut self, terminal_width: u16) -> (usize, usize) {
        self.input_layout(terminal_width)
            .cursor_coordinates(self.input_cursor_position, self.input_cursor_at_line_end)
    }

    /// Moves the cursor within the wrapped input and returns whether it changed place.
    fn place_input_cursor(&mut self, index: usize, at_line_end: bool, column: usize) -> bool {
        let before = (self.input_cursor_position, self.input_cursor_at_line_end);
        let target = index;
        let index = self.position_outside_placeholder(target, before.0);
        let at_line_end = at_line_end && index == target;
        self.jump_cursor_to_position(index);
        self.input_cursor_at_line_end = at_line_end;
        self.input_cursor_preferred_column = Some(column);
        before != (index, at_line_end)
    }

    pub fn move_cursor_in_wrapped_input(
        &mut self,
        terminal_width: u16,
        direction: VerticalCursorDirection,
    ) -> bool {
        let layout = self.input_layout(terminal_width);
        let (line, col) = self.input_cursor_coordinates(terminal_width);
        let desired_col = self.input_cursor_preferred_column.unwrap_or(col);
        self.input_cursor_preferred_column = Some(desired_col);

        let target_line = match direction {
            VerticalCursorDirection::Up => line.checked_sub(1),
            VerticalCursorDirection::Down => Some(line + 1),
        };
        let Some((index, at_line_end)) =
            target_line.and_then(|line| layout.find_position_on_line(line, desired_col))
        else {
            return false;
        };
        self.place_input_cursor(index, at_line_end, desired_col)
    }

    pub fn move_cursor_page_in_wrapped_input(
        &mut self,
        terminal_width: u16,
        direction: VerticalCursorDirection,
        steps: usize,
    ) -> bool {
        let mut moved = false;
        for _ in 0..steps {
            if self.move_cursor_in_wrapped_input(terminal_width, direction) {
                moved = true;
            } else {
                break;
            }
        }

        moved
    }

    pub fn move_cursor_to_visual_line_start(&mut self, terminal_width: u16) -> bool {
        let layout = self.input_layout(terminal_width);
        let (line, _) = self.input_cursor_coordinates(terminal_width);
        let start = layout.lines()[line].chars.start;
        self.place_input_cursor(start, false, 0)
    }

    pub fn move_cursor_to_visual_line_end(&mut self, terminal_width: u16) -> bool {
        let layout = self.input_layout(terminal_width);
        let (line, _) = self.input_cursor_coordinates(terminal_width);
        let line = &layout.lines()[line];
        self.place_input_cursor(line.chars.end, line.continues, line.width)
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

    pub fn mcp_prompt_input(&self) -> Option<&McpPromptInput> {
        if let UiMode::McpPromptInput(ref prompt) = self.mode {
            Some(prompt)
        } else {
            None
        }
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
        self.focus_transcript();
        self.pulse_start = Instant::now();
        self.set_mode(UiMode::ToolPrompt(ToolPrompt {
            server_id: request.server_id,
            server_name: request.server_name,
            tool_name: request.tool_name,
            display_name: request.display_name,
            args_summary: request.args_summary,
            raw_arguments: request.raw_arguments,
            batch_index: request.batch_index,
            hint: request.hint,
        }));
    }

    pub fn start_mcp_prompt_input(&mut self, prompt: McpPromptInput) {
        self.focus_input();
        if self.mcp_prompt_input().is_none() {
            self.stash_draft();
        }
        self.set_mode(UiMode::McpPromptInput(prompt));
        self.clear_input();
    }

    pub fn cancel_tool_prompt(&mut self) {
        if let UiMode::ToolPrompt(_) = self.mode {
            self.set_mode(UiMode::Typing);
        }
        self.focus_input();
    }

    pub fn cancel_mcp_prompt_input(&mut self) {
        if let UiMode::McpPromptInput(_) = self.mode {
            self.set_mode(UiMode::Typing);
        }
        self.finish_input();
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
                    only_last_changed = true;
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

    #[test]
    fn undo_stops_cleanly_when_the_oldest_edits_are_gone() {
        use crate::app::InputEdit;

        let mut ui = UiState::new_basic(Theme::dark_default(), true, true, None);
        ui.textarea.set_max_histories(10);
        for c in "one two three four".chars() {
            ui.apply_input_edit(InputEdit::Insert(c), 80);
        }

        // The last 10 edits cover " four" and "three", but not the space before it.
        for expected in ["one two three", "one two ", "one two "] {
            ui.apply_input_edit(InputEdit::Undo, 80);
            assert_eq!(ui.get_input_text(), expected);
        }
        for _ in 0..5 {
            ui.apply_input_edit(InputEdit::Redo, 80);
        }
        assert_eq!(ui.get_input_text(), "one two three four");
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
                    *meta = crate::ui::span::CodeBlockMeta::new(
                        meta.language().map(String::from),
                        meta.block_index() + offset,
                    );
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

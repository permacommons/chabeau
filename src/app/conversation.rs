//! Conversation-state reducer for transcript and stream session updates.
//!
//! # Ownership boundary
//! This module owns mutation of transcript-oriented state by coordinating
//! [`SessionContext`] and [`UiState`]. It delegates provider transport,
//! background task spawning, and command routing to higher-level app actions.
//!
//! # Main structures and invariants
//! [`ConversationController`] is a short-lived façade used by `App` to apply one
//! logical conversation mutation at a time.
//! Invariants maintained here include trailing-assistant-placeholder behavior,
//! retry/refine bookkeeping, and synchronization between `current_response` and
//! assistant transcript entries.
//!
//! # Call flow entrypoints
//! Action reducers call into this controller when handling input submit, stream
//! chunk append, retry/refine, cancellation, and finalization. The controller
//! mutates in-memory state and returns API message lists or stream tokens needed
//! by reducers that later dispatch [`super::actions::AppCommand`] values.

use super::{
    session::generate_id, session::PendingToolCall, session::SessionContext,
    ui_state::ActivityKind, ui_state::UiState,
};
use crate::api::neutral::{fallback_call_id, Replay};
use crate::character::card::CharacterCard;
use crate::core::config::data::McpToolPayloadRetention;
use crate::core::image::ImageAttachment;
use crate::core::message::{AppMessageKind, Message, TranscriptRole};
use crate::core::tool_history::{
    is_recall, unique_call_id, RecallOutcome, RecallRecord, Retention, ToolCallRecord, ToolEntry,
    ToolResultRecord, ToolRounds,
};
use crate::ui::scroll::ScrollCalculator;
use crate::utils::text::{collapse_whitespace, truncate_chars};
use serde_json::Value;
use std::time::Instant;
use tokio_util::sync::CancellationToken;

/// Coordinator that mutates transcript/session state for one app tick.
pub struct ConversationController<'a> {
    session: &'a mut SessionContext,
    ui: &'a mut UiState,
    persona_manager: &'a crate::core::persona::PersonaManager,
    preset_manager: &'a crate::core::preset::PresetManager,
    mcp: Option<&'a crate::mcp::client::McpClientManager>,
}

impl<'a> ConversationController<'a> {
    /// Creates a reducer view over app session and UI state.
    pub fn new(
        session: &'a mut SessionContext,
        ui: &'a mut UiState,
        persona_manager: &'a crate::core::persona::PersonaManager,
        preset_manager: &'a crate::core::preset::PresetManager,
    ) -> Self {
        Self {
            session,
            ui,
            persona_manager,
            preset_manager,
            mcp: None,
        }
    }

    /// Applies the servers' settings for how long tool results stay in requests.
    pub fn with_mcp(mut self, mcp: &'a crate::mcp::client::McpClientManager) -> Self {
        self.mcp = Some(mcp);
        self
    }

    fn tool_retention(&self, server_id: &str) -> Retention {
        let Some(server) = self.mcp.and_then(|mcp| mcp.server(server_id)) else {
            return Retention::CurrentTurn;
        };
        match server.config.tool_payloads() {
            McpToolPayloadRetention::Turn => Retention::CurrentTurn,
            McpToolPayloadRetention::Window => Retention::Last(server.config.tool_payload_window()),
            McpToolPayloadRetention::All => Retention::All,
        }
    }

    /// Apply persona modifications to a system prompt
    /// Returns the modified prompt if a persona is active, otherwise returns the original
    fn apply_persona_to_system_prompt(&self, base_prompt: &str, char_name: Option<&str>) -> String {
        self.persona_manager
            .get_modified_system_prompt(base_prompt, char_name)
    }

    fn apply_preset_to_messages(&self, messages: &mut Vec<crate::api::ChatMessage>) {
        let char_name = self
            .session
            .get_character()
            .map(|character| character.data.name.as_str());
        self.preset_manager
            .apply_to_messages(messages, self.persona_manager, char_name);
    }

    fn character_greeting_text(&self) -> Option<String> {
        let character = self.session.get_character()?;
        let user_name = self
            .persona_manager
            .get_active_persona()
            .map(|p| p.display_name.as_str());
        let char_name = Some(character.data.name.as_str());
        let greeting = character.get_greeting_with_substitutions(user_name, char_name);

        if greeting.trim().is_empty() {
            None
        } else {
            Some(greeting)
        }
    }

    /// Display character greeting if not yet shown
    pub fn show_character_greeting_if_needed(&mut self) {
        if self.session.is_image_mode() {
            return;
        }
        if self.session.should_show_greeting() {
            if let Some(greeting) = self.character_greeting_text() {
                self.interrupt_response();
                let greeting_message = Message::new(TranscriptRole::Assistant, greeting);
                self.ui.messages.push_back(greeting_message);
                self.session.mark_greeting_shown();
            }
        }
    }

    pub fn clear_transcript(&mut self) {
        self.interrupt_response();
        self.ui.messages.clear();
        self.ui.invalidate_prewrap_cache();

        self.forget_response_state();
        self.session.has_received_assistant_message = false;
        self.session.character_greeting_shown = false;
        self.session.usage = None;
        self.ui.thinking.clear();
        self.session.tool_pipeline.reset();

        // Saving what comes next must not overwrite the cleared conversation.
        self.session.session_id = generate_id();
        self.session.conversation_key = generate_id();
        self.session.saved_attachments = Default::default();
        self.session.saved_conversation = None;
    }

    /// Forgets the response that Ctrl+R or a refine would work on, which belongs to
    /// the conversation being replaced.
    pub fn forget_response_state(&mut self) {
        self.ui.current_response.clear();
        self.session.active_assistant_message_index = None;
        self.session.retrying_message_index = None;
        self.session.is_refining = false;
        self.session.original_refining_content = None;
        self.session.last_refine_prompt = None;
    }

    pub fn remove_trailing_empty_assistant_messages(&mut self) {
        let mut removed = false;

        while let Some(last_message) = self.ui.messages.back() {
            if last_message.is_assistant() && last_message.is_empty_for_history() {
                self.ui.messages.pop_back();
                removed = true;
            } else {
                break;
            }
        }

        if removed {
            if let Some(index) = self.session.retrying_message_index {
                if index >= self.ui.messages.len() {
                    self.session.retrying_message_index = None;
                }
            }
        }
    }

    fn assemble_api_messages<'m, I>(
        &self,
        history: I,
        additional_system_prompt: Option<String>,
    ) -> Vec<crate::api::ChatMessage>
    where
        I: Iterator<Item = &'m Message>,
    {
        let mut api_messages = Vec::new();

        let character = self.session.get_character();

        let base_system_prompt = if let Some(character) = character {
            let user_name = self
                .persona_manager
                .get_active_persona()
                .map(|p| p.display_name.as_str());
            let char_name = Some(character.data.name.as_str());
            character.build_system_prompt_with_substitutions(user_name, char_name)
        } else {
            "".to_string()
        };

        let char_name = character.map(|c| c.data.name.as_str());
        let modified_system_prompt =
            self.apply_persona_to_system_prompt(&base_system_prompt, char_name);

        let mut final_system_prompt = modified_system_prompt;
        if let Some(additional) = additional_system_prompt {
            if !final_system_prompt.is_empty() {
                final_system_prompt.push_str("\n\n");
            }
            final_system_prompt.push_str(&additional);
        }

        if !final_system_prompt.is_empty() {
            api_messages.push(crate::api::ChatMessage::system(final_system_prompt));
        }

        let history: Vec<&Message> = history.collect();
        let mut history = history.as_slice();
        if let Some(index) = history
            .iter()
            .rposition(|m| m.is_user() && m.checkpoint.is_some())
        {
            history = &history[index..];
            let checkpoint = history[0].checkpoint.as_ref().unwrap();
            // Strict chat templates require a user turn before the assistant summary.
            api_messages.push(crate::api::ChatMessage::user(
                "Summarize the earlier conversation for context.",
            ));
            api_messages.push(crate::api::ChatMessage::assistant(checkpoint.context()));
        }
        let mut tool_rounds = ToolRounds::new(history, &self.session.provider_name, |server| {
            self.tool_retention(server)
        });
        for msg in history {
            if let Some(entry) = msg.tool.as_deref() {
                tool_rounds.add(entry, &mut api_messages);
                continue;
            }
            if msg.is_assistant() && msg.is_empty_for_history() {
                continue;
            }

            if let Some(role) = msg.role.to_api_role() {
                tool_rounds.end_round(&mut api_messages);
                let content =
                    if msg.is_assistant() && msg.content.trim().is_empty() && msg.has_images() {
                        "[Image]".to_string()
                    } else {
                        msg.text_with_files()
                    };
                let images = if msg.is_user() {
                    msg.images.clone()
                } else {
                    Vec::new()
                };
                let mut message = crate::api::ChatMessage::new(role, content).with_images(images);
                message.media.clone_from(&msg.media);
                api_messages.push(message);
            }
        }
        tool_rounds.finish(&mut api_messages);

        if let Some(character) = character {
            if let Some(message) = self.post_history_system_message(character) {
                api_messages.push(message);
            }
        }

        self.apply_preset_to_messages(&mut api_messages);

        api_messages
    }

    pub fn api_messages_from_history(&self) -> Vec<crate::api::ChatMessage> {
        self.assemble_api_messages(self.ui.messages.iter(), None)
    }

    pub fn add_message(&mut self, message: Message) {
        self.ui.messages.push_back(message);
    }

    pub fn add_user_message(&mut self, content: String) -> Vec<crate::api::ChatMessage> {
        self.clear_status();

        self.remove_trailing_empty_assistant_messages();

        let attachments = self.ui.take_attachments(&content);
        let user_message =
            Message::new(TranscriptRole::User, content.clone()).with_attachments(attachments);

        let user_display_name = self.persona_manager.get_display_name();
        if let Err(e) = self
            .session
            .logging
            .log_message(&format!("{user_display_name}: {content}"))
        {
            self.add_app_message(
                AppMessageKind::Warning,
                format!(
                    "Logging error: {}. Conversation will continue but may not be saved.",
                    e
                ),
            );
        }

        self.ui.messages.push_back(user_message);

        let assistant_message = Message::new(TranscriptRole::Assistant, String::new());
        self.ui.messages.push_back(assistant_message);
        self.ui.current_response.clear();
        self.session.active_assistant_message_index =
            Some(self.ui.messages.len().saturating_sub(1));

        self.session.retrying_message_index = None;
        self.session.original_refining_content = None;

        let history_len = self.ui.messages.len().saturating_sub(1);
        self.assemble_api_messages(self.ui.messages.iter().take(history_len), None)
    }

    pub fn add_assistant_placeholder(&mut self) {
        let assistant_message = Message::new(TranscriptRole::Assistant, String::new());
        self.ui.messages.push_back(assistant_message);
        self.ui.current_response.clear();
        self.session.active_assistant_message_index =
            Some(self.ui.messages.len().saturating_sub(1));

        self.session.retrying_message_index = None;
        self.session.original_refining_content = None;
        self.session.is_refining = false;
        self.session.has_received_assistant_message = false;
    }

    pub fn add_app_message(&mut self, kind: AppMessageKind, content: String) {
        // Log app/log messages to the file
        if kind == AppMessageKind::Log {
            if let Err(e) = self.session.logging.log_message(&format!("## {}", content)) {
                // Can't call add_app_message recursively for Log type, so add warning directly
                let warning = Message::app(
                    AppMessageKind::Warning,
                    format!("Logging error: {}. Log file may be incomplete.", e),
                );
                self.ui.messages.push_back(warning);
            }
        }

        let message = Message::app(kind, content);
        self.ui.messages.push_back(message);
    }

    /// Adds the output of something the user asked for. A response in progress is
    /// interrupted first, because its text has to stay in one message.
    pub fn add_command_output(&mut self, kind: AppMessageKind, content: String) {
        self.interrupt_response();
        self.add_app_message(kind, content);
    }

    pub fn take_pending_tool_calls(&mut self) -> Vec<(u32, PendingToolCall)> {
        if self.session.tool_pipeline.pending_tool_calls.is_empty() {
            return Vec::new();
        }

        let has_assistant_content =
            !self.ui.current_response.trim().is_empty() || self.active_response_has_images();
        if !has_assistant_content {
            self.remove_trailing_empty_assistant_messages();
        }

        let pending_map = std::mem::take(&mut self.session.tool_pipeline.pending_tool_calls);
        let mut pending: Vec<(u32, PendingToolCall)> = pending_map.into_iter().collect();
        // Replayed Anthropic blocks contain the ids, which are unique already.
        let ids_are_fixed = matches!(
            self.session.tool_pipeline.replay,
            Some(Replay::AnthropicBlocks(_))
        );

        for (index, tool_call) in pending.iter_mut() {
            let mut id = tool_call
                .id
                .take()
                .unwrap_or_else(|| fallback_call_id(*index));
            if !ids_are_fixed {
                let unique = unique_call_id(id.clone(), &self.ui.messages);
                if let Some(replay) = &mut self.session.tool_pipeline.replay {
                    replay.rename_call(&id, &unique);
                }
                id = unique;
            }
            tool_call.id = Some(id.clone());
            let arguments = tool_call.arguments.trim();
            let is_execute_command = tool_call.name.as_deref().is_some_and(|name| {
                name.eq_ignore_ascii_case(crate::core::builtin_tools::EXECUTE_COMMAND_TOOL)
            });
            let summary = if is_execute_command {
                (!arguments.is_empty()).then(|| arguments.to_string())
            } else {
                summarize_tool_call_arguments(arguments)
            };
            let content = match (tool_call.name.as_deref(), summary.as_deref()) {
                (Some(name), Some(summary)) => format!("{name} | Arguments: {summary}"),
                (Some(name), None) => name.to_string(),
                (None, Some(summary)) => format!("Arguments: {summary}"),
                (None, None) => "Unknown tool call".to_string(),
            };
            let record = ToolCallRecord {
                id,
                name: tool_call
                    .name
                    .clone()
                    .unwrap_or_else(|| "unknown".to_string()),
                arguments: arguments.to_string(),
                provider: self.session.provider_name.clone(),
            };
            let entry = if is_recall(&record.name) {
                ToolEntry::Recall(RecallRecord {
                    call: record,
                    outcome: None,
                })
            } else {
                ToolEntry::Call(record)
            };
            let message = Message::tool_call(content).with_tool(entry);
            self.ui.messages.push_back(message);
        }

        pending
    }

    pub fn clear_pending_tool_calls(&mut self) {
        self.session.tool_pipeline.pending_tool_calls.clear();
    }

    pub fn finish_recall(&mut self, id: &str, outcome: RecallOutcome) {
        let messages = self.ui.messages.iter_mut().rev();
        let mut entries = messages.filter_map(|message| message.tool.as_deref_mut());
        let recall = entries.find_map(|entry| match entry {
            ToolEntry::Recall(recall) if recall.call.id == id => Some(recall),
            _ => None,
        });
        if let Some(recall) = recall {
            recall.outcome = Some(outcome);
            self.ui.invalidate_prewrap_cache();
        }
    }

    pub fn add_tool_result(&mut self, result: ToolResultRecord, images: Vec<ImageAttachment>) {
        self.ui.messages.push_back(
            Message::tool_result(result.title())
                .with_images(images)
                .with_tool(ToolEntry::Result(result)),
        );
    }

    /// Removes the tool calls that followed an answer which is being replaced.
    fn remove_tool_messages_after(&mut self, index: usize) {
        let mut position = index + 1;
        while let Some(message) = self.ui.messages.get(position) {
            if message.is_user() {
                break;
            }
            if message.role.is_tool() {
                self.ui.messages.remove(position);
            } else {
                position += 1;
            }
        }
        self.ui.invalidate_prewrap_cache();
    }

    pub fn set_status<S: Into<String>>(&mut self, s: S) {
        self.ui.status = Some(s.into());
        self.ui.status_set_at = Some(Instant::now());
    }

    pub fn clear_status(&mut self) {
        self.ui.status = None;
        self.ui.status_set_at = None;
    }

    pub fn append_to_response(
        &mut self,
        content: &str,
        available_height: u16,
        terminal_width: u16,
    ) {
        let is_first_refine_chunk = self.session.is_refining;
        if is_first_refine_chunk {
            self.session.is_refining = false; // consume the flag
        }

        if let Some(retry_index) = self.session.retrying_message_index {
            if let Some(msg) = self.ui.messages.get_mut(retry_index) {
                if msg.is_assistant() {
                    if is_first_refine_chunk {
                        msg.content.clear();
                        msg.images.clear();
                    }
                    msg.content.push_str(content);
                }
            }
        } else if let Some(last_msg) = self.ui.messages.back_mut() {
            if last_msg.is_assistant() {
                last_msg.content.push_str(content);
            }
        }

        self.ui.current_response.push_str(content);

        if !content.is_empty() {
            self.session.has_received_assistant_message = true;
        }

        // Delegate scroll math to the centralized helper
        self.update_scroll_position(available_height, terminal_width);
    }

    pub fn prepare_image_retry(
        &mut self,
        available_height: u16,
        terminal_width: u16,
    ) -> Option<(String, Vec<ImageAttachment>)> {
        let (user_idx, prompt, images) = self
            .ui
            .messages
            .iter()
            .enumerate()
            .rev()
            .find(|(_, msg)| msg.is_user() && !msg.content.trim().is_empty())
            .map(|(index, msg)| (index, msg.text_with_files(), msg.images.clone()))?;
        let assistant_idx = self
            .ui
            .messages
            .iter()
            .enumerate()
            .skip(user_idx + 1)
            .rev()
            .find(|(_, msg)| msg.is_assistant())
            .map(|(index, _)| index);
        let target_idx = match assistant_idx {
            Some(index) => {
                if let Some(msg) = self.ui.messages.get_mut(index) {
                    msg.content.clear();
                    msg.images.clear();
                }
                index
            }
            None => {
                self.ui
                    .messages
                    .push_back(Message::new(TranscriptRole::Assistant, String::new()));
                self.ui.messages.len().saturating_sub(1)
            }
        };

        self.ui.current_response.clear();
        self.session.retrying_message_index = Some(target_idx);
        self.session.active_assistant_message_index = Some(target_idx);
        self.session.is_refining = false;
        self.session.original_refining_content = None;
        self.ui.scroll_offset =
            self.calculate_scroll_to_message(user_idx, terminal_width, available_height);
        self.ui.auto_scroll = true;
        Some((prompt, images))
    }

    pub fn append_image_to_response(
        &mut self,
        image: ImageAttachment,
        available_height: u16,
        terminal_width: u16,
    ) {
        let is_first_refine_chunk = self.session.is_refining;
        if is_first_refine_chunk {
            self.session.is_refining = false;
        }

        if let Some(retry_index) = self.session.retrying_message_index {
            if let Some(msg) = self.ui.messages.get_mut(retry_index) {
                if msg.is_assistant() {
                    if is_first_refine_chunk {
                        msg.content.clear();
                        msg.images.clear();
                    }
                    msg.images.push(image);
                }
            }
        } else if let Some(last_msg) = self.ui.messages.back_mut() {
            if last_msg.is_assistant() {
                last_msg.images.push(image);
            }
        }

        self.session.has_received_assistant_message = true;
        self.update_scroll_position(available_height, terminal_width);
    }

    pub fn update_scroll_position(&mut self, available_height: u16, terminal_width: u16) {
        if self.ui.auto_scroll {
            self.ui.scroll_offset = self
                .ui
                .calculate_max_scroll_offset(available_height, terminal_width);
        }
    }

    pub fn calculate_scroll_to_message(
        &self,
        message_index: usize,
        terminal_width: u16,
        available_height: u16,
    ) -> usize {
        ScrollCalculator::calculate_scroll_to_message_with_flags_and_inline_images(
            &self.ui.messages,
            &self.ui.theme,
            self.ui.markdown_enabled,
            self.ui.syntax_enabled,
            message_index,
            terminal_width,
            available_height,
            self.ui.inline_images_enabled,
        )
    }

    pub fn scroll_index_into_view(&mut self, index: usize, term_width: u16, term_height: u16) {
        let input_area_height = self
            .ui
            .calculate_input_area_height(self.ui.input_width(term_width));
        let available_height = self.calculate_available_height(term_height, input_area_height);
        let message_spans = self.ui.get_prewrapped_message_spans_cached(term_width);
        let end_line = message_spans
            .get(index)
            .map(|span| span.start.saturating_add(span.len))
            .unwrap_or(0);
        self.ui.scroll_offset = end_line.saturating_sub(usize::from(available_height));
    }

    pub fn calculate_available_height(&self, term_height: u16, input_area_height: u16) -> u16 {
        term_height
            .saturating_sub(input_area_height + 2)
            .saturating_sub(1)
    }

    pub fn finalize_response(&mut self) {
        let has_images = self.active_response_has_images();
        if !self.ui.current_response.is_empty() || has_images {
            // If this was a retry/refine, rewrite log excluding the message being retried
            // This happens lazily (only after successful API response) to avoid data loss
            if let Some(retry_index) = self.session.retrying_message_index {
                let user_display_name = self.persona_manager.get_display_name();
                self.session.logging.rewrite_log_skip_index(
                    &self.ui.messages,
                    &user_display_name,
                    Some(retry_index),
                );
            }

            // Then log the new response
            let logged_content = if self.ui.current_response.is_empty() {
                "[Image]"
            } else {
                self.ui.current_response.as_str()
            };
            if let Err(e) = self.session.logging.log_message(logged_content) {
                self.add_app_message(
                    AppMessageKind::Warning,
                    format!("Logging error: {}. Response may not be saved to log.", e),
                );
            }
        }

        if self.session.original_refining_content.is_none() {
            self.session.retrying_message_index = None;
        }
        self.session.is_refining = false;
        self.ui.current_response.clear();
    }

    fn active_response_has_images(&self) -> bool {
        self.session
            .active_assistant_message_index
            .and_then(|index| self.ui.messages.get(index))
            .is_some_and(Message::has_images)
    }

    /// Removes the message at `index` and everything after it, along with any
    /// work in progress. Results that are still on their way are dropped.
    pub fn cut_history(&mut self, index: usize) {
        self.cancel_current_stream();
        self.session.current_stream_id += 1;
        self.session.tool_pipeline.reset();
        self.session.active_assistant_message_index = self
            .session
            .active_assistant_message_index
            .filter(|active| *active < index);
        self.session.retrying_message_index = None;
        self.session.original_refining_content = None;
        self.session.is_refining = false;

        self.ui.messages.truncate(index);
        self.ui.current_response.clear();
        self.ui.invalidate_prewrap_cache();
        let user_display_name = self.persona_manager.get_display_name();
        self.session
            .logging
            .rewrite_log(&self.ui.messages, &user_display_name);
    }

    /// Stops the response in progress, if any, and keeps what has arrived so far.
    /// Results that are still on their way are dropped.
    pub fn interrupt_response(&mut self) {
        // While a message waits for MCP servers, there is no response yet.
        let active = self.ui.is_streaming || self.session.stream_cancel_token.is_some();
        if !active || self.session.mcp_init.deferred_message.is_some() {
            return;
        }
        self.cancel_current_stream();
        self.ui.end_activity(ActivityKind::McpOperation);
        self.ui.end_activity(ActivityKind::BuiltinOperation);
        self.session.current_stream_id += 1;
        self.session.tool_pipeline.reset();
        self.ui.current_response.clear();
        self.remove_trailing_empty_assistant_messages();
    }

    pub fn cancel_current_stream(&mut self) {
        if let Some(token) = &self.session.stream_cancel_token {
            token.cancel();
        }
        if self.ui.activity_kind() == Some(super::ActivityKind::Compaction) {
            self.set_status("Compaction cancelled.");
        }
        self.session.stream_cancel_token = None;
        self.ui.tool_questions.clear();
        self.ui.end_streaming();
        self.ui.stream_interrupted = true;
    }

    pub fn start_new_stream(&mut self) -> (CancellationToken, u64) {
        self.cancel_current_stream();
        self.session.tool_pipeline.reset();
        self.session.usage = None;
        self.ui.thinking.clear();
        self.session.mcp_tools_enabled = false;

        let request = self.begin_request();
        self.ui.begin_streaming();
        request
    }

    pub(super) fn begin_request(&mut self) -> (CancellationToken, u64) {
        self.session.current_stream_id += 1;
        let token = CancellationToken::new();
        self.session.stream_cancel_token = Some(token.clone());
        (token, self.session.current_stream_id)
    }

    pub fn start_new_image_generation(&mut self) -> (CancellationToken, u64) {
        self.cancel_current_stream();
        self.session.tool_pipeline.reset();
        self.session.mcp_tools_enabled = false;

        let request = self.begin_request();
        self.ui.begin_image_generation();
        request
    }

    pub fn prepare_retry(
        &mut self,
        available_height: u16,
        terminal_width: u16,
    ) -> Option<Vec<crate::api::ChatMessage>> {
        if !self.can_retry() {
            return None;
        }

        if self.session.original_refining_content.is_some() {
            if let Some(last_prompt) = self.session.last_refine_prompt.clone() {
                return self.prepare_refine(last_prompt, available_height, terminal_width, true);
            }
        }

        self.session.last_retry_time = Instant::now();

        if let Some(retry_index) = self.session.retrying_message_index {
            if retry_index < self.ui.messages.len() {
                self.session.active_assistant_message_index = Some(retry_index);
                self.remove_tool_messages_after(retry_index);
                if !self.session.has_received_assistant_message {
                    if let Some(greeting) = self.character_greeting_text() {
                        if let Some(msg) = self.ui.messages.get_mut(retry_index) {
                            if msg.is_assistant() {
                                msg.content = greeting;
                                msg.images.clear();
                                self.ui.current_response.clear();
                                self.session.retrying_message_index = None;
                                return None;
                            }
                        }
                    }
                }

                if let Some(msg) = self.ui.messages.get_mut(retry_index) {
                    if msg.is_assistant() {
                        msg.content.clear();
                        msg.images.clear();
                        self.ui.current_response.clear();
                    }
                }
            }
        } else {
            let index = self
                .ui
                .messages
                .iter()
                .rposition(|msg| msg.is_assistant() && !msg.is_empty_for_history())?;

            if !self.session.has_received_assistant_message {
                if let Some(greeting) = self.character_greeting_text() {
                    if let Some(msg) = self.ui.messages.get_mut(index) {
                        if msg.is_assistant() {
                            msg.content = greeting;
                            msg.images.clear();
                            self.ui.current_response.clear();
                            self.session.retrying_message_index = None;
                            return None;
                        }
                    }
                }
            }

            self.session.retrying_message_index = Some(index);
            self.session.active_assistant_message_index = Some(index);
            self.remove_tool_messages_after(index);

            if let Some(msg) = self.ui.messages.get_mut(index) {
                msg.content.clear();
                msg.images.clear();
                self.ui.current_response.clear();
            }
        }

        if let Some(retry_index) = self.session.retrying_message_index {
            if retry_index > 0 {
                let user_message_index = retry_index - 1;
                self.ui.scroll_offset = self.calculate_scroll_to_message(
                    user_message_index,
                    terminal_width,
                    available_height,
                );
            } else {
                self.ui.scroll_offset = 0;
            }
        }

        self.ui.auto_scroll = true;

        let retry_index = self.session.retrying_message_index?;

        let api_messages =
            self.assemble_api_messages(self.ui.messages.iter().take(retry_index), None);

        Some(api_messages)
    }

    fn post_history_system_message(
        &self,
        character: &CharacterCard,
    ) -> Option<crate::api::ChatMessage> {
        // Apply persona substitutions to post-history instructions
        let user_name = self
            .persona_manager
            .get_active_persona()
            .map(|p| p.display_name.as_str());
        let char_name = Some(character.data.name.as_str());

        character
            .get_post_history_instructions_with_substitutions(user_name, char_name)
            .and_then(|instructions| {
                let trimmed = instructions.trim();
                if trimmed.is_empty() {
                    None
                } else {
                    Some(crate::api::ChatMessage::system(instructions))
                }
            })
    }

    pub fn can_retry(&self) -> bool {
        self.ui
            .messages
            .iter()
            .any(|msg| msg.is_assistant() && !msg.is_empty_for_history())
    }

    pub fn prepare_refine(
        &mut self,
        prompt: String,
        available_height: u16,
        terminal_width: u16,
        use_original: bool,
    ) -> Option<Vec<crate::api::ChatMessage>> {
        if !self.can_retry() {
            return None;
        }

        self.session.last_retry_time = Instant::now();
        self.session.is_refining = true;

        if self.session.retrying_message_index.is_none() {
            let mut target_index = None;
            for (i, msg) in self.ui.messages.iter().enumerate().rev() {
                if msg.is_assistant() && !msg.is_empty_for_history() {
                    target_index = Some(i);
                    break;
                }
            }
            self.session.retrying_message_index = target_index;
        }

        if !use_original {
            self.session.original_refining_content = None;
            self.session.last_refine_prompt = Some(prompt.clone());
        }

        if self.session.original_refining_content.is_none() {
            if let Some(index) = self.session.retrying_message_index {
                if let Some(msg) = self.ui.messages.get(index) {
                    self.session.original_refining_content = Some(msg.content.clone());
                }
            }
        }

        if let Some(retry_index) = self.session.retrying_message_index {
            self.session.active_assistant_message_index = Some(retry_index);
            if retry_index > 0 {
                let user_message_index = retry_index - 1;
                self.ui.scroll_offset = self.calculate_scroll_to_message(
                    user_message_index,
                    terminal_width,
                    available_height,
                );
            } else {
                self.ui.scroll_offset = 0;
            }
            self.ui.auto_scroll = true;

            let mut history_for_api: Vec<Message> = self
                .ui
                .messages
                .iter()
                .take(retry_index + 1)
                .cloned()
                .collect();

            if use_original {
                if let Some(original_content) = &self.session.original_refining_content {
                    if let Some(last_msg) = history_for_api.last_mut() {
                        if last_msg.is_assistant() {
                            last_msg.content = original_content.clone();
                        }
                    }
                }
            }

            let instructions = self.session.refine_instructions.clone();
            let prefix = self.session.refine_prefix.as_str();
            let mut api_messages =
                self.assemble_api_messages(history_for_api.iter(), Some(instructions));
            api_messages.push(crate::api::ChatMessage::user(format!(
                "{} {}",
                prefix, prompt
            )));
            Some(api_messages)
        } else {
            None
        }
    }
}

fn summarize_tool_call_arguments(raw: &str) -> Option<String> {
    if raw.is_empty() {
        return None;
    }

    let summary = match serde_json::from_str::<Value>(raw) {
        Ok(Value::Object(map)) => {
            let mut parts = Vec::new();
            for (key, value) in map.iter() {
                let value_summary = summarize_tool_call_value(value);
                parts.push(format!("{key}={value_summary}"));
            }
            parts.join(", ")
        }
        Ok(Value::Array(items)) => abbreviate_tool_call_value(
            &serde_json::to_string(&items).unwrap_or_else(|_| "[]".into()),
        ),
        Ok(Value::String(value)) => {
            abbreviate_tool_call_value(&serde_json::to_string(&value).unwrap_or(value))
        }
        Ok(Value::Number(value)) => value.to_string(),
        Ok(Value::Bool(value)) => value.to_string(),
        Ok(Value::Null) => "null".to_string(),
        Err(_) => abbreviate_tool_call_value(&collapse_whitespace(raw)),
    };

    let summary = collapse_whitespace(&summary);
    if summary.is_empty() {
        None
    } else {
        Some(summary)
    }
}

fn summarize_tool_call_value(value: &Value) -> String {
    let summary = match value {
        Value::String(value) => serde_json::to_string(value).unwrap_or_else(|_| value.clone()),
        Value::Number(value) => value.to_string(),
        Value::Bool(value) => value.to_string(),
        Value::Null => "null".to_string(),
        Value::Array(items) => serde_json::to_string(items).unwrap_or_else(|_| "[]".into()),
        Value::Object(map) => serde_json::to_string(map).unwrap_or_else(|_| "{}".into()),
    };
    abbreviate_tool_call_value(&summary)
}

fn abbreviate_tool_call_value(value: &str) -> String {
    const TOOL_CALL_VALUE_LIMIT: usize = 100;
    truncate_chars(value, TOOL_CALL_VALUE_LIMIT)
}

#[cfg(test)]
#[path = "conversation_tests.rs"]
mod tests;

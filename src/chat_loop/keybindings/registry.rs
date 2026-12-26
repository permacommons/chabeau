//! Mode-aware keybinding registry system
//!
//! This module provides the core registry system for handling keybindings
//! in a mode-aware manner, including types, registry, and builder.

use crate::app::ui_state::UiMode;
use crate::app::AppActionDispatcher;
use crate::chat_loop::{AppHandle, KeyLoopAction};
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use std::collections::HashMap;

// ============================================================================
// Types and Traits
// ============================================================================

/// Result of handling a key event
#[derive(Debug, Clone, PartialEq)]
pub enum KeyResult {
    /// Key was handled and should continue the loop
    Continue,
    /// Key was handled and should exit the loop
    Exit,
    /// Key requested an external-editor terminal handoff
    LaunchExternalEditor,
    /// Key was handled (generic)
    Handled,
    /// Key was not handled by this handler
    NotHandled,
}

impl From<KeyLoopAction> for KeyResult {
    fn from(action: KeyLoopAction) -> Self {
        match action {
            KeyLoopAction::Continue => KeyResult::Continue,
            KeyLoopAction::Break => KeyResult::Exit,
        }
    }
}

impl From<bool> for KeyResult {
    fn from(handled: bool) -> Self {
        if handled {
            KeyResult::Handled
        } else {
            KeyResult::NotHandled
        }
    }
}

/// Trait for keybinding handlers
#[async_trait::async_trait]
pub trait KeyHandler: Send + Sync {
    /// Handle a key event
    async fn handle(
        &self,
        app: &AppHandle,
        dispatcher: &AppActionDispatcher,
        key: &KeyEvent,
        term_width: u16,
        term_height: u16,
    ) -> KeyResult;
}

/// Execution context shared across key handlers.
pub struct KeyExecutionContext<'a> {
    pub app: &'a AppHandle,
    pub dispatcher: &'a AppActionDispatcher,
}

/// Terminal/layout context for handling a single key event.
#[derive(Debug, Clone, Copy)]
pub struct KeyHandlingContext {
    pub term_width: u16,
    pub term_height: u16,
}

/// Pattern for matching key events
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct KeyPattern {
    pub code: KeyCode,
    pub modifiers: KeyModifiers,
}

impl KeyPattern {
    pub fn simple(code: KeyCode) -> Self {
        Self {
            code,
            modifiers: KeyModifiers::NONE,
        }
    }

    pub fn ctrl(code: KeyCode) -> Self {
        Self {
            code,
            modifiers: KeyModifiers::CONTROL,
        }
    }

    pub fn with_modifiers(code: KeyCode, modifiers: KeyModifiers) -> Self {
        Self { code, modifiers }
    }

    /// Match any key (catch-all for mode-specific handlers)
    pub fn any() -> Self {
        Self {
            code: KeyCode::Null,          // Special marker for any key
            modifiers: KeyModifiers::ALT, // Use ALT as a marker for "any"
        }
    }

    pub fn matches(&self, key: &KeyEvent) -> bool {
        // Handle special patterns
        if self.code == KeyCode::Null && self.modifiers == KeyModifiers::ALT {
            // "any" pattern matches everything (for mode-specific catch-all handlers)
            return true;
        }

        // Normal exact pattern matching
        self.code == key.code && self.modifiers == key.modifiers
    }
}

impl From<&KeyEvent> for KeyPattern {
    fn from(key: &KeyEvent) -> Self {
        Self {
            code: key.code,
            modifiers: key.modifiers,
        }
    }
}

// ============================================================================
// Context and Registry
// ============================================================================

/// Context for mode-aware key handling
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum KeyContext {
    /// Normal typing mode
    Typing,
    /// Edit select mode (selecting messages to edit)
    EditSelect,
    /// Block select mode (selecting code blocks)
    BlockSelect,
    /// In-place edit mode
    InPlaceEdit,
    /// File prompt mode
    FilePrompt,
    /// Tool permission prompt mode
    ToolPrompt,
    /// MCP prompt argument input
    McpPromptInput,
    /// Picker is open (model/theme selection)
    Picker,
    /// A form is open on top of everything else
    Form,
}

impl KeyContext {
    /// Contexts where keys can edit the input.
    pub const TEXT_INPUT: [Self; 4] = [
        Self::Typing,
        Self::InPlaceEdit,
        Self::FilePrompt,
        Self::McpPromptInput,
    ];

    /// Whether unhandled keys in this context edit the input.
    pub fn accepts_text(&self) -> bool {
        Self::TEXT_INPUT.contains(self)
    }

    /// Convert from UiMode to KeyContext
    pub fn from_ui_mode(ui_mode: &UiMode, picker_open: bool) -> Self {
        if picker_open {
            return KeyContext::Picker;
        }

        match ui_mode {
            UiMode::Typing => KeyContext::Typing,
            UiMode::EditSelect { .. } => KeyContext::EditSelect,
            UiMode::BlockSelect { .. } => KeyContext::BlockSelect,
            UiMode::InPlaceEdit { .. } => KeyContext::InPlaceEdit,
            UiMode::FilePrompt(_) => KeyContext::FilePrompt,
            UiMode::ToolPrompt(_) => KeyContext::ToolPrompt,
            UiMode::McpPromptInput(_) => KeyContext::McpPromptInput,
        }
    }
}

/// Mode-aware keybinding registry
pub struct ModeAwareRegistry {
    /// Handlers organized by context and key pattern
    handlers: HashMap<KeyContext, HashMap<KeyPattern, Box<dyn KeyHandler>>>,
}

impl ModeAwareRegistry {
    pub fn new() -> Self {
        Self {
            handlers: HashMap::new(),
        }
    }

    /// Register a handler for a specific context
    pub fn register_for_context(
        &mut self,
        context: KeyContext,
        pattern: KeyPattern,
        handler: Box<dyn KeyHandler>,
    ) {
        self.handlers
            .entry(context)
            .or_default()
            .insert(pattern, handler);
    }

    /// Handle a key event in the given context
    pub async fn handle_key_event(
        &self,
        key: &KeyEvent,
        context: KeyContext,
        execution: KeyExecutionContext<'_>,
        handling: KeyHandlingContext,
    ) -> KeyResult {
        // First try context-specific handlers (they have priority)
        if let Some(context_handlers) = self.handlers.get(&context) {
            // First pass: try exact matches (non-wildcard patterns)
            for (pattern, handler) in context_handlers {
                if pattern.matches(key) && !is_wildcard_pattern(pattern) {
                    let result = handler
                        .handle(
                            execution.app,
                            execution.dispatcher,
                            key,
                            handling.term_width,
                            handling.term_height,
                        )
                        .await;
                    // Only return if the handler actually handled the key
                    if result != KeyResult::NotHandled {
                        return result;
                    }
                }
            }

            // Second pass: try wildcard patterns (any(), any_char())
            for (pattern, handler) in context_handlers {
                if pattern.matches(key) && is_wildcard_pattern(pattern) {
                    let result = handler
                        .handle(
                            execution.app,
                            execution.dispatcher,
                            key,
                            handling.term_width,
                            handling.term_height,
                        )
                        .await;
                    // Only return if the handler actually handled the key
                    if result != KeyResult::NotHandled {
                        return result;
                    }
                    // If handler returned NotHandled, continue to try other handlers
                }
            }
        }

        KeyResult::NotHandled
    }
}

/// Helper function to detect wildcard patterns that should have lower priority
fn is_wildcard_pattern(pattern: &KeyPattern) -> bool {
    // Wildcard patterns use KeyCode::Null as a marker
    pattern.code == KeyCode::Null
}

impl Default for ModeAwareRegistry {
    fn default() -> Self {
        Self::new()
    }
}

// ============================================================================
// Builder
// ============================================================================

/// Builder for creating a fully configured mode-aware registry
pub struct ModeAwareBuilder {
    registry: ModeAwareRegistry,
}

impl ModeAwareBuilder {
    pub fn new() -> Self {
        Self {
            registry: ModeAwareRegistry::new(),
        }
    }

    /// Build the final registry
    pub fn build(self) -> ModeAwareRegistry {
        self.registry
    }

    /// Register a handler for a specific context
    pub fn register_for_context(
        mut self,
        context: KeyContext,
        pattern: KeyPattern,
        handler: Box<dyn KeyHandler>,
    ) -> Self {
        self.registry
            .register_for_context(context, pattern, handler);
        self
    }
}

impl Default for ModeAwareBuilder {
    fn default() -> Self {
        Self::new()
    }
}

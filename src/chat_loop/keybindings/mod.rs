//! Mode-aware keybinding system
//!
//! This module provides a mode-aware keybinding system that dispatches
//! key events based on the current UI mode.

pub mod handlers;
pub mod input_keys;
pub mod registry;

// Public exports
pub use crate::ui::input_edit::input_edit_for_key;
pub use handlers::{
    handle_exit_prompt_key, scroll_block_into_view, wrap_next_index, wrap_previous_index,
};
pub use input_keys::{key_focuses_input, InputCommand};
pub use registry::{
    KeyContext, KeyExecutionContext, KeyHandlingContext, KeyResult, ModeAwareRegistry,
};

/// Action to take in the main event loop
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyLoopAction {
    Continue,
    Break,
}

/// Build a complete mode-aware registry with all handlers
pub fn build_mode_aware_registry(
    stream_service: std::sync::Arc<crate::core::chat_stream::ChatStreamService>,
) -> ModeAwareRegistry {
    use handlers::*;
    use ratatui::crossterm::event::{KeyCode, KeyModifiers};
    use registry::{KeyContext, KeyPattern, ModeAwareBuilder};

    // These keys scroll the transcript when it has focus. Otherwise they fall
    // through to the input's own key map.
    let mut builder = ModeAwareBuilder::new();
    for context in KeyContext::TEXT_INPUT
        .into_iter()
        .chain([KeyContext::ToolPrompt])
    {
        for code in [
            KeyCode::Home,
            KeyCode::End,
            KeyCode::PageUp,
            KeyCode::PageDown,
        ] {
            builder = builder.register_for_context(
                context.clone(),
                KeyPattern::simple(code),
                Box::new(NavigationHandler),
            );
        }
        for code in [KeyCode::Up, KeyCode::Down, KeyCode::Left, KeyCode::Right] {
            for modifiers in [KeyModifiers::NONE, KeyModifiers::SHIFT] {
                builder = builder.register_for_context(
                    context.clone(),
                    KeyPattern::with_modifiers(code, modifiers),
                    Box::new(ArrowKeyHandler),
                );
            }
        }
    }

    builder
        // These handlers only work when NOT in picker mode
        .register_for_context(
            KeyContext::Typing,
            KeyPattern::simple(KeyCode::Esc),
            Box::new(EscapeHandler),
        )
        .register_for_context(
            KeyContext::BlockSelect,
            KeyPattern::simple(KeyCode::Esc),
            Box::new(EscapeHandler),
        )
        .register_for_context(
            KeyContext::InPlaceEdit,
            KeyPattern::simple(KeyCode::Esc),
            Box::new(EscapeHandler),
        )
        .register_for_context(
            KeyContext::FilePrompt,
            KeyPattern::simple(KeyCode::Esc),
            Box::new(EscapeHandler),
        )
        .register_for_context(
            KeyContext::McpPromptInput,
            KeyPattern::simple(KeyCode::Esc),
            Box::new(EscapeHandler),
        )
        .register_for_context(
            KeyContext::Typing,
            KeyPattern::ctrl(KeyCode::Char('l')),
            Box::new(CtrlLHandler),
        )
        .register_for_context(
            KeyContext::Typing,
            KeyPattern::ctrl(KeyCode::Char('o')),
            Box::new(CtrlOHandler),
        )
        .register_for_context(
            KeyContext::EditSelect,
            KeyPattern::ctrl(KeyCode::Char('l')),
            Box::new(CtrlLHandler),
        )
        .register_for_context(
            KeyContext::BlockSelect,
            KeyPattern::ctrl(KeyCode::Char('l')),
            Box::new(CtrlLHandler),
        )
        .register_for_context(
            KeyContext::Typing,
            KeyPattern::simple(KeyCode::F(4)),
            Box::new(F4Handler),
        )
        .register_for_context(
            KeyContext::InPlaceEdit,
            KeyPattern::simple(KeyCode::F(4)),
            Box::new(F4Handler),
        )
        .register_for_context(
            KeyContext::InPlaceEdit,
            KeyPattern::ctrl(KeyCode::Char('o')),
            Box::new(CtrlOHandler),
        )
        .register_for_context(
            KeyContext::EditSelect,
            KeyPattern::simple(KeyCode::F(4)),
            Box::new(F4Handler),
        )
        .register_for_context(
            KeyContext::BlockSelect,
            KeyPattern::simple(KeyCode::F(4)),
            Box::new(F4Handler),
        )
        .register_for_context(
            KeyContext::Typing,
            KeyPattern::ctrl(KeyCode::Char('d')),
            Box::new(CtrlDHandler),
        )
        .register_for_context(
            KeyContext::ToolPrompt,
            KeyPattern::ctrl(KeyCode::Char('o')),
            Box::new(CtrlOHandler),
        )
        .register_for_context(
            KeyContext::EditSelect,
            KeyPattern::ctrl(KeyCode::Char('d')),
            Box::new(CtrlDHandler),
        )
        .register_for_context(
            KeyContext::BlockSelect,
            KeyPattern::ctrl(KeyCode::Char('d')),
            Box::new(CtrlDHandler),
        )
        // Mode switching handlers
        .register_for_context(
            KeyContext::Typing,
            KeyPattern::ctrl(KeyCode::Char('b')),
            Box::new(CtrlBHandler),
        )
        .register_for_context(
            KeyContext::BlockSelect,
            KeyPattern::ctrl(KeyCode::Char('b')),
            Box::new(CtrlBHandler),
        )
        .register_for_context(
            KeyContext::Typing,
            KeyPattern::ctrl(KeyCode::Char('p')),
            Box::new(CtrlPHandler),
        )
        .register_for_context(
            KeyContext::EditSelect,
            KeyPattern::ctrl(KeyCode::Char('p')),
            Box::new(CtrlPHandler),
        )
        .register_for_context(
            KeyContext::Typing,
            KeyPattern::ctrl(KeyCode::Char('x')),
            Box::new(CtrlXHandler),
        )
        .register_for_context(
            KeyContext::EditSelect,
            KeyPattern::ctrl(KeyCode::Char('x')),
            Box::new(CtrlXHandler),
        )
        // Complex handlers that need dependencies
        .register_for_context(
            KeyContext::Typing,
            KeyPattern::ctrl(KeyCode::Char('j')),
            Box::new(CtrlJHandler {
                stream_service: stream_service.clone(),
            }),
        )
        .register_for_context(
            KeyContext::InPlaceEdit,
            KeyPattern::ctrl(KeyCode::Char('j')),
            Box::new(CtrlJHandler {
                stream_service: stream_service.clone(),
            }),
        )
        .register_for_context(
            KeyContext::Typing,
            KeyPattern::simple(KeyCode::Enter),
            Box::new(EnterHandler {
                stream_service: stream_service.clone(),
            }),
        )
        .register_for_context(
            KeyContext::Typing,
            KeyPattern::with_modifiers(KeyCode::Enter, KeyModifiers::ALT),
            Box::new(AltEnterHandler {
                stream_service: stream_service.clone(),
            }),
        )
        // Enter handlers for FilePrompt and InPlaceEdit modes
        .register_for_context(
            KeyContext::FilePrompt,
            KeyPattern::simple(KeyCode::Enter),
            Box::new(EnterHandler {
                stream_service: stream_service.clone(),
            }),
        )
        .register_for_context(
            KeyContext::McpPromptInput,
            KeyPattern::simple(KeyCode::Enter),
            Box::new(EnterHandler {
                stream_service: stream_service.clone(),
            }),
        )
        .register_for_context(
            KeyContext::FilePrompt,
            KeyPattern::with_modifiers(KeyCode::Enter, KeyModifiers::ALT),
            Box::new(AltEnterHandler {
                stream_service: stream_service.clone(),
            }),
        )
        .register_for_context(
            KeyContext::McpPromptInput,
            KeyPattern::with_modifiers(KeyCode::Enter, KeyModifiers::ALT),
            Box::new(AltEnterHandler {
                stream_service: stream_service.clone(),
            }),
        )
        .register_for_context(
            KeyContext::InPlaceEdit,
            KeyPattern::simple(KeyCode::Enter),
            Box::new(EnterHandler {
                stream_service: stream_service.clone(),
            }),
        )
        .register_for_context(
            KeyContext::InPlaceEdit,
            KeyPattern::with_modifiers(KeyCode::Enter, KeyModifiers::ALT),
            Box::new(AltEnterHandler {
                stream_service: stream_service.clone(),
            }),
        )
        .register_for_context(
            KeyContext::Typing,
            KeyPattern::ctrl(KeyCode::Char('r')),
            Box::new(CtrlRHandler),
        )
        .register_for_context(
            KeyContext::Typing,
            KeyPattern::ctrl(KeyCode::Char('n')),
            Box::new(CtrlNHandler),
        )
        .register_for_context(
            KeyContext::Typing,
            KeyPattern::ctrl(KeyCode::Char('t')),
            Box::new(CtrlTHandler),
        )
        // Mode-specific system handlers (must come before catch-all handlers)
        // Ctrl+C should work in all modes
        .register_for_context(
            KeyContext::Typing,
            KeyPattern::ctrl(KeyCode::Char('c')),
            Box::new(CtrlCHandler),
        )
        .register_for_context(
            KeyContext::Picker,
            KeyPattern::ctrl(KeyCode::Char('c')),
            Box::new(CtrlCHandler),
        )
        .register_for_context(
            KeyContext::EditSelect,
            KeyPattern::ctrl(KeyCode::Char('c')),
            Box::new(CtrlCHandler),
        )
        .register_for_context(
            KeyContext::BlockSelect,
            KeyPattern::ctrl(KeyCode::Char('c')),
            Box::new(CtrlCHandler),
        )
        .register_for_context(
            KeyContext::InPlaceEdit,
            KeyPattern::ctrl(KeyCode::Char('c')),
            Box::new(CtrlCHandler),
        )
        .register_for_context(
            KeyContext::FilePrompt,
            KeyPattern::ctrl(KeyCode::Char('c')),
            Box::new(CtrlCHandler),
        )
        .register_for_context(
            KeyContext::McpPromptInput,
            KeyPattern::ctrl(KeyCode::Char('c')),
            Box::new(CtrlCHandler),
        )
        .register_for_context(
            KeyContext::ToolPrompt,
            KeyPattern::ctrl(KeyCode::Char('c')),
            Box::new(CtrlCHandler),
        )
        .register_for_context(
            KeyContext::Form,
            KeyPattern::ctrl(KeyCode::Char('c')),
            Box::new(CtrlCHandler),
        )
        // Mode-specific catch-all handlers (register last)
        .register_for_context(KeyContext::Form, KeyPattern::any(), Box::new(FormHandler))
        .register_for_context(
            KeyContext::EditSelect,
            KeyPattern::any(),
            Box::new(EditSelectHandler),
        )
        .register_for_context(
            KeyContext::BlockSelect,
            KeyPattern::any(),
            Box::new(BlockSelectHandler),
        )
        .register_for_context(
            KeyContext::Picker,
            KeyPattern::any(),
            Box::new(PickerHandler),
        )
        .register_for_context(
            KeyContext::ToolPrompt,
            KeyPattern::any(),
            Box::new(ToolPromptDecisionHandler),
        )
        .build()
}

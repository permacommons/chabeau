//! Domain logic and stored data for Chabeau.
//!
//! This module covers configuration, provider and preset resolution, personas,
//! messages, saved sessions, streaming, and built-in tools.
//!
//! Key submodules include:
//! - [`chat_stream`]: streaming chat execution and incremental response flow.
//! - [`config`], [`providers`], and [`preset`]: model/provider settings and
//!   runtime defaults.
//! - [`mcp_auth`] and [`mcp_sampling`]: MCP-specific auth and sampling bridges.
//! - [`text_wrapping`] and [`message`]: shared message/text shaping utilities.
//!
//! Ownership boundary: nothing here knows about the application state in
//! [`crate::app`] or the terminal interface.

/// Shared tool name used to read back results of earlier MCP or built-in tool calls.
pub const INSTANT_RECALL_TOOL: &str = "chabeau_instant_recall";

pub mod attachments;
pub mod builtin_mcp;
pub mod builtin_oauth;
pub mod builtin_presets;
pub mod builtin_providers;
pub mod builtin_tools;
pub mod chat_stream;
pub mod compaction;
pub mod config;
pub mod export;
pub mod ids;
pub mod image;
pub mod image_generation;
pub mod input_support;
mod key_file;
pub mod keyring;
pub mod mcp_auth;
pub mod mcp_sampling;
pub mod message;
pub(crate) mod model_info;
pub mod oauth;
pub mod persona;
pub mod preset;
pub(crate) mod provider_quirks;
pub mod providers;
pub mod recall;
pub(crate) mod retry;
pub mod services;
pub mod session_store;
pub(crate) mod shared_selection;
pub mod text_wrapping;
pub mod tool_call;
pub mod tool_history;
pub mod usage;
pub mod user_attachments;

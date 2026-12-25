//! Chabeau is a terminal-first chatbot client for working with remote LLM APIs.
//!
//! The crate is organized around layers. Each may use the ones listed after it, which
//! a test enforces:
//! - [`cli`] parses arguments and runs subcommands or the interactive chat.
//! - [`chat_loop`] runs the event loop, handles keys, and draws the screen.
//! - [`app`] owns runtime state and the reducers that change it, and
//!   [`commands`] implements the slash commands that work on it.
//! - [`ui`] provides drawing primitives such as themes, Markdown, and layout.
//! - [`core`] holds domain logic: configuration, providers, messages, saved
//!   sessions, streaming, and built-in tools. [`api`] defines the model payloads
//!   and provider adapters, and [`mcp`] the Model Context Protocol client.
//!
//! Runtime entrypoints live in the binary crate (`src/main.rs`) and route
//! through [`crate::cli::main`].

pub mod api;
pub mod app;
pub mod auth;
pub mod character;
pub mod chat_loop;
pub mod cli;
pub mod commands;
pub mod core;
#[cfg(test)]
mod layering_tests;
pub mod mcp;
pub mod ui;
pub mod utils;

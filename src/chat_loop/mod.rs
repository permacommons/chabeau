//! Main chat event loop and UI rendering façade.
//!
//! This module exposes the public API for the chat UI while delegating the heavy
//! lifting to internal modules that handle lifecycle management, event polling, and
//! mode-specific behaviour.

pub(crate) mod compose;
mod event_loop;
mod event_reader;
mod executors;
mod inbox;
pub mod keybindings;
mod lifecycle;
pub mod modes;
mod palette;
pub(crate) mod renderer;
mod session_picker;
mod setup;
mod title;
mod tools_picker;

pub use event_loop::{run_chat, RunChatOptions};
pub use keybindings::KeyLoopAction;

use std::sync::Arc;

use tokio::sync::Mutex;

use crate::app::App;

#[derive(Clone)]
pub struct AppHandle {
    inner: Arc<Mutex<App>>,
}

impl AppHandle {
    pub fn new(inner: Arc<Mutex<App>>) -> Self {
        Self { inner }
    }

    pub async fn read<R>(&self, f: impl FnOnce(&App) -> R) -> R {
        let guard = self.inner.lock().await;
        f(&guard)
    }

    pub async fn update<R>(&self, f: impl FnOnce(&mut App) -> R) -> R {
        let mut guard = self.inner.lock().await;
        f(&mut guard)
    }
}

/// Draws the whole screen. For benches.
#[cfg(feature = "bench")]
pub use renderer::ui as draw_frame;

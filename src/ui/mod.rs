//! Drawing primitives for the terminal interface.
//!
//! Key submodules include:
//! - [`markdown`], [`layout`], [`scroll`], and [`span`]: turning messages into
//!   wrapped lines.
//! - [`theme`], [`appearance`], [`builtin_themes`], and [`highlight`]: color/style
//!   policy.
//! - [`image`], [`sixel`], and [`osc_backend`]: inline images and hyperlinks.
//! - [`dialog`]: the look that all dialogs share. [`key_bar`]: the keys and messages at
//!   the bottom of every frame.
//! - [`form`]: windows that ask for values. [`input_edit`]: keys for editing text.
//! - [`picker`] and [`help`]: selection and discoverability UI affordances.
//!
//! Ownership boundary: these modules draw what they are given. The screen as a
//! whole is drawn from [`crate::app::App`] by [`crate::chat_loop`].

pub mod appearance;
pub mod builtin_themes;
pub(crate) mod detail_modal;
pub mod dialog;
pub mod form;
pub mod help;
pub mod highlight;
pub mod image;
pub mod image_graphics;
pub(crate) mod image_prepare;
pub mod input_edit;
pub mod key_bar;
pub mod layout;
pub mod markdown;
pub mod osc;
pub mod osc_backend;
pub mod osc_state;
pub mod picker;
pub mod scroll;
pub mod sixel;
pub mod span;
pub mod syntax;
pub mod text_editor;
pub mod theme;
pub mod tool_calls;

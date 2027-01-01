//! Central action types and reducers for the core app state machine.
//!
//! # Ownership boundary
//! This module owns action enums, dispatch envelopes, and top-level reducer
//! fan-out (`apply_action` / `apply_actions`). It delegates feature-specific
//! mutations to sibling reducers (`input`, `picker`, `streaming`, prompt
//! handlers), which mutate `App` and optionally return [`AppCommand`] side
//! effects. Reducers hold the app lock, so they must not touch files, the
//! keyring or other programs themselves; that goes in a [`BlockingJob`].
//!
//! # Main structures and invariants
//! - [`AppAction`] is the root intent type consumed by the event loop.
//! - [`AppActionEnvelope`] couples an action with terminal dimensions so reducers
//!   can compute scroll/layout-aware transitions.
//! - Reducers return at most one [`AppCommand`] per action, preserving ordering
//!   when [`ActionQueue`] processes a batch.
//!
//! # Call flow entrypoints
//! The chat event loop dispatches actions through [`AppActionDispatcher`] and
//! drains them into an [`ActionQueue`]. Returned commands are executed by async
//! executors, which later dispatch new actions back into this reducer layer.

mod file_prompt;
mod image_generation;
mod input;
mod picker;
mod queue;
mod streaming;

pub use queue::ActionQueue;

pub(crate) use file_prompt::{dump_job, save_new_attachments};
pub(crate) use input::{copy_text, set_status_message};
pub use input::{CommandAction, ComposeAction, InputAction, InspectAction, StatusAction};
pub(crate) use picker::{finish_model_selection, handle_picker_apply_selection};
pub(crate) use streaming::{parse_resource_list_kind, ResourceListKind};

use tokio::sync::mpsc;

use super::blocking::{BlockingJob, Completion};
use super::App;
use crate::api::neutral::{Effort, FinishReason, Usage};
use crate::api::ModelsResponse;
use crate::api::ToolCallDelta;
use crate::app::{ModelPickerRequest, PickerMode};
use crate::core::attachments::Attachment;
use crate::core::chat_stream::StreamParams;
use crate::core::tool_call::{McpPromptRequest, ToolCallOutput, ToolCallRequest};
use crate::mcp::client::McpServerState;
use crate::mcp::events::{McpList, McpServerRequest};

/// Root action union consumed by the app reducer loop.
pub enum AppAction {
    Streaming(StreamingAction),
    Input(InputAction),
    Picker(PickerAction),
    FilePrompt(FilePromptAction),
    Blocking(BlockingAction),
    Form(FormAction),
}

/// Actions that drive stream lifecycle, tool calls, and MCP callbacks.
pub enum StreamingAction {
    AppendResponseChunk {
        content: String,
        stream_id: u64,
    },
    AppendResponseImage {
        image: crate::core::image::ImageAttachment,
        stream_id: u64,
    },
    ImageGenerationCompleted {
        stream_id: u64,
        model: String,
        images: Vec<crate::core::image::ImageAttachment>,
    },
    ImageGenerationFailed {
        stream_id: u64,
        model: String,
        message: String,
    },
    StreamToolCallDelta {
        delta: ToolCallDelta,
        stream_id: u64,
    },
    /// The model started to reason. Ends with the next text, image or tool call.
    StreamThinking {
        stream_id: u64,
    },
    /// What the model thinks, for the thinking panel.
    StreamThinkingText {
        text: String,
        /// Something else came since the last text.
        new_section: bool,
        stream_id: u64,
    },
    StreamReplay {
        replay: crate::api::neutral::Replay,
        stream_id: u64,
    },
    /// MCP startup is over. Carries the servers it tried to connect.
    McpInitCompleted {
        servers: Vec<McpServerState>,
    },
    /// Carries the server as it is after refreshing, unless that was skipped,
    /// and a report for the transcript if there should be one.
    McpRefreshCompleted {
        setup: Option<crate::app::McpSetupReply>,
        server: Option<Box<McpServerState>>,
    },
    /// Something happened while signing in to a server.
    McpSignInUpdated {
        request: Box<crate::app::mcp_sign_in::SignInRequest>,
        update: crate::app::mcp_sign_in::SignInUpdate,
    },
    McpSendPendingWithoutTools,
    ToolPermissionDecision {
        decision: crate::mcp::permissions::ToolPermissionDecision,
    },
    ToolCallCompleted {
        stream_id: u64,
        tool_name: String,
        tool_call_id: Option<String>,
        result: Result<ToolCallOutput, String>,
    },
    McpPromptCompleted {
        request: McpPromptRequest,
        result: Result<rust_mcp_schema::GetPromptResult, String>,
    },
    McpServerRequestReceived {
        request: Box<McpServerRequest>,
    },
    /// The server doesn't need the answer to a request any more.
    McpServerRequestCancelled {
        server_id: String,
        request_id: rust_mcp_schema::RequestId,
    },
    /// Some lists of a server may be out of date.
    McpListsChanged {
        server_id: String,
    },
    /// Carries a copy of the server on which these lists were loaded again.
    McpListsReloaded {
        server: Box<McpServerState>,
        lists: std::collections::BTreeSet<McpList>,
    },
    McpSamplingFinished,
    StreamUsage {
        usage: Usage,
        stream_id: u64,
    },
    /// Something the user should know about a request that was sent.
    StreamNotice {
        message: String,
        stream_id: u64,
    },
    /// A failed request will be sent again after a pause. `None` ends the pause.
    StreamRetrying {
        status: Option<String>,
        stream_id: u64,
    },
    /// The response ended early. `StreamCompleted` follows.
    StreamIncomplete {
        reason: FinishReason,
        stream_id: u64,
    },
    StreamErrored {
        message: String,
        stream_id: u64,
    },
    StreamCompleted {
        stream_id: u64,
    },
    Compacted {
        pending: crate::app::compaction::Pending,
        result: Result<String, String>,
    },
    CancelStreaming,
    SubmitMessage {
        message: String,
    },
    RefineLastMessage {
        prompt: String,
    },
    RetryLastMessage,
}

/// Actions emitted while a picker overlay is active.
pub enum PickerAction {
    PickerEscape,
    PickerMoveUp,
    PickerMoveDown,
    PickerMovePageUp {
        page_lines: usize,
    },
    PickerMovePageDown {
        page_lines: usize,
    },
    PickerMoveToStart,
    PickerMoveToEnd,
    PickerCycleSortMode,
    PickerToggleSelection,
    PickerApplySelection {
        persistent: bool,
    },
    /// Edits the selected persona or preset.
    PickerEdit,
    /// Creates a persona or preset. No list needs to be open.
    PickerCreate(PickerMode),
    /// Delete key: clears a default, or asks to delete a saved session.
    PickerDelete,
    PickerBackspace,
    PickerTypeChar {
        ch: char,
    },
    /// Pasted text, added to the filter as a whole. It never counts as a keypress,
    /// so it can't confirm a deletion.
    PickerPaste {
        text: String,
    },
    PickerInspectSelection,
    PickerInspectScroll {
        lines: i32,
    },
    PickerInspectScrollToStart,
    PickerInspectScrollToEnd,
    ModelPickerLoaded {
        default_model_for_provider: Option<String>,
        models_response: ModelsResponse,
    },
    ModelPickerLoadFailed {
        error: String,
    },
    ModelSelectionLoaded {
        model_id: String,
        models_response: ModelsResponse,
    },
    ModelSelectionLoadFailed {
        model_id: String,
        error: String,
    },
    /// Answers `/effort`, which `provider` and `model` were current for.
    EffortLevelsLoaded {
        provider: String,
        model: String,
        requested: Option<Effort>,
        models: Result<ModelsResponse, String>,
    },
}

/// Progress of a [`BlockingJob`], reported by the executor that runs it.
pub enum BlockingAction {
    /// The job is taking long enough that the user should know about it.
    Slow { description: &'static str },
    Finished {
        description: &'static str,
        completion: Completion,
    },
}

/// Actions for the open [form](super::forms).
pub enum FormAction {
    Key(ratatui::crossterm::event::KeyEvent),
}

/// Actions that export to a file, from a file prompt or directly.
pub enum FilePromptAction {
    /// Saves under a generated name, and asks for another if it is taken.
    SaveBlock {
        filename: String,
        content: String,
    },
    /// Saves under a generated name, and asks for another if it is taken.
    SaveAttachments {
        filename: String,
        attachments: Vec<Attachment>,
    },
    CompleteDump {
        filename: String,
        overwrite: bool,
    },
    CompleteSaveBlock {
        filename: String,
        content: String,
        overwrite: bool,
    },
    CompleteSaveAttachments {
        filename: String,
        attachments: Vec<Attachment>,
        overwrite: bool,
    },
}

impl From<StreamingAction> for AppAction {
    fn from(value: StreamingAction) -> Self {
        Self::Streaming(value)
    }
}

impl From<PickerAction> for AppAction {
    fn from(value: PickerAction) -> Self {
        Self::Picker(value)
    }
}

impl From<BlockingAction> for AppAction {
    fn from(value: BlockingAction) -> Self {
        Self::Blocking(value)
    }
}

impl From<FormAction> for AppAction {
    fn from(value: FormAction) -> Self {
        Self::Form(value)
    }
}

impl From<FilePromptAction> for AppAction {
    fn from(value: FilePromptAction) -> Self {
        Self::FilePrompt(value)
    }
}

#[derive(Debug, Clone, Copy, Default)]
pub struct AppActionContext {
    pub term_width: u16,
    pub term_height: u16,
}

/// Action payload coupled with terminal-size context for reducers.
pub struct AppActionEnvelope {
    pub action: AppAction,
    pub context: AppActionContext,
}

#[derive(Clone)]
/// Thread-safe dispatcher used by UI/executor tasks to enqueue actions.
pub struct AppActionDispatcher {
    tx: mpsc::UnboundedSender<AppActionEnvelope>,
}

impl AppActionDispatcher {
    pub fn new(tx: mpsc::UnboundedSender<AppActionEnvelope>) -> Self {
        Self { tx }
    }

    pub fn dispatch_many<I>(&self, actions: I, ctx: AppActionContext)
    where
        I: IntoIterator,
        I::Item: Into<AppAction>,
    {
        for action in actions.into_iter() {
            let _ = self.tx.send(AppActionEnvelope {
                action: action.into(),
                context: ctx,
            });
        }
    }

    pub fn dispatch_input_many<I>(&self, actions: I, ctx: AppActionContext)
    where
        I: IntoIterator,
        I::Item: Into<InputAction>,
    {
        for action in actions.into_iter() {
            let _ = self.tx.send(AppActionEnvelope {
                action: AppAction::Input(action.into()),
                context: ctx,
            });
        }
    }

    pub fn dispatch_streaming_many<I>(&self, actions: I, ctx: AppActionContext)
    where
        I: IntoIterator,
        I::Item: Into<StreamingAction>,
    {
        for action in actions.into_iter() {
            let _ = self.tx.send(AppActionEnvelope {
                action: AppAction::Streaming(action.into()),
                context: ctx,
            });
        }
    }

    pub fn dispatch_picker_many<I>(&self, actions: I, ctx: AppActionContext)
    where
        I: IntoIterator,
        I::Item: Into<PickerAction>,
    {
        for action in actions.into_iter() {
            let _ = self.tx.send(AppActionEnvelope {
                action: AppAction::Picker(action.into()),
                context: ctx,
            });
        }
    }
}

/// Deferred side effects returned by reducers for async execution.
pub enum AppCommand {
    Blocking(BlockingJob),
    Compact(Box<crate::app::compaction::Job>, AppActionContext),
    SpawnStream(StreamParams),
    GenerateImage(crate::core::image_generation::ImageGenerationParams),
    LoadModelPicker(ModelPickerRequest),
    ResolveModelSelection(ModelPickerRequest, String),
    LoadEffortLevels {
        request: ModelPickerRequest,
        model: String,
        requested: Option<Effort>,
    },
    RunMcpTool(ToolCallRequest, u64),
    RunBuiltinTool(ToolCallRequest, u64),
    RunMcpPrompt(crate::core::tool_call::McpPromptRequest),
    RunMcpSampling(Box<crate::app::session::McpSamplingRequest>),
    SendMcpServerError {
        server_id: String,
        request_id: rust_mcp_schema::RequestId,
        error: rust_mcp_schema::RpcError,
    },
    /// Sends the user's answer to a question from an MCP server.
    AnswerMcpServer {
        server_id: String,
        request_id: rust_mcp_schema::RequestId,
        answer: Result<serde_json::Value, rust_mcp_schema::RpcError>,
    },
    /// Loads the lists again that a server reported as changed.
    ReloadMcpLists {
        server_id: String,
        delay: std::time::Duration,
    },
    /// Signs in to a server with the browser. `client` continues a sign-in that needed one.
    SignInMcp {
        request: Box<crate::app::mcp_sign_in::SignInRequest>,
        client: Option<crate::app::mcp_sign_in::SignInClient>,
    },
    /// Connects to a server if necessary, and loads its lists again.
    RefreshMcp {
        setup: Option<crate::app::McpSetupReply>,
        server_id: String,
    },
}

/// Applies a batch of action envelopes and collects emitted commands.
#[cfg(test)]
pub fn apply_actions(
    app: &mut App,
    envelopes: impl IntoIterator<Item = AppActionEnvelope>,
) -> Vec<AppCommand> {
    let mut commands = Vec::new();
    for envelope in envelopes {
        if let Some(cmd) = apply_action(app, envelope.action, envelope.context) {
            commands.push(cmd);
        }
    }
    commands
}

/// Applies a single action envelope to the app state machine.
pub fn apply_action(app: &mut App, action: AppAction, ctx: AppActionContext) -> Option<AppCommand> {
    match action {
        AppAction::Streaming(action) => streaming::handle_streaming_action(app, action, ctx),
        AppAction::Input(action) => input::handle_input_action(app, action, ctx),
        AppAction::Picker(action) => picker::handle_picker_action(app, action, ctx),
        AppAction::Blocking(action) => handle_blocking_action(app, action, ctx),
        AppAction::Form(FormAction::Key(key)) => app.handle_form_key(&key, ctx),
        AppAction::FilePrompt(action) => file_prompt::handle_file_prompt_action(app, action, ctx),
    }
}

fn handle_blocking_action(
    app: &mut App,
    action: BlockingAction,
    ctx: AppActionContext,
) -> Option<AppCommand> {
    match action {
        BlockingAction::Slow { description } => {
            app.conversation().set_status(slow_job_status(description));
            None
        }
        BlockingAction::Finished {
            description,
            completion,
        } => {
            if app.ui.status == Some(slow_job_status(description)) {
                app.clear_status();
            }
            completion(app, ctx)
        }
    }
}

fn slow_job_status(description: &str) -> String {
    format!("{description}…")
}

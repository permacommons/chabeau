//! Event polling, dispatching, and UI rendering loop.
//!
//! This module orchestrates the main event loop for the chat interface.
//! It polls terminal input, resolves mode-aware keybindings, dispatches
//! high-level actions, handles background commands like streaming and
//! model fetching, and triggers UI redraws.
//!
//! The event loop wraps the shared [`App`](crate::app::App) in an
//! async mutex and coordinates with Tokio tasks for concurrent operations.

use std::{
    error::Error,
    future::Future,
    io,
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc,
    },
    time::{Duration, Instant},
};

const ACTIVE_POLL_INTERVAL_MS: u64 = 10;
const ANIMATION_POLL_INTERVAL_MS: u64 = 16;
const IDLE_POLL_INTERVAL_MS: u64 = 100;
const IDLE_SLEEP_MS: u64 = 50;
const INPUT_BURST_POLL_INTERVAL_MS: u64 = 1;
const INPUT_BURST_WINDOW_MS: u64 = 200;

use crate::app::{
    ActionQueue, AppActionContext, AppActionDispatcher, AppActionEnvelope, AppCommand,
    CommandAction, ComposeAction, InspectAction, InspectMode, StreamingAction,
};
use crate::character::CharacterService;
use crate::chat_loop::renderer::ui;
use crate::core::chat_stream::{ChatStreamService, StreamMessage};
use crate::core::model_info;
use crate::core::tool_call::ToolCallOutput;
use crate::core::user_attachments::LoadedFile;
use crate::ui::image_prepare;
use crate::utils::editor::{launch_external_editor, ExternalEditorError, ExternalEditorOutcome};
use crate::utils::interactive_command::run_interactive_command;
use crate::utils::text::sanitize_pasted_text;
use ratatui::crossterm::event::{self, Event, KeyEventKind, KeyModifiers};
use ratatui::prelude::Size;
use tokio::sync::mpsc;

use super::event_reader::{spawn_event_reader, EventReaderController, UiEvent};
use super::executors::blocking::{spawn_blocking_job, SLOW_JOB_NOTICE_DELAY};
use super::executors::builtin_tools::{
    check_builtin_tool_gate, spawn_builtin_tool_call, BuiltinToolGate,
};
use super::executors::image_generation::spawn_image_generation;
use super::executors::mcp_init::spawn_mcp_initializer;
use super::executors::mcp_tools::{
    spawn_mcp_answer, spawn_mcp_list_reload, spawn_mcp_prompt_call, spawn_mcp_refresh,
    spawn_mcp_sampling_call, spawn_mcp_server_error, spawn_mcp_tool_call,
};
use super::executors::model_loader::{
    spawn_effort_loader, spawn_model_picker_loader, spawn_model_selection_loader,
};
use super::executors::ExecutorContext;
use super::keybindings::{
    build_mode_aware_registry, handle_exit_prompt_key, input_edit_for_key, key_focuses_input,
    InputCommand, KeyContext, KeyExecutionContext, KeyHandlingContext, KeyResult,
    ModeAwareRegistry,
};
use super::lifecycle::{
    apply_cursor_color_to_terminal, restore_terminal, setup_terminal, SharedTerminal,
};
use super::setup::bootstrap_app;
use super::AppHandle;
use crate::mcp::events::McpServerEvent;

pub struct RunChatOptions {
    pub model: String,
    pub log: Option<String>,
    pub provider: Option<String>,
    pub env_only: bool,
    pub character: Option<String>,
    pub persona: Option<String>,
    pub preset: Option<String>,
    pub disable_mcp: bool,
    pub disable_tools: bool,
    pub character_service: CharacterService,
    pub session: Option<String>,
    /// Open the saved-session picker on startup.
    pub resume: bool,
    /// Files to put into the input, for the first message.
    pub attachments: Vec<LoadedFile>,
}

async fn is_exit_requested(app: &AppHandle) -> bool {
    app.read(|app| app.ui.exit_requested).await
}

async fn current_terminal_size(terminal: &SharedTerminal) -> Size {
    let terminal_guard = terminal.lock().await;
    terminal_guard.size().unwrap_or_default()
}

async fn try_draw_frame(
    app: &AppHandle,
    terminal: &SharedTerminal,
    request_redraw: &mut bool,
    last_draw: &mut Instant,
    frame_duration: Duration,
) -> io::Result<()> {
    if !*request_redraw {
        return Ok(());
    }

    let now = Instant::now();
    if now.duration_since(*last_draw) < frame_duration {
        return Ok(());
    }

    let mut terminal_guard = terminal.lock().await;
    (app.update(|app| terminal_guard.draw(|f| ui(f, app))).await)?;
    *last_draw = now;
    *request_redraw = false;
    Ok(())
}

struct EventProcessingOutcome {
    events_processed: bool,
    request_redraw: bool,
    exit_requested: bool,
    launch_external_editor: bool,
    resized: bool,
}

/// Handles terminal events until one of them queues an action. The rest wait
/// until it has been applied, so that every key acts on the state that the keys
/// before it led to.
async fn process_ui_events(
    app: &AppHandle,
    event_rx: &mut mpsc::UnboundedReceiver<UiEvent>,
    action_rx: &mpsc::UnboundedReceiver<AppActionEnvelope>,
    mode_registry: &ModeAwareRegistry,
    dispatcher: &AppActionDispatcher,
    term_size: Size,
) -> Result<EventProcessingOutcome, Box<dyn Error>> {
    let mut outcome = EventProcessingOutcome {
        events_processed: false,
        request_redraw: false,
        exit_requested: false,
        launch_external_editor: false,
        resized: false,
    };

    while action_rx.is_empty() {
        let Ok(ev) = event_rx.try_recv() else {
            break;
        };
        outcome.events_processed = true;
        match ev {
            UiEvent::Crossterm(Event::Key(key)) if key.kind == KeyEventKind::Press => {
                let keyboard_outcome =
                    route_keyboard_event(app, mode_registry, dispatcher, key, term_size).await?;
                if keyboard_outcome.exit_requested {
                    outcome.exit_requested = true;
                    outcome.request_redraw = true;
                    break;
                }
                if keyboard_outcome.launch_external_editor {
                    outcome.launch_external_editor = true;
                    outcome.request_redraw = true;
                    break;
                }
                if keyboard_outcome.request_redraw {
                    outcome.request_redraw = true;
                }
            }
            UiEvent::Crossterm(Event::Paste(text)) => {
                app.update(|app| app.ui.exit_prompt = None).await;
                handle_paste_event(dispatcher, term_size.width, term_size.height, text).await;
                outcome.request_redraw = true;
            }
            UiEvent::Crossterm(Event::Resize(_, _)) => {
                outcome.request_redraw = true;
                outcome.resized = true;
            }
            UiEvent::Crossterm(_) => {}
        }
    }

    if outcome.events_processed {
        outcome.request_redraw = true;
    }

    Ok(outcome)
}

struct KeyboardEventOutcome {
    request_redraw: bool,
    exit_requested: bool,
    launch_external_editor: bool,
}

/// Map a key to its action in the tool-call inspector, if it has one there.
fn inspect_shortcut(key: &event::KeyEvent, mode: InspectMode) -> Option<InspectAction> {
    let InspectMode::ToolCalls { kind, .. } = mode else {
        return None;
    };
    let command_modifier = key
        .modifiers
        .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT);
    match key.code {
        event::KeyCode::Tab
            if key.modifiers.is_empty() && kind == crate::app::ToolInspectKind::Result =>
        {
            Some(InspectAction::ToggleView)
        }
        event::KeyCode::Char('c' | 'C') if !command_modifier => Some(InspectAction::Copy),
        event::KeyCode::Char('d' | 'D') if !command_modifier => Some(InspectAction::ToggleDecode),
        event::KeyCode::Char('s' | 'S')
            if !command_modifier && kind == crate::app::ToolInspectKind::Result =>
        {
            Some(InspectAction::SaveAttachments)
        }
        _ => None,
    }
}

/// Applies a key to the input if it is an editing key for the focused pane.
async fn edit_input(app: &AppHandle, key: &event::KeyEvent, term_width: u16) -> bool {
    let Some(edit) = input_edit_for_key(key) else {
        return false;
    };
    app.update(|app| {
        if key_focuses_input(key) {
            app.ui.focus_input();
        } else if !app.ui.is_input_focused() {
            return false;
        }
        app.ui.apply_input_edit(edit, term_width);
        true
    })
    .await
}

/// Handles Ctrl+G and the key after it, which runs a command on the input.
/// Returns whether the key was used up. Any key that is not a command cancels,
/// except Ctrl+C, which does what it always does.
async fn handle_input_command_key(
    app: &AppHandle,
    dispatcher: &AppActionDispatcher,
    key: &event::KeyEvent,
    accepts_text: bool,
) -> bool {
    let is_ctrl = |c| key.code == event::KeyCode::Char(c) && key.modifiers == KeyModifiers::CONTROL;

    let was_pending = app
        .update(|app| std::mem::take(&mut app.ui.input_command_pending))
        .await;
    if !accepts_text {
        return false;
    }
    if !was_pending {
        if is_ctrl('g') {
            app.update(|app| {
                app.ui.focus_input();
                app.ui.input_command_pending = true;
            })
            .await;
            return true;
        }
        // Some terminals keep Ctrl+V for themselves, so Alt+V works too.
        let is_alt_v = key.code == event::KeyCode::Char('v') && key.modifiers == KeyModifiers::ALT;
        if is_ctrl('v') || is_alt_v {
            dispatcher.dispatch_input_many(
                [ComposeAction::PasteClipboard { image_only: false }],
                AppActionContext::default(),
            );
            return true;
        }
        return false;
    }
    if is_ctrl('c') {
        return false;
    }

    let Some(command) = InputCommand::for_key(key) else {
        return true;
    };
    let (taken, action) = match command {
        InputCommand::SelectAll => {
            app.update(|app| app.ui.select_all_input()).await;
            return true;
        }
        InputCommand::Paste => {
            app.update(|app| {
                if !app.ui.paste_input_clipboard() {
                    app.conversation().set_status("Nothing to paste");
                }
            })
            .await;
            return true;
        }
        InputCommand::Copy => (
            app.update(|app| app.ui.take_input_selection(false)).await,
            "Copied",
        ),
        InputCommand::Cut => (
            app.update(|app| app.ui.take_input_selection(true)).await,
            "Cut",
        ),
    };
    let Some(text) = taken else {
        app.update(|app| app.conversation().set_status("Nothing selected"))
            .await;
        return true;
    };
    dispatcher.dispatch_input_many(
        [CommandAction::CopyText {
            text,
            copied: format!("{action} selection"),
            failed: format!("{action} selection (Chabeau only: no system clipboard)"),
        }],
        AppActionContext::default(),
    );
    true
}

async fn route_keyboard_event(
    app: &AppHandle,
    mode_registry: &ModeAwareRegistry,
    dispatcher: &AppActionDispatcher,
    key: event::KeyEvent,
    term_size: Size,
) -> Result<KeyboardEventOutcome, Box<dyn Error>> {
    if let Some(result) = handle_exit_prompt_key(app, dispatcher, &key).await {
        return Ok(KeyboardEventOutcome {
            request_redraw: true,
            exit_requested: result == KeyResult::Exit,
            launch_external_editor: false,
        });
    }

    let context = app
        .read(|app| {
            if app.forms.is_open() {
                return KeyContext::Form;
            }
            let picker_open = app.active_picker().is_some();
            KeyContext::from_ui_mode(&app.ui.mode, picker_open)
        })
        .await;
    if context == KeyContext::Form {
        let execution = KeyExecutionContext { app, dispatcher };
        let handling = KeyHandlingContext {
            term_width: term_size.width,
            term_height: term_size.height,
        };
        let result = mode_registry
            .handle_key_event(&key, context, execution, handling)
            .await;
        return Ok(KeyboardEventOutcome {
            request_redraw: true,
            exit_requested: result == KeyResult::Exit,
            launch_external_editor: false,
        });
    }

    let inspect_mode = app
        .read(|app| app.inspect_state().map(|state| state.mode))
        .await;
    if let Some(action) = inspect_mode.and_then(|mode| inspect_shortcut(&key, mode)) {
        dispatcher.dispatch_input_many(
            [action],
            AppActionContext {
                term_width: term_size.width,
                term_height: term_size.height,
            },
        );
        return Ok(KeyboardEventOutcome {
            request_redraw: true,
            exit_requested: false,
            launch_external_editor: false,
        });
    }

    let accepts_text = context.accepts_text() && inspect_mode.is_none();
    if handle_input_command_key(app, dispatcher, &key, accepts_text).await {
        return Ok(KeyboardEventOutcome {
            request_redraw: true,
            exit_requested: false,
            launch_external_editor: false,
        });
    }

    if key.code == event::KeyCode::BackTab
        && inspect_mode.is_none()
        && !matches!(
            context,
            KeyContext::Picker | KeyContext::EditSelect | KeyContext::BlockSelect
        )
    {
        app.update(|app| app.ui.focus_previous()).await;
        return Ok(KeyboardEventOutcome {
            request_redraw: true,
            exit_requested: false,
            launch_external_editor: false,
        });
    }

    if key.code == event::KeyCode::Tab
        && !matches!(context, KeyContext::Picker)
        && key.modifiers.is_empty()
    {
        if matches!(context, KeyContext::EditSelect | KeyContext::BlockSelect) {
            return Ok(KeyboardEventOutcome {
                request_redraw: false,
                exit_requested: false,
                launch_external_editor: false,
            });
        }

        let should_complete = app
            .read(|app| {
                let input = app.ui.get_input_text();
                app.ui.is_input_active()
                    && input[app.ui.leading_placeholders(input)..].starts_with('/')
            })
            .await;
        let completes_path = app
            .read(|app| crate::commands::path_argument(app).is_some())
            .await;
        if completes_path {
            dispatcher
                .dispatch_input_many([ComposeAction::CompletePath], AppActionContext::default());
            return Ok(KeyboardEventOutcome {
                request_redraw: true,
                exit_requested: false,
                launch_external_editor: false,
            });
        }

        if should_complete {
            let handled = app.update(|app| app.complete_slash_command()).await;
            return Ok(KeyboardEventOutcome {
                request_redraw: handled,
                exit_requested: false,
                launch_external_editor: false,
            });
        }

        app.update(|app| app.ui.toggle_focus()).await;
        return Ok(KeyboardEventOutcome {
            request_redraw: true,
            exit_requested: false,
            launch_external_editor: false,
        });
    }

    let registry_result = mode_registry
        .handle_key_event(
            &key,
            context,
            KeyExecutionContext { app, dispatcher },
            KeyHandlingContext {
                term_width: term_size.width,
                term_height: term_size.height,
            },
        )
        .await;

    let outcome = match registry_result {
        KeyResult::Exit => KeyboardEventOutcome {
            request_redraw: true,
            exit_requested: true,
            launch_external_editor: false,
        },
        KeyResult::LaunchExternalEditor => KeyboardEventOutcome {
            request_redraw: true,
            exit_requested: false,
            launch_external_editor: true,
        },
        KeyResult::Continue | KeyResult::Handled => KeyboardEventOutcome {
            request_redraw: true,
            exit_requested: false,
            launch_external_editor: false,
        },
        KeyResult::NotHandled => KeyboardEventOutcome {
            request_redraw: accepts_text && edit_input(app, &key, term_size.width).await,
            exit_requested: false,
            launch_external_editor: false,
        },
    };

    Ok(outcome)
}

pub(crate) async fn handle_paste_event(
    dispatcher: &AppActionDispatcher,
    term_width: u16,
    term_height: u16,
    text: String,
) {
    let sanitized_text = sanitize_pasted_text(&text);
    let action = if text.is_empty() {
        // Some terminals send this when the clipboard holds an image.
        ComposeAction::PasteClipboard { image_only: true }
    } else if sanitized_text.is_empty() {
        return;
    } else {
        ComposeAction::Paste {
            text: sanitized_text,
        }
    };

    dispatcher.dispatch_input_many(
        [action],
        AppActionContext {
            term_width,
            term_height,
        },
    );
}

fn process_stream_updates(
    dispatcher: &AppActionDispatcher,
    rx: &mut mpsc::UnboundedReceiver<(StreamMessage, u64)>,
    term_width: u16,
    term_height: u16,
    current_stream_id: u64,
) -> bool {
    let mut received_any = false;
    let mut coalesced_chunks = String::new();
    let mut followup_actions = Vec::new();
    let mut chunk_stream_id = None;
    // Only the latest state matters for messages that arrive together.
    let mut thinking = false;

    while let Ok((message, msg_stream_id)) = rx.try_recv() {
        if msg_stream_id != current_stream_id {
            continue;
        }

        match message {
            StreamMessage::Thinking => {
                thinking = true;
                followup_actions.push(StreamingAction::StreamThinkingText {
                    text: String::new(),
                    new_section: true,
                    stream_id: msg_stream_id,
                });
            }
            StreamMessage::ThinkingText(text) => match followup_actions.last_mut() {
                Some(StreamingAction::StreamThinkingText { text: pending, .. }) => {
                    pending.push_str(&text);
                }
                _ => followup_actions.push(StreamingAction::StreamThinkingText {
                    text,
                    new_section: false,
                    stream_id: msg_stream_id,
                }),
            },
            StreamMessage::Chunk(content) => {
                thinking &= content.is_empty();
                coalesced_chunks.push_str(&content);
                chunk_stream_id = Some(msg_stream_id);
            }
            StreamMessage::Image(image) => {
                thinking = false;
                followup_actions.push(StreamingAction::AppendResponseImage {
                    image,
                    stream_id: msg_stream_id,
                });
            }
            StreamMessage::ToolCallDelta(delta) => {
                thinking = false;
                followup_actions.push(StreamingAction::StreamToolCallDelta {
                    delta,
                    stream_id: msg_stream_id,
                });
            }
            StreamMessage::Usage(usage) => {
                followup_actions.push(StreamingAction::StreamUsage {
                    usage,
                    stream_id: msg_stream_id,
                });
            }
            StreamMessage::Notice(message) => {
                followup_actions.push(StreamingAction::StreamNotice {
                    message,
                    stream_id: msg_stream_id,
                });
            }
            StreamMessage::Retrying(status) => {
                thinking = false;
                followup_actions.push(StreamingAction::StreamRetrying {
                    status,
                    stream_id: msg_stream_id,
                });
            }
            StreamMessage::Incomplete(reason) => {
                followup_actions.push(StreamingAction::StreamIncomplete {
                    reason,
                    stream_id: msg_stream_id,
                });
            }
            StreamMessage::Replay(replay) => {
                followup_actions.push(StreamingAction::StreamReplay {
                    replay,
                    stream_id: msg_stream_id,
                });
            }
            StreamMessage::Error(err) => {
                followup_actions.push(StreamingAction::StreamErrored {
                    message: err,
                    stream_id: msg_stream_id,
                });
            }
            StreamMessage::End => followup_actions.push(StreamingAction::StreamCompleted {
                stream_id: msg_stream_id,
            }),
        }

        received_any = true;
    }

    if !received_any {
        return false;
    }

    let ctx = AppActionContext {
        term_width,
        term_height,
    };

    let mut actions = Vec::with_capacity(1 + followup_actions.len());
    let chunk = std::mem::take(&mut coalesced_chunks);
    if !chunk.is_empty() {
        if let Some(stream_id) = chunk_stream_id {
            actions.push(StreamingAction::AppendResponseChunk {
                content: chunk,
                stream_id,
            });
        }
    }
    actions.extend(followup_actions);
    if thinking {
        actions.push(StreamingAction::StreamThinking {
            stream_id: current_stream_id,
        });
    }

    if !actions.is_empty() {
        dispatcher.dispatch_streaming_many(actions, ctx);
    }

    true
}

async fn drain_action_queue(
    app: &AppHandle,
    dispatcher: &AppActionDispatcher,
    stream_service: &ChatStreamService,
    action_rx: &mut mpsc::UnboundedReceiver<AppActionEnvelope>,
    queue: &mut ActionQueue,
    handoff: &mut TerminalHandoff<'_>,
) -> bool {
    while let Ok(envelope) = action_rx.try_recv() {
        queue.push(envelope);
    }

    if !queue.has_ready() {
        return false;
    }

    let commands = app.update(|app| queue.apply_ready(app)).await;
    for cmd in commands {
        match cmd {
            AppCommand::Blocking(job) => {
                let context = ExecutorContext::from_app(app.clone(), dispatcher.clone()).await;
                spawn_blocking_job(context, job);
            }
            AppCommand::SpawnStream(params) => {
                stream_service.spawn_stream(params);
            }
            AppCommand::GenerateImage(params) => {
                let context = ExecutorContext::from_app(app.clone(), dispatcher.clone()).await;
                spawn_image_generation(context, params);
            }
            AppCommand::LoadModelPicker(request) => {
                spawn_model_picker_loader(dispatcher.clone(), request);
            }
            AppCommand::ResolveModelSelection(request, model_id) => {
                spawn_model_selection_loader(dispatcher.clone(), request, model_id);
            }
            AppCommand::LoadEffortLevels {
                request,
                model,
                requested,
            } => {
                spawn_effort_loader(dispatcher.clone(), request, model, requested);
            }
            AppCommand::RunMcpTool(request, stream_id) => {
                let context = ExecutorContext::from_app(app.clone(), dispatcher.clone()).await;
                spawn_mcp_tool_call(context, request, stream_id);
            }
            AppCommand::RunBuiltinTool(request, stream_id) => {
                match crate::core::builtin_tools::interactive_command_request(&request) {
                    Ok(Some(spec)) => {
                        run_interactive_builtin_tool(handoff, dispatcher, request, stream_id, spec)
                            .await;
                    }
                    Err(error) => {
                        let ctx = app
                            .read(|app| {
                                let size = app.ui.last_term_size;
                                AppActionContext {
                                    term_width: size.width,
                                    term_height: size.height,
                                }
                            })
                            .await;
                        dispatcher.dispatch_streaming_many(
                            [StreamingAction::ToolCallCompleted {
                                stream_id,
                                tool_name: request.tool_name.clone(),
                                tool_call_id: request.tool_call_id.clone(),
                                result: Ok(crate::core::builtin_tools::error_output(&error)),
                            }],
                            ctx,
                        );
                    }
                    Ok(None) => {
                        let context =
                            ExecutorContext::from_app(app.clone(), dispatcher.clone()).await;
                        spawn_builtin_tool_call(context, request, stream_id);
                    }
                }
            }
            AppCommand::RunMcpPrompt(request) => {
                let context = ExecutorContext::from_app(app.clone(), dispatcher.clone()).await;
                spawn_mcp_prompt_call(context, request);
            }
            AppCommand::RunMcpSampling(request) => {
                let context = ExecutorContext::from_app(app.clone(), dispatcher.clone()).await;
                spawn_mcp_sampling_call(context, *request);
            }
            AppCommand::SendMcpServerError {
                server_id,
                request_id,
                error,
            } => {
                let context = ExecutorContext::from_app(app.clone(), dispatcher.clone()).await;
                spawn_mcp_server_error(context, server_id, request_id, error);
            }
            AppCommand::AnswerMcpServer {
                server_id,
                request_id,
                answer,
            } => {
                let context = ExecutorContext::from_app(app.clone(), dispatcher.clone()).await;
                spawn_mcp_answer(context, server_id, request_id, answer);
            }
            AppCommand::ReloadMcpLists { server_id, delay } => {
                let context = ExecutorContext::from_app(app.clone(), dispatcher.clone()).await;
                spawn_mcp_list_reload(context, server_id, delay);
            }
            AppCommand::RefreshMcp { server_id } => {
                let context = ExecutorContext::from_app(app.clone(), dispatcher.clone()).await;
                spawn_mcp_refresh(context, server_id);
            }
        }
    }
    true
}

/// Lends the terminal to another program while the chat loop is running.
struct TerminalHandoff<'a> {
    app: &'a AppHandle,
    terminal: &'a SharedTerminal,
    event_reader: &'a EventReaderController,
    event_rx: &'a mut mpsc::UnboundedReceiver<UiEvent>,
}

impl TerminalHandoff<'_> {
    /// Run `operation` with terminal input paused, then reclaim the terminal.
    ///
    /// Input queued before or during the operation is discarded, including
    /// resize events, so `last_term_size` is refreshed before input resumes.
    /// The second value reports whether the TUI could be reset for redrawing.
    async fn run<T>(&mut self, operation: impl Future<Output = T>) -> (T, io::Result<()>) {
        let _reader_pause = self.event_reader.pause().await;
        drain_pending_input(self.event_rx);
        let output = operation.await;
        drain_pending_input(self.event_rx);

        let (reset, size) = {
            let mut terminal = self.terminal.lock().await;
            let resized = terminal.autoresize();
            let cleared = terminal.clear();
            (resized.and(cleared), terminal.size())
        };
        let reclaimed = match size {
            Ok(size) => {
                self.app.update(|app| app.ui.set_terminal_size(size)).await;
                reset
            }
            Err(error) => reset.and(Err(error)),
        };
        (output, reclaimed)
    }
}

async fn run_interactive_builtin_tool(
    handoff: &mut TerminalHandoff<'_>,
    dispatcher: &AppActionDispatcher,
    request: crate::core::tool_call::ToolCallRequest,
    stream_id: u64,
    spec: crate::utils::interactive_command::InteractiveCommandRequest,
) {
    let app = handoff.app;
    let gate = app
        .read(|app| check_builtin_tool_gate(app, &request, stream_id))
        .await;

    let ctx = {
        let size = app.read(|app| app.ui.last_term_size).await;
        AppActionContext {
            term_width: size.width,
            term_height: size.height,
        }
    };
    match gate {
        BuiltinToolGate::Stale => return,
        BuiltinToolGate::Unavailable(message) => {
            dispatcher.dispatch_streaming_many(
                [StreamingAction::ToolCallCompleted {
                    stream_id,
                    tool_name: request.tool_name.clone(),
                    tool_call_id: request.tool_call_id.clone(),
                    result: Ok(crate::core::builtin_tools::error_output(&message)),
                }],
                ctx,
            );
            return;
        }
        BuiltinToolGate::Ready => {}
    }

    let terminal = handoff.terminal;
    // The command's result is reported even if the TUI could not be fully reset.
    let (outcome, _) = handoff
        .run(async {
            let size = current_terminal_size(terminal).await;
            run_interactive_command(spec, size.width, size.height).await
        })
        .await;
    let new_size = app.read(|app| app.ui.last_term_size).await;

    let result = match outcome {
        Ok(outcome) => {
            match crate::core::builtin_tools::format_interactive_command_result(&outcome) {
                Ok(text) => Ok(ToolCallOutput::Text(text)),
                Err(error_text) => Ok(crate::core::builtin_tools::error_output(&error_text)),
            }
        }
        Err(error) => Ok(crate::core::builtin_tools::error_output(&error)),
    };
    dispatcher.dispatch_streaming_many(
        [StreamingAction::ToolCallCompleted {
            stream_id,
            tool_name: request.tool_name,
            tool_call_id: request.tool_call_id,
            result,
        }],
        AppActionContext {
            term_width: new_size.width,
            term_height: new_size.height,
        },
    );
}

async fn run_external_editor(
    handoff: &mut TerminalHandoff<'_>,
    dispatcher: &AppActionDispatcher,
) -> Result<(), Box<dyn Error>> {
    let app = handoff.app;
    let (result, reclaimed) = handoff
        .run(async {
            let initial_text = app.read(|app| app.ui.get_input_text().to_string()).await;
            launch_external_editor(&initial_text).await
        })
        .await;
    let outcome = match result {
        Ok(outcome) => outcome,
        Err(ExternalEditorError::Editor(error)) => ExternalEditorOutcome {
            message: None,
            status: Some(format!("Editor error: {error}")),
            clear_input: false,
        },
        Err(ExternalEditorError::Terminal(error)) => return Err(error),
    };
    reclaimed?;

    let term_size = app.read(|app| app.ui.last_term_size).await;
    super::modes::dispatch_external_editor_outcome(dispatcher, outcome, term_size);
    Ok(())
}

fn drain_pending_input(event_rx: &mut mpsc::UnboundedReceiver<UiEvent>) {
    while matches!(event::poll(Duration::ZERO), Ok(true)) {
        if event::read().is_err() {
            break;
        }
    }
    while event_rx.try_recv().is_ok() {}
}

/// Completes what the user asked for before quitting, so that quitting right
/// after `/save` still saves: applies queued actions, runs their blocking jobs
/// and writes the rest of the log. Other commands, such as streams, are not
/// started. The terminal has been restored by now, so results are printed.
async fn finish_pending_work(
    app: &AppHandle,
    dispatcher: &AppActionDispatcher,
    action_rx: &mut mpsc::UnboundedReceiver<AppActionEnvelope>,
    queue: &mut ActionQueue,
) {
    if queue.running_job().is_some() {
        app.update(|app| app.clear_status()).await;
    }
    let mut ran_job = queue.running_job().is_some();
    let mut announced = None;
    loop {
        while let Ok(envelope) = action_rx.try_recv() {
            queue.push(envelope);
        }
        for command in app.update(|app| queue.apply_ready(app)).await {
            if let AppCommand::Blocking(job) = command {
                ran_job = true;
                let context = ExecutorContext::from_app(app.clone(), dispatcher.clone()).await;
                spawn_blocking_job(context, job);
            }
        }
        let Some(description) = queue.running_job() else {
            break;
        };
        match tokio::time::timeout(SLOW_JOB_NOTICE_DELAY, action_rx.recv()).await {
            Ok(Some(envelope)) => queue.push(envelope),
            Ok(None) => break,
            Err(_) if announced != Some(description) => {
                announced = Some(description);
                eprintln!("{description}…");
            }
            Err(_) => {}
        }
    }
    if ran_job {
        if let Some(status) = app.read(|app| app.ui.status.clone()).await {
            eprintln!("{status}");
        }
    }

    let mut logging = app
        .update(|app| std::mem::take(&mut app.session.logging))
        .await;
    match tokio::task::spawn_blocking(move || logging.finish()).await {
        Ok(Err(error)) => eprintln!("Logging error: {error}. Log file may be incomplete."),
        Ok(Ok(())) => {}
        Err(error) => eprintln!("Logging error: {error}"),
    }
}

pub async fn run_chat(options: RunChatOptions) -> Result<(), Box<dyn Error>> {
    let app = bootstrap_app(options).await?;

    app.update(|app| {
        app.conversation().show_character_greeting_if_needed();
    })
    .await;

    let (action_tx, mut action_rx) = mpsc::unbounded_channel::<AppActionEnvelope>();
    let action_dispatcher = AppActionDispatcher::new(action_tx);
    let (mcp_event_tx, mut mcp_event_rx) = mpsc::unbounded_channel::<McpServerEvent>();
    app.update(|app| {
        app.mcp.set_event_sender(mcp_event_tx.clone());
    })
    .await;
    {
        let app = app.clone();
        let dispatcher = action_dispatcher.clone();
        tokio::spawn(async move {
            while let Some(event) = mcp_event_rx.recv().await {
                let term_size = app.read(|app| app.ui.last_term_size).await;
                let ctx = AppActionContext {
                    term_width: term_size.width,
                    term_height: term_size.height,
                };
                dispatcher.dispatch_many(
                    [match event {
                        McpServerEvent::Request(request) => {
                            StreamingAction::McpServerRequestReceived { request }
                        }
                        McpServerEvent::RequestCancelled {
                            server_id,
                            request_id,
                        } => StreamingAction::McpServerRequestCancelled {
                            server_id,
                            request_id,
                        },
                        McpServerEvent::ListsChanged { server_id } => {
                            StreamingAction::McpListsChanged { server_id }
                        }
                    }],
                    ctx,
                );
            }
        });
    }
    let has_enabled_mcp = app
        .read(|app| app.mcp.servers().any(|server| server.config.is_enabled()))
        .await;
    if has_enabled_mcp {
        app.update(|app| {
            app.session.mcp_init.begin();
        })
        .await;
    }
    spawn_mcp_initializer(app.clone(), action_dispatcher.clone(), mcp_event_tx.clone());

    println!(
        "Chabeau is in the public domain, forever. Contribute: https://github.com/permacommons/chabeau"
    );

    let initial_cursor_color = app.read(|app| app.ui.theme.input_cursor_color).await;
    let (terminal, terminal_session_guard) = setup_terminal(initial_cursor_color)?;
    let mut active_cursor_color = initial_cursor_color;

    let (stream_service, mut rx) = ChatStreamService::new();
    let stream_service = Arc::new(stream_service);

    let (event_tx, mut event_rx) = mpsc::unbounded_channel::<UiEvent>();
    let poll_interval_ms = Arc::new(AtomicU64::new(ACTIVE_POLL_INTERVAL_MS));
    let event_reader = EventReaderController::default();
    let event_reader_handle = spawn_event_reader(
        event_tx.clone(),
        poll_interval_ms.clone(),
        event_reader.clone(),
    );

    let mode_registry = build_mode_aware_registry(stream_service.clone());
    let mut action_queue = ActionQueue::default();

    const MAX_FPS: u64 = 60;
    let frame_duration = Duration::from_millis(1000 / MAX_FPS);
    let mut last_draw = Instant::now();
    let mut request_redraw = true;
    let mut last_input_event = Instant::now() - Duration::from_millis(INPUT_BURST_WINDOW_MS);
    let mut indicator_visible = false;
    let mut last_indicator_frame = Instant::now() - frame_duration;
    let mut tool_prompt_visible = false;
    let mut last_tool_prompt_frame = Instant::now() - frame_duration;
    let mut last_image_generation = image_prepare::generation();
    let mut last_model_generation = model_info::generation();

    let terminal_size = current_terminal_size(&terminal).await;
    let mut term_size = app
        .update(|app| {
            app.ui.set_terminal_size(terminal_size);
            app.ui.last_term_size
        })
        .await;

    let result = 'main_loop: loop {
        if is_exit_requested(&app).await {
            break 'main_loop Ok(());
        }

        app.read(|app| {
            app.check_drafted_attachments();
            app.check_context_limit();
        })
        .await;
        let model_generation = model_info::generation();
        if model_generation != last_model_generation {
            last_model_generation = model_generation;
            request_redraw = true;
        }

        let image_generation = image_prepare::generation();
        if image_generation != last_image_generation {
            last_image_generation = image_generation;
            request_redraw = true;
        }

        // The thinking panel may have opened or closed.
        let chat_size = app
            .update(|app| {
                if app.ui.update_chat_size() && app.ui.auto_scroll {
                    let Size { width, height } = app.ui.last_term_size;
                    app.scroll_to_latest(width, height);
                }
                app.ui.last_term_size
            })
            .await;
        if chat_size != term_size {
            term_size = chat_size;
            request_redraw = true;
        }

        try_draw_frame(
            &app,
            &terminal,
            &mut request_redraw,
            &mut last_draw,
            frame_duration,
        )
        .await?;

        let event_outcome = process_ui_events(
            &app,
            &mut event_rx,
            &action_rx,
            &mode_registry,
            &action_dispatcher,
            term_size,
        )
        .await?;

        if event_outcome.exit_requested {
            break 'main_loop Ok(());
        }

        if event_outcome.launch_external_editor {
            let mut handoff = TerminalHandoff {
                app: &app,
                terminal: &terminal,
                event_reader: &event_reader,
                event_rx: &mut event_rx,
            };
            run_external_editor(&mut handoff, &action_dispatcher).await?;
            term_size = app.read(|app| app.ui.last_term_size).await;
            request_redraw = true;
        }

        if event_outcome.events_processed {
            last_input_event = Instant::now();
        }

        if event_outcome.resized {
            let terminal_size = current_terminal_size(&terminal).await;
            app.update(|app| app.ui.set_terminal_size(terminal_size))
                .await;
            term_size = app.read(|app| app.ui.last_term_size).await;
        }

        if event_outcome.request_redraw {
            request_redraw = true;
        }

        let theme_cursor_color = app.read(|app| app.ui.theme.input_cursor_color).await;
        if theme_cursor_color != active_cursor_color {
            apply_cursor_color_to_terminal(&terminal, theme_cursor_color).await?;
            active_cursor_color = theme_cursor_color;
        }

        let current_stream_id = app.read(|app| app.session.current_stream_id).await;

        let received_any = process_stream_updates(
            &action_dispatcher,
            &mut rx,
            term_size.width,
            term_size.height,
            current_stream_id,
        );

        if received_any {
            request_redraw = true;
        }

        let actions_applied = drain_action_queue(
            &app,
            &action_dispatcher,
            &stream_service,
            &mut action_rx,
            &mut action_queue,
            &mut TerminalHandoff {
                app: &app,
                terminal: &terminal,
                event_reader: &event_reader,
                event_rx: &mut event_rx,
            },
        )
        .await;
        if actions_applied {
            // An interactive command may have reclaimed a resized terminal.
            term_size = app.read(|app| app.ui.last_term_size).await;
            request_redraw = true;
        }

        let indicator_now = app.read(|app| app.ui.is_activity_indicator_visible()).await;
        let tool_prompt_now = app.read(|app| app.ui.tool_prompt().is_some()).await;

        if indicator_now != indicator_visible {
            indicator_visible = indicator_now;
            request_redraw = true;
            if !indicator_now {
                last_indicator_frame = Instant::now() - frame_duration;
            }
        }

        if indicator_now {
            let now = Instant::now();
            if now.duration_since(last_indicator_frame) >= frame_duration {
                request_redraw = true;
                last_indicator_frame = now;
            }
        }

        if tool_prompt_now != tool_prompt_visible {
            tool_prompt_visible = tool_prompt_now;
            request_redraw = true;
            if !tool_prompt_visible {
                last_tool_prompt_frame = Instant::now() - frame_duration;
            }
        }

        if tool_prompt_visible {
            let now = Instant::now();
            if now.duration_since(last_tool_prompt_frame) >= frame_duration {
                request_redraw = true;
                last_tool_prompt_frame = now;
            }
        }

        let image_pending = image_prepare::has_pending();
        let animating = indicator_visible || tool_prompt_visible;
        let in_input_burst = Instant::now().duration_since(last_input_event)
            < Duration::from_millis(INPUT_BURST_WINDOW_MS);
        let idle = !event_outcome.events_processed
            && !received_any
            && !request_redraw
            && !animating
            && !in_input_burst
            && !image_pending;
        let desired_poll_ms = if in_input_burst {
            INPUT_BURST_POLL_INTERVAL_MS
        } else if animating || image_pending {
            ANIMATION_POLL_INTERVAL_MS
        } else if idle {
            IDLE_POLL_INTERVAL_MS
        } else {
            ACTIVE_POLL_INTERVAL_MS
        };
        poll_interval_ms.store(desired_poll_ms, Ordering::Relaxed);

        if idle {
            tokio::time::sleep(Duration::from_millis(IDLE_SLEEP_MS)).await;
        } else if image_pending && !request_redraw && !event_outcome.events_processed {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    };

    event_reader_handle.abort();

    restore_terminal(&terminal).await?;
    terminal_session_guard.disarm();
    finish_pending_work(&app, &action_dispatcher, &mut action_rx, &mut action_queue).await;

    let should_print = app.read(|app| app.ui.print_transcript_on_exit).await;
    let terminal_width = current_terminal_size(&terminal).await.width;

    if should_print {
        app.update(|app| {
            let lines = app.ui.get_prewrapped_lines_cached(terminal_width);
            for line in lines {
                println!("{line}");
            }
        })
        .await;
    }

    result
}

#[cfg(test)]
#[path = "event_loop_tests.rs"]
mod event_loop_tests;

#[cfg(test)]
#[path = "key_flow_tests.rs"]
mod key_flow_tests;

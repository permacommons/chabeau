# Chabeau Architecture

> This document describes the code in the same checkout. Update it in the change
> that alters the behavior or files it describes.

## Contents

- **Orientation**
  - [System overview](#system-overview)
  - [Runtime model](#runtime-model)
  - [Making common changes](#making-common-changes)
- **Core**
  - [Runtime entry points and CLI flow](#runtime-entry-points-and-cli-flow)
  - [Chat session bootstrap](#chat-session-bootstrap)
  - [Core application state](#core-application-state)
  - [Core app state machine](#core-app-state-machine)
  - [UI loop and action system](#ui-loop-and-action-system)
  - [UI rendering and performance safeguards](#ui-rendering-and-performance-safeguards)
  - [Configuration orchestration and test isolation](#configuration-orchestration-and-test-isolation)
- **Model providers**
  - [Streaming pipeline](#streaming-pipeline)
- **Tools and MCP**
  - [Tool-calling and MCP execution pipeline](#tool-calling-and-mcp-execution-pipeline)
  - [Tool history](#tool-history)
  - [Built-in tools subsystem](#built-in-tools-subsystem)
  - [MCP configuration and authentication](#mcp-configuration-and-authentication)
  - [MCP client subsystem](#mcp-client-subsystem)
  - [Titles and keys of frames](#titles-and-keys-of-frames)
  - [Tool calls on the screen](#tool-calls-on-the-screen)
  - [Forms](#forms)
  - [MCP slash commands and prompt invocation](#mcp-slash-commands-and-prompt-invocation)
  - [Tool inspection and decode workflow](#tool-inspection-and-decode-workflow)
- **Characters and images**
  - [Characters, personas, and presets](#characters-personas-and-presets)
  - [Image model selection and image mode](#image-model-selection-and-image-mode)
  - [Image editing and viewing](#image-editing-and-viewing)
  - [Inline image pipeline](#inline-image-pipeline)
- **Reference**
  - [Stored data and environment variables](#stored-data-and-environment-variables)
  - [Test layout conventions](#test-layout-conventions)
  - [Source file tree](#source-file-tree)

## System overview
Chabeau is a terminal-first chat client that wraps OpenAI-compatible and native
Anthropic APIs behind a Ratatui interface. The runtime combines:

- Tokio for async orchestration.
- Reqwest for provider and MCP HTTP traffic.
- Ratatui + Crossterm for terminal UI/event handling.
- `rust-mcp-schema` types for MCP request/response modeling.

Primary crate roots:

- `src/main.rs` – process entrypoint.
- `src/cli/mod.rs` – argument parsing and command dispatch.
- `src/chat_loop/` – event loop, key bindings, executors, and drawing of the whole screen.
- `src/app/` – app state, controllers, actions, and reducers.
- `src/commands/` – slash-command registry and handlers.
- `src/ui/` – drawing primitives: themes, Markdown, layout, pickers, images.
- `src/core/` – config, providers, messages, saved sessions, streaming, built-in tools.
- `src/api/` – provider-neutral requests and events, and provider wire adapters.
- `src/auth/` – provider credentials and authentication prompts.
- `src/character/` – character card loading, caching, and import.
- `src/mcp/` – MCP client manager, transport adapters, permissions.
- `src/utils/` – small helpers.

### Layers
A module may use its own layer and the ones below it:

| Layer | Modules |
| --- | --- |
| Command line | `cli` |
| Interactive loop | `chat_loop` |
| Application state | `app`, `commands` |
| Drawing primitives | `ui` |
| Foundation | `core`, `api`, `auth`, `character`, `mcp`, `utils` |

`src/layering_tests.rs` enforces this for everything except test code. Code that needs
`App` belongs in `app` or above. When a lower layer needs a type from a higher one,
move the type down, as with `ToolCallRequest` in `src/core/tool_call.rs`.

See [Source file tree](#source-file-tree) for a file-by-file listing.

## Runtime model
The app is a single state object behind a lock, changed mainly by reducers and drawn
by one loop:

```text
 terminal keys ──► event reader task ──► UiEvent ──► key handlers
                                                         │ dispatch
 ChatStreamService ──► StreamMessage ──► event loop ─────┤
                                                         ▼
 executors (jobs, MCP, tools, model lists) ────► ActionQueue
        ▲                                                │ drained by the event loop
        │ spawn                                          ▼
        └──────────── AppCommand ◄── ActionQueue::apply_ready ──► next frame
```

- **State.** `AppHandle` (`src/chat_loop/mod.rs`) wraps `App` in an async mutex.
  Its `read` and `update` methods take synchronous closures, so the lock is never
  held across an `.await` inside them.
- **Changes.** Tasks and most key handlers send `AppAction`s through
  `AppActionDispatcher`. The event loop moves them into an `ActionQueue`, which
  applies them in order. Key handlers change `App` directly only for what the user
  is looking at or typing: scrolling, focus, selections, the text and cursor of the
  input, and the status line. Everything else is an action: the conversation, the
  session, settings, and results of background work. The one exception is the MCP
  session id, which executors store as soon as a server returns it.
- **Key order.** Once a key has queued an action, `process_ui_events` leaves later
  keys for the next pass, so they act on the state that the action led to.
- **Side effects.** Reducers and `update` closures run with the lock held, so a slow
  call in one freezes the interface. They must not touch files, the keyring or other
  programs. Such work is returned as an `AppCommand`, which `drain_action_queue` in
  `event_loop.rs` starts.
- **Blocking jobs.** `AppCommand::Blocking` carries a `BlockingJob`
  (`src/app/blocking.rs`): a `work` closure that runs on a blocking thread, and
  a `complete` closure that applies its result under the lock. Slash commands return
  one as `CommandResult::Blocking`. One job runs at a time. Until it completes,
  `ActionQueue` holds back submitted messages, slash commands, picker actions and
  exports, so that, for example, a message sent after a provider switch goes to the
  new provider. Streams, cancelling, and typing carry on. Quitting restores the
  terminal right away, then completes the jobs that were asked for before it.
- **Conversation log.** `LoggingState` (`src/utils/logging.rs`) queues text for a
  writer thread. A failed write is reported with the next logged message, or on exit.
- **Background work.** Executors copy what they need out of `App`, run without the
  lock, and report back by dispatching actions. Image preparation uses its own
  worker threads and signals a redraw when a payload is ready.
- **Interrupting a response.** Anything the user types that writes to the chat area
  interrupts a response in progress, so its text never has to continue past another
  message. Write such output with `ConversationController::add_command_output`.
  Commands that only open a picker or set the status line leave the stream running.
- **Late results.** Each turn has a stream id (`SessionContext.current_stream_id`).
  Actions carrying results include the id they were started with, and reducers drop
  those that fail `App::is_current_stream`. Changing the provider or model during a
  tool round also invalidates its continuation (`has_stale_stream_origin`).

## Making common changes
Each entry lists the places to touch, in order. Paths are relative to `src/`.

| To add | Start here | Then |
| --- | --- | --- |
| Slash command | Handler in `commands/handlers/` | Add a `Command` entry in `commands/registry.rs`; `/help` lists it from there. Add an entry in `chat_loop/palette.rs` |
| Key binding | Handler in `chat_loop/keybindings/handlers.rs` | Register it per `KeyContext` in `keybindings/mod.rs`, list it in `builtins/help.md` and `chat_loop/palette.rs`, cover it in `key_flow_tests.rs` |
| Text editing key | `input_edit_for_key` in `ui/input_edit.rs` | Applies to the text input and to forms |
| `chabeau set` key | Field in `core/config/data.rs` | Implement `SettingHandler` in `cli/settings/handlers/`, register it in `cli/settings/registry.rs` |
| Built-in tool | `BuiltinToolSpec` in `core/builtin_tools/mod.rs` | Implement it in `operations.rs`, add its id to `execute_tool`, update the expected tool count in `tests.rs` |
| File, config or keyring access | `BlockingJob::new` or `BlockingJob::save_config` | Return it from the reducer as `AppCommand::Blocking`, or from a slash command as `CommandResult::Blocking`. An action that can start a job must be listed in `waits_for_job` in `app/actions/queue.rs` |
| Other background operation | `AppCommand` variant in `app/actions/mod.rs` | Add an executor in `chat_loop/executors/`, start it from `drain_action_queue`, handle the resulting action in a reducer |
| Form | `Form` in `ui/form/` | Open it with `App.forms` (`app/forms.rs`) and handle the outcome in the function that you pass |
| Picker | `PickerMode` and `PickerData` in `app/picker/mod.rs` | Add a sibling file for its methods, handle selection in `app/actions/picker.rs` |
| Provider with a supported API | Entry in `builtins/models.toml` | Nothing else unless its model list or images need special handling |
| Provider wire protocol | `ProviderAdapter` in `api/adapters.rs` | Add an `AdapterKind` variant and a recorded stream in `api/fixtures/` |
| Image protocol | `ImageGenerationProtocol` in `core/image_generation.rs` | Set `image_protocol` in `builtins/models.toml` |
| Theme or preset | `builtins/themes.toml` or `builtins/presets.toml` | Nothing else |
| Scene in the trailer | `../trailer/takes.js` | Add it to `film.js` or `loop.js`, see `../trailer/README.md` |

Conventions that are easy to miss:

- Persist config changes with `Config::mutate`, not by saving a loaded copy. It rereads
  the file if it changed on disk, which keeps edits made since startup.
- Include the stream id in any action that carries results for a turn, and check it
  in the reducer.
- A background task that works on a copy of some state must not write the whole copy
  back, since the user may have changed the original. Send the result in an action
  and merge it, as `McpClientManager::adopt` does.
- Keep provider response shapes inside `src/api/`; the rest of the code sees only the
  neutral types.
- Do image decoding and scaling off the event loop.
- Pass the inline-image flag to both layout and scroll calculations, or their heights
  will disagree.
- User-facing behavior is documented in `docs/guide.md` and the other pages in `docs/`.
  `README.md` is a short introduction. Performance-sensitive changes get a Criterion bench
  (see `benches/README.md`).

## Runtime entry points and CLI flow
Execution starts in `src/main.rs`, then calls into `cli::main()`.

In `src/cli/mod.rs`, clap-parsed subcommands route to non-UI flows (`provider`,
`mcp`, `service`, `set`, `unset`, `themes`, `import`, `say`) or into the
interactive chat path. Global
flags such as `--debug-mcp`, `--disable-mcp`, and `--disable-tools` are resolved
here and threaded forward so behavior is consistent in both one-shot and
interactive execution.

The `provider` and `mcp` subcommand trees are implemented in
`src/cli/provider.rs` and `src/cli/mcp.rs` (including MCP OAuth grant flows);
`mod.rs` dispatches to their `handle_provider_command` and
`handle_mcp_command` entry points. Shared prompt/input behavior for CLI setup
flows lives in `src/utils/line_editor.rs`, with small required/optional/yes-no
prompt helpers in `src/cli/prompts.rs`. `set` and `unset` look up a
`SettingHandler` by key in the `SettingRegistry` under `src/cli/settings/`.

When nothing reads the output any more, as in `chabeau --version | head -1`, the
panic hook in `src/cli/closed_output.rs` ends the program without a message.
`SIGPIPE` stays ignored, so that an MCP server that stops can't end the chat.

## Chat session bootstrap
Interactive chat setup is handled by `src/chat_loop/setup.rs`.
`bootstrap_app(...)` loads configuration, resolves auth through `AuthManager`,
builds `App`, and chooses whether to launch provider/model pickers based on the
current config state. If `--session <id>` is provided, setup restores the saved
session after the app is built.

Saved-session restore uses the snapshot for transcript-facing context
(provider, model, base URL, tools, character/persona/preset, and UI settings)
but resolves credentials at load time. If the saved provider cannot be restored,
the session still loads and continues with the current startup provider while
showing a status warning.

## Core application state
The central runtime object is `App` (`src/app/mod.rs`), with session details
kept in `SessionContext` (`src/app/session.rs`).

Notable state domains:

- Conversation/history and UI mode/input focus.
- Picker state (model/theme/provider/character/persona/preset/effort/saved session/tools).
- Streaming lifecycle and pending tool calls.
- MCP manager, server enablement, built-in toolbox enablement, and per-tool
  approval memory.
- Tool inspection overlay state (`src/app/inspect.rs`).
- Saved chat session snapshots in `src/core/session_store.rs`.

## Core app state machine
The `App` runtime coordinates a reducer-style state machine where UI/input
intents are converted into `AppAction`s, reduced into in-memory mutations, and
optionally emitted as deferred `AppCommand`s.

Key modules and responsibilities:

- `src/app/ui_state.rs` — owns render-facing UI state (`UiState`), mode and
  focus transitions (`UiMode`, `UiFocus`), stream activity flags, and wrapped
  input cursor/layout coherence.
- `src/app/input_edit.rs` — applies editing commands to the text input. Each mode
  that accepts text maps keys through the shared table in `src/ui/input_edit.rs`
  after the mode-specific registry declines them.
- `src/ui/text_editor/` — the shared text editor. `TextEditor` holds one string with
  its cursor, selection and undo steps, and knows nothing about the app. An input area
  maps keys with `input_edit_for_key`, passes them to `TextEditor::apply` with the
  width that the text wraps at, and draws `TextEditor::lines`. `apply` returns whether
  the command made a difference, so that a key can do something else at the edge of the
  text. All positions are byte offsets, and the cursor never stops inside a grapheme or
  placeholder. Every change replaces one range of the text, which is what undo stores.
  `src/core/text_wrapping.rs` decides line breaks for both cursor movement and drawing.
  The main input and form fields use it.
- `src/app/conversation.rs` — owns transcript/session mutation logic through
  `ConversationController` (message append/finalize, retry/refine lifecycle,
  status updates, stream token setup).
- `src/app/picker/mod.rs` — owns `ActivePicker` data for model/provider/
  theme/character/persona/preset/effort/saved-session/tools flows and inspect metadata
  backing, plus the shared open/filter/sort/title helpers. Mode-specific
  `PickerController` methods live in sibling files: `model_provider.rs`
  (model/provider pickers and preview revert), `theme.rs`, `roleplay.rs`
  (character/persona/preset pickers), `effort.rs`, `tools.rs` (checkbox-based built-in
  tool enablement picker), and `commands.rs` (search of the command palette).
- `src/chat_loop/palette.rs` — the command palette. An entry stands for a slash
  command, a Ctrl+X command or a shortcut and runs it the usual way, so nothing is
  implemented twice. A test checks that every slash command has an entry.
- `src/app/actions/mod.rs` — root action and command contracts, plus
  top-level reducer fan-out (`apply_action`).
- `src/app/actions/queue.rs` — `ActionQueue`, which decides which actions can
  be applied while a blocking job runs.
- `src/app/blocking.rs` — `BlockingJob`, for work that must not run while the
  app lock is held.
- `src/app/actions/streaming/` — stream-side reducer entrypoint for
  stream chunk handling, MCP callbacks, tool permission flow, client-side MCP
  tool argument validation against cached `input_schema` via precompiled
  validators, and command emission for async MCP/tool/sampling work.
- `src/app/actions/picker.rs` — reducer for picker navigation/filter/apply
  flows and provider→model transition command dispatch.
- `src/app/actions/input/inspect.rs` — reducer for tool inspect overlay
  open/toggle/step/copy/decode transitions.

### One streaming turn: input to rendered mutation
1. In the event loop (`src/chat_loop/event_loop.rs`), an Enter key submit is
   mapped by keybinding/input handlers to
   `InputAction::Command(ProcessCommand)` through `AppActionDispatcher`.
2. `apply_action` in `src/app/actions/mod.rs` routes the action to
   `actions::input::handle_input_action`, which calls into the command reducer.
3. The command reducer parses commands/messages. For message input, it converts
   to `StreamingAction::SubmitMessage`, and `actions::streaming` delegates submit
   handling to `streaming::lifecycle`, which uses `ConversationController`
   (`src/app/conversation.rs`) to:
   - start stream state (`UiState::begin_streaming`),
   - push the user message,
   - append an assistant placeholder,
   - build API history,
   - return `AppCommand::SpawnStream`.
4. The event loop hands the stream command to `ChatStreamService::spawn_stream`
   and turns the resulting stream messages into
   `StreamingAction::AppendResponseChunk` (plus tool/MCP actions as needed).
5. Each chunk is reduced back through `actions::streaming`, which appends text
   via `ConversationController::append_to_response`, updating transcript content,
   scroll position, and `UiState` render fields.
6. On completion/error, reducer paths finalize state (`finalize_response`,
   `UiState::end_streaming`), add system/app messages when needed, and the next
   render pass reads updated `UiState`/messages to paint the terminal.

## UI loop and action system
The interactive event loop is centered in `src/chat_loop/event_loop.rs` and
re-exported through `src/chat_loop/mod.rs` as `run_chat(...)`.

Supporting modules:

- `src/chat_loop/keybindings/` – mode-aware key routing.
- `src/chat_loop/modes.rs` – key handling for block, message, and picker
  selection modes, plus input submission.
- `src/chat_loop/lifecycle.rs` – transactional terminal setup, RAII cleanup,
  best-effort restoration, and cursor styling.
- `src/chat_loop/event_reader.rs` – pausable input reader with generation-tagged
  acknowledgment handshakes so terminal input stays exclusively with the external
  editor.
- `src/utils/editor.rs` – external editor command parsing and async editor
  process execution.
- `src/utils/terminal_handoff.rs` – RAII guard that suspends and restores TUI
  terminal features. Raw mode is disabled for editors and kept for PTY-backed
  interactive commands, whose input is relayed byte for byte.
- `src/chat_loop/executors/` – background task spawners for model loading,
  image generation, built-in tools, MCP init, MCP tool/prompt execution, sampling
  callbacks, and blocking jobs.

Editor (Ctrl+T) and interactive command handoffs share `TerminalHandoff::run` in
`event_loop.rs`. When Ctrl+T requests an editor handoff, the loop drains queued input under an
acknowledged reader pause, suspends raw mode and TUI terminal features, runs the
editor asynchronously, restores the session terminal state even on failure, drains
stale input, refreshes terminal dimensions, clears the TUI, resumes input, and
dispatches the editor outcome. The event reader runs as a dedicated task,
so pauses wait for an in-progress native poll/read to finish before the editor takes
terminal ownership.

`AppActionDispatcher` and reducers live in `src/app/actions/` and translate
UI intents into state mutation plus deferred `AppCommand`s.

## UI rendering and performance safeguards
The primary renderer is `src/chat_loop/renderer/`. It also updates the
input scroll offset on every frame from the drawn input height, so edits, text
replacement, and terminal resizes need no separate scroll bookkeeping.

`UiState` caches the wrapped chat lines and the starting code-block index and
image placement ID of the final message. When only that message changes, the
renderer replaces its lines and metadata in place. Tool messages still need a
full layout because neighboring calls and results affect how they appear.

`renderer/transcript.rs` only copies
and highlights the visible ones, so the length of the chat doesn't affect the time per frame.
`benches/frame.rs` measures this.

The terminal reader adjusts its poll interval to activity. Independently, the chat
loop waits for terminal input, stream updates or actions until the next frame is
due. Each inbox keeps the message that woke the loop at the front of its queue,
so the usual action and key ordering still applies. Without a pending frame,
the loop checks background state every 50 ms, or every 5 ms while images are
being prepared.

## Configuration orchestration and test isolation
Config reads/writes are serialized through `ConfigOrchestrator`
(`src/core/config/orchestrator.rs`). `Config::mutate` changes what is in the file at that
moment, under a lock (`config.lock`) that other running Chabeaus respect. There is no function
that saves a whole `Config`, as it could undo what was changed since it was loaded. Whoever
asks the user something first, such as `chabeau mcp edit`, applies only the answers
(`apply_changes`).

Unit tests cannot reach real user data or desktop settings, even if they set up
nothing:

- `Config::load` returns the default config and `Config::mutate` saves nothing.
- The config and data directories resolve to a path under the system temp
  directory. `CHABEAU_CONFIG_DIR` and `CHABEAU_DATA_DIR` values inherited from
  the shell are ignored.
- `open_entry` in `src/core/keyring.rs`, the only place that opens keyring
  entries, returns an empty in-memory credential. The key file isn't used.
- `detect_preferred_appearance` in `src/ui/appearance.rs` gives no hint instead of
  asking the desktop, so the default theme is always dark.

Tests that need persistence use the helpers in `src/utils/test_utils.rs`, which
redirect it to a temporary directory. These protections depend on `cfg(test)`,
so they do not cover benchmarks or integration tests in `tests/`.

## Streaming pipeline
Provider streaming transport is implemented in `src/core/chat_stream.rs`.
The SSE framer joins each event's data fields at the blank-line delimiter.
An EOF with pending event data, or data that is not UTF-8, ends the stream with an
error.
`ChatStreamService` only frames transport data and consumes normalized events;
it does not select endpoints or decode provider response shapes. It propagates
cancellation/error signaling back to the UI loop.

`src/core/retry.rs` decides whether a failed chat request is sent again. `StreamOutput`
holds a temporary failure back if no text, image or tool call was passed on, since
another attempt would repeat them. Otherwise, the failure is shown as an error. Retries
follow `x-should-retry`, `Retry-After` and Google's `retryDelay`. If the provider asks
for more than a minute, or a spending limit was reached, the error is shown at once.
`StreamMessage::Retrying` carries the status text. MCP sampling, the Run prompt tool and
image generation don't retry.

The adapter boundary lives under `src/api/`. `neutral.rs` owns the request
model (`ChatRequest`, `ChatMessage`, tool definitions and calls) and the event
model (text/tool/reasoning/status deltas, usage, completion, and
provider failures). `adapters.rs` owns endpoint selection, request encoding,
and response decoding. Provider resolution binds the adapter and auth mode to
the active endpoint and credentials. Chat, headless streams, and MCP sampling
use those session settings. Each stream has its own decoder, which keeps the
selected OpenAI choice or assembles Anthropic assistant content blocks.
Requests that carry `x-api-key` use a shared HTTP client that follows
redirects only within the original scheme, host, and port.

The Anthropic decoder releases a validated tool batch at `message_stop` after
a `tool_use` stop reason. Every block delta and stop in the batch must have a
matching start. The decoder uses each block's initial input when the stream
carries no argument fragments. The continuation groups the tool results in one
user message.

The Responses decoder (`adapters/responses.rs`) shows text as it arrives, but takes
tool calls from finished output items when the response completes. Requests are
stateless (`store: false`) and carry the whole conversation. Tools are sent with
`strict: false`, because the API otherwise makes optional parameters required. The
`phase` of assistant messages is part of the replayed items, so earlier turns are sent
without it. Of the built-in providers, only OpenAI uses this protocol. An
OpenAI-compatible server set with `OPENAI_BASE_URL` gets Chat Completions.

Adapters must emit `Completed` when provider-native completion metadata arrives;
the transport also closes a stream cleanly at EOF, so protocols do not need an
OpenAI-style `[DONE]` sentinel. Provider-specific events that do not mutate the
conversation remain typed status, reasoning, or usage events until the
consumer decides how to expose them.

### Reasoning effort
`ChatRequest::effort` is sent as `reasoning_effort` (Chat Completions),
`reasoning.effort` (Responses) or `output_config.effort` (Messages), and left out
if unset. `App::effort` resolves it for each new turn: the session's choice for the
provider and model, then `default_efforts` from the config. A turn's requests all use
the same level, which `StreamContinuation` carries, because reasoning sent back and
cached prompts can depend on it. `chabeau say` uses the saved default. MCP sampling and
the Run prompt leave it to the provider.

`/effort` fetches the model list first. `ModelInfo::effort_levels` distinguishes
models with known levels, models known to have none, and `None`, where the provider
doesn't say and the standard levels are offered.

### Reasoning replay
Models continue from tool results better with the reasoning that led to the calls, and
some providers require it. When a response calls tools, its decoder emits a `Replay`
that the next request sends back on the assistant message, next to its text:

| `Replay` | Sent by | Sent back as |
| --- | --- | --- |
| `AnthropicBlocks` | Anthropic | The original content blocks in order, including text and tool calls |
| `ResponseItems` | Providers with the Responses API | The original output items in order, including text and tool calls |
| `ReasoningDetails` | OpenRouter, Venice | `reasoning_details`, with streamed fragments joined |
| `ThinkingChunks` | Mistral | `thinking` chunks in `content`, before the text |
| `CallExtras` | Gemini | `extra_content` on the tool calls it came with, which holds a required signature |
| `ReasoningText` | Cerebras, some models on OpenRouter | `reasoning`, only to these two, because others may reject the field |

All except `ThinkingChunks` and `ReasoningText` may be signed or encrypted, and that can
cover everything before them. While they
are in use, requests keep the original prefix instead of refreshing the system notes,
tools and image list.

Gemini streams tool calls whole and without an `index`, so `OpenAiCalls` tells calls apart
by their ids, or by their names if those are missing too.

`StreamDecoder::starts_reasoning` finds where each stretch of reasoning begins. The
transport then sends `StreamMessage::Thinking`, and the activity indicator is labeled
`[thinking]` until the next text, image or tool call.
Providers that don't stream any sign of reasoning get the plain indicator.

Replay covers the current turn only. It stays in memory
(`ToolPipelineState`, `StreamContinuation`) and is dropped at the next user message, or
if the provider connection or model changes. It is not saved or available through
`chabeau_instant_recall`. Anthropic, Mistral and Cerebras recommend or support keeping it
for later turns too. For signed reasoning, that would need every earlier part of the
conversation to stay the same, but the image list moves with each user message.

### Thinking panel
The text of the reasoning arrives as `StreamMessage::ThinkingText` and is kept in
`ThinkingPanel` (`src/app/thinking.rs`) for the current turn, even while the panel is
hidden. It is never part of the messages. Only the last paragraph is wrapped again when
text arrives.

Some providers only send the text on request. `needs_thinking_request` decides who is
asked while the panel is open. Asking must not change how a model answers, so Claude
models that don't think by default are left alone. If a provider rejects the request with
an error about thinking, `StreamRequest` sends it again without asking and remembers this
for the model until Chabeau exits. Gemini's compatible API puts thoughts into the answer,
in `<thought>` tags at its start, which `ThoughtTags` takes out. It also can't combine its
thinking settings with `reasoning_effort`, so `gemini_thinking_config` translates the effort.

The rest of the UI treats the space left by the panel as the size of the terminal:
`UiState::last_term_size` excludes the panel, and the main loop updates it before each
frame. Use `current_terminal_size` where the real size matters. The input keeps the full
width, which `UiState::input_width` works out from the width of the chat.

### Conversation compaction

A checkpoint lives on the first user message after its covered prefix.
`core/compaction.rs` numbers turns from one, counting user messages only. This gives
future history recall a reference into the current session independent of display
notices and saved array offsets. The transcript remains the source of truth. Cutting
history drops checkpoints along with their anchors. In-place edits invalidate later
checkpoints and forgetting server data clears them all.

`app/compaction.rs` runs one tool-free completion through the active provider.
Cancellation, stream identity and the conversation fingerprint guard the result.
`assemble_api_messages` projects the latest checkpoint as a synthetic user request
for a summary and an assistant reply. This keeps the history user-first for strict chat
templates. Tool rounds are reconstructed for the retained turns. System instructions and
presets are built normally. A summary never becomes a system instruction.

### Output limits, caching and usage
Requests normally carry no output limit. For protocols that require one
(`ProviderAdapter::requires_max_tokens`), `core/model_info.rs` reads the model's
maximum from the provider and remembers it for the life of the process. Failed
lookups are remembered too, as `FALLBACK_MAX_TOKENS`, so a gateway without a model
endpoint delays one request at most. A custom provider's `max_output_tokens` takes
precedence.

`Completed` carries a `FinishReason`. If the response is incomplete, the transport
sends `StreamMessage::Incomplete` before `End`. The reducer shows a warning and
drops the response's tool calls, because their arguments may be incomplete.

`ChatRequest::cache_prompt` is set only for chats, and only where caching has to be
requested. The Anthropic adapter ends a cached prefix at the last message. Messages
marked `transient`, such as the image list, are missing from the next request, so
another prefix ends before the first of them: Anthropic only finds a cached prefix where an
earlier request ended one. For Chat Completions, a top-level field ends the prefix at the
last message for Claude, and other prefixes are marked in the message itself. Which Qwen
models need markers on OpenRouter comes from its model list: those with a price for cache
writes (`lists_cache_requests`). The Responses API only has
the top-level field, so there a moved image list means that nothing is found.

A cached prompt only helps if the next request reaches the same server.
`ChatRequest::routing_key` tells OpenRouter, Mistral and Venice which requests belong
together. Its value is `SessionContext::conversation_key`, a random ID that `/clear` and
loading a session replace. `CacheSettings` holds what a custom provider's configuration
says about markers and the field for the ID, and takes precedence over the fixed rules. It stays the same when the model changes. It is separate from
the ID of saved sessions, so that nothing stored on disk is tied to a provider's logs.

`Usage::input_tokens` always includes cached tokens, although
Anthropic reports them separately. `Usage::output_tokens` always includes reasoning,
which Gemini's compatible API and xAI only include in the total.

`UsageLog` (`src/core/usage.rs`) holds the totals for `/usage`. Every attempt to send a
chat request gets a `RequestUsage`, which adds itself to the totals when it is dropped, so
interrupted requests count too. It also counts for the latest user turn, but only if it
started in that turn. `UsageLog::start_turn` belongs where the user causes a new reply,
not where a reply continues after tool calls or is asked for again without tools.
`SessionContext::usage` only holds the latest request, and
shows how full the context is. The context size comes from the provider's model list.
Chat Completions streams only report usage if asked with `stream_options`, which some
providers reject. They then get the request again without it, and aren't asked again until
Chabeau exits. Once a provider has accepted the field, a rejected request is not repeated.
If the current model's size is missing once its usage is known, the main loop looks it up
in the background, once.

### Differences between providers
Many providers share a protocol, but not its details. `core/provider_quirks.rs` holds the
fixed rules for this, by protocol, base URL and model: who has to be asked for caching,
usage or thinking, and who needs media or reasoning in another form. Put new exceptions
there, not where the request is built.

`core/model_info.rs` holds what Chabeau finds out while it runs: the entries of every model
list that is fetched, output limits, and what a provider has refused. `ModelTarget` names a
model and how to reach its provider. It answers questions about the model and looks it up,
in the background or before a request.

### User attachments
A file attached with `/attach` becomes a `UserAttachment` with a label, such as
`[Image #1]`, that is unique in the conversation. The label is ordinary text in the
input and in `Message.content`. `UiState::attachments` holds the files that unsent text
can refer to, and the text alone decides which of them are sent:
`ConversationController::add_user_message` takes the ones whose labels it contains. This
way undo, drafts, queued messages and the external editor need no special handling.
Files given with `--attach` are put into the input the same way. If a session is loaded
afterwards, `UiState::renumber_attachments` resolves labels that it already uses.
The text editor keeps the cursor out of the labels, so they can only be deleted whole.

Terminals don't pass on pasted images, so Ctrl+V reads the clipboard itself, in a
blocking job (`ComposeAction::PasteClipboard`). An empty bracketed paste, which some
terminals send for an image, does the same but ignores text.

Copying uses the original text, not what is on the screen: messages keep their Markdown,
and `CodeBlockMeta::source` has the code of a block as it was written, with its tabs.

Images are scaled when they are attached and stored in `Message.images`. Text files are
stored in `Message.files` and appended to the message in requests. Every request
includes all of them. PDFs, audio and video are stored in `Message.media`, and each
adapter sends them in its API's format. Poe needs audio and video as generic files
(`ChatRequest::media_as_files`), or it drops audio without an error.

Just before sending, `core/input_support.rs` leaves out attachments that the model is
reported not to accept, and puts a note for the model in their place. Files with unknown
support are sent, so that the provider can reject them.

The same check runs on the draft, so that the user knows before sending. The event loop
starts one lookup in the background when an attachment is in the input, and the renderer
derives the warning from the input and the current model
(`App::rejected_attachments`). `chabeau say` waits for the lookup and refuses to send.

**Decision: no text extraction.** Chabeau either supports a file type properly or not at
all. A supported file goes to the model in its original format, through an API that
accepts that format. Chabeau doesn't extract text from PDFs, Office documents or other
formats as a substitute, because that silently loses layout, images and charts, and the
user can't tell what the model actually saw. If a file can't be sent properly, Chabeau
says so. This also applies to providers that extract the text themselves, such as Venice
for all files and OpenAI for Office documents. Files that are already plain text are
included as they are. Scaling an image down is fine, since the model still sees the
image.

### Message types
A message has a different type in each place it lives, because each holds things the
others must not:

| Type | Used for | Only it has |
| --- | --- | --- |
| `Message` in `core/message.rs` | The transcript | App notices, pictures to show, tool entries |
| `ChatMessage` in `api/neutral.rs` | One request to a model | System prompts, notes for the model, reasoning to send back |
| `StoredMessage` in `core/session_store.rs` | Saved sessions | A stable file format, with images as file references |

`ConversationController::assemble_api_messages` builds the request from the
transcript, and adapters write it straight to each provider's JSON.

## Tool-calling and MCP execution pipeline
MCP tool/resource context is injected when building requests in
`src/app/streaming.rs`.

Runtime tool execution and follow-up flow are dispatched from
`src/app/actions/streaming/`. For the tool calls of a response, `tool_resolution.rs` finds out
what each is for and checks its arguments (`tool_validation.rs`), `tool_queue.rs` runs them
one after another and then continues the turn, and `tool_calls.rs` handles the user's decisions
and the results. Other modules handle sampling, questions from servers, and errors.

## Tool history
Completed tool calls are part of the conversation. `Message.tool` holds the data
behind a tool message (`ToolEntry` in `src/core/tool_history.rs`): the call with its
arguments, or the result with its full text and files. `ToolPipelineState` only
covers the round in progress, so anything that cuts, clears, saves or replaces the
transcript handles tool calls too.

What the model sees is worked out for each request and never changes what is stored:

- `ToolRounds` writes earlier calls where they happened, each followed by a result.
  Providers reject requests where one is missing, so a call without a result is
  reported as cancelled.
- The server's `tool_payloads` setting decides whether an older result is sent in
  full or as a note with its size and call id. Results of the current turn and very
  short ones are always sent.
- `chabeau_instant_recall` reads the stored text back (`src/core/recall.rs`): a range,
  or the passages around a search term. The amount is limited unless the model asks
  for more, because MCP results have no size limit. Recalled text is only sent during
  the current turn and is not stored again. The transcript keeps a `RecallRecord` with
  the call and how much was found, which is left out of later requests.
- `describe_calls` turns calls into plain notes for a request without tools, and for
  calls made with another provider, which may not accept their ids.
- Call ids are made unique within the conversation (`unique_call_id`), because some
  providers number their calls from zero in every response.

Binary data is taken out of a result when it arrives and leaves a placeholder such as
`[attachment img_…: image/png, 412 KB]`. Images go to `Message.images`, and other
files to `ToolResultRecord.files` (`src/core/attachments.rs`). The placeholder has no
path, since that would tell the provider about the user's directories. File names
suggested by a tool are only displayed, never used to decide where to write.

## Built-in tools subsystem
Chabeau's optional built-in toolbox lives in `src/core/builtin_tools/` and
shares the MCP tool-call pipeline while avoiding MCP transport/protocol work:

- `mod.rs` – static tool specifications, JSON schemas, model-facing
  `builtin_*` definitions, enablement filtering, schema validation, preamble
  loading, and in-process dispatch. The reserved pseudo-origin is `builtin`.
- `operations.rs` – file read/write (create, overwrite, append, replace), HTTP(S)
  fetching, web search (Brave when configured, otherwise anonymous Exa),
  consolidated model/provider directory (`builtin_models`), stateless nested
  prompt requests for chat and image models, and image viewing for the current
  model. Generated images are returned as MCP-style content blocks for inline
  transcript display. Interactive execute_command requests are
  handed off to the event loop instead of running in-process; the terminal is
  suspended and the command runs in a PTY with captured output, using the normal
  tool approval/YOLO policy.
- `command.rs` – shell commands. Each runs in a session of its own, so that a timeout or a
  cancelled call stops everything it started. It is over when the shell is, even if a
  background program still has the output open; the output is read on then, as the program
  would fail otherwise.
- `local_address.rs` – keeps `builtin_fetch_url` from opening local addresses, unless
  `allow_local_addresses` is set. It checks the URL, each redirect, and in the resolver of the
  client also what a name stands for, so that it can't change between check and connection.
  If a proxy is in use, the proxy resolves names, and only literal addresses and `localhost`
  are refused.
- `memory.rs` – atomic global key/value JSON store (`memory.json` in the
  data directory) with key/value size limits.

Configuration lives in `Config::builtin_tools` (`BuiltinToolsConfig` with
`enabled` tool ids, global `yolo`, `cross_provider_access`,
`allow_interactive_commands`, `allow_local_addresses`, and `fetch_user_agent`). Permission scopes gate and reshape tool schemas
dynamically: cross-provider access exposes `resource`/`provider` on
`builtin_models` and optional `provider` on `builtin_run_prompt`; interactive
commands expose the `interactive` argument on `builtin_execute_command`. `/tools`
opens a grouped checkbox-style `PickerMode::Tools` picker backed by
`src/app/picker/tools.rs`, with rendering extracted to
`src/chat_loop/tools_picker.rs` on top of the reusable `src/ui/detail_modal.rs`
responsive split-modal layout. A separate Permission scopes section sits above
the tool groups. Selections and `/yolo tools on|off` persist to `config.toml`;
built-in yolo is independent of MCP per-server settings. `--disable-tools` sets
`SessionContext::tools_disabled` so enabled tools are hidden and rejected for
that session only.

Tool advertisement happens in `src/app/streaming.rs`: enabled built-ins
are merged with MCP definitions only when tools are not marked unsupported and
the session is not tools-disabled. Once any MCP or built-in tools are present,
the shared `chabeau_instant_recall` definition is added once; its dispatch
shortcut looks up earlier results of both origins in the transcript. A compact built-in preamble
(`src/builtins/builtin-tools-preamble.md`) is injected when built-ins are
present. Calls are parsed/validated alongside MCP calls in
`src/app/actions/streaming/`, permission-gated through the shared prompt
and `ToolPermissionStore`, and dispatched via `AppCommand::RunBuiltinTool` to
`src/chat_loop/executors/builtin_tools.rs`, which executes in-process and
returns through `StreamingAction::ToolCallCompleted`. Results are typed as
`ToolCallOutput` (`src/core/tool_call.rs`): only `Structured` MCP-style payloads
are inspected for `isError`, images and other files, while `Text` output from built-in tools is
never interpreted. A disabled tool or
invalid arguments produce tool-error results before any permission prompt.

`prepare_tool_flow` passes each model-issued call to `resolve_tool_call`, which
picks a resolver by origin (built-in, MCP resource list/read, instant recall, or
MCP tool) and returns either a queued request or a `PendingToolError`. Built-in
availability rules live in `builtin_tools::check_available`; they are applied
there and again at execution time by `check_builtin_tool_gate`, because settings
can change while a permission prompt is open.

## MCP configuration and authentication
MCP server configuration is defined in `src/core/config/data.rs`
(`McpServerConfig`). It includes transport mode, URLs/commands, env/args,
optional headers, tool allow-lists, protocol version, payload retention policy,
and the per-server `yolo` flag.

HTTP auth tokens and OAuth grants are stored via `McpTokenStore` in
`src/core/mcp_auth.rs`. The browser flow and token refresh live in `src/core/oauth.rs`.

If an authorization server supports it, Chabeau's client ID is the address of a document that
describes it, `https://permacommons.org/chabeau/client.json`. The document is part of the
website's repository, and lists a redirect URI with a fixed port (`DOCUMENT_PORT` in
`sign_in.rs`), since some servers don't accept others. If that port is taken, a random one is
used. Released versions depend on the document, so its address and port must not change.

`src/core/oauth/client.rs` otherwise registers Chabeau with the server, and adds the client's
ID and secret to requests the way the server supports. The secret is part of the stored
grant, as refreshing and revoking tokens need it too. It is only used for the authorization
server that it was entered for.

`src/core/oauth/sign_in.rs` has the steps of a sign-in (`SignIn`): prepare, identify
Chabeau or enter a client, and wait for the browser. `chabeau mcp oauth add` reports them in the shell. In the
app, `src/chat_loop/executors/mcp_sign_in.rs` runs them in the background and sends
`SignInUpdate`s to `src/app/mcp_sign_in.rs`, which keeps a dialog open until the end. Closing
the dialog cancels the work. Stored tokens are only replaced once the new sign-in has worked.
After a server has been saved in its form, a 401 (`McpHttpAuth::needs_sign_in`) starts the
sign-in, if the list of servers is still open.
If a server refuses a call for lack of permissions, `McpHttpAuth` remembers which ones it
named, and the next sign-in asks for them.

`src/core/oauth/discovery.rs` follows the authorization rules of the MCP specification. A
request without a token shows where the server describes its authorization servers and
which scopes it wants. Metadata is only used if it is about the MCP server or the issuer
that it was requested for, and if it states support for PKCE. All token requests name the
MCP server as their `resource`, and callbacks must come from the expected issuer (`iss`).

`scripts/mcp-conformance` checks the MCP client, including the sign-in, with the official
conformance suite. The suite starts `examples/mcp_conformance_client.rs` for each test,
which uses the same code as the app and stands in for the user and the browser.

`McpHttpAuth` (`src/mcp/client/auth.rs`) holds the access token of a connected server.
Every copy of the server's state and every pending request shares it. If the server
answers 401, `transport_http` asks it for another token and repeats the request. It
prefers a stored token that another process has replaced, and otherwise refreshes the
grant. Refresh tokens may only work once, so renewals of a server wait for each other,
and run to the end if the request is cancelled.

## MCP client subsystem
The MCP client implementation is organized under `src/mcp/client/`:

- `src/mcp/client/mod.rs` – `McpClientManager`, per-server runtime state,
  connect/refresh orchestration, and cached compiled JSON Schema validators for
  MCP tool input schemas.
- `src/mcp/client/auth.rs` – shared access tokens of HTTP servers and their renewal.
- `src/mcp/client/connection.rs` – `McpConnection`, a copy of what requests need to know about a
  server, so that they can run without the manager.
- `src/mcp/client/operations.rs` – protocol-level operations such as
  `execute_tool_call`, `execute_resource_read`, `execute_prompt`, and helpers for
  client result/error responses.
- `src/mcp/client/protocol.rs` – request/response parsing/normalization helpers.
- `src/mcp/client/request.rs` – requests, their metadata and the HTTP headers that repeat it.
- `src/mcp/client/input.rs` – input that servers ask for while they handle a request.
- `src/mcp/client/tool_headers.rs` – tool arguments that a server wants to see in headers.
- `src/mcp/client/transport_http.rs` and `src/mcp/client/transport_stdio.rs` –
  transport-specific client behavior.
- `src/mcp/client/tests.rs` – focused manager/transport tests.

Version 2026-07-28 of the protocol replaced the handshake and sessions with metadata in every
request. `McpServerState::negotiated_protocol_version` says how to talk to a server, and
`request::is_modern` tells the two kinds apart. When it connects, Chabeau sends
`server/discover`. Older servers don't know this request, so any answer that isn't a valid
one leads to `initialize`. A stdio server that stays silent gets `initialize` as well after
two seconds, and the first useful answer counts, since it may only be slow to start. If it
quits, it is started again for the handshake. A `protocol_version` in the settings skips all
this. Requests are built as JSON, because the types of `rust-mcp-schema` stop at 2025-11-25.

Messages from servers are decoded in `src/mcp/message.rs`, which keeps results as raw JSON.
The types of `rust-mcp-schema` drop unknown fields, such as the `$defs` that tool schemas
refer to, so tools have a type of their own in `src/mcp/tools.rs`.
`McpClientManager::offered_tools` decides which tools models get and under which names. It
is used both to build requests and to find the server that a call is for.

The connections answer pings without the app, and send `notifications/cancelled` when a
request that has been sent is dropped or times out. Over HTTP, servers without a handshake
notice that the connection is closed instead.

`src/mcp/events.rs` handles what servers send on their own initiative. Each connection
reports to an `McpEventSink`, which passes on requests such as sampling. When a server says
that its tools, resources or prompts changed, the sink marks the list in `StaleLists`,
which all copies of the server's state share, and wakes the app. Everything else, such as
progress and logs, is dropped there, before it causes work in the app.

Servers without a handshake can't send requests. If they need something, such as sampling,
they answer with `resultType: "input_required"`. `client/input.rs` then passes the question
to the app as if it were a request, with an ID that only Chabeau uses. `send_answer`
hands the app's answer back to the waiting call, which repeats its request with the answer and the server's `requestState`. There is no way to tell the server
that the user declined sampling, so the call ends with an error result for the model.

Requests have a time limit (`TimeLimit` in `client/input.rs`), except for tool calls, which
only have one if the user sets `tool_timeout`. A lost connection or a server that quits ends
them anyway. The limit pauses while the app owes the server an answer: for questions to the
user without a limit, for sampling for five minutes. Progress starts it again.

What servers say about themselves is a claim, not a fact. Hints such as `readOnlyHint` are
shown, and only have an effect after the user allowed the read-only tools of a server.
Instructions are added at the end of the system prompt, each in a section that names the
server and that it can't end itself.

Tool calls ask for progress reports, with the request's ID as the token. `ProgressReports`
(`src/mcp/progress.rs`) keeps the latest one per open call, and the renderer reads it when it
draws the activity indicator anyway. Frequent reports therefore cause no events or redraws.

Questions to the user ("elicitation") arrive as raw JSON, as the types of `rust-mcp-schema`
would sort the fields by name. `src/app/elicitation.rs` turns them into a form and its
outcome into the answer, and checks the addresses of web pages.
`src/app/actions/streaming/elicitation.rs` opens the form and sends the answer with
`AppCommand::AnswerMcpServer`. It doesn't look at tool permissions, so only the user can
answer. Older servers can also end a request with error `-32042` and a list of pages that the
user has to open; `client/input.rs` asks about each and then repeats the request.
Addresses go to the browser through `src/utils/browser.rs`, which never uses a shell.

`AppCommand::ReloadMcpLists` loads the marked lists in the background. Reports that
arrive close together lead to one reload, and only one runs per server at a time. The old
lists stay in use in the meantime, so sending a message never waits. Only the result of an
MCP tool call does, for a second at most, if the server reported during the call that its
tools changed. The model then sees the result together with the new tools. A list of tools that is the same as before is not replaced: a changed request
can't use the provider's prompt cache.

The listener of an HTTP server reconnects with growing pauses, and continues with
`Last-Event-ID` if the server supports that. Otherwise it marks all lists, as it may have
missed changes. It stops if the server doesn't offer a stream, or once the last copy of the
server's state is gone. Servers without a handshake only report what was asked for, so the
listener sends `subscriptions/listen` for the lists that they can report. The answer is the
stream; over stdio, reports arrive between other messages.

Servers of the older protocol may close the stream of a response before they send it, so that
long requests don't need an open connection. If the stream had an event ID, `read_answer`
continues it the same way, after the pause that the server asked for. The time limit of the
request still applies, and a server that can't be reached is tried five times. An ID only
counts once its event is complete, as a message could be lost otherwise.

Servers without a handshake also say how long a list is valid (`ttlMs`). `StaleLists` keeps this for lists
whose changes aren't reported. `McpClientManager::reload_expired_lists` runs when the user
sends a message and reloads those that are too old, at most once a minute. The message goes
out with the old list, and nothing waits for the new one.

`src/mcp/transport/` has the interface that both transports share, and reads the event streams
of HTTP servers. The connections themselves are in `client/transport_http.rs` and
`client/transport_stdio.rs`.

Permission memory lives in `src/mcp/permissions.rs`.

Built-in external services live in `src/core/services.rs` (Brave/Exa
definitions, env-over-keyring API key resolution, and keyring storage) with CLI
management in `src/cli/service.rs` and `chabeau service list/add/remove`.

## Titles and keys of frames

Every frame always has its name at the top. Only the one that takes the keys shows them, at
its bottom edge (`KeyBar` in `src/ui/key_bar.rs`), so keys are never described in a frame
that they don't apply to. While a dialog is open, the input only keeps its name and
the draft. The transcript and the thinking panel belong to the chat, so the input shows
their keys when they have the focus.

- Keys are left out as a whole if there isn't enough space. Main keys, such as the one that
  closes the frame, stay longest. Beyond them, at most three are shown, except for questions
  and select modes, where the keys can't be guessed. `/help` lists all of them.
- Plain hints use `commands::hint_line` to highlight slash commands in the theme accent.
  The command registry supplies the literal arguments, including alternatives such as
  `show|edit|undo`. The chat loop passes this renderer to key bars and forms so the UI
  can lay out the text without depending on the command registry.
- Dialogs show status messages for a few seconds, and only those that came while they were
  open. The event loop redraws the screen when the time is over
  (`shows_message_in_dialog`).

## Tool calls on the screen

Models can ask for several tool calls at once. Chabeau lists all of them right away and
then runs them one by one, so what happens to one call must not move the others:

- Every call is one line that never wraps (`src/ui/tool_calls.rs`). It has fixed columns
  for the tool, its main argument and the result, which is filled in later. Fitting the
  columns to the longest name would move the others when more calls follow. The message
  with the result takes no space of its own, except for images, which come after the list.
- The layout, which is cached, only knows calls that are done or were cancelled. The
  renderer draws over the lines of queued and running calls (`show_running_calls`).
- Arguments that need more space are shown when asking for permission. The question takes
  the place of the draft in the input area. `UiState::tool_questions` holds the questions
  of all calls that will need one, and the area has the height of the longest until the
  last one is answered, up to a third of the screen. A longer question gets the focus, so
  that the keys for moving scroll it (`UiState::scrollable_question`).
- The question and the inspector show arguments with the line breaks of their text
  (`src/utils/readable_json.rs`). The original JSON is one key away in the inspector.

## Forms
`src/ui/form/` is a general form: notes, fields of several types with defaults and checks,
and a few keys that end it. It knows nothing about who asks. Its owner gets a `FormOutcome`
with the values, or how else the user closed it.

Text fields can have several lines, unless they have a format such as a date. They grow up to
a third of the window, and then scroll. Up and Down first go to the field, and move the focus
only if the cursor couldn't move. Ctrl+T edits the text in the external editor
(`run_external_editor` in `src/chat_loop/event_loop.rs`).

Fields can depend on a choice (`Field::only_with`): without it, they are not shown and have
no value. The fields after a `Form::section` can be hidden by the user. They keep their
values, and the section opens if one of them has a problem. `Field::secret` shows dots, and
its text can't be copied or opened in the editor (`App::hides_text`). Its value is a `Secret`,
which debug output leaves out.

Esc takes a second Esc if values have changed, and `decline_question` does the same for
declining. Any other key then only goes back to the form.

`FormController` (`App.forms`, `src/app/forms.rs`) keeps the open forms and what to do with
their outcome. `open` shows a form that the user asked for. `open_unexpected` is for forms
that appear on their own: they wait behind other forms, and ignore keys until the user has
paused typing, so that text meant for the chat doesn't answer them. While a form is open,
`route_keyboard_event` sends it all keys except Ctrl+C and Ctrl+X, and pasted text goes to it
as well. Ctrl+X commands for text find it with `App::edited_text`, which is the focused field
or the input.

`src/app/form_values.rs` has what forms for the config file share. Such a form is filled from
`Values`, which come from the config file or, after an error, from what was entered.

`src/app/provider_forms.rs` has the form for providers. Settings go to the config file and the
key to the keyring. If the settings can't be saved, the old key is restored and the form
opens again with what was entered. The session takes over changes to the provider in use
(`ProviderController::refresh_provider`).

If Chabeau starts without a provider that it can use, `src/chat_loop/setup.rs` sets
`startup_requires_provider`. The list of providers then leads on to the form for a new one, or
for `startup_edit_provider` if the default one has no key, and saving it to the models. If
those can't be listed, `App::ask_for_model` offers to enter one or to change the provider.

`src/app/setup_forms.rs` has the forms for the Brave Search key and for importing character
cards.

`src/app/mcp_forms.rs` has the list of MCP servers and their form. The list only holds names;
the renderer adds the state of each server, since it can change while the list is open. After
saving, `McpClientManager::put_server` drops the connection if a setting that matters for it
changed (`McpServerConfig::connects_like`), and `AppCommand::RefreshMcp` connects again. A connection that was started with older settings is not adopted.
Tokens from a browser sign-in are deleted, and revoked in the background, if the address
changes to another host.

`src/app/mcp_forms/manage.rs` handles `builtin_manage_mcp`. The built-in executor checks
the usual gate and waits on a one-shot channel while the user reviews a proposal in an
unexpected form. Only selected metadata and outcome codes go back to the model. The review
uses the same persistence and connection code as the picker. Saving checks the reviewed
server against the file again before writing. For changes that need a connection,
`McpSetupReply` follows the refresh command through any browser sign-in and reconnect.
The tool returns the final connection state or the outcome of cancellation or failure.
The model sees the count of tools offered after applying the per-server limit.

`McpTokenStore` binds the optional private header or environment value to the server's
connection settings. The HTTP client adds a sensitive default header with redirects disabled.
The stdio client receives the value in a temporary configuration for spawning the child.

`src/app/mcp_details.rs` has the window about one server (`InspectMode::McpServer`). Unlike the
other inspect windows, it holds no text but the ID of the server, and is put together from its
state for each frame. That way it follows along while the server connects.

`src/app/roleplay_forms.rs` has the forms for personas and presets, which open from their
lists. They change the config file with `put_item` and `remove_item`
(`src/core/shared_selection.rs`), which keep the defaults in step, and `reload` then gives the
managers the new contents without losing what is active. Saving a built-in preset adds an own
one with the same ID to the file.

## MCP slash commands and prompt invocation
Slash command routing is defined in `src/commands/mod.rs` with MCP handlers
under `src/commands/handlers/mcp.rs` and prompt parsing in
`src/commands/mcp_prompt_parser.rs`. If required arguments are missing, or none were
given, `prompt_form` asks for them in a form.

Session commands live in `src/commands/handlers/session.rs`: `/save` writes the
current `App` state through `session_store`, while `/load` and `/sessions` open
the saved-session picker or restore by ID. The picker
(`src/app/picker/saved_session.rs`, drawn by `src/chat_loop/session_picker.rs`)
shares the `src/ui/detail_modal.rs` layout with `/tools`. Its preview comes from the
`SessionExcerpt` that `list_sessions` collects while reading each session, so moving
the selection reads no files. Deletion is a picker action: the
reducer in `src/app/actions/picker.rs` holds the target in
`SavedSessionPickerState` and swallows key-driven actions until it is confirmed
or cancelled. `chabeau resume` opens the same picker in `bootstrap_app`, in place
of any startup provider or model picker; closing it returns to that picker if the
session didn't supply both.

`App::has_unsaved_conversation` (`src/app/unsaved.rs`) compares the conversation
with a fingerprint taken when it was last saved or loaded. If it differs, Ctrl+C
and Ctrl+D set `UiState.exit_prompt` instead of quitting. `route_keyboard_event`
offers the next key to that prompt before anything else. Saving goes through
`CommandAction::SaveAndQuit`, which requests the exit only once the save succeeds.

The chat loop schedules MCP refresh/call work via executor helpers in
`src/chat_loop/executors/` (`mcp_init.rs`, `mcp_tools.rs`).

## Tool inspection and decode workflow
Tool inspection UI is managed by `InspectController`
(`src/app/inspect.rs`) and input handlers in
`src/app/actions/input/inspect.rs`. Rendering for inspection overlays lives
in `src/chat_loop/renderer/overlays.rs`. A result's attachments are listed with their path once the
session is saved (`SessionContext.saved_attachments`), and `s` exports them.

## Characters, personas, and presets
Character loading/caching is implemented in `src/character/service.rs` and
related modules under `src/character/`.

Persona and preset management live in:

- `src/core/persona.rs`
- `src/core/preset.rs`

These are initialized into `App` so users can swap behavior templates without
reloading base config.

## Image model selection and image mode
Provider models carry a `ModelKind` derived from the provider model list:
OpenRouter's `architecture.output_modalities` (`image` → image, `text` → chat,
other outputs filtered out), Venice's `type` field (`type: "image"` → image,
known non-chat media types filtered out, anything else → chat), and OpenAI's
model IDs (since `/models` exposes no modality metadata, `gpt-image*`,
`chatgpt-image*`, and `dall-e*` are classified as image models). Missing types
default to chat. Image-capable providers advertise an `image_protocol`; built-in
OpenAI, OpenRouter, and Venice set `openai-images`, `openrouter-images`, and
`venice` respectively, and custom providers may opt in through the same config
field.

The model picker fetches provider-appropriate metadata: `GET
/models?output_modalities=text,image` for OpenRouter, `GET /models?type=all` for
Venice, and `GET /models` for OpenAI and other providers. OpenAI image IDs are
classified after parsing; OpenRouter model names, descriptions, and output
modalities are read from its model response. Image entries are annotated with
`[image]` plus model descriptions from `model_spec` or the provider's
description field. The picker stores each model's kind alongside its items, and
caches discovered kinds per provider. Direct `/model <id>` selection uses that
per-provider cache; when the kind is unknown on an image-capable provider, the
command fetches provider model metadata before applying the selection so image
models still enter image mode without opening the picker.

Selecting an image model sets `SessionContext.model_kind = Image` and switches
the input surface into image mode automatically; selecting a chat model switches
back. Model kind is saved in `Config.default_model_kinds` for default models and
in session snapshots, so startup, provider switching, saved sessions, and
default persistence restore image mode without another network request. Model
picker cancel/provider-transition revert restores both the previous model ID and
kind.

In image mode, the input title changes to “Image description”, the main title marks the model with `Image`, and
ordinary non-command input is routed to `image_generation::submit_description`
instead of chat streaming. The description is sent as-is through the provider's
image protocol; no chat history, character, persona, preset, or MCP context is
injected.

| Protocol | Endpoint | Body | Images in response |
| --- | --- | --- | --- |
| `venice` | `POST image/generate` | `{model, prompt, format: "png", safe_mode, hide_watermark: true}` | `images[]` |
| `openai-images` | `POST images/generations` | `{model, prompt, output_format: "png"}`; DALL-E models use `response_format: "b64_json"` instead | `data[].b64_json` |
| `openrouter-images` | `POST images` | `{model, prompt, response_format: "b64_json"}` | `data[].b64_json` |

OpenAI-compatible image responses decode `data[].b64_json` with optional
`media_type`/`output_format` MIME hints; URL-only responses are rejected with a
clear error instead of fetching remote media.

The request runs as a cancellable async executor returning either
`ImageGenerationCompleted` (images appended through the normal image attachment
and transcript finalization paths) or `ImageGenerationFailed`/cancellation
cleanup. Generated images therefore reuse inline rendering, logging/dump
`[Image]` placeholders, and session persistence as image files in the session
bundle.

In image mode, Ctrl+R retry reuses the last user description with the current
image model through `ConversationController::prepare_image_retry`,
clearing/replacing the previous assistant image response while preserving log
rewrite behavior. `/refine`, MCP tools/sampling, and default
character/persona/preset loading are disabled or bypassed in image mode;
`chabeau say` rejects image models until image output handling is defined for
headless mode. Image mode has no options beyond the description.

## Image editing and viewing
`ImageGenerationParams.input_images` turns a generation request into an edit.
Image mode fills it with the images attached to the description, `builtin_run_prompt`
from its `input_images` argument.

- **Ids.** `ImageAttachment::reference_id` derives `img_<hash>` from the content
  hash cached by `inspect_image`, the same hash that names session image files.
  Ids therefore need no stored state and survive saving and reloading.
- **What the model sees.** `sanitize_tool_payload_images` puts the id in the
  placeholder that replaces base64 data, which covers built-in and MCP results
  within the current turn. Because raw results are dropped after that turn,
  `App::inject_image_list` also inserts a list of recent transcript images
  (`builtin_tools::recent_images`) before the latest user message whenever a
  tool that takes image ids is advertised. Image alt text carries a prompt
  excerpt and the model name so entries can be told apart.
- **Resolution.** The built-in tool executor resolves ids against
  `UiState::transcript_images` while it holds the app, and copies only the
  requested images into `BuiltinToolContext`. Unknown ids produce a tool error
  that lists valid ones.
- **Transport.** OpenAI posts JSON to `images/edits` with `images[].image_url`
  data URIs; OpenRouter adds `input_references` to its usual `images` request;
  Venice uses `image/edit` for one source and `image/multi-edit` for several,
  and both answer with raw image bytes instead of JSON.
- **Model metadata.** `ImageGenerationProtocol::supports_editing` drives the
  `[image-edit]` label in `builtin_models`. Venice edit models (`type:
  "inpaint"`) remain `ModelKind::Other`, so they stay out of the model picker;
  `requires_source_image` rejects them when no source image is given. Requests
  with source images skip model-kind detection.

Chat models set options with the `image_options` argument of `builtin_run_prompt`, described
in `src/core/image_generation/options.rs`. The names are those of Venice's API, which has the
most options, so `venice.rs` passes them on unchanged, except for style references, which
name images by id. For OpenAI and OpenRouter, `to_openai_fields` translates the ones they
have too. Options or values that a provider lacks are errors, as it might ignore them
silently. Whether a model supports them is left to the provider.

- The schema takes up to 4 KB in each request, so `definitions` only includes the options of
  the chat model's provider, or all of them with cross-provider access.
- `builtin_models` lists the values that each model accepts: on Venice from the `constraints`
  in the model list, on OpenRouter from `images/models`, which needs a second request.
  OpenAI has no such list.
- Left out for Venice are fields that Chabeau decides itself (`return_binary`,
  `hide_watermark` and `safe_mode`, from `Config.venice_safe_mode`), `enable_web_search`, as
  chat models can search themselves, and `inpaint` and `anon_user_id`, which are disabled or
  meant for services with their own users. Left out for OpenAI and OpenRouter are SVG and GIF
  output, which Chabeau can't show, compression, markup, edit state, moderation, and
  settings of the providers behind OpenRouter.
- Editing one image on Venice with `quality` uses `image/multi-edit`, as `image/edit` lacks it.

`builtin_view_image` lets the chat model look at images. It returns
`ToolCallOutput::ModelImages`, whose images go to the model instead of the
transcript, which already shows them.

- **Lifetime.** `ChatMessage.images` travels with the tool result through the
  rest of the turn. It is never serialized, and later turns are rebuilt from
  history without it, so each view is paid for once.
- **Encoding.** Anthropic accepts image blocks inside `tool_result`. OpenAI-style
  tool messages only accept text, so `OpenAiAdapter` adds one user message with
  the images after each run of tool results. Every image is preceded by its id.
- **Size.** `fit_image_for_model` downscales and re-encodes images that exceed
  common provider limits, on a blocking worker thread.
- **Model support.** `ModelInfo::image_input_limit` reads OpenRouter input
  modalities, Venice capabilities, and Anthropic capabilities. The limit applies
  to all images viewed in the turn (`ToolPipelineState::model_image_count`).
  Unknown models are allowed, leaving the provider to reject the request.

## Inline image pipeline
Image attachments live on `Message.images` as
`core::image::ImageAttachment` values (`mime_type`, base64 `data`, optional
`alt`). `src/core/image.rs` owns payload size/dimension limits, whitespace-
tolerant base64 decoding, header-only inspection for PNG (including IHDR CRC),
JPEG, and WebP, RGBA decoding via `png`, `zune-jpeg`, and `image-webp`, PNG
encoding for Kitty uploads, content hashing, Markdown data-URI parsing, and
extraction of image blocks from serialized MCP tool/resource payloads.

Images enter the transcript from four paths:

- Provider adapters decode Anthropic `image` blocks and OpenAI-compatible
  content arrays/stream deltas into `StreamEvent::Image`, which the chat stream
  routes as `StreamMessage::Image` to `StreamingAction::AppendResponseImage`.
- MCP tool/resource results and structured built-in tool results are scanned for
  `image` content and embedded image resource blobs when recorded in the
  transcript.
- Image mode appends the images returned by the provider's image endpoint.
- Markdown data-URI images are parsed during markdown rendering instead of
  emitting a remote image link; remote Markdown image ALT links keep their
  existing OSC 8 behavior.

The base64 data of these images is replaced in tool results as described under
[Tool history](#tool-history).

Non-streaming provider results also carry `ChatCompletionResult.images`, which
MCP sampling converts into MCP image content blocks alongside any text.
Image-only assistant turns are retained in history, logged/dumped with an
`[Image]` placeholder, and represented as `[Image]` when replayed to providers.

Images are saved through the file-prompt flow, which handles any `Attachment`:
Selecting replies (`Ctrl+X`, then `r`) accepts `s` to save one image directly or all images in
the selected assistant turn (including tool-result images) with numbered names.
`FilePromptKind::SaveAttachments` asks for another name if one is taken, and
`attachments::save_attachments` writes the files.

Session persistence stores each saved chat as a directory:
`sessions/<id>/session.json` plus `attachments/<hash>.<ext>` files, which hold
images, other files from tools, and tool results over 64 KB. The JSON refers to them
by name and never embeds base64. The validated directory name identifies the session
when listing and loading it. Saving writes that ID into the JSON so a copied or renamed
bundle keeps its own identity. Saving writes files atomically, stores identical
content once, and removes files that are no longer used. Loading keeps a stand-in for
a missing file. `format_version` must match `FORMAT_VERSION`; other sessions are
refused with an explanation, and `list_sessions` counts them. Raise it for any change
that would make older versions misread a session.

`ImageAttachment` stores its base64 payload in an `Arc<str>` shared across
transcript, layout, and request clones. It serializes as a plain string.

`ImageAttachment` lazily caches `inspect_image` results
so layout, backend upload, and session restoration do not repeatedly decode and
hash the same image bytes. Terminal image payloads are always prepared on
background worker threads (`ui::image_prepare`), and the TUI redraws as each cached
payload becomes ready, so transcript rendering never blocks on JPEG/PNG work;
when image placement geometry or cropping changes, cached variants are reused.
Preparation uses reduced-scale JPEG decoding, fastest-compression PNG encoding
after downscaling, and parallel workers for multiple images. Sixel preparation
caches resized source frames across crop variants and deduplicates pending work
per image so scrolling does not build a backlog of obsolete encodings.

`UiState.inline_images_enabled` is initialized from terminal capability
detection (`ui::image::detect_image_protocol`) and is forced off for
`chabeau say`. Startup also detects the terminal cell pixel size via
`window_size` (falling back to approximate 8x16 cells), and layout, cropping,
and Kitty/Sixel target dimensions use that same cell geometry so partial image
placements stay aligned while scrolling. Kitty graphics is preferred when Kitty/Ghostty/WezTerm/Konsole
environment hints are present; otherwise Sixel is selected for terminals with
Sixel hints such as foot, mlterm, Contour, or `TERM` containing `sixel`.
tmux/screen are disabled unless overridden through
`CHABEAU_IMAGE_PROTOCOL=kitty|sixel|off`. The layout engine carries the inline
flag into markdown and attachment rendering. Supported PNG, JPEG, and WebP
images reserve capped blank placeholder rows tagged with
`SpanKind::Image(ImageMeta)` and globally unique placement IDs across messages
and cache splices; other formats (such as GIF or SVG) or disabled graphics
render descriptive captions only.

`ui::osc_state::compute_render_state` validates image placeholder rows across the
full block and clips them to the visible transcript area, so scrolling keeps
partially visible images anchored to the correct source region.

`ui::osc_backend::OscBackend` draws a wide glyph and the columns it covers as one
unit: covered columns are cleared first, then the glyph is printed, then the cursor
is repositioned explicitly. Terminals disagree on how far emoji presentation
sequences (U+FE0F) advance the cursor, and writing to a glyph's second column can
erase it, so output must not depend on either behavior.

Some terminals draw the parts of a joined emoji, such as a family, next to each other, so it
takes more columns than ratatui knows. When such a glyph is replaced, the backend redraws the
rest of the row, as parts of it would otherwise stay on screen.

It also erases the blank end of a row instead of writing spaces there (`blank_tail`), as
terminals copy written spaces along with the text a user selects with the mouse. Rows with
images are written in full, since erasing would damage the images. So are all rows in GNU
Screen, which doesn't erase in the background color.

`ui::osc_backend::OscBackend` delegates image lifecycle handling to
`ui::image_graphics::ImageGraphics`, keyed by the selected `ImageProtocol`:

- Kitty uploads each distinct image once with APC `a=t,f=100` chunks (at most
  4096 base64 bytes, continuation chunks carrying only `m`/`q`). PNG attachments
  that fit their placeholder area reuse their normalized base64 payload directly;
  larger PNGs and all JPEG and WebP attachments are decoded to RGBA, scaled down
  if needed, and re-encoded as PNG first. Images are placed at their visible cell origin with
  `a=p` and `C=1`, using `x`/`y`/`w`/`h` source rectangles when clipped. Stale
  placements are deleted, and image data is freed on `clear`, terminal restore,
  and the RAII guard fallback.
- Sixel decodes supported PNG/JPEG/WebP attachments to RGBA via `core::image`,
  scales to the full placeholder cell rectangle using the detected cell
  pixel size, crops to the visible cell region, quantizes to a per-image 6x6x6
  palette, and emits a transparent-background DCS sequence cached by content
  hash, crop, and visible dimensions. Because Sixel has no placement registry,
  stale rectangles are cleared by repainting cells, covering cells are redrawn
  after they change, and placements are re-emitted when moved, clipped, or
  re-created. `clear`, `clear_region`, and cleanup erase active Sixel
  rectangles.

Scroll calculations use the same inline-image flag so wrap heights stay
consistent with the renderer.

`core::image` owns bilinear scaling, shared by both protocols and by image viewing.
`ui::sixel` owns cropping, quantization, and Sixel encoding of decoded RGBA images;
performance-sensitive encoding is covered by a Criterion bench.

## Stored data and environment variables
| Data | Location | Owner |
| --- | --- | --- |
| Settings | `config.toml` in the config directory | `src/core/config/` |
| Character cards | `cards/` in the config directory | `src/character/loader.rs` |
| Saved sessions | `sessions/<id>/session.json` and `sessions/<id>/attachments/` in the data directory | `src/core/session_store.rs` |
| Built-in tool memory | `memory.json` in the data directory | `src/core/builtin_tools/memory.rs` |
| Provider API keys | Keyring service `chabeau` | `src/auth/mod.rs` |
| Search service keys | Keyring service `chabeau-service` | `src/core/services.rs` |
| MCP tokens | Keyring service `chabeau-mcp` | `src/core/mcp_auth.rs` |
| MCP OAuth grants | Keyring service `chabeau-mcp-oauth` | `src/core/mcp_auth.rs` |
| All of these keys, without a keychain | `keys.cred` or `keys.json` in the data directory | `src/core/key_file.rs` |

On Linux the config directory is `~/.config/chabeau` and the data directory is
`~/.local/share/chabeau`; other platforms use their own standard locations. Both
are resolved in `src/core/config/io.rs`. Session files never contain API keys.

On Linux, `src/core/keyring.rs` uses a key file if no keychain is running, which D-Bus
errors tell apart from a locked one. `systemd-creds --user` encrypts it, so that no
password or service is needed. It can take two seconds to decrypt, so the contents are
cached until the file changes. The service binds the file to the Secure Boot state (PCR 7)
and offers no other choice, so a file can become unreadable for good. A failure can also be
temporary, and the two look the same. Reading is therefore tried again after 30 seconds, and
before each change. Nothing replaces an unreadable file until the user agrees; it is kept as
`keys.cred.old` then, or with a number if there is one already. If a new file can't be
decrypted either, the service is at fault, and the old file stays in place. If encryption isn't possible,
`keys.json` only exists after the user agreed to plain text. Forms and commands that save a key check
the storage first (`src/app/key_storage.rs`, `ensure_key_storage` in
`src/cli/prompts.rs`). A key found in the keychain takes precedence over the file.

| Variable | Effect |
| --- | --- |
| `CHABEAU_CONFIG_DIR` | Replaces the config directory |
| `CHABEAU_DATA_DIR` | Replaces the data directory |
| `CHABEAU_COLOR` | Forces the color depth: `truecolor`, `256`, or `16` |
| `CHABEAU_IMAGE_PROTOCOL` | Forces inline images: `kitty`, `sixel`, or `off` |
| `OPENAI_API_KEY`, `OPENAI_BASE_URL` | Provider credentials when none are configured, or with `--env` |
| `BRAVE_SEARCH_API_KEY`, `BRAVE_API_KEY` | Brave search key; takes precedence over the keyring |
| `EDITOR` | External editor for Ctrl+T |
| `RUST_LOG` | Log filter for `--debug-mcp`, which writes `mcp.log` to the working directory |

## Test layout conventions
Larger test suites are split into sibling files to keep runtime modules focused
while still exercising private behavior via `use super::*`.

Examples:

- `src/commands/tests.rs`
- `src/cli/tests.rs`
- `src/app/picker/tests.rs`
- `src/app/conversation_tests.rs`
- `src/chat_loop/event_loop_tests.rs`
- `src/mcp/client/tests.rs`

Tests in `tests/` run the finished program. Use them only for what can't be tested
from inside, such as how it ends.

Key-flow tests in `src/chat_loop/key_flow_tests.rs` drive the app the way
the event loop does: keys go through `route_keyboard_event` with the full
registry from `build_mode_aware_registry`, queued actions are applied until the
queue is empty, and frames render to a ratatui `TestBackend`. Commands that
would start background work (streams, model loads, MCP calls) are recorded
rather than run, so these tests stay offline. Keyboard behavior tests belong
here; `event_loop_tests.rs` covers paste, stream processing and reducer-level
behavior that does not route keys.

## Source file tree
Paths are relative to `src/`. Every source file is listed.

- `main.rs` – Entry point
- `lib.rs` – Library crate root and module declarations
- `layering_tests.rs` – Test that modules only depend on lower layers
- `api/` – Provider requests, protocols and model listings
  - `mod.rs` – Model listings and model abilities
  - `fixtures/` – Recorded provider streams and errors for adapter tests
  - `neutral.rs` – Provider-neutral requests, messages, tools, usage, errors, and events
  - `adapters.rs` – Adapter trait, stream decoder, and parsing that several adapters share
  - `adapters/`
    - `anthropic.rs` – Anthropic Messages wire adapter
    - `gemini.rs` – Gemini's additions to Chat Completions for thinking
    - `openai.rs` – OpenAI Chat Completions wire adapter
    - `responses.rs` – OpenAI Responses wire adapter
    - `tests.rs` – Adapter tests
  - `models.rs` – Model fetching and sorting functionality
- `app/` – Application state and controllers
  - `actions/` – Internal action definitions grouped by domain plus dispatcher routing
    - `image_generation.rs` – Image-mode submission, retry, completion, and cancellation
    - `input/` – Input actions by subdomain
      - `command.rs` – Input submission, slash-command results, and completed edits
      - `compose.rs` – Compose mode, paste, file name completion, and cancelling or finishing input prompts
      - `inspect.rs` – Tool inspection overlay actions
      - `mod.rs` – Input action types and routing
      - `status.rs` – Status line actions
    - `file_prompt.rs` – File prompt handlers for conversation dump and code block save-to-file flows
    - `mod.rs` – Action and command types, dispatcher, and top-level reducers
    - `picker.rs` – Picker action handlers (navigation, selection, escape)
    - `queue.rs` – Action queue that keeps user actions in order around blocking jobs
    - `streaming/` – Reducers for responses, tool calls and MCP
      - `elicitation.rs` – Forms for questions from MCP servers, and their answers
      - `errors.rs` – Stream error handling and MCP unsupported fallback flow
      - `lifecycle.rs` – Stream creation, chunk/app-message appends, and finalization
      - `mcp_gate.rs` – MCP initialization gating and deferred-send handling
      - `mod.rs` – Streaming action dispatcher
      - `recall.rs` – Reading an earlier tool result again
      - `sampling.rs` – MCP sampling request queueing and permission flow
      - `tool_calls.rs` – Tool permission and tool-result completion handling
      - `tool_queue.rs` – Running the tool calls of a response, and continuing the turn
      - `tool_resolution.rs` – Finding out what a tool call is for, and checking its arguments
      - `tool_validation.rs` – MCP tool argument validation and model-facing error reports
  - `app.rs` – `App` methods that hand out focused controllers
  - `blocking.rs` – Blocking jobs: file, config, keyring, and clipboard work done without the app lock
  - `compaction.rs` – Manual summary requests and completion handling
  - `conversation.rs` – Conversation controller for chat flow, retries, and streaming helpers
  - `conversation_tests.rs` – Conversation controller tests
  - `effort.rs` – Reasoning effort of the current model: lookup, choice, and saved default
  - `elicitation.rs` – Conversion between questions from MCP servers and forms
  - `forms.rs` – Open forms and what happens when they close
  - `inspect.rs` – Inspect panel state (title, content, scroll, mode, decode flag)
  - `mod.rs` – `App` struct, initialization, and module exports
  - `persona_tests.rs` – Persona command, picker, and persistence tests
  - `form_values.rs` – What forms for the config file have in common: values and choices
  - `mcp_sign_in.rs` – Dialogs for signing in to MCP servers with the browser
  - `key_storage.rs` – Makes sure that there is a place for keys, and asks before using plain text
  - `mcp_details.rs` – Window with the state, tools, resources and prompts of an MCP server
  - `mcp_forms.rs` – List of MCP servers, and the form for adding, changing and deleting them
    - `mcp_forms/manage.rs` – Inspection and local review of model proposals
  - `picker/` – Picker state and controller behind all TUI selection dialogs
    - `commands.rs` – Command palette: ranked search over a list in a fixed order
    - `effort.rs` – Reasoning effort picker, in level order
    - `inspect.rs` – Metadata and detail text for picker items
    - `mcp.rs` – MCP server list
    - `mod.rs` – Picker state types and shared open/filter/sort/title helpers
    - `model_provider.rs` – Model and provider pickers with preview revert
    - `roleplay.rs` – Character, persona, and preset pickers
    - `saved_session.rs` – Saved-session picker and its labels and inspect text
    - `tests.rs` – Picker tests
    - `theme.rs` – Theme picker
    - `tools.rs` – Checkbox picker for built-in tools and permission scopes
  - `placeholders.rs` – Attachment placeholders in the input, and what is sent
  - `pickers.rs` – `App` methods that open pickers and apply their selections
  - `provider_forms.rs` – Form for adding, changing and deleting providers
  - `roleplay_forms.rs` – Forms for creating, changing and deleting personas and presets
  - `session.rs` – Session bootstrap, provider/model state, and tool pipeline state
  - `settings.rs` – Theme and provider controllers, and the jobs that load and save their settings
  - `setup_forms.rs` – Forms for the Brave Search key and for importing character cards
  - `streaming.rs` – Stream request construction, tool-flow orchestration, and MCP integration helpers
  - `tests.rs` – App state and request construction tests
  - `ui_helpers.rs` – UI state transition helpers
  - `input_edit.rs` – Applies editing commands to the text input
  - `thinking.rs` – Panel with the model's thinking: its text, scrolling, and place on screen
  - `ui_state.rs` – UI state management and text input helpers
  - `usage.rs` – `/usage` and how full the context is
  - `unsaved.rs` – Detects conversation changes since the last save or load
- `auth/` – Authentication and provider management
  - `mod.rs` – Authentication manager implementation
  - `ui.rs` – Interactive prompts and input helpers for auth flows
- `builtins/` – Build-time assets embedded into the binary
  - `builtin-tools-preamble.md` – System prompt preamble explaining built-in tool usage to the model
  - `help.md` – In-app keyboard shortcut and command reference
  - `mcp-preamble.md` – System prompt preamble explaining MCP tool usage to the model
  - `models.toml` – Supported provider definitions
  - `oauth-callback.html` – OAuth callback landing page template
  - `presets.toml` – Built-in system instruction presets
  - `themes.toml` – Built-in UI themes
- `character/` – Character card support (v2 format)
  - `cache.rs` – In-memory caching with invalidation
  - `card.rs` – Character card data structures and v2 spec parsing
  - `import.rs` – Import command and validation logic
  - `loader.rs` – Card file loading (JSON and PNG with metadata extraction)
  - `mod.rs` – Module exports and public API
  - `png_text.rs` – PNG tEXt chunk reader/writer
  - `service.rs` – Shared character cache and resolution helpers for the TUI and CLI
  - `test_helpers.rs` – Character card builders for tests
  - `tests_integration.rs` – Character import, selection, and conversation tests
- `chat_loop/` – Mode-aware chat loop orchestrating UI flows, keybindings, and command routing
  - `compose.rs` – Commands run by Ctrl+X and a letter: one table for the keys, the panel and why a command is unavailable
  - `event_loop.rs` – Async terminal loop orchestration, event polling, terminal handoffs, and stream dispatch
  - `event_loop_tests.rs` – Paste, stream processing, and reducer-level loop tests
  - `inbox.rs` – Waits for input, stream updates or actions without reordering messages
  - `event_reader.rs` – Pausable terminal input reader with acknowledged editor suspend/resume coordination
  - `executors/` – Background task executors for model loading, image generation, built-in tools, and MCP operations
    - `blocking.rs` – Runs blocking jobs and reports when one is slow
    - `builtin_tools.rs` – Async in-process built-in tool executor with cancellation
    - `image_generation.rs` – Async cancellable image-generation request executor
    - `mcp_init.rs` – Async MCP server initialization spawner
    - `mcp_sign_in.rs` – Background part of signing in to MCP servers
    - `mcp_tools.rs` – Async MCP tool call executor with sampling support and timeout handling
    - `mod.rs` – Context shared by the executors
    - `model_loader.rs` – Async model list fetcher that dispatches picker loaded/failed actions
  - `keybindings/` – Mode-aware keybinding registry and handlers
    - `handlers.rs` – Keybinding handler implementations organized by mode and category
    - `input_keys.rs` – Keys that go to the text input whatever has the focus
    - `mod.rs` – Loop actions and construction of the default registry
    - `registry.rs` – Keybinding registry system with handler trait and result types
  - `key_flow_tests.rs` – End-to-end key routing tests
  - `lifecycle.rs` – Terminal setup/teardown helpers and resource guards
  - `mod.rs` – Module exports and the shared `AppHandle`
  - `modes.rs` – Mode-aware key handlers and text interaction utilities
  - `palette.rs` – Command palette (Ctrl+P): what it lists, why an entry is unavailable, and running it
  - `session_picker.rs` – Saved-session picker rendering: rows with age, excerpt pane, and footer
  - `setup.rs` – App state bootstrapping, provider/model setup, and startup picker flows
  - `renderer/` – Terminal interface rendering
    - `compose.rs` – Panel with the keys after Ctrl+X
    - `input.rs` – Input area with its title, keys, activity and status
    - `mod.rs` – Layout of the screen, thinking panel, and which window is on top
    - `overlays.rs` – Inspect window and plain picker
    - `palette.rs` – Command palette window
    - `tests.rs` – Renderer tests
    - `transcript.rs` – Chat area with the highlights of select modes
  - `title.rs` – Header bar rendering
  - `tools_picker.rs` – Built-in `/tools` picker rendering: grouped rows, danger badges, detail pane, and footer
- `cli/` – Command-line interface parsing and handling
  - `character_list.rs` – Character card listing functionality
  - `closed_output.rs` – Quiet end when nothing reads the output any more
  - `mcp.rs` – `chabeau mcp` commands for servers, tokens, and OAuth grants
  - `mod.rs` – CLI argument parsing and command dispatching
  - `model_list.rs` – Model listing functionality
  - `prompts.rs` – Interactive line prompts shared by the provider and MCP commands, and the check of typed IDs
  - `provider.rs` – `chabeau provider` commands for providers and their tokens
  - `provider_list.rs` – Provider listing functionality
  - `say.rs` – Single-turn chat output. Both modes wrap the prompt once. The terminal
    redraws the transcript as the response arrives. Redirected output writes filtered
    chunks and image descriptions directly without laying out the response.
  - `service.rs` – `chabeau service` list/add/remove commands for built-in services
  - `settings/` – Trait-based `set`/`unset` handler registry
    - `error.rs` – Settings error type and exit codes
    - `handlers/` – Handlers grouped by the shape of the setting
      - `boolean.rs` – On/off settings (Markdown, syntax, thinking panel, built-in presets)
      - `mcp.rs` – MCP server settings
      - `mod.rs` – Handler module declarations
      - `provider_keyed.rs` – Settings stored per provider (default model)
      - `provider_model_keyed.rs` – Settings stored per provider and model (default character, persona, preset, effort)
      - `simple.rs` – Single-value settings (default provider, theme)
      - `string.rs` – Free-text settings (refine instructions and prefix)
    - `helpers.rs` – Config mutation, argument parsing, and message helpers
    - `mod.rs` – `SettingHandler` trait and set context
    - `registry.rs` – Handler lookup by setting key
  - `tests.rs` – CLI parsing and command tests
  - `theme_list.rs` – Theme listing functionality
- `commands/` – Chat command processing and registry-driven dispatch
  - `handlers/` – Domain-specific command handlers
    - `attach.rs` – `/attach` and its file name completion
    - `config.rs` – Tools, theme, model, provider, rendering, character, persona, preset, and effort commands
    - `core.rs` – `/help` and `/clear`
    - `io.rs` – `/log` and `/dump`
    - `mcp.rs` – `/mcp`, `/yolo`, and MCP prompt invocation
    - `mod.rs` – Helpers shared by the handlers
    - `session.rs` – `/save`, `/load`, `/sessions`, and session restore
  - `mcp_prompt_parser.rs` – `/server-id:prompt-id` parser and helpers
  - `mod.rs` – Command dispatcher and command result plumbing
  - `compact.rs` – Summary commands and editor
  - `refine.rs` – `/refine` command handler
  - `registry.rs` – Static command metadata registry
  - `tests.rs` – Slash-command tests
- `core/` – Domain logic and stored data, independent of the terminal interface
  - `attachments.rs` – Files from tool results: extraction, placeholders, and saving
  - `builtin_mcp.rs` – Embedded MCP preamble loader
  - `builtin_oauth.rs` – Built-in OAuth callback assets and helpers
  - `builtin_presets.rs` – Built-in preset loader
  - `builtin_providers.rs` – Built-in provider configuration (loads from `builtins/models.toml`)
  - `builtin_tools/` – In-process built-in toolbox specifications, operations, reading files line by line, and global key/value memory
    - `mod.rs` – Tool specs, dynamic permission-scoped schemas, validation, dispatch, and preamble helper
    - `local_address.rs` – Client for Fetch URL that only opens public addresses
    - `operations.rs` – File, shell, URL, search, model/provider, nested-prompt, and image-viewing tool implementations
    - `memory.rs` – Atomic global key/value memory store
    - `tests.rs` – Tool specification and execution tests
  - `chat_stream.rs` – Shared streaming service that feeds responses to the app, UI, and loggers
  - `ids.rs` – The rules for IDs of providers, MCP servers and personas
  - `image.rs` – Image attachment model, PNG/JPEG/WebP inspection, RGBA decoding/PNG encoding, scaling, data-URI parsing, and MCP image extraction helpers
  - `image_generation.rs` – Image generation and editing protocols, request parameters, and OpenAI transport/response decoding
  - `image_generation/openrouter.rs` – Image requests to OpenRouter
  - `image_generation/options.rs` – Image options for chat models and which provider supports them
  - `image_generation/venice.rs` – Image requests to Venice
  - `input_support.rs` – Leaves out attachments that the current model doesn't accept
  - `config/` – Configuration data, defaults, caching, and persistence
    - `data.rs` – Configuration data types and pure helpers
    - `defaults.rs` – Default selection helpers and `Config` implementations
    - `edit.rs` – Writes changed settings into the existing file, keeping comments, layout and unknown keys
    - `io.rs` – Config path resolution and persistence routines
    - `mod.rs` – Public exports for configuration helpers
    - `orchestrator.rs` – Cached config loader, mutation orchestrator, and test isolation
    - `tests.rs` – Configuration tests
  - `export.rs` – Conversation text and file writing for `/dump` and saved code blocks
  - `key_file.rs` – File for credentials on computers without a keychain, encrypted if possible
  - `keyring.rs` – Reads, writes and removes credentials in the keychain or key file (in memory in tests) and classifies access errors
  - `mcp_auth.rs` – Keyring-backed MCP token storage
  - `mcp_sampling.rs` – Conversion of MCP sampling requests and their results
  - `message.rs` – Message data structures
  - `model_info.rs` – What Chabeau finds out from providers about their models
  - `mod.rs` – Core module declarations and shared constants
  - `oauth.rs` – MCP OAuth browser flow, callback handling, and token refresh helpers
  - `oauth/client.rs` – OAuth clients with and without a secret, Chabeau's client document, and automatic registration
  - `oauth/sign_in.rs` – Steps of a sign-in, shared by the shell command and the app
  - `oauth/discovery.rs` – Finds out where and with which scopes to sign in to an MCP server
  - `persona.rs` – Persona management and variable substitution
  - `preset.rs` – System instruction preset management
  - `provider_quirks.rs` – Fixed rules for what sets providers apart that share a protocol
  - `providers.rs` – Provider selection and shared provider utilities
  - `recall.rs` – Reads ranges or search matches from stored tool results
  - `retry.rs` – Decides which failed chat requests are sent again, and when
  - `usage.rs` – Tokens used by chat requests since Chabeau started
  - `services.rs` – Built-in external services (Brave/Exa), env/keyring key resolution, and service key store
  - `compaction.rs` – Turn ranges and context checkpoints
  - `session_store.rs` – Saved chat session bundle persistence (`session.json` + attachments)
  - `shared_selection.rs` – Active and default selection state shared by personas and presets
  - `text_wrapping.rs` – Input wrapping and cursor layout
  - `tool_call.rs` – Tool and MCP prompt requests, and tool output
  - `tool_history.rs` – Tool calls stored in the transcript and how requests show them
  - `user_attachments.rs` – Files attached by the user: loading, labels, and their place in a message
- `mcp/` – Model Context Protocol client integration
  - `client/` – MCP client orchestration, transport plumbing, protocol parsing, and operations
    - `mod.rs` – Public MCP client manager API and state
    - `auth.rs` – Shared access tokens of HTTP servers and their renewal
    - `connection.rs` – What requests need to know about a server
    - `input.rs` – Input that servers ask for while they handle a request, and time limits
    - `operations.rs` – MCP `execute_*` entry points and shared request flow helpers
    - `protocol.rs` – MCP response parsing and protocol-version helpers
    - `request.rs` – Requests in the form that the server's version of the protocol requires
    - `tests.rs` – Client manager and transport tests
    - `tool_headers.rs` – Tool arguments that a server also wants to see in HTTP headers
    - `transport_http.rs` – Streamable HTTP session lifecycle, request exchange interface, and event listener helpers
    - `transport_stdio.rs` – Stdio transport client lifecycle, request dispatch, and server I/O readers
  - `events.rs` – Requests and list changes that servers report on their own
  - `transport/` – MCP transport implementations and shared interfaces
    - `mod.rs` – Shared transport enums and list-fetch helpers
    - `streamable_http.rs` – Reads the events of SSE streams, with IDs and pauses for reconnecting
  - `mod.rs` – MCP module exports and tool name constants
  - `progress.rs` – Progress of tool calls, as servers report it
  - `message.rs` – Messages from servers
  - `permissions.rs` – Per-tool permission decision store
  - `tools.rs` – Tools of servers, and the names under which models see them
- `ui/` – Drawing primitives: themes, Markdown, layout, images, and terminal output
  - `appearance.rs` – Light/dark preference detection from the operating system
  - `builtin_themes.rs` – Built-in theme spec definitions and deserialization
  - `detail_modal.rs` – Reusable responsive modal frame with wide list/detail split and narrow stacked fallback
  - `dialog.rs` – Shared look of all dialogs: styles derived from the theme, frame and backdrop
  - `form/` – Forms with typed fields, independent of what they are for
    - `field.rs` – Field types, their keys and checks
    - `mod.rs` – Form state, notes, focus and outcomes
    - `render.rs` – Form window
    - `tests.rs` – Form tests
  - `help.rs` – Help text rendering
  - `key_bar.rs` – Bottom edge of frames: the keys that fit, and messages
  - `highlight.rs` – Highlight of selected messages and code blocks, also for 16-color terminals
  - `image.rs` – Inline image layout, fallback captions, and Kitty/Sixel capability detection helpers
  - `image_graphics.rs` – Inline image placement state and Kitty/Sixel output
  - `image_prepare.rs` – Background preparation and caching of Kitty and Sixel image payloads
  - `scroll.rs` – Text wrapping and scroll calculations
  - `sixel.rs` – Cropping, quantization, and Sixel encoding for inline terminal previews
  - `input_edit.rs` – Editing commands for text, and their keys
  - `tool_calls.rs` – Lines for tool calls in the transcript, and permission questions
  - `text_editor/` – Text editor shared by input areas
    - `mod.rs` – Text, cursor, selection and editing commands
    - `movement.rs` – Characters, words, lines and paragraphs around a position
    - `history.rs` – Undo and redo by word
    - `view.rs` – Wrapping, cursor place, scrolling and drawing
    - `tests.rs` – Tests
  - `layout.rs` – Shared width-aware layout engine for Markdown, plain text, and inline image placeholders
  - `markdown/` – Modular markdown pipeline (parser, renderer, lists, code, metadata, table) plus wrapping helpers
    - `code.rs` – Fenced code block parsing and syntax-highlighted rendering
    - `lists.rs` – List parsing and rendering
    - `metadata.rs` – Span metadata for inline styles and links
    - `mod.rs` – Markdown module declarations and exports
    - `parser.rs` – Markdown token parser
    - `render.rs` – Markdown-to-terminal renderer with theme and syntax support
    - `table.rs` – Table parsing and rendering
    - `test_fixtures.rs` – Messages with code block edge cases for tests
    - `tests/` – Markdown rendering test suites
      - `helpers.rs` – Shared assertions and render helpers
      - `lists.rs` – List tests
      - `misc.rs` – Tests outside the other suites
      - `mod.rs` – Test module declarations
      - `syntax_spans.rs` – Syntax highlighting and span metadata tests
      - `tables.rs` – Table tests
      - `wrapping.rs` – Wrapping tests
  - `markdown_wrap.rs` – Unicode-aware span wrapping shared between markdown rendering and range computation
  - `mod.rs` – UI module declarations
  - `osc.rs` – OSC 8 hyperlink encoding for rendered lines
  - `osc_backend.rs` – Ratatui backend that emits hyperlinks, wide glyphs, and inline images, and erases blank ends of rows
  - `osc_state.rs` – Visible hyperlink and image placements for each frame
  - `picker.rs` – Picker controls and rendering
  - `span.rs` – Semantic span metadata for links, prefixes, code, and images
  - `syntax.rs` – Each rendering thread caches up to 64 highlighted blocks.
    For the latest cache insertion it also keeps Syntect state through the
    last newline. Appending text with the same language and theme reuses
    completed lines and replaces the previous cache entry. The unfinished
    line is parsed again because new text can change its tokens.
  - `theme.rs` – Theme loading and management
- `utils/` – Utility functions and helpers
  - `auth.rs` – Provider authentication headers and same-origin redirect client
  - `browser.rs` – Opens web pages in the default browser
  - `clipboard.rs` – Reads and writes the system clipboard through platform commands
  - `color.rs` – Terminal color detection and palette quantization
  - `editor.rs` – External editor command parsing and async process execution
  - `interactive_command.rs` – PTY-backed interactive command runner, output capture, and sanitization
  - `input.rs` – Text input sanitization
  - `line_editor.rs` – Shared single-line terminal editor for interactive CLI/auth prompts
  - `logging.rs` – Conversation log with a background writer thread
  - `mod.rs` – Utility module declarations
  - `path.rs` – The home directory in paths that users and models write
  - `terminal_handoff.rs` – Shared guard that suspends and restores the TUI around external programs
  - `test_utils.rs` – Test app, environment guard, mock HTTP, and image helpers
  - `readable_json.rs` – JSON as indented text for people, without quotes and escapes
  - `text.rs` – Whitespace collapsing and truncation for summaries and labels
  - `url.rs` – URL parsing and normalization helpers

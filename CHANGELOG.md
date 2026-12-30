# Changelog

## 0.8.1

### Before you upgrade
- **Fetch URL** no longer opens addresses on your computer and local network. If you need this, for example for a web server that you are developing, turn on **Allow local addresses** in `/tools`.

### Security
- Links in a reply can no longer send control codes to your terminal. In 0.8.0, a model could use this to change your clipboard, for example.
- The log of `--debug-mcp` can only be read by you, and no longer contains the arguments of MCP servers, which can include keys.

### Added
- **Keys without a keychain:** where none is running, as on most Linux servers, Chabeau keeps keys in a file. It encrypts them if the system can, and otherwise asks you first.
- **MCP sign-in** works with more services without registering Chabeau there first, as it now supports Client ID Metadata Documents.
- **Read file** reads files of any size, and any part of them.
- **Execute command** has a time limit that the model can set, two minutes by default. The model gets the output so far if a command takes longer.
- Paths in the file and command tools can start with `~`.

### Changed
- Long questions about a tool can be scrolled, and the inspector shows JSON as readable text. Press `D` for the original.
- Stopping a command also stops everything that it started, and programs that it leaves in the background no longer hold up the chat.

### Fixed
- Settings no longer get lost if you change them in two places at once, for example in the app and with `chabeau mcp edit`.
- `chabeau` ends quietly if its output is closed, as in `chabeau --version | head -1`.

## 0.8.0

### Before you upgrade
- **Changed keys:** `Ctrl+P` now opens the command palette, and `Ctrl+X` waits for a second key. To select messages, use `Alt+Up`, or `Ctrl+X` and then `p` (yours) or `r` (replies).
- **Lists:** `j` and `k` now search like all other letters. Move with the arrow keys.
- **Quitting:** if a chat isn't saved, `Ctrl+D` asks whether to save it, and `Ctrl+C` must be pressed twice.
- **Cards folder:** `CHABEAU_CARDS_DIR` no longer works. Use `CHABEAU_CONFIG_DIR`; cards are in its `cards` folder.
- **OpenAI and Anthropic** are now used through their own current APIs. To use OpenAI with Chat Completions, add it as a custom provider.
- Building from source needs Rust 1.96.

### Added
- **Setup inside the app:** add and change providers, MCP servers, characters, personas and presets without the command line.
- **Command palette:** `Ctrl+P` finds every command and setting.
- **Saved chats:** `/save`, `/sessions` and `chabeau resume`. Started by Mara van der Laan.
- **Attachments:** images, PDFs, audio, video and text files with `/attach`, `--attach` or `Ctrl+V`.
- **Images:** shown in the chat in terminals that support it. Create and edit them with OpenAI, OpenRouter and Venice AI.
- **Built-in tools** for files, shell commands, web pages, web search, other models, images and memory. All are off at first.
- **Reasoning:** `/thinking` shows what the model thinks, and `/effort` sets how much it reasons.
- **Usage:** `/usage` shows tokens, context size and, if known, costs.
- **Google Gemini** as a built-in provider.
- **MCP:** version 2026-07-28, sign-in inside the app, questions from servers, progress of tool calls, and instructions from servers.
- **Themes:** Amber, Phosphor and High Contrast Light. Your own themes can also set the look of dialogs and the colors of Markdown.
- **Copying:** `/copy` for the last reply, and `Ctrl+X` commands for the whole chat and the thinking.
- **`native-tls`**, an optional build feature that uses the certificates of your system. By Tobias Schmidl.

### Changed
- Tool calls are shown as compact, aligned lines.
- The input has selection with `Shift`, undo word by word, and more editing keys. Unsent text is kept while you edit an earlier message.
- Requests are repeated after temporary errors, and prompts are cached to save costs.
- MCP tools can take as long as they need, instead of 60 seconds. You can set a limit for each server.
- `/mcp` opens a list of servers instead of printing text into the chat.
- Comments and layout in `config.toml` are kept when settings change.
- Long chats are drawn faster.
- New user guide and shorter README.

### Fixed
- All Anthropic models are listed, not only the newest 20.
- MCP sign-ins that expire during a chat are renewed, and signing in is protected better against misleading servers.
- MCP tools with the same name on several servers no longer get mixed up.
- Personas with `name` instead of `display_name`, as the README showed, no longer keep the settings from loading.
- Copying with the mouse leaves no trailing spaces, and some emoji leave no stray characters.
- The terminal is restored after a crash.

## 0.7.3

### Changed
- Unified interactive CLI input handling behind a shared line editor so auth and MCP setup flows behave more consistently.
- Improved input sanitization performance for interactive text entry paths.
- Updated locked dependency versions to current compatible patch releases.

## 0.7.2

### Fixed
- Restored the default input prompt title after a response finishes streaming so the UI no longer remains in interrupt/retry mode once activity ends.

## 0.7.1

### Added
- Added support for custom per-server HTTP headers in MCP streamable HTTP configurations.
- Added automatic refresh for MCP OAuth access tokens when refresh tokens are available.

### Changed
- Updated `chabeau mcp add` and `chabeau mcp edit` basic mode prompts to request only required fields.
- Improved MCP startup responsiveness by initializing and refreshing server metadata concurrently with bounded parallelism.
- Reused pooled HTTP clients for streamable MCP server requests to reduce repeated connection setup overhead.
- Unified MCP progress feedback with the pulsing status indicator, including MCP labeling and interruption-aware behavior.
- Updated locked dependency versions to current compatible patch releases.

### Fixed
- Fixed streamable HTTP MCP handshake sequencing by sending `notifications/initialized` after successful initialize and before normal requests.
- Fixed streamable HTTP event-stream handling by normalizing `Content-Type` parsing for SSE responses.
- Fixed streamable HTTP protocol negotiation handling by sending the negotiated `MCP-Protocol-Version` header on MCP requests.

## 0.7.0

### Added
- MCP (Model Context Protocol) client with streamable HTTP and stdio transport, tool discovery, resource browsing, prompt invocation, sampling, cursor paging, inspector dialog for requests and results, payload retention settings and instant recall of payloads from memory, auth workflows, server capabilities display, tab completion, and a YOLO mode that suppresses permission prompts.
- Expanded `chabeau set` support for scalar configuration values.
- Piping support: `chabeau say` accepts stdin and produces plain-text output when not connected to a TTY.
- Cursor color theming, and a new input cursor style that works more reliably across terminals.
- Ctrl+P copy-to-clipboard feature for user messages.
- Clickable image links, markdown horizontal rules, and hanging indent support for lists.
- Log-related events are now included in logs.

### Changed
- [BREAKING] New provider management workflows in the CLI (`chabeau provider`), replacing `chabeau auth` and `chabeau deauth`
- Leveraged `LazyLock` and relaxed dependency version pins.

### Fixed
- Markdown rendering: fix adjacent punctuation handling, double blank lines after blockquotes, blank lines in nested lists, and nested bullet indentation.
- Code block highlight extends to full line width with correct selection styling.
- Transcript receives focus after `/help` for immediate scrolling.
- Logging: atomic file rewrites to prevent corruption; fix `/refine` rewrite deduplication; log errors surfaced to users instead of stderr.
- Resolved `vergen` version incompatibility.

## 0.6.0

### Added
- Added `chabeau say` command for single-turn, TUI-less chat.
- Added assistant message editing (Ctrl+X) to revise or truncate responses without resending.
- Added `/refine` command for refining the last response.
- Added `/clear` command to clear the conversation transcript.
- Added printing of a formatted, monochrome transcript on Ctrl+D exit.
- Added focus-driven navigation with visible focus cues so Tab/Shift+Tab can cycle between input, transcript, and completions.
- Enabled compose-mode shortcuts while editing existing messages to keep long-form drafting controls consistent.

### Changed
- Re-formatted the provider list table (`chabeau -p`) into a cleaner, more readable layout.
- Expanded compose mode's input area to provide more vertical space and better layout persistence during drafting.

### Fixed
- Fixed an issue where `chabeau set` commands did not validate their inputs, allowing invalid values to be saved.
- Optimized keyring lookups by deferring provider enumeration until necessary, improving startup time.
- Resolved multiple soft-wrap navigation bugs so wrapped lines, cursor tracking, and in-place edits behave consistently.

## 0.5.1

### Added
- Added a picker inspect action so you can review full metadata for characters, presets, and providers without leaving the selector, with CLI/TUI shortcuts and detailed views (`src/core/app/picker`, `src/ui/picker.rs`, `src/cli/character_list.rs`).
- Introduced configurable built-in presets alongside a status bar badge that highlights the active preset, making it easier to see which instructions are in effect (`src/core/preset.rs`, `src/core/builtin_presets.rs`, `src/ui/renderer.rs`).
- Expanded theming support so informational, warning, and error app messages render with styled prefixes across the UI, logs, and configuration presets (`src/core/message.rs`, `src/ui/theme.rs`, `src/utils/logging.rs`).

### Changed
- Made the TUI title bar adaptive so session metadata, presets, and connection details reflow cleanly across terminal widths (`src/ui/title.rs`, `src/ui/renderer.rs`).
- Improved API error presentation by surfacing structured context during startup and streaming, reducing guesswork when providers fail (`src/core/chat_stream.rs`, `src/core/app/actions.rs`, `src/main.rs`).

### Fixed
- Hardened credential handling by skipping the keyring when it is disabled and falling back to environment variables when the system keyring is unavailable (`src/auth/mod.rs`, `src/core/keyring.rs`, `src/core/providers.rs`).
- Prevented empty assistant message tails by trimming unfinished responses when streams abort unexpectedly (`src/core/app/conversation.rs`, `src/core/app/actions.rs`).
- Propagated configuration load failures through the CLI and UI so errors are reported immediately instead of risking silent data loss (`src/core/config.rs`, `src/cli/mod.rs`, `src/core/app/settings.rs`).
- Routed server-sent event errors to the UI and deduplicated warning spam so streaming problems are visible without overwhelming the interface (`src/core/chat_stream.rs`, `src/ui/chat_loop/mod.rs`).

## 0.5.0

### Added
- Introduced character cards across the CLI and TUI, including import commands, picker navigation, API injection, and default assignments per provider/model (`src/character`, `src/cli`, `src/commands`, `src/core/app`).
- Introduced persona management so you can define user identities, switch them via `/persona` or `--persona`, persist provider-specific defaults, and have display names/bio substitutions reflected throughout the UI and transcripts (`src/core/preset.rs`, `src/core/persona`, `src/ui/chat_loop`).
- Added reusable preset instructions with picker and CLI support (`/preset`, `--preset`), variable substitution, and provider/model default assignments for faster context switching (`src/core/preset.rs`, `src/core/app/picker`, `src/commands`).
- Added a slash command registry with Tab completion to make command discovery faster (`src/commands`, `src/ui/chat_loop`).

### Changed
- Centralized configuration persistence through an orchestrator that caches the latest state, reducing redundant file writes and keeping personas/presets in sync across CLI and TUI flows (`src/core/config.rs`, `src/core/app/settings.rs`).
- [BREAKING] Removed the `pick-default-model` and `pick-default-provider` CLI commands in favor of the TUI pickers and `chabeau set`.
- Upgraded the Markdown parser to pulldown-cmark 0.13, unlocking GitHub-flavored callouts alongside superscript and subscript inline syntax (`Cargo.toml`, `src/ui/markdown.rs`).
- Streamlined chat loop action handling to reduce lock contention and centralize picker, retry, and submission flows (`src/core/app`, `src/ui/chat_loop`).

### Fixed
- Ensured Markdown code blocks nested inside lists render correctly when streaming responses (`src/ui/markdown.rs`).
- Normalized provider identifiers across configuration, auth, and CLI commands so mixed-case provider names resolve reliably (`src/core/config.rs`, `src/auth`, `src/cli`).
- Ensured conversation logging initializes the output file immediately when logging starts (`src/utils/logging.rs`).
- Reused provider sessions to avoid redundant authentication prompts when switching providers (`src/core/app/session.rs`).

## 0.4.0

### Added
- Compose mode toggled with F4 (Enter inserts newlines; Alt+Enter/Ctrl+J send) to make long-form drafting easier (`src/ui/chat_loop`, `src/builtins/help.md`).
- OSC 8 hyperlink rendering across chat, tables, and pickers via span metadata and a custom Crossterm backend (`src/ui/osc_backend.rs`, `src/ui/osc_state.rs`, `src/ui/osc.rs`).
- Adaptive color fallback that detects truecolor/256/16-color terminals and exposes a `CHABEAU_COLOR` override (`src/utils/color.rs`, `src/core/app.rs`).
- In-app provider picker and config persistence so `/provider` mirrors `/model` for discovery and defaults (`src/ui/picker.rs`, `src/ui/chat_loop`, `src/builtins/help.md`).
- `--env` startup mode to force environment-based credentials when providers are configured (`src/core/app.rs`, `src/cli/mod.rs`).

### Changed
- Introduced a shared width-aware layout engine and span metadata pipeline for Markdown/plain rendering, enabling horizontal table scrolling and consistent wrapping (`src/ui/layout.rs`, `src/ui/markdown.rs`, `src/utils/scroll.rs`).
- Modularized the chat loop with a keybinding registry, centralized redraw/height management, and event-driven rendering for smoother selection and paging (`src/ui/chat_loop`, `src/core/app.rs`).
- Expanded the streaming indicator into an eight-frame animation for a smoother pulse while responses generate (`src/ui/renderer.rs`).

### Fixed
- Normalized server-sent event parsing so streaming responses continue even when providers omit whitespace in `data:` lines (`src/ui/chat_loop/stream.rs`).
- Coalesced streamed chunks per render tick to avoid flickering partial updates and ensure markers finalize correctly (`src/ui/chat_loop/mod.rs`).
- Appended streamed content onto the in-progress assistant message instead of replacing it, preserving incremental updates during retries and long replies (`src/core/app/conversation.rs`).
- Deduplicated custom providers in the authentication removal menu so entries shared with built-ins only appear once (`src/auth/mod.rs`).
- Forced redraws and closures for stale OSC 8 hyperlinks, preventing scrolled links from lingering after the content changes (`src/ui/osc_backend.rs`).

### Performance
- Cached built-in provider definitions after the first load to avoid repeatedly parsing the embedded TOML (`src/core/builtin_providers.rs`).

## 0.3.5

### Added
- Add `/dump` command to export conversations to files (`src/commands/mod.rs`)

### Changed
- Include timestamps when starting, pausing, and resuming conversation logs (`src/utils/logging.rs`)

## 0.3.4

### Fixed

- Fixed cursor position calculation when text wraps in input fields (`src/core/text_wrapping.rs`)

## 0.3.3

### Fixed

- Fixed API token input handling with proper input saniitization

## 0.3.2

### Fixed
- Restored TLS support in reqwest client that was broken by dependency optimization

## 0.3.1

## Added
- Enhanced version information command (`--version`) with build details and git history in `src/cli/mod.rs`
- Reproducible build support using `SOURCE_DATE_EPOCH` and `VERGEN_IDEMPOTENT` environment variables

## Changed
- Optimized dependency features to reduce build time and binary size

## 0.3.0

### Added
- URL normalization utilities to prevent API endpoint issues (`src/utils/url.rs`)
- Support for additional built-in providers: Venice AI, Groq, Mistral, Cerebras (`src/builtins/models.toml`)
- Multi-line cursor navigation with Shift+Up/Down in input area (`src/ui/chat_loop.rs`)
- Token input masking with partial reveal toggle (F2) during authentication (`src/auth/mod.rs`)

### Changed
- Custom provider configurations now stored in main config file instead of keyring (`src/core/config.rs`)

### Fixed
- Prevent system messages (like `/help` output) from being sent to API (`src/core/app.rs`)

### Breaking
- Existing custom provider configurations will need to be recreated due to storage mechanism change

## 0.2.3

### Added
- Interactive provider selection command: `chabeau pick-default-provider` (`src/cli/pick_default_provider.rs`)

### Fixed
- Fixed streaming indicator display in combination with multi-line input

### Breaking
- Changed CLI command names for default configuration:
  - `set-default-model` → `pick-default-model`
  - Existing scripts using old command names will need to be updated

## 0.2.2

### Added
- Support for Ctrl+A/Ctrl+E, left/right to navigate input

### Fixed
- Sanitize pasted text input to prevent TUI corruption by converting tabs to spaces and filtering control characters (`src/ui/chat_loop.rs`)

## 0.2.1

### Added
- Multi-line input support with Alt+Enter keybinding (`src/core/app.rs`, `src/ui/chat_loop.rs`)
- Input area scrolling for long messages (`src/core/app.rs`)
- Dynamic input height expanding up to 6 lines (`src/core/app.rs`)

### Changed
- Improved terminal paste handling with bracketed paste mode support (`src/ui/chat_loop.rs`)
- Updated external editor shortcut from Ctrl+E to Ctrl+T (`README.md`, `src/cli/mod.rs`, `src/commands/mod.rs`)

## 0.2.0

### Added

- Added support for Anthropic API provider with proper header handling
- Configuration management system for default providers and models (`src/core/config.rs`)
- New CLI commands for setting default model & provider (`src/cli/set_default_model.rs`)

### Changed
- Default model selection now automatically uses newest available model when none is configured

## 0.1.0

Initial release with key features:
- Streaming OpenAI API support
- Scrolling dialog window
- Multi-provider support
- Store keys in system keyring
- External editor support
- Optionally log conversations
- Message retries

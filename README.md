# Chabeau - Terminal Chat Interface

![Chabeau rendering a complex table](chabeau.png)

Chabeau is a full-screen terminal chat interface that connects to various AI APIs for real-time conversations. Chabeau brings the convenience of modern chat UIs to the terminal with a focus on speed, ergonomics, and sensible defaults. It is not primarily a coding agent, though with its built-in toolbox (local files, shell commands, web access) it can function as one. Preliminary support for the Model Context Protocol is in development, making it possible to connect Chabeau with various local and remote services as well.

![Our friendly mascot](chabeau-mascot-small.png)

## Table of Contents
- [Features](#features)
- [Getting Started](#getting-started)
  - [Install](#install)
  - [Authenticate](#authenticate)
  - [Launch](#launch)
- [Working with Providers and Models](#working-with-providers-and-models)
- [Session Management](#session-management)
- [Configuration](#configuration)
- [MCP Servers](#mcp-servers)
- [Built-in Tools](#built-in-tools)
- [Character Cards](#character-cards)
- [Personas](#personas)
- [Presets](#presets)
- [Appearance and Rendering](#appearance-and-rendering)
- [Keyboard and Workflow Tips](#keyboard-and-workflow-tips)
- [Architecture Overview](#architecture-overview)
- [Development](#development)
- [License](#license)

## Features

### See it in action

- [Message retry](https://permacommons.org/videos/chabeau-0.7.0/retry.mp4)
- [Presets](https://permacommons.org/videos/chabeau-0.7.0/preset-short.mp4)
- [Themes](https://permacommons.org/videos/chabeau-0.7.0/themes.mp4)
- [User message editing](https://permacommons.org/videos/chabeau-0.7.0/user-edit.mp4)
- [Assistant response editing](https://permacommons.org/videos/chabeau-0.7.0/assistant-edit.mp4)
- [Character cards](https://permacommons.org/videos/chabeau-0.7.0/character.mp4)
- [In-place refinement](https://permacommons.org/videos/chabeau-0.7.0/refine.mp4)
- [Syntax highlighting](https://permacommons.org/videos/chabeau-0.7.0/syntax.mp4)
- [Code block selection](https://permacommons.org/videos/chabeau-0.7.0/codeblock.mp4)
- [Complex tables](https://permacommons.org/videos/chabeau-0.7.0/table.mp4)
- [MCP tool calls](https://permacommons.org/videos/chabeau-0.7.2/mcp.mp4)
- [Inspecting MCP requests](https://permacommons.org/videos/chabeau-0.7.2/mcp-inspector.mp4)

The MCP server shown in the videos above is "[MCP Research Friend](https://github.com/permacommons/mcp-research-friend)", a Permacommons project.

### Full feature list

- Full-screen terminal UI with real-time streaming responses, and a `[thinking]` label while a model reports that it is reasoning
- Markdown rendering in the chat area (headings, lists, quotes, tables, callouts, horizontal rules, superscript/subscript, inline/fenced code) with clickable OSC 8 hyperlinks
- Inline image display on Kitty-compatible terminals (Kitty, Ghostty, WezTerm, Konsole) and Sixel-capable terminals for PNG, JPEG, and WebP images returned by models, MCP tool results/resources, and Markdown data URIs, with descriptive text fallbacks elsewhere
- OpenAI, OpenRouter, and Venice AI image models in the model picker: selecting an image model switches Chabeau into image mode, where your input describes an image to generate (description only for now)
- Image editing in chat: with the **Run prompt** built-in tool enabled, ask your chat model to change or combine images already in the conversation
- Image viewing in chat: with the **View image** built-in tool enabled, chat models that accept images can look at generated images and images from MCP tools
- Modal pickers and inspectors temporarily suspend hyperlink rendering to keep the screen clean
- Built-in support for many common providers (OpenAI, OpenRouter, Poe, Anthropic, Google Gemini, Venice AI, Groq, Mistral, Cerebras)
- Support for quick custom configuration of new OpenAI-compatible providers
- Interactive dialogs for selecting models and providers
- Character card support (v2 format) with in-app picker and defaults per provider/model
- Persona system for defining reusable user identities with variable substitution support
- Reusable preset instructions with picker and CLI toggles for quick context switching
- Extensible theming system that degrades gracefully to terminals with limited color support
- Secure API key storage in system keyring with config-based provider management
- Multi-line input (IME-friendly) with compose mode that can expand to half the terminal for longer responses
- Message retry and message editing
- On-demand refinements of the last assistant response with `/refine <prompt>`
- Slash command registry with inline help for faster command discovery
- Conversation logging with pause/resume; quick `/dump` of contents to a file
- Optional built-in tools for local files, shell commands, URL fetching, provider/model queries, and global key/value memory, configured with `/tools`
- Saved chat sessions with `/save`, `/load`, `/sessions`, and `chabeau resume`
- Syntax highlighting for fenced code blocks (Python, Bash, JavaScript, and more)
- Inline block selection (Ctrl+B) to copy or save fenced code blocks
- Command palette (Ctrl+P) to search and run every command and setting
- User message selection (Ctrl+X, then `p`) to revisit and copy prior prompts, and `/copy` for the latest reply
- Assistant message editing (Ctrl+X, then `r`) to revise or truncate assistant responses without resending; selected messages containing images can be saved with `s` (single files or numbered multi-image exports)
- Images, PDFs, audio, video and text files in your messages with `/attach`, and pasted screenshots
- The model's thinking in a separate panel with `/thinking`, where the provider sends it
- Reasoning effort per model with `/effort`, for models that support it
- Token usage of the latest request and how full the context is in the title bar, where the provider reports it and the terminal is wide enough; `/usage` for details
- Automatic retries when a provider is overloaded, limits your request rate, or can't be reached: up to three, as long as no part of the reply has arrived. The status line says when the next one is due, and `Esc` cancels it
- Prettified API error output with Markdown summaries for easier troubleshooting

For features under consideration, see [WISHLIST.md](WISHLIST.md).

## Getting Started

### Install
```bash
cargo install chabeau
```

Versioned release binaries (tagged semver releases) are published on the
[GitHub Releases page](https://github.com/permacommons/chabeau/releases)
after the release tag becomes reachable from `main` (for example, when a
`release/*` branch carrying the tag is merged).

Nightly pre-release binaries are also published under the `Nightly`
pre-release tag.

Each nightly artifact includes per-file SHA-256 checksums plus a combined
`SHA256SUMS` file. Nightly releases also include `SHA256SUMS.sig` and
`SHA256SUMS.pem`, produced by keyless Sigstore signing in GitHub Actions.

On macOS, unsigned nightly binaries may be quarantined by Gatekeeper. If you
trust the downloaded artifact, you can remove the quarantine attribute:

```bash
xattr -d com.apple.quarantine ./chabeau
```

Run unsigned binaries at your own risk.

Stable release artifacts are signed by `.github/workflows/publish.yml`.
Nightly checksum manifests are signed by `.github/workflows/nightly.yml`.
You can verify them with:

```bash
# Stable release checksums
cosign verify-blob \
  --signature SHA256SUMS.sig \
  --certificate SHA256SUMS.pem \
  --certificate-identity-regexp 'https://github.com/permacommons/chabeau/\.github/workflows/publish\.yml@refs/heads/main' \
  --certificate-oidc-issuer https://token.actions.githubusercontent.com \
  SHA256SUMS

# Nightly checksums
cosign verify-blob \
  --signature SHA256SUMS.sig \
  --certificate SHA256SUMS.pem \
  --certificate-identity-regexp 'https://github.com/permacommons/chabeau/\.github/workflows/nightly\.yml@refs/heads/main' \
  --certificate-oidc-issuer https://token.actions.githubusercontent.com \
  SHA256SUMS

sha256sum -c SHA256SUMS
```

### Configure Providers
```bash
chabeau provider list
chabeau provider add
```

### Launch
```bash
chabeau         # Uses defaults; opens pickers when needed
```

Inside the TUI, use `/provider` and `/model` to switch, and `/help` to see a full breakdown of commands and keyboard shortcuts.

## Working with Providers and Models

```bash
chabeau                              # Start chat with defaults (pickers on demand)
chabeau --provider openai            # Use specific provider
chabeau --model gpt-5                # Use specific model
chabeau --log conversation.log       # Enable logging immediately on startup
chabeau resume                       # Pick a saved chat session to continue
chabeau --session <session-id>       # Restore a specific saved chat session
```

Discover available options:

```bash
chabeau -p                           # List providers and auth status
chabeau -m                           # List available models
chabeau -p openrouter -m             # List models for specific provider
```

In the TUI, run `/provider` and select "[New provider]" to add an API key for a built-in
provider, or any other provider with a compatible API. Press F2 to change the selected one,
including settings such as its context size. Ctrl+D in the form deletes it, or removes the
key of a built-in one. API keys are stored in the system keyring, and changes to the
provider in use apply from your next message.

Manage providers from the CLI:

```bash
chabeau provider list
chabeau provider add                 # Built-in token or custom provider
chabeau provider add poe             # Shortcut for built-in provider token
chabeau provider add my-provider     # Shortcut for custom provider id
chabeau provider edit <provider-id>
chabeau provider remove <provider-id>  # Remove custom provider, or built-in token
```

Most users only need `provider add`; it can either attach a token to a
built-in provider or create a custom provider and prompt for a token.
Use `chabeau provider token ...` commands later when rotating or removing
credentials.
Environment variables are used only if no providers are configured, or when you pass `--env`.

```bash
export OPENAI_API_KEY="your-api-key-here"
export OPENAI_BASE_URL="https://api.openai.com/v1"  # Optional
chabeau --env     # Force using env vars even if providers are configured
```

### Quick, Single-Turn Chats

For quick, one-off questions without launching the full TUI, use the `say` command:

```bash
chabeau say "What is the capital of France?"
```

This command sends a single-turn message to the configured model, streams the response directly to your terminal, and exits. It respects your markdown settings, emits OSC8 hyperlinks when your terminal supports them, and uses a monochrome theme for clean, readable output. Image responses are printed as descriptive `[Image ...]` captions instead of terminal graphics. Image-generation models are not supported in `say` mode yet.

To ask about a file, attach it with `--attach` (or `-a`), once for each file:

```bash
chabeau say -a report.pdf -a chart.png "Do these agree?"
```

See [Attaching Files](#attaching-files) for the supported types.

MCP and built-in tools are disabled in `chabeau say` mode.

When you omit the prompt argument, `chabeau say` will read from piped or redirected stdin (trimming trailing whitespace) before showing the usage message, so `cat prompt.txt | chabeau say` works as expected.

When stdout is redirected to a file or piped into another program, Chabeau automatically falls back to a plain-text streaming mode. This mode skips OSC8 hyperlinks and cursor control so captured output stays free of escape codes.

If you have multiple providers configured but no default set, Chabeau will prompt you to specify a provider with the `-p` flag. The `-p` and other global flags can be placed before or after the prompt.

Environment variable values can make their way into shell histories or other places they shouldn't, so using the keyring is generally advisable.

## Session Management

Use `/save [name]` to persist the current conversation. Use `/load` or
`/sessions` to browse saved sessions in a picker, or `/load <session-id>` to
restore one directly. The picker lists the most recently modified sessions first
(F6 sorts by name) and previews the selected session, including its latest
messages. Ctrl+O opens a longer excerpt with the session ID. Press Del and confirm
with `y` to permanently delete the selected session; any other key cancels.

Run `chabeau resume` to start with the session picker, or
`chabeau --session <session-id>` to start from a specific session.

If you quit with Ctrl+D and the conversation has changes that aren't saved,
Chabeau asks whether to save it: `y` or Ctrl+D again saves and quits, `n` quits
without saving, and any other key returns to the chat. A session that already has a name keeps it.
With Ctrl+C, press it a second time to quit without saving.

`/clear` starts a new session, so saving afterwards doesn't overwrite the earlier
one.

Saved sessions are directories under Chabeau's data directory, such as
`~/.local/share/chabeau/sessions/<session-id>/` on Linux. Each contains
`session.json` and an `attachments/` directory for images, other files returned
by tools, and very long tool results. Set `CHABEAU_DATA_DIR` to use a different
data directory; sessions are stored in its `sessions/` subdirectory.

**Privacy:** a saved session contains the whole conversation and the full
arguments and results of every tool call. That can include file contents, command
output and any secrets in them. Chabeau's own API keys are not saved. Conversations
that you don't save are not written to disk, unless you turn on logging or export
them.

Sessions saved in an older format can't be loaded. The session picker says how
many there are.

## Configuration

Chabeau stores its configuration in `config.toml`.

- Linux: `~/.config/chabeau/config.toml`
- macOS: `~/Library/Application Support/org.permacommons.chabeau/config.toml`

Generally, you can rely on the UI: when you use interactive commands like `/model`, `/provider`, `/theme`, or `/character`, press Alt+Enter (or Ctrl+J) to persist the selection.

### `chabeau set` / `chabeau unset`

`chabeau set` handles **scalar values and selection defaults** — anything that's a single value or a provider/model mapping. Run `chabeau set` with no arguments to print the current configuration and see which values are explicitly set versus inherited defaults.

```bash
chabeau set                                              # Show all settings
chabeau set default-provider openai                      # Provider selection
chabeau set theme dracula                                # Theme selection
chabeau set default-model openai gpt-4o                  # Default model per provider
chabeau set default-character openai gpt-4 hypatia       # Default character per provider/model
chabeau set default-persona anthropic claude-3 developer  # Default persona per provider/model
chabeau set default-preset openai gpt-4o short           # Default preset per provider/model
chabeau set default-effort openai gpt-5 high             # Default reasoning effort per provider/model
chabeau set markdown off                                 # Toggle markdown rendering
chabeau set syntax off                                   # Toggle syntax highlighting
chabeau set builtin-presets off                          # Toggle built-in presets
chabeau set refine-prefix "REVISE:"                      # Custom refine trigger
chabeau set refine-instructions "Custom instructions"    # Custom refine system prompt
chabeau set mcp agpedia off                              # Enable/disable an MCP server
chabeau set mcp agpedia yolo on                          # Toggle auto-approve for a server
```

Every `set` key has a matching `unset` to clear the value:

```bash
chabeau unset default-provider
chabeau unset default-model openai                       # Provider-keyed: pass the provider
chabeau unset default-character "openai gpt-4"           # Provider/model-keyed: quote both
chabeau unset markdown                                   # Reverts to default (on)
chabeau unset mcp agpedia                                # Reverts to default (on)
chabeau unset mcp "agpedia yolo"                         # Reverts to default (off)
```

### Editing `config.toml` by hand

The following structured definitions need to be edited in `config.toml`
directly:
- **Custom themes** — multi-field color/style definitions under `[[custom_themes]]`
- **Personas** — id, display name, and bio under `[[personas]]`
- **Presets** — id, pre, and post instructions under `[[presets]]`

You can also edit the following in `config.toml`, but you don't strictly need to:
- **Custom providers** — can be configured via `chabeau provider` subcommands
- **MCP servers** — can be configured via `chabeau mcp` subcommands

### Provider authentication and API protocol

Each provider selects an `auth_mode` for its authentication headers and an
`api_protocol` for its request and response format:

- `openai-responses` (OpenAI) is OpenAI's current API. Some of its models need it to
  use tools and reasoning together. Chabeau asks the provider not to store
  responses, and sends the conversation with each request instead.
- `openai-chat-completions` (OpenRouter, Poe, Google Gemini, Venice, Groq, Mistral, and Cerebras) is
  the older format that most other providers offer.
- `anthropic-messages` (Anthropic) is Anthropic's native protocol.

The protocol of a built-in provider can't be changed, but you can add the same
service as a custom provider. For example, to use OpenRouter with the Responses API:

```toml
[[custom_providers]]
id = "openrouter-responses"
display_name = "OpenRouter (Responses)"
base_url = "https://openrouter.ai/api/v1"
api_protocol = "openai-responses"
```

Then store your API key with `chabeau provider token add openrouter-responses`. In the
same way, you can use OpenAI (`https://api.openai.com/v1`) with
`openai-chat-completions` if a model doesn't support the Responses API.

OpenAI, OpenRouter, and Venice AI support image generation through their
`image_protocol` settings: `openai-images`, `openrouter-images`, and `venice`.
Open `/model` to see both chat and image models (image models are marked
`[image]`). OpenAI image models are recognized by model ID (`gpt-image*`,
`chatgpt-image*`, `dall-e*`), OpenRouter models use their advertised output
modalities, and Venice models use the provider's model type. Selecting an image
model switches the input into image mode automatically; entering a description
generates an image through the provider's Images API (`POST /images/generations`
for OpenAI, `POST /images` for OpenRouter, or `POST /image/generate` for Venice)
and displays it inline. Selecting a chat model switches back to normal chat.
Changing `/model` or `/provider` cancels an in-flight image generation. The
selected image-model kind is remembered when saved as a default or stored in a
session. Custom providers can opt into the same protocols with
`image_protocol` in `config.toml`.

Use `/provider`, `chabeau provider add -a` or `chabeau provider edit <id>` to choose both
settings interactively. Custom providers default to `openai` authentication
and `openai-chat-completions` when the settings are omitted. For a native
Messages gateway, the config looks like this:

```toml
[[custom_providers]]
id = "private-anthropic"
display_name = "Private Anthropic Gateway"
base_url = "https://gateway.example/v1"
auth_mode = "anthropic"
api_protocol = "anthropic-messages"
```

Chabeau doesn't limit the length of responses. The Messages protocol requires a
limit, so Chabeau looks up the model's maximum, or uses 64,000 tokens if the
provider doesn't report it. If a custom provider needs a different limit, set
`max_output_tokens` in its `[[custom_providers]]` entry. A warning appears when a
response is cut off by a limit, or stopped by a refusal or content filter.

Chabeau asks for prompt caching where it is not automatic: with Anthropic, and for
Claude and some Qwen models on OpenRouter. This makes longer chats cheaper, although the first
use of a prompt costs a little more. `chabeau say` doesn't use it. OpenRouter, Mistral
and Venice also get a random ID for each conversation, so that its requests reach the
server that has the prompt cached. OpenRouter groups requests by this ID in its logs.
`/clear` or loading a session starts a new one. The title bar
shows the tokens of the latest request and how much of the input was cached.

If a custom provider needs something else, set it in its `[[custom_providers]]` entry:

```toml
# Whether to mark where to cache a prompt, with `cache_control` fields. This is the
# default with `anthropic-messages`, and for the models mentioned above.
prompt_cache_markers = true
# The field for the ID of the conversation: "prompt_cache_key" or "session_id"
prompt_cache_id_field = "prompt_cache_key"
```

Other gateways only get these fields if you turn them on, as they may reject them. Claude
models also cache less in chats with images if you use OpenRouter with
`openai-responses`, so prefer `openai-chat-completions` there.

Use `/usage` to see how much of the model's context the conversation fills, and the
tokens used in the last turn and since Chabeau started. A turn is everything between two
of your messages, so with tools it can take several requests. Requests from MCP servers
and the Run prompt tool are included, but not image generation. `/clear` and loading a
session only reset the last turn. Tokens written to the cache are shown separately, as
some providers charge more for them. Costs are only shown if the provider reports them in
its replies, as OpenRouter does. A `+` marks totals that are too low because a count is
missing.

Many providers report the size of the context in their model list, but not all do. For a
custom provider, you can set `max_context_tokens` in its `[[custom_providers]]` entry.

Existing configs can still use `mode` and `adapter`. Chabeau writes the new
names when it saves the config.

### Thinking panel

`/thinking` shows or hides a panel with what the model thinks before and between its
replies. Chabeau remembers the choice; you can also use
`chabeau set thinking-panel on`. In terminals with at least 110 columns, the panel is
next to the chat. In narrower ones, it opens above the input while the model thinks.

Press Tab to move to the panel (or Shift+Tab, which goes the other way round), and
scroll with the arrow keys, PgUp/PgDn, Home and End. In a narrow terminal, this also reopens it after the reply has started. The panel
holds the thinking of the current turn, until you send the next message. It is not
logged or saved with the conversation.

Many models on OpenRouter and other providers send their thinking, or a summary of it.
While the panel is open, Chabeau also asks for summaries from:

- Anthropic, for Claude 5 and later. Older models only think if asked to, so Chabeau
  leaves that off.
- OpenAI, with `api_protocol = "openai-responses"`. OpenAI may require a verified
  organization for this.
- Gemini

If a provider refuses, Chabeau says why once and sends the request without asking.
Answers can start a little later while summaries are on. Opening the panel takes effect
with the next request.

### Reasoning effort

Use `/effort` to choose how much the current model reasons before it answers, or
set a level directly with `/effort high`. More effort is slower and costs more.
The levels depend on the model and range from `none` to `max`; `/effort default`
leaves the choice to the provider. The setting applies to the current model for
this session. To keep it, press Alt+Enter in the picker or use
`chabeau set default-effort`; `chabeau say` uses that default too. A new level takes effect with your next message, and
the title bar shows it if there is room.

OpenRouter, Anthropic, Venice AI and Poe report which levels a model supports. If a
provider doesn't, Chabeau offers the standard ones, and the provider may
reject those that the model lacks.

Copy [examples/config.toml.sample](examples/config.toml.sample) to your config directory for a starting point.

Both the CLI and TUI run mutations through the same configuration orchestrator. Chabeau caches the parsed file based on its last-modified timestamp, skipping redundant reloads when nothing has changed, and persists updates atomically so a failed write never clobbers your existing `config.toml`. Only the settings that changed are written, so your comments, the layout and any keys that Chabeau doesn't know stay as they are.

## MCP Servers

Chabeau lets you connect MCP servers (HTTP or stdio) and use their tools/resources from the TUI.

- Run `/mcp` to see your servers and whether they are connected. Select "[New MCP server]" to add one, or press `F2` to change or delete the selected one. When you save, Chabeau connects right away and says whether it worked. `Space` turns a server on or off, and `Enter` shows its state, tools, resources, prompts and instructions. In that window, `R` connects again and loads everything anew, and `C` copies it all, including the complete descriptions.
- The form has all settings, including access tokens, which are kept in the system keyring. If a server wants you to sign in, Chabeau opens its page in your browser after you save, and connects when you're done. To use an access token instead, change **Sign-in** in the form. There you can also sign out later.
- `/mcp <server-id> sign-in` signs in again, for example with another account. If a tool needs more permissions than you granted, the error message says so, and this command asks for them. Permissions that you already granted are kept.
- If a server doesn't let Chabeau register itself, a form asks for the ID of an OAuth client that you registered, and for its secret if it has one. If the client only works with a fixed redirect URI, enter its port, such as `8123` for `http://127.0.0.1:8123/oauth/callback`. The secret is stored in your system keyring, and used again when you sign in to the same server.
- You can also manage servers from the CLI: `chabeau mcp list`, `chabeau mcp add`, `chabeau mcp add -a`, `chabeau mcp edit <server-id>`, `chabeau mcp edit <server-id> -a`, and `chabeau mcp remove <server-id>`.
- `chabeau mcp add` and `chabeau mcp edit` run in basic mode by default and prompt only for required settings; use `-a`/`--advanced` to configure optional fields.
- HTTP servers can use bearer tokens with `chabeau mcp token list [server-id]`, `chabeau mcp token add <server-id>`, and `chabeau mcp token remove <server-id>`.
- Advanced MCP HTTP configs support custom request headers via `headers = { KEY = "VALUE" }` in `[[mcp_servers]]`.
- Streamable HTTP transport reuses pooled HTTP connections across MCP initialize/list/tool calls for lower request overhead.
- `chabeau mcp add` probes OAuth discovery for HTTP/HTTPS servers and starts browser auth when available. You can also run `chabeau mcp oauth list [server-id]`, `chabeau mcp oauth add <server-id>`, and `chabeau mcp oauth remove <server-id>` directly.
- If a server doesn't let Chabeau register itself, `chabeau mcp oauth add <server-id>` asks for a client as well. With `-a`, it always asks. Choose a fixed port with `--port`, and ask for more permissions with `--scope "files:write"`.
- For OAuth-backed MCP HTTP servers, Chabeau refreshes access tokens when they are about to expire or the server rejects them, and then repeats the request. If that fails, sign in again. A running Chabeau also uses sign-ins from `chabeau mcp oauth add`, without a restart.
- Stdio servers run a local command with optional `args` and `env`.
- Chabeau supports MCP versions up to 2026-07-28 and finds out which one a server speaks when it connects. `/mcp <server-id>` shows the version in use. To require a certain one, set `protocol_version` in `[[mcp_servers]]`, or **MCP version** in the form, or the **protocol version** in `chabeau mcp edit <server-id> -a`.
- `/mcp <server-id>` opens the same window directly. It also says if Chabeau can't check the arguments of a tool because its schema is invalid. Turn a server on or off with `/mcp <server-id> on|off` (or `chabeau set mcp <server-id> on|off`). To also clear session runtime MCP state, use `/mcp <server-id> forget` instead.
- If several servers have a tool with the same name, the model sees each one with the server's ID in front, such as `docs_search`. Models can use up to 100 tools per server. If a server has more, choose them with **Tools** in the form, or **allowed tools** in `chabeau mcp edit <server-id> -a`.
- If a server reports that its tools, resources or prompts changed, Chabeau loads the new list in the background. If a server only says how long its lists are valid, Chabeau loads older ones again when you send a message, without delaying it. A new list of tools means that the provider can't reuse its prompt cache for the next request.
- By default, the model sees the full text of a tool result only during the turn that produced it. After that, longer results are replaced by a short note, and the model can call them up again when needed. Set `tool_payloads = "all"` in `[[mcp_servers]]` to always send a server's results in full, or `tool_payloads = "window"` with `tool_payload_window = <count>` for its most recent ones.
- If a reasoning model calls tools, Chabeau sends its reasoning back with the results so it can pick up where it left off. This works with Anthropic, Google Gemini, OpenRouter, Venice AI, Cerebras and Mistral, and with providers that use the Responses API. Reasoning is kept only until your next message: it is not shown, saved, or sent in later turns.
- Images and other binary files in a tool result are kept as attachments, and the model sees a placeholder with an id. Press Ctrl+O to inspect tool calls and `s` to save the attachments of the one shown.
- Servers can ask your chat model for text while they run a tool ("sampling"). Chabeau asks you first, and tells the model if you decline.
- Servers can also ask you questions while they run a tool ("elicitation"). A form opens, and your answers go only to the server, not to the chat or the log. Move with `Tab` and the arrow keys, choose with `←`/`→` and `Space` (typing finds an option), and send with `Enter` on the last field or with `Ctrl+S`. `Ctrl+D` declines, `Esc` cancels. `/yolo` never answers for you. Don't enter passwords: servers aren't allowed to ask for them in a form.
- Instead of a form, a server can ask you to open a web page, for example to sign in. Chabeau shows the full address, warns about suspicious ones, and opens nothing until you press `O`. `C` copies the link instead.
- While a tool runs, its progress is shown next to the activity indicator, if the server reports it. Tool calls can take as long as they need; press `Esc` to interrupt one. To end calls of a server that take too long, set `tool_timeout` in `[[mcp_servers]]` to a number of seconds, or use `chabeau mcp edit <server-id> -a`. The time starts again whenever the server reports progress.
- If a tool requires approval, Chabeau prompts you; use `/yolo <server-id> on|off` (or `chabeau set mcp <server-id> yolo on|off`) for per-server auto-approve.
- Run a prompt that a server offers with `/<server-id>:<prompt>`. Chabeau shows a form for its arguments, unless you give them right away, such as `/weather:forecast city="New York"`.
- Servers can send instructions that explain to the model how to use them. They are added to the system prompt, below everything else in it. `/mcp <server-id>` shows them. To leave them out, set `instructions = false` for the server in `[[mcp_servers]]`, or use `chabeau mcp edit <server-id> -a`.
- Servers can mark tools as read-only or destructive. The prompt and `/mcp <server-id>` show this. For a read-only tool, `R` allows all tools that this server marks as read-only for the rest of the session, except those you blocked. Chabeau can't check whether the server tells the truth, so nothing is allowed without asking.
- `--disable-mcp` turns MCP off for a session. `--debug-mcp` writes verbose MCP logs to `mcp.log`.

## Built-in Tools

Chabeau includes a lightweight, opt-in toolbox that works alongside MCP. All built-in tools are **off by default**.

Use `/tools` in the TUI to open a checkbox picker. Press `Space` to toggle the highlighted tool, `Enter` to save, and `Esc` to cancel; `Ctrl+O` inspects the tool schema. Choices persist globally in `config.toml`:

```toml
[builtin_tools]
enabled = ["read_file", "fetch_url"]
yolo = false
cross_provider_access = false
allow_interactive_commands = false
```

The picker has separate **Permission scopes** at the top:

- **Allow cross-provider access** — lets `Models` browse other providers and lets `Run prompt` target other providers. When off, both tools are restricted to the current provider and their schemas omit provider/resource arguments.
- **`[DANGEROUS]` Allow interactive commands** — lets `Execute command` expose and use `interactive: true` for terminal handoff (sudo/ssh). Normal tool approval/YOLO rules still apply.

Available tools:

- **Read file** — read a local text file, optionally limited with `head` or `tail` lines.
- **Write text** — create a file, overwrite an existing file (requires `overwrite: true`), append to a file, or replace exact text; replace mode rejects ambiguous matches unless `replace_all` is true. Writes are atomic and preserve permissions when replacing existing files.
- **Execute command** — **DANGEROUS:** runs arbitrary shell commands with your user permissions. Runs in the working directory and returns exit code, stdout, and stderr. Set `interactive: true` for TTY commands such as sudo or ssh when the **Allow interactive commands** permission scope is enabled; Chabeau suspends the TUI, hands over the terminal through a PTY, and applies the normal tool approval/YOLO policy before running it. Starting Chabeau with this tool enabled displays a warning in the transcript; when YOLO mode is also on, the warning explicitly notes that shell commands will run without approval prompts.
- **Fetch URL** — fetch an HTTP or HTTPS URL and return its response as text (HTML is reduced to readable text). Requests identify themselves to the site with Chabeau's name, version, and project URL. To send something else, set `fetch_user_agent` under `[builtin_tools]` in `config.toml`; an empty value sends no `User-Agent`, which some sites (including Wikipedia) refuse. The inspector in `/tools` (`Ctrl+O`) shows what is sent.
- **Web search** — search the web via Brave Search when configured, otherwise through Exa's free anonymous public MCP endpoint (`https://mcp.exa.ai/mcp`). Use the optional `service` argument (`auto`, `exa`, `brave`) to force a backend, and `num_results` to choose result count. Exa requires no API key and is subject to Exa's free rate limits and keyless-access requirements; Brave requires a configured API key. Use Fetch URL to read a page in full.
- **Models** — browse providers or list models with `limit` (default 50, max 200) and `offset` pagination. Without cross-provider access it lists models for the current provider only. With cross-provider access, `resource: "providers"` lists available providers, `resource: "models"` (the default) lists models for `provider` (which defaults to the current provider), and results include default/current markers and next-page hints.
- **Run prompt** — send a stateless one-shot prompt to a model with its provider credentials. Without cross-provider access the current provider is used; with cross-provider access an optional `provider` may target another configured provider. Image models are detected automatically (or with an optional `model_kind` override) and generated images are returned inline in the tool result. See [Editing images](#editing-images) for changing existing images. The nested request has no tools and may consume provider credits.
- **View image** — let the current chat model look at images in the conversation. See [Viewing images](#viewing-images).
- **Read memory**, **Write memory** — read or upsert entries in a global key/value store; omit the key in Read memory to list stored keys.

### Editing images

With **Run prompt** enabled, you can ask your chat model to edit images already in the conversation, for example "make the sky in that last picture red" or "put the cat from the first image into the second". This works for PNG, JPEG, and WebP images from image models, MCP tools, and reloaded sessions. The result is added as a new image; the original stays in the transcript.

- Each image has an id such as `img_3fa9c1d2e4b50617`. Chabeau gives the chat model a list of the 20 most recent images with their ids and descriptions, and the model passes the ones to edit in the tool's `input_images` argument (up to 16; some image models accept fewer).
- Editing works with OpenAI, OpenRouter, and Venice AI. The **Models** tool marks suitable models `[image-edit]`; Venice AI uses separate models for editing, usually with an `-edit` suffix.
- Unless [View image](#viewing-images) is also enabled, the chat model knows only the ids and descriptions of images, so describe what you want changed.
- Source images are uploaded to the provider that performs the edit. With cross-provider access enabled, this can be a different provider than the one that created the image.

### Image options

With **Run prompt** enabled, your chat model can also set image options, for example when you ask for "three wide versions in high quality":

- **OpenAI, OpenRouter and Venice AI:** quality, width and height, number of variants, format, and transparent background
- **OpenRouter and Venice AI:** aspect ratio, resolution, and seed

Venice AI has more options:

- **Content:** negative prompt, style preset, and images in the conversation as style references
- **Generation:** steps, CFG scale, LoRA strength, and Venice's prompt enhancement
- **File:** whether to embed metadata

Models support different options, and on Venice AI fewer of them for edits. On OpenRouter and Venice AI, the **Models** tool lists what each model accepts. Some options cost extra, such as higher resolution or quality, more variants and prompt enhancement. Your chat model is only offered the options of its own provider, or all of them if cross-provider access is on.

Chabeau always asks Venice AI to leave out its watermark, in image mode as well. It also turns off the blurring of adult content. To turn that on, add `venice_safe_mode = true` at the top of `config.toml`, before the first section in brackets.

### Viewing images

With **View image** enabled, your chat model can look at images in the conversation, for example to answer questions about a screenshot from an MCP tool. Together with **Run prompt**, it can check its own edits and try again.

- Images are only sent when the model asks to see them, up to 4 at a time, and only for the current turn. They are sent to your chat provider and use input tokens each time.
- Images larger than 1568 pixels on the longest side, or about 5 MB when encoded, are scaled down first. The original is not changed.
- The chat model must accept image input. If the provider reports that it does not, or that it accepts fewer images, the model gets an error instead. If the provider does not report this, Chabeau sends the image and shows any API error.

### Search services

Built-in services are lightweight, built-in integrations listed with `chabeau service list`; custom services are not supported.

- **Exa Search (`exa`)** requires no configuration and uses Exa's anonymous public search endpoint. It appears in `chabeau service list` as ready.
- **Brave Search (`brave`)** requires an API key. Configure it in the system keyring with `chabeau service add brave` (remove with `chabeau service remove brave`), or set `BRAVE_SEARCH_API_KEY` (or `BRAVE_API_KEY`). Environment variables take precedence over the stored key.

`builtin_web_search` defaults to `service: "auto"`, which uses Brave when an API key is configured and Exa otherwise. The `/tools` detail pane shows which backend auto currently selects under **Current behavior:**.

Global memory is stored as JSON in Chabeau's data directory, at `~/.local/share/chabeau/memory.json` on Linux (or `memory.json` in `CHABEAU_DATA_DIR` when set). Memory values are strings; keys and values are bounded in size. Memories are only accessed through the memory tools, not injected automatically into prompts.

Only enabled tools are advertised to models that support tool calling. If a provider rejects tool calling, Chabeau retries without tools and disables tool calling for that session until you switch models. Built-in tool calls use the same approval prompts, transcript results, Ctrl+O inspection, and save/load behavior as MCP tools. Whenever any tools are active, the model can use `chabeau_instant_recall` to read results of earlier MCP or built-in tool calls again. It returns up to 32,768 characters by default, and the model can change or lift that limit, read a specific range, or search for the passages it needs.

Approval is controlled separately from enablement:

- Enable or disable tools with `/tools`.
- If a built-in tool requires approval, Chabeau prompts you. Use `/yolo tools on|off` to auto-approve all enabled built-in tools for this and future sessions; this setting is independent of per-server MCP `/yolo <server-id>` settings.
- `--disable-tools` turns built-in tools off for a session without changing your saved `/tools` choices. It is independent of `--disable-mcp`.

## Character Cards

Chabeau supports character cards in the v2 format, letting you chat with AI personas that define tone, background, and greeting. Cards can be JSON or PNG files (with embedded metadata).

### Import and Manage Cards
```bash
chabeau import path/to/character.json       # Import JSON card
chabeau import path/to/character.png        # Import PNG with embedded metadata
chabeau import character.json --force       # Overwrite existing card
```

Cards are stored in the Chabeau configuration directory. Use `chabeau -c` to print the directory name and any cards Chabeau discovers.

### Use Characters in Chat
```bash
chabeau -c hypatia                          # Start with character by name
chabeau -c hypatia.json                     # Start with character by filename
```

In the TUI, `/character` opens the character picker (↑↓ to navigate, Ctrl+O to inspect full definitions, Enter to select, Alt+Enter to set as default). You can also run `/character <name>` for quick switches and `/character off` to chat without one.

### Defaults and Directories

Set defaults for provider/model combinations via Alt+Enter (or Ctrl+J) in the picker, or on the CLI:

```bash
chabeau set default-character openai gpt-4 hypatia
chabeau unset default-character openai gpt-4
```

To use a separate configuration directory (including cards), set the `CHABEAU_CONFIG_DIR` environment variable before launching Chabeau.

Example cards live in [examples/hypatia.json](examples/hypatia.json) and [examples/darwin.json](examples/darwin.json).

### Troubleshooting

- "Character not found": ensure the card is in `~/.config/chabeau/cards/` (or its equivalent on macOS or Windows) or provide the full path.
- "Invalid card format": verify the JSON structure matches the v2 spec with required fields (name, description, personality, scenario, first_mes, mes_example).
- "PNG missing metadata": PNG files must contain a `chara` tEXt chunk with base64-encoded JSON.
- Cards not appearing in picker: check file permissions and ensure files have `.json` or `.png` extensions.

### Format Reference

Character cards follow the [v2 specification](https://github.com/malfoyslastname/character-card-spec-v2).

## Personas

Personas allow you to define different user identities for conversations, each with their own name and optional biographical context. Unlike character cards (which define AI personas), personas define who *you* are in the conversation.

### Configure Personas

Run `/persona` and select "[New persona]" to create one, or press F2 to change the selected one. In the form, Ctrl+D deletes it. Changes to the active persona apply from your next message.

You can also add personas to your `config.toml`:

```toml
[[personas]]
id = "developer"
display_name = "Alex"
bio = "You are talking to Alex, a senior software developer with expertise in Rust and distributed systems."

[[personas]]
id = "student"
display_name = "Sam"
bio = "Sam is a computer science student learning about AI and machine learning."

[[personas]]
id = "casual"
display_name = "Jordan"
# bio is optional - persona will just change the display name
```

Assign defaults per provider/model from the CLI or in `config.toml`:

```bash
chabeau set default-persona openai gpt-4o developer
```

```toml
[default_personas.openai]
"gpt-4o" = "developer"
```

### Use Personas in Chat

```bash
chabeau --persona developer                 # Start with a specific persona
```

In the TUI, `/persona` opens the persona picker (↑↓ to navigate, Ctrl+O to read the persona text, Enter to select, Alt+Enter to set as default). You can also run `/persona <id>` for quick switches, or select "[Turn off persona]" (or run `/persona off`) to return to anonymous mode.

When a persona is active:
- Your messages are labeled with the persona's name instead of "You"
- The persona's bio (if provided) is prepended to the system prompt

### Variable Substitutions

Both personas and character cards support `{{user}}` and `{{char}}` variable substitutions:

- `{{user}}` is replaced with the active persona's display name (or "Anon" if no persona is active)
- `{{char}}` is replaced with the character's name (or "Assistant" if no character is active)

### Persona vs Character Integration

Personas and character cards work together seamlessly:
- **Character cards** define the AI's personality, background, and behavior
- **Personas** define your identity and context in the conversation
- Both support `{{user}}` and `{{char}}` variable substitutions
- The persona's bio is added to the system prompt before the character's instructions

## Presets

Presets let you inject reusable system instructions into the first and last system messages that Chabeau sends to the model. They are ideal for lightweight tone or formatting tweaks that you want to toggle quickly.

Chabeau ships with three built-in presets (`short`, `roleplay`, and `casual`) so you can experiment without editing your config. If you change one, your version is used instead, and Ctrl+D in the form restores the original. Set `builtin_presets = false` in `config.toml` to hide them from `/preset`, `/preset <id>`, and the `--preset` flag. If you define a preset with the same ID, your version overrides the built-in automatically.

### Configure Presets

Run `/preset` and select "[New preset]" to create one, or press F2 to change the selected one. In the form, Ctrl+D deletes it.

You can also add presets to your `config.toml`:

```toml
[[presets]]
id = "focus"
pre = """
You are collaborating with {{user}}. Keep responses focused and direct.
"""
post = """
Before finishing, list any follow-up actions.
"""

[[presets]]
id = "roleplay"
pre = """
- Engage in roleplay with the user.
- Two paragraphs per turn max.
- Don't be shy to perform actions. Format these in italics, like this: *{{char}} frowns at {{user}}.*
- Be creative! Feel free to take the roleplay into new directions.
"""
```

- `pre` text is wrapped in blank lines and prepended to the very first system message.
- `post` text is wrapped in blank lines and appended to the final system message. If no system message exists at either position, Chabeau creates one automatically.
- Presets support the same `{{user}}` and `{{char}}` substitutions as personas and character cards.

Assign defaults per provider/model from the CLI or in `config.toml`:

```bash
chabeau set default-preset openai gpt-4o focus
```

```toml
[default_presets.openai]
"gpt-4o" = "focus"
```

### Use Presets in Chat

Launch with an ID like `--preset focus`, or pick interactively with `/preset`. Use Ctrl+O in the picker to review the preset instructions. The picker includes a "Turn off preset" option to clear the active preset.

The status bar shows the current preset when one is active so you can confirm the context you're using at a glance.

## Appearance and Rendering

### Themes

Chabeau ships with built-in themes and supports custom ones. Use `/theme` in the TUI to preview and Alt+Enter (or Ctrl+J) to persist the choice. On the CLI, run:

```bash
chabeau set theme dark   # Set a theme
chabeau themes           # List themes (built-in and custom)
chabeau unset theme      # Revert to default detection
```

When no explicit theme is set, Chabeau tries to infer a sensible default from your OS preference (e.g., macOS, Windows, GNOME). If no hint is available, it defaults to the dark theme.

The built-in themes are:

- **Dark:** Dark, Dracula, Solarized Dark, Amber (warm colors for the evening), Phosphor (green, like an old terminal) and High Contrast Dark
- **Light:** Light, Paper, Solarized Light and High Contrast Light

Custom themes belong in `config.toml` under `[[custom_themes]]`. See [src/builtins/themes.toml](src/builtins/themes.toml) for color references and [examples/config.toml.sample](examples/config.toml.sample) for structure.

Themes can also set a `cursor_color` to change the terminal cursor via OSC 12 when the theme is applied.

Input uses a steady bar cursor inside the chat box so the insertion point stays easy to see while typing.

App messages—Chabeau’s own informational banners, warnings, and errors—use dedicated theme knobs so they’re easy to distinguish from assistant replies. Customize them with the `app_info_*`, `app_warning_*`, and `app_error_*` keys in your theme to control the prefix text, prefix styling, and message styling independently.

Dialogs, such as the model list, the command palette and forms, have their own look. Without the following keys, it is derived from the theme's other colors:

| Key | Meaning |
| --- | --- |
| `accent` | Titles, section names and keys in dialogs |
| `dialog_background` | Background of dialogs |
| `dialog_border` | Border color |
| `dialog_border_end` | Second border color, for a gradient toward the bottom right |
| `dialog_border_style` | `rounded` (default), `plain`, `thick`, `double` or `none` |
| `dialog_selection` | Style of the selected row, such as `"bg:#264f78"` |
| `dialog_backdrop` | How much the chat behind a dialog fades, from 0 to 100 percent |

The chat keeps its colors while you choose a theme with `/theme`. Gradients and fading need at least 256 colors; with 16 colors, the border has one color and the chat is dimmed instead.

The `md_*` keys, such as `md_h1`, `md_link` and `md_codeblock_bg`, set the colors of Markdown.

### Markdown and Syntax Highlighting

Toggle these features at runtime:

- `/markdown on|off|toggle`
- `/syntax on|off|toggle`

 Chabeau persists these preferences to the config file automatically. Syntax colors adapt to the active theme and use the theme’s code block background for consistent contrast.

When markdown is enabled, image ALT text is rendered as an OSC hyperlink pointing to the underlying image URL so you can open assets directly from the transcript. Base64 Markdown data URI images (`data:image/png`, `data:image/jpeg`, or `data:image/webp`) are rendered inline on Kitty-compatible and Sixel-capable terminals; on other terminals, or for unsupported/malformed formats, Chabeau shows a descriptive caption instead.

Model responses and MCP tool results that include images are shown inline under the same rules. Inline previews support PNG, JPEG, and WebP images up to 16 MiB and 16384 pixels per side, with very tall images capped to a placeholder height; unsupported formats (such as GIF or SVG), excessive payloads, and terminals without inline graphics fall back to descriptive text. Multiple images can be shown in one transcript, and partially scrolled images are clipped to the visible transcript area so they stay aligned while scrolling. Previews are decoded and prepared off the UI thread, so the transcript appears immediately and images fill in progressively without blocking typing or navigation. Images returned by tools are shown inline without being resent as base64 text in later model requests. Chabeau picks Kitty graphics over Sixel when both are advertised, and `CHABEAU_IMAGE_PROTOCOL=kitty|sixel|off` can force or disable inline graphics. Use `chabeau say` for scripted output without terminal graphics.

When an image model is active, the input title changes to “Image description” and the main title marks the model with `Image`. The description is sent to the image endpoint along with any images you attached to it, for models that edit images; sizing, quality, variants, and other image options are only available to [chat models](#image-options). Ctrl+R retries the last image description with the current image model, replacing the previous image response. MCP tools, `/refine`, and character/persona/preset injection remain inactive in image mode. Generated images are stored in the transcript as normal image messages, so they scroll, save/load in sessions, and dump as `[Image]`. While a reply is selected (Ctrl+X, then `r`), pressing `s` saves the selected assistant turn's image(s), including images attached to tool results in that turn, to `chabeau-image-YYYY-MM-DD-HHMMSS.png` (using numbered suffixes for multiple images), with the normal filename/overwrite prompt on conflict. Saved sessions keep image bytes as files under the session's `images/` directory rather than embedding base64 in `session.json`.

### Color Support

Chabeau detects terminal color depth and adapts themes accordingly:

- Truecolor: if `COLORTERM` contains `truecolor` or `24bit`, Chabeau uses 24-bit RGB.
- 256 colors: if `TERM` contains `256color`, RGB colors are quantized to the xterm-256 palette.
- ANSI 16: otherwise, colors map to the nearest 16 ANSI colors.

Force a mode when needed with `CHABEAU_COLOR=truecolor|256|16`.

## Keyboard and Workflow Tips

### Attaching Files

`/attach <file>` adds a file to the message you are writing. Tab completes the file
name, and you can name several files at once; put names with spaces in quotes then.
To add more later, type another `/attach` right after what is already attached.
You can also start Chabeau with a file ready for your first message:
`chabeau --attach report.pdf`. This also works with `chabeau resume`.

- **Images** (PNG, JPEG, WebP, and GIF without animation) are sent for the model to view. Large ones are scaled down to 1568 pixels on the longer side. If the provider reports that the model doesn't accept images, or accepts fewer, Chabeau warns you and leaves out the excess.
- **Text files** of up to 256 KB are added to the text of your message, so they work with every model.
- **PDFs, audio** (MP3, WAV) **and video** (MP4, MOV, WebM, MPEG) of up to 32 MB are sent in their original format to models that accept them. Anthropic models accept PDFs, but not audio or video. On OpenRouter and Venice AI, Chabeau knows what each model accepts, warns you above the input before you send a file that the model can't take, and leaves it out if you send the message anyway. `chabeau say` stops with an error instead. Elsewhere, the provider may respond with an error.

Chabeau never extracts text from a file as a substitute. That is why Office documents
can't be attached; export them as PDFs instead. It is also why PDFs are left out on
Venice AI, which only gives models the text.

To attach an image from the clipboard, such as a screenshot, or files copied in a file
manager or image viewer, press Ctrl+V. If your terminal uses that key itself, try
Alt+V. Both paste text too. On Linux this needs `wl-clipboard` or `xclip`. Over SSH,
Chabeau can only read the clipboard of the remote machine.

Each file appears in the input as a placeholder, such as `[Image #1]` or
`[File #1: notes.txt]`. You can type around it, move it with cut and paste, or delete
it like a single character, but not edit it. Delete the placeholder to remove the
file.

Attachments stay part of the conversation: they are sent again with each message,
which can be slow and costly for large files. They are saved with the session, and
come back when you edit the message. With an image model, attached images are the ones
to edit.

### Interface Controls

See [the built-in help](src/builtins/help.md) for a full list of keyboard controls. A few highlights:

- Alt+Enter (or Ctrl+J) to start a new line; Enter sends. Arrow keys always act on the focused area.
- Ctrl+P opens the command palette, which lists all commands and settings, such as turning Markdown on or off. Type to search, and press Enter to run the selected one. Its shortcut or slash command is shown next to it. A dimmed command can't be used right now, and the reason is shown instead. Commands that need more text, such as `/attach`, are placed in the input for you to complete; your unsent text returns afterwards.
- In forms, Enter goes on to the next field, and Alt+Enter (or Ctrl+J) starts a new line in a text. ↑/↓ move within a longer text before they leave the field. Ctrl+T opens the text in your external editor. Esc asks before it discards changes.
- Compose mode (F4) flips the newline/send defaults of the input; focus behavior stays the same.
- Home/End and Ctrl+A/Ctrl+E jump to the start or end of the visible line in the focused pane, even when text is soft-wrapped.
- Unsent text is kept while you edit an earlier message or enter a filename. It returns when you finish or cancel; if you rewind the conversation to a message, it returns after you send the edited version.
- The input supports common editor keys: Ctrl+Left/Right moves by word, Ctrl+Z/Ctrl+Y undoes and redoes by word, and Shift with a movement key selects text.
- Ctrl+X, then a letter, runs a command: `c`, `x`, `v` and `a` copy, cut, paste and select all in the input or the text field of a form; `l`, `t` and `k` copy the last reply, the transcript (in the format of `/dump`) and the thinking; `p`, `r` and `m` select your messages, replies, or either. You can keep Ctrl pressed. If you wait a moment, the keys are shown above the input.
- If the system clipboard isn't available, copying and pasting still works within Chabeau's input and forms.
- PgUp/PgDn scroll the focused area — the transcript, the thinking panel, or the multi-line input — by a page at a time.
- Ctrl+N repeats your most recent `/refine` prompt on the latest assistant reply.
- Alt+Up selects the latest message, yours or a reply. Alt+Up and Alt+Down then step through them. If your terminal keeps these keys for itself, use Ctrl+X `m`.
- While a message is selected, `p`, `r` and `m` go on to your previous message, the previous reply, or either. Press `c` to copy it with its Markdown formatting, or `s` to save its images. `/copy` also copies the latest reply.
- Tab switches focus between the transcript, the thinking panel (if it is open and has text), and the input, unless the current input starts with `/`. When it does, Tab autocompletes slash commands. The active region shows a `›`; the inactive one shows a `·`.
- Ctrl+O opens the inspect view for picker items—providers include their ID, base URL, and auth mode; themes show their ID and every color override; character cards expand to the full v2 definition.
- Ctrl+D on an empty input prints the transcript and exits, after asking whether to save an unsaved conversation; press it again to save. Ctrl+C exits without saving; if the conversation is unsaved, press it twice.

### Mousewheel

Chabeau avoids capturing the mouse so selection operations (copy/paste) work as expected. Text selected with the mouse has a line break at the end of each row on the screen; to copy a reply without them, use `/copy`, or Ctrl+B for code. Some terminals treat mousewheel events as cursor key input, so scrolling moves the conversation. Others reveal terminal history; in that case, use the cursor keys or PgUp/PgDn instead.

### External Editor

Set the `EDITOR` environment variable to compose longer responses in your favorite editor:

```bash
export EDITOR=nano          # or vim, code, etc.
export EDITOR="code --wait" # VS Code with wait
```

Once set, press Ctrl+T in the TUI to launch the external editor. Chabeau parses `EDITOR` as a command plus arguments—quoted paths and arguments are supported—and runs it without invoking a shell. Chabeau suspends its input reader and terminal UI while the editor is open, then restores, refreshes, and redraws the interface when the editor exits. If the editor cannot start or exits with an error, the interface is still restored and the error appears in the status line.

In a form, Ctrl+T opens the text of the current field instead, and puts it back when you save and quit.

## Architecture Overview

See [ARCHITECTURE.md](ARCHITECTURE.md) for a walkthrough of the design, a guide to [making common changes](ARCHITECTURE.md#making-common-changes), and an annotated [source file tree](ARCHITECTURE.md#source-file-tree).

## Development

### Running Tests
```bash
cargo test                    # All tests
cargo test scroll::           # Scroll functionality tests
cargo test --release          # Faster execution
```

### Trying Changes in the App

`scripts/tui` runs Chabeau in an invisible terminal against
[chabeau-server](https://github.com/permacommons/chabeau-server), with temporary
settings and without access to other computers. It is meant for coding agents, but works
by hand too:

```bash
scripts/tui start --api anthropic --model claude-opus-5-6
scripts/tui send "think I like trees"
scripts/tui wait       # until the screen stops changing, or for a given text
scripts/tui requests   # what Chabeau sent
scripts/tui clipboard  # what Chabeau copied
scripts/tui attach     # use it yourself; leave with Ctrl+B, D
scripts/tui stop
```

It expects chabeau-server in `../chabeau-server`; set `CHABEAU_SERVER_DIR` if it is
elsewhere. It only runs on Linux, and needs tmux, Node.js, `dbus-run-session`, `gdbus` and
`gnome-keyring-daemon`. See `scripts/tui --help` for all commands.

Two official test tools for MCP are downloaded into `target/mcp` when they are first used:

- `scripts/tui start --mcp stdio` (or `http`) connects Chabeau to a test server that has all
  features of the protocol.
- `scripts/mcp-conformance` checks Chabeau against the MCP specification. It fails if a test
  fails that isn't listed in `scripts/mcp/known-gaps-*.yml`.

### Local Quality Checks
```bash
cargo check
cargo fmt
cargo test
cargo clippy --all-targets --all-features
```

### CI and Release Workflows
- `.github/workflows/ci.yml` runs build, test, and reproducibility checks on pushes and pull requests, plus:
  - `lint`: `cargo fmt --check`, `cargo clippy --all-targets -D warnings`, and a compile check of the Criterion benches, using the Rust version pinned in `LINT_RUST_TOOLCHAIN` so new lints in later releases cannot break unrelated PRs.
  - `msrv`: builds with the `rust-version` declared in `Cargo.toml`.
  - `windows-check`: cross-compiles a `cargo check` for `x86_64-pc-windows-gnu` with warnings denied, so Windows-only code and dependencies are verified on every PR.
  - `audit`: `cargo audit`, failing on RustSec vulnerabilities in dependencies.
- `.github/workflows/clippy-latest.yml` runs the same fmt and clippy checks weekly on the latest stable Rust. When they fail, it opens (or comments on) a tracking issue listing the new lints; fix them and bump `LINT_RUST_TOOLCHAIN` in the same PR. The issue closes automatically on the next passing run.
- `.github/dependabot.yml` opens weekly grouped pull requests for Cargo dependencies (minor and patch updates together, major updates individually) and GitHub Actions.
- `.github/workflows/publish.yml` selects the newest semver tag reachable from `main`, then publishes the matching crates.io release and GitHub Release binaries with SHA-256 checksums, a keyless Sigstore-signed checksum manifest, and a GitHub Release description extracted from the matching `CHANGELOG.md` version section.
- `.github/workflows/nightly.yml` builds Linux/macOS/Windows release binaries on a schedule and updates the moving `Nightly` pre-release with checksummed artifacts and a keyless Sigstore-signed checksum manifest.

### Performance

Performance is measured with optional Criterion benches (release mode):

- The `render_cache` bench covers the cached prewrapped rendering path and prewrapping on its own.
- Run: `cargo bench --features bench`
- Reports live in `target/criterion/` (HTML under `report/index.html`).
- To add new benches, create files under `benches/` (e.g., `benches/my_bench.rs`) and use Criterion’s `criterion_group!/criterion_main!`.
- Benches import internal modules via `src/lib.rs` (e.g., `use chabeau::...`).

## License

CC0 1.0 Universal (Public Domain)

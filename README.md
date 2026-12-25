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

- Full-screen terminal UI with real-time streaming responses
- Markdown rendering in the chat area (headings, lists, quotes, tables, callouts, horizontal rules, superscript/subscript, inline/fenced code) with clickable OSC 8 hyperlinks
- Inline image display on Kitty-compatible terminals (Kitty, Ghostty, WezTerm, Konsole) and Sixel-capable terminals for PNG, JPEG, and WebP images returned by models, MCP tool results/resources, and Markdown data URIs, with descriptive text fallbacks elsewhere
- OpenAI, OpenRouter, and Venice AI image models in the model picker: selecting an image model switches Chabeau into image mode, where your input describes an image to generate (description only for now)
- Image editing in chat: with the **Run prompt** built-in tool enabled, ask your chat model to change or combine images already in the conversation
- Image viewing in chat: with the **View image** built-in tool enabled, chat models that accept images can look at generated images and images from MCP tools
- Modal pickers and inspectors temporarily suspend hyperlink rendering to keep the screen clean
- Built-in support for many common providers (OpenAI, OpenRouter, Poe, Anthropic, Venice AI, Groq, Mistral, Cerebras)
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
- Saved chat sessions with `/save`, `/load`, `/sessions`, and startup restore
- Syntax highlighting for fenced code blocks (Python, Bash, JavaScript, and more)
- Inline block selection (Ctrl+B) to copy or save fenced code blocks
- User message selection (Ctrl+P) to revisit and copy prior prompts
- Assistant message editing (Ctrl+X) to revise or truncate assistant responses without resending; selected messages containing images can be saved with `s` (single files or numbered multi-image exports)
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
chabeau --session <session-id>       # Restore a saved chat session
```

Discover available options:

```bash
chabeau -p                           # List providers and auth status
chabeau -m                           # List available models
chabeau -p openrouter -m             # List models for specific provider
```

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

MCP and built-in tools are disabled in `chabeau say` mode.

When you omit the prompt argument, `chabeau say` will read from piped or redirected stdin (trimming trailing whitespace) before showing the usage message, so `cat prompt.txt | chabeau say` works as expected.

When stdout is redirected to a file or piped into another program, Chabeau automatically falls back to a plain-text streaming mode. This mode skips OSC8 hyperlinks and cursor control so captured output stays free of escape codes.

If you have multiple providers configured but no default set, Chabeau will prompt you to specify a provider with the `-p` flag. The `-p` and other global flags can be placed before or after the prompt.

Environment variable values can make their way into shell histories or other places they shouldn't, so using the keyring is generally advisable.

## Session Management

Use `/save [name]` to persist the current conversation. Use `/load` or
`/sessions` to browse saved sessions in a picker, or `/load <session-id>` to
restore one directly. In the picker, press Del and confirm with `y` to
permanently delete the selected session; any other key cancels.

Saved sessions are directories under Chabeau's data directory, such as
`~/.local/share/chabeau/sessions/<session-id>/` on Linux. Each contains
`session.json` and an `images/` directory for image attachments, keeping image
bytes out of the session JSON. Sessions include transcript and session context,
but not API keys. Start from a saved session with
`chabeau --session <session-id>`. Older flat `<session-id>.json` sessions remain
readable and move to the directory layout when saved again.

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
`api_protocol` for its request and response format. OpenAI, OpenRouter, Poe,
Venice, Groq, Mistral, and Cerebras use `openai-chat-completions` by default.
Anthropic uses its native `anthropic-messages` protocol.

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

Use `chabeau provider add -a` or `chabeau provider edit <id>` to choose both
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

Existing configs can still use `mode` and `adapter`. Chabeau writes the new
names when it saves the config.

Copy [examples/config.toml.sample](examples/config.toml.sample) to your config directory for a starting point.

Both the CLI and TUI run mutations through the same configuration orchestrator. Chabeau caches the parsed file based on its last-modified timestamp, skipping redundant reloads when nothing has changed, and persists updates atomically so a failed write never clobbers your existing `config.toml`.

## MCP Servers

Chabeau lets you connect MCP servers (HTTP or stdio) and use their tools/resources from the TUI.

- Manage servers from the CLI: `chabeau mcp list`, `chabeau mcp add`, `chabeau mcp add -a`, `chabeau mcp edit <server-id>`, `chabeau mcp edit <server-id> -a`, and `chabeau mcp remove <server-id>`.
- `chabeau mcp add` and `chabeau mcp edit` run in basic mode by default and prompt only for required settings; use `-a`/`--advanced` to configure optional fields.
- HTTP servers can use bearer tokens with `chabeau mcp token list [server-id]`, `chabeau mcp token add <server-id>`, and `chabeau mcp token remove <server-id>`.
- Advanced MCP HTTP configs support custom request headers via `headers = { KEY = "VALUE" }` in `[[mcp_servers]]`.
- Streamable HTTP transport reuses pooled HTTP connections across MCP initialize/list/tool calls for lower request overhead.
- `chabeau mcp add` probes OAuth discovery for HTTP/HTTPS servers and starts browser auth when available. You can also run `chabeau mcp oauth list [server-id]`, `chabeau mcp oauth add <server-id>`, and `chabeau mcp oauth remove <server-id>` directly. Use `chabeau mcp oauth add <server-id> -a` to provide an OAuth client id manually.
- For OAuth-backed MCP HTTP servers, Chabeau automatically refreshes expiring access tokens when a refresh token is available; if refresh fails, re-run `chabeau mcp oauth add <server-id>`.
- Stdio servers run a local command with optional `args` and `env`.
- In the TUI, `/mcp` lists servers and `/mcp <server-id>` shows server info, including whether cached MCP tool schemas have client-side validation available. Toggle with `/mcp <server-id> on|off` (or `chabeau set mcp <server-id> on|off`). To also clear session runtime MCP state, use `/mcp <server-id> forget` instead.
- If a tool requires approval, Chabeau prompts you; use `/yolo <server-id> on|off` (or `chabeau set mcp <server-id> yolo on|off`) for per-server auto-approve.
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
- **Fetch URL** — fetch an HTTP or HTTPS URL and return its response as text (HTML is reduced to readable text).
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

Global memory is stored as JSON next to the saved-session directory, at `~/.local/share/chabeau/memory.json` on Linux (honoring `CHABEAU_DATA_DIR`). Memory values are strings; keys and values are bounded in size. Memories are only accessed through the memory tools, not injected automatically into prompts.

Only enabled tools are advertised to models that support tool calling. If a provider rejects tool calling, Chabeau retries without tools and disables tool calling for that session until you switch models. Built-in tool calls use the same approval prompts, transcript results, Ctrl+O inspection, and save/load behavior as MCP tools. Whenever any tools are active, `chabeau_instant_recall` is available to recall full prior MCP or built-in tool payloads by call ID.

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

In the TUI, `/character` opens the character picker (↑↓ to navigate, Ctrl+O to inspect full definitions, Enter to select, Alt+Enter to set as default). You can also run `/character <name>` for quick switches.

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

Add personas to your `config.toml`:

```toml
[[personas]]
id = "developer"
name = "Alex"
bio = "You are talking to Alex, a senior software developer with expertise in Rust and distributed systems."

[[personas]]
id = "student"
name = "Sam"
bio = "Sam is a computer science student learning about AI and machine learning."

[[personas]]
id = "casual"
name = "Jordan"
# bio is optional - persona will just change the display name
```

Assign defaults per provider/model from the CLI or in `config.toml`:

```bash
chabeau set default-persona openai gpt-4o developer
```

```toml
[default-personas.openai]
"gpt-4o" = "developer"
```

### Use Personas in Chat

```bash
chabeau --persona developer                 # Start with a specific persona
```

In the TUI, `/persona` opens the persona picker (↑↓ to navigate, Ctrl+O to read the persona text, Enter to select, Alt+Enter to set as default). You can also run `/persona <id>` for quick switches, or select "[Turn off persona]" to return to anonymous mode.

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

Chabeau ships with three built-in presets (`short`, `roleplay`, and `casual`) so you can experiment without editing your config. Set `builtin_presets = false` in `config.toml` to hide them from `/preset`, `/preset <id>`, and the `--preset` flag. If you define a preset with the same ID, your version overrides the built-in automatically.

### Configure Presets

Add presets to your `config.toml`:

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
[default-presets.openai]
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

Custom themes belong in `config.toml` under `[[custom_themes]]`. See [src/builtins/themes.toml](src/builtins/themes.toml) for color references and [examples/config.toml.sample](examples/config.toml.sample) for structure.

Themes can also set a `cursor_color` to change the terminal cursor via OSC 12 when the theme is applied.

Input uses a steady bar cursor inside the chat box so the insertion point stays easy to see while typing.

App messages—Chabeau’s own informational banners, warnings, and errors—use dedicated theme knobs so they’re easy to distinguish from assistant replies. Customize them with the `app_info_*`, `app_warning_*`, and `app_error_*` keys in your theme to control the prefix text, prefix styling, and message styling independently.

### Markdown and Syntax Highlighting

Toggle these features at runtime:

- `/markdown on|off|toggle`
- `/syntax on|off|toggle`

 Chabeau persists these preferences to the config file automatically. Syntax colors adapt to the active theme and use the theme’s code block background for consistent contrast.

When markdown is enabled, image ALT text is rendered as an OSC hyperlink pointing to the underlying image URL so you can open assets directly from the transcript. Base64 Markdown data URI images (`data:image/png`, `data:image/jpeg`, or `data:image/webp`) are rendered inline on Kitty-compatible and Sixel-capable terminals; on other terminals, or for unsupported/malformed formats, Chabeau shows a descriptive caption instead.

Model responses and MCP tool results that include images are shown inline under the same rules. Inline previews support PNG, JPEG, and WebP images up to 16 MiB and 16384 pixels per side, with very tall images capped to a placeholder height; unsupported formats (such as GIF or SVG), excessive payloads, and terminals without inline graphics fall back to descriptive text. Multiple images can be shown in one transcript, and partially scrolled images are clipped to the visible transcript area so they stay aligned while scrolling. Previews are decoded and prepared off the UI thread, so the transcript appears immediately and images fill in progressively without blocking typing or navigation. Images returned by tools are shown inline without being resent as base64 text in later model requests. Chabeau picks Kitty graphics over Sixel when both are advertised, and `CHABEAU_IMAGE_PROTOCOL=kitty|sixel|off` can force or disable inline graphics. Use `chabeau say` for scripted output without terminal graphics.

When an image model is active, the input title changes to “Describe an image to generate” and the main title marks the model with `Image`. Only the description is sent to the image endpoint for now; sizing, quality, variants, and other image options are not exposed yet. Ctrl+R retries the last image description with the current image model, replacing the previous image response. MCP tools, `/refine`, and character/persona/preset injection remain inactive in image mode. Generated images are stored in the transcript as normal image messages, so they scroll, save/load in sessions, and dump as `[Image]`. In Ctrl+X assistant-selection mode, pressing `s` saves the selected assistant turn's image(s), including images attached to tool results in that turn, to `chabeau-image-YYYY-MM-DD-HHMMSS.png` (using numbered suffixes for multiple images), with the normal filename/overwrite prompt on conflict. Saved sessions keep image bytes as files under the session's `images/` directory rather than embedding base64 in `session.json`.

### Color Support

Chabeau detects terminal color depth and adapts themes accordingly:

- Truecolor: if `COLORTERM` contains `truecolor` or `24bit`, Chabeau uses 24-bit RGB.
- 256 colors: if `TERM` contains `256color`, RGB colors are quantized to the xterm-256 palette.
- ANSI 16: otherwise, colors map to the nearest 16 ANSI colors.

Force a mode when needed with `CHABEAU_COLOR=truecolor|256|16`.

## Keyboard and Workflow Tips

### Interface Controls

See [the built-in help](src/builtins/help.md) for a full list of keyboard controls. A few highlights:

- Alt+Enter (or Ctrl+J) to start a new line; Enter sends. Arrow keys always act on the focused area.
- Compose mode (F4) flips the newline/send defaults; focus behavior stays the same.
- Home/End and Ctrl+A/Ctrl+E jump to the start or end of the visible line in the focused pane, even when text is soft-wrapped.
- Unsent text is kept while you edit an earlier message or answer a filename or MCP prompt. It returns when you finish or cancel; if you rewind the conversation to a message, it returns after you send the edited version.
- The input supports common editor keys: Ctrl+Left/Right moves by word, Ctrl+Z/Ctrl+Y undoes and redoes by word, and Shift with a movement key selects text.
- Ctrl+G starts an input command: press `c` to copy the selection, `x` to cut it, `v` to paste the last copied or cut text, or `a` to select everything. Copied and cut text also goes to the system clipboard when a clipboard tool is available.
- PgUp/PgDn scroll the focused area — the transcript or the multi-line input — by a page at a time.
- Ctrl+N repeats your most recent `/refine` prompt on the latest assistant reply.
- Ctrl+X selects assistant messages; when the selected message has images, press `s` to save them.
- Tab switches focus between the transcript and input unless the current input starts with `/`. When it does, Tab autocompletes slash commands. The active region shows a `›`; the inactive one shows a `·`.
- Ctrl+O opens the inspect view for picker items—providers include their ID, base URL, and auth mode; themes show their ID and every color override; character cards expand to the full v2 definition.
- Ctrl+D on an empty input prints the transcript and exits; Ctrl+C exits immediately.

### Mousewheel

Chabeau avoids capturing the mouse so selection operations (copy/paste) work as expected. Some terminals treat mousewheel events as cursor key input, so scrolling moves the conversation. Others reveal terminal history; in that case, use the cursor keys or PgUp/PgDn instead.

### External Editor

Set the `EDITOR` environment variable to compose longer responses in your favorite editor:

```bash
export EDITOR=nano          # or vim, code, etc.
export EDITOR="code --wait" # VS Code with wait
```

Once set, press Ctrl+T in the TUI to launch the external editor. Chabeau parses `EDITOR` as a command plus arguments—quoted paths and arguments are supported—and runs it without invoking a shell. Chabeau suspends its input reader and terminal UI while the editor is open, then restores, refreshes, and redraws the interface when the editor exits. If the editor cannot start or exits with an error, the interface is still restored and the error appears in the status line.

## Architecture Overview

See [ARCHITECTURE.md](ARCHITECTURE.md) for a high-level walkthrough aligned with the current repository state.

Chabeau uses a modular design with focused components:

- `main.rs` – Entry point
- `api/` – API data structures and model-related helpers
  - `mod.rs` – API data structures
  - `neutral.rs` – provider-neutral requests, content parts, usage, errors, and events
  - `adapters.rs` – OpenAI-compatible and native Anthropic wire adapters
  - `models.rs` – Model fetching and sorting functionality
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
- `cli/` – Command-line interface parsing and handling
  - `character_list.rs` – Character card listing functionality
  - `mod.rs` – CLI argument parsing and command dispatching
  - `model_list.rs` – Model listing functionality
  - `provider_list.rs` – Provider listing functionality
  - `say.rs` – TUI-less `say` command for streaming single-turn chat output
  - `service.rs` – `chabeau service` list/add/remove commands for built-in services
  - `settings/` – Trait-based `set`/`unset` handler registry
  - `theme_list.rs` – Theme listing functionality
- `commands/` – Chat command processing and registry-driven dispatch
  - `handlers/` – Domain-specific command handlers (`core`, `config`, `io`, `mcp`, `session`)
  - `mcp_prompt_parser.rs` – `/server-id:prompt-id` parser and helpers
  - `mod.rs` – Command dispatcher and command result plumbing
  - `refine.rs` – Message refinement logic
  - `registry.rs` – Static command metadata registry
- `core/` – Core application components
  - `app/` – Application state and controllers
    - `actions/` – Internal action definitions grouped by domain plus dispatcher routing
      - `input/` – Input subdomains for compose, command, inspect, and status actions
      - `file_prompt.rs` – File prompt handlers for conversation dump and code block save-to-file flows
      - `mcp_gate.rs` – MCP initialization gating and deferred-send handling
      - `mcp_prompt.rs` – MCP prompt handler for collecting and validating sequential prompt arguments
      - `picker.rs` – Picker action handlers (navigation, selection, escape)
      - `sampling.rs` – MCP sampling request queueing and permission flow
      - `stream_errors.rs` – Stream error handling and MCP unsupported fallback flow
      - `stream_lifecycle.rs` – Stream creation, chunk/app-message appends, and finalization
      - `streaming.rs` – Streaming action dispatcher
      - `tool_calls.rs` – Tool permission and tool-result completion handling
      - `tool_validation.rs` – MCP tool argument validation and model-facing error reports
    - `app.rs` – Main `App` struct and event loop integration
    - `conversation.rs` – Conversation controller for chat flow, retries, and streaming helpers
    - `inspect.rs` – Inspect panel state (title, content, scroll, mode, decode flag)
    - `mod.rs` – App struct and module exports
    - `picker/` – Generic picker that powers all TUI selection dialogs
    - `pickers.rs` – Picker constructors and helpers for each picker type
    - `session.rs` – Session bootstrap and provider/model state
    - `settings.rs` – Theme and provider controllers
    - `streaming.rs` – Stream request construction, tool-flow orchestration, and MCP integration helpers
    - `ui_helpers.rs` – UI state transition helpers
    - `input_edit.rs` – Editing commands for the text input
    - `ui_state.rs` – UI state management and text input helpers
  - `builtin_mcp.rs` – Built-in MCP prompt/tool context injection helpers
  - `builtin_oauth.rs` – Built-in OAuth callback assets and helpers
  - `builtin_presets.rs` – Built-in preset loader
  - `builtin_providers.rs` – Built-in provider configuration (loads from `builtins/models.toml`)
  - `builtin_tools/` – In-process built-in toolbox specifications, operations, and global key/value memory
    - `mod.rs` – Tool specs, dynamic permission-scoped schemas, validation, dispatch, and preamble helper
    - `operations.rs` – File, shell, URL, search, model/provider, and nested-prompt tool implementations
    - `memory.rs` – Atomic global key/value memory store
  - `chat_stream.rs` – Shared streaming service that feeds responses to the app, UI, and loggers
  - `image.rs` – Image attachment model, PNG/JPEG/WebP inspection, RGBA decoding/PNG encoding, scaling, data-URI parsing, and MCP image extraction helpers
  - `image_generation.rs` – Image generation and editing protocols, request parameters, and OpenAI/OpenRouter/Venice transport/response decoding
  - `config/` – Configuration data, defaults, caching, and persistence
    - `data.rs` – Configuration data types and pure helpers
    - `defaults.rs` – Default selection helpers and `Config` implementations
    - `io.rs` – Config path resolution and persistence routines
    - `mod.rs` – Public exports for configuration helpers
    - `orchestrator.rs` – Cached config loader, mutation orchestrator, and test isolation
    - `tests.rs` – Configuration module tests
  - `keyring.rs` – Secure storage for API keys
  - `mcp_auth.rs` – Keyring-backed MCP token storage
  - `mcp_sampling.rs` – MCP sampling request conversion and summarization helpers
  - `message.rs` – Message data structures
  - `oauth.rs` – Shared MCP OAuth discovery, browser flow, callback handling, and token refresh helpers
  - `persona.rs` – Persona management and variable substitution
  - `preset.rs` – System instruction preset management
  - `providers.rs` – Provider selection and shared provider utilities
  - `services.rs` – Built-in external services (Brave/Exa), env/keyring key resolution, and service key store
  - `session_store.rs` – Saved chat session bundle persistence (`session.json` + image files)
  - `shared_selection.rs` – Shared current-selection helpers
  - `text_wrapping.rs` – Text wrapping utilities
- `mcp/` – Model Context Protocol client integration
  - `client/` – MCP client orchestration, transport plumbing, protocol parsing, and operations
    - `mod.rs` – Public MCP client manager API, state, and shared context types
    - `operations.rs` – MCP `execute_*` entry points and shared request flow helpers
    - `protocol.rs` – MCP response parsing and protocol-version helpers
    - `transport_http.rs` – Streamable HTTP session lifecycle, request exchange interface, and event listener helpers
    - `transport_stdio.rs` – Stdio transport client lifecycle, request dispatch, and server I/O readers
  - `events.rs` – MCP server request envelopes
  - `transport/` – MCP transport implementations and shared interfaces
    - `mod.rs` – Shared transport enums and list-fetch helpers
    - `stdio.rs` – Stdio transport list adapters
    - `streamable_http.rs` – Streamable HTTP list adapters plus shared SSE buffering/parsing utilities
  - `mod.rs` – MCP module exports and tool name constants
  - `permissions.rs` – Per-tool permission decision store
- `ui/` – Terminal interface rendering
  - `appearance.rs` – Theme and style definitions
  - `builtin_themes.rs` – Built-in theme spec definitions and deserialization
  - `chat_loop/` – Mode-aware chat loop orchestrating UI flows, keybindings, and command routing
    - `event_loop.rs` – Async terminal loop orchestration, event polling, terminal handoffs, and stream dispatch
    - `event_reader.rs` – Pausable terminal input reader with acknowledged editor suspend/resume coordination
    - `executors/` – Background task executors for model loading, image generation, and MCP operations
      - `builtin_tools.rs` – Async in-process built-in tool executor with cancellation
      - `image_generation.rs` – Async cancellable image-generation request executor
      - `mcp_init.rs` – Async MCP server initialization spawner
      - `mcp_tools.rs` – Async MCP tool call executor with sampling support and timeout handling
      - `model_loader.rs` – Async model list fetcher that dispatches picker loaded/failed actions
    - `keybindings/` – Mode-aware keybinding registry and handlers
      - `handlers.rs` – Keybinding handler implementations organized by mode and category
      - `input_keys.rs` – Key map for text editing and Ctrl+G commands
      - `registry.rs` – Keybinding registry system with handler trait and result types
    - `lifecycle.rs` – Terminal setup/teardown helpers and resource guards
    - `modes.rs` – Mode-aware key handlers and text interaction utilities
    - `setup.rs` – App state bootstrapping, provider/model setup, and startup picker flows
  - `detail_modal.rs` – Reusable responsive modal frame with wide list/detail split and narrow stacked fallback
  - `help.rs` – Help text rendering
  - `image.rs` – Inline image layout, fallback captions, and Kitty/Sixel capability detection helpers
  - `image_graphics.rs` – Inline image placement state and Kitty/Sixel output
  - `image_prepare.rs` – Background preparation and caching of Kitty and Sixel image payloads
  - `sixel.rs` – Scaling, quantization, and Sixel encoding for inline terminal previews
  - `layout.rs` – Shared width-aware layout engine for Markdown, plain text, and inline image placeholders
  - `markdown/` – Modular markdown pipeline (parser, renderer, lists, code, metadata, table) plus wrapping helpers
    - `code.rs` – Fenced code block parsing and syntax-highlighted rendering
    - `lists.rs` – List parsing and rendering
    - `metadata.rs` – Span metadata for inline styles and links
    - `parser.rs` – Markdown token parser
    - `render.rs` – Markdown-to-terminal renderer with theme and syntax support
    - `table.rs` – Table parsing and rendering
    - `tests/` – Markdown rendering test suites (wrapping, lists, tables, syntax spans)
  - `markdown_wrap.rs` – Unicode-aware span wrapping shared between markdown rendering and range computation
  - `mod.rs` – UI module declarations
  - `osc.rs` / `osc_backend.rs` / `osc_state.rs` – OSC hyperlink support, terminal color sequences, and inline image placement/render state
  - `picker.rs` – Picker controls and rendering
  - `renderer.rs` – Terminal interface rendering (chat area, input, pickers)
  - `tools_picker.rs` – Built-in `/tools` picker rendering: grouped rows, danger badges, detail pane, and footer
  - `span.rs` – Span metadata for clickable links
  - `theme.rs` – Theme loading and management
  - `title.rs` – Header bar rendering
- `utils/` – Utility functions and helpers
  - `auth.rs` – Auth and provider utility helpers
  - `clipboard.rs` – Cross-platform clipboard helper
  - `color.rs` – Terminal color detection and palette quantization
  - `editor.rs` – External editor command parsing and async process execution
  - `interactive_command.rs` – PTY-backed interactive command runner, output capture, and sanitization
  - `input.rs` – Keyboard/input utility helpers
  - `line_editor.rs` – Shared single-line terminal editor for interactive CLI/auth prompts
  - `logging.rs` – Chat logging functionality
  - `mod.rs` – Utility module declarations
  - `scroll.rs` – Text wrapping and scroll calculations
  - `syntax.rs` – Syntax highlighting support helpers
  - `terminal_handoff.rs` – Shared guard that suspends and restores the TUI around external programs
  - `text.rs` – Whitespace collapsing and truncation for summaries and labels
  - `url.rs` – URL parsing and normalization helpers

## Development

### Running Tests
```bash
cargo test                    # All tests
cargo test scroll::           # Scroll functionality tests
cargo test --release          # Faster execution
```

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

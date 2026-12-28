# Configuration

Almost everything can be set inside Chabeau, or with the
[command line](command-line.md#settings-set-and-unset). This page describes `config.toml`,
which holds these settings, and the details behind some of them.

- [The file](#the-file)
- [Providers](#providers)
- [Personas](#personas)
- [Presets](#presets)
- [Themes](#themes)
- [Color support](#color-support)
- [Images in the terminal](#images-in-the-terminal)

For `[[mcp_servers]]` and `[builtin_tools]`, see [Tools](tools.md).

## The file

- Linux: `~/.config/chabeau/config.toml`
- macOS: `~/Library/Application Support/org.permacommons.chabeau/config.toml`

Copy [examples/config.toml.sample](../examples/config.toml.sample) there for a starting
point. To use another directory, which then also holds your character cards, set
`CHABEAU_CONFIG_DIR`.

Both the CLI and TUI run mutations through the same configuration orchestrator. Chabeau caches the parsed file based on its last-modified timestamp, skipping redundant reloads when nothing has changed, and persists updates atomically so a failed write never clobbers your existing `config.toml`. Only the settings that changed are written, so your comments, the layout and any keys that Chabeau doesn't know stay as they are.

A few things can only be set in this file, such as custom themes, `venice_safe_mode` and
`fetch_user_agent`.

## Providers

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

You can also enter this with "[New provider]" in `/provider`, which stores your API key as
well. If you edit the file, add the key with
`chabeau provider token add openrouter-responses`. In the same way, you can use OpenAI
(`https://api.openai.com/v1`) with `openai-chat-completions` if a model doesn't support the Responses API.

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

Many providers report the size of the context in their model list, but not all do. For a
custom provider, you can set `max_context_tokens` in its `[[custom_providers]]` entry.

Existing configs can still use `mode` and `adapter`. Chabeau writes the new
names when it saves the config.

## Personas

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

## Presets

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

Set `builtin_presets = false` to hide the presets that come with Chabeau. If you define a
preset with the same ID as one of them, yours is used instead.

## Themes

Custom themes belong in `config.toml` under `[[custom_themes]]`. See [src/builtins/themes.toml](../src/builtins/themes.toml) for color references and [examples/config.toml.sample](../examples/config.toml.sample) for structure.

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

## Color support

Chabeau detects terminal color depth and adapts themes accordingly:

- Truecolor: if `COLORTERM` contains `truecolor` or `24bit`, Chabeau uses 24-bit RGB.
- 256 colors: if `TERM` contains `256color`, RGB colors are quantized to the xterm-256 palette.
- ANSI 16: otherwise, colors map to the nearest 16 ANSI colors.

Force a mode when needed with `CHABEAU_COLOR=truecolor|256|16`.

## Images in the terminal

When markdown is enabled, image ALT text is rendered as an OSC hyperlink pointing to the underlying image URL so you can open assets directly from the transcript. Base64 Markdown data URI images (`data:image/png`, `data:image/jpeg`, or `data:image/webp`) are rendered inline on Kitty-compatible and Sixel-capable terminals; on other terminals, or for unsupported/malformed formats, Chabeau shows a descriptive caption instead.

Model responses and MCP tool results that include images are shown inline under the same rules. Inline previews support PNG, JPEG, and WebP images up to 16 MiB and 16384 pixels per side, with very tall images capped to a placeholder height; unsupported formats (such as GIF or SVG), excessive payloads, and terminals without inline graphics fall back to descriptive text. Multiple images can be shown in one transcript, and partially scrolled images are clipped to the visible transcript area so they stay aligned while scrolling. Previews are decoded and prepared off the UI thread, so the transcript appears immediately and images fill in progressively without blocking typing or navigation. Images returned by tools are shown inline without being resent as base64 text in later model requests. Chabeau picks Kitty graphics over Sixel when both are advertised, and `CHABEAU_IMAGE_PROTOCOL=kitty|sixel|off` can force or disable inline graphics. Use `chabeau say` for scripted output without terminal graphics.

When an image model is active, the input title changes to “Image description” and the main title marks the model with `Image`. The description is sent to the image endpoint along with any images you attached to it, for models that edit images; sizing, quality, variants, and other image options are only available to [chat models](tools.md#image-options). Ctrl+R retries the last image description with the current image model, replacing the previous image response. MCP tools, `/refine`, and character/persona/preset injection remain inactive in image mode. Generated images are stored in the transcript as normal image messages, so they scroll, save/load in sessions, and dump as `[Image]`. While a reply is selected (Ctrl+X, then `r`), pressing `s` saves the selected assistant turn's image(s), including images attached to tool results in that turn, to `chabeau-image-YYYY-MM-DD-HHMMSS.png` (using numbered suffixes for multiple images), with the normal filename/overwrite prompt on conflict. Saved sessions keep image bytes as files under the session's `images/` directory rather than embedding base64 in `session.json`.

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
- Windows: `%APPDATA%\permacommons\chabeau\config\config.toml`

To start with an example, copy
[examples/config.toml.sample](../examples/config.toml.sample) there. To use another directory,
set `CHABEAU_CONFIG_DIR`. Your character cards are in the folder `cards` next to the file.

When you change a setting in Chabeau, it only writes that setting, so your comments and the
layout stay as they are. If you edit the file while Chabeau is running, restart it to be sure
that all changes apply.

A few things can only be set in this file, such as custom themes, `venice_safe_mode`,
`fetch_user_agent` and some [provider settings](#providers).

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

Custom providers use `openai` authentication and `openai-chat-completions` unless you choose
something else, in the form or with `chabeau provider add -a`. For a server with Anthropic's
protocol, the entry looks like this:

```toml
[[custom_providers]]
id = "private-anthropic"
display_name = "Private Anthropic Gateway"
base_url = "https://gateway.example/v1"
auth_mode = "anthropic"
api_protocol = "anthropic-messages"
```

### Image generation

OpenAI, OpenRouter and Venice AI can create images. If a custom provider offers the same API as
one of them, set its `image_protocol` to `openai-images`, `openrouter-images` or `venice`.

Chabeau marks image models with `[image]` in `/model`. It recognizes those of OpenAI by their
names (`gpt-image*`, `chatgpt-image*`, `dall-e*`). OpenRouter and Venice AI report which models
create images.

### Limits

Chabeau doesn't limit the length of responses. The Messages protocol requires a
limit, so Chabeau looks up the model's maximum, or uses 64,000 tokens if the
provider doesn't report it. If a custom provider needs a different limit, set
`max_output_tokens` in its `[[custom_providers]]` entry. A warning appears when a
response is cut off by a limit, or stopped by a refusal or content filter.

Many providers report the size of the context in their model list, but not all do. For a
custom provider, you can set `max_context_tokens` in its `[[custom_providers]]` entry.

### Prompt caching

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

### Older names

The older names `mode` (for `auth_mode`) and `adapter` (for `api_protocol`) still work. Chabeau
replaces them when it changes the provider.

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
# Without a bio, the persona only changes your name
```

Set the default for a model with `Alt+Enter` in `/persona`, on the command line, or in the file:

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

- `pre` is added at the start of the first system message.
- `post` is added at the end of the last system message.
- `{{user}}` and `{{char}}` stand for the names of your persona and the character.

Set the default for a model with `Alt+Enter` in `/preset`, on the command line, or in the file:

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

Add your own themes under `[[custom_themes]]`. The
[sample file](../examples/config.toml.sample) has a complete example, and the
[built-in themes](../src/builtins/themes.toml) show all keys in use. Select your theme with
`/theme`.

- `cursor_color` sets the color of the cursor, if your terminal allows it.
- Messages from Chabeau itself have their own keys, which start with `app_info_`, `app_warning_`, `app_error_` and `app_log_`. For each, you can set the symbol in front (`app_info_prefix`), its style (`app_info_prefix_style`) and the style of the text (`app_info_text`).
- The `md_*` keys, such as `md_h1`, `md_link` and `md_codeblock_bg`, set the colors of Markdown.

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

## Color support

Chabeau finds out how many colors your terminal supports, and uses the nearest ones it has:

- **All colors**, if `COLORTERM` contains `truecolor` or `24bit`
- **256 colors**, if `TERM` contains `256color`
- **16 colors** otherwise

If that is wrong, set `CHABEAU_COLOR` to `truecolor`, `256` or `16`.

## Images in the terminal

Chabeau can show images from models, tools and Markdown text in these terminals:

- Kitty, Ghostty, WezTerm and Konsole
- Terminals that support Sixel, such as foot, mlterm, Contour and iTerm2

Other terminals show a description instead. This also applies inside tmux and GNU Screen. If
Chabeau gets it wrong, set `CHABEAU_IMAGE_PROTOCOL` to `kitty`, `sixel` or `off`.

- PNG, JPEG and WebP images can be shown, up to 16 MiB and 16,384 pixels per side.
- Images that a reply only links to are not loaded. Their description is a link that you can open.
- To save the images of a message, select it with `Alt+Up` and press `s`.

### Image mode

If you choose an image model, the title of the input changes to "Image description".
`Ctrl+R` creates the last image again. If you choose another model or provider, an image that is
still being created is cancelled.

Characters, personas, presets, tools and `/refine` have no effect in this mode. For options such
as size and quality, ask a chat model with the **Run prompt** tool instead, see
[Image options](tools.md#image-options).

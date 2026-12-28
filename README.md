# Chabeau - Terminal Chat Interface

![Chabeau rendering a complex table](chabeau.png)

Chabeau is a full-screen terminal chat interface that connects to various AI APIs for real-time conversations. Chabeau brings the convenience of modern chat UIs to the terminal with a focus on speed, ergonomics, and sensible defaults. It is not primarily a coding agent, though with its built-in toolbox (local files, shell commands, web access) it can function as one. It also connects to local and remote services with the Model Context Protocol (MCP).

![Our friendly mascot](chabeau-mascot-small.png)

## Contents

- [Features](#features)
- [Getting Started](#getting-started)
- [Providers and Models](#providers-and-models)
- [Tools and MCP Servers](#tools-and-mcp-servers)
- [Characters, Personas and Presets](#characters-personas-and-presets)
- [Attaching Files](#attaching-files)
- [Sessions](#sessions)
- [Appearance](#appearance)
- [Keyboard and Workflow](#keyboard-and-workflow)
- [License](#license)

More details:

- [Command line reference](docs/command-line.md), including quick questions with `chabeau say`
- [Configuration](docs/configuration.md): `config.toml`, custom themes, provider details
- [Tools](docs/tools.md): MCP servers and built-in tools
- [Development](docs/development.md) and [architecture](ARCHITECTURE.md)

## Features

- **Many providers:** OpenAI, OpenRouter, Anthropic, Google Gemini, Venice AI, Poe, Groq, Mistral, Cerebras, and any other with a compatible API. Keys are stored in your system's keyring
- **Rich text:** Markdown with tables, clickable links and syntax highlighting, and images in terminals that support them
- **Attachments:** images, PDFs, audio, video and text files, and pasted screenshots
- **Image generation:** with OpenAI, OpenRouter and Venice AI, including editing of images in the chat
- **Tools:** MCP servers, and built-in tools for files, shell commands, web pages, web search and memory. You decide what may run
- **Reasoning:** the model's thinking in a separate panel, and a choice of effort
- **Roleplay and context:** character cards, personas, and presets for reusable instructions
- **Full control over the chat:** retry or edit replies, rewind to any of your messages, and save sessions to continue later
- **Refining:** `/refine <prompt>` revises the last reply as you ask, such as `/refine make it shorter`
- **Code blocks:** `Ctrl+B` selects code blocks in the chat, to copy them or save them to a file
- **Transparency:** tokens, context size and, if known, costs. You can inspect every tool call
- **Comfortable in the terminal:** a command palette, forms for all settings, themes that adapt to your terminal, and an input that expands for longer texts

For features under consideration, see [WISHLIST.md](WISHLIST.md).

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

## Getting Started

### Install

```bash
cargo install chabeau
```

Or download a binary from the [releases page](https://github.com/permacommons/chabeau/releases),
where you also find the latest `Nightly` build. See
[Verifying downloads](docs/verifying-downloads.md) for checksums and signatures, and for what
to do if macOS blocks the file.

### First start

```bash
chabeau
```

Chabeau asks which provider you want to use and for your API key, and then lets you choose a
model. That's all you need to start chatting. To use a server on your own computer, such as
LM Studio or Ollama, select "Other" and enter its address.

Everything else can be set up from inside as well:

| To | Type |
| --- | --- |
| find any command or setting | `Ctrl+P` |
| see all keys and commands | `/help` |
| add, change or switch providers | `/provider` |
| choose a model | `/model` |
| connect MCP servers | `/mcp` |
| turn on built-in tools | `/tools` |
| import and choose characters | `/character` |
| say who you are | `/persona` |
| reuse instructions | `/preset` |
| choose a theme | `/theme` |

In these lists, `Enter` uses the selected entry, and `Alt+Enter` (or `Ctrl+J`) also makes it
the default. `F2` edits an entry, if it can be changed. The keys that matter most are shown at
the bottom of each window.

## Providers and Models

Run `/provider` and select "[New provider]" to add an API key for a built-in provider, or any
other provider with a compatible API. Press `F2` to change the selected one, including
settings such as its context size. `Ctrl+D` in the form deletes it, or removes the key of a
built-in one. Changes to the provider in use apply from your next message. For API protocols,
prompt caching and limits, see [Configuration](docs/configuration.md#providers).

`/model` lists chat and image models. If you choose an image model, marked `[image]`, your
input describes the image to generate, and attached images are the ones to edit.

If a provider is overloaded, limits your request rate or can't be reached, Chabeau tries again
up to three times, as long as no part of the reply has arrived. `Esc` cancels this.

### Reasoning effort

Use `/effort` to choose how much the current model reasons before it answers, or
set a level directly with `/effort high`. More effort is slower and costs more.
The levels depend on the model and range from `none` to `max`; `/effort default`
leaves the choice to the provider. The setting applies to the current model for
this session. To keep it, press Alt+Enter in the picker. A new level takes effect
with your next message, and the title bar shows it if there is room.

OpenRouter, Anthropic, Venice AI and Poe report which levels a model supports. If a
provider doesn't, Chabeau offers the standard ones, and the provider may
reject those that the model lacks.

### Thinking

`/thinking` shows or hides a panel with what the model thinks before and between its
replies. Chabeau remembers the choice. In terminals with at least 110 columns, the panel is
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

### Usage

Use `/usage` to see how much of the model's context the conversation fills, and the
tokens used in the last turn and since Chabeau started. A turn is everything between two
of your messages, so with tools it can take several requests. Requests from MCP servers
and the Run prompt tool are included, but not image generation. `/clear` and loading a
session only reset the last turn. Tokens written to the cache are shown separately, as
some providers charge more for them. Costs are only shown if the provider reports them in
its replies, as OpenRouter does. A `+` marks totals that are too low because a count is
missing.

## Tools and MCP Servers

Models can use tools from MCP servers and from Chabeau itself. Chabeau asks before it runs a
tool, unless you turn that off with `/yolo`. Press `Ctrl+O` to inspect tool calls and their
results. See [Tools](docs/tools.md) for all details.

### MCP servers

- **Add a server:** run `/mcp`, select "[New MCP server]", and enter its web address or the command that starts it. If the server wants you to sign in, Chabeau opens your browser. To use an access token instead, change **Sign-in** in the form.
- **Manage servers:** in the list, `Space` turns a server on or off, `F2` changes or deletes it, and `Enter` shows its tools, resources, prompts and instructions.
- **Use a prompt** that a server offers with `/<server-id>:<prompt>`. Chabeau asks for its arguments.

Servers can ask you questions while they run a tool. Your answers in the form that opens go
only to the server.

### Built-in tools

All built-in tools are off at first. Run `/tools`, choose tools with `Space`, and save with
`Enter`:

- **Files:** read and write text files
- **Execute command:** run shell commands. This is dangerous, since they have the same rights as you
- **Fetch URL** and **Web search:** the search works without a key. To use Brave Search, press `F2` on it and enter your key
- **Models** and **Run prompt:** let the model ask other models, or [create and edit images](docs/tools.md#editing-images)
- **View image:** let the model look at images in the chat
- **Memory:** keep notes across conversations

## Characters, Personas and Presets

These shape who takes part in the conversation and how. Each can have a default for a model;
press `Alt+Enter` in its list. `Ctrl+O` shows the full text of an entry.

### Character cards

A character card gives the AI a personality, a background and a greeting. Run `/character` and
select "[Import character card]" to add a JSON or PNG file in the
[v2 format](https://github.com/malfoyslastname/character-card-spec-v2). There are two examples
to try: [Hypatia](examples/hypatia.json) and [Darwin](examples/darwin.json).
`/character off` returns to a normal chat.

If a card can't be imported, check that it has all required fields: `name`, `description`,
`personality`, `scenario`, `first_mes` and `mes_example`. PNG files must contain the card as
metadata, which some websites and image editors remove.

### Personas

A persona defines who *you* are: your messages get its name, and its bio is added to the
system prompt, before the instructions of the character. Run `/persona` and select
"[New persona]" to create one. `/persona off` turns it off.

### Presets

Presets are reusable instructions, for example for the tone or length of replies. They are
added to the first and the last system message. Chabeau comes with `short`, `roleplay` and
`casual`; if you change one, `Ctrl+D` in its form restores the original. Run `/preset` and
select "[New preset]" to create your own. The title bar shows the active one.

In all three, `{{user}}` stands for the name of your persona (or "Anon"), and `{{char}}` for
the name of the character (or "Assistant").

## Attaching Files

`/attach <file>` adds a file to the message you are writing. Tab completes the file
name, and you can name several files at once; put names with spaces in quotes then.
To add more later, type another `/attach` right after what is already attached.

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

## Sessions

Use `/save [name]` to persist the current conversation. Use `/load` or
`/sessions` to browse saved sessions in a picker, or `/load <session-id>` to
restore one directly. The picker lists the most recently modified sessions first
(F6 sorts by name) and previews the selected session, including its latest
messages. Ctrl+O opens a longer excerpt with the session ID. Press Del and confirm
with `y` to permanently delete the selected session; any other key cancels.

Run `chabeau resume` to start with the list of sessions.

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

## Appearance

Run `/theme` to try out and choose a theme:

- **Dark:** Dark, Dracula, Solarized Dark, Amber (warm colors for the evening), Phosphor (green, like an old terminal) and High Contrast Dark
- **Light:** Light, Paper, Solarized Light and High Contrast Light

Until you choose one, Chabeau follows the preference of your system, if it can find out. You can
also [make your own](docs/configuration.md#themes). `/markdown` and `/syntax` turn Markdown and
syntax highlighting on or off.

Images are shown in Kitty, Ghostty, WezTerm, Konsole and terminals that support Sixel. Others
show a description instead. See [Configuration](docs/configuration.md#images-in-the-terminal)
for details.

## Keyboard and Workflow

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

### External editor

Set the `EDITOR` environment variable to compose longer responses in your favorite editor:

```bash
export EDITOR=nano          # or vim, code, etc.
export EDITOR="code --wait" # VS Code with wait
```

Once set, press Ctrl+T in the TUI to launch the external editor. Chabeau parses `EDITOR` as a command plus arguments—quoted paths and arguments are supported—and runs it without invoking a shell. Chabeau suspends its input reader and terminal UI while the editor is open, then restores, refreshes, and redraws the interface when the editor exits. If the editor cannot start or exits with an error, the interface is still restored and the error appears in the status line.

In a form, Ctrl+T opens the text of the current field instead, and puts it back when you save and quit.

## License


CC0 1.0 Universal (Public Domain)

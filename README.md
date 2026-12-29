# Chabeau

Chabeau is a full-screen chat interface for the terminal. It connects to OpenAI, Anthropic,
OpenRouter, Google Gemini and many other AI providers, or to a model on your own computer. It
brings the convenience of modern chat apps to the terminal, with a focus on speed, ergonomics
and sensible defaults.

![A chat in Chabeau: the model has answered with a wide table that compares countries, with bold text and emoji](chabeau.png)

- [Features](#features)
- [Install](#install)
- [Get started](#get-started)
- [The most important keys](#the-most-important-keys)
- [Attach files](#attach-files)
- [Use tools](#use-tools)
- [Shape the conversation](#shape-the-conversation)
- [Save your chats](#save-your-chats)
- [Learn more](#learn-more)

## Features

- **Many providers:** OpenAI, OpenRouter, Anthropic, Google Gemini, Venice AI, Poe, Groq, Mistral, Cerebras, and any other with a compatible API
- **Rich text:** tables, links, highlighted code, and images in terminals that can show them
- **Attachments:** images, PDFs, audio, video and text files, and pasted screenshots
- **Image generation:** create and edit images with OpenAI, OpenRouter and Venice AI
- **Tools:** connect MCP servers, or let the model use files, shell commands and the web. You decide what may run
- **Reasoning:** read what the model thinks in a separate panel, and choose how much effort it makes
- **Roleplay and context:** character cards, personas, and presets for reusable instructions
- **Control over the chat:** retry, refine or edit replies, go back to any message, and save chats to continue later
- **Code blocks:** select code in the chat to copy it or save it to a file
- **Transparency:** see tokens, context size and, if known, costs, and inspect every tool call

Chabeau is not primarily a coding agent, but it can work as one with its built-in tools.

### See it in action

- [Retry a message](https://permacommons.org/videos/chabeau-0.7.0/retry.mp4)
- [Use presets](https://permacommons.org/videos/chabeau-0.7.0/preset-short.mp4)
- [Choose a theme](https://permacommons.org/videos/chabeau-0.7.0/themes.mp4)
- [Edit your messages](https://permacommons.org/videos/chabeau-0.7.0/user-edit.mp4)
- [Edit replies](https://permacommons.org/videos/chabeau-0.7.0/assistant-edit.mp4)
- [Chat with a character](https://permacommons.org/videos/chabeau-0.7.0/character.mp4)
- [Refine a reply](https://permacommons.org/videos/chabeau-0.7.0/refine.mp4)
- [Syntax highlighting](https://permacommons.org/videos/chabeau-0.7.0/syntax.mp4)
- [Select code blocks](https://permacommons.org/videos/chabeau-0.7.0/codeblock.mp4)
- [Complex tables](https://permacommons.org/videos/chabeau-0.7.0/table.mp4)
- [Call MCP tools](https://permacommons.org/videos/chabeau-0.7.2/mcp.mp4)
- [Inspect MCP requests](https://permacommons.org/videos/chabeau-0.7.2/mcp-inspector.mp4)

The videos show earlier versions, so some keys and windows look different now. The MCP server
in them is [MCP Research Friend](https://github.com/permacommons/mcp-research-friend), another
Permacommons project.

## Install

Download Chabeau for macOS, Linux (x86-64) or Windows (x86-64) from the
[releases page](https://github.com/permacommons/chabeau/releases). If macOS blocks the file,
see [Verifying downloads](docs/verifying-downloads.md).

Or build it with [Rust](https://rustup.rs/) 1.96 or later:

```bash
cargo install chabeau
```

On Debian or Ubuntu, run `sudo apt install libdbus-1-dev pkg-config` first.

Chabeau keeps your API keys in the keychain of your system. On Linux computers without one, such
as most servers, it [keeps them in a file](docs/guide.md#where-your-keys-are-kept) instead.

## Get started

1. Run `chabeau`.
2. Select your provider and enter your API key. For a server on your own computer, such as LM Studio or Ollama, select "Other" and enter its address.
3. Choose a model.
4. Type a message and press `Enter`.

You can set up everything else from the chat:

| To | Type |
| --- | --- |
| find any command or setting | `Ctrl+P` |
| see all keys and commands | `/help` |
| add, change or switch providers | `/provider` |
| choose a model | `/model` |
| choose a theme | `/theme` |
| set how much the model reasons | `/effort` |
| show what the model thinks | `/thinking` |
| see tokens and costs | `/usage` |

In the lists that open, type to search. `Enter` uses an entry for now, and `Alt+Enter` also makes
it the default. `F2` edits an entry, if it can be changed.

## The most important keys

| Key | Action |
| --- | --- |
| `Enter` | Send your message |
| `Alt+Enter` or `Ctrl+J` | Start a new line |
| `Esc` | Stop the reply, or close a window |
| `Ctrl+R` | Try the last reply again |
| `Alt+Up` | Select a message, to edit or copy it |
| `Ctrl+B` | Select a code block, to copy or save it |
| `Ctrl+V` | Paste text, images or files |
| `Ctrl+X`, then `l` | Copy the last reply |
| `Tab` | Move between the input and the chat, to scroll |
| `Ctrl+D` | Quit, and offer to save the chat |

To change the last reply, say how: `/refine make it shorter`.

The [user guide](docs/guide.md) explains more, and `/help` lists all keys.

## Attach files

Type `/attach` and the name of a file; `Tab` completes it. Or press `Ctrl+V` to paste a
screenshot or a copied file. On Linux, pasting needs `wl-clipboard` or `xclip`.

Text files work with every model. Images, PDFs, audio and video need a model that accepts them.
See [Attaching files](docs/guide.md#attaching-files) for formats and sizes.

To create images, choose a model marked `[image]` with `/model`, and describe what you want.
If you attach an image, the model edits it.

## Use tools

Models can use tools from Chabeau and from MCP servers. Chabeau asks you before it runs one.
Press `Ctrl+O` to see what was sent and what came back.

- **Built-in tools** are off at first. Run `/tools`, choose with `Space`, and save with `Enter`. They read and write files, run shell commands, fetch and search the web, ask other models, create images, and keep notes.
- **MCP servers** connect Chabeau to other programs and services. Run `/mcp` and select "[New MCP server]". If the server wants you to sign in, Chabeau opens your browser.

Take care with **Execute command**: the commands have the same rights as you.
`/yolo` lets tools run without asking.

See [Tools](docs/tools.md) for all details.

## Shape the conversation

- **Characters** (`/character`) give the AI a personality and a background. Import a JSON or PNG card in the [v2 format](https://github.com/malfoyslastname/character-card-spec-v2), such as our examples [Hypatia](examples/hypatia.json) and [Darwin](examples/darwin.json).
- **Personas** (`/persona`) tell the model who *you* are.
- **Presets** (`/preset`) are instructions that you can reuse, for example for the length of replies.

Each list has an entry to add your own. See
[Characters, personas and presets](docs/guide.md#characters-personas-and-presets).

## Save your chats

`/save` keeps the current chat, and `/sessions` lists the saved ones. To start with that list,
run `chabeau resume`.

A saved chat contains everything in it, including the results of tools, but not your API keys.
Chats that you don't save are not written to disk, unless you turn on logging or export them.

## Learn more

- [User guide](docs/guide.md): keys, thinking, usage, attachments, saved chats, your own editor
- [Tools](docs/tools.md): MCP servers and built-in tools
- [Configuration](docs/configuration.md): `config.toml`, provider details, your own themes
- [Command line](docs/command-line.md): all commands, and quick questions with `chabeau say`
- [Development](docs/development.md), [architecture](ARCHITECTURE.md) and [ideas for the future](WISHLIST.md)

Found a bug? [Tell us about it](https://github.com/permacommons/chabeau/issues).

![The mascot of Chabeau, a waving blue robot with a red beret and a mustache](chabeau-mascot-small.png)

## License

CC0 1.0 Universal (Public Domain)

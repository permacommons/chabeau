# User Guide

This page explains what you can do in a chat. For a complete list of keys and commands, type
`/help` in Chabeau.

- [Finding commands](#finding-commands)
- [Writing messages](#writing-messages)
- [Moving around](#moving-around)
- [Selecting, editing and copying messages](#selecting-editing-and-copying-messages)
- [Attaching files](#attaching-files)
- [Providers and models](#providers-and-models)
- [Thinking](#thinking)
- [Usage](#usage)
- [Characters, personas and presets](#characters-personas-and-presets)
- [Saved chats](#saved-chats)
- [Using Chabeau over SSH](#using-chabeau-over-ssh)
- [Quitting](#quitting)
- [Appearance](#appearance)

## Finding commands

`Ctrl+P` opens the command palette, which lists all commands and settings. Type to search, and
press `Enter` to run the selected one. Its key or slash command is shown next to it. If a
command can't be used right now, it is dimmed, and the reason is shown instead.

Some commands need more text, such as `/attach`. The palette puts them in the input for you to
complete. Your unsent text returns afterwards.

`Ctrl+X` and then a letter runs a command directly. You can keep `Ctrl` pressed. If you wait a
moment, the letters are shown above the input:

| Letter | Action |
| --- | --- |
| `c`, `x`, `v`, `a` | Copy, cut, paste or select all in the input or a form |
| `l` | Copy the last reply |
| `t` | Copy the whole chat |
| `k` | Copy the thinking |
| `p`, `r`, `m` | Select one of your messages, a reply, or any message |

Every window shows its most important keys at the bottom. In lists, `Ctrl+O` shows all details
of the selected entry.

## Writing messages

`Enter` sends your message, and `Alt+Enter` (or `Ctrl+J`) starts a new line. For long texts,
`F4` swaps the two until you press it again.

The usual editing keys work: `Ctrl+Left` and `Ctrl+Right` move by word, `Shift` with a movement
key selects text, and `Ctrl+Z` and `Ctrl+Y` undo and redo. `Home`, `End`, `Ctrl+A` and `Ctrl+E`
go to the start or end of the line.

`Ctrl+V` pastes. If your terminal uses that key itself, try `Alt+V`. If the clipboard of your
system isn't available, you can still copy and paste within Chabeau.

### Forms

In forms, `Enter` goes on to the next field, and `Alt+Enter` starts a new line in a text. `Esc`
asks before it discards changes.

### External editor

`Ctrl+T` opens your text in another editor, and puts it back when you save and quit. This also
works in the text fields of forms. Choose the editor with the `EDITOR` environment variable:

```bash
export EDITOR=nano
export EDITOR="code --wait"   # Visual Studio Code
```

## Moving around

`Tab` moves between the chat, the thinking panel (if it is open and has text) and the input.
`Shift+Tab` goes the other way round. A `›` marks the active area, and a `·` the others. If your
input starts with `/`, `Tab` completes commands and file names instead.

The arrow keys, `PgUp` and `PgDn` move in the active area. In the chat and the thinking panel,
`Home` and `End` go to the top and bottom.

Chabeau leaves the mouse to your terminal, so that you can select text as usual. In some
terminals, the mouse wheel scrolls the chat. In others, it shows what was on the screen before
Chabeau started; use the keys there.

## Selecting, editing and copying messages

`Alt+Up` selects the latest message, and `Alt+Up` and `Alt+Down` go on from there. If your
terminal uses these keys itself, press `Ctrl+X`, then `m`. While a message is selected:

| Key | Action |
| --- | --- |
| `Enter` | Edit it, and go back to that point of the chat. What follows is removed |
| `e` | Edit it in place, and keep what follows |
| `c` | Copy it with its Markdown formatting |
| `s` | Save its images |
| `Del` | Delete it and everything after it |
| `p`, `r`, `m` | Go on to your previous message, the previous reply, or any message |

Text that you haven't sent returns when you are done.

`/copy` also copies the last reply, and `Ctrl+B` selects code blocks to copy or save. Text that
you select with the mouse has a line break at the end of each row on the screen; these ways of
copying don't add any.

`Ctrl+R` tries the last reply again. `/refine <prompt>` changes it as you say, and `Ctrl+N`
repeats that with the new reply.

## Attaching files

`/attach <file>` adds a file to the message you are writing. `Tab` completes the name. You can
name several files at once; put names with spaces in quotes then. To add more later, type
another `/attach` right after what is already attached.

You can also paste an image, such as a screenshot, or files that you copied in a file manager
or image viewer. On Linux, this needs `wl-clipboard` or `xclip`. Over SSH, Chabeau can only read
the clipboard of the remote computer.

| Files | Formats | Sent |
| --- | --- | --- |
| Images | PNG, JPEG, WebP, and GIF without animation | Scaled down to 1568 pixels on the longer side |
| Text files | Any, up to 256 KB | As part of your message, so they work with every model |
| PDFs | Up to 32 MB | As they are |
| Audio | MP3 and WAV, up to 32 MB | As it is |
| Video | MP4, MOV, WebM and MPEG, up to 32 MB | As it is |

Each file appears in the input as a placeholder, such as `[Image #1]` or `[File #1: notes.txt]`.
You can move it with cut and paste. Delete it to remove the file.

Attachments stay part of the chat, so they are sent again with each message. This can be slow
and costly for large files. They are saved with the chat, and come back when you edit the
message.

### What models accept

Images, PDFs, audio and video need a model that accepts them. If Chabeau knows that yours
doesn't, or that it accepts fewer images, it warns you and leaves out what can't be sent.
Otherwise, the provider may respond with an error. `chabeau say` doesn't leave anything out, but
stops with an error.

- Anthropic's models accept PDFs, but not audio or video.
- OpenRouter and Venice AI report what each of their models accepts.
- Venice AI only gives models the text of a PDF, so Chabeau doesn't send PDFs there.

Chabeau never extracts the text itself, because the model would miss the rest of the file. That
is also why Office documents can't be attached. Export them as PDFs instead.

## Providers and models

Run `/provider` and select "[New provider]" to add a provider. `F2` changes the selected one,
and `Ctrl+D` in the form deletes it, or the key of a built-in provider. Changes apply from your
next message. For API protocols, prompt caching and limits, see
[Configuration](configuration.md#providers).

`/model` lists chat and image models. With an image model, marked `[image]`, your input describes
the image to create, and attached images are the ones to edit.

If a provider is overloaded, limits how often you can send, or can't be reached, Chabeau tries
again up to three times, as long as no part of the reply has arrived. `Esc` cancels this.

### Where your keys are kept

Chabeau keeps API keys, access tokens and sign-ins in the keychain of your system. If none is
running, as on most Linux servers, it keeps them in a file in `~/.local/share/chabeau`:

- **With systemd 256 or later**, `keys.cred` is encrypted. Only your user on this computer can decrypt it, so a stolen copy or backup is useless. Programs that you run and administrators can still read it. Reading it can take a few seconds when Chabeau starts.
- **Otherwise**, `keys.json` isn't encrypted, but only you and administrators can read it. Chabeau asks before it creates this file.

Sometimes `keys.cred` can't be read. Chabeau tells you if that happens. It can be temporary, so
try again later, or restart the computer. Changes to the firmware or its Secure Boot settings can
make the file unreadable for good. Then enter a key again: Chabeau asks whether to start a new
file, and keeps the old one as a backup.

### Reasoning effort

`/effort` sets how much the current model reasons before it answers, for example `/effort high`.
More effort is slower and costs more. The levels range from `none` to `max` and depend on the
model; `/effort default` leaves the choice to the provider.

The level applies to the current model, from your next message until you quit. To keep it, run
`/effort` and press `Alt+Enter` on a level. The title bar shows the level if there is room.

If a provider doesn't report which levels a model supports, Chabeau offers the standard ones, and
the provider may reject some of them.

## Thinking

`/thinking` shows or hides a panel with what the model thinks before and between its replies.
Chabeau remembers the choice. In terminals with at least 110 columns, the panel is next to the
chat. In narrower ones, it opens above the input while the model thinks, and `Tab` opens it again
after the reply has started.

The panel shows the thinking of the current turn, until you send the next message. It is not
logged or saved with the chat.

Many models send their thinking, or a summary of it, on their own. While the panel is open,
Chabeau also asks for summaries from:

- **Anthropic**, for Claude 5 and later. Older models only think if they are asked to, so Chabeau leaves that off.
- **OpenAI**, and other providers that use the Responses API, except OpenRouter. OpenAI may want you to verify your organization first.
- **Google Gemini**

Answers can start a little later then. If a provider refuses, Chabeau says why once, and
continues without asking.

## Usage

`/usage` shows how much of the model's context the chat fills, and the tokens used in the last
turn and since Chabeau started.

- A turn is everything between two of your messages. With tools, it can take several requests.
- Requests from MCP servers and the **Run prompt** tool are included, but not image generation.
- Tokens written to the cache are shown separately, as some providers charge more for them.
- Costs are only shown if the provider reports them, as OpenRouter does.
- A `+` marks totals that are too low because a count is missing.

`/clear` and loading a saved chat only reset the last turn.

## Compacting a chat

Use `/compact` to make room in a long chat. The current model summarizes everything
before the last three turns. You can tell it what matters, for example
`/compact Keep the names and the reasons for our decisions`. Press `Esc` to cancel.

This sends an extra request to the current provider, even if you started the chat
with another one. It counts toward `/usage`. The request includes chat text, attached
text files and tool names and IDs. It leaves out tool results and binary attachments.
If the request is too large for the model, the chat stays as it was.

The transcript stays intact. A divider marks where the current summary ends and shows
when you compacted the chat in local time. Future requests
use the latest summary and the turns that follow it. Check the summary before
relying on details from earlier turns.

- `/compact show` opens the summary.
- `/compact edit` lets you correct it locally.
- `/compact undo` goes back one summary at a time, keeping all later messages.

Compacting again summarizes the previous summary together with newly covered turns.
Saving the chat keeps the summaries too. Editing an earlier message discards summaries
that cover it. Forgetting an MCP server discards all summaries.

## Characters, personas and presets

`/character`, `/persona` and `/preset` open lists to choose from. `Alt+Enter` makes the selected
entry the default for the current model. To stop using one, add `off`, such as `/persona off`.

**Character cards** give the AI a personality, a background and a greeting. Select
"[Import character card]" to add a JSON or PNG file in the
[v2 format](https://github.com/malfoyslastname/character-card-spec-v2). If a card can't be
imported, check that it has all required fields: `name`, `description`, `personality`,
`scenario`, `first_mes` and `mes_example`. PNG files must contain the card as metadata, which
some websites and image editors remove.

**Personas** say who you are. Your messages get the persona's name, and its description is added
to the system prompt, before the instructions of the character. Select "[New persona]" to create
one.

**Presets** are reusable instructions, for example for the tone or length of replies. Their texts
are added at the start and the end of the system messages. Chabeau comes with `short`, `roleplay` and
`casual`. Select "[New preset]" to create your own, or press `F2` to change one. For a changed
one that came with Chabeau, `Ctrl+D` in its form restores the original.

In all three, `{{user}}` stands for the name of your persona (or "Anon"), and `{{char}}` for the
name of the character (or "Assistant").

## Saved chats

`/save [name]` saves the chat as a session. `/sessions` lists the saved ones, with the latest
first and a preview; `F6` sorts them by name. `Enter` continues one, and `Del` deletes it, after
you confirm with `y`. `/load <session-id>` opens one directly.

`/clear` starts a new chat, so saving it doesn't overwrite the earlier one.

Each session has its own folder, which contains `session.json` and a folder `attachments` for
images, other files and very long tool results:

- Linux: `~/.local/share/chabeau/sessions/`
- macOS: `~/Library/Application Support/chabeau/sessions/`
- Windows: `%LOCALAPPDATA%\chabeau\sessions\`

To keep them elsewhere, set `CHABEAU_DATA_DIR`. The folder `sessions` is created there.

Sessions saved in an older format can't be loaded. The list says how many there are.

**Privacy:** a session contains the whole chat, with the full arguments and results of every tool
call. That can include file contents, command output and any secrets in them. Your API keys are
not included. Chats that you don't save are not written to disk, unless you turn on `/log` or
export them with `/dump`.

## Using Chabeau over SSH

Chabeau works on a remote computer, too. A few things are different there:

- **Keys** are often [kept in a file](#where-your-keys-are-kept), as servers rarely have a keychain.
- **Copying** uses the clipboard of the remote computer, if it has one. Select text with the mouse to copy it with your terminal instead.
- **Images** can't be pasted. Use `/attach` for files on the remote computer.
- **Signing in to MCP servers** needs a browser on the remote computer. Use an access token if the server offers them.
- **Colors** may be reduced. If so, set `CHABEAU_COLOR=truecolor` on the remote computer.

To keep a chat going when the connection drops, start Chabeau in `tmux`. Images aren't shown there.

## Quitting

With `Ctrl+D` and an empty input, Chabeau quits and prints the chat to the terminal. If there are
unsaved changes, it asks first: `y` or `Ctrl+D` again saves, `n` quits without saving, and any
other key returns to the chat.

`Ctrl+C` quits without saving or printing. If there are unsaved changes, press it twice.

## Appearance

Run `/theme` to try out and choose a theme:

- **Dark:** Dark, Dracula, Solarized Dark, Amber (warm colors for the evening), Phosphor (green, like an old terminal) and High Contrast Dark
- **Light:** Light, Paper, Solarized Light and High Contrast Light

Until you choose one, Chabeau follows the preference of your system, if it can find out. You can
also [make your own](configuration.md#themes).

`/markdown` and `/syntax` turn formatted text and highlighted code on or off.

Kitty, Ghostty, WezTerm, Konsole and terminals that support Sixel can show images. Others show a
description instead. See [Images in the terminal](configuration.md#images-in-the-terminal).

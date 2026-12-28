# Chabeau Help

Thanks for using Chabeau, a Permacommons project.

Find a bug? Let us know: https://github.com/permacommons/chabeau/issues

## Keys

- Enter: Send message
- Alt+Enter or Ctrl+J: New line in input
- F4: Toggle compose mode (Enter=new line, Alt+Enter=send)
- Ctrl+R: Retry last response
- Ctrl+N: Re-run the most recent `/refine` prompt
- Ctrl+D: Exit when input is empty (prints transcript), offering to save an unsaved conversation (press it again to save); otherwise [Del]
- Ctrl+C: Exit without saving (no transcript); press twice if the conversation is unsaved
- Ctrl+P: Open the command palette: type to search all commands and settings, Enter=Run, Esc or Ctrl+P=Close
- Alt+Up/Down: Select a message, yours or a reply, and step through them
- Ctrl+X, then a key: Run a command such as copying the last reply (see below)
- Ctrl+B: Select code blocks (copy `c`, save `s`)
- Ctrl+L: Clear status message
- Ctrl+O: Inspect tool calls/results (Esc=Close, Tab=Toggle request/response, D=Decode, C=Copy payload, S=Save attachments)
- Tab: Switch focus between transcript, thinking panel (if it is open) and input (`›` marks the active area, `·` the inactive) unless the current input starts with `/`, in which case it autocompletes slash commands and `/attach` file names. Tab stays on the transcript while you're in message-select (Alt+Up, or Ctrl+X, then `p` or `r`) or block-select (Ctrl+B) mode until you exit or finish selecting.
- Shift+Tab: Switch focus in the opposite direction
- Ctrl+T: Open in external editor (requires `$EDITOR` to be set)
- In forms, such as questions from MCP servers: Tab/↑/↓=Move, ←/→=Choose, Space=Toggle, Ctrl+S=Send, Ctrl+D=Decline, Ctrl+T=Open text in external editor, Esc=Cancel (asks if there are changes). Text fields have the same editing keys as the input, and ↑/↓ move within a longer text first. Enter goes on to the next field, also in compose mode
- Esc: Interrupt streaming / cancel modes (commands that write to the chat, such as `/help`, also interrupt)
- Arrow keys: Move within the focused area; Up/Down scroll when the transcript or thinking panel is focused
- PageUp/PageDown: Move one page in the focused area
- Home/End: Jump to top/bottom of history, or to the start/end of the line in the input

## Commands After Ctrl+X

Press Ctrl+X, then one of these keys. You can keep Ctrl pressed. If you wait a moment, the keys are shown above the input. Esc cancels.

- `c`, `x`, `v`, `a`: Copy, cut, paste or select all in the input or a form
- `l`: Copy the last reply
- `t`: Copy the transcript
- `k`: Copy the thinking of the current turn
- `p`: Select your messages (Enter=Edit, E=Edit in place, C=Copy, S=Save image(s), Del=Truncate)
- `r`: Select replies, with the same keys
- `m`: Select any message, like Alt+Up

While selecting, `p`, `r` and `m` alone go to the one before, and from the first one back to the last.

## Editing Text

- Ctrl+Left/Right (or Alt): Move by word
- Ctrl+Home/End: Jump to the start/end of the text
- Ctrl+A/Ctrl+E: Jump to the start/end of the visible line
- Ctrl+Backspace/Delete (or Alt), Ctrl+W: Delete a word
- Ctrl+U/Ctrl+K: Delete to the start/end of the line
- Ctrl+Z/Ctrl+Y: Undo/redo, one word at a time while typing
- Shift with any movement key: Select text; typing or deleting replaces the selection
- Ctrl+V or Alt+V: Paste the system clipboard, including images and copied files
- Attached files appear as placeholders such as `[Image #1]`, which can be deleted but not edited
- Ctrl+X, then `c`, `x`, `v` or `a`: Copy, cut, paste or select all

Some terminals keep certain combinations for themselves, or send Ctrl+Backspace as a plain Backspace. Alt+Backspace and Ctrl+W work in most of them.

## Picker Navigation

Windows show their most important keys at the bottom. These work as well where they apply:

- Space: Toggle the selected built-in tool in `/tools`, or MCP server in `/mcp`
- Enter: Apply selection (session only; saves `/tools` choices)
- Alt+Enter or Ctrl+J: Apply selection and save to config
- Del: Remove the default from the selected entry, or delete the selected session
- Type to search, Backspace to change the search
- F2: Edit the selected provider, MCP server, persona or preset, or the key for web searches in `/tools`. In the form, Ctrl+D deletes it
- Ctrl+O: Inspect full details (Esc=Back to picker)
- Esc: Cancel picker
- ↑/↓: Navigate options
- Home/End: Jump to first/last option
- F6: Toggle sort mode
- Type or paste: Filter options

## Tips

- Not all terminals support clickable hyperlinks. Even if yours does, you may need to hold a modifier key like [Ctrl] while clicking.
- Use `/log` to start logging from where you are.
- `/dump` creates a one-off snapshot of the _entire_ conversation so far.
- Use Ctrl+B to copy (`c`) or save (`s`) code blocks.

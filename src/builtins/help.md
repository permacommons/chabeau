# Chabeau Help

Thanks for using Chabeau, a Permacommons project.

Find a bug? Let us know: https://github.com/permacommons/chabeau/issues

## Keys

- Enter: Send message
- Alt+Enter or Ctrl+J: New line in input
- F4: Toggle compose mode (Enter=new line, Alt+Enter=send)
- Ctrl+R: Retry last response
- Ctrl+N: Re-run the most recent `/refine` prompt
- Ctrl+D: Exit when input is empty (prints transcript), offering to save an unsaved conversation; otherwise [Del]
- Ctrl+C: Exit without saving (no transcript); press twice if the conversation is unsaved
- Ctrl+P: Edit previous messages (select mode; C=copy)
- Ctrl+X: Edit assistant messages (select mode; C=copy, S=save image(s) when present)
- Ctrl+B: Select code blocks (copy `c`, save `s`)
- Ctrl+L: Clear status message
- Ctrl+O: Inspect tool calls/results (Esc=Close, Tab=Toggle request/response, D=Decode, C=Copy payload, S=Save attachments)
- Tab: Switch focus between transcript, thinking panel (if it is open) and input (`›` marks the active area, `·` the inactive) unless the current input starts with `/`, in which case it autocompletes slash commands and `/attach` file names. Tab stays on the transcript while you're in message-select (Ctrl+P/Ctrl+X) or block-select (Ctrl+B) mode until you exit or finish selecting.
- Shift+Tab: Switch focus in the opposite direction
- Ctrl+T: Open in external editor (requires `$EDITOR` to be set)
- In forms, such as questions from MCP servers: Tab/↑/↓=Move, ←/→=Choose, Space=Toggle, Ctrl+S=Send, Ctrl+D=Decline, Esc=Cancel
- Esc: Interrupt streaming / cancel modes (commands that write to the chat, such as `/help`, also interrupt)
- Arrow keys: Move within the focused area; Up/Down scroll when the transcript or thinking panel is focused
- PageUp/PageDown: Move one page in the focused area
- Home/End: Jump to top/bottom of history, or to the start/end of the line in the input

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
- Ctrl+G, then a key: `c` copies the selection, `x` cuts it, `v` pastes like Ctrl+V, `a` selects everything. If the transcript or the thinking panel has the focus (Tab), `c` copies all of it.

Some terminals keep certain combinations for themselves, or send Ctrl+Backspace as a plain Backspace. Alt+Backspace and Ctrl+W work in most of them.

## Picker Navigation

- Space: Toggle selected built-in tool in the `/tools` picker
- Enter: Apply selection (session only; saves `/tools` choices)
- Alt+Enter or Ctrl+J: Apply selection and save to config
- Ctrl+O: Inspect full details (Esc=Back to picker)
- Esc: Cancel picker
- ↑/↓ or j/k: Navigate options
- Home/End: Jump to first/last option
- F6: Toggle sort mode
- Type or paste: Filter options

## Tips

- Not all terminals support clickable hyperlinks. Even if yours does, you may need to hold a modifier key like [Ctrl] while clicking.
- Use `/log` to start logging from where you are.
- `/dump` creates a one-off snapshot of the _entire_ conversation so far.
- Use Ctrl+B to copy (`c`) or save (`s`) code blocks.

# Chabeau Wishlist

This file contains features and improvements that would be nice to have in future versions of Chabeau.

Items are removed when completed.

## Features

- Better handling of repeating messages like "Generating..."
  - Deduplicate/compress repeated status lines — [OPEN]
- Lorebook/world info support for character cards — [OPEN]
- Microphone/speaker support? — [OPEN]
- MCP: host a client ID metadata document, since automatic client registration is deprecated — [OPEN]
- MCP: support OAuth clients that have a secret — [OPEN]
- MCP: resume response streams that a 2025-11-25 server closes early (`Last-Event-ID`) — [OPEN]
- MCP: support protocol version 2026-07-28 next to 2025-11-25 — [OPEN]
  - Requests without handshake and sessions, with a fallback for older servers — [OPEN]
  - "Input required" results, including for sampling — [OPEN]
  - `subscriptions/listen` and `ttlMs` for changed lists — [OPEN]
- MCP: let servers ask the user questions (`elicitation/create`) — [OPEN]
- MCP: use server instructions, tool hints such as `readOnlyHint`, and progress notifications — [OPEN]
- MCP: add tests for mcp_list_resources execution across transports — [OPEN]
- MCP: support the tasks extension — [OPEN]

## Code quality

### Low priority

- Centralize help text — [OPEN]
  - Create a small `ui/help.rs` with canonical key-hint strings used by CLI long_about, `/help`, and renderer titles — [OPEN]
- Picker OSC8 state handling — [OPEN]
  - Investigate replacing the temporary clone used to strip link modifiers with a render-time style mask so we reuse the cached transcript buffer and toggle hyperlink styling without allocating new `Line` vectors when pickers open/close.

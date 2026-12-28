# Tools

- [MCP servers](#mcp-servers)
- [Built-in tools](#built-in-tools)
  - [Editing images](#editing-images)
  - [Image options](#image-options)
  - [Viewing images](#viewing-images)
  - [Search services](#search-services)

## MCP servers

- Run `/mcp` to see your servers and whether they are connected. Select "[New MCP server]" to add one, or press `F2` to change or delete the selected one. When you save, Chabeau connects right away and says whether it worked. `Space` turns a server on or off, and `Enter` shows its state, tools, resources, prompts and instructions. In that window, `R` connects again and loads everything anew, and `C` copies it all, including the complete descriptions.
- The form has all settings, including access tokens, which are kept in the system keyring. If a server wants you to sign in, Chabeau opens its page in your browser after you save, and connects when you're done. To use an access token instead, change **Sign-in** in the form. There you can also sign out later.
- `/mcp <server-id> sign-in` signs in again, for example with another account. If a tool needs more permissions than you granted, the error message says so, and this command asks for them. Permissions that you already granted are kept.
- If a server doesn't let Chabeau register itself, a form asks for the ID of an OAuth client that you registered, and for its secret if it has one. If the client only works with a fixed redirect URI, enter its port, such as `8123` for `http://127.0.0.1:8123/oauth/callback`. The secret is stored in your system keyring, and used again when you sign in to the same server.
- A server is either a web address or a command that runs on your computer, with optional arguments and environment variables. For web addresses, you can add request headers in the form, or with `headers = { KEY = "VALUE" }` in `[[mcp_servers]]`.
- Streamable HTTP transport reuses pooled HTTP connections across MCP initialize/list/tool calls for lower request overhead.
- For OAuth-backed MCP HTTP servers, Chabeau refreshes access tokens when they are about to expire or the server rejects them, and then repeats the request. If that fails, sign in again.
- Chabeau supports MCP versions up to 2026-07-28 and finds out which one a server speaks when it connects. `/mcp <server-id>` shows the version in use. To require a certain one, set `protocol_version` in `[[mcp_servers]]`, or **MCP version** in the form.
- `/mcp <server-id>` opens the same window directly. It also says if Chabeau can't check the arguments of a tool because its schema is invalid. Turn a server on or off with `/mcp <server-id> on|off`. To also clear session runtime MCP state, use `/mcp <server-id> forget` instead.
- If several servers have a tool with the same name, the model sees each one with the server's ID in front, such as `docs_search`. Models can use up to 100 tools per server. If a server has more, choose them with **Tools** in the form.
- If a server reports that its tools, resources or prompts changed, Chabeau loads the new list in the background. If a server only says how long its lists are valid, Chabeau loads older ones again when you send a message, without delaying it. A new list of tools means that the provider can't reuse its prompt cache for the next request.
- By default, the model sees the full text of a tool result only during the turn that produced it. After that, longer results are replaced by a short note, and the model can call them up again when needed. Set `tool_payloads = "all"` in `[[mcp_servers]]` to always send a server's results in full, or `tool_payloads = "window"` with `tool_payload_window = <count>` for its most recent ones.
- If a reasoning model calls tools, Chabeau sends its reasoning back with the results so it can pick up where it left off. This works with Anthropic, Google Gemini, OpenRouter, Venice AI, Cerebras and Mistral, and with providers that use the Responses API. Reasoning is kept only until your next message: it is not shown, saved, or sent in later turns.
- Images and other binary files in a tool result are kept as attachments, and the model sees a placeholder with an id. Press Ctrl+O to inspect tool calls and `s` to save the attachments of the one shown.
- Servers can ask your chat model for text while they run a tool ("sampling"). Chabeau asks you first, and tells the model if you decline.
- Servers can also ask you questions while they run a tool ("elicitation"). A form opens, and your answers go only to the server, not to the chat or the log. Move with `Tab` and the arrow keys, choose with `←`/`→` and `Space` (typing finds an option), and send with `Enter` on the last field or with `Ctrl+S`. `Ctrl+D` declines, `Esc` cancels. `/yolo` never answers for you. Don't enter passwords: servers aren't allowed to ask for them in a form.
- Instead of a form, a server can ask you to open a web page, for example to sign in. Chabeau shows the full address, warns about suspicious ones, and opens nothing until you press `O`. `C` copies the link instead.
- While a tool runs, its progress is shown next to the activity indicator, if the server reports it. Tool calls can take as long as they need; press `Esc` to interrupt one. To end calls of a server that take too long, set **Time limit** in the form. The time starts again whenever the server reports progress.
- If a tool requires approval, Chabeau prompts you; use `/yolo <server-id> on|off` for per-server auto-approve.
- Run a prompt that a server offers with `/<server-id>:<prompt>`. Chabeau shows a form for its arguments, unless you give them right away, such as `/weather:forecast city="New York"`.
- Servers can send instructions that explain to the model how to use them. They are added to the system prompt, below everything else in it. `/mcp <server-id>` shows them. To leave them out, change **Instructions** in the form.
- Servers can mark tools as read-only or destructive. The prompt and `/mcp <server-id>` show this. For a read-only tool, `R` allows all tools that this server marks as read-only for the rest of the session, except those you blocked. Chabeau can't check whether the server tells the truth, so nothing is allowed without asking.
- `--disable-mcp` turns MCP off for a session. `--debug-mcp` writes verbose MCP logs to `mcp.log`.

You can also manage servers from the [command line](command-line.md#mcp-servers).

## Built-in tools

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

- **Exa Search (`exa`)** requires no configuration and uses Exa's anonymous public search endpoint.
- **Brave Search (`brave`)** requires an API key. Press `F2` on **Web search** in `/tools` to enter or remove it, or set `BRAVE_SEARCH_API_KEY` (or `BRAVE_API_KEY`). It is kept in the system keyring. Environment variables take precedence over the stored key.

`builtin_web_search` defaults to `service: "auto"`, which uses Brave when an API key is configured and Exa otherwise. The `/tools` detail pane shows which backend auto currently selects under **Current behavior:**.

Global memory is stored as JSON in Chabeau's data directory, at `~/.local/share/chabeau/memory.json` on Linux (or `memory.json` in `CHABEAU_DATA_DIR` when set). Memory values are strings; keys and values are bounded in size. Memories are only accessed through the memory tools, not injected automatically into prompts.

Only enabled tools are advertised to models that support tool calling. If a provider rejects tool calling, Chabeau retries without tools and disables tool calling for that session until you switch models. Built-in tool calls use the same approval prompts, transcript results, Ctrl+O inspection, and save/load behavior as MCP tools. Whenever any tools are active, the model can use `chabeau_instant_recall` to read results of earlier MCP or built-in tool calls again. It returns up to 32,768 characters by default, and the model can change or lift that limit, read a specific range, or search for the passages it needs.

Approval is controlled separately from enablement:

- Enable or disable tools with `/tools`.
- If a built-in tool requires approval, Chabeau prompts you. Use `/yolo tools on|off` to auto-approve all enabled built-in tools for this and future sessions; this setting is independent of per-server MCP `/yolo <server-id>` settings.
- `--disable-tools` turns built-in tools off for a session without changing your saved `/tools` choices. It is independent of `--disable-mcp`.

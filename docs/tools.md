# Tools

- [Permissions](#permissions)
- [MCP servers](#mcp-servers)
- [Built-in tools](#built-in-tools)
  - [Editing images](#editing-images)
  - [Image options](#image-options)
  - [Viewing images](#viewing-images)
  - [Web search](#web-search)
  - [Memory](#memory)
- [What the model sees](#what-the-model-sees)

## Permissions

Chabeau asks you before it runs a tool. To let tools run without asking, use
`/yolo <server-id> on` for an MCP server, or `/yolo tools on` for all built-in tools. This also
applies to future sessions. `off` turns it off again.

If a question is too long for its area, scroll it with `↑`/`↓` or `PageUp`/`PageDown`. Press `Tab`
first to scroll the chat instead.

`Ctrl+O` shows what was sent to each tool and what came back. In that window, `d` switches
to the original JSON and back, and `s` saves images and other files that the tool returned.

Tool calls can take as long as they need. Press `Esc` to interrupt one.

To start without tools once, use `chabeau --disable-tools` for the built-in ones and
`chabeau --disable-mcp` for MCP servers.

## MCP servers

`/mcp` lists your servers and whether they are connected. A server is either a web address or a
command that runs on your computer.

| Key | Action |
| --- | --- |
| `Enter` on "[New MCP server]" | Add a server |
| `Enter` | Show the state, tools, resources, prompts and instructions of a server |
| `Space` | Turn a server on or off |
| `F2` | Change or delete a server |

When you save a server, Chabeau connects right away and says whether it worked. In the window
that `Enter` opens, `R` connects again and loads everything anew, and `C` copies it all, including
the complete descriptions. `/mcp <server-id>` opens the same window directly. Turn a server on or
off with `/mcp <server-id> on` or `off`.

`/mcp <server-id> forget` turns a server off and erases its tool results from the chat, along with
its cached data and your permission choices for this session.

You can also manage servers from the [command line](command-line.md#mcp-servers).

### Model-assisted setup

Enable **Manage MCP servers** in `/tools` and ask the model to help. For example, “Add the MCP
server at https://example.org/mcp and ask me for its access token.” The model can list servers,
check connection status and tool counts, and inspect allowed tools, time limits and instructions
settings. It doesn't get addresses, commands, headers, environment values or raw errors from this tool.

Chabeau asks you to review each change, even with `/yolo`. Check the destination before entering
anything. Local programs run with your permissions. Use `PageUp` and `PageDown` to read long
commands, `Enter` to approve and `Esc` to cancel. Chabeau waits for the connection and any
browser sign-in before giving the model the result. If you cancel sign-in, the server stays
saved. You can finish later with `/mcp <server-id> sign-in`.

The model can propose adding, editing, enabling, disabling or deleting a server and starting
browser sign-in. To change the address or command, use a new ID so the old credentials stay
with their server. Only you can change **Never ask** in `/mcp`.

Keep secrets out of chat. For a private header or environment variable, tell the model its
**name** and type the value in the masked field. Chabeau keeps one such value per server with
your API keys. Only its name goes in `secret_name` in the configuration. Ordinary **Headers**
and **Environment** fields still store plain text. Use `F2` in `/mcp` to update the private
value or to re-enter it after changing the destination, arguments, headers or environment.
Choose a custom header such as `X-API-Key`. Chabeau reserves headers it sets itself, including
`Accept`, `Content-Type` and `MCP-Protocol-Version`. For a bearer token, choose **Access token**.
Use a direct HTTPS address for private headers. HTTP is allowed on `localhost` and loopback
addresses (`127.0.0.0/8` or `[::1]`). Chabeau won't follow redirects with a private header.
The server receives the secret, so only use servers you trust.

### Signing in

If a server wants you to sign in, Chabeau opens its page in your browser after you save, and
connects when you are done. After that, it renews the sign-in by itself. If that fails, sign in
again with `/mcp <server-id> sign-in`. You can also use this command to change the account, or if
an error message says that a tool needs more permissions.

- To use an access token instead, change **Sign-in** in the form. There you can also sign out.
- If a server doesn't let Chabeau identify itself, a form asks for the ID of an OAuth client that you registered, and for its secret if it has one. If the client only works with a fixed redirect URI, enter its port, such as `8123` for `http://127.0.0.1:8123/oauth/callback`.

Tokens and secrets are [kept with your API keys](guide.md#where-your-keys-are-kept).

### Settings

Most settings are in the form. In `config.toml`, they belong to the `[[mcp_servers]]` entry:

| In the form | In the file | Meaning |
| --- | --- | --- |
| **Tools** | `allowed_tools` | The tools that the model may use. Models can use up to 100 per server |
| **Headers** | `headers = { KEY = "VALUE" }` | Request headers, for servers with a web address |
| **Time limit** | `tool_timeout` | Seconds after which a tool call ends. The time starts again whenever the server reports progress |
| **Instructions** | `instructions = false` | Leave out what the server tells the model about its use |
| **Send results** | `tool_payloads` | Which results the model sees in full, see [What the model sees](#what-the-model-sees) |
| **MCP version** | `protocol_version` | Require a certain version of MCP |

Chabeau supports MCP versions up to 2026-07-28 and finds out which one a server speaks.

### What servers can ask

- **Questions:** a form opens. Your answers go only to the server, not to the chat or the log. Send them with `Enter` on the last field or with `Ctrl+S`. `Ctrl+D` declines, and `Esc` cancels. `/yolo` never answers for you. Don't enter passwords: servers aren't allowed to ask for them in a form.
- **To open a web page**, for example to sign in. Chabeau shows the full address, warns about suspicious ones, and opens nothing until you press `O`. `C` copies the link instead.
- **To use your chat model** ("sampling"). Chabeau asks you first, and tells the model if you decline.

### Prompts

Run a prompt that a server offers with `/<server-id>:<prompt>`. Chabeau shows a form for its
arguments, unless you give them right away, such as `/weather:forecast city="New York"`.

### Good to know

- Servers can mark tools as read-only or destructive. Chabeau shows this when it asks you. For a read-only tool, `R` allows all tools that this server marks as read-only for the rest of the session, except those you blocked. Chabeau can't check whether the server tells the truth.
- If several servers have a tool with the same name, the model sees each one with the server's ID in front, such as `docs_search`.
- If a server reports that its tools changed, Chabeau loads the new list. The provider can't reuse its prompt cache for the next request then.
- If something doesn't work, start `chabeau --debug-mcp`. It writes details to `mcp.log` in the current folder, which only you can read. Look through it before you share it.

## Built-in tools

All built-in tools are off at first. In `/tools`, choose with `Space`, save with `Enter`, or cancel
with `Esc`. `Ctrl+O` shows what the model is told about a tool.

- **Read file** reads a text file, or some of its lines.
- **Write text** creates a text file, adds to it, or replaces text in it.
- **Execute command** runs shell commands in the current folder. **This is dangerous**, because they have the same rights as you. Chabeau warns you at the start if this tool is on, and also if commands run without asking. A command is stopped after two minutes, unless the model sets another limit, which you see when it asks. `Esc` stops it right away.
- **Fetch URL** gets a web page or another text from the web.
- **Web search** finds web pages, see [Web search](#web-search).
- **Manage MCP servers** lets a model [help configure servers](#model-assisted-setup) (`manage_mcp`).
- **Models** lists the models of your provider.
- **Run prompt** sends a prompt to another model, which can also create images. It doesn't see your chat and can't use tools. This may cost money.
- **View image** lets the model look at images in the chat, see [Viewing images](#viewing-images).
- **Read memory** and **Write memory** keep notes across chats, see [Memory](#memory).

Three **permission scopes** at the top of the list extend what these tools can do. They don't turn
any tool on:

- **Allow cross-provider access** lets **Models** and **Run prompt** use your other providers as well.
- **Allow interactive commands** lets **Execute command** hand over the terminal to a command, so that you can type in it. `sudo` and `ssh` need this, for example. This works on Linux and macOS.
- **Allow local addresses** lets **Fetch URL** open addresses on your computer and your network, for example a web server that you are developing. When this is off, it refuses them, and also blocks redirects from public sites to them. This only limits **Fetch URL**: commands that you allow can still open any address.

Chabeau remembers your choices in `config.toml`:

```toml
[builtin_tools]
enabled = ["read_file", "fetch_url"]
yolo = false
cross_provider_access = false
allow_interactive_commands = false
allow_local_addresses = false
```

**Fetch URL** tells websites the name, version and web address of Chabeau. To send something
else, set `fetch_user_agent` there. An empty text sends nothing, which some sites refuse,
including Wikipedia.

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

### Web search

The search uses Brave Search if you have entered a key, and otherwise Exa, which needs no key but
limits how much you can search. `/tools` shows which one is in use.

To enter or remove a key for Brave Search, press `F2` on **Web search** in `/tools`. It is
[kept with your other keys](guide.md#where-your-keys-are-kept). You can also set `BRAVE_SEARCH_API_KEY` or `BRAVE_API_KEY`, which take
precedence.

### Memory

The model decides what to write down and when to read it again. Memories are not added to chats
automatically. They are kept in the file `memory.json` in the folder of your
[saved chats](guide.md#saved-chats), one level above `sessions`.

## What the model sees

By default, the model only sees the full text of a tool result during the turn that produced it.
After that, longer results are replaced by a short note, which saves tokens. The model can call
them up again when needed, with a tool named `chabeau_instant_recall`.

To send more of the results of an MCP server again with each message, set `tool_payloads` in its
`[[mcp_servers]]` entry:

- `"turn"` sends those of the current turn. This is the default.
- `"window"` also sends the most recent ones. `tool_payload_window` says how many (5 if not set).
- `"all"` always sends all of them.

Images and other files are kept with the chat, and the model only gets a note about each.

If a model reasons before it calls a tool, Chabeau sends the reasoning back together with the
result, so that the model can continue from there. This works with Anthropic, Google Gemini,
OpenRouter, Venice AI, Cerebras and Mistral, and with providers that use the Responses API. It is
only done until your next message.

If a provider says that a model can't use tools, Chabeau continues without them until you choose
another model.

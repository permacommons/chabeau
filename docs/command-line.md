# Command Line Reference

You don't need any of these commands to set up or use Chabeau: start it with `chabeau`, and
do the rest inside. They are for scripts, for starting with certain settings, and for those
who prefer a shell. `chabeau --help` and `chabeau <command> --help` list all options.

- [Starting Chabeau](#starting-chabeau)
- [Single questions: `say`](#single-questions-say)
- [Providers](#providers)
- [Settings: `set` and `unset`](#settings-set-and-unset)
- [MCP servers](#mcp-servers)
- [Characters, themes and services](#characters-themes-and-services)
- [Environment variables](#environment-variables)

## Starting Chabeau

```bash
chabeau                              # Start with your defaults
chabeau --provider openai            # Use a certain provider
chabeau --model gpt-5                # Use a certain model
chabeau -c hypatia                   # Chat with a character, by name or file
chabeau --persona developer          # Use a persona
chabeau --preset focus               # Use a preset
chabeau --attach report.pdf          # Attach a file to your first message
chabeau --log conversation.log       # Log the conversation from the start
chabeau resume                       # Pick a saved session to continue
chabeau --session <session-id>       # Continue a certain saved session
chabeau --disable-mcp                # Start without MCP servers
chabeau --disable-tools              # Start without built-in tools
chabeau --debug-mcp                  # Write verbose MCP logs to mcp.log
```

`--attach` also works with `resume`, and can be repeated.

Without a value, some options list what there is:

```bash
chabeau -p                           # List providers and whether they have a key
chabeau -m                           # List available models
chabeau -p openrouter -m             # List the models of a provider
chabeau -c                           # List characters and where they are stored
```

## Single questions: `say`

For quick, one-off questions without launching the full TUI, use the `say` command:

```bash
chabeau say "What is the capital of France?"
```

This command sends a single-turn message to the configured model, streams the response directly to your terminal, and exits. It respects your markdown settings, emits OSC8 hyperlinks when your terminal supports them, and uses a monochrome theme for clean, readable output. Image responses are printed as descriptive `[Image ...]` captions instead of terminal graphics. Image-generation models are not supported in `say` mode yet.

To ask about a file, attach it with `--attach` (or `-a`), once for each file:

```bash
chabeau say -a report.pdf -a chart.png "Do these agree?"
```

See [Attaching Files](../README.md#attaching-files) for the supported types.

MCP and built-in tools are disabled in `chabeau say` mode.

When you omit the prompt argument, `chabeau say` will read from piped or redirected stdin (trimming trailing whitespace) before showing the usage message, so `cat prompt.txt | chabeau say` works as expected.

When stdout is redirected to a file or piped into another program, Chabeau automatically falls back to a plain-text streaming mode. This mode skips OSC8 hyperlinks and cursor control so captured output stays free of escape codes.

If you have multiple providers configured but no default set, Chabeau will prompt you to specify a provider with the `-p` flag. The `-p` and other global flags can be placed before or after the prompt.

## Providers

```bash
chabeau provider list
chabeau provider add                 # Add a key for a built-in provider, or another provider
chabeau provider add poe             # Add a key for a certain built-in provider
chabeau provider add my-provider     # Add another provider with this ID
chabeau provider add -a              # Also ask for the authentication and API protocol
chabeau provider edit <provider-id>
chabeau provider remove <provider-id>  # Remove a provider, or the key of a built-in one
chabeau provider token list
chabeau provider token add <provider-id>     # Store or replace a key
chabeau provider token remove <provider-id>
```

To use environment variables instead of stored keys:

```bash
export OPENAI_API_KEY="your-api-key-here"
export OPENAI_BASE_URL="https://api.openai.com/v1"  # Optional
chabeau --env     # Force using env vars even if providers are configured
```

Without `--env`, they are used only if no providers are configured. Their values can make
their way into shell histories or other places they shouldn't, so using the keyring is
generally advisable.

## Settings: `set` and `unset`

`chabeau set` handles **scalar values and selection defaults** — anything that's a single value or a provider/model mapping. Run `chabeau set` with no arguments to print the current configuration and see which values are explicitly set versus inherited defaults.

```bash
chabeau set                                              # Show all settings
chabeau set default-provider openai                      # Provider selection
chabeau set theme dracula                                # Theme selection
chabeau set default-model openai gpt-4o                  # Default model per provider
chabeau set default-character openai gpt-4 hypatia       # Default character per provider/model
chabeau set default-persona anthropic claude-3 developer  # Default persona per provider/model
chabeau set default-preset openai gpt-4o short           # Default preset per provider/model
chabeau set default-effort openai gpt-5 high             # Default reasoning effort per provider/model
chabeau set markdown off                                 # Toggle markdown rendering
chabeau set syntax off                                   # Toggle syntax highlighting
chabeau set builtin-presets off                          # Toggle built-in presets
chabeau set refine-prefix "REVISE:"                      # Custom refine trigger
chabeau set refine-instructions "Custom instructions"    # Custom refine system prompt
chabeau set mcp agpedia off                              # Enable/disable an MCP server
chabeau set mcp agpedia yolo on                          # Toggle auto-approve for a server
```

Every `set` key has a matching `unset` to clear the value:

```bash
chabeau unset default-provider
chabeau unset default-model openai                       # Provider-keyed: pass the provider
chabeau unset default-character "openai gpt-4"           # Provider/model-keyed: quote both
chabeau unset markdown                                   # Reverts to default (on)
chabeau unset mcp agpedia                                # Reverts to default (on)
chabeau unset mcp "agpedia yolo"                         # Reverts to default (off)
```

`chabeau set thinking-panel on` shows the [thinking panel](../README.md#thinking) when
Chabeau starts. For settings with more than one value, see
[Configuration](configuration.md).

## MCP servers

```bash
chabeau mcp list
chabeau mcp add                      # Add a server; only asks what is necessary
chabeau mcp add -a                   # Also ask for optional settings
chabeau mcp edit <server-id>         # With -a, includes the optional settings
chabeau mcp remove <server-id>
chabeau mcp token list [server-id]   # Access tokens
chabeau mcp token add <server-id>
chabeau mcp token remove <server-id>
chabeau mcp oauth list [server-id]   # Sign-ins with the browser
chabeau mcp oauth add <server-id>
chabeau mcp oauth remove <server-id> # Sign out
```

`chabeau mcp add` finds out whether a server wants you to sign in, and opens your browser
if it does. If the server doesn't let Chabeau register itself, `chabeau mcp oauth add` asks
for the ID of an OAuth client that you registered; with `-a`, it always asks. Choose a fixed
port with `--port`, and ask for more permissions with `--scope "files:write"`. A running
Chabeau also uses new sign-ins, without a restart.

## Characters, themes and services

```bash
chabeau import path/to/character.json       # Import a character card (JSON or PNG)
chabeau import character.json --force       # Replace an existing card
chabeau themes                              # List themes (built-in and custom)
chabeau service list                        # Show search services and whether they have a key
chabeau service add brave                   # Store a key for Brave Search
chabeau service remove brave
```

## Environment variables

| Variable | Meaning |
| --- | --- |
| `OPENAI_API_KEY`, `OPENAI_BASE_URL` | Provider to use without stored keys, see [Providers](#providers) |
| `BRAVE_SEARCH_API_KEY` or `BRAVE_API_KEY` | Key for Brave Search. It takes precedence over a stored one |
| `CHABEAU_CONFIG_DIR` | Directory for `config.toml` and character cards |
| `CHABEAU_DATA_DIR` | Directory for saved sessions and the memory of tools |
| `CHABEAU_COLOR` | `truecolor`, `256` or `16`, see [Color support](configuration.md#color-support) |
| `CHABEAU_IMAGE_PROTOCOL` | How to show images, see [Images in the terminal](configuration.md#images-in-the-terminal) |
| `EDITOR` | Editor to open with Ctrl+T, see [External editor](../README.md#external-editor) |

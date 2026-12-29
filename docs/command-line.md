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
chabeau --debug-mcp                  # Write details about MCP to mcp.log in the current folder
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

`say` sends one question, prints the answer and exits:

```bash
chabeau say "What is the capital of France?"
```

It uses your default provider and model. If you have several providers and no default, choose one
with `-p`. The `-p` and `-m` options can be before or after the question. Tools and image models
don't work with `say`.

To ask about a file, attach it with `--attach` (or `-a`), once for each file:

```bash
chabeau say -a report.pdf -a chart.png "Do these agree?"
```

See [Attaching files](guide.md#attaching-files) for the supported types.

It also works with other programs. Without a question, `say` reads one from its input. If you
redirect the answer, it is plain text without control characters:

```bash
cat question.txt | chabeau say > answer.txt
```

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

Without `--env`, they are used only if no providers are configured. Prefer the keyring if you
can, because keys that you type in a shell often end up in its history.

## Settings: `set` and `unset`

`chabeau set` changes a setting, and `chabeau unset` returns it to its default. Without anything
else, `chabeau set` shows the current settings.

```bash
chabeau set                                              # Show all settings
chabeau set default-provider openai                      # Default provider
chabeau set theme dracula                                # Theme
chabeau set default-model openai gpt-4o                  # Default model of a provider
chabeau set default-character openai gpt-4 hypatia       # Default character for a model
chabeau set default-persona anthropic claude-3 developer  # Default persona for a model
chabeau set default-preset openai gpt-4o short           # Default preset for a model
chabeau set default-effort openai gpt-5 high             # Default reasoning effort for a model
chabeau set markdown off                                 # Formatted text
chabeau set syntax off                                   # Highlighted code
chabeau set builtin-presets off                          # Presets that come with Chabeau
chabeau set thinking-panel on                            # Panel with the model's thinking
chabeau set refine-prefix "REVISE:"                      # What marks a /refine request for the model
chabeau set refine-instructions "Custom instructions"    # What the model is told about it
chabeau set mcp agpedia off                              # Turn an MCP server on or off
chabeau set mcp agpedia yolo on                          # Let its tools run without asking
```

```bash
chabeau unset default-provider
chabeau unset default-model openai                       # Name the provider
chabeau unset default-character "openai gpt-4"           # Name both, in quotes
chabeau unset markdown                                   # Back to the default (on)
chabeau unset mcp agpedia                                # Back to the default (on)
chabeau unset mcp "agpedia yolo"                         # Back to the default (off)
```

Settings that consist of several values, such as personas and themes, are explained in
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
| `EDITOR` | Editor to open with Ctrl+T, see [External editor](guide.md#external-editor) |

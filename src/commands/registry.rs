use super::CommandResult;
use crate::app::App;
use std::collections::HashMap;
use std::fmt;
use std::sync::LazyLock;

/// Function pointer used by the registry to invoke a command implementation.
///
/// Command handlers receive the shared [`App`] state plus the parsed
/// [`CommandInvocation`].
pub type CommandHandler = fn(&mut App, CommandInvocation<'_>) -> CommandResult;

/// One usage line that can be surfaced in command help.
pub struct CommandUsage {
    pub syntax: &'static str,
    pub description: &'static str,
}

/// Metadata describing a single slash command.
pub struct Command {
    pub name: &'static str,
    pub usages: &'static [CommandUsage],
    pub extra_help: &'static [&'static str],
    pub handler: CommandHandler,
}

/// Parsed view of a command input string, produced by `CommandRegistry::dispatch`.
///
/// An invocation carries the original input (sans leading slash), the arguments as
/// contiguous text, and a cached token list for handlers that prefer positional
/// access.
pub struct CommandInvocation<'a> {
    pub command: &'static Command,
    pub input: &'a str,
    args: &'a str,
    tokens: Vec<&'a str>,
}

impl<'a> fmt::Debug for CommandInvocation<'a> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CommandInvocation")
            .field("command", &self.command.name)
            .field("input", &self.input)
            .field("args", &self.args)
            .field("tokens", &self.tokens)
            .finish()
    }
}

impl<'a> CommandInvocation<'a> {
    /// Returns the raw argument substring after the command name.
    pub fn args_text(&self) -> &'a str {
        self.args
    }

    #[cfg(test)]
    pub fn new_for_test(
        command: &'static Command,
        input: &'a str,
        args: &'a str,
        tokens: Vec<&'a str>,
    ) -> Self {
        Self {
            command,
            input,
            args,
            tokens,
        }
    }

    #[cfg(test)]
    /// Returns an iterator over whitespace-delimited argument tokens.
    pub fn args_iter(&'a self) -> impl Iterator<Item = &'a str> + 'a {
        self.tokens.iter().copied()
    }

    /// Returns the number of whitespace-delimited tokens in the invocation.
    pub fn args_len(&self) -> usize {
        self.tokens.len()
    }

    /// Returns the `index`th argument token if it exists.
    pub fn arg(&self, index: usize) -> Option<&'a str> {
        self.tokens.get(index).copied()
    }

    /// Maps the first argument onto a toggle intent. If no argument is provided
    /// the command toggles its state; otherwise the handler must pass a known
    /// literal such as `on`, `off`, or `toggle`.
    pub fn toggle_action(&self) -> Result<ToggleAction, ToggleError<'a>> {
        match self.arg(0) {
            None => Ok(ToggleAction::Toggle),
            Some(arg) if arg.eq_ignore_ascii_case("toggle") => Ok(ToggleAction::Toggle),
            Some(arg) if arg.eq_ignore_ascii_case("on") => Ok(ToggleAction::Enable),
            Some(arg) if arg.eq_ignore_ascii_case("off") => Ok(ToggleAction::Disable),
            Some(arg) => Err(ToggleError::InvalidValue(arg)),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ToggleAction {
    Enable,
    Disable,
    Toggle,
}

impl ToggleAction {
    pub fn apply(self, current: bool) -> bool {
        match self {
            ToggleAction::Enable => true,
            ToggleAction::Disable => false,
            ToggleAction::Toggle => !current,
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum ToggleError<'a> {
    InvalidValue(&'a str),
}

#[derive(Debug)]
/// Result of attempting to dispatch an input string through the registry.
pub enum DispatchOutcome<'a> {
    Invocation(CommandInvocation<'a>),
    NotACommand,
    UnknownCommand,
}

/// Central registry that owns the statically-defined command table and handles
/// parsing/dispatch.
pub struct CommandRegistry {
    commands: &'static [Command],
    lookup: HashMap<String, usize>,
}

impl CommandRegistry {
    /// Builds a registry for the statically-declared command table.
    pub fn new() -> Self {
        let mut lookup = HashMap::new();
        for (index, command) in COMMANDS.iter().enumerate() {
            lookup.insert(command.name.to_ascii_lowercase(), index);
        }
        Self {
            commands: COMMANDS,
            lookup,
        }
    }

    /// Returns every command known to the registry.
    pub fn all(&self) -> &'static [Command] {
        self.commands
    }

    /// Looks up a command by name using case-insensitive matching.
    pub fn find(&self, name: &str) -> Option<&'static Command> {
        let key = name.to_ascii_lowercase();
        self.lookup
            .get(&key)
            .and_then(|index| self.commands.get(*index))
    }

    /// Returns commands whose names share the provided prefix (case-insensitive).
    pub fn matching(&self, prefix: &str) -> Vec<&'static Command> {
        let lower_prefix = prefix.to_ascii_lowercase();
        self.commands
            .iter()
            .filter(|command| {
                if lower_prefix.is_empty() {
                    true
                } else {
                    command.name.to_ascii_lowercase().starts_with(&lower_prefix)
                }
            })
            .collect()
    }

    /// Parses an input line once, splitting the command name from its arguments.
    ///
    /// Handlers receive a [`CommandInvocation`] that exposes cached argument
    /// tokens, allowing them to focus on business logic instead of parsing.
    pub fn dispatch<'a>(&'static self, input: &'a str) -> DispatchOutcome<'a> {
        let trimmed = input.trim();
        if !trimmed.starts_with('/') {
            return DispatchOutcome::NotACommand;
        }

        let body = trimmed[1..].trim();
        if body.is_empty() {
            return DispatchOutcome::UnknownCommand;
        }

        let (name, args) = match body.split_once(char::is_whitespace) {
            Some((name, rest)) => (name, rest.trim()),
            None => (body, ""),
        };

        let command = match self.find(name) {
            Some(cmd) => cmd,
            None => return DispatchOutcome::UnknownCommand,
        };

        let tokens: Vec<&'a str> = if args.is_empty() {
            Vec::new()
        } else {
            args.split_whitespace().collect()
        };

        DispatchOutcome::Invocation(CommandInvocation {
            command,
            input: trimmed,
            args,
            tokens,
        })
    }
}

static REGISTRY: LazyLock<CommandRegistry> = LazyLock::new(CommandRegistry::new);

/// Provides read-only access to the registered command metadata.
pub fn all_commands() -> &'static [Command] {
    REGISTRY.all()
}

#[cfg(test)]
pub fn find_command(name: &str) -> Option<&'static Command> {
    REGISTRY.find(name)
}

/// Length of the literal part of a slash command in a hint. For example,
/// "/compact show|edit|undo" matches "/compact show" in "/compact show to review".
pub(crate) fn hint_command_len(text: &str) -> usize {
    let Some(tail) = text.strip_prefix('/') else {
        return 0;
    };
    let end =
        |c: char| c.is_whitespace() || matches!(c, '.' | ',' | ';' | ':' | ')' | '!' | '?' | '…');
    let name = tail.split(end).next().unwrap_or_default();
    let Some(command) = REGISTRY.find(name) else {
        return 0;
    };
    let head = name.len() + 1;
    command
        .usages
        .iter()
        .map(|usage| {
            let mut len = head;
            for argument in usage.syntax.split_whitespace().skip(1) {
                if argument.starts_with(['<', '[']) {
                    break;
                }
                let Some(rest) = text[len..].strip_prefix(' ') else {
                    break;
                };
                let word = rest.split(end).next().unwrap_or_default();
                if !argument.split('|').any(|choice| choice == word) {
                    break;
                }
                len += 1 + word.len();
            }
            len
        })
        .max()
        .unwrap_or(head)
}

/// Returns commands whose names share the provided prefix.
pub fn matching_commands(prefix: &str) -> Vec<&'static Command> {
    REGISTRY.matching(prefix)
}

/// Exposes the lazily-initialised registry singleton for direct queries.
pub fn registry() -> &'static CommandRegistry {
    &REGISTRY
}

const COMMANDS: &[Command] = &[
    Command {
        name: "help",
        usages: &[CommandUsage {
            syntax: "/help",
            description: "Show available commands and usage information.",
        }],
        extra_help: &[],
        handler: super::handlers::core::handle_help,
    },
    Command {
        name: "clear",
        usages: &[CommandUsage {
            syntax: "/clear",
            description: "Clear the conversation transcript.",
        }],
        extra_help: &[],
        handler: super::handlers::core::handle_clear,
    },
    Command {
        name: "mcp",
        usages: &[
            CommandUsage {
                syntax: "/mcp",
                description: "Pick an MCP server to see its tools, or add, change or delete one.",
            },
            CommandUsage {
                syntax: "/mcp <server-id>",
                description: "Show the tools, resources, prompts and instructions of an MCP server.",
            },
            CommandUsage {
                syntax: "/mcp <server-id> on",
                description: "Enable an MCP server and persist to config.toml.",
            },
            CommandUsage {
                syntax: "/mcp <server-id> off",
                description: "Disable an MCP server and persist to config.toml.",
            },
            CommandUsage {
                syntax: "/mcp <server-id> sign-in",
                description: "Sign in to an MCP server with your browser.",
            },
            CommandUsage {
                syntax: "/mcp <server-id> forget",
                description: "Disable an MCP server and erase its tool results from the conversation, along with its cached data and your permission choices for this session.",
            },
        ],
        extra_help: &[],
        handler: super::handlers::mcp::handle_mcp,
    },
    Command {
        name: "tools",
        usages: &[CommandUsage {
            syntax: "/tools",
            description: "Open a checkbox picker to enable or disable built-in tools.",
        }],
        extra_help: &[],
        handler: super::handlers::config::handle_tools,
    },
    Command {
        name: "yolo",
        usages: &[
            CommandUsage {
                syntax: "/yolo <server-id>",
                description: "Show MCP YOLO mode for a server.",
            },
            CommandUsage {
                syntax: "/yolo <server-id> on",
                description: "Enable MCP YOLO mode for a server.",
            },
            CommandUsage {
                syntax: "/yolo <server-id> off",
                description: "Disable MCP YOLO mode for a server.",
            },
            CommandUsage {
                syntax: "/yolo tools",
                description: "Show YOLO mode for built-in tools.",
            },
            CommandUsage {
                syntax: "/yolo tools on|off",
                description: "Enable or disable YOLO mode for built-in tools.",
            },
        ],
        extra_help: &[],
        handler: super::handlers::mcp::handle_yolo,
    },
    Command {
        name: "log",
        usages: &[CommandUsage {
            syntax: "/log [filename]",
            description:
                "Enable logging to a file, or toggle pause/resume when no filename is provided.",
        }],
        extra_help: &[],
        handler: super::handlers::io::handle_log,
    },
    Command {
        name: "copy",
        usages: &[CommandUsage {
            syntax: "/copy",
            description: "Copy the latest reply to the clipboard, with its Markdown formatting.",
        }],
        extra_help: &[],
        handler: super::handlers::io::handle_copy,
    },
    Command {
        name: "dump",
        usages: &[CommandUsage {
            syntax: "/dump [filename]",
            description:
                "Dump the full conversation to a file (default: `chabeau-log-YYYY-MM-DD.txt`).",
        }],
        extra_help: &[],
        handler: super::handlers::io::handle_dump,
    },
    Command {
        name: "theme",
        usages: &[
            CommandUsage {
                syntax: "/theme",
                description:
                    "Pick a theme (built-in or custom) with filtering and sorting options.",
            },
            CommandUsage {
                syntax: "/theme <id>",
                description: "Apply a theme by id and persist the selection to config.",
            },
        ],
        extra_help: &[],
        handler: super::handlers::config::handle_theme,
    },
    Command {
        name: "model",
        usages: &[
            CommandUsage {
                syntax: "/model",
                description:
                    "Pick a model from the current provider with filtering, sorting, and metadata.",
            },
            CommandUsage {
                syntax: "/model <id>",
                description: "Switch to the specified model for this session only.",
            },
        ],
        extra_help: &[],
        handler: super::handlers::config::handle_model,
    },
    Command {
        name: "provider",
        usages: &[
            CommandUsage {
                syntax: "/provider",
                description: "Pick a provider with filtering and sorting.",
            },
            CommandUsage {
                syntax: "/provider <id>",
                description: "Switch to the specified provider for this session only.",
            },
        ],
        extra_help: &[],
        handler: super::handlers::config::handle_provider,
    },
    Command {
        name: "markdown",
        usages: &[CommandUsage {
            syntax: "/markdown [on|off|toggle]",
            description: "Toggle Markdown rendering and persist the preference to config.",
        }],
        extra_help: &[],
        handler: super::handlers::config::handle_markdown,
    },
    Command {
        name: "syntax",
        usages: &[CommandUsage {
            syntax: "/syntax [on|off|toggle]",
            description: "Toggle code syntax highlighting and persist the preference to config.",
        }],
        extra_help: &[],
        handler: super::handlers::config::handle_syntax,
    },
    Command {
        name: "thinking",
        usages: &[CommandUsage {
            syntax: "/thinking [on|off|toggle]",
            description: "Toggle the panel with the model's thinking and persist the preference to config.",
        }],
        extra_help: &[],
        handler: super::handlers::config::handle_thinking,
    },
    Command {
        name: "compact",
        usages: &[
            CommandUsage {
                syntax: "/compact [guidance]",
                description: "Summarize earlier turns with the current model, keeping the last three.",
            },
            CommandUsage {
                syntax: "/compact show|edit|undo",
                description: "Inspect, revise or undo the latest summary.",
            },
        ],
        extra_help: &[],
        handler: super::compact::handle,
    },
    Command {
        name: "usage",
        usages: &[CommandUsage {
            syntax: "/usage",
            description: "Show how full the context is, and the tokens used since Chabeau started.",
        }],
        extra_help: &[],
        handler: super::handlers::core::handle_usage,
    },
    Command {
        name: "character",
        usages: &[
            CommandUsage {
                syntax: "/character",
                description:
                    "Pick a character card from available cards with filtering and sorting.",
            },
            CommandUsage {
                syntax: "/character <name>",
                description: "Load the specified character card for this session.",
            },
            CommandUsage {
                syntax: "/character off",
                description: "Chat without a character.",
            },
        ],
        extra_help: &[],
        handler: super::handlers::config::handle_character,
    },
    Command {
        name: "persona",
        usages: &[
            CommandUsage {
                syntax: "/persona",
                description: "Pick a persona from available personas with filtering and sorting.",
            },
            CommandUsage {
                syntax: "/persona <id>",
                description: "Activate the specified persona for this session.",
            },
            CommandUsage {
                syntax: "/persona off",
                description: "Stop using a persona.",
            },
        ],
        extra_help: &[],
        handler: super::handlers::config::handle_persona,
    },
    Command {
        name: "preset",
        usages: &[
            CommandUsage {
                syntax: "/preset",
                description: "Pick a preset from available presets with filtering and sorting.",
            },
            CommandUsage {
                syntax: "/preset <id>",
                description: "Activate the specified preset for this session.",
            },
            CommandUsage {
                syntax: "/preset off",
                description: "Stop using a preset.",
            },
        ],
        extra_help: &[],
        handler: super::handlers::config::handle_preset,
    },
    Command {
        name: "effort",
        usages: &[
            CommandUsage {
                syntax: "/effort",
                description: "Pick how much the current model reasons before it answers.",
            },
            CommandUsage {
                syntax: "/effort <level>",
                description:
                    "Set the level for this session, such as `low` or `high`, or `default` to leave it to the provider.",
            },
        ],
        extra_help: &[],
        handler: super::handlers::config::handle_effort,
    },
    Command {
        name: "attach",
        usages: &[CommandUsage {
            syntax: "/attach <file> [<file>...]",
            description:
                "Attach images, PDFs, audio, video or text files to your next message. Tab completes file names.",
        }],
        extra_help: &[],
        handler: super::handlers::attach::handle_attach,
    },
    Command {
        name: "refine",
        usages: &[CommandUsage {
            syntax: "/refine <prompt>",
            description: "Refine the previous response with new instructions.",
        }],
        extra_help: &[],
        handler: super::refine::handle_refine,
    },
    Command {
        name: "save",
        usages: &[CommandUsage {
            syntax: "/save [name]",
            description:
                "Save the current conversation as a session (optionally with a custom name).",
        }],
        extra_help: &[],
        handler: super::handlers::session::handle_save,
    },
    Command {
        name: "load",
        usages: &[
            CommandUsage {
                syntax: "/load",
                description: "Browse and load a saved session (opens a picker).",
            },
            CommandUsage {
                syntax: "/load <session-id>",
                description: "Load a saved session by its ID.",
            },
        ],
        extra_help: &[],
        handler: super::handlers::session::handle_load,
    },
    Command {
        name: "sessions",
        usages: &[CommandUsage {
            syntax: "/sessions",
            description: "Browse saved sessions to load or delete one.",
        }],
        extra_help: &[],
        handler: super::handlers::session::handle_sessions,
    },
];

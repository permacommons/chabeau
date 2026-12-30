//! Command-line interface parsing and handling
//!
//! This module handles parsing command-line arguments and executing the appropriate commands.

pub mod character_list;
mod closed_output;
mod mcp;
pub mod model_list;
mod prompts;
mod provider;
pub mod provider_list;
pub mod say;
mod service;
pub mod settings;
pub mod theme_list;

use std::error::Error;
use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use clap::{Parser, Subcommand};

// Import specific items we need
use crate::character::CharacterService;
use crate::chat_loop::run_chat;
use crate::cli::character_list::list_characters;
use crate::cli::mcp::handle_mcp_command;
use crate::cli::model_list::list_models;
use crate::cli::provider::handle_provider_command;
use crate::cli::provider_list::list_providers;
use crate::cli::service::handle_service_command;
use crate::cli::settings::{SetContext, SettingRegistry};
use crate::cli::theme_list::list_themes;
use crate::core::builtin_providers::find_builtin_provider;
use crate::core::config::data::Config;
use crate::core::keyring::known_problem;
use crate::core::persona::PersonaManager;
use crate::core::user_attachments::LoadedFile;
use tracing_subscriber::EnvFilter;

#[cfg(test)]
use crate::ui::builtin_themes::find_builtin_theme;

/// The kind of build, given what `git describe` said, if anything.
fn build_type(git_describe: Option<&str>) -> &'static str {
    match git_describe {
        None => "Distribution build",
        // Commits after the tag and local changes are added with a hyphen.
        Some(tag) if tag.starts_with('v') && !tag.contains('-') => "Release build",
        Some(_) => "Development build",
    }
}

fn build_time(seconds: &str) -> Option<String> {
    let time = chrono::DateTime::from_timestamp(seconds.parse().ok()?, 0)?;
    Some(time.to_rfc3339_opts(chrono::SecondsFormat::Secs, true))
}

/// Prints the version and the details that `build.rs` collected.
fn print_version_info() {
    println!("chabeau {}", env!("CARGO_PKG_VERSION"));

    let git_describe = option_env!("CHABEAU_BUILD_DESCRIBE");
    println!("{}", build_type(git_describe));
    if let Some(commit) = option_env!("CHABEAU_BUILD_COMMIT") {
        println!("Git commit: {}", &commit[..7.min(commit.len())]);
    }
    if let Some(branch) = option_env!("CHABEAU_BUILD_BRANCH") {
        println!("Git branch: {branch}");
    }
    if let Some(describe) = git_describe {
        println!("Git describe: {describe}");
    }

    if let Some(time) = option_env!("CHABEAU_BUILD_TIME").and_then(build_time) {
        println!("Build timestamp: {time}");
    }
    let or_unknown = |value: Option<&'static str>| value.unwrap_or("unknown");
    println!(
        "Rust version: {}",
        or_unknown(option_env!("CHABEAU_BUILD_RUSTC"))
    );
    println!(
        "Target triple: {}",
        or_unknown(option_env!("CHABEAU_BUILD_TARGET"))
    );
    println!(
        "Build profile: {}",
        if cfg!(debug_assertions) {
            "debug"
        } else {
            "release"
        }
    );

    println!();
    println!("Chabeau is a Permacommons project and free forever.");
    println!("See https://permacommons.org/ for more information.");
}

// Unified help text used for both short and long help
// Uses LazyLock to compute the cards directory path at runtime
static HELP_ABOUT: LazyLock<String> = LazyLock::new(|| {
    let cards_dir =
        crate::core::config::data::path_display(crate::character::loader::get_cards_dir());
    format!(
        "Chabeau is a full-screen terminal chat interface for OpenAI‑compatible APIs.\n\n\
Authentication:\n\
  Start 'chabeau' to add a provider and its API key, or use 'chabeau provider add'.\n\n\
For one-off use, you can set environment variables (used only if no providers are configured, or with --env):\n\
  OPENAI_API_KEY    API key\n\
  OPENAI_BASE_URL   Base URL (default: https://api.openai.com/v1)\n\n\
Then run 'chabeau --env' (or just 'chabeau' if you have no configured providers).\n\n\
To select providers (e.g., Anthropic, OpenAI) and their models:\n\
  • If only one provider is configured, Chabeau will use it.\n\
  • Otherwise, it will ask you to select the provider.\n\
  • It will then give you a choice of models.\n\n\
Character cards:\n\
  • Import character cards with '/character', or with 'chabeau import <file.json|file.png>'.\n\
  • Use '-c [CHARACTER]' to start a chat with a specific character:\n\
    - By name: '-c alice' (looks in {cards_dir})\n\
    - By path: '-c ./alice.json' or '-c /path/to/alice.json'\n\
  • Inside the TUI, type '/character' to select a character.\n\n\
  Tips:\n\
  • To make a choice the default, select it with [Alt+Enter], or use 'chabeau set'.\n\
  • Inside the TUI, type '/help' for keys and commands.\n\
  • '-p [PROVIDER]' and '-m [MODEL]' select provider/model; '-p' or '-m' alone list them.\n",
        cards_dir = cards_dir
    )
});

#[derive(Parser)]
#[command(name = "chabeau")]
#[command(about = HELP_ABOUT.as_str())]
#[command(disable_version_flag = true)]
#[command(long_about = HELP_ABOUT.as_str())]
pub struct Args {
    #[command(subcommand)]
    pub command: Option<Commands>,

    /// Model to use for chat, or list available models if no model specified
    #[arg(short = 'm', long, value_name = "MODEL", num_args = 0..=1, default_missing_value = "")]
    pub model: Option<String>,

    /// Enable logging to specified file
    #[arg(short = 'l', long)]
    pub log: Option<String>,

    /// Provider to use, or list available providers if no provider specified
    #[arg(short = 'p', long, value_name = "PROVIDER", num_args = 0..=1, default_missing_value = "")]
    pub provider: Option<String>,

    /// Use environment variables for auth (ignore keyring/config)
    #[arg(long = "env", action = clap::ArgAction::SetTrue)]
    pub env_only: bool,

    /// Character card to use (name from cards dir, or file path), or list available characters if no character specified
    #[arg(short = 'c', long, value_name = "CHARACTER", num_args = 0..=1, default_missing_value = "")]
    pub character: Option<String>,

    /// Persona to use for this session
    #[arg(long, value_name = "PERSONA")]
    pub persona: Option<String>,

    /// Preset to use for this session
    #[arg(long, value_name = "PRESET")]
    pub preset: Option<String>,

    /// Print version information
    #[arg(short = 'v', long = "version", action = clap::ArgAction::SetTrue)]
    pub version: bool,

    /// Enable verbose MCP debug logging
    #[arg(long = "debug-mcp", action = clap::ArgAction::SetTrue)]
    pub debug_mcp: bool,

    /// Disable MCP even if configured
    #[arg(short = 'd', long = "disable-mcp", action = clap::ArgAction::SetTrue)]
    pub disable_mcp: bool,

    /// Disable built-in tools even if enabled in config
    #[arg(long = "disable-tools", action = clap::ArgAction::SetTrue)]
    pub disable_tools: bool,

    /// Session ID to load on startup
    #[arg(short = 's', long, value_name = "SESSION")]
    pub session: Option<String>,

    /// File to attach to your first message. Repeat it to attach several
    #[arg(short = 'a', long, value_name = "FILE", value_hint = clap::ValueHint::FilePath)]
    pub attach: Vec<PathBuf>,
}

#[derive(Subcommand)]
pub enum Commands {
    /// Manage API providers and credentials
    Provider {
        #[command(subcommand)]
        command: ProviderCommands,
    },
    /// Set configuration values, or show current configuration if no arguments are provided.
    Set {
        /// Configuration key to set. If no key is provided, the current configuration is shown.
        key: Option<String>,
        /// Value to set for the key (e.g., `openai` for `default-provider`).
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        value: Vec<String>,
    },
    /// Unset configuration values
    Unset {
        /// Configuration key to unset
        key: String,
        /// Value to unset for the key (optional)
        value: Option<String>,
    },
    /// List available themes (built-in and custom)
    Themes,
    /// Import and validate a character card
    Import {
        /// Path to character card file (JSON or PNG)
        #[arg(value_name = "CARD")]
        card: String,
        /// Force overwrite if card already exists
        #[arg(short = 'f', long)]
        force: bool,
    },
    /// Send a single-turn message to a model without launching the TUI (MCP is disabled in this mode)
    Say {
        /// The prompt to send to the model
        prompt: Vec<String>,
        /// File to attach to the message. Repeat it to attach several
        #[arg(short = 'a', long, value_name = "FILE", value_hint = clap::ValueHint::FilePath)]
        attach: Vec<PathBuf>,
    },
    /// Pick a saved session and continue it
    Resume {
        /// File to attach to your next message. Repeat it to attach several
        #[arg(short = 'a', long, value_name = "FILE", value_hint = clap::ValueHint::FilePath)]
        attach: Vec<PathBuf>,
    },
    /// Manage MCP servers and authentication
    Mcp {
        #[command(subcommand)]
        command: McpCommands,
    },
    /// Manage built-in external services and credentials
    Service {
        #[command(subcommand)]
        command: ServiceCommands,
    },
}

#[derive(Subcommand)]
pub enum ServiceCommands {
    /// List built-in services and credential status
    List,
    /// Configure an API key for a built-in service
    Add {
        /// Built-in service id (e.g. brave)
        service: String,
    },
    /// Remove a stored API key for a built-in service
    Remove {
        /// Built-in service id (e.g. brave)
        service: String,
    },
}

#[derive(Subcommand)]
pub enum ProviderCommands {
    /// List configured providers and token status
    List,
    /// Add provider credentials or a custom provider interactively
    Add {
        /// Built-in provider id/name shortcut, or custom provider id seed
        provider: Option<String>,
        /// Choose the authentication method and API protocol
        #[arg(short = 'a', long = "advanced", action = clap::ArgAction::SetTrue)]
        advanced: bool,
    },
    /// Edit a custom provider configuration interactively
    Edit {
        /// Provider id from config.toml
        provider: String,
    },
    /// Remove a custom provider, or remove token for a built-in provider
    Remove {
        /// Provider id from config.toml
        provider: String,
    },
    /// Manage provider API tokens
    Token {
        #[command(subcommand)]
        command: ProviderTokenCommands,
    },
}

#[derive(Subcommand)]
pub enum ProviderTokenCommands {
    /// Show token status for one or all providers
    List {
        /// Provider id
        provider: Option<String>,
    },
    /// Store or update the bearer token for a provider
    Add {
        /// Provider id
        provider: String,
    },
    /// Remove the bearer token for a provider
    Remove {
        /// Provider id
        provider: String,
    },
}

#[derive(Subcommand)]
pub enum McpCommands {
    /// List configured MCP servers and token status
    List,
    /// Add a new MCP server configuration interactively
    Add {
        /// Show optional MCP settings in the add flow
        #[arg(short = 'a', long = "advanced", action = clap::ArgAction::SetTrue)]
        advanced: bool,
    },
    /// Edit an existing MCP server configuration interactively
    Edit {
        /// MCP server id from config.toml
        server: String,
        /// Show optional MCP settings in the edit flow
        #[arg(short = 'a', long = "advanced", action = clap::ArgAction::SetTrue)]
        advanced: bool,
    },
    /// Remove an MCP server configuration
    Remove {
        /// MCP server id from config.toml
        server: String,
    },
    /// Manage bearer tokens for MCP servers
    Token {
        #[command(subcommand)]
        command: McpTokenCommands,
    },
    /// Manage OAuth grants for MCP servers
    Oauth {
        #[command(subcommand)]
        command: McpOauthCommands,
    },
}

#[derive(Subcommand)]
pub enum McpTokenCommands {
    /// Show token status for one or all MCP servers
    List {
        /// MCP server id from config.toml
        server: Option<String>,
    },
    /// Store or update the bearer token for an MCP server
    Add {
        /// MCP server id from config.toml
        server: String,
    },
    /// Remove the bearer token for an MCP server
    Remove {
        /// MCP server id from config.toml
        server: String,
    },
}

#[derive(Subcommand)]
pub enum McpOauthCommands {
    /// Show OAuth grant status for one or all MCP servers
    List {
        /// MCP server id from config.toml
        server: Option<String>,
    },
    /// Add an OAuth grant for an MCP server
    Add {
        /// MCP server id from config.toml
        server: String,
        /// Show optional OAuth prompts
        #[arg(short = 'a', long = "advanced", action = clap::ArgAction::SetTrue)]
        advanced: bool,
        /// Additional permissions to request, separated by spaces
        #[arg(long, value_name = "SCOPES")]
        scope: Option<String>,
        /// Port of the redirect URI, if the authorization server only accepts a fixed one
        #[arg(long)]
        port: Option<u16>,
    },
    /// Remove (revoke + delete) OAuth grant for an MCP server
    Remove {
        /// MCP server id from config.toml
        server: String,
    },
}

pub fn main() -> Result<(), Box<dyn Error>> {
    closed_output::exit_quietly_when_output_is_closed();
    let result = tokio::runtime::Runtime::new()
        .unwrap()
        .block_on(async_main());
    if let Some(problem) = known_problem() {
        eprintln!("⚠️  {problem}");
    }
    result
}

/// Validate persona argument against available personas in config
fn validate_persona(persona_id: &str, config: &Config) -> Result<(), Box<dyn Error>> {
    let persona_manager = PersonaManager::load_personas(config)?;

    if persona_manager.find_persona_by_id(persona_id).is_none() {
        let available_personas: Vec<String> = persona_manager
            .list_personas()
            .iter()
            .map(|p| format!("{} ({})", p.display_name, p.id))
            .collect();

        if available_personas.is_empty() {
            eprintln!(
                "❌ Persona '{}' not found. No personas are configured.",
                persona_id
            );
            eprintln!("   Create one with /persona in the chat, or in the [[personas]] section of config.toml.");
        } else {
            eprintln!("❌ Persona '{}' not found. Available personas:", persona_id);
            for persona in available_personas {
                eprintln!("   {}", persona);
            }
        }
        std::process::exit(1);
    }

    Ok(())
}

/// Resolve a provider identifier against built-in and custom providers.
/// Returns the canonical provider ID if found.
fn resolve_provider_id(config: &Config, input: &str) -> Option<String> {
    if let Some(provider) = find_builtin_provider(input) {
        return Some(provider.id);
    }

    config
        .get_custom_provider(input)
        .map(|provider| provider.id.clone())
}

/// Reads the files given with `--attach`, or exits if any can't be attached.
fn read_attachments(paths: &[PathBuf]) -> Vec<LoadedFile> {
    let mut files = Vec::new();
    let mut failed = false;
    for path in paths {
        match crate::commands::read_file(path) {
            Ok(file) => files.push(file),
            Err(error) => {
                eprintln!("❌ {error}");
                failed = true;
            }
        }
    }
    if failed {
        std::process::exit(1);
    }
    files
}

/// Resolve a theme identifier against built-in and custom themes.
/// Returns the canonical theme ID if found.
#[cfg(test)]
fn resolve_theme_id(config: &Config, input: &str) -> Option<String> {
    if let Some(theme) = find_builtin_theme(input) {
        return Some(theme.id);
    }

    config.get_custom_theme(input).map(|theme| theme.id.clone())
}

/// Validate preset argument against available presets in config
fn validate_preset(preset_id: &str, config: &Config) -> Result<(), Box<dyn Error>> {
    let preset_manager = crate::core::preset::PresetManager::load_presets(config)?;

    if preset_manager.find_preset_by_id(preset_id).is_none() {
        let available_presets: Vec<String> = preset_manager
            .list_presets()
            .iter()
            .map(|p| p.id.clone())
            .collect();

        if available_presets.is_empty() {
            eprintln!(
                "❌ Preset '{}' not found. No presets are configured.",
                preset_id
            );
            eprintln!("   Create one with /preset in the chat, or in the [[presets]] section of config.toml.");
        } else {
            eprintln!("❌ Preset '{}' not found. Available presets:", preset_id);
            for preset in available_presets {
                eprintln!("   {}", preset);
            }
        }
        std::process::exit(1);
    }

    Ok(())
}

/// Print all settings using the registry's format methods.
fn print_all_settings(config: &Config, registry: &SettingRegistry) {
    println!("Current configuration:");
    for key in registry.keys_display_order() {
        if let Some(handler) = registry.get(key) {
            println!("{}", handler.format(config));
        }
    }
}

async fn async_main() -> Result<(), Box<dyn Error>> {
    let args = Args::parse();
    init_mcp_debugging(args.debug_mcp);
    handle_args(args).await
}

fn init_mcp_debugging(enabled: bool) {
    if !enabled {
        return;
    }

    if std::env::var("RUST_LOG").is_err() {
        std::env::set_var(
            "RUST_LOG",
            "chabeau::mcp=trace,chabeau::app::actions::streaming=debug,chabeau::chat_loop::event_loop=debug,chabeau::chat_loop::keybindings::handlers=debug,rust_mcp_schema=trace,reqwest=debug",
        );
    }
    std::env::set_var("CHABEAU_MCP_DEBUG", "1");

    let log_path = std::env::current_dir()
        .unwrap_or_else(|_| PathBuf::from("."))
        .join("mcp.log");
    let file = match create_private_file(&log_path) {
        Ok(file) => file,
        Err(err) => {
            eprintln!(
                "❌ Failed to open MCP log file {}: {err}",
                log_path.display()
            );
            return;
        }
    };

    let _ = tracing_subscriber::fmt()
        .with_env_filter(EnvFilter::from_default_env())
        .with_target(true)
        .with_file(true)
        .with_line_number(true)
        .with_thread_ids(true)
        .with_thread_names(true)
        .with_ansi(false)
        .with_writer(tracing_subscriber::fmt::writer::BoxMakeWriter::new(file))
        .try_init();
}

/// Creates a file that only the user can read, in place of any file or link that is there.
fn create_private_file(path: &Path) -> io::Result<File> {
    let dir = path.parent().unwrap_or(Path::new("."));
    Ok(tempfile::NamedTempFile::new_in(dir)?.persist(path)?)
}

async fn handle_args(args: Args) -> Result<(), Box<dyn Error>> {
    // Handle version flag
    if args.version {
        print_version_info();
        return Ok(());
    }

    let mut character_service = CharacterService::new();
    let resume = matches!(args.command, Some(Commands::Resume { .. }));
    let mut attach = args.attach;
    if let Some(Commands::Resume { attach: more } | Commands::Say { attach: more, .. }) =
        &args.command
    {
        attach.extend_from_slice(more);
    }

    match args.command {
        Some(Commands::Provider { command }) => handle_provider_command(command).await,
        Some(Commands::Set { key, value }) => {
            let registry = SettingRegistry::new();
            let config = Config::load()?;

            if let Some(key) = key {
                let mut ctx = SetContext {
                    config: &config,
                    character_service: &mut character_service,
                };

                match registry.get(&key) {
                    Some(handler) => {
                        if value.is_empty() {
                            // No value provided, show current config
                            print_all_settings(&config, &registry);
                        } else {
                            match handler.set(&value, &mut ctx) {
                                Ok(msg) => println!("{msg}"),
                                Err(e) => {
                                    e.print();
                                    std::process::exit(e.exit_code());
                                }
                            }
                        }
                    }
                    None => {
                        eprintln!("❌ Unknown config key: {key}");
                        eprintln!("   Available keys: {}", registry.keys_sorted().join(", "));
                        std::process::exit(1);
                    }
                }
            } else {
                print_all_settings(&config, &registry);
            }
            Ok(())
        }
        Some(Commands::Unset { key, value }) => {
            let registry = SettingRegistry::new();
            let config = Config::load()?;
            let mut ctx = SetContext {
                config: &config,
                character_service: &mut character_service,
            };

            match registry.get(&key) {
                Some(handler) => match handler.unset(value.as_deref(), &mut ctx) {
                    Ok(msg) => println!("{msg}"),
                    Err(e) => {
                        e.print();
                        std::process::exit(e.exit_code());
                    }
                },
                None => {
                    eprintln!("❌ Unknown config key: {key}");
                    eprintln!("   Available keys: {}", registry.keys_sorted().join(", "));
                    std::process::exit(1);
                }
            }
            Ok(())
        }
        None | Some(Commands::Resume { .. }) => {
            // Check if -c was provided without a character name (empty string)
            if args.character.as_deref() == Some("") {
                // -c was provided without a value, list available characters
                return list_characters(&mut character_service).await;
            }

            if args.persona.is_some() || args.preset.is_some() {
                let config = Config::load()?;
                if let Some(persona_id) = &args.persona {
                    validate_persona(persona_id, &config)?;
                }
                if let Some(preset_id) = &args.preset {
                    validate_preset(preset_id, &config)?;
                }
            }

            // Check if -p was provided without a provider name (empty string)
            match args.provider.as_deref() {
                Some("") => {
                    // -p was provided without a value, list available providers
                    list_providers().await
                }
                _ => {
                    // Normal flow: check -m flag behavior
                    let provider_for_operations = if args.provider.as_deref() == Some("") {
                        None // Don't pass empty string provider to other operations
                    } else {
                        args.provider
                    };

                    let character_for_operations = if args.character.as_deref() == Some("") {
                        None // Don't pass empty string character to other operations
                    } else {
                        args.character
                    };
                    let preset_for_operations = args.preset.clone();

                    let mut service_for_run = Some(character_service);

                    match args.model.as_deref() {
                        Some("") => {
                            // -m was provided without a value, list available models
                            let result = list_models(provider_for_operations).await;
                            drop(service_for_run.take());
                            result
                        }
                        Some(model) => {
                            let attachments = read_attachments(&attach);
                            // -m was provided with a value, use it for chat
                            run_chat(crate::chat_loop::RunChatOptions {
                                model: model.to_string(),
                                log: args.log,
                                provider: provider_for_operations,
                                env_only: args.env_only,
                                character: character_for_operations,
                                persona: args.persona,
                                preset: preset_for_operations.clone(),
                                disable_mcp: args.disable_mcp,
                                disable_tools: args.disable_tools,
                                character_service: service_for_run
                                    .take()
                                    .expect("character service available for run_chat"),
                                session: args.session.clone(),
                                resume,
                                attachments,
                            })
                            .await
                        }
                        None => {
                            let attachments = read_attachments(&attach);
                            // -m was not provided, use default model for chat
                            run_chat(crate::chat_loop::RunChatOptions {
                                model: "default".to_string(),
                                log: args.log,
                                provider: provider_for_operations,
                                env_only: args.env_only,
                                character: character_for_operations,
                                persona: args.persona,
                                preset: preset_for_operations,
                                disable_mcp: args.disable_mcp,
                                disable_tools: args.disable_tools,
                                character_service: service_for_run
                                    .take()
                                    .expect("character service available for run_chat"),
                                session: args.session.clone(),
                                resume,
                                attachments,
                            })
                            .await
                        }
                    }
                }
            }
        }
        Some(Commands::Themes) => {
            list_themes().await?;
            Ok(())
        }
        Some(Commands::Import { card, force }) => {
            match crate::character::import::import_card(&card, force) {
                Ok(card) => {
                    let path = card.path.display();
                    println!("✅ Imported character '{}' to {path}", card.name);
                    Ok(())
                }
                Err(e) => {
                    eprintln!("❌ Import failed: {}", e);
                    std::process::exit(1);
                }
            }
        }
        Some(Commands::Say { prompt, .. }) => {
            say::run_say(say::RunSayOptions {
                prompt,
                attach,
                model: args.model,
                provider: args.provider,
                env_only: args.env_only,
                character: args.character,
                persona: args.persona,
                preset: args.preset,
            })
            .await
        }
        Some(Commands::Mcp { command }) => handle_mcp_command(command, args.env_only).await,
        Some(Commands::Service { command }) => handle_service_command(command),
    }
}

#[cfg(test)]
mod tests;

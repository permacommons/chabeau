//! Core application state and lifecycle management.
//!
//! This module contains the [`App`] struct, which is the heart of the runtime.
//! It packages the current session, conversation, UI state, pickers, and services
//! into a single owner that can be mutated atomically within the async event loop.
//!
//! Initialization involves loading configuration, resolving authentication,
//! activating personas and presets, and preparing character greetings. The
//! module also provides action dispatching for UI events and background commands.

use crate::app::picker::PickerController;
use crate::app::ui_state::UiState;
use crate::character::service::CharacterService;
use crate::core::config::data::Config;
use crate::core::message::AppMessageKind;
use crate::core::providers::ProviderSession;
use crate::mcp::client::McpClientManager;
use crate::mcp::permissions::ToolPermissionStore;

pub mod actions;
pub mod blocking;
pub mod compaction;
pub mod conversation;
mod effort;
pub mod elicitation;
mod form_values;
pub mod forms;
mod input_edit;
pub mod inspect;
mod key_storage;
mod mcp_details;
mod mcp_forms;
pub use mcp_forms::McpSetupReply;
pub mod mcp_sign_in;
pub mod picker;
mod placeholders;
mod provider_forms;
mod roleplay_forms;
pub mod session;
pub mod settings;
mod setup_forms;
pub mod thinking;
pub mod ui_state;
mod usage;

#[allow(clippy::module_inception)]
mod app;
#[cfg(test)]
mod persona_tests;
mod pickers;
mod streaming;
#[cfg(test)]
mod tests;
mod ui_helpers;
pub mod unsaved;

pub use crate::ui::input_edit::InputEdit;
#[cfg(test)]
pub use actions::apply_actions;
pub use actions::{
    ActionQueue, AppAction, AppActionContext, AppActionDispatcher, AppActionEnvelope, AppCommand,
    BlockingAction, CommandAction, ComposeAction, FilePromptAction, FormAction, InputAction,
    InspectAction, PickerAction, StatusAction, StreamingAction,
};
pub use blocking::BlockingJob;
pub use inspect::{InspectController, InspectMode, ToolInspectKind, ToolInspectView};
#[cfg(test)]
pub use picker::PickerData;
// This module intentionally re-exports the high-level picker enums commonly used
// by UI and command orchestration code to keep `app` imports concise.
pub use picker::PickerMode;
pub use pickers::ModelPickerRequest;
pub use session::{SessionBootstrap, SessionContext, UninitializedSessionBootstrap};
pub use ui_state::{ActivityKind, ExitPrompt};
pub use unsaved::SavedConversation;

/// Configuration parameters for initializing an App with authentication.
///
/// This structure is passed to [`new_with_auth`] to control session setup,
/// including which provider, model, and character to use, as well as optional
/// persona and preset overrides.
pub struct AppInitConfig {
    /// Model identifier to use for the session.
    pub model: String,

    /// Optional path to a log file for recording API interactions.
    pub log_file: Option<String>,

    /// Provider ID to use (overrides config default if specified).
    pub provider: Option<String>,

    /// If true, use only environment variables for authentication (skip keyring).
    pub env_only: bool,

    /// Pre-resolved provider session (bypasses normal provider resolution).
    pub pre_resolved_session: Option<ProviderSession>,

    /// Character card to load (name or path).
    pub character: Option<String>,

    /// Persona ID to activate for this session.
    pub persona: Option<String>,

    /// Preset ID to activate for this session.
    pub preset: Option<String>,

    /// Disable MCP for this session even if configured.
    pub disable_mcp: bool,

    /// Disable built-in tools for this session even if enabled in config.
    pub disable_tools: bool,
}

#[allow(clippy::too_many_arguments)]
fn build_app(
    session: SessionContext,
    ui: UiState,
    picker: PickerController,
    character_service: CharacterService,
    persona_manager: crate::core::persona::PersonaManager,
    preset_manager: crate::core::preset::PresetManager,
    config: Config,
    mcp: McpClientManager,
) -> App {
    let mut app = App {
        session,
        ui,
        picker,
        inspect: InspectController::new(),
        forms: Default::default(),
        elicitations: Default::default(),
        mcp_sign_ins: Default::default(),
        character_service,
        persona_manager,
        preset_manager,
        config,
        mcp,
        mcp_permissions: ToolPermissionStore::default(),
        usage_log: Default::default(),
    };

    app.ui.set_input_text(String::new());

    let display_name = app.persona_manager.get_display_name();
    app.ui.update_user_display_name(display_name);

    app
}

/// Creates a new authenticated application instance.
///
/// This initializes the full application state including session authentication,
/// personas, presets, and character configuration. Use this for normal interactive
/// chat sessions where credentials have been configured.
///
/// The function resolves authentication, loads the specified or default persona
/// and preset for the provider/model combination, and displays any startup errors
/// in the conversation transcript.
///
/// # Arguments
///
/// * `init_config` - Configuration controlling session initialization
/// * `config` - User configuration loaded from disk
/// * `character_service` - Service for loading and caching character cards
///
/// # Errors
///
/// Returns an error if:
/// - Authentication resolution fails (no credentials found)
/// - Persona or preset loading encounters an error
/// - Character card loading fails
/// - Session bootstrap fails
///
/// # Examples
///
/// ```no_run
/// # use chabeau::app::{new_with_auth, AppInitConfig};
/// # use chabeau::core::config::data::Config;
/// # use chabeau::character::service::CharacterService;
/// # async fn example() -> Result<(), Box<dyn std::error::Error>> {
/// let config = Config::load()?;
/// let character_service = CharacterService::new();
/// let init_config = AppInitConfig {
///     model: "gpt-4".to_string(),
///     log_file: None,
///     provider: None,
///     env_only: false,
///     pre_resolved_session: None,
///     character: None,
///     persona: None,
///     preset: None,
///     disable_mcp: false,
///     disable_tools: false,
/// };
///
/// let app = new_with_auth(init_config, &config, character_service).await?;
/// # Ok(())
/// # }
/// ```
pub async fn new_with_auth(
    init_config: AppInitConfig,
    config: &Config,
    mut character_service: CharacterService,
) -> Result<App, Box<dyn std::error::Error>> {
    let mut effective_config = config.clone();
    if init_config.disable_mcp {
        for server in &mut effective_config.mcp_servers {
            server.enabled = Some(false);
        }
    }

    let SessionBootstrap {
        session,
        theme,
        startup_requires_provider,
        mut startup_errors,
    } = session::prepare_with_auth(session::PrepareWithAuthInput {
        model: init_config.model,
        log_file: init_config.log_file,
        provider: init_config.provider,
        env_only: init_config.env_only,
        config: &effective_config,
        pre_resolved_session: init_config.pre_resolved_session,
        character: init_config.character,
        character_service: &mut character_service,
    })
    .await?;

    // Initialize PersonaManager and apply CLI persona if provided
    let mut persona_manager =
        crate::core::persona::PersonaManager::load_personas(&effective_config)?;
    if let Some(persona_id) = init_config.persona {
        if !session.is_image_mode() {
            persona_manager.set_active_persona(&persona_id)?;
        }
    } else if !session.is_image_mode() {
        // Load default persona for current provider/model if no CLI persona specified
        if let Some(default_persona_id) =
            persona_manager.get_default_for_provider_model(&session.provider_name, &session.model)
        {
            let default_persona_id = default_persona_id.to_string(); // Clone to avoid borrow issues
            if let Err(e) = persona_manager.set_active_persona(&default_persona_id) {
                startup_errors.push(format!(
                    "Could not load default persona '{}': {}",
                    default_persona_id, e
                ));
            }
        }
    }

    // Initialize PresetManager and apply CLI preset if provided
    let mut preset_manager = crate::core::preset::PresetManager::load_presets(&effective_config)?;
    if let Some(preset_id) = init_config.preset {
        if !session.is_image_mode() {
            preset_manager.set_active_preset(&preset_id)?;
        }
    } else if !session.is_image_mode() {
        if let Some(default_preset_id) =
            preset_manager.get_default_for_provider_model(&session.provider_name, &session.model)
        {
            let default_preset_id = default_preset_id.to_string();
            if let Err(e) = preset_manager.set_active_preset(&default_preset_id) {
                startup_errors.push(format!(
                    "Could not load default preset '{}': {}",
                    default_preset_id, e
                ));
            }
        }
    }

    let ui = UiState::from_config(theme, &effective_config);
    let picker = PickerController::new();
    let mcp = McpClientManager::from_config(&effective_config);

    let mut app = build_app(
        session,
        ui,
        picker,
        character_service,
        persona_manager,
        preset_manager,
        effective_config.clone(),
        mcp,
    );
    app.session.mcp_disabled = init_config.disable_mcp;
    app.session.tools_disabled = init_config.disable_tools;

    // Add log startup message if logging is active
    if app.session.logging.is_active() {
        let timestamp = chrono::Local::now()
            .format("%Y-%m-%d %H:%M:%S %Z")
            .to_string();
        let log_message = format!("Logging started at {}", timestamp);
        app.conversation()
            .add_app_message(AppMessageKind::Log, log_message);
    }

    warn_if_command_execution_enabled(&mut app);

    if startup_requires_provider {
        app.picker.startup_requires_provider = true;
    }

    if !startup_errors.is_empty() {
        let mut conversation = app.conversation();
        for error in startup_errors {
            conversation.add_app_message(AppMessageKind::Error, error);
        }
    }

    Ok(app)
}

/// Creates an uninitialized application instance without authentication.
///
/// This creates an app in a state where no provider or model is configured,
/// typically used when no credentials are available and the user needs to
/// select a provider interactively. The UI will show a provider picker on
/// startup.
///
/// Use this instead of [`new_with_auth`] when authentication cannot be
/// resolved (e.g., no keyring credentials and no environment variables).
///
/// # Arguments
///
/// * `log_file` - Optional path to a log file for recording API interactions
/// * `disable_mcp` - If true, treat all MCP servers as disabled
/// * `character_service` - Service for loading and caching character cards
///
/// # Errors
///
/// Returns an error if session bootstrap or configuration loading fails.
pub async fn new_uninitialized(
    log_file: Option<String>,
    disable_mcp: bool,
    disable_tools: bool,
    mut character_service: CharacterService,
) -> Result<App, Box<dyn std::error::Error>> {
    let UninitializedSessionBootstrap {
        session,
        theme,
        mut config,
        startup_requires_provider,
    } = session::prepare_uninitialized(log_file, &mut character_service).await?;

    if disable_mcp {
        for server in &mut config.mcp_servers {
            server.enabled = Some(false);
        }
    }

    // Initialize PersonaManager (no CLI persona for uninitialized app)
    let persona_manager = crate::core::persona::PersonaManager::load_personas(&config)?;
    let preset_manager = crate::core::preset::PresetManager::load_presets(&config)?;

    let ui = UiState::from_config(theme, &config);
    let picker = PickerController::new();
    let mcp = McpClientManager::from_config(&config);

    let mut app = build_app(
        session,
        ui,
        picker,
        character_service,
        persona_manager,
        preset_manager,
        config.clone(),
        mcp,
    );
    app.session.mcp_disabled = disable_mcp;
    app.session.tools_disabled = disable_tools;

    warn_if_command_execution_enabled(&mut app);

    if startup_requires_provider {
        app.picker.startup_requires_provider = true;
    }

    Ok(app)
}

fn warn_if_command_execution_enabled(app: &mut App) {
    if app.session.tools_disabled {
        return;
    }
    if !crate::core::builtin_tools::is_id_enabled(
        &app.config.builtin_tools.enabled,
        "execute_command",
    ) {
        return;
    }
    let warning = if app.config.builtin_tools.yolo {
        "DANGEROUS: Built-in command execution is enabled and YOLO mode is on. Shell commands will run WITHOUT approval prompts using your user permissions. Disable YOLO with /yolo tools off, or disable command execution with /tools or --disable-tools."
    } else {
        "Built-in command execution is enabled: shell commands run with your user permissions and may be dangerous. Disable it with /tools or --disable-tools."
    };
    app.conversation()
        .add_app_message(AppMessageKind::Warning, warning.to_string());
}

/// The main application state container.
///
/// This struct is the heart of the runtime, packaging all session state,
/// UI state, pickers, and services into a single owner that can be mutated
/// atomically within the async event loop.
///
/// The app is typically created via [`new_with_auth`] for authenticated
/// sessions or [`new_uninitialized`] when credentials are not available.
/// Once created, the app is wrapped in an async mutex and passed to the
/// UI event loop.
///
/// Access to specific controllers is provided through methods like
/// [`theme_controller`](crate::app::App::theme_controller),
/// [`provider_controller`](crate::app::App::provider_controller), and
/// [`conversation`](crate::app::App::conversation).
pub struct App {
    /// Active session context (provider, model, API client, theme).
    pub session: SessionContext,

    /// UI state (messages, input, scroll, streaming status).
    pub ui: UiState,

    /// Picker controller (theme, provider, model, character pickers).
    pub picker: PickerController,

    /// Inspect overlay controller for full-screen metadata views.
    pub inspect: InspectController,

    /// Open forms, shown on top of everything else.
    pub forms: forms::FormController,

    /// Questions from MCP servers that are shown as forms.
    pub elicitations: elicitation::Elicitations,
    pub mcp_sign_ins: mcp_sign_in::McpSignIns,

    /// Character card service for loading and caching character cards.
    pub character_service: CharacterService,

    /// Persona manager for user identity and system prompts.
    pub persona_manager: crate::core::persona::PersonaManager,

    /// Preset manager for prompt templates and refinement settings.
    pub preset_manager: crate::core::preset::PresetManager,

    /// User configuration loaded from disk.
    pub config: Config,

    /// MCP client runtime and cached server listings.
    pub mcp: McpClientManager,

    /// Tool permission decisions for MCP tools.
    pub mcp_permissions: ToolPermissionStore,
    pub usage_log: crate::core::usage::UsageLog,
}

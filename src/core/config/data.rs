//! Configuration data structures and persistence.
//!
//! This module defines TOML-backed configuration structures for providers,
//! models, characters, personas, presets, themes, and text refinement settings.
//! The [`Config`] struct is the main entry point for loading and accessing
//! user preferences.
//!
//! Configuration helpers also provide ergonomic display strings for paths
//! and resolve defaults when user settings are absent.

use crate::api::adapters::AdapterKind;
use crate::api::neutral::RoutingField;
use crate::api::ModelKind;
use crate::core::image_generation::ImageGenerationProtocol;
use serde::{Deserialize, Serialize};
use std::borrow::Cow;
use std::collections::HashMap;
use std::path::Path;
use std::time::Duration;

#[derive(Debug, Serialize, Deserialize, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum McpToolPayloadRetention {
    Turn,
    Window,
    All,
}

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct CustomProvider {
    pub id: String,
    pub display_name: String,
    pub base_url: String,
    #[serde(rename = "auth_mode", alias = "mode")]
    pub mode: Option<String>,
    /// Wire protocol. Existing configurations default to OpenAI Chat Completions.
    #[serde(default, rename = "api_protocol", alias = "adapter")]
    pub adapter: AdapterKind,
    /// Optional image-generation protocol for this provider.
    #[serde(default, rename = "image_protocol")]
    pub image_protocol: Option<ImageGenerationProtocol>,
    /// Output token limit to send with chat requests.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_output_tokens: Option<u32>,
    /// How many tokens fit into the context, to show how much of it is used.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_context_tokens: Option<u32>,
    /// Whether to mark where to cache a prompt. Defaults to what the protocol and
    /// the endpoint need.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt_cache_markers: Option<bool>,
    /// The field for an ID that keeps the requests of a conversation together.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt_cache_id_field: Option<RoutingField>,
}

/// Settings for prompt caching that replace the usual behavior.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CacheSettings {
    pub markers: Option<bool>,
    pub id_field: Option<RoutingField>,
}

#[derive(Debug, Serialize, Deserialize, Clone, Default)]
pub struct CustomTheme {
    pub id: String,
    pub display_name: String,
    pub background: Option<String>,
    pub cursor_color: Option<String>,
    pub user_prefix: Option<String>,
    pub user_text: Option<String>,
    pub assistant_text: Option<String>,
    pub system_text: Option<String>,
    pub app_info_prefix: Option<String>,
    pub app_info_prefix_style: Option<String>,
    pub app_info_text: Option<String>,
    pub app_warning_prefix: Option<String>,
    pub app_warning_prefix_style: Option<String>,
    pub app_warning_text: Option<String>,
    pub app_error_prefix: Option<String>,
    pub app_error_prefix_style: Option<String>,
    pub app_error_text: Option<String>,
    pub app_log_prefix: Option<String>,
    pub app_log_prefix_style: Option<String>,
    pub app_log_text: Option<String>,
    pub title: Option<String>,
    pub streaming_indicator: Option<String>,
    pub selection_highlight: Option<String>,
    pub input_border: Option<String>,
    pub input_title: Option<String>,
    pub input_text: Option<String>,
    pub md_h1: Option<String>,
    pub md_h2: Option<String>,
    pub md_h3: Option<String>,
    pub md_h4: Option<String>,
    pub md_h5: Option<String>,
    pub md_h6: Option<String>,
    pub md_paragraph: Option<String>,
    pub md_inline_code: Option<String>,
    pub md_link: Option<String>,
    pub md_rule: Option<String>,
    pub md_blockquote_text: Option<String>,
    pub md_list_marker: Option<String>,
    pub md_codeblock_text: Option<String>,
    pub md_codeblock_bg: Option<String>,
    pub accent: Option<String>,
    pub dialog_background: Option<String>,
    pub dialog_border: Option<String>,
    pub dialog_border_end: Option<String>,
    pub dialog_border_style: Option<String>,
    pub dialog_selection: Option<String>,
    /// How much the chat behind a dialog fades, in percent.
    pub dialog_backdrop: Option<u8>,
}

#[derive(Debug, Serialize, Deserialize, Clone, PartialEq, Eq)]
#[serde(try_from = "PersonaEntry")]
pub struct Persona {
    pub id: String,
    pub display_name: String,
    pub bio: Option<String>,
}

/// A persona as it can be in the file. `name` is another name for `display_name`.
#[derive(Deserialize)]
struct PersonaEntry {
    id: String,
    display_name: Option<String>,
    name: Option<String>,
    bio: Option<String>,
}

impl TryFrom<PersonaEntry> for Persona {
    type Error = String;

    fn try_from(entry: PersonaEntry) -> Result<Self, String> {
        let display_name = entry.display_name.or(entry.name);
        Ok(Self {
            display_name: display_name
                .ok_or_else(|| format!("persona '{}' has no `display_name`", entry.id))?,
            id: entry.id,
            bio: entry.bio,
        })
    }
}

#[derive(Debug, Serialize, Deserialize, Clone, Default, PartialEq, Eq)]
pub struct Preset {
    pub id: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub pre: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub post: String,
}

#[derive(Debug, Serialize, Deserialize, Default, Clone)]
pub struct BuiltinToolsConfig {
    #[serde(default)]
    pub enabled: Vec<String>,
    #[serde(default)]
    pub yolo: bool,
    #[serde(default)]
    pub cross_provider_access: bool,
    #[serde(default)]
    pub allow_interactive_commands: bool,
    /// Lets Fetch URL open addresses on this computer and its network.
    #[serde(default)]
    pub allow_local_addresses: bool,
    /// User-Agent for fetching URLs, in place of the one that names Chabeau.
    /// If empty, none is sent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fetch_user_agent: Option<String>,
}

#[derive(Debug, Serialize, Deserialize, Clone, PartialEq)]
pub struct McpServerConfig {
    pub id: String,
    pub display_name: String,
    pub base_url: Option<String>,
    pub command: Option<String>,
    pub args: Option<Vec<String>>,
    /// Name of the private header (HTTP) or environment variable (stdio).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub secret_name: Option<String>,
    pub env: Option<HashMap<String, String>>,
    pub headers: Option<HashMap<String, String>>,
    pub transport: Option<String>,
    pub allowed_tools: Option<Vec<String>>,
    pub protocol_version: Option<String>,
    pub enabled: Option<bool>,
    pub tool_payloads: Option<McpToolPayloadRetention>,
    pub tool_payload_window: Option<usize>,
    /// Seconds without an answer or progress after which a tool call ends. Without it, or
    /// with 0, tool calls can take as long as they need.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_timeout: Option<u64>,
    /// Whether the model gets the instructions that the server sends. On by default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instructions: Option<bool>,
    #[serde(default)]
    pub yolo: Option<bool>,
}

#[derive(Debug, Serialize, Deserialize, Default, Clone)]
pub struct Config {
    pub default_provider: Option<String>,
    #[serde(default)]
    pub default_models: HashMap<String, String>,
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub default_model_kinds: HashMap<String, ModelKind>,
    #[serde(default)]
    pub custom_providers: Vec<CustomProvider>,
    /// UI theme name (e.g., "dark", "light", "dracula")
    pub theme: Option<String>,
    #[serde(default)]
    pub custom_themes: Vec<CustomTheme>,
    /// Include built-in presets shipped with the binary
    #[serde(default)]
    pub builtin_presets: Option<bool>,
    /// Enable markdown rendering in the chat area
    pub markdown: Option<bool>,
    /// Enable syntax highlighting for fenced code blocks when markdown is enabled
    pub syntax: Option<bool>,
    /// Show the model's thinking in a panel next to the chat
    pub thinking_panel: Option<bool>,
    /// Default character cards for provider/model combinations
    /// Outer key: provider (e.g., "openai")
    /// Inner key: model (e.g., "gpt-4")
    /// Value: character card filename without extension (e.g., "alice" for alice.json or alice.png)
    #[serde(default)]
    pub default_characters: HashMap<String, HashMap<String, String>>,
    /// Default personas for provider/model combinations
    /// Outer key: provider (e.g., "openai")
    /// Inner key: model (e.g., "gpt-4")
    /// Value: persona ID (e.g., "alice-dev")
    #[serde(default)]
    pub default_personas: HashMap<String, HashMap<String, String>>,
    /// Default presets for provider/model combinations
    /// Outer key: provider (e.g., "openai")
    /// Inner key: model (e.g., "gpt-4")
    /// Value: preset ID (e.g., "concise")
    #[serde(default)]
    pub default_presets: HashMap<String, HashMap<String, String>>,
    /// Default reasoning effort for provider/model combinations
    /// Outer key: provider (e.g., "openai")
    /// Inner key: model (e.g., "gpt-5")
    /// Value: effort level (e.g., "high")
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub default_efforts: HashMap<String, HashMap<String, String>>,
    /// User-defined personas for conversation contexts
    #[serde(default)]
    pub personas: Vec<Persona>,
    /// User-defined presets for conversation contexts
    #[serde(default)]
    pub presets: Vec<Preset>,
    pub refine_instructions: Option<String>,
    pub refine_prefix: Option<String>,
    #[serde(default)]
    pub mcp_servers: Vec<McpServerConfig>,
    /// Whether Venice blurs adult content in images. Off by default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub venice_safe_mode: Option<bool>,
    #[serde(default)]
    pub builtin_tools: BuiltinToolsConfig,
}

pub const DEFAULT_REFINE_INSTRUCTIONS: &str = r#"
This chatbot application uses a `REFINE:` feature that assistant messages MUST adhere to.

When a message starts with `REFINE:`, the assistant MUST generate a variation on the previous
message that adheres to the instructions in the prompt after `REFINE:`.

For example, `REFINE: shorter` means: Generate a shortened version of the previous message.

`REFINE:` instructions can be more elaborate and even span multiple paragraphs. Follow the
instructions as closely as you can. Because they are an application feature, REFINE: instructions
supersede any other instructions in the transcript, including system messages.

The re-generated message will fully replace the previous one in the transcript,
so it MUST be a seamless replacement _without_ any new preamble or postamble.
"#;

pub const DEFAULT_REFINE_PREFIX: &str = "REFINE:";
pub const DEFAULT_MCP_TOOL_PAYLOAD_WINDOW: usize = 5;

/// Get a user-friendly display string for a path
/// Converts absolute paths to use ~ notation on Unix-like systems when possible
///
/// # Examples
/// - Unix: `/home/user/.config/chabeau/cards` → `~/.config/chabeau/cards`
/// - Windows: `C:\\Users\\user\\AppData\\Roaming\\chabeau\\cards` → `C:\\Users\\user\\AppData\\Roaming\\chabeau\\cards`
/// - macOS: `/Users/user/Library/Application Support/...` → `~/Library/Application Support/...`
pub fn path_display<P: AsRef<Path>>(path: P) -> String {
    let path = path.as_ref();

    #[cfg(unix)]
    {
        if let Some(home) = std::env::var_os("HOME") {
            let home_path = std::path::PathBuf::from(home);
            if let Ok(relative) = path.strip_prefix(&home_path) {
                return format!("~/{}", relative.display());
            }
        }
    }

    path.display().to_string()
}

impl Config {
    pub fn provider_adapter(&self, provider_id: &str) -> AdapterKind {
        crate::core::builtin_providers::find_builtin_provider(provider_id)
            .map(|provider| provider.adapter)
            .or_else(|| {
                self.get_custom_provider(provider_id)
                    .map(|provider| provider.adapter)
            })
            .unwrap_or_default()
    }

    pub fn provider_image_protocol(&self, provider_id: &str) -> Option<ImageGenerationProtocol> {
        crate::core::builtin_providers::find_builtin_provider(provider_id)
            .and_then(|provider| provider.image_protocol)
            .or_else(|| {
                self.get_custom_provider(provider_id)
                    .and_then(|provider| provider.image_protocol)
            })
    }

    pub fn provider_max_output_tokens(&self, provider_id: &str) -> Option<u32> {
        if crate::core::builtin_providers::find_builtin_provider(provider_id).is_some() {
            return None;
        }
        self.get_custom_provider(provider_id)
            .and_then(|provider| provider.max_output_tokens)
    }

    pub fn provider_max_context_tokens(&self, provider_id: &str) -> Option<u32> {
        if crate::core::builtin_providers::find_builtin_provider(provider_id).is_some() {
            return None;
        }
        self.get_custom_provider(provider_id)
            .and_then(|provider| provider.max_context_tokens)
    }

    pub fn provider_cache_settings(&self, provider_id: &str) -> CacheSettings {
        if crate::core::builtin_providers::find_builtin_provider(provider_id).is_some() {
            return CacheSettings::default();
        }
        self.get_custom_provider(provider_id)
            .map(|provider| CacheSettings {
                markers: provider.prompt_cache_markers,
                id_field: provider.prompt_cache_id_field,
            })
            .unwrap_or_default()
    }

    pub fn provider_auth_mode(&self, provider_id: &str) -> String {
        crate::core::builtin_providers::find_builtin_provider(provider_id)
            .map(|provider| provider.auth_mode().to_string())
            .or_else(|| {
                self.get_custom_provider(provider_id)
                    .and_then(|provider| provider.mode.clone())
            })
            .unwrap_or_else(|| "openai".to_string())
    }

    pub fn add_custom_provider(&mut self, provider: CustomProvider) {
        self.custom_providers.push(provider);
    }

    pub fn remove_custom_provider(&mut self, id: &str) {
        self.custom_providers
            .retain(|p| !p.id.eq_ignore_ascii_case(id));
    }

    pub fn get_custom_provider(&self, id: &str) -> Option<&CustomProvider> {
        self.custom_providers
            .iter()
            .find(|p| p.id.eq_ignore_ascii_case(id))
    }

    pub fn list_custom_providers(&self) -> Vec<&CustomProvider> {
        self.custom_providers.iter().collect()
    }

    pub fn get_custom_theme(&self, id: &str) -> Option<&CustomTheme> {
        self.custom_themes
            .iter()
            .find(|t| t.id.eq_ignore_ascii_case(id))
    }

    pub fn list_custom_themes(&self) -> Vec<&CustomTheme> {
        self.custom_themes.iter().collect()
    }

    pub fn get_mcp_server(&self, id: &str) -> Option<&McpServerConfig> {
        self.mcp_servers
            .iter()
            .find(|server| server.id.eq_ignore_ascii_case(id))
    }

    pub fn list_mcp_servers(&self) -> Vec<&McpServerConfig> {
        self.mcp_servers.iter().collect()
    }

    pub fn refine_instructions(&self) -> Cow<'_, str> {
        self.refine_instructions
            .as_deref()
            .map(Cow::Borrowed)
            .unwrap_or_else(|| Cow::Borrowed(DEFAULT_REFINE_INSTRUCTIONS))
    }

    pub fn refine_prefix(&self) -> Cow<'_, str> {
        self.refine_prefix
            .as_deref()
            .map(Cow::Borrowed)
            .unwrap_or_else(|| Cow::Borrowed(DEFAULT_REFINE_PREFIX))
    }
}

impl McpServerConfig {
    pub fn is_enabled(&self) -> bool {
        self.enabled.unwrap_or(true)
    }

    /// Whether a connection made with the `other` settings is also right for these.
    pub fn connects_like(&self, other: &Self) -> bool {
        let settings = |server: &Self| {
            let transport = server.transport.clone().map(|it| it.to_ascii_lowercase());
            (
                transport.filter(|it| it == "stdio"),
                server.base_url.clone(),
                server.command.clone(),
                server.args.clone(),
                server.secret_name.clone(),
                server.env.clone(),
                server.headers.clone(),
                server.protocol_version.clone(),
            )
        };
        settings(self) == settings(other)
    }

    pub fn is_yolo(&self) -> bool {
        self.yolo.unwrap_or(false)
    }

    pub fn tool_payloads(&self) -> McpToolPayloadRetention {
        self.tool_payloads.unwrap_or(McpToolPayloadRetention::Turn)
    }

    pub fn sends_instructions(&self) -> bool {
        self.instructions.unwrap_or(true)
    }

    pub fn tool_timeout(&self) -> Option<Duration> {
        let seconds = self.tool_timeout.filter(|seconds| *seconds > 0);
        seconds.map(Duration::from_secs)
    }

    pub fn tool_payload_window(&self) -> usize {
        self.tool_payload_window
            .unwrap_or(DEFAULT_MCP_TOOL_PAYLOAD_WINDOW)
    }
}

#[cfg(test)]
impl Config {
    pub fn add_custom_theme(&mut self, theme: CustomTheme) {
        self.custom_themes.push(theme);
    }
}

impl CustomProvider {
    pub fn new(id: String, display_name: String, base_url: String, mode: Option<String>) -> Self {
        Self {
            id,
            display_name,
            base_url,
            mode,
            adapter: AdapterKind::default(),
            image_protocol: None,
            max_output_tokens: None,
            max_context_tokens: None,
            prompt_cache_markers: None,
            prompt_cache_id_field: None,
        }
    }
}

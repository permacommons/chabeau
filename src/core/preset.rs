use super::config::ConfigChange;
use super::shared_selection::{ManagedItem, SelectionState};
use crate::api::{ChatMessage, Role};
use crate::core::builtin_presets;
use crate::core::config::data::{Config, Preset};
use crate::core::persona::PersonaManager;
use std::collections::HashSet;

impl ManagedItem for Preset {
    fn id(&self) -> &str {
        &self.id
    }
}

/// Manages preset state and operations
pub struct PresetManager {
    shared: SelectionState<Preset>,
    /// The IDs of those in the config file.
    own: HashSet<String>,
    /// The IDs of those that come with Chabeau, even if there is an own one instead.
    built_in: HashSet<String>,
}

impl PresetManager {
    /// Create a new PresetManager and load presets from configuration
    pub fn load_presets(config: &Config) -> Result<Self, Box<dyn std::error::Error>> {
        let mut working_config = config.clone();
        let own: HashSet<String> = config.presets.iter().map(|p| p.id.clone()).collect();
        let mut built_in = HashSet::new();

        if working_config.builtin_presets.unwrap_or(true) {
            for preset in builtin_presets::load_builtin_presets() {
                built_in.insert(preset.id.clone());
                if !own.contains(&preset.id) {
                    working_config.presets.push(preset);
                }
            }
        }

        let shared = SelectionState::load_from_config(
            &working_config,
            |cfg| &cfg.presets,
            |cfg| &cfg.default_presets,
            Config::set_default_preset,
            Config::unset_default_preset,
            "Preset",
        )?;

        Ok(Self {
            shared,
            own,
            built_in,
        })
    }

    /// Takes over a newer config, in which the preset `edited` is now called `id`.
    pub(crate) fn reload(&mut self, newer: Self, edited: Option<&str>, id: &str) {
        self.shared.reload(newer.shared, edited, id);
        self.own = newer.own;
        self.built_in = newer.built_in;
    }

    /// Whether the preset is in the config file.
    pub(crate) fn is_own(&self, id: &str) -> bool {
        self.own.contains(id)
    }

    /// Whether Chabeau comes with a preset with this ID.
    pub(crate) fn is_built_in(&self, id: &str) -> bool {
        self.built_in.contains(id)
    }

    /// Get the list of available presets
    pub fn list_presets(&self) -> &Vec<Preset> {
        self.shared.items()
    }

    /// Find a preset by its ID
    pub fn find_preset_by_id(&self, id: &str) -> Option<&Preset> {
        self.shared.find_by_id(id)
    }

    /// Set the active preset by ID
    pub fn set_active_preset(&mut self, preset_id: &str) -> Result<(), String> {
        self.shared.set_active(preset_id)
    }

    /// Clear the active preset (deactivate)
    pub fn clear_active_preset(&mut self) {
        self.shared.clear_active();
    }

    /// Get the currently active preset
    pub fn get_active_preset(&self) -> Option<&Preset> {
        self.shared.get_active()
    }

    /// Apply preset instructions to the provided messages
    /// Adds or augments system messages at the beginning/end after persona substitutions
    pub fn apply_to_messages(
        &self,
        messages: &mut Vec<ChatMessage>,
        persona_manager: &PersonaManager,
        char_name: Option<&str>,
    ) {
        let Some(active_preset) = self.shared.get_active() else {
            return;
        };

        let pre_text = active_preset.pre.trim();
        let post_text = active_preset.post.trim();

        let substituted_pre = if pre_text.is_empty() {
            None
        } else {
            let substituted = persona_manager.apply_substitutions(pre_text, char_name);
            let trimmed = substituted.trim().to_string();
            if trimmed.is_empty() {
                None
            } else {
                Some(trimmed)
            }
        };

        let substituted_post = if post_text.is_empty() {
            None
        } else {
            let substituted = persona_manager.apply_substitutions(post_text, char_name);
            let trimmed = substituted.trim().to_string();
            if trimmed.is_empty() {
                None
            } else {
                Some(trimmed)
            }
        };

        if substituted_pre.is_none() && substituted_post.is_none() {
            return;
        }

        if substituted_pre.is_some()
            && messages
                .first()
                .map(|msg| msg.role != Role::System)
                .unwrap_or(true)
        {
            messages.insert(0, ChatMessage::system(""));
        }

        if substituted_post.is_some()
            && messages
                .last()
                .map(|msg| msg.role != Role::System)
                .unwrap_or(true)
        {
            messages.push(ChatMessage::system(""));
        }

        if let Some(pre) = substituted_pre {
            if let Some(first) = messages.first_mut() {
                if first.content.trim().is_empty() {
                    first.content = pre;
                } else {
                    first.content = format!("{pre}\n\n{}", first.content);
                }
            }
        }

        if let Some(post) = substituted_post {
            if let Some(last) = messages.last_mut() {
                if last.content.trim().is_empty() {
                    last.content = post;
                } else {
                    last.content = format!("{}\n\n{post}", last.content);
                }
            }
        }
    }

    /// Get the default preset for a provider/model combination
    pub fn get_default_for_provider_model(&self, provider: &str, model: &str) -> Option<&str> {
        self.shared.get_default_for_provider_model(provider, model)
    }

    /// Set the default preset for a provider/model combination. Returns the change
    /// to save to the config file.
    pub fn set_default_for_provider_model(
        &mut self,
        provider: &str,
        model: &str,
        preset_id: &str,
    ) -> ConfigChange {
        self.shared.set_default(provider, model, preset_id)
    }

    /// Unset the default preset for a provider/model combination. Returns the
    /// change to save to the config file.
    pub fn unset_default_for_provider_model(
        &mut self,
        provider: &str,
        model: &str,
    ) -> ConfigChange {
        self.shared.unset_default(provider, model)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::config::data::{Config, Persona, Preset};

    fn create_test_config() -> Config {
        Config {
            personas: vec![Persona {
                id: "tester".to_string(),
                display_name: "Tester".to_string(),
                bio: Some("You are speaking with {{user}}.".to_string()),
            }],
            presets: vec![Preset {
                id: "focus".to_string(),
                pre: "Focus on {{user}}'s requirements.".to_string(),
                post: "Confirm actions with {{char}}.".to_string(),
            }],
            ..Default::default()
        }
    }

    #[test]
    fn test_builtin_presets_enabled_by_default() {
        let config = Config::default();
        let manager = PresetManager::load_presets(&config).expect("load presets");

        let ids: Vec<String> = manager
            .list_presets()
            .iter()
            .map(|preset| preset.id.clone())
            .collect();

        assert!(ids.contains(&"short".to_string()));
        assert!(ids.contains(&"roleplay".to_string()));
        assert!(ids.contains(&"casual".to_string()));
    }

    #[test]
    fn test_builtin_presets_can_be_disabled() {
        let config = Config {
            builtin_presets: Some(false),
            ..Default::default()
        };

        let manager = PresetManager::load_presets(&config).expect("load presets");
        assert!(manager.list_presets().is_empty());
    }

    #[test]
    fn test_user_presets_override_builtins() {
        let config = Config {
            presets: vec![Preset {
                id: "short".to_string(),
                pre: "Custom short instructions.".to_string(),
                post: String::new(),
            }],
            ..Default::default()
        };

        let manager = PresetManager::load_presets(&config).expect("load presets");
        let preset = manager
            .find_preset_by_id("short")
            .expect("custom preset to exist");

        assert_eq!(preset.pre, "Custom short instructions.");
    }

    fn create_messages() -> Vec<ChatMessage> {
        vec![ChatMessage::user("Hello")]
    }

    #[test]
    fn test_set_and_clear_active_preset() {
        let config = create_test_config();
        let mut manager = PresetManager::load_presets(&config).expect("load presets");

        assert!(manager.get_active_preset().is_none());
        manager.set_active_preset("focus").expect("set preset");
        assert_eq!(
            manager.get_active_preset().map(|p| p.id.as_str()),
            Some("focus")
        );

        manager.clear_active_preset();
        assert!(manager.get_active_preset().is_none());
    }

    #[test]
    fn test_set_active_preset_error_message_mentions_available_options() {
        let config = create_test_config();
        let mut manager = PresetManager::load_presets(&config).expect("load presets");

        let error = manager
            .set_active_preset("missing")
            .expect_err("expected failure for missing preset");

        assert!(error.contains("Preset 'missing' not found"));
        assert!(error.contains("focus"));
    }

    #[test]
    fn test_apply_to_messages_inserts_system_messages() {
        let config = create_test_config();
        let mut manager = PresetManager::load_presets(&config).expect("load presets");
        manager.set_active_preset("focus").expect("activate preset");

        let mut persona_manager = PersonaManager::load_personas(&config).expect("load personas");
        persona_manager
            .set_active_persona("tester")
            .expect("set persona");

        let mut messages = create_messages();
        manager.apply_to_messages(&mut messages, &persona_manager, Some("HelperBot"));

        assert!(messages.first().unwrap().role == Role::System);
        assert!(messages.last().unwrap().role == Role::System);
        assert!(messages[0]
            .content
            .contains("Focus on Tester\'s requirements."));
        assert!(messages
            .last()
            .unwrap()
            .content
            .contains("Confirm actions with HelperBot."));
    }

    #[test]
    fn test_apply_to_messages_skips_when_empty() {
        let mut config = create_test_config();
        config.presets[0].pre.clear();
        config.presets[0].post.clear();

        let mut manager = PresetManager::load_presets(&config).expect("load presets");
        manager.set_active_preset("focus").expect("activate preset");

        let persona_manager = PersonaManager::load_personas(&config).expect("load personas");

        let mut messages = create_messages();
        manager.apply_to_messages(&mut messages, &persona_manager, None);

        assert_eq!(messages.len(), 1);
        assert_eq!(messages[0].role, Role::User);
    }

    #[test]
    fn test_get_default_for_provider_model() {
        let mut config = create_test_config();
        config
            .default_presets
            .entry("openai".to_string())
            .or_default()
            .insert("gpt-4".to_string(), "focus".to_string());

        let manager = PresetManager::load_presets(&config).expect("load presets");
        assert_eq!(
            manager.get_default_for_provider_model("OpenAI", "gpt-4"),
            Some("focus")
        );
    }
}

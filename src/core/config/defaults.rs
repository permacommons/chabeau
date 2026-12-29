use crate::api::neutral::Effort;
use crate::api::ModelKind;
use crate::core::config::data::Config;
use std::collections::HashMap;

/// Values by provider, in lowercase, and model.
type ModelDefaults = HashMap<String, HashMap<String, String>>;

fn set_for_model(defaults: &mut ModelDefaults, provider: &str, model: String, value: String) {
    let models = defaults.entry(provider.to_lowercase()).or_default();
    models.insert(model, value);
}

fn unset_for_model(defaults: &mut ModelDefaults, provider: &str, model: &str) {
    let provider = provider.to_lowercase();
    if let Some(models) = defaults.get_mut(&provider) {
        models.remove(model);
        if models.is_empty() {
            defaults.remove(&provider);
        }
    }
}

impl Config {
    pub fn get_default_model(&self, provider: &str) -> Option<&String> {
        let normalized = provider.to_lowercase();
        self.default_models
            .get(&normalized)
            .or_else(|| self.default_models.get(provider))
    }

    pub fn set_default_model(&mut self, provider: String, model: String) {
        let normalized = provider.to_lowercase();
        self.default_models.insert(normalized.clone(), model);
        self.default_model_kinds.remove(&normalized);
        if normalized != provider {
            self.default_models.remove(&provider);
            self.default_model_kinds.remove(&provider);
        }
    }

    pub fn unset_default_model(&mut self, provider: &str) {
        let normalized = provider.to_lowercase();
        self.default_models.remove(&normalized);
        self.default_model_kinds.remove(&normalized);
        if normalized != provider {
            self.default_models.remove(provider);
            self.default_model_kinds.remove(provider);
        }
    }

    pub fn get_default_model_kind(&self, provider: &str) -> ModelKind {
        let normalized = provider.to_lowercase();
        self.default_model_kinds
            .get(&normalized)
            .or_else(|| self.default_model_kinds.get(provider))
            .copied()
            .unwrap_or_default()
    }

    pub fn set_default_model_kind(&mut self, provider: String, kind: ModelKind) {
        let normalized = provider.to_lowercase();
        self.default_model_kinds.insert(normalized.clone(), kind);
        if normalized != provider {
            self.default_model_kinds.remove(&provider);
        }
    }

    /// The saved effort level, unless it is not a known one.
    pub fn get_default_effort(&self, provider: &str, model: &str) -> Option<Effort> {
        self.default_efforts
            .get(&provider.to_lowercase())
            .and_then(|models| models.get(model))
            .and_then(|level| Effort::parse(level))
    }

    /// Saves an effort level, or forgets the saved one.
    pub fn set_default_effort(&mut self, provider: &str, model: &str, effort: Option<Effort>) {
        let efforts = &mut self.default_efforts;
        match effort {
            Some(level) => set_for_model(efforts, provider, model.into(), level.as_str().into()),
            None => unset_for_model(efforts, provider, model),
        }
    }

    pub fn get_default_character(&self, provider: &str, model: &str) -> Option<&String> {
        self.default_characters
            .get(&provider.to_lowercase())
            .and_then(|models| models.get(model))
    }

    pub fn set_default_character(
        &mut self,
        provider: String,
        model: String,
        character_name: String,
    ) {
        set_for_model(
            &mut self.default_characters,
            &provider,
            model,
            character_name,
        );
    }

    pub fn unset_default_character(&mut self, provider: &str, model: &str) {
        unset_for_model(&mut self.default_characters, provider, model);
    }

    pub fn set_default_persona(&mut self, provider: String, model: String, persona_id: String) {
        set_for_model(&mut self.default_personas, &provider, model, persona_id);
    }

    pub fn unset_default_persona(&mut self, provider: &str, model: &str) {
        unset_for_model(&mut self.default_personas, provider, model);
    }

    pub fn set_default_preset(&mut self, provider: String, model: String, preset_id: String) {
        set_for_model(&mut self.default_presets, &provider, model, preset_id);
    }

    pub fn unset_default_preset(&mut self, provider: &str, model: &str) {
        unset_for_model(&mut self.default_presets, provider, model);
    }
}

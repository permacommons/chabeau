use crate::core::config::data::Config;
use crate::core::config::ConfigChange;
use std::collections::HashMap;

pub(crate) trait ManagedItem: Clone {
    fn id(&self) -> &str;
}

/// IDs of items by provider and model, as in the config file.
type Defaults = HashMap<String, HashMap<String, String>>;

/// Puts an item into the config, in place of the one that had `old_id`. Defaults that
/// refer to that one follow if the ID changes.
pub(crate) fn put_item<T: ManagedItem>(
    items: &mut Vec<T>,
    defaults: &mut Defaults,
    old_id: Option<&str>,
    item: T,
) -> Result<(), String> {
    let id = item.id().to_string();
    let is_taken = |other: &T| other.id() == id && Some(other.id()) != old_id;
    if items.iter().any(is_taken) {
        return Err(format!("'{id}' is in use already"));
    }
    match items.iter_mut().find(|other| Some(other.id()) == old_id) {
        Some(old) => {
            for default in defaults.values_mut().flat_map(HashMap::values_mut) {
                if default == old.id() {
                    default.clone_from(&id);
                }
            }
            *old = item;
        }
        None => items.push(item),
    }
    Ok(())
}

/// Removes an item from the config. Defaults that refer to it only stay if there is still
/// an item with this ID.
pub(crate) fn remove_item<T: ManagedItem>(
    items: &mut Vec<T>,
    defaults: &mut Defaults,
    id: &str,
    keeps_defaults: bool,
) {
    items.retain(|item| item.id() != id);
    if !keeps_defaults {
        defaults.retain(|_, models| {
            let count = models.len();
            models.retain(|_, default| default != id);
            models.len() == count || !models.is_empty()
        });
    }
}

pub(crate) struct SelectionState<T: ManagedItem> {
    items: Vec<T>,
    active: Option<T>,
    defaults: HashMap<(String, String), String>,
    set_default_fn: fn(&mut Config, String, String, String),
    unset_default_fn: fn(&mut Config, &str, &str),
    item_label: &'static str,
}

impl<T: ManagedItem> SelectionState<T> {
    pub(crate) fn load_from_config(
        config: &Config,
        items_getter: impl Fn(&Config) -> &Vec<T>,
        defaults_getter: impl Fn(&Config) -> &HashMap<String, HashMap<String, String>>,
        set_default_fn: fn(&mut Config, String, String, String),
        unset_default_fn: fn(&mut Config, &str, &str),
        item_label: &'static str,
    ) -> Result<Self, Box<dyn std::error::Error>> {
        let mut defaults = HashMap::new();
        for (provider, models) in defaults_getter(config) {
            let provider_key = provider.to_lowercase();
            for (model, item_id) in models {
                defaults.insert((provider_key.clone(), model.clone()), item_id.clone());
            }
        }

        Ok(Self {
            items: items_getter(config).clone(),
            active: None,
            defaults,
            set_default_fn,
            unset_default_fn,
            item_label,
        })
    }

    /// Takes over items and defaults from a newer config. If the item with the ID `edited`
    /// is active, the one that is now called `id` is next, if there is one.
    pub(crate) fn reload(&mut self, newer: Self, edited: Option<&str>, id: &str) {
        let is_edited = |item: &T| Some(item.id()) == edited;
        let active = if self.active.as_ref().is_some_and(is_edited) {
            newer.find_by_id(id).cloned()
        } else {
            self.active.take()
        };
        *self = Self { active, ..newer };
    }

    pub(crate) fn items(&self) -> &Vec<T> {
        &self.items
    }

    pub(crate) fn find_by_id(&self, id: &str) -> Option<&T> {
        self.items.iter().find(|item| item.id() == id)
    }

    pub(crate) fn set_active(&mut self, item_id: &str) -> Result<(), String> {
        if let Some(item) = self.items.iter().find(|item| item.id() == item_id).cloned() {
            self.active = Some(item);
            Ok(())
        } else {
            let available_ids: Vec<&str> = self.items.iter().map(|item| item.id()).collect();
            Err(format!(
                "{} '{}' not found. Available {}s: {}",
                self.item_label,
                item_id,
                self.item_label.to_lowercase(),
                available_ids.join(", ")
            ))
        }
    }

    pub(crate) fn clear_active(&mut self) {
        self.active = None;
    }

    pub(crate) fn get_active(&self) -> Option<&T> {
        self.active.as_ref()
    }

    pub(crate) fn get_default_for_provider_model(
        &self,
        provider: &str,
        model: &str,
    ) -> Option<&str> {
        let key = (provider.to_lowercase(), model.to_string());
        self.defaults.get(&key).map(|s| s.as_str())
    }

    /// Sets the default and returns the change to save to the config file.
    pub(crate) fn set_default(
        &mut self,
        provider: &str,
        model: &str,
        item_id: &str,
    ) -> ConfigChange {
        let key = (provider.to_lowercase(), model.to_string());
        self.defaults.insert(key, item_id.to_string());

        let provider = provider.to_string();
        let model = model.to_string();
        let item_id = item_id.to_string();
        let setter = self.set_default_fn;
        Box::new(move |config| {
            setter(config, provider, model, item_id);
            Ok(())
        })
    }

    /// Removes the default and returns the change to save to the config file.
    pub(crate) fn unset_default(&mut self, provider: &str, model: &str) -> ConfigChange {
        let key = (provider.to_lowercase(), model.to_string());
        self.defaults.remove(&key);

        let provider = provider.to_string();
        let model = model.to_string();
        let unsetter = self.unset_default_fn;
        Box::new(move |config| {
            unsetter(config, &provider, &model);
            Ok(())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::config::data::Preset;

    fn preset(id: &str, pre: &str) -> Preset {
        Preset {
            id: id.into(),
            pre: pre.into(),
            post: String::new(),
        }
    }

    fn sample() -> Config {
        let mut config = Config {
            presets: vec![preset("one", "1"), preset("two", "2")],
            ..Config::default()
        };
        for (provider, model, id) in [("a", "x", "one"), ("a", "y", "two"), ("b", "x", "one")] {
            config.set_default_preset(provider.into(), model.into(), id.into());
        }
        config
    }

    #[test]
    fn defaults_follow_an_item_with_a_new_id() {
        let Config {
            mut presets,
            default_presets: mut defaults,
            ..
        } = sample();
        let taken = put_item(&mut presets, &mut defaults, Some("one"), preset("two", ""));
        assert_eq!(taken.unwrap_err(), "'two' is in use already");
        put_item(&mut presets, &mut defaults, Some("one"), preset("new", "3")).unwrap();
        assert_eq!(presets, [preset("new", "3"), preset("two", "2")]);
        assert_eq!(defaults["a"]["x"], "new");
        assert_eq!(defaults["a"]["y"], "two");
        assert_eq!(defaults["b"]["x"], "new");

        // One that isn't in the config is added, such as a changed built-in one.
        put_item(&mut presets, &mut defaults, Some("short"), preset("b", "")).unwrap();
        assert_eq!(presets.len(), 3);
    }

    #[test]
    fn defaults_go_with_a_removed_item() {
        let Config {
            mut presets,
            default_presets: mut defaults,
            ..
        } = sample();
        remove_item(&mut presets, &mut defaults, "two", true);
        assert_eq!(defaults["a"]["y"], "two");
        remove_item(&mut presets, &mut defaults, "one", false);
        assert!(presets.is_empty());
        assert_eq!(defaults.len(), 1, "providers without defaults go too");
        assert_eq!(defaults["a"].len(), 1);
    }
}

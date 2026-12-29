use std::collections::HashMap;
use std::path::PathBuf;

/// Metadata for a cached character card
#[derive(Debug, Clone)]
pub struct CachedCardMetadata {
    pub name: String,
    pub description: String,
}

/// Cache for character card metadata
#[derive(Clone)]
pub struct CardCache {
    metadata: HashMap<String, CachedCardMetadata>,
    cache_key: Option<String>,
    paths: HashMap<String, PathBuf>,
}

impl CardCache {
    /// Create a new empty cache
    pub fn new() -> Self {
        Self {
            metadata: HashMap::new(),
            cache_key: None,
            paths: HashMap::new(),
        }
    }

    /// Compute a cache key based on the names and modification times of the files
    fn compute_cache_key() -> Result<String, Box<dyn std::error::Error>> {
        let cards_dir = crate::character::loader::get_cards_dir();

        if !cards_dir.exists() {
            return Ok(String::new());
        }

        let mut files = Vec::new();

        for entry in std::fs::read_dir(cards_dir)? {
            let entry = entry?;
            let path = entry.path();

            if !path.is_file() {
                continue;
            }

            let modified = entry.metadata().and_then(|metadata| metadata.modified());
            files.push((entry.file_name(), modified.ok()));
        }

        files.sort();
        Ok(format!("{files:?}"))
    }

    /// Load all card metadata, using cache if valid
    pub fn get_all_metadata(
        &mut self,
    ) -> Result<Vec<CachedCardMetadata>, Box<dyn std::error::Error>> {
        let current_key = Self::compute_cache_key()?;

        // Check if cache is valid
        if self.cache_key.as_ref() == Some(&current_key) && !self.metadata.is_empty() {
            let mut result: Vec<_> = self.metadata.values().cloned().collect();
            result.sort_by(|a, b| a.name.cmp(&b.name));
            return Ok(result);
        }

        // Cache is invalid, reload
        self.metadata.clear();
        self.paths.clear();

        let cards = crate::character::loader::list_available_cards()?;

        for (name, path) in cards {
            // Load full card to get description
            if let Ok(card) = crate::character::loader::load_card(&path) {
                let metadata = CachedCardMetadata {
                    name: card.data.name.clone(),
                    description: card.data.description.clone(),
                };
                self.paths.insert(card.data.name.clone(), path.clone());
                self.metadata.insert(name, metadata);
            }
        }

        self.cache_key = Some(current_key);

        let mut result: Vec<_> = self.metadata.values().cloned().collect();
        result.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(result)
    }

    /// Get the cached path for a card with the specified name
    pub fn path_for(&self, name: &str) -> Option<&PathBuf> {
        self.paths.get(name)
    }

    /// Iterate over all cached card paths
    pub fn iter_paths(&self) -> impl Iterator<Item = (&String, &PathBuf)> {
        self.paths.iter()
    }

    /// Current cache key derived from filesystem state
    pub fn cache_key(&self) -> Option<&str> {
        self.cache_key.as_deref()
    }
}

impl Default for CardCache {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::character::test_helpers::helpers::{create_temp_cards_dir, create_test_character};
    use crate::utils::test_utils::TestEnvVarGuard;
    use std::fs;

    fn names(cache: &mut CardCache) -> Vec<String> {
        let cards = cache.get_all_metadata().unwrap();
        cards.into_iter().map(|card| card.name).collect()
    }

    #[test]
    fn cards_are_sorted_and_read_only_once() {
        let (temp_dir, cards_dir) = create_temp_cards_dir();
        let mut env = TestEnvVarGuard::new();
        env.set_var("CHABEAU_CONFIG_DIR", temp_dir.path());
        for name in ["Charlie", "Alice", "Bob"] {
            let card = serde_json::to_string(&create_test_character(name, "Hi")).unwrap();
            fs::write(cards_dir.join(format!("{name}.json")), card).unwrap();
        }

        let mut cache = CardCache::new();
        assert_eq!(names(&mut cache), ["Alice", "Bob", "Charlie"]);

        // Cards that weren't read again keep a change that is only in memory.
        cache.metadata.get_mut("Bob").unwrap().name = "Zoe".into();
        assert_eq!(names(&mut cache), ["Alice", "Charlie", "Zoe"]);

        fs::remove_file(cards_dir.join("Alice.json")).unwrap();
        assert_eq!(names(&mut cache), ["Bob", "Charlie"]);
    }

    #[test]
    fn renamed_files_are_found() {
        let (temp_dir, cards_dir) = create_temp_cards_dir();
        let mut env = TestEnvVarGuard::new();
        env.set_var("CHABEAU_CONFIG_DIR", temp_dir.path());
        let card = serde_json::to_string(&create_test_character("Alice", "Hi")).unwrap();
        let (old, new) = (cards_dir.join("old.json"), cards_dir.join("new.json"));
        fs::write(&old, card).unwrap();

        let mut cache = CardCache::new();
        names(&mut cache);
        assert_eq!(cache.path_for("Alice"), Some(&old));
        fs::rename(&old, &new).unwrap();
        names(&mut cache);
        assert_eq!(cache.path_for("Alice"), Some(&new));
    }
}

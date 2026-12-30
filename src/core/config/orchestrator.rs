use crate::core::config::data::Config;
use serde::{de::DeserializeOwned, Serialize};
use std::fs::{self, File};
use std::path::PathBuf;
use std::sync::{LazyLock, Mutex};
use std::time::SystemTime;
use toml::Table;

#[derive(Default)]
pub(crate) struct ConfigCacheState {
    config: Option<Config>,
    modified: Option<SystemTime>,
}

pub(crate) struct ConfigOrchestrator {
    path: PathBuf,
    state: Mutex<ConfigCacheState>,
}

#[cfg(not(test))]
pub(crate) static CONFIG_ORCHESTRATOR: LazyLock<ConfigOrchestrator> =
    LazyLock::new(|| ConfigOrchestrator::new(Config::get_config_path()));

#[cfg(test)]
pub(crate) static TEST_ORCHESTRATOR: LazyLock<Mutex<Option<ConfigOrchestrator>>> =
    LazyLock::new(|| Mutex::new(None));

impl ConfigOrchestrator {
    pub(crate) fn new(path: PathBuf) -> Self {
        Self {
            path,
            state: Mutex::new(ConfigCacheState::default()),
        }
    }

    pub(crate) fn load_with_cache(&self) -> Result<Config, Box<dyn std::error::Error>> {
        let mut state = self.state.lock().unwrap();
        let disk_modified = Self::modified_time(&self.path);
        if state.config.is_none() || state.modified != disk_modified {
            let config = Config::load_from_path(&self.path)?;
            state.modified = disk_modified;
            state.config = Some(config);
        }
        Ok(state.config.clone().unwrap_or_default())
    }

    /// Changes the settings that are in the file now. Nobody else can change them until the
    /// `mutator` is done, so it must not ask the user anything or load the settings itself.
    pub(crate) fn mutate<F, T>(&self, mutator: F) -> Result<T, Box<dyn std::error::Error>>
    where
        F: FnOnce(&mut Config) -> Result<T, Box<dyn std::error::Error>>,
    {
        let mut state = self.state.lock().unwrap();
        let _lock = self.lock_file();
        let mut config = Config::load_from_path(&self.path)?;
        let result = mutator(&mut config)?;
        config.save_to_path(&self.path)?;
        state.modified = Self::modified_time(&self.path);
        state.config = Some(config);
        Ok(result)
    }

    /// Keeps other Chabeaus from changing the file until the result is dropped. Without a
    /// lock, for example on some network drives, saving still works.
    fn lock_file(&self) -> Option<File> {
        fs::create_dir_all(self.path.parent()?).ok()?;
        // The file with the settings is replaced each time, so it can't be locked itself.
        let file = File::create(self.path.with_extension("lock")).ok()?;
        file.lock().ok()?;
        Some(file)
    }

    fn modified_time(path: &PathBuf) -> Option<SystemTime> {
        fs::metadata(path).ok()?.modified().ok()
    }
}

impl Config {
    #[cfg(not(test))]
    pub fn load() -> Result<Config, Box<dyn std::error::Error>> {
        CONFIG_ORCHESTRATOR.load_with_cache()
    }

    /// Loads the config set up by the test, or the default config.
    #[cfg(test)]
    pub fn load() -> Result<Config, Box<dyn std::error::Error>> {
        match TEST_ORCHESTRATOR.lock().unwrap().as_ref() {
            Some(orchestrator) => orchestrator.load_with_cache(),
            None => Ok(Config::default()),
        }
    }

    #[cfg(test)]
    pub fn load_test_safe() -> Result<Config, Box<dyn std::error::Error>> {
        Ok(Config::default())
    }

    #[cfg(not(test))]
    pub fn load_test_safe() -> Result<Config, Box<dyn std::error::Error>> {
        Self::load()
    }

    /// Replaces the config file set up by the test, if there is one.
    #[cfg(test)]
    pub fn save(&self) -> Result<(), Box<dyn std::error::Error>> {
        Self::mutate(|config| {
            *config = self.clone();
            Ok(())
        })
    }

    #[cfg(not(test))]
    pub fn mutate<F, T>(mutator: F) -> Result<T, Box<dyn std::error::Error>>
    where
        F: FnOnce(&mut Config) -> Result<T, Box<dyn std::error::Error>>,
    {
        CONFIG_ORCHESTRATOR.mutate(mutator)
    }

    #[cfg(test)]
    pub fn mutate<F, T>(mutator: F) -> Result<T, Box<dyn std::error::Error>>
    where
        F: FnOnce(&mut Config) -> Result<T, Box<dyn std::error::Error>>,
    {
        if let Some(orchestrator) = TEST_ORCHESTRATOR.lock().unwrap().as_ref() {
            orchestrator.mutate(mutator)
        } else {
            let mut config = Config::default();
            let result = mutator(&mut config)?;
            Ok(result)
        }
    }

    #[cfg(test)]
    pub(crate) fn set_test_config_path(path: PathBuf) {
        let mut guard = TEST_ORCHESTRATOR.lock().unwrap();
        *guard = Some(ConfigOrchestrator::new(path));
    }

    #[cfg(test)]
    pub(crate) fn clear_test_config_override() {
        let mut guard = TEST_ORCHESTRATOR.lock().unwrap();
        guard.take();
    }
}

/// Applies what the user changed in an entry, such as a server, to its `latest` version. The
/// other settings of the entry can have changed since `before`.
pub(crate) fn apply_changes<T: Serialize + DeserializeOwned>(
    latest: &mut T,
    before: &T,
    after: &T,
) -> Result<(), Box<dyn std::error::Error>> {
    let mut merged = Table::try_from(&*latest)?;
    let (before, after) = (Table::try_from(before)?, Table::try_from(after)?);
    for key in before.keys().chain(after.keys()) {
        if before.get(key) == after.get(key) {
            continue;
        }
        match after.get(key) {
            Some(value) => merged.insert(key.clone(), value.clone()),
            None => merged.remove(key),
        };
    }
    *latest = merged.try_into()?;
    Ok(())
}

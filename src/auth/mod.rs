//! Authentication and provider credential management.
//!
//! This module handles provider authentication using the system keyring,
//! user configuration, and environment variables. It prompts for tokens,
//! stores and removes credentials, and resolves authentication for chat
//! sessions.
//!
//! The [`AuthManager`] is the primary interface for authentication operations,
//! supporting keyring storage, environment-based auth, and custom provider
//! configuration.

use crate::core::builtin_providers::load_builtin_providers;
use crate::core::config::data::{Config, CustomProvider};
use crate::core::keyring::{open_entry, KeyringAccessError, SharedKeyringAccessError};
use crate::core::providers::{
    resolve_session, ProviderAuthSource, ProviderMetadata, ProviderProtocol, ProviderSession,
    ResolveSessionError,
};
use std::collections::{HashMap, HashSet};
use std::sync::{LazyLock, Mutex};

mod ui;

// Constants for repeated strings
const KEYRING_SERVICE: &str = "chabeau";

pub fn prompt_service_token(display_name: &str) -> Result<String, Box<dyn std::error::Error>> {
    ui::prompt_service_token(display_name)
        .map_err(|err| Box::new(err) as Box<dyn std::error::Error>)
}

pub fn prompt_provider_token(display_name: &str) -> Result<String, Box<dyn std::error::Error>> {
    ui::prompt_provider_token(display_name)
        .map_err(|err| Box::new(err) as Box<dyn std::error::Error>)
}

/// Provider metadata for authentication.
///
/// Contains the essential information needed to authenticate with and
/// connect to a chat API provider.
#[derive(Debug, Clone)]
pub struct Provider {
    /// Provider identifier (e.g., "openai", "anthropic").
    pub name: String,

    /// Base URL for API requests (e.g., `https://api.openai.com/v1`).
    pub base_url: String,

    /// Human-readable provider name for display.
    pub display_name: String,
}

/// Authentication status for a provider.
///
/// Used to report which providers have stored credentials and are
/// available for use.
#[derive(Clone, Debug)]
pub struct ProviderAuthStatus {
    /// Provider identifier.
    pub id: String,

    /// Human-readable provider name.
    pub display_name: String,

    /// Base URL for API requests.
    pub base_url: String,

    /// Whether a token is stored for this provider.
    pub has_token: bool,
}

impl Provider {
    /// Creates a new provider with the given metadata.
    pub fn new(
        name: String,
        base_url: String,
        display_name: String,
        _mode: Option<String>,
    ) -> Self {
        Self {
            name,
            base_url,
            display_name,
        }
    }
}

/// Authentication manager for handling provider credentials.
///
/// This manager combines multiple authentication sources (keyring, [`Config`],
/// environment variables) and provides APIs for managing credentials. It supports built-in [`Provider`]s (OpenAI,
/// Anthropic, etc.) and custom user-defined providers.
///
/// The manager can optionally disable keyring access for testing or when
/// the system keyring is unavailable.
///
/// See also: [`new`](Self::new), [`get_token`](Self::get_token), [`store_token`](Self::store_token)
pub struct AuthManager {
    providers: Vec<Provider>,
    config: Config,
    use_keyring: bool,
}

#[derive(Clone, Debug)]
enum KeyringCacheEntry {
    Present(String),
    Missing,
    Error(SharedKeyringAccessError),
}

impl AuthManager {
    /// Creates a new authentication manager with keyring enabled.
    ///
    /// This loads the user configuration and initializes the list of
    /// available providers (both built-in and custom).
    ///
    /// # Errors
    ///
    /// Returns an error if configuration loading fails.
    pub fn new() -> Result<Self, Box<dyn std::error::Error>> {
        Self::new_with_keyring(true)
    }

    /// Creates an authentication manager with optional keyring support.
    ///
    /// When `use_keyring` is false, credentials are only read from
    /// environment variables. This is useful for testing or when the
    /// system keyring is unavailable.
    ///
    /// # Arguments
    ///
    /// * `use_keyring` - Whether to use the system keyring for credentials
    ///
    /// # Errors
    ///
    /// Returns an error if configuration loading fails.
    pub fn new_with_keyring(use_keyring: bool) -> Result<Self, Box<dyn std::error::Error>> {
        Ok(Self::from_config(Config::load()?, use_keyring))
    }

    pub(crate) fn from_config(config: Config, use_keyring: bool) -> Self {
        // Load built-in providers from configuration
        let builtin_providers = load_builtin_providers();
        let mut providers: Vec<Provider> = builtin_providers
            .into_iter()
            .map(|bp| Provider::new(bp.id, bp.base_url, bp.display_name, bp.mode))
            .collect();

        // Add custom providers from config
        for custom_provider in config.list_custom_providers() {
            providers.push(Provider::new(
                custom_provider.id.clone(),
                custom_provider.base_url.clone(),
                custom_provider.display_name.clone(),
                custom_provider.mode.clone(),
            ));
        }

        Self {
            providers,
            config,
            use_keyring,
        }
    }

    /// Finds a provider by name (case-insensitive).
    ///
    /// # Arguments
    ///
    /// * `name` - Provider identifier to search for
    ///
    /// # Returns
    ///
    /// Returns the provider if found, or `None` if no matching provider exists.
    pub fn find_provider_by_name(&self, name: &str) -> Option<&Provider> {
        self.providers
            .iter()
            .find(|p| p.name.eq_ignore_ascii_case(name))
    }

    /// Resolve authentication information for a provider
    ///
    /// This function consolidates the common authentication resolution logic:
    /// 1. Finding authentication for a specified provider
    /// 2. Using config default provider if available
    /// 3. Falling back to first available authentication
    /// 4. Using environment variables as last resort
    pub(crate) fn resolve_provider_session(
        &self,
        provider: Option<&str>,
        config: &Config,
    ) -> Result<ProviderSession, Box<dyn std::error::Error>> {
        match resolve_session(self, config, provider) {
            Ok(session) => Ok(session),
            Err(ResolveSessionError::Provider(err)) => Err(Box::new(err)),
            Err(ResolveSessionError::Source(err)) => Err(err),
        }
    }

    /// Stores an API token for a provider in the system keyring.
    ///
    /// If keyring is disabled (e.g., in tests), this is a no-op.
    ///
    /// # Arguments
    ///
    /// * `provider_name` - Provider identifier
    /// * `token` - API key to store
    ///
    /// # Errors
    ///
    /// Returns an error if keyring access fails.
    pub fn store_token(
        &self,
        provider_name: &str,
        token: &str,
    ) -> Result<(), Box<dyn std::error::Error>> {
        if !self.use_keyring {
            return Ok(());
        }
        let entry = open_entry(KEYRING_SERVICE, provider_name)?;
        entry.set_password(token)?;
        self.cache_lookup(provider_name, KeyringCacheEntry::Present(token.to_string()));
        Ok(())
    }

    /// Removes a stored API token for a provider from the system keyring.
    ///
    /// If keyring is disabled, this is a no-op.
    pub fn remove_token(&self, provider_name: &str) -> Result<(), Box<dyn std::error::Error>> {
        self.remove_provider_auth(provider_name)
    }

    /// Retrieves an API token for a provider from the system keyring.
    ///
    /// Results are cached to avoid repeated keyring access. Returns `None`
    /// if no token is stored or if keyring is disabled.
    ///
    /// # Arguments
    ///
    /// * `provider_name` - Provider identifier
    ///
    /// # Returns
    ///
    /// Returns `Ok(Some(token))` if found, `Ok(None)` if not stored, or
    /// an error if keyring access fails.
    pub fn get_token(
        &self,
        provider_name: &str,
    ) -> Result<Option<String>, Box<dyn std::error::Error>> {
        if !self.use_keyring {
            return Ok(None);
        }
        if let Some(cached) = get_cached_entry(provider_name) {
            return match cached {
                KeyringCacheEntry::Present(token) => Ok(Some(token)),
                KeyringCacheEntry::Missing => Ok(None),
                KeyringCacheEntry::Error(err) => Err(Box::new(err)),
            };
        }
        let entry = match open_entry(KEYRING_SERVICE, provider_name) {
            Ok(entry) => entry,
            Err(err) => {
                let keyring_err = KeyringAccessError::from(err);
                let shared_err = SharedKeyringAccessError::new(keyring_err);
                self.cache_lookup(provider_name, KeyringCacheEntry::Error(shared_err.clone()));
                return Err(Box::new(shared_err));
            }
        };
        match entry.get_password() {
            Ok(token) => {
                self.cache_lookup(provider_name, KeyringCacheEntry::Present(token.clone()));
                Ok(Some(token))
            }
            Err(keyring::Error::NoEntry) => {
                self.cache_lookup(provider_name, KeyringCacheEntry::Missing);
                Ok(None)
            }
            Err(err) => {
                let keyring_err = KeyringAccessError::from(err);
                let shared_err = SharedKeyringAccessError::new(keyring_err);
                self.cache_lookup(provider_name, KeyringCacheEntry::Error(shared_err.clone()));
                Err(Box::new(shared_err))
            }
        }
    }

    pub fn get_custom_provider(&self, id: &str) -> Option<&CustomProvider> {
        self.config.get_custom_provider(id)
    }

    pub fn list_custom_providers(&self) -> Vec<(String, String, String, bool)> {
        let mut result = Vec::new();
        for custom_provider in self.config.list_custom_providers() {
            let has_token = self
                .get_token(&custom_provider.id)
                .unwrap_or(None)
                .is_some();
            result.push((
                custom_provider.id.clone(),
                custom_provider.display_name.clone(),
                custom_provider.base_url.clone(),
                has_token,
            ));
        }
        result
    }

    pub fn find_first_available_auth(&self) -> Option<(Provider, String)> {
        // Try built-in providers in order
        for provider in &self.providers {
            if let Ok(Some(token)) = self.get_token(&provider.name) {
                return Some((provider.clone(), token));
            }
        }
        None
    }

    pub fn get_auth_for_provider(
        &self,
        provider_name: &str,
    ) -> Result<Option<(String, String)>, Box<dyn std::error::Error>> {
        // First check if it's a built-in provider (case-insensitive)
        if let Some(provider) = self.find_provider_by_name(provider_name) {
            // Use the canonical provider name for token lookup
            if let Some(token) = self.get_token(&provider.name)? {
                return Ok(Some((provider.base_url.clone(), token)));
            }
        } else {
            // Check if it's a custom provider (case-sensitive for custom names)
            if let Some(custom_provider) = self.get_custom_provider(provider_name) {
                if let Some(token) = self.get_token(provider_name)? {
                    return Ok(Some((custom_provider.base_url.clone(), token)));
                }
            }
        }

        Ok(None)
    }

    fn remove_provider_auth(&self, provider_name: &str) -> Result<(), Box<dyn std::error::Error>> {
        if !self.use_keyring {
            return Ok(());
        }
        let entry = open_entry(KEYRING_SERVICE, provider_name)?;
        match entry.delete_credential() {
            Ok(()) => {
                self.cache_lookup(provider_name, KeyringCacheEntry::Missing);
                Ok(())
            }
            Err(keyring::Error::NoEntry) => {
                self.cache_lookup(provider_name, KeyringCacheEntry::Missing);
                Ok(())
            }
            Err(e) => Err(Box::new(e)),
        }
    }

    pub fn get_all_providers_with_auth_status(&self) -> (Vec<ProviderAuthStatus>, Option<String>) {
        let mut providers = Vec::new();
        let mut seen_ids = HashSet::new();

        for provider in &self.providers {
            if self.config.get_custom_provider(&provider.name).is_some() {
                continue;
            }
            let has_token = self.get_token(&provider.name).unwrap_or(None).is_some();
            providers.push(ProviderAuthStatus {
                id: provider.name.clone(),
                display_name: provider.display_name.clone(),
                base_url: provider.base_url.clone(),
                has_token,
            });
            seen_ids.insert(provider.name.clone());
        }

        for custom in self.config.list_custom_providers() {
            if !seen_ids.contains(&custom.id) {
                let has_token = self.get_token(&custom.id).unwrap_or(None).is_some();
                providers.push(ProviderAuthStatus {
                    id: custom.id.clone(),
                    display_name: custom.display_name.clone(),
                    base_url: custom.base_url.clone(),
                    has_token,
                });
            }
        }

        (providers, self.config.default_provider.clone())
    }
}

impl AuthManager {
    fn cache_lookup(&self, provider_name: &str, entry: KeyringCacheEntry) {
        if !self.use_keyring {
            return;
        }

        if let Ok(mut cache) = TOKEN_CACHE.lock() {
            cache.insert(provider_name.to_string(), entry);
        }
    }
}

fn get_cached_entry(provider_name: &str) -> Option<KeyringCacheEntry> {
    let cache = TOKEN_CACHE.lock().ok()?;
    cache.get(provider_name).cloned()
}

static TOKEN_CACHE: LazyLock<Mutex<HashMap<String, KeyringCacheEntry>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

#[cfg(test)]
pub(crate) fn set_test_token(provider_name: &str, token: &str) {
    let mut cache = TOKEN_CACHE
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    cache.insert(
        provider_name.to_string(),
        KeyringCacheEntry::Present(token.to_string()),
    );
}

#[cfg(test)]
pub(crate) fn clear_test_tokens() {
    let mut cache = TOKEN_CACHE
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    cache.clear();
}

#[cfg(test)]
pub(crate) fn set_test_recoverable_keyring_error(provider_name: &str) {
    let backend_error = std::io::Error::other("mock backend unavailable");
    let keyring_error = keyring::Error::NoStorageAccess(Box::new(backend_error));
    let mut cache = TOKEN_CACHE
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    cache.insert(
        provider_name.to_string(),
        KeyringCacheEntry::Error(SharedKeyringAccessError::new(KeyringAccessError::from(
            keyring_error,
        ))),
    );
}

impl ProviderAuthSource for AuthManager {
    fn uses_keyring(&self) -> bool {
        self.use_keyring
    }

    fn find_provider_metadata(&self, provider: &str) -> Option<ProviderMetadata> {
        if let Some(builtin) = self.find_provider_by_name(provider) {
            return Some(ProviderMetadata {
                id: builtin.name.clone(),
                display_name: builtin.display_name.clone(),
                base_url: builtin.base_url.clone(),
                protocol: ProviderProtocol::from_config(&self.config, &builtin.name),
            });
        }

        self.get_custom_provider(provider)
            .map(|custom| ProviderMetadata {
                id: custom.id.clone(),
                display_name: custom.display_name.clone(),
                base_url: custom.base_url.clone(),
                protocol: ProviderProtocol::from_config(&self.config, &custom.id),
            })
    }

    fn get_auth_for_provider(
        &self,
        provider: &str,
    ) -> Result<Option<(String, String)>, Box<dyn std::error::Error>> {
        AuthManager::get_auth_for_provider(self, provider)
    }

    fn find_first_available_auth(&self) -> Option<(ProviderMetadata, String)> {
        AuthManager::find_first_available_auth(self).map(|(provider, token)| {
            (
                ProviderMetadata {
                    protocol: ProviderProtocol::from_config(&self.config, &provider.name),
                    id: provider.name,
                    display_name: provider.display_name,
                    base_url: provider.base_url,
                },
                token,
            )
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::utils::test_utils::{with_test_config_env, TestEnvVarGuard};

    #[test]
    fn tests_do_not_share_stored_credentials() {
        let first = open_entry(KEYRING_SERVICE, "isolation-check").expect("entry");
        first.set_password("secret").expect("store");
        assert_eq!(first.get_password().expect("stored"), "secret");

        let second = open_entry(KEYRING_SERVICE, "isolation-check").expect("entry");
        assert!(matches!(
            second.get_password(),
            Err(keyring::Error::NoEntry)
        ));
    }

    #[test]
    fn env_fallback_sets_openai_provider_for_default_base() {
        with_test_config_env(|_| {
            // Ensure no default provider in config and no keyring; set explicit default base
            let mut env_guard = TestEnvVarGuard::new();
            env_guard.set_var("OPENAI_API_KEY", "sk-test");
            env_guard.set_var("OPENAI_BASE_URL", "https://api.openai.com/v1");
            let am = AuthManager::new_with_keyring(false).expect("auth manager loads");
            let cfg = Config::default();
            let session = am
                .resolve_provider_session(None, &cfg)
                .expect("env fallback should work");
            assert_eq!(session.base_url, "https://api.openai.com/v1");
            assert_eq!(session.provider_id, "openai");
            assert_eq!(session.provider_display_name, "OpenAI");
            env_guard.remove_var("OPENAI_API_KEY");
            env_guard.remove_var("OPENAI_BASE_URL");
        });
    }

    #[test]
    fn env_fallback_sets_openai_compatible_for_custom_base() {
        with_test_config_env(|_| {
            let mut env_guard = TestEnvVarGuard::new();
            env_guard.set_var("OPENAI_API_KEY", "sk-test");
            env_guard.set_var("OPENAI_BASE_URL", "https://example.com/v1");
            let am = AuthManager::new_with_keyring(false).expect("auth manager loads");
            let cfg = Config::default();
            let session = am
                .resolve_provider_session(None, &cfg)
                .expect("env fallback should work");
            assert_eq!(session.base_url, "https://example.com/v1");
            assert_eq!(session.provider_id, "openai-compatible");
            assert_eq!(session.provider_display_name, "OpenAI-compatible");
            env_guard.remove_var("OPENAI_API_KEY");
            env_guard.remove_var("OPENAI_BASE_URL");
        });
    }
}

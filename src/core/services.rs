//! Built-in external services and their API-key configuration.
//!
//! Services are lightweight, built-in integrations (currently search backends).
//! They do not support user-defined/custom service definitions.

use std::error::Error;

use keyring::Entry;

use crate::core::keyring::KeyringAccessError;

const SERVICE_KEYRING_SERVICE: &str = "chabeau-service";

#[derive(Debug, Clone, Copy)]
pub struct BuiltinService {
    pub id: &'static str,
    pub display_name: &'static str,
    pub description: &'static str,
    pub requires_api_key: bool,
    pub env_vars: &'static [&'static str],
}

const BUILTIN_SERVICES: &[BuiltinService] = &[
    BuiltinService {
        id: "brave",
        display_name: "Brave Search",
        description: "Web search API. Requires an API key.",
        requires_api_key: true,
        env_vars: &["BRAVE_SEARCH_API_KEY", "BRAVE_API_KEY"],
    },
    BuiltinService {
        id: "exa",
        display_name: "Exa Search",
        description: "Free anonymous web search. No configuration required.",
        requires_api_key: false,
        env_vars: &[],
    },
];

pub fn load_builtin_services() -> &'static [BuiltinService] {
    BUILTIN_SERVICES
}

pub fn find_builtin_service(input: &str) -> Option<&'static BuiltinService> {
    let input = input.trim();
    BUILTIN_SERVICES.iter().find(|service| {
        service.id.eq_ignore_ascii_case(input) || service.display_name.eq_ignore_ascii_case(input)
    })
}

#[derive(Debug, Clone, Copy, Default)]
pub struct ServiceTokenStore {
    use_keyring: bool,
}

impl ServiceTokenStore {
    pub fn new() -> Self {
        Self { use_keyring: true }
    }

    pub fn new_with_keyring(use_keyring: bool) -> Self {
        Self { use_keyring }
    }

    pub fn get_token(&self, service_id: &str) -> Result<Option<String>, Box<dyn Error>> {
        if !self.use_keyring {
            return Ok(None);
        }
        let entry = Entry::new(SERVICE_KEYRING_SERVICE, service_id)?;
        match entry.get_password() {
            Ok(token) => Ok(Some(token)),
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(err) => Err(Box::new(KeyringAccessError::from(err))),
        }
    }

    pub fn set_token(&self, service_id: &str, token: &str) -> Result<(), Box<dyn Error>> {
        if !self.use_keyring {
            return Ok(());
        }
        let entry = Entry::new(SERVICE_KEYRING_SERVICE, service_id)?;
        entry
            .set_password(token)
            .map_err(|err| Box::new(KeyringAccessError::from(err)) as Box<dyn Error>)
    }

    pub fn remove_token(&self, service_id: &str) -> Result<bool, Box<dyn Error>> {
        if !self.use_keyring {
            return Ok(false);
        }
        let entry = Entry::new(SERVICE_KEYRING_SERVICE, service_id)?;
        match entry.delete_credential() {
            Ok(()) => Ok(true),
            Err(keyring::Error::NoEntry) => Ok(false),
            Err(err) => Err(Box::new(KeyringAccessError::from(err))),
        }
    }
}

pub fn configured_env_var(service: &BuiltinService) -> Option<&'static str> {
    service.env_vars.iter().copied().find(|name| {
        std::env::var(name)
            .ok()
            .is_some_and(|value| !value.trim().is_empty())
    })
}

pub fn service_env_token(service: &BuiltinService) -> Option<(&'static str, String)> {
    for name in service.env_vars {
        if let Ok(value) = std::env::var(name) {
            let value = value.trim();
            if !value.is_empty() {
                return Some((*name, value.to_string()));
            }
        }
    }
    None
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ServiceKeySource {
    Environment(&'static str),
    Keyring,
}

fn resolve_service_key_with_source(
    service_id: &str,
) -> Result<Option<(String, ServiceKeySource)>, String> {
    let service =
        find_builtin_service(service_id).ok_or_else(|| format!("Unknown service: {service_id}"))?;
    if let Some((var, value)) = service_env_token(service) {
        return Ok(Some((value, ServiceKeySource::Environment(var))));
    }
    if !service.requires_api_key {
        return Ok(None);
    }
    let store = ServiceTokenStore::new_with_keyring(!cfg!(test));
    match store.get_token(service.id).map_err(|err| err.to_string())? {
        Some(value) => Ok(Some((value, ServiceKeySource::Keyring))),
        None => Ok(None),
    }
}

pub fn resolve_service_api_key(service_id: &str) -> Result<Option<String>, String> {
    Ok(resolve_service_key_with_source(service_id)?.map(|(value, _)| value))
}

pub fn service_key_source(service_id: &str) -> Result<Option<ServiceKeySource>, String> {
    Ok(resolve_service_key_with_source(service_id)?.map(|(_, source)| source))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::utils::test_utils::TestEnvVarGuard;

    #[test]
    fn builtin_services_include_brave_and_exa() {
        let services = load_builtin_services();
        assert!(services.iter().any(|service| service.id == "brave"));
        assert!(services.iter().any(|service| service.id == "exa"));
        assert!(find_builtin_service("Brave Search").is_some());
        assert!(find_builtin_service("exa").is_some());
        assert!(find_builtin_service("unknown").is_none());
    }

    #[test]
    fn service_api_key_prefers_env_then_falls_back() {
        let mut env = TestEnvVarGuard::new();
        env.remove_var("BRAVE_SEARCH_API_KEY");
        env.remove_var("BRAVE_API_KEY");
        assert_eq!(resolve_service_api_key("brave").expect("resolve"), None);
        assert_eq!(resolve_service_api_key("exa").expect("resolve"), None);

        env.set_var("BRAVE_API_KEY", "fallback-key");
        assert_eq!(
            resolve_service_api_key("brave").expect("resolve"),
            Some("fallback-key".to_string())
        );

        env.set_var("BRAVE_SEARCH_API_KEY", "primary-key");
        assert_eq!(
            resolve_service_api_key("brave").expect("resolve"),
            Some("primary-key".to_string())
        );
        assert_eq!(
            configured_env_var(find_builtin_service("brave").unwrap()),
            Some("BRAVE_SEARCH_API_KEY")
        );
    }
}

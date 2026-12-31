use crate::core::config::data::McpServerConfig;
use crate::core::keyring;
use crate::core::oauth::ClientAuthMethod;
use serde::{Deserialize, Serialize};
use std::error::Error;

const PRIVATE_VALUE: &str = "chabeau-mcp-private";
const KEYRING_SERVICE: &str = "chabeau-mcp";
const OAUTH_KEYRING_SERVICE: &str = "chabeau-mcp-oauth";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct McpOAuthGrant {
    pub access_token: String,
    #[serde(default)]
    pub refresh_token: Option<String>,
    #[serde(default)]
    pub token_type: Option<String>,
    #[serde(default)]
    pub scope: Option<String>,
    #[serde(default)]
    pub expires_at_epoch_s: Option<i64>,
    #[serde(default)]
    pub client_id: Option<String>,
    #[serde(default)]
    pub client_secret: Option<String>,
    #[serde(default)]
    pub client_auth_method: ClientAuthMethod,
    #[serde(default)]
    pub redirect_uri: Option<String>,
    pub authorization_endpoint: Option<String>,
    pub token_endpoint: Option<String>,
    pub revocation_endpoint: Option<String>,
    pub issuer: Option<String>,
    /// The identifier of the MCP server that the tokens are for.
    #[serde(default)]
    pub resource: Option<String>,
}

type TokenMemory = std::sync::Mutex<std::collections::HashMap<(String, String), String>>;

#[derive(Debug, Clone, Copy)]
pub struct McpTokenStore {
    use_keyring: bool,
    /// Stands in for the keyring if set.
    memory: Option<&'static TokenMemory>,
}

impl Default for McpTokenStore {
    fn default() -> Self {
        Self::new()
    }
}

impl McpTokenStore {
    pub fn new() -> Self {
        Self::new_with_keyring(true)
    }

    pub fn new_with_keyring(use_keyring: bool) -> Self {
        Self {
            use_keyring,
            memory: None,
        }
    }

    /// Keeps tokens until the program exits, for tests.
    pub fn new_in_memory() -> Self {
        Self {
            use_keyring: true,
            memory: Some(Box::leak(Box::default())),
        }
    }

    fn get(&self, service: &str, server_id: &str) -> Result<Option<String>, Box<dyn Error>> {
        if !self.use_keyring {
            return Ok(None);
        }
        if let Some(memory) = self.memory {
            let key = (service.to_string(), server_id.to_string());
            return Ok(memory.lock().unwrap().get(&key).cloned());
        }
        Ok(keyring::read(service, server_id)?)
    }

    fn set(&self, service: &str, server_id: &str, value: &str) -> Result<(), Box<dyn Error>> {
        if !self.use_keyring {
            return Ok(());
        }
        if let Some(memory) = self.memory {
            let key = (service.to_string(), server_id.to_string());
            memory.lock().unwrap().insert(key, value.to_string());
            return Ok(());
        }
        Ok(keyring::write(service, server_id, value)?)
    }

    fn remove(&self, service: &str, server_id: &str) -> Result<bool, Box<dyn Error>> {
        if !self.use_keyring {
            return Ok(false);
        }
        if let Some(memory) = self.memory {
            let key = (service.to_string(), server_id.to_string());
            return Ok(memory.lock().unwrap().remove(&key).is_some());
        }
        Ok(keyring::remove(service, server_id)?)
    }

    // Bind private values to the reviewed destination even across manual config edits.
    fn binding(server: &McpServerConfig) -> serde_json::Value {
        serde_json::json!([
            server.secret_name,
            server.base_url,
            server.command,
            server.args,
            server.env,
            server.headers
        ])
    }

    pub(crate) fn set_private(
        &self,
        server: &McpServerConfig,
        value: &str,
    ) -> Result<(), Box<dyn Error>> {
        let record = serde_json::to_string(&(Self::binding(server), value))?;
        self.set(PRIVATE_VALUE, &server.id, &record)
    }

    pub(crate) fn private(&self, server: &McpServerConfig) -> Result<String, String> {
        let missing = "Re-enter the private MCP value for this destination.";
        let raw = self
            .get(PRIVATE_VALUE, &server.id)
            .map_err(|_| missing)?
            .ok_or(missing)?;
        let (binding, value): (serde_json::Value, String) =
            serde_json::from_str(&raw).map_err(|_| missing)?;
        if binding != Self::binding(server) {
            return Err(missing.into());
        }
        Ok(value)
    }

    /// Attempt every removal before callers handle any individual failure.
    pub(crate) fn remove_credentials(
        &self,
        id: &str,
        include_private: bool,
    ) -> Vec<CredentialRemoval> {
        remove_credentials(include_private, |service| self.remove(service, id))
    }

    pub fn get_token(&self, server_id: &str) -> Result<Option<String>, Box<dyn Error>> {
        self.get(KEYRING_SERVICE, server_id)
    }

    pub fn set_token(&self, server_id: &str, token: &str) -> Result<(), Box<dyn Error>> {
        self.set(KEYRING_SERVICE, server_id, token)
    }

    pub fn remove_token(&self, server_id: &str) -> Result<bool, Box<dyn Error>> {
        self.remove(KEYRING_SERVICE, server_id)
    }

    pub fn get_oauth_grant(
        &self,
        server_id: &str,
    ) -> Result<Option<McpOAuthGrant>, Box<dyn Error>> {
        match self.get(OAUTH_KEYRING_SERVICE, server_id)? {
            Some(raw) => Ok(Some(serde_json::from_str(&raw)?)),
            None => Ok(None),
        }
    }

    pub fn set_oauth_grant(
        &self,
        server_id: &str,
        grant: &McpOAuthGrant,
    ) -> Result<(), Box<dyn Error>> {
        let payload = serde_json::to_string(grant)?;
        self.set(OAUTH_KEYRING_SERVICE, server_id, &payload)
    }

    pub fn remove_oauth_grant(&self, server_id: &str) -> Result<bool, Box<dyn Error>> {
        self.remove(OAUTH_KEYRING_SERVICE, server_id)
    }
}

pub(crate) struct CredentialRemoval {
    pub name: &'static str,
    pub result: Result<bool, Box<dyn Error>>,
}

fn remove_credentials(
    include_private: bool,
    mut remove: impl FnMut(&str) -> Result<bool, Box<dyn Error>>,
) -> Vec<CredentialRemoval> {
    let mut credentials = vec![
        ("OAuth grant", OAUTH_KEYRING_SERVICE),
        ("MCP token", KEYRING_SERVICE),
    ];
    if include_private {
        credentials.push(("private value", PRIVATE_VALUE));
    }
    credentials
        .into_iter()
        .map(|(name, service)| CredentialRemoval {
            name,
            result: remove(service),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cleanup_attempts_every_credential_even_after_failures() {
        let services = [OAUTH_KEYRING_SERVICE, KEYRING_SERVICE, PRIVATE_VALUE];
        for failed in services {
            let mut attempted = Vec::new();
            let results = remove_credentials(true, |service| {
                attempted.push(service.to_owned());
                if service == failed {
                    Err("locked".into())
                } else {
                    Ok(true)
                }
            });
            assert_eq!(attempted, services);
            assert_eq!(results.iter().filter(|r| r.result.is_err()).count(), 1);
        }
    }

    #[test]
    fn signing_out_preserves_the_private_value() {
        let store = McpTokenStore::new_in_memory();
        let server = crate::utils::test_utils::test_mcp_server("demo");
        store.set_private(&server, "secret").unwrap();
        store.set_token("demo", "bearer").unwrap();
        store.remove_credentials("demo", false);
        assert_eq!(store.private(&server).unwrap(), "secret");
        assert!(store.get_token("demo").unwrap().is_none());
        store.remove_credentials("demo", true);
        assert!(store.private(&server).is_err());
    }
}

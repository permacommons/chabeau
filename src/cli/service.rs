//! `chabeau service` subcommands for built-in external services.

use std::error::Error;

use super::prompts::ensure_key_storage;
use crate::auth::prompt_service_token;
use crate::cli::ServiceCommands;
use crate::core::services::{
    configured_env_var, find_builtin_service, load_builtin_services, BuiltinService,
    ServiceTokenStore,
};

fn resolve_service(input: &str) -> Result<&'static BuiltinService, Box<dyn Error>> {
    find_builtin_service(input).ok_or_else(|| {
        let available = load_builtin_services()
            .iter()
            .map(|service| service.id)
            .collect::<Vec<_>>()
            .join(", ");
        format!(
            "Unknown service '{input}'. Available built-in services: {available}. Custom services are not supported."
        )
        .into()
    })
}

fn store_for_cli() -> ServiceTokenStore {
    ServiceTokenStore::new_with_keyring(!cfg!(test))
}

pub(super) fn handle_service_command(command: ServiceCommands) -> Result<(), Box<dyn Error>> {
    let store = store_for_cli();
    match command {
        ServiceCommands::List => {
            println!("Built-in services:");
            for service in load_builtin_services() {
                let env_var = configured_env_var(service);
                let status = if !service.requires_api_key {
                    "ready (no configuration required)".to_string()
                } else if let Some(var) = env_var {
                    format!("configured (environment variable {var})")
                } else {
                    match store.get_token(service.id) {
                        Ok(Some(_)) => "configured (stored key)".to_string(),
                        Ok(None) => {
                            format!(
                                "not configured (set {} or run `chabeau service add {}`)",
                                service.env_vars.join(" / "),
                                service.id
                            )
                        }
                        Err(_) => "credential store unavailable".to_string(),
                    }
                };
                println!(
                    "  - {} ({}): {} — {}",
                    service.display_name, service.id, status, service.description
                );
            }
        }
        ServiceCommands::Add { service } => {
            let service = resolve_service(&service)?;
            if !service.requires_api_key {
                println!(
                    "{} ({}) requires no configuration and is ready to use.",
                    service.display_name, service.id
                );
                return Ok(());
            }
            if let Some(var) = configured_env_var(service) {
                println!(
                    "Note: environment variable {var} is set and takes precedence over stored keys."
                );
            }
            ensure_key_storage()?;
            let token =
                prompt_service_token(service.display_name).map_err(|err| err.to_string())?;
            store.set_token(service.id, &token)?;
            println!(
                "✅ Stored API key for {} ({})",
                service.display_name, service.id
            );
        }
        ServiceCommands::Remove { service } => {
            let service = resolve_service(&service)?;
            if !service.requires_api_key {
                println!(
                    "{} ({}) requires no configuration.",
                    service.display_name, service.id
                );
                return Ok(());
            }
            let removed = store.remove_token(service.id)?;
            if removed {
                println!(
                    "✅ Removed stored API key for {} ({})",
                    service.display_name, service.id
                );
            } else {
                println!(
                    "No stored API key found for {} ({})",
                    service.display_name, service.id
                );
            }
            if let Some(var) = configured_env_var(service) {
                println!("Note: environment variable {var} is still set.");
            }
        }
    }
    Ok(())
}

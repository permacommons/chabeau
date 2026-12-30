//! Model listing functionality
//!
//! This module handles listing available models from various providers.

use crate::api::models::{fetch_models_for_provider, sort_models};
use crate::auth::AuthManager;
use crate::core::config::data::Config;
use crate::core::providers::ProviderResolutionError;
use crate::utils::text::without_control_codes;
use chrono::{DateTime, Utc};
use std::error::Error;

pub async fn list_models(provider: Option<String>) -> Result<(), Box<dyn Error>> {
    let config = Config::load()?;
    let auth_manager = AuthManager::from_config(config.clone(), true);

    let provider = match auth_manager.resolve_provider_session(provider.as_deref(), &config) {
        Ok(values) => values,
        Err(err) => {
            if let Some(resolution_error) = err.downcast_ref::<ProviderResolutionError>() {
                eprintln!("{}", resolution_error);
                let fixes = resolution_error.quick_fixes();
                if !fixes.is_empty() {
                    eprintln!();
                    eprintln!("💡 Quick fixes:");
                    for fix in fixes {
                        eprintln!("  • {fix}");
                    }
                }
                std::process::exit(resolution_error.exit_code());
            }
            return Err(err);
        }
    };

    let provider_name = &provider.provider_display_name;

    println!("🤖 Available Models for {provider_name}");
    println!("━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━");
    println!();

    // Show default model for this provider if set
    if let Some(default_model) = config.get_default_model(&provider.provider_id) {
        println!("🎯 Default model for this provider: {default_model} (from config)");
        println!();
    }

    let client = reqwest::Client::new();
    let models_response = fetch_models_for_provider(
        &client,
        &provider.base_url,
        &provider.api_key,
        &provider.protocol.auth_mode,
        provider.protocol.image_protocol,
    )
    .await?;

    if models_response.data.is_empty() {
        println!("No models found for this provider.");
    } else {
        println!(
            "Found {} models (sorted newest first):",
            models_response.data.len()
        );
        println!();

        // Sort models by creation date (newest first), then by ID for consistent display
        let mut models = models_response.data;
        sort_models(&mut models);

        for model in models {
            println!("  • {}", without_control_codes(&model.id));
            if let Some(display_name) = &model.display_name {
                if !display_name.is_empty() && display_name != &model.id {
                    println!("    Name: {}", without_control_codes(display_name));
                }
            }
            if let Some(owned_by) = &model.owned_by {
                if !owned_by.is_empty() && owned_by != "system" {
                    println!("    Owner: {}", without_control_codes(owned_by));
                }
            }
            // Handle both created (OpenAI-style) and created_at (Anthropic-style) fields
            if let Some(created) = model.created {
                if created > 0 {
                    // Convert Unix timestamp to human-readable date
                    // Some APIs return timestamps in milliseconds, others in seconds
                    let timestamp_secs = if created > 10_000_000_000 {
                        // Likely milliseconds, convert to seconds
                        created / 1000
                    } else {
                        // Already in seconds
                        created
                    };

                    let datetime = DateTime::<Utc>::from_timestamp(timestamp_secs as i64, 0);
                    if let Some(dt) = datetime {
                        println!("    Created: {}", dt.format("%Y-%m-%d %H:%M:%S UTC"));
                    }
                }
            } else if let Some(created_at) = &model.created_at {
                if !created_at.is_empty() {
                    println!("    Created: {}", without_control_codes(created_at));
                }
            }
            println!();
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::config::data::CustomProvider;
    use crate::utils::test_utils::{reply_to_mock_http_get, with_test_config_env, TestEnvVarGuard};
    use std::time::Duration;

    #[test]
    fn model_listing_keeps_bearer_auth_for_the_environment_endpoint() {
        with_test_config_env(|_| {
            let mut env = TestEnvVarGuard::new();
            env.set_var("OPENAI_API_KEY", "environment-test-key");
            Config::mutate(|config| {
                config.default_provider = Some("openai-compatible".into());
                config.add_custom_provider(CustomProvider::new(
                    "openai-compatible".into(),
                    "Unrelated gateway".into(),
                    "https://unrelated.example/v1".into(),
                    Some("anthropic".into()),
                ));
                Ok(())
            })
            .unwrap();
            crate::auth::set_test_recoverable_keyring_error("openai-compatible");
            let headers = tokio::runtime::Builder::new_current_thread()
                .enable_all().build().unwrap().block_on(async {
                    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
                    env.set_var("OPENAI_BASE_URL", format!("http://{}/v1", listener.local_addr().unwrap()));
                    let server = tokio::spawn(async move {
                        reply_to_mock_http_get(&listener, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 11\r\nConnection: close\r\n\r\n{\"data\":[]}").await
                    });
                    tokio::time::timeout(Duration::from_secs(5), list_models(None)).await.unwrap().unwrap();
                    server.await.unwrap()
                });
            crate::auth::clear_test_tokens();
            assert!(headers.starts_with("GET /v1/models "));
            assert!(headers.contains("authorization: Bearer environment-test-key"));
            assert!(!headers.contains("x-api-key:"));
        });
    }
}

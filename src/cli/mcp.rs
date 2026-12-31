//! `chabeau mcp` subcommands: listing, adding, editing and removing MCP
//! servers, and managing their tokens and OAuth grants.

use std::error::Error;

use super::prompts::{
    ensure_key_storage, prompt_bool_with_default, prompt_optional, prompt_optional_secret,
    prompt_required, valid_id,
};
use super::{McpCommands, McpOauthCommands, McpTokenCommands};
use crate::auth::prompt_provider_token;
use crate::core::config::data::{Config, McpServerConfig};
use crate::core::config::orchestrator::apply_changes;
use crate::core::ids::id_for_name;
use crate::core::mcp_auth::McpTokenStore;
use crate::core::oauth::{
    discover_oauth, revoke_grant, store_grant, OAuthClient, OAuthDiscovery, SignIn,
};
use crate::utils::browser::open_in_browser;

const CLIENT_SECRET_PROMPT: &str = "OAuth client secret (optional): ";

pub(super) async fn handle_mcp_command(
    command: McpCommands,
    _env_only: bool,
) -> Result<(), Box<dyn Error>> {
    match command {
        McpCommands::List => handle_mcp_list(),
        McpCommands::Add { advanced } => handle_mcp_add(advanced).await,
        McpCommands::Edit { server, advanced } => handle_mcp_edit(&server, advanced),
        McpCommands::Remove { server } => handle_mcp_remove(&server),
        McpCommands::Token { command } => handle_mcp_token(command),
        McpCommands::Oauth { command } => handle_mcp_oauth(command).await,
    }
}

fn handle_mcp_list() -> Result<(), Box<dyn Error>> {
    let config = Config::load()?;
    let servers = config.list_mcp_servers();
    if servers.is_empty() {
        println!(
            "No MCP servers configured. Add `[[mcp_servers]]` to config.toml or run `chabeau mcp add`."
        );
        return Ok(());
    }

    let store = McpTokenStore::new();
    println!("Configured MCP servers:");
    for server in servers {
        let token_status = match store.get_token(&server.id) {
            Ok(Some(_)) => "token configured",
            Ok(None) => "no token",
            Err(_) => "token status unavailable",
        };
        let transport = server.transport.as_deref().unwrap_or("streamable-http");
        let enabled = if server.is_enabled() {
            "enabled"
        } else {
            "disabled"
        };
        println!(
            "  - {} ({}) [{}; {}; {}]",
            server.display_name, server.id, transport, enabled, token_status
        );
    }

    Ok(())
}

async fn handle_mcp_add(advanced: bool) -> Result<(), Box<dyn Error>> {
    let config = Config::load()?;
    if !advanced {
        println!(
            "Basic mode: advanced options are hidden. Re-run with `chabeau mcp add -a` for advanced settings."
        );
    }
    let display_name = prompt_required("Display name: ")?;
    let servers = config.mcp_servers.iter();
    let taken: Vec<_> = servers.map(|server| server.id.to_lowercase()).collect();
    let suggested_id = id_for_name(&display_name, "server", &taken);
    let id_input = prompt_optional(&format!("Server id [{suggested_id}]: "))?;
    let server_id = if id_input.is_empty() {
        suggested_id
    } else {
        valid_id("Server", &id_input)?
    };

    let check_id = |config: &Config| match config.get_mcp_server(&server_id) {
        Some(_) => Err(format!("MCP server '{server_id}' already exists")),
        None => Ok(()),
    };
    check_id(&config)?;

    let mut server = McpServerConfig {
        id: server_id.clone(),
        display_name,
        base_url: None,
        command: None,
        args: None,
        env: None,
        secret_name: None,
        headers: None,
        transport: Some(prompt_transport(None)?.to_string()),
        allowed_tools: None,
        protocol_version: None,
        enabled: Some(true),
        tool_payloads: None,
        tool_payload_window: None,
        tool_timeout: None,
        instructions: None,
        yolo: Some(false),
    };
    configure_mcp_transport_fields(&mut server, false, advanced)?;
    if advanced {
        server.enabled = Some(prompt_bool_with_default("Enabled", server.is_enabled())?);
        server.yolo = Some(prompt_bool_with_default(
            "YOLO auto-approve",
            server.is_yolo(),
        )?);
    }

    Config::mutate(|config| {
        check_id(config)?;
        config.mcp_servers.push(server.clone());
        Ok(())
    })?;
    println!(
        "✅ Added MCP server {} ({})",
        server.display_name, server.id
    );

    let is_http_transport = !matches!(server.transport.as_deref(), Some("stdio"));
    if is_http_transport
        && server
            .base_url
            .as_deref()
            .is_some_and(|url| url.starts_with("http://") || url.starts_with("https://"))
    {
        let discovery = discover_oauth(&server).await.unwrap_or_else(|err| {
            eprintln!("⚠️ Can't sign in with OAuth: {err}");
            None
        });
        if let Some(discovery) = discovery {
            println!("Detected OAuth metadata for {}.", server.display_name);
            let should_setup_oauth = prompt_bool_with_default("Configure OAuth now", true)?;
            if should_setup_oauth {
                if let Err(err) =
                    add_oauth_grant_for_server(&server, Some(discovery), advanced, None, None).await
                {
                    eprintln!("⚠️ OAuth setup skipped: {err}");
                }
            }
        } else if prompt_bool_with_default(
            "No usable OAuth metadata detected. Add bearer token now",
            false,
        )? {
            ensure_key_storage()?;
            let token =
                prompt_provider_token(&server.display_name).map_err(|err| err.to_string())?;
            McpTokenStore::new().set_token(&server.id, &token)?;
            println!("✅ Stored MCP token for {}", server.display_name);
        }
    }
    Ok(())
}

fn handle_mcp_edit(server_input: &str, advanced: bool) -> Result<(), Box<dyn Error>> {
    let config = Config::load()?;
    if !advanced {
        println!(
            "Basic mode: advanced options are hidden. Re-run with `chabeau mcp edit {server_input} -a` for advanced settings."
        );
    }
    let current = resolve_mcp_server(&config, server_input)?.clone();
    let mut server = current.clone();

    let display_name = prompt_optional(&format!("Display name [{}]: ", current.display_name))?;
    if !display_name.is_empty() {
        server.display_name = display_name;
    }

    let current_transport = current
        .transport
        .as_deref()
        .unwrap_or("streamable-http")
        .to_string();
    let transport = prompt_transport(Some(&current_transport))?;
    server.transport = Some(transport.to_string());
    configure_mcp_transport_fields(&mut server, true, advanced)?;

    if advanced {
        server.enabled = Some(prompt_bool_with_default("Enabled", current.is_enabled())?);
        server.yolo = Some(prompt_bool_with_default(
            "YOLO auto-approve",
            current.is_yolo(),
        )?);
    }

    Config::mutate(|config| {
        let mut servers = config.mcp_servers.iter_mut();
        let latest = servers.find(|candidate| candidate.id.eq_ignore_ascii_case(&server.id));
        let latest = latest.ok_or_else(|| format!("MCP server '{}' not found", server.id))?;
        apply_changes(latest, &current, &server)
    })?;
    println!(
        "✅ Updated MCP server {} ({})",
        server.display_name, server.id
    );
    Ok(())
}

fn handle_mcp_remove(server_input: &str) -> Result<(), Box<dyn Error>> {
    let config = Config::load()?;
    let server = resolve_mcp_server(&config, server_input)?.clone();
    let store = McpTokenStore::new();
    let confirmed = prompt_bool_with_default(
        &format!(
            "Remove MCP server {} ({}) from config? Any associated OAuth tokens or configuration variables will also be removed",
            server.display_name, server.id
        ),
        false,
    )?;
    if !confirmed {
        println!("Cancelled.");
        return Ok(());
    }

    Config::mutate(|config| {
        let servers = &mut config.mcp_servers;
        servers.retain(|candidate| !candidate.id.eq_ignore_ascii_case(&server.id));
        Ok(())
    })?;

    if server.secret_name.is_some() {
        store.remove_private(&server.id)?;
    }
    match store.remove_oauth_grant(&server.id) {
        Ok(true) => println!("✅ Removed stored OAuth grant for {}", server.display_name),
        Ok(false) => println!("☑️ No stored OAuth grant found for {}", server.display_name),
        Err(err) => eprintln!(
            "⚠️ Could not remove stored OAuth grant for {}: {}",
            server.display_name, err
        ),
    }
    match store.remove_token(&server.id) {
        Ok(true) => println!("✅ Removed stored MCP token for {}", server.display_name),
        Ok(false) => println!("☑️ No stored MCP token found for {}", server.display_name),
        Err(err) => eprintln!(
            "⚠️ Could not remove stored MCP token for {}: {}",
            server.display_name, err
        ),
    }

    println!(
        "✅ Removed MCP server {} ({})",
        server.display_name, server.id
    );
    Ok(())
}

fn handle_mcp_token(command: McpTokenCommands) -> Result<(), Box<dyn Error>> {
    let config = Config::load()?;
    let store = McpTokenStore::new();
    match command {
        McpTokenCommands::Add { server } => {
            let server_config = resolve_mcp_server(&config, &server)?;
            ensure_key_storage()?;
            let token = prompt_provider_token(&server_config.display_name)
                .map_err(|err| err.to_string())?;
            store.set_token(&server_config.id, &token)?;
            println!("✅ Stored MCP token for {}", server_config.display_name);
        }
        McpTokenCommands::Remove { server } => {
            let server_config = resolve_mcp_server(&config, &server)?;
            let removed = store.remove_token(&server_config.id)?;
            if removed {
                println!("✅ Removed MCP token for {}", server_config.display_name);
            } else {
                println!("No MCP token was stored for {}", server_config.display_name);
            }
        }
        McpTokenCommands::List { server } => {
            if let Some(server) = server {
                let server_config = resolve_mcp_server(&config, &server)?;
                let status = if store.get_token(&server_config.id)?.is_some() {
                    "configured"
                } else {
                    "missing"
                };
                println!(
                    "MCP token for {} ({}): {}",
                    server_config.display_name, server_config.id, status
                );
            } else {
                let servers = config.list_mcp_servers();
                if servers.is_empty() {
                    println!("No MCP servers configured.");
                    return Ok(());
                }
                println!("MCP token status:");
                for server in servers {
                    let status = if store.get_token(&server.id)?.is_some() {
                        "configured"
                    } else {
                        "missing"
                    };
                    println!("  - {} ({}): {}", server.display_name, server.id, status);
                }
            }
        }
    }

    Ok(())
}

async fn handle_mcp_oauth(command: McpOauthCommands) -> Result<(), Box<dyn Error>> {
    let config = Config::load()?;
    let store = McpTokenStore::new();
    match command {
        McpOauthCommands::List { server } => {
            if let Some(server) = server {
                let server_config = resolve_mcp_server(&config, &server)?;
                if let Some(grant) = store.get_oauth_grant(&server_config.id)? {
                    println!(
                        "MCP OAuth for {} ({}): configured",
                        server_config.display_name, server_config.id
                    );
                    let scope = grant.scope.as_deref().unwrap_or("n/a");
                    println!("  scope: {scope}");
                    let expires = grant
                        .expires_at_epoch_s
                        .map(|epoch| epoch.to_string())
                        .unwrap_or_else(|| "n/a".to_string());
                    println!("  expires_at_epoch_s: {expires}");
                } else {
                    println!(
                        "MCP OAuth for {} ({}): missing",
                        server_config.display_name, server_config.id
                    );
                }
            } else {
                let servers = config.list_mcp_servers();
                if servers.is_empty() {
                    println!("No MCP servers configured.");
                    return Ok(());
                }
                println!("MCP OAuth grant status:");
                for server in servers {
                    let status = if store.get_oauth_grant(&server.id)?.is_some() {
                        "configured"
                    } else {
                        "missing"
                    };
                    println!("  - {} ({}): {}", server.display_name, server.id, status);
                }
            }
        }
        McpOauthCommands::Add {
            server,
            advanced,
            scope,
            port,
        } => {
            let server_config = resolve_mcp_server(&config, &server)?;
            add_oauth_grant_for_server(server_config, None, advanced, scope.as_deref(), port)
                .await?;
        }
        McpOauthCommands::Remove { server } => {
            let server_config = resolve_mcp_server(&config, &server)?;
            remove_oauth_grant_for_server(server_config).await?;
        }
    }
    Ok(())
}

async fn add_oauth_grant_for_server(
    server: &McpServerConfig,
    discovery: Option<OAuthDiscovery>,
    advanced: bool,
    additional_scope: Option<&str>,
    port: Option<u16>,
) -> Result<(), Box<dyn Error>> {
    let store = McpTokenStore::new();
    let discovery = match discovery {
        Some(discovery) => discovery,
        None => discover_oauth(server).await?.ok_or_else(|| {
            format!(
                "No OAuth metadata discovered for {} ({})",
                server.display_name, server.id
            )
        })?,
    };

    let previous = store.get_oauth_grant(&server.id)?;
    if previous.is_some() {
        println!(
            "OAuth grant already exists for {} ({}).",
            server.display_name, server.id
        );
        if !prompt_bool_with_default("Remove it and sign in again", false)? {
            println!("Cancelled.");
            return Ok(());
        }
    }
    ensure_key_storage()?;
    let scope = additional_scope.unwrap_or_default();
    let sign_in = SignIn::new(discovery, previous.as_ref(), scope, port, !advanced)
        .await
        .map_err(|err| format!("{err}. You can choose a port with `--port`."))?;
    for warning in &sign_in.warnings {
        eprintln!("⚠️ {warning} Continuing without it.");
    }
    let client = match sign_in.known_client.clone() {
        Some(client) => {
            println!("Using the stored OAuth client. To use another one, add `-a`.");
            client
        }
        None => choose_oauth_client(&sign_in, &server.id, advanced).await?,
    };

    if previous.is_some() {
        remove_oauth_grant_for_server(server).await?;
    }
    let redirect_uri = sign_in.redirect_uri();
    let grant = sign_in
        .finish(&client, |url| {
            if open_in_browser(url).is_ok() {
                println!("Opened OAuth authorization URL in your browser.");
            } else {
                eprintln!(
                    "⚠️ Could not launch browser automatically. Open this URL manually:\n{url}"
                );
            }
            println!("Waiting for OAuth redirect on {redirect_uri} ...");
        })
        .await?;
    store_grant(&store, &server.id, &grant)?;
    println!("✅ Stored OAuth grant for {}", server.display_name);
    Ok(())
}

/// Lets Chabeau identify itself to the authorization server, or asks for an existing registration.
async fn choose_oauth_client(
    sign_in: &SignIn,
    server_id: &str,
    advanced: bool,
) -> Result<OAuthClient, Box<dyn Error>> {
    let redirect_uri = sign_in.redirect_uri();
    if advanced {
        println!("Redirect URI: {redirect_uri}");
        let client_id = prompt_optional("OAuth client id (optional): ")?;
        if !client_id.is_empty() {
            let secret = prompt_optional_secret(CLIENT_SECRET_PROMPT)?;
            return Ok(sign_in.client(&client_id, &secret)?);
        }
    }
    if sign_in.can_identify() {
        if !advanced {
            println!(
                "Identifying Chabeau automatically. To provide a client id yourself, run `chabeau mcp oauth add {server_id} -a`."
            );
        }
        match sign_in.identify().await {
            Ok(client) => return Ok(client),
            Err(err) => eprintln!("⚠️ {err}"),
        }
    } else {
        println!("The authorization server doesn't offer a way for Chabeau to identify itself.");
    }
    println!(
        "Register Chabeau with the authorization server, with this redirect URI: {redirect_uri}"
    );
    println!("If it has to be the same every time, choose a port with `--port`.");
    let client_id = prompt_optional("OAuth client id: ")?;
    if client_id.is_empty() {
        return Err("Signing in requires an OAuth client id.".into());
    }
    let secret = prompt_optional_secret(CLIENT_SECRET_PROMPT)?;
    Ok(sign_in.client(&client_id, &secret)?)
}

async fn remove_oauth_grant_for_server(server: &McpServerConfig) -> Result<(), Box<dyn Error>> {
    let store = McpTokenStore::new();
    let grant = match store.get_oauth_grant(&server.id)? {
        Some(grant) => grant,
        None => {
            println!("No OAuth grant stored for {}.", server.display_name);
            return Ok(());
        }
    };

    match revoke_grant(&grant).await {
        Ok(()) => println!("OAuth token revoked at server endpoint."),
        Err(err) => eprintln!("⚠️ Couldn't revoke the token: {err}. Removing local grant only."),
    }

    store.remove_oauth_grant(&server.id)?;
    let _ = store.remove_token(&server.id)?;
    println!("✅ Removed OAuth grant for {}", server.display_name);
    Ok(())
}

fn prompt_transport(current: Option<&str>) -> Result<&'static str, Box<dyn Error>> {
    let default = current.unwrap_or("streamable-http");
    loop {
        let input = prompt_optional(&format!("Transport [streamable-http|stdio] [{default}]: "))?;
        let normalized = if input.is_empty() {
            default.to_ascii_lowercase()
        } else {
            input.to_ascii_lowercase()
        };
        match normalized.as_str() {
            "streamable-http" | "streamable_http" | "http" => return Ok("streamable-http"),
            "stdio" => return Ok("stdio"),
            _ => println!("Unsupported transport. Enter streamable-http or stdio."),
        }
    }
}

fn configure_mcp_transport_fields(
    server: &mut McpServerConfig,
    is_edit: bool,
    advanced: bool,
) -> Result<(), Box<dyn Error>> {
    match server.transport.as_deref().unwrap_or("streamable-http") {
        "stdio" => {
            server.base_url = None;
            server.headers = None;
            let command_prompt = if is_edit {
                format!(
                    "Command [{}]: ",
                    server.command.as_deref().unwrap_or_default()
                )
            } else {
                "Command: ".to_string()
            };
            let command_input = prompt_optional(&command_prompt)?;
            if is_edit {
                if !command_input.is_empty() {
                    server.command = Some(command_input);
                }
            } else if command_input.is_empty() {
                return Err("Command cannot be empty for stdio transport.".into());
            } else {
                server.command = Some(command_input);
            }

            if advanced {
                let args_default = server
                    .args
                    .as_ref()
                    .map(|args| args.join(" "))
                    .unwrap_or_default();
                let args_input =
                    prompt_optional(&format!("Args (space-separated) [{}]: ", args_default))?;
                if !args_input.is_empty() {
                    server.args = Some(
                        args_input
                            .split_whitespace()
                            .map(ToString::to_string)
                            .collect(),
                    );
                } else if !is_edit {
                    server.args = None;
                }
            }

            if advanced {
                let env_default = server
                    .env
                    .as_ref()
                    .map(|env| {
                        let mut pairs: Vec<String> = env
                            .iter()
                            .map(|(key, value)| format!("{key}={value}"))
                            .collect();
                        pairs.sort();
                        pairs.join(",")
                    })
                    .unwrap_or_default();
                let env_input = prompt_optional(&format!(
                    "Env (KEY=VALUE, comma-separated) [{}]: ",
                    env_default
                ))?;
                if !env_input.is_empty() {
                    server.env = Some(parse_key_value_pairs(
                        &env_input,
                        "env entry",
                        "Environment variable name",
                    )?);
                } else if !is_edit {
                    server.env = None;
                }
            }
        }
        _ => {
            server.command = None;
            server.args = None;
            server.env = None;
            let base_prompt = if is_edit {
                format!(
                    "Base URL [{}]: ",
                    server.base_url.as_deref().unwrap_or_default()
                )
            } else {
                "Base URL: ".to_string()
            };
            let base_input = prompt_optional(&base_prompt)?;
            if is_edit {
                if !base_input.is_empty() {
                    server.base_url = Some(base_input);
                }
                if server.base_url.as_deref().unwrap_or_default().is_empty() {
                    return Err("Base URL cannot be empty for HTTP transport.".into());
                }
            } else if base_input.is_empty() {
                return Err("Base URL cannot be empty for HTTP transport.".into());
            } else {
                server.base_url = Some(base_input);
            }

            if advanced {
                let headers_default = server
                    .headers
                    .as_ref()
                    .map(format_key_value_pairs)
                    .unwrap_or_default();
                let headers_input = prompt_optional(&format!(
                    "HTTP headers (KEY=VALUE, comma-separated, optional) [{}]: ",
                    headers_default
                ))?;
                if !headers_input.is_empty() {
                    server.headers = Some(parse_key_value_pairs(
                        &headers_input,
                        "header entry",
                        "Header name",
                    )?);
                } else if !is_edit {
                    server.headers = None;
                }
            }
        }
    }

    if advanced {
        let protocol_default = server.protocol_version.as_deref().unwrap_or_default();
        let protocol_input = prompt_optional(&format!(
            "Protocol version (optional) [{}]: ",
            protocol_default
        ))?;
        if !protocol_input.is_empty() {
            server.protocol_version = Some(protocol_input);
        } else if !is_edit {
            server.protocol_version = None;
        }

        let timeout_input = prompt_optional(&format!(
            "Seconds after which tool calls without progress end (0 = no limit) [{}]: ",
            server.tool_timeout.unwrap_or(0)
        ))?;
        if !timeout_input.is_empty() {
            let seconds: u64 = timeout_input
                .parse()
                .map_err(|_| format!("'{timeout_input}' is not a number of seconds"))?;
            server.tool_timeout = (seconds > 0).then_some(seconds);
        }

        let label = "Send the server's instructions to the model";
        let sends_instructions = prompt_bool_with_default(label, server.sends_instructions())?;
        server.instructions = (!sends_instructions).then_some(false);

        let tools_default = server
            .allowed_tools
            .as_ref()
            .map(|tools| tools.join(","))
            .unwrap_or_default();
        let tools_input = prompt_optional(&format!(
            "Allowed tools (comma-separated, optional) [{}]: ",
            tools_default
        ))?;
        if !tools_input.is_empty() {
            let tools: Vec<String> = tools_input
                .split(',')
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .map(ToString::to_string)
                .collect();
            server.allowed_tools = if tools.is_empty() { None } else { Some(tools) };
        } else if !is_edit {
            server.allowed_tools = None;
        }
    }

    Ok(())
}

pub(super) fn parse_key_value_pairs(
    input: &str,
    entry_label: &str,
    key_label: &str,
) -> Result<std::collections::HashMap<String, String>, Box<dyn Error>> {
    let mut pairs = std::collections::HashMap::new();
    for pair in input
        .split(',')
        .map(str::trim)
        .filter(|segment| !segment.is_empty())
    {
        let Some((key, value)) = pair.split_once('=') else {
            return Err(format!("Invalid {entry_label} '{pair}'. Expected KEY=VALUE.").into());
        };
        let key = key.trim();
        if key.is_empty() {
            return Err(format!("{key_label} cannot be empty.").into());
        }
        pairs.insert(key.to_string(), value.trim().to_string());
    }
    Ok(pairs)
}

fn format_key_value_pairs(pairs: &std::collections::HashMap<String, String>) -> String {
    let mut formatted: Vec<String> = pairs
        .iter()
        .map(|(key, value)| format!("{key}={value}"))
        .collect();
    formatted.sort();
    formatted.join(",")
}

fn resolve_mcp_server<'a>(
    config: &'a Config,
    input: &str,
) -> Result<&'a McpServerConfig, Box<dyn Error>> {
    if let Some(server) = config.get_mcp_server(input) {
        return Ok(server);
    }

    let known: Vec<String> = config
        .list_mcp_servers()
        .iter()
        .map(|server| format!("{} ({})", server.display_name, server.id))
        .collect();

    eprintln!("❌ MCP server '{}' not found.", input);
    if known.is_empty() {
        eprintln!("   Add MCP servers to config.toml first.");
    } else {
        eprintln!("   Available MCP servers:");
        for server in known {
            eprintln!("   {}", server);
        }
    }
    std::process::exit(1);
}

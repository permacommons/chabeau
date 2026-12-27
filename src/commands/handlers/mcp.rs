use super::{add_info_and_focus, required_arg, usage_status};
use crate::app::{App, AppCommand, BlockingJob};
use crate::commands::mcp_prompt_parser::{parse_prompt_args, validate_prompt_args};
use crate::commands::registry::CommandInvocation;
use crate::commands::CommandResult;
use crate::core::config::data::McpServerConfig;
use crate::core::config::ConfigChange;
use crate::core::mcp_auth::McpTokenStore;
use crate::core::message::AppMessageKind;
use crate::core::tool_call::McpPromptRequest;
use crate::ui::form::{Field, FieldValue, Form, FormOutcome};
use rust_mcp_schema::{Prompt, PromptArgument};
use std::collections::HashMap;

const USAGE_MCP: &str = "Usage: /mcp <server-id> [on|off|forget]";
const USAGE_YOLO: &str = "Usage: /yolo <server-id|tools> [on|off]";

pub(crate) fn handle_prompt_invocation(app: &mut App, input: &str) -> Option<CommandResult> {
    let trimmed = input.trim();
    if !trimmed.starts_with('/') {
        return None;
    }

    if app.session.mcp_disabled {
        app.conversation()
            .set_status("MCP: **disabled for this session**".to_string());
        return Some(CommandResult::Continue);
    }

    let without_slash = trimmed.trim_start_matches('/');
    let mut parts = without_slash.splitn(2, char::is_whitespace);
    let command = parts.next().unwrap_or("");
    let args_str = parts.next().unwrap_or("").trim();

    let (server_id, prompt_name) = command.split_once(':')?;
    if server_id.is_empty() || prompt_name.is_empty() {
        return None;
    }

    let (server_id_label, server_name, prompts) = match app.mcp.server(server_id) {
        Some(server) => (
            server.config.id.clone(),
            server.config.display_name.clone(),
            server.cached_prompts.clone(),
        ),
        None => {
            app.conversation()
                .set_status(format!("No MCP server '{}'.", server_id));
            return Some(CommandResult::Continue);
        }
    };

    let Some(prompts) = prompts else {
        app.conversation().set_status(format!(
            "No cached prompts for MCP server '{}'.",
            server_id_label
        ));
        return Some(CommandResult::Continue);
    };
    let Some(prompt) = prompts
        .prompts
        .iter()
        .find(|p| p.name.eq_ignore_ascii_case(prompt_name))
    else {
        app.conversation().set_status(format!(
            "No MCP prompt '{}' on server '{}'.",
            prompt_name, server_id_label
        ));
        return Some(CommandResult::Continue);
    };

    let parsed_args = match parse_prompt_args(args_str, &prompt.arguments) {
        Ok(map) => map,
        Err(err) => {
            app.conversation().set_status(err);
            return Some(CommandResult::Continue);
        }
    };

    if let Err(err) = validate_prompt_args(&parsed_args, &prompt.arguments) {
        app.conversation().set_status(err);
        return Some(CommandResult::Continue);
    }

    let is_missing = |arg: &PromptArgument| {
        arg.required.unwrap_or(false) && !parsed_args.contains_key(&arg.name)
    };
    if prompt.arguments.iter().any(is_missing)
        || (parsed_args.is_empty() && !prompt.arguments.is_empty())
    {
        let form = prompt_form(&server_name, prompt, &parsed_args);
        let prompt_name = prompt.name.clone();
        app.forms.open(form, move |_, outcome, _| {
            Some(AppCommand::RunMcpPrompt(McpPromptRequest {
                server_id: server_id_label,
                prompt_name,
                arguments: prompt_arguments(outcome)?,
            }))
        });
        return Some(CommandResult::Continue);
    }

    Some(CommandResult::RunMcpPrompt(McpPromptRequest {
        server_id: server_id_label,
        prompt_name: prompt.name.clone(),
        arguments: parsed_args,
    }))
}

/// Asks for the arguments of a prompt, starting with those that are known.
fn prompt_form(server_name: &str, prompt: &Prompt, known: &HashMap<String, String>) -> Form {
    let name = |title: &Option<String>, name: &str| {
        let title = title.as_deref().filter(|title| !title.trim().is_empty());
        title.unwrap_or(name).to_owned()
    };
    let title = name(&prompt.title, &prompt.name);
    let form = Form::new(format!("{title} ({server_name})"))
        .text(prompt.description.as_deref().unwrap_or_default())
        .submit_label(Some("run"));
    prompt.arguments.iter().fold(form, |form, arg| {
        let value = known.get(&arg.name).map_or("", String::as_str);
        form.field(
            Field::text(&arg.name, name(&arg.title, &arg.name), value)
                .description(arg.description.as_deref().unwrap_or_default())
                .required(arg.required.unwrap_or(false)),
        )
    })
}

/// Returns `None` if the user closed the form.
fn prompt_arguments(outcome: FormOutcome) -> Option<HashMap<String, String>> {
    let FormOutcome::Submitted(values) = outcome else {
        return None;
    };
    let arguments = values.into_iter().filter_map(|(name, value)| match value {
        FieldValue::Text(text) => Some((name, text)),
        _ => None,
    });
    Some(arguments.collect())
}

pub(crate) fn handle_mcp(app: &mut App, invocation: CommandInvocation<'_>) -> CommandResult {
    let Some(server_id) = invocation.arg(0) else {
        return handle_mcp_list(app);
    };

    match invocation.args_len() {
        1 => handle_mcp_server(app, server_id),
        2 => {
            let Some(arg) = required_arg(app, &invocation, 1, USAGE_MCP) else {
                return CommandResult::Continue;
            };
            match arg.to_ascii_lowercase().as_str() {
                "on" => handle_mcp_toggle(app, server_id, true),
                "off" => handle_mcp_toggle(app, server_id, false),
                "forget" => handle_mcp_forget(app, server_id),
                _ => usage_status(app, USAGE_MCP),
            }
        }
        _ => usage_status(app, USAGE_MCP),
    }
}

pub(crate) fn handle_yolo(app: &mut App, invocation: CommandInvocation<'_>) -> CommandResult {
    if invocation.args_len() == 0 || invocation.args_len() > 2 {
        return usage_status(app, USAGE_YOLO);
    }

    let Some(server_id) = required_arg(app, &invocation, 0, USAGE_YOLO) else {
        return CommandResult::Continue;
    };

    if server_id.eq_ignore_ascii_case("tools") {
        return handle_tools_yolo(app, &invocation, USAGE_YOLO);
    }

    let Some(server) = app.mcp.server(server_id) else {
        app.conversation()
            .set_status(format!("Unknown MCP server: {}", server_id));
        return CommandResult::Continue;
    };
    let server_label = server.config.id.clone();
    let current_yolo = server.config.is_yolo();

    if invocation.args_len() == 1 {
        let mut output = format!("## MCP YOLO for {}\n", server.config.display_name);
        output.push_str(&format!("Server id: `{}`\n", server_label));
        output.push_str(&format!(
            "YOLO: {}\n",
            if current_yolo {
                "**enabled**"
            } else {
                "disabled"
            }
        ));
        output.push_str(&format!(
            "Toggle with `/yolo {} on|off` (saved to config.toml).\n",
            server_label
        ));
        return add_info_and_focus(app, output);
    }

    let Some(arg) = required_arg(app, &invocation, 1, USAGE_YOLO) else {
        return CommandResult::Continue;
    };
    let new_state = match arg.to_ascii_lowercase().as_str() {
        "on" => true,
        "off" => false,
        _ => return usage_status(app, USAGE_YOLO),
    };

    if let Some(server) = app.mcp.server_mut(server_id) {
        server.config.yolo = Some(new_state);
    }
    if let Some(server) = app
        .config
        .mcp_servers
        .iter_mut()
        .find(|server| server.id.eq_ignore_ascii_case(server_id))
    {
        server.yolo = Some(new_state);
    }

    let change = change_server_config(server_id, move |server| server.yolo = Some(new_state));

    let state_word = if new_state { "enabled" } else { "disabled" };
    CommandResult::Blocking(BlockingJob::save_config(change, move |app, saved, _| {
        app.conversation().set_status(format!(
            "YOLO {} for {} ({})",
            state_word,
            server_label,
            persist_note(&saved)
        ));
        CommandResult::Continue
    }))
}

fn handle_tools_yolo(
    app: &mut App,
    invocation: &CommandInvocation<'_>,
    usage: &'static str,
) -> CommandResult {
    let current = app.config.builtin_tools.yolo;
    if invocation.args_len() == 1 {
        let output = format!(
            "## YOLO for built-in tools\nYOLO: {}\nToggle with `/yolo tools on|off` (saved to config.toml).\n",
            if current { "**enabled**" } else { "disabled" }
        );
        return add_info_and_focus(app, output);
    }
    let Some(arg) = invocation.arg(1) else {
        return usage_status(app, usage);
    };
    let new_state = match arg.to_ascii_lowercase().as_str() {
        "on" => true,
        "off" => false,
        _ => return usage_status(app, usage),
    };
    app.config.builtin_tools.yolo = new_state;
    CommandResult::Blocking(BlockingJob::save_config(
        move |cfg| {
            cfg.builtin_tools.yolo = new_state;
            Ok(())
        },
        move |app, saved, _| {
            app.conversation().set_status(format!(
                "YOLO {} for built-in tools ({})",
                if new_state { "enabled" } else { "disabled" },
                persist_note(&saved)
            ));
            CommandResult::Continue
        },
    ))
}

fn handle_mcp_list(app: &mut App) -> CommandResult {
    let servers: Vec<_> = app.mcp.servers().collect();
    let mut output = String::from("## MCP servers\n");
    if app.session.mcp_disabled {
        output.push_str("MCP: **disabled for this session**\n");
    } else {
        output.push_str("MCP: enabled\n");
    }
    output.push('\n');
    if servers.is_empty() {
        output.push_str("No MCP servers configured. Add `[[mcp_servers]]` to config.toml.\n");
        app.conversation()
            .add_command_output(AppMessageKind::Info, output);
        return CommandResult::ContinueWithTranscriptFocus;
    }

    for server in servers {
        let disabled_marker = if server.config.is_enabled() {
            ""
        } else {
            " — **disabled**"
        };
        let yolo_marker = if server.config.is_yolo() {
            " — **YOLO**"
        } else {
            ""
        };
        output.push_str(&format!(
            "- **{}** ({}){}{}\n",
            server.config.id, server.config.display_name, disabled_marker, yolo_marker
        ));
    }
    output
        .push_str("\nUse `/mcp <server-id>` to fetch tools, resources, prompts, and templates.\n");

    app.conversation()
        .add_command_output(AppMessageKind::Info, output);
    CommandResult::ContinueWithTranscriptFocus
}

fn handle_mcp_server(app: &mut App, server_id: &str) -> CommandResult {
    if app.mcp.server(server_id).is_none() {
        app.conversation()
            .set_status(format!("Unknown MCP server: {}", server_id));
        return CommandResult::Continue;
    }

    if app.session.mcp_disabled {
        if let Some(server) = app.mcp.server(server_id) {
            let mut output = format!("## MCP for {}\n", server.config.display_name);
            output.push_str("MCP: **disabled for this session**\n");
            output.push_str(&format!("Server id: `{}`\n", server.config.id));
            output.push_str(&format!(
                "YOLO: {}\n",
                if server.config.is_yolo() {
                    "**enabled**"
                } else {
                    "disabled"
                }
            ));
            output.push('\n');
            return add_info_and_focus(app, output);
        }
    }

    if let Some(server) = app.mcp.server(server_id) {
        if !server.config.is_enabled() {
            let mut output = format!("## MCP for {}\n", server.config.display_name);
            output.push_str("MCP: **disabled**\n");
            output.push_str(&format!("Server id: `{}`\n", server.config.id));
            output.push_str("Status: disabled\n");
            output.push_str(&format!(
                "YOLO: {}\n",
                if server.config.is_yolo() {
                    "**enabled**"
                } else {
                    "disabled"
                }
            ));
            output.push('\n');
            return add_info_and_focus(app, output);
        }
    }

    app.conversation()
        .set_status("Refreshing MCP data...".to_string());
    app.ui.begin_activity(crate::app::ActivityKind::McpRefresh);
    CommandResult::RefreshMcp {
        server_id: server_id.to_string(),
    }
}

fn handle_mcp_toggle(app: &mut App, server_id: &str, new_state: bool) -> CommandResult {
    let Some(server) = app.mcp.server(server_id) else {
        app.conversation()
            .set_status(format!("Unknown MCP server: {}", server_id));
        return CommandResult::Continue;
    };
    let was_enabled = server.config.is_enabled();
    let server_label = server.config.id.clone();

    if let Some(server) = app.mcp.server_mut(server_id) {
        server.config.enabled = Some(new_state);
        if !new_state {
            clear_mcp_runtime_state(server);
        }
    }
    if let Some(server) = app
        .config
        .mcp_servers
        .iter_mut()
        .find(|server| server.id.eq_ignore_ascii_case(server_id))
    {
        server.enabled = Some(new_state);
    }

    let change = change_server_config(server_id, move |server| server.enabled = Some(new_state));

    let state_word = if new_state { "enabled" } else { "disabled" };
    let server_id = server_id.to_string();
    CommandResult::Blocking(BlockingJob::save_config(change, move |app, saved, _| {
        let persist_note = persist_note(&saved);
        if new_state && !was_enabled && !app.session.mcp_disabled {
            app.conversation().set_status(format!(
                "Refreshing MCP data for {} ({})",
                server_label, persist_note
            ));
            app.ui.begin_activity(crate::app::ActivityKind::McpRefresh);
            return CommandResult::RefreshMcp { server_id };
        }

        app.conversation().set_status(format!(
            "MCP {} for {} ({})",
            state_word, server_label, persist_note
        ));
        CommandResult::Continue
    }))
}

fn handle_mcp_forget(app: &mut App, server_id: &str) -> CommandResult {
    let Some(server) = app.mcp.server(server_id) else {
        app.conversation()
            .set_status(format!("Unknown MCP server: {}", server_id));
        return CommandResult::Continue;
    };
    let server_label = server.config.id.clone();

    if let Some(server) = app.mcp.server_mut(server_id) {
        server.config.enabled = Some(false);
        clear_mcp_runtime_state(server);
    }
    if let Some(server) = app
        .config
        .mcp_servers
        .iter_mut()
        .find(|server| server.id.eq_ignore_ascii_case(server_id))
    {
        server.enabled = Some(false);
    }

    let change = change_server_config(server_id, |server| server.enabled = Some(false));

    app.mcp_permissions.clear_server(server_id);
    crate::core::tool_history::forget_server(&mut app.ui.messages, server_id);
    app.ui.invalidate_prewrap_cache();

    CommandResult::Blocking(BlockingJob::save_config(change, move |app, saved, _| {
        app.conversation().set_status(format!(
            "Forgot MCP data for {} ({})",
            server_label,
            persist_note(&saved)
        ));
        CommandResult::Continue
    }))
}

/// Edits one server's entry in the config file, which must already exist.
fn change_server_config(
    server_id: &str,
    change: impl FnOnce(&mut McpServerConfig) + Send + 'static,
) -> ConfigChange {
    let server_id = server_id.to_string();
    Box::new(move |config| {
        let server = config
            .mcp_servers
            .iter_mut()
            .find(|server| server.id.eq_ignore_ascii_case(&server_id))
            .ok_or("MCP server is not in the config file")?;
        change(server);
        Ok(())
    })
}

fn persist_note(saved: &Result<(), String>) -> &'static str {
    if saved.is_ok() {
        "saved to config.toml"
    } else {
        "config.toml not saved"
    }
}

fn clear_mcp_runtime_state(server: &mut crate::mcp::client::McpServerState) {
    server.clear_runtime_state();
}

pub(crate) fn build_mcp_server_output(
    server: &crate::mcp::client::McpServerState,
    keyring_enabled: bool,
    token_store: &McpTokenStore,
) -> String {
    let mut output = format!("## MCP for {}\n", server.config.display_name);
    if server.config.is_enabled() {
        output.push_str("MCP: enabled\n");
    } else {
        output.push_str("MCP: **disabled**\n");
    }
    output.push_str(&format!("Server id: `{}`\n", server.config.id));
    output.push_str(&format!(
        "Status: {}\n",
        if server.config.is_enabled() {
            "enabled"
        } else {
            "disabled"
        }
    ));
    output.push_str(&format!(
        "YOLO: {}\n",
        if server.config.is_yolo() {
            "**enabled** (permission prompts bypassed)"
        } else {
            "disabled"
        }
    ));
    output.push_str(&format!(
        "Transport: {}\n",
        server
            .config
            .transport
            .as_deref()
            .unwrap_or("streamable-http")
    ));
    output.push_str(&format!(
        "Connected: {}\n",
        if server.connected { "yes" } else { "no" }
    ));
    if let Some(version) = &server.negotiated_protocol_version {
        output.push_str(&format!("MCP version: {version}\n"));
    }
    match crate::mcp::client::McpTransportKind::from_config(&server.config) {
        Ok(crate::mcp::client::McpTransportKind::Stdio) => {
            output.push_str("Token: not used (stdio)\n");
        }
        _ if keyring_enabled => match token_store.get_token(&server.config.id) {
            Ok(Some(_)) => output.push_str("Token: present\n"),
            Ok(None) => output.push_str("Token: missing\n"),
            Err(err) => output.push_str(&format!("Token: error ({})\n", err)),
        },
        _ => output.push_str("Token: unknown (keyring disabled)\n"),
    }

    let (tools_cap, resources_cap, prompts_cap, cap_reported) = server_capability_statuses(server);

    output.push('\n');
    match server.config.allowed_tools.as_ref() {
        Some(allowed) if allowed.is_empty() => {
            output.push_str("**Allowed tools (config):** none\n")
        }
        Some(allowed) => output.push_str(&format!(
            "**Allowed tools (config):** {}\n",
            allowed.join(", ")
        )),
        None => output.push_str("**Allowed tools (config):** all\n"),
    }

    output.push('\n');
    if let Some(list) = &server.cached_tools {
        if list.tools.is_empty() {
            output.push_str(match (tools_cap, cap_reported) {
                (CapabilityStatus::Unsupported, true) => {
                    "**Tools:** not supported (per server capabilities).\n"
                }
                (_, false) => "**Tools:** unknown (server did not report capabilities).\n",
                _ => "**Tools:** none in cached listing.\n",
            });
        } else {
            output.push_str("**Tools:**\n");
            for tool in &list.tools {
                let hint = tool
                    .hint()
                    .map_or_else(String::new, |hint| format!(" (marked {})", hint.label()));
                output.push_str(&format!("- {}{hint}\n", tool.name));
            }
            if let Some(warning) = server.too_many_tools_warning() {
                output.push_str(&format!("\n{warning}\n"));
            }
        }
    } else {
        output.push_str("**Tools:** no cached listing yet.\n");
    }

    output.push('\n');
    if server.cached_tools.is_none() {
        output.push_str("**Client-side tool validation:** unknown (no cached tool listing).\n");
    } else {
        let disabled = server.disabled_tool_validation_entries();
        if disabled.is_empty() {
            output.push_str("**Client-side tool validation:** enabled for cached tools.\n");
        } else {
            output.push_str("**Client-side tool validation:** partially disabled.\n");
            for (tool_name, error) in disabled {
                output.push_str(&format!(
                    "- {}: schema compilation failed ({})\n",
                    tool_name, error
                ));
            }
        }
    }

    output.push('\n');
    if let Some(list) = &server.cached_resources {
        if list.resources.is_empty() {
            output.push_str(match (resources_cap, cap_reported) {
                (CapabilityStatus::Unsupported, true) => {
                    "**Resources:** not supported (per server capabilities).\n"
                }
                (_, false) => "**Resources:** unknown (server did not report capabilities).\n",
                _ => "**Resources:** none in cached listing.\n",
            });
        } else {
            output.push_str("**Resources:**\n");
            for resource in &list.resources {
                output.push_str(&format!("- {}\n", resource.uri));
            }
        }
    } else {
        output.push_str("**Resources:** no cached listing yet.\n");
    }

    output.push('\n');
    if let Some(list) = &server.cached_resource_templates {
        if list.resource_templates.is_empty() {
            output.push_str(match (resources_cap, cap_reported) {
                (CapabilityStatus::Unsupported, true) => {
                    "**Resource templates:** not supported (per server capabilities).\n"
                }
                (_, false) => {
                    "**Resource templates:** unknown (server did not report capabilities).\n"
                }
                _ => "**Resource templates:** none in cached listing.\n",
            });
        } else {
            output.push_str("**Resource templates:**\n");
            for template in &list.resource_templates {
                output.push_str(&format!(
                    "- {} ({})\n",
                    template.name, template.uri_template
                ));
            }
        }
    } else {
        output.push_str("**Resource templates:** no cached listing yet.\n");
    }

    output.push('\n');
    if let Some(list) = &server.cached_prompts {
        if list.prompts.is_empty() {
            output.push_str(match (prompts_cap, cap_reported) {
                (CapabilityStatus::Unsupported, true) => {
                    "**Prompts:** not supported (per server capabilities).\n"
                }
                (_, false) => "**Prompts:** unknown (server did not report capabilities).\n",
                _ => "**Prompts:** none in cached listing.\n",
            });
        } else {
            output.push_str("**Prompts:**\n");
            for prompt in &list.prompts {
                output.push_str(&format!("- {}\n", prompt.name));
            }
        }
    } else {
        output.push_str("**Prompts:** no cached listing yet.\n");
    }

    output.push('\n');
    match server.instructions() {
        Some(instructions) => {
            let size = instructions.chars().count();
            let use_note = if server.config.sends_instructions() {
                "sent to the model with every request"
            } else {
                "not sent to the model, as they are turned off"
            };
            output.push_str(&format!(
                "**Instructions:** {size} characters, {use_note}.\n\n"
            ));
            for line in instructions.lines() {
                output.push_str(&format!("> {line}\n"));
            }
        }
        None if server.server_details.is_some() => output.push_str("**Instructions:** none.\n"),
        None => output.push_str("**Instructions:** unknown (not connected).\n"),
    }

    if let Some(err) = &server.last_error {
        output.push_str(&format!("\nLast error: {}\n", err));
    }

    output
}

#[derive(Clone, Copy)]
enum CapabilityStatus {
    Supported,
    Unsupported,
}

fn server_capability_statuses(
    server: &crate::mcp::client::McpServerState,
) -> (CapabilityStatus, CapabilityStatus, CapabilityStatus, bool) {
    let Some(details) = server.server_details.as_ref() else {
        return (
            CapabilityStatus::Supported,
            CapabilityStatus::Supported,
            CapabilityStatus::Supported,
            false,
        );
    };
    let caps = &details.capabilities;
    let tools = if caps.tools.is_some() {
        CapabilityStatus::Supported
    } else {
        CapabilityStatus::Unsupported
    };
    let resources = if caps.resources.is_some() {
        CapabilityStatus::Supported
    } else {
        CapabilityStatus::Unsupported
    };
    let prompts = if caps.prompts.is_some() {
        CapabilityStatus::Supported
    } else {
        CapabilityStatus::Unsupported
    };
    (tools, resources, prompts, true)
}

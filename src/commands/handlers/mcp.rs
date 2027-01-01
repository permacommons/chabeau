use super::{add_info_and_focus, required_arg, usage_status};
use crate::app::{App, AppCommand, BlockingJob};
use crate::commands::mcp_prompt_parser::{parse_prompt_args, validate_prompt_args};
use crate::commands::registry::CommandInvocation;
use crate::commands::CommandResult;
use crate::core::config::data::McpServerConfig;
use crate::core::config::ConfigChange;
use crate::core::tool_call::McpPromptRequest;
use crate::ui::form::{Field, FieldValue, Form, FormOutcome};
use rust_mcp_schema::{Prompt, PromptArgument};
use std::collections::HashMap;

const USAGE_MCP: &str = "Usage: /mcp <server-id> [on|off|sign-in|forget]";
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
        app.open_mcp_picker();
        return CommandResult::Continue;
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
                "sign-in" => CommandResult::SignInMcp {
                    server_id: server_id.to_owned(),
                },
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

fn handle_mcp_server(app: &mut App, server_id: &str) -> CommandResult {
    if app.mcp.server(server_id).is_none() {
        app.conversation()
            .set_status(format!("Unknown MCP server: {}", server_id));
        return CommandResult::Continue;
    }
    refresh_result(app.open_mcp_details(server_id))
}

fn refresh_result(command: Option<AppCommand>) -> CommandResult {
    match command {
        Some(AppCommand::RefreshMcp { server_id, .. }) => CommandResult::RefreshMcp { server_id },
        _ => CommandResult::Continue,
    }
}

fn handle_mcp_toggle(app: &mut App, server_id: &str, new_state: bool) -> CommandResult {
    match turn_mcp_server(app, server_id, new_state) {
        Some(job) => CommandResult::Blocking(job.then(|_, command, _| refresh_result(command))),
        None => {
            app.conversation()
                .set_status(format!("Unknown MCP server: {}", server_id));
            CommandResult::Continue
        }
    }
}

pub(crate) fn toggle_mcp_server(app: &mut App, server_id: &str) -> Option<BlockingJob> {
    let is_enabled = app.mcp.server(server_id)?.config.is_enabled();
    turn_mcp_server(app, server_id, !is_enabled)
}

/// Turns a server on or off. Returns `None` if it doesn't exist.
fn turn_mcp_server(app: &mut App, server_id: &str, new_state: bool) -> Option<BlockingJob> {
    let server = app.mcp.server_mut(server_id)?;
    let was_enabled = server.config.is_enabled();
    let name = server.config.display_name.clone();
    server.config.enabled = Some(new_state);
    if !new_state {
        clear_mcp_runtime_state(server);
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
    let server_id = server_id.to_string();
    Some(BlockingJob::save_config(change, move |app, saved, _| {
        let command = (new_state && !was_enabled)
            .then(|| app.connect_mcp_server(&server_id))
            .flatten();
        let status = match (new_state, &command) {
            (_, Some(_)) => format!("Connecting to {name}…"),
            (true, None) => format!("Turned on {name}"),
            (false, None) => format!("Turned off {name}"),
        };
        let note = match saved {
            Ok(()) => String::new(),
            Err(_) => format!(" ({})", persist_note(&saved)),
        };
        app.conversation().set_status(format!("{status}{note}"));
        command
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
    if app.ui.activity_kind() == Some(crate::app::ActivityKind::Compaction) {
        app.cancel_current_stream();
    }
    crate::core::tool_history::forget_server(&mut app.ui.messages, server_id);
    if crate::core::compaction::invalidate_from(&mut app.ui.messages, 0) {
        app.session.usage = None;
    }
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

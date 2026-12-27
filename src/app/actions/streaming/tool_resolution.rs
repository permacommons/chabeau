//! Finds out what a tool call from a model is for, and checks its arguments.

use super::recall::is_instant_recall_tool;
use super::{tool_calls, tool_validation, App};
use crate::core::builtin_tools::{self, BuiltinToolUnavailable};
use crate::core::recall::RecallArguments;
use crate::core::tool_call::ToolCallRequest;
use crate::core::tool_history::ToolFailureKind;
use crate::mcp::MCP_SESSION_MEMORY_SERVER_ID;
use serde_json::{Map, Value};

/// One model-issued tool call with its fallback name and ID filled in.
pub(super) struct RawToolCall {
    pub(super) tool_name: String,
    pub(super) tool_call_id: String,
    pub(super) raw_arguments: String,
}

impl RawToolCall {
    fn request(
        self,
        server_id: impl Into<String>,
        arguments: Option<Map<String, Value>>,
    ) -> ToolCallRequest {
        ToolCallRequest {
            server_id: server_id.into(),
            tool_name: self.tool_name,
            arguments,
            raw_arguments: self.raw_arguments,
            tool_call_id: Some(self.tool_call_id),
        }
    }

    pub(super) fn error(
        self,
        server_id: Option<&str>,
        error: impl Into<String>,
        failure_kind: ToolFailureKind,
    ) -> Box<tool_calls::PendingToolError> {
        Box::new(tool_calls::PendingToolError {
            tool_name: self.tool_name,
            server_id: server_id.map(str::to_string),
            tool_call_id: self.tool_call_id,
            error: error.into(),
            failure_kind,
        })
    }
}

type ToolCallResolution = Result<ToolCallRequest, Box<tool_calls::PendingToolError>>;

/// Route a tool call to its origin and validate it before it is queued.
pub(super) fn resolve_tool_call(app: &App, call: RawToolCall) -> ToolCallResolution {
    if let Some(spec) = builtin_tools::find_spec_by_model_name(&call.tool_name) {
        resolve_builtin_tool_call(app, spec, call)
    } else if call
        .tool_name
        .eq_ignore_ascii_case(crate::mcp::MCP_LIST_RESOURCES_TOOL)
    {
        resolve_resource_list_call(app, call)
    } else if call
        .tool_name
        .eq_ignore_ascii_case(crate::mcp::MCP_READ_RESOURCE_TOOL)
    {
        resolve_resource_read_call(app, call)
    } else if is_instant_recall_tool(&call.tool_name) {
        resolve_instant_recall_call(call)
    } else {
        resolve_mcp_tool_call(app, call)
    }
}

fn resolve_builtin_tool_call(
    app: &App,
    spec: &builtin_tools::BuiltinToolSpec,
    mut call: RawToolCall,
) -> ToolCallResolution {
    call.tool_name = spec.name.to_string();
    if let Err(reason) =
        builtin_tools::check_available(spec, &app.config, app.session.tools_disabled)
    {
        let failure_kind = match reason {
            BuiltinToolUnavailable::SessionDisabled => ToolFailureKind::ToolCallFailure,
            BuiltinToolUnavailable::NotEnabled(_) | BuiltinToolUnavailable::InteractiveDisabled => {
                ToolFailureKind::ToolError
            }
        };
        return Err(call.error(
            Some(builtin_tools::BUILTIN_TOOLS_SERVER_ID),
            reason.to_string(),
            failure_kind,
        ));
    }
    resolve_validated_call(call, builtin_tools::BUILTIN_TOOLS_SERVER_ID, |arguments| {
        builtin_tools::validate_arguments(spec, arguments, &app.config)
            .map_err(|err| format!("Invalid tool arguments: {err}"))
    })
}

fn resolve_resource_list_call(app: &App, call: RawToolCall) -> ToolCallResolution {
    let (server_id, _kind, _cursor, arguments) =
        match parse_resource_list_arguments(&call.raw_arguments) {
            Ok(parsed) => parsed,
            Err(err) => return Err(call.error(None, err, ToolFailureKind::ToolCallFailure)),
        };
    let availability = enabled_mcp_server(app, &server_id).and_then(|server| {
        if server_supports_resources(server) {
            Ok(())
        } else {
            Err(format!(
                "MCP server does not support resources: {server_id}."
            ))
        }
    });
    match availability {
        Ok(()) => Ok(call.request(server_id, Some(arguments))),
        Err(err) => Err(call.error(Some(&server_id), err, ToolFailureKind::ToolCallFailure)),
    }
}

fn resolve_resource_read_call(app: &App, call: RawToolCall) -> ToolCallResolution {
    let (server_id, _uri, arguments) = match parse_resource_read_arguments(&call.raw_arguments) {
        Ok(parsed) => parsed,
        Err(err) => return Err(call.error(None, err, ToolFailureKind::ToolCallFailure)),
    };
    match enabled_mcp_server(app, &server_id) {
        Ok(_) => Ok(call.request(server_id, Some(arguments))),
        Err(err) => Err(call.error(Some(&server_id), err, ToolFailureKind::ToolCallFailure)),
    }
}

fn resolve_instant_recall_call(call: RawToolCall) -> ToolCallResolution {
    match parse_instant_recall_arguments(&call.raw_arguments) {
        Ok(arguments) => Ok(call.request(MCP_SESSION_MEMORY_SERVER_ID, Some(arguments))),
        Err(err) => Err(call.error(
            Some(MCP_SESSION_MEMORY_SERVER_ID),
            err,
            ToolFailureKind::ToolCallFailure,
        )),
    }
}

fn resolve_mcp_tool_call(app: &App, mut call: RawToolCall) -> ToolCallResolution {
    let (server_id, tool_name) = match find_offered_tool(app, &call.tool_name) {
        Ok(found) => found,
        Err(err) => return Err(call.error(None, err, ToolFailureKind::ToolCallFailure)),
    };
    call.tool_name = tool_name.clone();
    resolve_validated_call(call, &server_id, |arguments| {
        tool_validation::validate_mcp_tool_arguments(app, &server_id, &tool_name, arguments)
    })
}

/// Parse a call's JSON arguments and apply the origin's schema validation.
/// `validate` returns the complete error payload to report to the model.
fn resolve_validated_call(
    call: RawToolCall,
    server_id: &str,
    validate: impl FnOnce(&Value) -> Result<(), String>,
) -> ToolCallResolution {
    let parsed = match parse_tool_arguments_value(&call.raw_arguments) {
        Ok(arguments) => arguments,
        Err(err) => {
            return Err(call.error(
                Some(server_id),
                format!("Invalid tool arguments: {err}"),
                ToolFailureKind::ToolCallFailure,
            ))
        }
    };
    let value = parsed.clone().unwrap_or_else(|| Value::Object(Map::new()));
    let arguments = validate(&value).and_then(|()| {
        value_to_argument_map(parsed).map_err(|err| format!("Invalid tool arguments: {err}"))
    });
    match arguments {
        Ok(arguments) => Ok(call.request(server_id, arguments)),
        Err(err) => Err(call.error(Some(server_id), err, ToolFailureKind::ToolError)),
    }
}

fn enabled_mcp_server<'a>(
    app: &'a App,
    server_id: &str,
) -> Result<&'a crate::mcp::client::McpServerState, String> {
    match app.mcp.server(server_id) {
        Some(server) if server.config.is_enabled() => Ok(server),
        Some(_) => Err(format!("MCP server is disabled: {server_id}.")),
        None => Err(format!("Unknown MCP server id: {server_id}.")),
    }
}

/// Finds the server that a call is for, and the server's own name of the tool. The model
/// may still use that name from before the tool was offered under a different one.
fn find_offered_tool(app: &App, name: &str) -> Result<(String, String), String> {
    let tools = app.mcp.offered_tools();
    let found = tools
        .iter()
        .find(|offered| offered.name == name)
        .or_else(|| tools.iter().find(|o| o.name.eq_ignore_ascii_case(name)));
    let matches: Vec<_> = match found {
        Some(offered) => vec![offered],
        None => tools
            .iter()
            .filter(|offered| offered.tool.name.eq_ignore_ascii_case(name))
            .collect(),
    };
    match matches[..] {
        [] => Err(format!("No MCP server provides tool '{name}'.")),
        [offered] => Ok((offered.server.config.id.clone(), offered.tool.name.clone())),
        _ => {
            let names: Vec<_> = matches.iter().map(|o| o.name.as_str()).collect();
            Err(format!(
                "Several MCP servers have a tool '{name}'. Use one of these: {}.",
                names.join(", ")
            ))
        }
    }
}

fn parse_tool_arguments_value(raw: &str) -> Result<Option<Value>, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }

    serde_json::from_str(trimmed)
        .map(Some)
        .map_err(|err| err.to_string())
}

fn parse_tool_arguments(raw: &str) -> Result<Option<Map<String, Value>>, String> {
    parse_tool_arguments_value(raw).and_then(value_to_argument_map)
}

fn value_to_argument_map(value: Option<Value>) -> Result<Option<Map<String, Value>>, String> {
    match value {
        None => Ok(None),
        Some(Value::Object(map)) => Ok(Some(map)),
        Some(_) => Err("Tool arguments must be a JSON object.".to_string()),
    }
}

fn parse_resource_read_arguments(
    raw: &str,
) -> Result<(String, String, Map<String, Value>), String> {
    let arguments = parse_tool_arguments(raw)?
        .ok_or_else(|| "Resource read arguments are required.".to_string())?;
    let server_id = arguments
        .get("server_id")
        .and_then(|value| value.as_str())
        .map(str::to_string)
        .ok_or_else(|| "Resource read requires server_id.".to_string())?;
    let uri = arguments
        .get("uri")
        .and_then(|value| value.as_str())
        .map(str::to_string)
        .ok_or_else(|| "Resource read requires uri.".to_string())?;
    Ok((server_id, uri, arguments))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ResourceListKind {
    Resources,
    Templates,
}

type ResourceListArgs = (String, ResourceListKind, Option<String>, Map<String, Value>);

fn parse_resource_list_arguments(raw: &str) -> Result<ResourceListArgs, String> {
    let mut arguments = parse_tool_arguments(raw)?
        .ok_or_else(|| "Resource list arguments are required.".to_string())?;
    let server_id = arguments
        .get("server_id")
        .and_then(|value| value.as_str())
        .map(str::to_string)
        .ok_or_else(|| "Resource list requires server_id.".to_string())?;
    let (kind, cursor) = parse_resource_list_kind(&arguments)?;
    arguments.insert(
        "kind".to_string(),
        Value::String(match kind {
            ResourceListKind::Resources => "resources".to_string(),
            ResourceListKind::Templates => "templates".to_string(),
        }),
    );
    Ok((server_id, kind, cursor, arguments))
}

pub(crate) fn parse_resource_list_kind(
    arguments: &Map<String, Value>,
) -> Result<(ResourceListKind, Option<String>), String> {
    let cursor = arguments
        .get("cursor")
        .and_then(|value| value.as_str())
        .map(str::to_string);
    if let Some(cursor) = cursor.as_deref() {
        if cursor.trim().is_empty() {
            return Err("Resource list cursor cannot be empty.".to_string());
        }
    }
    let kind = match arguments
        .get("kind")
        .and_then(|value| value.as_str())
        .map(|value| value.to_ascii_lowercase())
        .as_deref()
    {
        None | Some("resources") | Some("resource") => ResourceListKind::Resources,
        Some("templates") | Some("template") | Some("resource_templates") => {
            ResourceListKind::Templates
        }
        Some(other) => {
            return Err(format!(
                "Resource list kind must be \"resources\" or \"templates\" (got {other})."
            ))
        }
    };
    Ok((kind, cursor))
}

fn server_supports_resources(server: &crate::mcp::client::McpServerState) -> bool {
    server
        .server_details
        .as_ref()
        .map(|details| details.capabilities.resources.is_some())
        .unwrap_or(true)
}

fn parse_instant_recall_arguments(raw: &str) -> Result<Map<String, Value>, String> {
    let arguments = parse_tool_arguments(raw)?
        .ok_or_else(|| "Instant recall arguments are required.".to_string())?;
    RecallArguments::parse(&arguments)?;
    Ok(arguments)
}

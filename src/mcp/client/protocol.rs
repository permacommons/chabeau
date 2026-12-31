use super::request::{is_modern, MODERN_PROTOCOL_VERSION};
use super::{format_rpc_error, format_unexpected_server_message};
use crate::core::config::data::McpServerConfig;
use crate::mcp::message::ServerMessage;
use crate::mcp::tools::{McpToolList, McpToolResult};
use rust_mcp_schema::schema_utils::{
    ClientMessage, FromMessage, MessageFromClient, NotificationFromClient, ResultFromClient,
};
use rust_mcp_schema::{
    CancelledNotificationParams, GetPromptResult, Implementation, InitializeResult,
    ListPromptsResult, ListResourceTemplatesResult, ListResourcesResult, ReadResourceResult,
    RequestId, RpcError, ServerCapabilities, LATEST_PROTOCOL_VERSION,
};
use serde_json::Value;

const HEADER_MISMATCH: i64 = -32020;
const MISSING_CLIENT_CAPABILITY: i64 = -32021;
const UNSUPPORTED_PROTOCOL_VERSION: i64 = -32022;

pub(crate) const MAX_DISCOVERY_ATTEMPTS: usize = 2;

/// Where results say which software the server runs.
const SERVER_INFO: &str = "io.modelcontextprotocol/serverInfo";

pub(crate) fn requested_protocol_version(config: &McpServerConfig) -> String {
    config
        .protocol_version
        .clone()
        .unwrap_or_else(|| LATEST_PROTOCOL_VERSION.to_string())
}

pub(crate) fn effective_protocol_version(
    config: &McpServerConfig,
    negotiated_version: Option<&str>,
) -> String {
    match negotiated_version {
        Some(version) if !version.trim().is_empty() => version.to_string(),
        _ => requested_protocol_version(config),
    }
}

pub(crate) fn parse_initialize_result(message: ServerMessage) -> Result<InitializeResult, String> {
    let value = parse_response_value(message)?;
    let mut result =
        serde_json::from_value::<InitializeResult>(value).map_err(|err| err.to_string())?;
    if result.protocol_version.trim().is_empty() {
        return Err("Unexpected initialize response.".to_string());
    }
    if is_modern(&result.protocol_version) {
        // The server did a handshake, which these versions don't have.
        result.protocol_version = LATEST_PROTOCOL_VERSION.to_string();
    }
    Ok(result)
}

pub(crate) fn parse_list_tools(message: ServerMessage) -> Result<McpToolList, String> {
    McpToolList::parse(&parse_response_value(message)?)
}

pub(crate) fn parse_list_resources(message: ServerMessage) -> Result<ListResourcesResult, String> {
    parse_response(message)
}

pub(crate) fn parse_list_resource_templates(
    message: ServerMessage,
) -> Result<ListResourceTemplatesResult, String> {
    parse_response(message)
}

pub(crate) fn parse_list_prompts(message: ServerMessage) -> Result<ListPromptsResult, String> {
    parse_response(message)
}

pub(crate) fn parse_get_prompt(message: ServerMessage) -> Result<GetPromptResult, String> {
    parse_response(message)
}

pub(crate) fn parse_read_resource(message: ServerMessage) -> Result<ReadResourceResult, String> {
    parse_response(message)
}

pub(crate) fn parse_call_tool(message: ServerMessage) -> Result<McpToolResult, String> {
    parse_response(message)
}

fn parse_response<T: serde::de::DeserializeOwned>(message: ServerMessage) -> Result<T, String> {
    let value = parse_response_value(message)?;
    serde_json::from_value::<T>(value).map_err(|err| err.to_string())
}

pub(crate) fn parse_response_value(message: ServerMessage) -> Result<Value, String> {
    match message {
        ServerMessage::Response(response) => complete_result(response.result),
        ServerMessage::Error(error) => Err(format_rpc_error(&error.error)),
        other => Err(format_unexpected_server_message(&other)),
    }
}

fn complete_result(mut result: Value) -> Result<Value, String> {
    // Servers with an older version don't say this.
    let kind = result.get("resultType").and_then(Value::as_str);
    if let Some(kind) = kind.filter(|kind| *kind != "complete") {
        return Err(format!(
            "Chabeau doesn't support this answer of the server: {kind}"
        ));
    }
    // Every result repeats this, and models don't need it.
    if let Some(meta) = result.get_mut("_meta").and_then(Value::as_object_mut) {
        meta.remove(SERVER_INFO);
        if meta.is_empty() {
            result.as_object_mut().map(|result| result.remove("_meta"));
        }
    }
    Ok(result)
}

/// How to talk to a server, as far as its answer to `server/discover` tells.
#[derive(Debug)]
pub(crate) enum Discovery {
    Modern(Box<InitializeResult>),
    /// The server needs a handshake.
    Legacy,
}

/// The version to ask for with `server/discover`, unless the settings require an older one.
pub(crate) fn version_to_discover(config: &McpServerConfig) -> Option<&str> {
    let version = config.protocol_version.as_deref();
    Some(version.unwrap_or(MODERN_PROTOCOL_VERSION)).filter(|version| is_modern(version))
}

pub(crate) fn unsupported_version(version: &str) -> String {
    format!("The server doesn't accept version {version} of MCP.")
}

/// Older servers may answer in any way, as they don't know the request. `None` means to ask
/// again, as the server rejected a version that it supports. This can happen while it is
/// updated.
pub(crate) fn parse_discovery(
    message: ServerMessage,
    version: &str,
) -> Result<Option<Discovery>, String> {
    let (supported, result) = match message {
        ServerMessage::Response(response) => {
            let supported = response.result.get("supportedVersions").cloned();
            (supported, Some(response.result))
        }
        ServerMessage::Error(error) => match &error.error {
            RpcError {
                code: UNSUPPORTED_PROTOCOL_VERSION,
                data: Some(data),
                ..
            } => (data.get("supported").cloned(), None),
            RpcError {
                code: HEADER_MISMATCH | MISSING_CLIENT_CAPABILITY,
                ..
            } => return Err(format_rpc_error(&error.error)),
            _ => return Ok(Some(Discovery::Legacy)),
        },
        _ => return Ok(Some(Discovery::Legacy)),
    };
    let Some(supported) = supported.as_ref().and_then(Value::as_array) else {
        return Ok(Some(Discovery::Legacy));
    };
    let supported: Vec<&str> = supported.iter().filter_map(Value::as_str).collect();
    match result {
        Some(result) if supported.contains(&version) => {
            let result = to_server_details(result, version)?;
            Ok(Some(Discovery::Modern(Box::new(result))))
        }
        None if supported.contains(&version) => Ok(None),
        _ if supported.iter().any(|version| !is_modern(version)) => Ok(Some(Discovery::Legacy)),
        _ => Err(format!(
            "Chabeau supports MCP versions up to {MODERN_PROTOCOL_VERSION}, but the server requires {}.",
            supported.join(" or ")
        )),
    }
}

fn to_server_details(mut result: Value, version: &str) -> Result<InitializeResult, String> {
    let capabilities: ServerCapabilities = serde_json::from_value(result["capabilities"].take())
        .map_err(|err| format!("The server describes its features in an invalid way: {err}"))?;
    let server_info = serde_json::from_value(result["_meta"][SERVER_INFO].take());
    Ok(InitializeResult {
        capabilities,
        instructions: result["instructions"].as_str().map(str::to_owned),
        meta: None,
        protocol_version: version.to_owned(),
        server_info: server_info.unwrap_or_else(|_| Implementation {
            name: "unknown".to_string(),
            version: String::new(),
            title: None,
            description: None,
            icons: Vec::new(),
            website_url: None,
        }),
    })
}

pub(crate) fn is_header_mismatch(message: &ServerMessage) -> bool {
    matches!(message, ServerMessage::Error(error) if error.error.code == HEADER_MISMATCH)
}

/// Tells the server to stop working on a request.
pub(crate) fn cancellation(request_id: RequestId) -> Option<ClientMessage> {
    let params = CancelledNotificationParams {
        request_id: Some(request_id),
        reason: Some("The client no longer waits for the result.".to_owned()),
        meta: None,
    };
    let notification = NotificationFromClient::CancelledNotification(params);
    ClientMessage::from_message(
        MessageFromClient::NotificationFromClient(notification),
        None,
    )
    .ok()
}

pub(crate) fn ping_response(request_id: RequestId) -> Option<ClientMessage> {
    let result = ResultFromClient::Result(rust_mcp_schema::Result {
        meta: None,
        extra: None,
    });
    ClientMessage::from_message(
        MessageFromClient::ResultFromClient(result),
        Some(request_id),
    )
    .ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::config::data::McpServerConfig;
    use serde_json::json;

    fn discover(field: &str, answer: Value) -> Result<Option<Discovery>, String> {
        let message = json!({"jsonrpc": "2.0", "id": 0, field: answer});
        let message = serde_json::from_value(message).unwrap();
        parse_discovery(message, MODERN_PROTOCOL_VERSION)
    }

    #[test]
    fn modern_servers_describe_themselves() {
        let answer = json!({
            "resultType": "complete",
            "supportedVersions": ["2025-11-25", "2026-07-28"],
            "capabilities": {"tools": {"listChanged": true}, "extensions": {"x/y": {}}},
            "instructions": "Be nice",
            "_meta": {SERVER_INFO: {"name": "mock", "version": "1"}},
        });
        let Ok(Some(Discovery::Modern(details))) = discover("result", answer) else {
            panic!("expected a modern server");
        };
        assert_eq!(details.protocol_version, "2026-07-28");
        assert_eq!(details.server_info.name, "mock");
        assert_eq!(details.instructions.as_deref(), Some("Be nice"));
        assert!(details.capabilities.tools.is_some());
        assert!(details.capabilities.prompts.is_none());
    }

    #[test]
    fn other_answers_lead_to_a_handshake() {
        let unsupported = |supported: Value| {
            let data = json!({"supported": supported});
            discover(
                "error",
                json!({"code": -32022, "message": "no", "data": data}),
            )
        };
        for answer in [
            discover("result", json!({"tools": []})),
            discover("result", json!({"supportedVersions": ["2025-11-25"]})),
            discover("error", json!({"code": -32601, "message": "unknown"})),
            discover("error", json!({"code": -32022, "message": "no"})),
            unsupported(json!(["2030-01-01", "2025-06-18"])),
        ] {
            assert!(matches!(answer, Ok(Some(Discovery::Legacy))), "{answer:?}");
        }

        assert!(matches!(unsupported(json!(["2026-07-28"])), Ok(None)));
        let err = unsupported(json!(["2030-01-01"])).unwrap_err();
        assert!(err.ends_with("the server requires 2030-01-01."), "{err}");
        let err = discover("error", json!({"code": -32021, "message": "needs roots"}));
        assert_eq!(err.unwrap_err(), "MCP error -32021: needs roots");
    }

    #[test]
    fn results_are_checked_and_cleaned() {
        let parse = |result: Value| {
            let message = json!({"jsonrpc": "2.0", "id": 0, "result": result});
            parse_response_value(serde_json::from_value(message).unwrap())
        };
        let info = json!({"name": "mock", "version": "1"});
        assert_eq!(
            parse(json!({"resultType": "complete", "a": 1, "_meta": {SERVER_INFO: info}})),
            Ok(json!({"resultType": "complete", "a": 1}))
        );
        let result = json!({"_meta": {"other": 1}});
        assert_eq!(parse(result.clone()), Ok(result));
        assert!(parse(json!({"resultType": "surprise"})).is_err());
    }

    #[test]
    fn parse_initialize_rejects_blank_protocol_version() {
        let message = serde_json::from_value(serde_json::json!({
            "jsonrpc": "2.0",
            "id": 1,
            "result": {
            "capabilities": {},
            "protocolVersion": " ",
            "serverInfo": {"name": "x", "version": "1.0.0"}
            }
        }))
        .expect("message should parse");

        assert!(parse_initialize_result(message).is_err());
    }

    #[test]
    fn effective_protocol_prefers_negotiated() {
        let config = McpServerConfig {
            id: "alpha".to_string(),
            display_name: "Alpha".to_string(),
            base_url: None,
            command: None,
            args: None,
            env: None,
            secret_name: None,
            headers: None,
            transport: None,
            allowed_tools: None,
            protocol_version: Some("2025-01-01".to_string()),
            enabled: Some(true),
            tool_payloads: None,
            tool_payload_window: None,
            tool_timeout: None,
            instructions: None,
            yolo: None,
        };

        assert_eq!(
            effective_protocol_version(&config, Some("2025-11-25")),
            "2025-11-25"
        );
        assert_eq!(effective_protocol_version(&config, None), "2025-01-01");
    }
}

use super::input::{self, InputRequired, Stopped};
use super::protocol::{
    is_header_mismatch, parse_call_tool, parse_get_prompt, parse_list_resource_templates,
    parse_list_resources, parse_list_tools, parse_read_resource,
};
use super::request::Request;
use super::tool_headers::ToolHeaders;
use super::transport_http;
use super::transport_stdio;
use super::{paginated_params, McpConnection};
use crate::core::tool_call::{McpPromptRequest, ToolCallRequest};
use crate::mcp::events::McpList;
use crate::mcp::message::ServerMessage;
use crate::mcp::tools::McpToolResult;
use crate::mcp::transport::McpTransportKind;
use rust_mcp_schema::schema_utils::RequestFromClient;
use rust_mcp_schema::{
    CallToolRequestParams, GetPromptRequestParams, GetPromptResult, ListResourceTemplatesResult,
    ListResourcesResult, PaginatedRequestParams, ReadResourceRequestParams, ReadResourceResult,
    RequestId, RpcError,
};
use serde_json::{json, Value};
use tracing::debug;

/// A limit for servers that never finish their list of tools.
const MAX_TOOL_PAGES: usize = 50;

async fn execute_transport_request<T>(
    connection: &mut McpConnection,
    request: RequestFromClient,
    parse: fn(ServerMessage) -> Result<T, String>,
) -> Result<T, String> {
    parse(complete_request(connection, &request.into()).await?)
}

/// Sends a request, and repeats it with the input that the server asks for.
async fn complete_request(
    connection: &mut McpConnection,
    request: &Request,
) -> Result<ServerMessage, Stopped> {
    let mut response = send_request(connection, request).await?;
    for _ in 0..input::MAX_ROUNDS {
        let Some(required) = InputRequired::from_message(&response) else {
            return Ok(response);
        };
        let mut request = request.clone();
        let additions = required.resolve(&connection.events.open_questions, &connection.events);
        request.params.extend(additions.await?);
        response = send_request(connection, &request).await?;
    }
    if InputRequired::from_message(&response).is_some() {
        let problem = "The server keeps asking for input instead of answering.";
        return Err(problem.to_string().into());
    }
    Ok(response)
}

async fn send_request(
    connection: &mut McpConnection,
    request: &Request,
) -> Result<ServerMessage, String> {
    match connection.transport_kind {
        McpTransportKind::Stdio => {
            transport_stdio::send_request(connection.stdio_client.clone(), request.clone()).await
        }
        McpTransportKind::StreamableHttp => {
            transport_http::ensure_session(connection).await?;
            transport_http::send_request(connection, request).await
        }
    }
}

/// Loads the headers for a tool call again, if its parameters changed since the tools were
/// loaded.
async fn reload_tool_headers(
    connection: &mut McpConnection,
    call: &ToolCallRequest,
) -> Option<Vec<(String, String)>> {
    connection.events.report_changes(&[McpList::Tools]);
    let mut cursor = None;
    for _ in 0..MAX_TOOL_PAGES {
        let params = paginated_params(cursor);
        let request = RequestFromClient::ListToolsRequest(params).into();
        let mut list = parse_list_tools(send_request(connection, &request).await.ok()?).ok()?;
        let tool_headers = ToolHeaders::from_list(&mut list);
        if list.tools.iter().any(|tool| tool.name == call.tool_name) {
            return Some(tool_headers.headers(&call.tool_name, call.arguments.as_ref()));
        }
        cursor = Some(list.next_cursor?);
    }
    None
}

pub async fn execute_tool_call(
    connection: &mut McpConnection,
    request: &ToolCallRequest,
) -> Result<McpToolResult, String> {
    let mut params = CallToolRequestParams::new(&request.tool_name);
    if let Some(arguments) = request.arguments.clone() {
        params = params.with_arguments(arguments);
    }
    match call_tool(connection, request, params).await {
        Ok(response) => parse_call_tool(response),
        // The server did nothing wrong, and the model should know why there is no result.
        Err(Stopped::Declined(reason)) => Ok(McpToolResult::error(reason)),
        Err(Stopped::Failed(err)) => Err(err),
    }
}

async fn call_tool(
    connection: &mut McpConnection,
    request: &ToolCallRequest,
    params: CallToolRequestParams,
) -> Result<ServerMessage, Stopped> {
    let mut call = Request::from(RequestFromClient::CallToolRequest(params));
    let (name, arguments) = (&request.tool_name, request.arguments.as_ref());
    call.tool_headers = connection.tool_headers.headers(name, arguments);
    let mut response = complete_request(connection, &call).await?;
    if is_header_mismatch(&response) {
        if let Some(headers) = reload_tool_headers(connection, request).await {
            if headers != call.tool_headers {
                call.tool_headers = headers;
                response = complete_request(connection, &call).await?;
            }
        }
    }
    Ok(response)
}

pub async fn execute_resource_read(
    connection: &mut McpConnection,
    uri: &str,
) -> Result<ReadResourceResult, String> {
    let params = ReadResourceRequestParams {
        meta: None,
        uri: uri.to_string(),
    };
    execute_transport_request(
        connection,
        RequestFromClient::ReadResourceRequest(params),
        parse_read_resource,
    )
    .await
}

pub async fn execute_resource_list(
    connection: &mut McpConnection,
    cursor: Option<String>,
) -> Result<ListResourcesResult, String> {
    let params = cursor.map(|cursor| PaginatedRequestParams {
        cursor: Some(cursor),
        meta: None,
    });
    execute_transport_request(
        connection,
        RequestFromClient::ListResourcesRequest(params),
        parse_list_resources,
    )
    .await
}

pub async fn execute_resource_template_list(
    connection: &mut McpConnection,
    cursor: Option<String>,
) -> Result<ListResourceTemplatesResult, String> {
    let params = cursor.map(|cursor| PaginatedRequestParams {
        cursor: Some(cursor),
        meta: None,
    });
    execute_transport_request(
        connection,
        RequestFromClient::ListResourceTemplatesRequest(params),
        parse_list_resource_templates,
    )
    .await
}

pub async fn execute_prompt(
    connection: &mut McpConnection,
    request: &McpPromptRequest,
) -> Result<GetPromptResult, String> {
    let params = GetPromptRequestParams {
        name: request.prompt_name.clone(),
        arguments: (!request.arguments.is_empty())
            .then(|| request.arguments.clone().into_iter().collect()),
        meta: None,
    };
    execute_transport_request(
        connection,
        RequestFromClient::GetPromptRequest(params),
        parse_get_prompt,
    )
    .await
}

impl McpConnection {
    /// Passes on an answer. Returns it if it has to go over the connection.
    fn answer_question(
        &self,
        request_id: &RequestId,
        answer: Result<Value, RpcError>,
    ) -> Option<Result<Value, RpcError>> {
        debug!(server_id = %self.server_id, request_id = ?request_id, transport = ?self.transport_kind, is_error = answer.is_err(), "Answering MCP server");
        let answer = self.events.open_questions.answer(request_id, answer)?;
        (!self.is_modern()).then_some(answer)
    }
}

/// Answers a request that a server made.
pub async fn send_answer(
    connection: &mut McpConnection,
    request_id: RequestId,
    answer: Result<Value, RpcError>,
) -> Result<(), String> {
    let Some(answer) = connection.answer_question(&request_id, answer) else {
        return Ok(());
    };
    let mut message = json!({"jsonrpc": "2.0", "id": request_id});
    match answer {
        Ok(result) => message["result"] = result,
        Err(error) => message["error"] = json!(error),
    }
    match connection.transport_kind {
        McpTransportKind::Stdio => {
            transport_stdio::send_message(&connection.stdio_client, &message).await
        }
        McpTransportKind::StreamableHttp => {
            transport_http::send_message(connection, &message).await
        }
    }
}

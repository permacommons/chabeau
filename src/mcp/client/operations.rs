use super::input::{self, InputRequired, OpenQuestions, Stopped};
use super::protocol::{
    is_header_mismatch, parse_call_tool, parse_get_prompt, parse_list_resource_templates,
    parse_list_resources, parse_list_tools, parse_read_resource,
};
use super::request::{is_modern, Request};
use super::tool_headers::ToolHeaders;
use super::transport_http;
use super::transport_stdio;
use super::{paginated_params, McpPromptContext, McpServerRequestContext, McpToolCallContext};
use crate::core::tool_call::{McpPromptRequest, ToolCallRequest};
use crate::mcp::events::{McpEventSink, McpList};
use crate::mcp::message::ServerMessage;
use crate::mcp::tools::McpToolResult;
use crate::mcp::transport::McpTransportKind;
use rust_mcp_schema::schema_utils::{
    ClientMessage, FromMessage, MessageFromClient, RequestFromClient, ResultFromClient,
};
use rust_mcp_schema::{
    CallToolRequestParams, GetPromptRequestParams, GetPromptResult, ListResourceTemplatesResult,
    ListResourcesResult, PaginatedRequestParams, ReadResourceRequestParams, ReadResourceResult,
    RequestId, RpcError,
};
use tracing::debug;

/// A limit for servers that never finish their list of tools.
const MAX_TOOL_PAGES: usize = 50;

async fn execute_transport_request<T, C>(
    context: &mut C,
    request: RequestFromClient,
    parse: fn(ServerMessage) -> Result<T, String>,
) -> Result<T, String>
where
    C: OperationContext,
{
    parse(complete_request(context, &request.into()).await?)
}

/// Sends a request, and repeats it with the input that the server asks for.
async fn complete_request<C: OperationContext>(
    context: &mut C,
    request: &Request,
) -> Result<ServerMessage, Stopped> {
    let mut response = send_request(context, request).await?;
    for _ in 0..input::MAX_ROUNDS {
        let Some(required) = InputRequired::from_message(&response) else {
            return Ok(response);
        };
        let mut request = request.clone();
        let additions = required.resolve(context.open_questions(), context.event_sink());
        request.params.extend(additions.await?);
        response = send_request(context, &request).await?;
    }
    if InputRequired::from_message(&response).is_some() {
        let problem = "The server keeps asking for input instead of answering.";
        return Err(problem.to_string().into());
    }
    Ok(response)
}

async fn send_request<C: OperationContext>(
    context: &mut C,
    request: &Request,
) -> Result<ServerMessage, String> {
    match context.transport_kind() {
        McpTransportKind::Stdio => {
            transport_stdio::send_request(context.client(), request.clone()).await
        }
        McpTransportKind::StreamableHttp => {
            transport_http::ensure_session_context(context).await?;
            transport_http::send_request_with_context(context, request).await
        }
    }
}

/// Loads the headers for a tool call again, if its parameters changed since the tools were
/// loaded.
async fn reload_tool_headers(
    context: &mut McpToolCallContext,
    call: &ToolCallRequest,
) -> Option<Vec<(String, String)>> {
    context.events.report_changes(&[McpList::Tools]);
    let mut cursor = None;
    for _ in 0..MAX_TOOL_PAGES {
        let params = paginated_params(cursor);
        let request = RequestFromClient::ListToolsRequest(params).into();
        let mut list = parse_list_tools(send_request(context, &request).await.ok()?).ok()?;
        let tool_headers = ToolHeaders::from_list(&mut list);
        if list.tools.iter().any(|tool| tool.name == call.tool_name) {
            return Some(tool_headers.headers(&call.tool_name, call.arguments.as_ref()));
        }
        cursor = Some(list.next_cursor?);
    }
    None
}

trait OperationContext: transport_http::StreamableHttpContext {
    fn transport_kind(&self) -> McpTransportKind;
    fn client(&self) -> Option<std::sync::Arc<super::transport_stdio::StdioClient>>;
    fn open_questions(&self) -> &OpenQuestions;
    fn event_sink(&self) -> &McpEventSink;
}

impl OperationContext for McpToolCallContext {
    fn transport_kind(&self) -> McpTransportKind {
        self.transport_kind
    }

    fn client(&self) -> Option<std::sync::Arc<super::transport_stdio::StdioClient>> {
        self.client.clone()
    }

    fn open_questions(&self) -> &OpenQuestions {
        &self.open_questions
    }

    fn event_sink(&self) -> &McpEventSink {
        &self.events
    }
}

impl OperationContext for McpPromptContext {
    fn transport_kind(&self) -> McpTransportKind {
        self.transport_kind
    }

    fn client(&self) -> Option<std::sync::Arc<super::transport_stdio::StdioClient>> {
        self.client.clone()
    }

    fn open_questions(&self) -> &OpenQuestions {
        &self.open_questions
    }

    fn event_sink(&self) -> &McpEventSink {
        &self.events
    }
}

pub async fn execute_tool_call(
    context: &mut McpToolCallContext,
    request: &ToolCallRequest,
) -> Result<McpToolResult, String> {
    let mut params = CallToolRequestParams::new(&request.tool_name);
    if let Some(arguments) = request.arguments.clone() {
        params = params.with_arguments(arguments);
    }
    match call_tool(context, request, params).await {
        Ok(response) => parse_call_tool(response),
        // The server did nothing wrong, and the model should know why there is no result.
        Err(Stopped::Declined(reason)) => Ok(McpToolResult::error(reason)),
        Err(Stopped::Failed(err)) => Err(err),
    }
}

async fn call_tool(
    context: &mut McpToolCallContext,
    request: &ToolCallRequest,
    params: CallToolRequestParams,
) -> Result<ServerMessage, Stopped> {
    let mut call = Request::from(RequestFromClient::CallToolRequest(params));
    let (name, arguments) = (&request.tool_name, request.arguments.as_ref());
    call.tool_headers = context.tool_headers.headers(name, arguments);
    let mut response = complete_request(context, &call).await?;
    if is_header_mismatch(&response) {
        if let Some(headers) = reload_tool_headers(context, request).await {
            if headers != call.tool_headers {
                call.tool_headers = headers;
                response = complete_request(context, &call).await?;
            }
        }
    }
    Ok(response)
}

pub async fn execute_resource_read(
    context: &mut McpToolCallContext,
    uri: &str,
) -> Result<ReadResourceResult, String> {
    let params = ReadResourceRequestParams {
        meta: None,
        uri: uri.to_string(),
    };
    execute_transport_request(
        context,
        RequestFromClient::ReadResourceRequest(params),
        parse_read_resource,
    )
    .await
}

pub async fn execute_resource_list(
    context: &mut McpToolCallContext,
    cursor: Option<String>,
) -> Result<ListResourcesResult, String> {
    let params = cursor.map(|cursor| PaginatedRequestParams {
        cursor: Some(cursor),
        meta: None,
    });
    execute_transport_request(
        context,
        RequestFromClient::ListResourcesRequest(params),
        parse_list_resources,
    )
    .await
}

pub async fn execute_resource_template_list(
    context: &mut McpToolCallContext,
    cursor: Option<String>,
) -> Result<ListResourceTemplatesResult, String> {
    let params = cursor.map(|cursor| PaginatedRequestParams {
        cursor: Some(cursor),
        meta: None,
    });
    execute_transport_request(
        context,
        RequestFromClient::ListResourceTemplatesRequest(params),
        parse_list_resource_templates,
    )
    .await
}

pub async fn execute_prompt(
    context: &mut McpPromptContext,
    request: &McpPromptRequest,
) -> Result<GetPromptResult, String> {
    let params = GetPromptRequestParams {
        name: request.prompt_name.clone(),
        arguments: (!request.arguments.is_empty())
            .then(|| request.arguments.clone().into_iter().collect()),
        meta: None,
    };
    execute_transport_request(
        context,
        RequestFromClient::GetPromptRequest(params),
        parse_get_prompt,
    )
    .await
}

impl McpServerRequestContext {
    /// Whether the server gets answers together with the request that it had to interrupt.
    fn is_modern(&self) -> bool {
        let version = self.negotiated_protocol_version.as_deref();
        version.is_some_and(is_modern)
    }
}

pub async fn send_client_result(
    context: &mut McpServerRequestContext,
    request_id: RequestId,
    result: ResultFromClient,
) -> Result<(), String> {
    debug!(server_id = %context.server_id, request_id = ?request_id, transport = ?context.transport_kind, "Sending MCP client result");
    if context.is_modern() {
        let result = serde_json::to_value(result).map_err(|err| err.to_string())?;
        context.open_questions.answer(&request_id, Ok(result));
        return Ok(());
    }
    match context.transport_kind {
        McpTransportKind::Stdio => {
            transport_stdio::send_result(context.client.clone(), request_id, result).await
        }
        McpTransportKind::StreamableHttp => {
            let message = ClientMessage::from_message(
                MessageFromClient::ResultFromClient(result),
                Some(request_id),
            )
            .map_err(|err| err.to_string())?;
            transport_http::send_server_result_message(context, message).await
        }
    }
}

pub async fn send_client_error(
    context: &mut McpServerRequestContext,
    request_id: RequestId,
    error: RpcError,
) -> Result<(), String> {
    debug!(server_id = %context.server_id, request_id = ?request_id, transport = ?context.transport_kind, "Sending MCP client error");
    if context.is_modern() {
        context.open_questions.answer(&request_id, Err(error));
        return Ok(());
    }
    match context.transport_kind {
        McpTransportKind::Stdio => {
            transport_stdio::send_error(context.client.clone(), request_id, error).await
        }
        McpTransportKind::StreamableHttp => {
            let message =
                ClientMessage::from_message(MessageFromClient::Error(error), Some(request_id))
                    .map_err(|err| err.to_string())?;
            transport_http::send_server_result_message(context, message).await
        }
    }
}

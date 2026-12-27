//! Connects to an MCP server, signs in if necessary and calls all of its tools.
//!
//! `scripts/mcp-conformance` starts it for each test of the official conformance suite. It
//! uses the same code as Chabeau, and stands in for the user and the browser.

use chabeau::app::elicitation::{answer, question_form};
use chabeau::core::config::data::{Config, McpServerConfig};
use chabeau::core::mcp_auth::McpTokenStore;
use chabeau::core::oauth::{authorize, discover_oauth, register_oauth_client, OAuthClient};
use chabeau::core::tool_call::ToolCallRequest;
use chabeau::mcp::client::{execute_tool_call, send_answer, McpClientManager};
use chabeau::mcp::events::McpServerEvent;
use chabeau::mcp::message::ServerRequest;
use serde_json::{json, Map, Value};
use std::error::Error;
use std::time::Duration;
use tokio::sync::mpsc::UnboundedReceiver;

const SERVER_ID: &str = "conformance";
/// How often a patient user would follow the request to sign in.
const MAX_SIGN_INS: usize = 3;
/// The suite answers right away, so whatever takes longer waits for something that Chabeau
/// doesn't do.
const TIME_LIMIT: Duration = Duration::from_secs(8);

/// Servers may ask questions over a connection that opens in the background. Nobody calls a
/// tool before that.
const LISTENER_PAUSE: Duration = Duration::from_millis(300);

struct Client {
    server: McpServerConfig,
    manager: McpClientManager,
    events: UnboundedReceiver<McpServerEvent>,
    store: McpTokenStore,
    /// Data that the suite passes to the client for some tests.
    context: Value,
    sign_ins: usize,
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn Error>> {
    let url = std::env::args()
        .nth(1)
        .ok_or("The server's URL is missing.")?;
    let context = std::env::var("MCP_CONFORMANCE_CONTEXT").unwrap_or_else(|_| "null".into());
    let server: McpServerConfig = serde_json::from_value(json!({
        "id": SERVER_ID,
        "display_name": SERVER_ID,
        "base_url": url,
        "protocol_version": std::env::var("MCP_CONFORMANCE_PROTOCOL_VERSION").ok(),
    }))?;
    let config = Config {
        mcp_servers: vec![server.clone()],
        ..Config::default()
    };
    let mut manager = McpClientManager::from_config(&config);
    let (sender, events) = tokio::sync::mpsc::unbounded_channel();
    manager.set_event_sender(sender);
    let mut client = Client {
        server,
        manager,
        events,
        store: McpTokenStore::new_in_memory(),
        context: serde_json::from_str(&context)?,
        sign_ins: 0,
    };
    tokio::time::timeout(TIME_LIMIT, client.run())
        .await
        .map_err(|_| "The server didn't finish in time.")?
}

impl Client {
    async fn run(&mut self) -> Result<(), Box<dyn Error>> {
        loop {
            self.manager.connect_server(SERVER_ID, &self.store).await;
            if self.manager.server(SERVER_ID).is_some_and(|s| s.connected) {
                self.manager.refresh_tools(SERVER_ID).await;
            }
            let state = self.manager.server(SERVER_ID).ok_or("no server")?;
            match state.last_error.clone() {
                Some(err) => self.sign_in_if_asked(&err).await?,
                None => break,
            }
        }

        tokio::time::sleep(LISTENER_PAUSE).await;

        let tools = self.manager.offered_tools().into_iter();
        let tools: Vec<_> = tools
            .map(|offered| (offered.tool.name.clone(), offered.tool.input_schema.clone()))
            .collect();
        let first_schema = tools.first().map(|(_, schema)| schema.clone());
        for (name, schema) in tools {
            println!("Calling {name}");
            let planned = self.context["toolCalls"].as_array();
            let planned = planned.into_iter().flatten().find(|c| c["name"] == *name);
            let arguments = match planned {
                Some(call) => call["arguments"].as_object().cloned().unwrap_or_default(),
                // Checks whether the schema of the other tool is still complete.
                None if name == "json_schema_echo" => {
                    Map::from_iter([("schema".to_owned(), json!(first_schema))])
                }
                None => sample_arguments(&schema),
            };
            self.call(name, arguments).await?;
        }
        Ok(())
    }

    async fn call(
        &mut self,
        tool_name: String,
        arguments: Map<String, Value>,
    ) -> Result<(), Box<dyn Error>> {
        let request = ToolCallRequest {
            server_id: SERVER_ID.into(),
            tool_name,
            raw_arguments: Value::from(arguments.clone()).to_string(),
            arguments: Some(arguments),
            tool_call_id: None,
        };
        loop {
            let context = self.manager.connection(SERVER_ID);
            let mut context = context.ok_or("not connected")?;
            let call = execute_tool_call(&mut context, &request);
            tokio::pin!(call);
            let result = loop {
                tokio::select! {
                    result = &mut call => break result,
                    Some(event) = self.events.recv() => answer_form(&self.manager, event).await?,
                }
            };
            match result {
                Ok(result) => {
                    println!("{}", serde_json::to_string(&result)?);
                    return Ok(());
                }
                Err(err) => self.sign_in_if_asked(&err).await?,
            }
        }
    }

    /// Follows the command in an error message, as the user would.
    async fn sign_in_if_asked(&mut self, err: &str) -> Result<(), Box<dyn Error>> {
        println!("{err}");
        if !err.contains("chabeau mcp oauth add") || self.sign_ins == MAX_SIGN_INS {
            return Err(err.into());
        }
        self.sign_ins += 1;
        let scope = err
            .split_once("--scope \"")
            .and_then(|(_, rest)| rest.split_once('"'))
            .map_or("", |(scope, _)| scope);

        let discovery = discover_oauth(&self.server).await?;
        let discovery = discovery.ok_or("The server doesn't say how to sign in.")?;
        let previous = self.store.get_oauth_grant(SERVER_ID)?;
        let scope = discovery.scope(previous.as_ref(), scope);

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let port = listener.local_addr()?.port();
        let redirect_uri = format!("http://127.0.0.1:{port}/oauth/callback");
        let metadata = &discovery.metadata;
        let client = match self.context["client_id"].as_str() {
            Some(id) => {
                let secret = self.context["client_secret"].as_str();
                OAuthClient::new(id, secret.unwrap_or_default(), metadata)?
            }
            None => {
                let endpoint = metadata.registration_endpoint.as_deref();
                let endpoint = endpoint.ok_or("Automatic registration isn't available.")?;
                register_oauth_client(endpoint, metadata, &redirect_uri).await?
            }
        };
        let open = |url: &reqwest::Url| {
            tokio::spawn(reqwest::get(url.clone()));
        };
        let grant = authorize(&discovery, &client, scope, listener, &redirect_uri, open).await?;
        self.store.set_oauth_grant(SERVER_ID, &grant)?;
        self.store.set_token(SERVER_ID, &grant.access_token)?;
        println!("Signed in");
        Ok(())
    }
}

/// Sends forms back as they are, with the default values.
async fn answer_form(
    manager: &McpClientManager,
    event: McpServerEvent,
) -> Result<(), Box<dyn Error>> {
    let McpServerEvent::Request(asked) = event else {
        return Ok(());
    };
    let ServerRequest::Elicitation { id, params } = asked.request else {
        return Ok(());
    };
    let outcome = question_form(SERVER_ID, &params)?.submit();
    let outcome = outcome.ok_or("The form needs more than its default values.")?;
    let context = manager.connection(SERVER_ID);
    let mut context = context.ok_or("not connected")?;
    Ok(send_answer(&mut context, id, Ok(answer(outcome))).await?)
}

/// Makes up a value for each required parameter.
fn sample_arguments(schema: &Map<String, Value>) -> Map<String, Value> {
    let required = schema.get("required").and_then(Value::as_array);
    let names = required.into_iter().flatten().filter_map(Value::as_str);
    let sample = |name: &str| match schema["properties"][name]["type"].as_str() {
        Some("number" | "integer") => json!(1),
        Some("boolean") => json!(true),
        Some("array") => json!([]),
        Some("object") => json!({}),
        _ => json!("test"),
    };
    names.map(|name| (name.to_owned(), sample(name))).collect()
}

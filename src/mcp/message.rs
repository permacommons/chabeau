//! Messages from servers.
//!
//! Results are kept as the server sent them. The types of `rust_mcp_schema` drop fields
//! that they don't know, such as definitions that a tool's schema refers to.

use rust_mcp_schema::schema_utils::{ServerJsonrpcNotification, ServerJsonrpcRequest};
use rust_mcp_schema::{JsonrpcErrorResponse, RequestId};
use serde::de::Error;
use serde::{Deserialize, Deserializer};
use serde_json::Value;

#[derive(Debug, Clone)]
pub enum ServerMessage {
    Request(ServerJsonrpcRequest),
    Notification(ServerJsonrpcNotification),
    Response(ServerResponse),
    Error(JsonrpcErrorResponse),
}

#[derive(Debug, Clone, Deserialize)]
pub struct ServerResponse {
    pub id: RequestId,
    pub result: Value,
}

impl ServerMessage {
    /// The ID to answer with if the server checks whether the connection still works.
    pub(crate) fn ping_id(&self) -> Option<&RequestId> {
        match self {
            Self::Request(ServerJsonrpcRequest::PingRequest(ping)) => Some(&ping.id),
            _ => None,
        }
    }
}

impl<'de> Deserialize<'de> for ServerMessage {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = Value::deserialize(deserializer)?;
        let has = |field: &str| value.get(field).is_some();
        if has("method") && has("id") {
            serde_json::from_value(value).map(Self::Request)
        } else if has("method") {
            serde_json::from_value(value).map(Self::Notification)
        } else if has("result") {
            serde_json::from_value(value).map(Self::Response)
        } else {
            serde_json::from_value(value).map(Self::Error)
        }
        .map_err(D::Error::custom)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn messages_are_told_apart() {
        let parse = |message: Value| serde_json::from_value::<ServerMessage>(message).unwrap();
        let ping = parse(json!({"jsonrpc": "2.0", "id": "p", "method": "ping"}));
        assert_eq!(ping.ping_id(), Some(&RequestId::String("p".into())));
        assert!(matches!(
            parse(json!({"jsonrpc": "2.0", "method": "notifications/tools/list_changed"})),
            ServerMessage::Notification(_)
        ));
        let error = json!({"jsonrpc": "2.0", "id": 1, "error": {"code": -1, "message": "no"}});
        assert!(matches!(parse(error), ServerMessage::Error(_)));
        let result = json!({"tools": [{"unknown": {"$defs": {}}}]});
        let ServerMessage::Response(response) =
            parse(json!({"jsonrpc": "2.0", "id": 1, "result": result}))
        else {
            panic!("expected a response");
        };
        assert_eq!(response.result, result);
        assert!(serde_json::from_value::<ServerMessage>(json!({"id": 1})).is_err());
    }
}

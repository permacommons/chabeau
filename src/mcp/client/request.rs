//! Requests to servers, in the form that their version of the protocol requires.
//!
//! Until 2025-11-25, a handshake says once who the client is and what it can do. Since
//! 2026-07-28 there are no sessions, and every request says so itself. HTTP headers repeat
//! parts of the message for proxies that don't read it.

use super::{client_capabilities, client_info};
use crate::mcp::events::McpList;
use base64::{engine::general_purpose::STANDARD, Engine as _};
use rust_mcp_schema::schema_utils::RequestFromClient;
use rust_mcp_schema::RequestId;
use serde_json::{json, Map, Value};

/// The newest version that Chabeau knows, and the first one without a handshake.
pub(crate) const MODERN_PROTOCOL_VERSION: &str = "2026-07-28";

/// Whether this version of the protocol works without a handshake. Versions are dates.
pub(crate) fn is_modern(protocol_version: &str) -> bool {
    protocol_version.trim() >= MODERN_PROTOCOL_VERSION
}

#[derive(Debug, Clone)]
pub(crate) struct Request {
    pub method: String,
    pub params: Map<String, Value>,
    /// Headers that repeat arguments of a tool call.
    pub tool_headers: Vec<(String, String)>,
}

impl Request {
    pub(crate) fn new(method: &str, params: Map<String, Value>) -> Self {
        Self {
            method: method.to_owned(),
            params,
            tool_headers: Vec::new(),
        }
    }

    /// Asks which versions and features the server supports.
    pub(crate) fn discover() -> Self {
        Self::new("server/discover", Map::new())
    }

    /// Asks the server to report from now on when one of the lists changes.
    pub(crate) fn listen(lists: &[McpList]) -> Self {
        let fields = lists.iter().map(|list| match list {
            McpList::Tools => "toolsListChanged",
            McpList::Resources => "resourcesListChanged",
            McpList::Prompts => "promptsListChanged",
        });
        let notifications: Map<_, _> = fields.map(|f| (f.to_owned(), true.into())).collect();
        let params = Map::from_iter([("notifications".to_owned(), notifications.into())]);
        Self::new("subscriptions/listen", params)
    }

    pub(crate) fn is_tool_call(&self) -> bool {
        self.method == "tools/call"
    }

    /// Asks for progress reports if it is a tool call.
    pub(crate) fn to_message(&self, id: &RequestId, protocol_version: &str) -> Value {
        let mut params = self.params.clone();
        if is_modern(protocol_version) {
            let meta = params.entry("_meta").or_insert_with(|| json!({}));
            if let Some(meta) = meta.as_object_mut() {
                meta.extend(metadata(protocol_version));
            }
        }
        if self.is_tool_call() {
            let meta = params.entry("_meta").or_insert_with(|| json!({}));
            meta["progressToken"] = json!(id);
        }
        let mut message = json!({"jsonrpc": "2.0", "id": id, "method": self.method});
        if !params.is_empty() {
            message["params"] = params.into();
        }
        message
    }

    pub(crate) fn headers(&self, protocol_version: &str) -> Vec<(String, String)> {
        if !is_modern(protocol_version) {
            return Vec::new();
        }
        let mut headers = vec![("Mcp-Method".to_owned(), self.method.clone())];
        let name = match self.method.as_str() {
            "tools/call" | "prompts/get" => self.params.get("name"),
            "resources/read" => self.params.get("uri"),
            _ => None,
        };
        if let Some(name) = name.and_then(Value::as_str) {
            headers.push(("Mcp-Name".to_owned(), encode_header_value(name)));
        }
        headers.extend(self.tool_headers.iter().cloned());
        headers
    }
}

impl From<RequestFromClient> for Request {
    fn from(request: RequestFromClient) -> Self {
        let params = match serde_json::to_value(&request) {
            Ok(Value::Object(params)) => params,
            _ => Map::new(),
        };
        Self::new(request.method(), params)
    }
}

fn metadata(protocol_version: &str) -> [(String, Value); 3] {
    [
        ("protocolVersion", json!(protocol_version)),
        ("clientInfo", json!(client_info())),
        ("clientCapabilities", json!(client_capabilities())),
    ]
    .map(|(name, value)| (format!("io.modelcontextprotocol/{name}"), value))
}

/// Encodes what a header can't transport, such as line breaks and "ü".
pub(super) fn encode_header_value(value: &str) -> String {
    let is_plain = value.bytes().all(|b| matches!(b, b'\t' | b' '..=b'~'));
    let is_padded = value.trim_matches([' ', '\t']) != value;
    let looks_encoded = value.starts_with("=?base64?") && value.ends_with("?=");
    if is_plain && !is_padded && !looks_encoded {
        value.to_owned()
    } else {
        format!("=?base64?{}?=", STANDARD.encode(value))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_modern_requests_describe_the_client() {
        let list = Request::from(RequestFromClient::ListToolsRequest(None));
        let id = RequestId::Integer(3);
        assert_eq!(
            list.to_message(&id, "2025-11-25"),
            json!({"jsonrpc": "2.0", "id": 3, "method": "tools/list"})
        );
        assert!(list.headers("2025-11-25").is_empty());

        let mut read = Request::new("resources/read", Map::new());
        read.params.insert("uri".into(), json!("file:///ü"));
        read.params.insert("_meta".into(), json!({"kept": 1}));
        let message = read.to_message(&id, MODERN_PROTOCOL_VERSION);
        let meta = &message["params"]["_meta"];
        assert_eq!(meta["kept"], 1);
        assert_eq!(
            meta["io.modelcontextprotocol/protocolVersion"],
            "2026-07-28"
        );
        assert_eq!(
            meta["io.modelcontextprotocol/clientInfo"]["name"],
            "chabeau"
        );
        assert_eq!(
            meta["io.modelcontextprotocol/clientCapabilities"],
            json!({"sampling": {}, "elicitation": {"form": {}, "url": {}}})
        );
        assert_eq!(
            read.headers(MODERN_PROTOCOL_VERSION),
            [
                ("Mcp-Method".to_owned(), "resources/read".to_owned()),
                (
                    "Mcp-Name".to_owned(),
                    "=?base64?ZmlsZTovLy/DvA==?=".to_owned()
                ),
            ]
        );
    }

    #[test]
    fn header_values_are_encoded_if_necessary() {
        for plain in ["us-west1", "a b\tc", "", "=?base64?x"] {
            assert_eq!(encode_header_value(plain), plain);
        }
        for (value, encoded) in [
            ("Hello, 世界", "SGVsbG8sIOS4lueVjA=="),
            (" padded ", "IHBhZGRlZCA="),
            ("line1\nline2", "bGluZTEKbGluZTI="),
            ("=?base64?literal?=", "PT9iYXNlNjQ/bGl0ZXJhbD89"),
        ] {
            assert_eq!(encode_header_value(value), format!("=?base64?{encoded}?="));
        }
    }
}

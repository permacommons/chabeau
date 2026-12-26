//! Tool arguments that a server wants to see in HTTP headers as well.
//!
//! The schema of such a parameter has an `x-mcp-header` with the name of the header. Tools
//! that use it in ways that the protocol forbids can't be called over HTTP.

use super::request::encode_header_value;
use crate::mcp::tools::McpToolList;
use reqwest::header::HeaderName;
use serde_json::{Map, Value};
use std::collections::{HashMap, HashSet};

const ANNOTATION: &str = "x-mcp-header";

#[derive(Debug, Clone, PartialEq)]
struct HeaderParam {
    header: String,
    /// The names of the properties that lead to the argument.
    path: Vec<String>,
}

/// The parameters of a server's tools that headers repeat.
#[derive(Debug, Default)]
pub(crate) struct ToolHeaders(HashMap<String, Vec<HeaderParam>>);

impl ToolHeaders {
    /// Removes tools that can't be called.
    pub(super) fn from_list(list: &mut McpToolList) -> Self {
        let mut tools = HashMap::new();
        list.tools.retain(|tool| match params(&tool.input_schema) {
            Ok(params) => {
                if !params.is_empty() {
                    tools.insert(tool.name.clone(), params);
                }
                true
            }
            Err(reason) => {
                tracing::warn!(tool = %tool.name, %reason, "Ignoring MCP tool");
                false
            }
        });
        Self(tools)
    }

    /// The headers for a tool call.
    pub(super) fn headers(
        &self,
        tool: &str,
        arguments: Option<&Map<String, Value>>,
    ) -> Vec<(String, String)> {
        let params = self.0.get(tool).into_iter().flatten();
        let headers = params.filter_map(|param| {
            let (first, rest) = param.path.split_first()?;
            let mut value = arguments?.get(first)?;
            for name in rest {
                value = value.get(name)?;
            }
            let value = to_text(value)?;
            Some((param.header.clone(), encode_header_value(&value)))
        });
        headers.collect()
    }
}

fn to_text(value: &Value) -> Option<String> {
    match value {
        Value::String(text) => Some(text.clone()),
        Value::Bool(value) => Some(value.to_string()),
        Value::Number(number) => Some(match number.as_f64() {
            // Whole numbers can be written like this as well.
            Some(float) if number.is_f64() && float.fract() == 0.0 => format!("{float:.0}"),
            _ => number.to_string(),
        }),
        _ => None,
    }
}

fn params(schema: &Map<String, Value>) -> Result<Vec<HeaderParam>, String> {
    let mut params = Vec::new();
    collect(schema, &mut Vec::new(), &mut params)?;
    if count_annotations(schema) != params.len() {
        return Err(format!(
            "`{ANNOTATION}` is only allowed for parameters that `properties` lead to"
        ));
    }
    let mut names = HashSet::new();
    let is_new = |param: &HeaderParam| names.insert(param.header.to_ascii_lowercase());
    if !params.iter().all(is_new) {
        return Err(format!("several parameters have the same `{ANNOTATION}`"));
    }
    Ok(params)
}

fn collect(
    schema: &Map<String, Value>,
    path: &mut Vec<String>,
    params: &mut Vec<HeaderParam>,
) -> Result<(), String> {
    let properties = schema.get("properties").and_then(Value::as_object);
    for (name, property) in properties.into_iter().flatten() {
        let Some(property) = property.as_object() else {
            continue;
        };
        path.push(name.clone());
        if let Some(annotation) = property.get(ANNOTATION) {
            let header = annotation
                .as_str()
                .map(|name| format!("Mcp-Param-{name}"))
                .filter(|header| header.len() > "Mcp-Param-".len())
                .filter(|header| HeaderName::from_bytes(header.as_bytes()).is_ok())
                .ok_or_else(|| format!("{annotation} isn't a valid `{ANNOTATION}`"))?;
            if !has_simple_type(property) {
                return Err(format!(
                    "`{ANNOTATION}` needs a string, an integer or a boolean, unlike `{name}`"
                ));
            }
            let path = path.clone();
            params.push(HeaderParam { header, path });
        }
        collect(property, path, params)?;
        path.pop();
    }
    Ok(())
}

fn has_simple_type(schema: &Map<String, Value>) -> bool {
    let is_simple = |kind: &Value| matches!(kind.as_str(), Some("string" | "integer" | "boolean"));
    match schema.get("type") {
        Some(Value::Array(kinds)) => {
            let mut kinds = kinds.iter().filter(|kind| *kind != "null").peekable();
            kinds.peek().is_some() && kinds.all(is_simple)
        }
        Some(kind) => is_simple(kind),
        None => false,
    }
}

/// Counts them in all places where a schema can have them.
fn count_annotations(schema: &Map<String, Value>) -> usize {
    let nested = schema
        .iter()
        .map(|(keyword, value)| match keyword.as_str() {
            ANNOTATION => 1,
            "const" | "default" | "enum" | "examples" => 0,
            // The keys of these are names, not keywords.
            "properties" | "patternProperties" | "dependentSchemas" | "$defs" | "definitions" => {
                value
                    .as_object()
                    .into_iter()
                    .flat_map(Map::values)
                    .map(count_in_value)
                    .sum()
            }
            _ => count_in_value(value),
        });
    nested.sum()
}

fn count_in_value(value: &Value) -> usize {
    match value {
        Value::Object(schema) => count_annotations(schema),
        Value::Array(schemas) => schemas.iter().map(count_in_value).sum(),
        _ => 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn list(properties: Value) -> McpToolList {
        McpToolList::parse(&json!({"tools": [{
            "name": "query",
            "inputSchema": {"type": "object", "properties": properties},
        }]}))
        .unwrap()
    }

    #[test]
    fn annotated_arguments_become_headers() {
        let headers = ToolHeaders::from_list(&mut list(json!({
            "region": {"type": "string", "x-mcp-header": "Region"},
            "limits": {"type": "object", "properties": {
                "rows": {"type": ["integer", "null"], "x-mcp-header": "Rows"},
            }},
            "dry": {"type": "boolean", "x-mcp-header": "Dry"},
            "x-mcp-header": {"type": "string", "default": {"x-mcp-header": 1}},
        })));
        let headers = |arguments: Value| headers.headers("query", arguments.as_object());
        let mut all = headers(json!({"region": "Zürich", "limits": {"rows": 5.0}, "dry": true}));
        all.sort();
        let expected = [
            ("Mcp-Param-Dry", "true"),
            ("Mcp-Param-Region", "=?base64?WsO8cmljaA==?="),
            ("Mcp-Param-Rows", "5"),
        ];
        assert_eq!(all, expected.map(|(n, v)| (n.to_owned(), v.to_owned())));
        assert!(headers(json!({"region": null, "limits": {}})).is_empty());
        assert!(headers(json!(null)).is_empty());
    }

    #[test]
    fn tools_with_forbidden_annotations_are_removed() {
        let annotated = |name: &str| json!({"type": "string", "x-mcp-header": name});
        for properties in [
            json!({"a": annotated("")}),
            json!({"a": annotated("two words")}),
            json!({"a": annotated("line\nbreak")}),
            json!({"a": {"type": "string", "x-mcp-header": 5}}),
            json!({"a": annotated("Same"), "b": annotated("same")}),
            json!({"a": {"type": "number", "x-mcp-header": "A"}}),
            json!({"a": {"type": "object", "x-mcp-header": "A"}}),
            json!({"a": {"x-mcp-header": "A"}}),
            json!({"a": {"type": "array", "items": annotated("A")}}),
            json!({"a": {"anyOf": [annotated("A"), {"type": "null"}]}}),
        ] {
            let mut list = list(properties);
            ToolHeaders::from_list(&mut list);
            assert!(list.tools.is_empty(), "{:?}", properties_of(&list));
        }
    }

    fn properties_of(list: &McpToolList) -> Vec<&Value> {
        let tools = list.tools.iter();
        tools.map(|tool| &tool.input_schema["properties"]).collect()
    }
}

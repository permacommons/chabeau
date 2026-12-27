//! Tools of MCP servers, and the names under which models see them.

use super::client::{McpClientManager, McpServerState};
use crate::core::builtin_tools;
use rust_mcp_schema::{ContentBlock, ListToolsResult};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::{HashMap, HashSet};
use tracing::debug;

/// Providers limit how many tools a request may have, and models choose worse if there
/// are too many.
const MAX_OFFERED_TOOLS_PER_SERVER: usize = 100;

/// The longest tool name that all providers accept.
const MAX_NAME_LENGTH: usize = 64;

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpTool {
    pub name: String,
    pub title: Option<String>,
    pub description: Option<String>,
    pub annotations: Option<Value>,
    /// The complete schema, as the server sent it.
    pub input_schema: Map<String, Value>,
}

/// What a server claims that a tool does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum McpToolHint {
    ReadOnly,
    Destructive,
}

impl McpToolHint {
    pub fn label(self) -> &'static str {
        match self {
            Self::ReadOnly => "read-only",
            Self::Destructive => "destructive",
        }
    }
}

impl McpTool {
    /// `None` if the server doesn't say. The specification considers such tools to be
    /// possibly destructive.
    pub fn hint(&self) -> Option<McpToolHint> {
        let annotations = self.annotations.as_ref()?;
        if annotations["readOnlyHint"] == true {
            Some(McpToolHint::ReadOnly)
        } else if annotations["destructiveHint"] == true {
            Some(McpToolHint::Destructive)
        } else {
            None
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct McpToolList {
    pub tools: Vec<McpTool>,
    pub next_cursor: Option<String>,
}

impl McpToolList {
    /// Skips tools that can't be used, so that the others still can.
    pub(crate) fn parse(result: &Value) -> Result<Self, String> {
        let tools = result["tools"]
            .as_array()
            .ok_or("The server sent no list of tools.")?;
        let tools = tools.iter().filter_map(|tool| {
            McpTool::deserialize(tool)
                .inspect_err(|err| debug!(name = %tool["name"], %err, "Skipping MCP tool"))
                .ok()
        });
        Ok(Self {
            tools: tools.collect(),
            next_cursor: result["nextCursor"].as_str().map(str::to_owned),
        })
    }
}

impl From<ListToolsResult> for McpToolList {
    fn from(result: ListToolsResult) -> Self {
        serde_json::to_value(result)
            .map_err(|err| err.to_string())
            .and_then(|result| Self::parse(&result))
            .unwrap_or_default()
    }
}

/// What a tool call returned.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpToolResult {
    pub content: Vec<ContentBlock>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub is_error: Option<bool>,
    #[serde(rename = "_meta", skip_serializing_if = "Option::is_none")]
    pub meta: Option<Map<String, Value>>,
    /// Not only objects, since version 2026-07-28 of the protocol.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub structured_content: Option<Value>,
}

impl McpToolResult {
    pub(crate) fn error(message: String) -> Self {
        Self {
            content: vec![ContentBlock::text_content(message)],
            is_error: Some(true),
            meta: None,
            structured_content: None,
        }
    }
}

impl McpServerState {
    pub fn tool_hint(&self, name: &str) -> Option<McpToolHint> {
        let mut tools = self.cached_tools.iter().flat_map(|list| &list.tools);
        tools.find(|tool| tool.name == name)?.hint()
    }

    fn allowed_tools_list(&self) -> impl Iterator<Item = &McpTool> {
        let tools = self.cached_tools.iter().flat_map(|list| &list.tools);
        tools.filter(|tool| {
            self.allowed_tools().is_none_or(|allowed| {
                allowed
                    .iter()
                    .any(|name| name.eq_ignore_ascii_case(&tool.name))
            })
        })
    }

    /// The tools of this server that models may use.
    pub fn offered_tools(&self) -> impl Iterator<Item = &McpTool> {
        self.allowed_tools_list().take(MAX_OFFERED_TOOLS_PER_SERVER)
    }

    /// Says how to choose tools if the server has too many.
    pub fn too_many_tools_warning(&self) -> Option<String> {
        let count = self.allowed_tools_list().count();
        (count > MAX_OFFERED_TOOLS_PER_SERVER).then(|| {
            let id = &self.config.id;
            format!(
                "MCP server {id} has {count} tools. Models can only use the first \
                 {MAX_OFFERED_TOOLS_PER_SERVER}. To choose others, list them in \
                 `allowed_tools` with `chabeau mcp edit {id} -a`."
            )
        })
    }
}

/// A tool together with the name that models use for it.
pub struct OfferedTool<'a> {
    pub name: String,
    pub server: &'a McpServerState,
    pub tool: &'a McpTool,
}

impl McpClientManager {
    /// All tools that models may use. They keep their names if possible. If several
    /// servers have a tool with the same name, the names start with the server's ID.
    pub fn offered_tools(&self) -> Vec<OfferedTool<'_>> {
        let tools: Vec<_> = self
            .servers()
            .filter(|server| server.config.is_enabled())
            .flat_map(|server| server.offered_tools().map(move |tool| (server, tool)))
            .map(|(server, tool)| (server, tool, to_valid_name(&tool.name)))
            .collect();
        let mut counts = HashMap::new();
        for (_, _, name) in &tools {
            *counts.entry(name.to_ascii_lowercase()).or_insert(0) += 1;
        }

        let mut taken = HashSet::new();
        let tools = tools.into_iter().map(|(server, tool, name)| {
            let is_free = |name: &str| {
                let key = name.to_ascii_lowercase();
                !counts.contains_key(&key) && !taken.contains(&key) && !is_reserved(name)
            };
            let is_unique = counts[&name.to_ascii_lowercase()] == 1 && !is_reserved(&name);
            let name = if is_unique {
                name
            } else {
                let name = to_valid_name(&format!("{}_{}", server.config.id, tool.name));
                (1..)
                    .map(|number| match number {
                        1 => name.clone(),
                        _ => with_suffix(&name, &format!("_{number}")),
                    })
                    .find(|name| is_free(name))
                    .unwrap_or(name)
            };
            taken.insert(name.to_ascii_lowercase());
            OfferedTool { name, server, tool }
        });
        tools.collect()
    }
}

fn is_reserved(name: &str) -> bool {
    builtin_tools::find_spec_by_model_name(name).is_some()
        || [
            super::MCP_READ_RESOURCE_TOOL,
            super::MCP_LIST_RESOURCES_TOOL,
            crate::core::INSTANT_RECALL_TOOL,
        ]
        .iter()
        .any(|reserved| reserved.eq_ignore_ascii_case(name))
}

/// Replaces what providers don't accept in tool names, such as dots.
fn to_valid_name(name: &str) -> String {
    let is_valid = |c: &char| c.is_ascii_alphanumeric() || matches!(c, '_' | '-');
    let name: String = name
        .chars()
        .map(|c| if is_valid(&c) { c } else { '_' })
        .collect();
    with_suffix(&name, "")
}

fn with_suffix(name: &str, suffix: &str) -> String {
    let length = name.len().min(MAX_NAME_LENGTH - suffix.len());
    format!("{}{suffix}", &name[..length])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::config::data::Config;
    use serde_json::json;

    fn manager(servers: &[(&str, &[&str])]) -> McpClientManager {
        let configs = servers.iter().map(|(id, _)| {
            json!({"id": id, "display_name": id, "command": "x", "transport": "stdio", "enabled": true})
        });
        let mut manager = McpClientManager::from_config(&Config {
            mcp_servers: configs
                .map(|config| serde_json::from_value(config).unwrap())
                .collect(),
            ..Config::default()
        });
        for (id, names) in servers {
            let tools: Vec<_> = names
                .iter()
                .map(|name| json!({"name": name, "inputSchema": {"type": "object"}}))
                .collect();
            let list = McpToolList::parse(&json!({"tools": tools})).unwrap();
            manager.server_mut(id).unwrap().set_cached_tools(list);
        }
        manager
    }

    fn names(manager: &McpClientManager) -> Vec<String> {
        let tools = manager.offered_tools().into_iter();
        tools.map(|offered| offered.name).collect()
    }

    #[test]
    fn schemas_stay_complete_and_unusable_tools_are_skipped() {
        let schema = json!({
            "type": "object",
            "additionalProperties": false,
            "$defs": {"Place": {"type": "string"}},
            "properties": {"place": {"$ref": "#/$defs/Place"}, "anything": true}
        });
        let list = McpToolList::parse(&json!({
            "tools": [{"name": "broken"}, {"name": "weather", "inputSchema": schema}],
            "nextCursor": "more"
        }))
        .unwrap();
        assert_eq!(list.tools.len(), 1);
        assert_eq!(json!(list.tools[0].input_schema), schema);
        assert_eq!(list.next_cursor.as_deref(), Some("more"));
        assert!(McpToolList::parse(&json!({})).is_err());
    }

    #[test]
    fn names_are_unique_and_valid() {
        let long = "x".repeat(80);
        let manager = manager(&[
            (
                "a",
                &["search", "files.read", "a_x", "x", "mcp_read_resource"],
            ),
            ("b", &["Search", &long, "x"]),
        ]);
        assert_eq!(
            names(&manager),
            [
                "a_search",
                "files_read",
                "a_x",
                "a_x_2",
                "a_mcp_read_resource",
                "b_Search",
                &long[..64],
                "b_x",
            ]
        );
    }

    #[test]
    fn allowed_tools_are_chosen_before_the_limit_applies() {
        let all: Vec<String> = (0..120).map(|n| format!("tool{n}")).collect();
        let all: Vec<&str> = all.iter().map(String::as_str).collect();
        let mut manager = manager(&[("a", &all)]);
        assert_eq!(names(&manager).len(), MAX_OFFERED_TOOLS_PER_SERVER);
        let server = manager.server_mut("a").unwrap();
        let warning = server.too_many_tools_warning().unwrap();
        assert!(warning.contains("has 120 tools"), "{warning}");

        server.config.allowed_tools = Some(vec!["tool119".into()]);
        assert_eq!(server.too_many_tools_warning(), None);
        assert_eq!(names(&manager), ["tool119"]);
    }
}

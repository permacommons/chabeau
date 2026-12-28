//! The list of MCP servers.

use super::roleplay::new_entry;
use super::{
    sanitize_picker_metadata, sanitize_picker_metadata_for_inspect, ActivePicker, PickerController,
    PickerData, PickerMode,
};
use crate::app::mcp_forms::place_of;
use crate::core::config::data::McpServerConfig;
use crate::ui::picker::{PickerItem, PickerState};

#[derive(Debug, Clone)]
pub struct McpPickerState {
    pub search_filter: String,
    pub all_items: Vec<PickerItem>,
}

impl PickerController {
    /// The state of the servers can change while the list is open, so it is only added
    /// when drawing.
    pub fn open_mcp_picker(&mut self, servers: &[&McpServerConfig]) {
        let mut items: Vec<_> = servers.iter().map(|server| item(server)).collect();
        items.push(new_entry("[New MCP server]", "Give models more tools"));
        let picker = ActivePicker {
            state: PickerState::new("MCP servers", items.clone(), 0),
            data: PickerData::Mcp(McpPickerState {
                search_filter: String::new(),
                all_items: items,
            }),
        };
        self.start_active_picker(picker, None);
    }

    pub fn filter_mcp_servers(&mut self) {
        self.filter_session_items(PickerMode::Mcp, &[]);
    }
}

fn item(server: &McpServerConfig) -> PickerItem {
    let (id, name) = (&server.id, &server.display_name);
    let place = place_of(server);
    let details = format!("Name: {name}\nID: {id}\nConnection: {place}");
    PickerItem {
        id: id.clone(),
        label: sanitize_picker_metadata(name),
        metadata: Some(sanitize_picker_metadata(&place)),
        inspect_metadata: Some(sanitize_picker_metadata_for_inspect(&details)),
        sort_key: Some(name.clone()),
    }
}

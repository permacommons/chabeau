//! Checkbox picker for enabling/disabling built-in tools.

use std::collections::HashSet;

use super::{
    ActivePicker, PickerController, PickerData, PickerMode, PickerState, ToolsPickerState,
};
use crate::core::builtin_tools;
use crate::core::config::data::Config;
use crate::ui::picker::PickerItem;

impl PickerController {
    pub fn open_tools_picker(&mut self, config: &Config) {
        let enabled: HashSet<String> =
            builtin_tools::canonical_enabled_ids(&config.builtin_tools.enabled)
                .into_iter()
                .collect();
        let items: Vec<PickerItem> = builtin_tools::tool_specs()
            .iter()
            .map(|spec| {
                let label = match spec.warning {
                    Some(_) => format!("[DANGEROUS] {}", spec.label),
                    None => spec.label.to_string(),
                };
                let metadata = match spec.warning {
                    Some(warning) => format!("{} • {} • {}", spec.group, warning, spec.summary),
                    None => format!("{} • {}", spec.group, spec.summary),
                };
                PickerItem {
                    id: spec.id.to_string(),
                    label,
                    metadata: Some(metadata),
                    inspect_metadata: Some(spec.inspect_text()),
                    sort_key: Some(spec.label.to_string()),
                }
            })
            .collect();
        let picker_state = PickerState::new("Built-in Tools", items.clone(), 0);
        let active = ActivePicker {
            state: picker_state,
            data: PickerData::Tools(ToolsPickerState {
                search_filter: String::new(),
                all_items: items,
                enabled,
            }),
        };
        self.start_active_picker(active, None);
    }

    pub fn filter_tools(&mut self) {
        self.filter_session_items(PickerMode::Tools, &[]);
    }

    pub fn toggle_selected_tool(&mut self) -> Option<String> {
        let selected = self
            .active()
            .and_then(|session| session.state.get_selected_item())
            .map(|item| item.id.clone())?;
        let state = self
            .active_mut()
            .and_then(|session| session.data.tools_state_mut())?;
        if state.enabled.contains(&selected) {
            state.enabled.remove(&selected);
        } else {
            state.enabled.insert(selected.clone());
        }
        Some(selected)
    }

    pub fn selected_tool_ids(&self) -> Vec<String> {
        let Some(state) = self.active().and_then(|session| session.data.tools_state()) else {
            return Vec::new();
        };
        let enabled: Vec<String> = state.enabled.iter().cloned().collect();
        builtin_tools::canonical_enabled_ids(&enabled)
    }
}

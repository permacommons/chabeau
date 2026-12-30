//! Checkbox picker for built-in tools and permission scopes.

use std::collections::HashSet;

use super::{
    ActivePicker, PickerController, PickerData, PickerMode, PickerState, ToolsPickerState,
};
use crate::core::builtin_tools::{
    self, PERMISSION_CROSS_PROVIDER_ID, PERMISSION_INTERACTIVE_COMMANDS_ID,
    PERMISSION_LOCAL_ADDRESSES_ID,
};
use crate::core::config::data::Config;
use crate::core::services::ServiceKeySource;
use crate::ui::picker::PickerItem;

/// Describes what the "auto" web search setting does. Reads the keyring.
pub(crate) fn web_search_behavior_summary() -> String {
    match crate::core::services::service_key_source("brave") {
        Ok(Some(ServiceKeySource::Environment(var))) => {
            format!("Auto uses Brave Search (API key from {var}).")
        }
        Ok(Some(ServiceKeySource::Keyring)) => {
            "Auto uses Brave Search (stored API key).".to_string()
        }
        Ok(None) => "Auto uses Exa Search (free anonymous endpoint; no Brave API key configured)."
            .to_string(),
        Err(_) => {
            "Auto uses Exa Search (free anonymous endpoint; Brave key unavailable).".to_string()
        }
    }
}

fn cross_provider_inspect(enabled: bool) -> String {
    format!(
        "Permission scope: Allow cross-provider access\n\nCurrent setting: {}\n\nAffects:\n- builtin_models: enables resource=\"providers\" and listing models for other providers\n- builtin_run_prompt: enables the optional provider argument for other providers\n\nWhen off, both tools are restricted to the current provider.",
        if enabled {
            "enabled (all configured providers)"
        } else {
            "disabled (current provider only)"
        }
    )
}

fn interactive_commands_inspect(enabled: bool) -> String {
    format!(
        "⚠ DANGEROUS: Allow interactive commands\n\nPermission scope: Allow interactive commands\nCurrent setting: {}\n\nAffects:\n- builtin_execute_command: exposes the interactive argument and allows terminal handoff through a PTY for commands such as sudo or ssh. Normal tool approval/YOLO rules apply.",
        if enabled { "enabled" } else { "disabled" }
    )
}

fn local_addresses_inspect(enabled: bool) -> String {
    format!(
        "Permission scope: Allow local addresses\n\nCurrent setting: {}\n\nAffects:\n- builtin_fetch_url: can open addresses on this computer and its local network, such as a development server, a router or other devices. Normal tool approval/YOLO rules apply.\n\nWhen off, these addresses are refused, and so are redirects to them.",
        if enabled { "enabled" } else { "disabled" }
    )
}

impl PickerController {
    pub fn open_tools_picker(&mut self, config: &Config, web_search_behavior: String) {
        let enabled: HashSet<String> =
            builtin_tools::canonical_enabled_ids(&config.builtin_tools.enabled)
                .into_iter()
                .collect();
        let mut items = Vec::new();

        items.push(PickerItem {
            id: PERMISSION_CROSS_PROVIDER_ID.to_string(),
            label: "Allow cross-provider access".to_string(),
            metadata: Some(
                "Permission scope • Allow builtin_models and run_prompt to access other configured providers."
                    .to_string(),
            ),
            inspect_metadata: Some(cross_provider_inspect(
                config.builtin_tools.cross_provider_access,
            )),
            sort_key: Some("Permission scopes".to_string()),
        });
        items.push(PickerItem {
            id: PERMISSION_INTERACTIVE_COMMANDS_ID.to_string(),
            label: "Allow interactive commands".to_string(),
            metadata: Some(
                "Permission scope • DANGEROUS: Allow execute_command to run interactive terminal-handoff commands (sudo/ssh)."
                    .to_string(),
            ),
            inspect_metadata: Some(interactive_commands_inspect(
                config.builtin_tools.allow_interactive_commands,
            )),
            sort_key: Some("Permission scopes".to_string()),
        });

        items.push(PickerItem {
            id: PERMISSION_LOCAL_ADDRESSES_ID.to_string(),
            label: "Allow local addresses".to_string(),
            metadata: Some(
                "Permission scope • Allow opening addresses on this computer and its network."
                    .to_string(),
            ),
            inspect_metadata: Some(local_addresses_inspect(
                config.builtin_tools.allow_local_addresses,
            )),
            sort_key: Some("Permission scopes".to_string()),
        });

        for spec in builtin_tools::tool_specs() {
            let metadata = match spec.warning {
                Some(warning) => format!("{} • {} • {}", spec.group, warning, spec.summary),
                None => format!("{} • {}", spec.group, spec.summary),
            };
            items.push(PickerItem {
                id: spec.id.to_string(),
                label: spec.label.to_string(),
                metadata: Some(metadata),
                inspect_metadata: Some(spec.inspect_text(config)),
                sort_key: Some(spec.label.to_string()),
            });
        }

        let picker_state = PickerState::new("Built-in Tools", items.clone(), 0);
        let active = ActivePicker {
            state: picker_state,
            data: PickerData::Tools(Box::new(ToolsPickerState {
                search_filter: String::new(),
                all_items: items,
                original_enabled: enabled.clone(),
                enabled,
                cross_provider_access: config.builtin_tools.cross_provider_access,
                allow_interactive_commands: config.builtin_tools.allow_interactive_commands,
                allow_local_addresses: config.builtin_tools.allow_local_addresses,
                original_allow_local_addresses: config.builtin_tools.allow_local_addresses,
                original_cross_provider_access: config.builtin_tools.cross_provider_access,
                original_allow_interactive_commands: config
                    .builtin_tools
                    .allow_interactive_commands,
                esc_discard_armed: false,
                web_search_behavior,
            })),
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
        let session = self.active_mut()?;
        let updated_inspect = {
            let state = session.data.tools_state_mut()?;
            match selected.as_str() {
                PERMISSION_CROSS_PROVIDER_ID => {
                    state.cross_provider_access = !state.cross_provider_access;
                    Some(cross_provider_inspect(state.cross_provider_access))
                }
                PERMISSION_INTERACTIVE_COMMANDS_ID => {
                    state.allow_interactive_commands = !state.allow_interactive_commands;
                    Some(interactive_commands_inspect(
                        state.allow_interactive_commands,
                    ))
                }
                PERMISSION_LOCAL_ADDRESSES_ID => {
                    state.allow_local_addresses = !state.allow_local_addresses;
                    Some(local_addresses_inspect(state.allow_local_addresses))
                }
                _ => {
                    if state.enabled.contains(&selected) {
                        state.enabled.remove(&selected);
                    } else {
                        state.enabled.insert(selected.clone());
                    }
                    None
                }
            }
        };
        if let Some(inspect_metadata) = updated_inspect {
            if let Some(item) = session
                .state
                .items
                .iter_mut()
                .find(|item| item.id == selected)
            {
                item.inspect_metadata = Some(inspect_metadata);
            }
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

    pub fn selected_permission_scopes(&self) -> (bool, bool, bool) {
        self.active()
            .and_then(|session| session.data.tools_state())
            .map(|state| {
                (
                    state.cross_provider_access,
                    state.allow_interactive_commands,
                    state.allow_local_addresses,
                )
            })
            .unwrap_or_default()
    }
}

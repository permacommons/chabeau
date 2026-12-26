//! Reasoning effort picker, which lists levels in order instead of sorting them.

use super::{ActivePicker, EffortPickerState, PickerController, PickerData, PickerMode};
use crate::api::neutral::Effort;
use crate::api::EffortLevels;
use crate::ui::picker::{PickerItem, PickerState};

/// Not the name of a level, so that it reads as no particular effort.
const PROVIDER_DEFAULT_ID: &str = "[provider_default]";

fn description(level: Effort) -> &'static str {
    match level {
        Effort::Off => "Answer without reasoning",
        Effort::Minimal => "As little reasoning as possible",
        Effort::Low => "Faster and cheaper",
        Effort::Medium => "A balance of speed and thoroughness",
        Effort::High => "Slower and more thorough",
        Effort::Xhigh => "For long and difficult tasks",
        Effort::Max => "As thorough as possible, at the highest cost",
    }
}

fn item(id: &str, label: String, metadata: String) -> PickerItem {
    PickerItem {
        id: id.to_string(),
        label,
        inspect_metadata: Some(metadata.clone()),
        metadata: Some(metadata),
        sort_key: None,
    }
}

impl PickerController {
    pub fn open_effort_picker(
        &mut self,
        supported: EffortLevels,
        is_reported: bool,
        active: Option<Effort>,
        saved: Option<Effort>,
    ) {
        let default = match supported.default {
            Some(level) => level.as_str().to_string(),
            None if is_reported => "Leave it to the provider".to_string(),
            None => "Leave it to the provider. It doesn't report which levels work with this model"
                .to_string(),
        };
        let mut items = vec![item(
            PROVIDER_DEFAULT_ID,
            "[Provider default]".to_string(),
            default,
        )];
        items.extend(supported.levels.iter().map(|level| {
            let marker = if saved == Some(*level) { "*" } else { "" };
            item(
                level.as_str(),
                format!("{}{marker}", level.as_str()),
                description(*level).to_string(),
            )
        }));
        let picker = ActivePicker {
            state: PickerState::new("Pick Effort", items.clone(), 0),
            data: PickerData::Effort(EffortPickerState {
                search_filter: String::new(),
                all_items: items,
                supported,
                is_reported,
            }),
        };
        let selected = active.map_or(PROVIDER_DEFAULT_ID, Effort::as_str);
        self.start_active_picker(picker, Some(selected.to_string()));
    }

    pub fn filter_efforts(&mut self) {
        self.filter_session_items(PickerMode::Effort, &[]);
    }
}

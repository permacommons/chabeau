//! Command palette: a list in a fixed order, searched by name, shortcut, slash
//! command and related words.

use std::collections::HashMap;

use super::{ActivePicker, PickerController, PickerData};
use crate::ui::picker::{PickerItem, PickerState};

#[derive(Debug, Clone)]
pub struct CommandDetails {
    pub section: &'static str,
    /// Related words that the search finds too.
    pub keywords: &'static str,
    /// Why the command can't be used right now.
    pub unavailable: Option<&'static str>,
}

/// The metadata of each item is its shortcut or slash command.
#[derive(Debug, Clone)]
pub struct CommandPickerState {
    pub search_filter: String,
    pub all_items: Vec<PickerItem>,
    pub details: HashMap<String, CommandDetails>,
}

impl CommandPickerState {
    fn is_available(&self, item: &PickerItem) -> bool {
        let details = self.details.get(&item.id);
        details.is_some_and(|details| details.unavailable.is_none())
    }

    /// How well an item matches every word of the search, with 0 as the best match.
    fn rank(&self, item: &PickerItem, words: &[String]) -> Option<u8> {
        let label = item.label.to_lowercase();
        let keywords = self.details.get(&item.id).map_or("", |it| it.keywords);
        let related = format!("{} {keywords}", item.metadata.as_deref().unwrap_or(""));
        let related = related.to_lowercase();
        let ranks = words.iter().map(|word| {
            if has_word_starting_with(&label, word) {
                Some(0)
            } else if word.chars().count() > 2 && label.contains(word) {
                Some(1)
            } else {
                has_word_starting_with(&related, word).then_some(2)
            }
        });
        ranks
            .collect::<Option<Vec<_>>>()
            .map(|ranks| ranks.into_iter().max().unwrap_or(0))
    }

    /// The items to show: all of them in their order, or the matches, best first.
    /// Among equally good matches, those that can be used come first.
    fn matches(&self) -> Vec<PickerItem> {
        let words: Vec<String> = self
            .search_filter
            .split_whitespace()
            .map(|word| word.trim_start_matches('/').to_lowercase())
            .filter(|word| !word.is_empty())
            .collect();
        if words.is_empty() {
            return self.all_items.clone();
        }
        let mut found: Vec<_> = self
            .all_items
            .iter()
            .filter_map(|item| {
                let rank = self.rank(item, &words)?;
                Some(((rank, !self.is_available(item)), item))
            })
            .collect();
        found.sort_by_key(|(order, _)| *order);
        found.into_iter().map(|(_, item)| item.clone()).collect()
    }
}

fn has_word_starting_with(text: &str, start: &str) -> bool {
    text.match_indices(start).any(|(index, _)| {
        let before = text[..index].chars().next_back();
        !before.is_some_and(char::is_alphanumeric)
    })
}

impl PickerController {
    pub fn open_command_picker(&mut self, commands: Vec<(PickerItem, CommandDetails)>) {
        let details = commands
            .iter()
            .map(|(item, details)| (item.id.clone(), details.clone()))
            .collect();
        let items: Vec<_> = commands.into_iter().map(|(item, _)| item).collect();
        let picker = ActivePicker {
            state: PickerState::new("Commands", items.clone(), 0),
            data: PickerData::Commands(CommandPickerState {
                search_filter: String::new(),
                all_items: items,
                details,
            }),
        };
        self.start_active_picker(picker, None);
        self.filter_commands();
    }

    /// Applies the search and selects the first command that can be used.
    pub fn filter_commands(&mut self) {
        let Some(picker) = self.active_mut() else {
            return;
        };
        let Some(commands) = picker.data.command_state() else {
            return;
        };
        let items = commands.matches();
        let first = items.iter().position(|item| commands.is_available(item));
        picker.state.items = items;
        picker.state.selected = first.unwrap_or(0);
        self.update_title();
    }
}

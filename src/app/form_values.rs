//! What forms for the config file have in common.

use crate::ui::form::{Choice, FieldValue, Secret};
use serde_json::Number;
use std::collections::HashMap;

/// The values of the fields by ID.
#[derive(Clone, Default)]
pub(super) struct Values(HashMap<String, FieldValue>);

impl Values {
    pub fn put(&mut self, id: &str, value: FieldValue) {
        self.0.insert(id.to_owned(), value);
    }

    pub fn put_text(&mut self, id: &str, text: impl Into<String>) {
        self.put(id, FieldValue::Text(text.into()));
    }

    pub fn put_choice(&mut self, id: &str, choice: impl Into<String>) {
        self.put(id, FieldValue::Choice(choice.into()));
    }

    pub fn contains(&self, id: &str) -> bool {
        self.0.contains_key(id)
    }

    /// Text fields without a text are the same as missing ones.
    pub fn text(&self, id: &str) -> &str {
        match self.0.get(id) {
            Some(FieldValue::Text(text)) => text,
            _ => "",
        }
    }

    pub fn secret(&self, id: &str) -> &str {
        match self.0.get(id) {
            Some(FieldValue::Secret(Secret(text))) => text,
            _ => "",
        }
    }

    pub fn choice(&self, id: &str) -> Option<&str> {
        match self.0.get(id) {
            Some(FieldValue::Choice(choice)) => Some(choice),
            _ => None,
        }
    }

    pub fn choices(&self, id: &str) -> &[String] {
        match self.0.get(id) {
            Some(FieldValue::Choices(choices)) => choices,
            _ => &[],
        }
    }

    pub fn number(&self, id: &str) -> Option<Number> {
        match self.0.get(id) {
            Some(FieldValue::Number(number)) => Some(number.clone()),
            _ => None,
        }
    }

    pub fn toggle(&self, id: &str) -> Option<bool> {
        match self.0.get(id) {
            Some(FieldValue::Bool(value)) => Some(*value),
            _ => None,
        }
    }
}

impl From<Vec<(String, FieldValue)>> for Values {
    fn from(values: Vec<(String, FieldValue)>) -> Self {
        Self(values.into_iter().collect())
    }
}

/// Choices from their values and labels.
pub(super) fn choices(labels: &[(&str, &str)]) -> Vec<Choice> {
    let choices = labels.iter();
    choices.map(|(id, label)| Choice::new(*id, label)).collect()
}

/// Makes an ID such as `my-server` or `my-server-2`. Names without any usable characters
/// lead to `fallback`.
pub(super) fn id_for_name(name: &str, fallback: &str, taken: &[String]) -> String {
    unused_id(name, char::is_ascii_alphanumeric, fallback, taken)
}

/// Like [`id_for_name`], but keeps letters such as `ë`.
pub(super) fn unicode_id_for_name(name: &str, fallback: &str, taken: &[String]) -> String {
    unused_id(name, |c| c.is_alphanumeric(), fallback, taken)
}

fn unused_id(
    name: &str,
    is_usable: impl Fn(&char) -> bool,
    fallback: &str,
    taken: &[String],
) -> String {
    let words = name.split(|c: char| !is_usable(&c));
    let words: Vec<_> = words.filter(|word| !word.is_empty()).collect();
    let id = words.join("-").to_lowercase();
    let id = if id.is_empty() { fallback } else { &id };
    let numbered = (2..).map(|number| format!("{id}-{number}"));
    std::iter::once(id.to_owned())
        .chain(numbered)
        .find(|id| !taken.contains(id))
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_are_made_from_names() {
        let taken = ["openai".to_owned(), "my-server".to_owned()];
        for (name, id) in [
            ("My Server", "my-server-2"),
            (" LM Studio (local) ", "lm-studio-local"),
            ("OpenAI", "openai-2"),
            ("☃", "provider"),
        ] {
            assert_eq!(id_for_name(name, "provider", &taken), id);
        }
        assert_eq!(id_for_name("Zoë", "provider", &[]), "zo");
        assert_eq!(unicode_id_for_name("Zoë", "persona", &[]), "zoë");
    }
}

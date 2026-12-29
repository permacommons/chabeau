//! IDs that name providers, MCP servers and personas in commands and in the config file.

/// Whether an ID may have a character. Letters of all languages are fine.
pub fn is_id_char(c: char) -> bool {
    c.is_alphanumeric() || matches!(c, '-' | '_')
}

/// Makes an ID such as `my-server` or `my-server-2`. Names without any letters or numbers
/// lead to `fallback`.
pub fn id_for_name(name: &str, fallback: &str, taken: &[String]) -> String {
    let words = name.split(|c: char| !c.is_alphanumeric());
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
        let taken = ["openai".to_owned(), "ada".to_owned(), "ada-2".to_owned()];
        for (name, id) in [
            (" LM Studio (local) ", "lm-studio-local"),
            ("OpenAI", "openai-2"),
            ("Ada", "ada-3"),
            ("Zoë AI", "zoë-ai"),
            ("日本語 サーバー", "日本語-サーバー"),
            ("☃", "provider"),
            ("", "provider"),
        ] {
            assert_eq!(id_for_name(name, "provider", &taken), id);
            assert!(id.chars().all(is_id_char));
        }
    }
}

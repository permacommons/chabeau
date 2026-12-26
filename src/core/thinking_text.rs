//! Decides which requests ask for the text of the model's thinking.
//!
//! Some providers only send it on request. Asking must not change how the model
//! answers, so it is limited to models that think anyway. Providers that refuse
//! are asked only once per model.

use std::collections::HashSet;
use std::sync::{LazyLock, Mutex};

use crate::api::adapters::AdapterKind;
use crate::utils::url::host_is;

/// Base URLs and models that refused.
static REFUSED: LazyLock<Mutex<HashSet<(String, String)>>> = LazyLock::new(Default::default);

/// Whether to ask for the text. Other providers send it on their own or not at
/// all, and may reject the field.
pub(crate) fn needs_thinking_request(adapter: AdapterKind, base_url: &str, model: &str) -> bool {
    let is_supported = match adapter {
        AdapterKind::AnthropicMessages => thinks_by_default(model),
        // OpenRouter's documentation leaves open whether asking turns reasoning on.
        AdapterKind::OpenaiResponses => !host_is(base_url, "openrouter.ai"),
        AdapterKind::OpenaiChatCompletions => {
            sends_thought_tags(base_url) && model.contains("gemini")
        }
    };
    is_supported
        && !REFUSED
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .contains(&(base_url.to_owned(), model.to_owned()))
}

/// Whether requested thinking arrives inside the answer, in `<thought>` tags.
/// The path of Gemini's compatible API also covers proxies and test servers.
pub(crate) fn sends_thought_tags(base_url: &str) -> bool {
    reqwest::Url::parse(base_url)
        .is_ok_and(|url| url.path().trim_end_matches('/').ends_with("/v1beta/openai"))
}

pub(crate) fn remember_refusal(base_url: &str, model: &str) {
    REFUSED
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .insert((base_url.to_owned(), model.to_owned()));
}

/// Asking for the text also turns thinking on, so this must only accept models
/// where it is on already: Claude 5 and later.
fn thinks_by_default(model: &str) -> bool {
    let Some((_, name)) = model.split_once("claude-") else {
        return false;
    };
    let generation = name.split(['-', '.']).find_map(|part| part.parse().ok());
    generation.map_or(name.starts_with("mythos"), |generation: u32| {
        generation >= 5
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_claude_models_that_think_by_default_are_asked() {
        for (model, expected) in [
            ("claude-opus-5-6", true),
            ("claude-sonnet-5", true),
            ("claude-haiku-5-5", true),
            ("claude-mythos-preview", true),
            ("claude-opus-4-8", false),
            ("claude-sonnet-4-6", false),
            ("claude-sonnet-4-20250514", false),
            ("claude-haiku-4-5-20251001", false),
            ("claude-3-7-sonnet-latest", false),
            ("other-model-5", false),
        ] {
            let url = "https://api.anthropic.com/v1";
            let asked = needs_thinking_request(AdapterKind::AnthropicMessages, url, model);
            assert_eq!(asked, expected, "{model}");
        }
    }

    #[test]
    fn only_providers_that_need_it_are_asked() {
        use AdapterKind::{OpenaiChatCompletions as Chat, OpenaiResponses as Responses};
        let gemini = "https://generativelanguage.googleapis.com/v1beta/openai";
        for (adapter, url, model, expected) in [
            (Responses, "https://api.openai.com/v1", "gpt-5.5", true),
            (Responses, "https://openrouter.ai/api/v1", "gpt-5.5", false),
            (Chat, "https://api.openai.com/v1", "gpt-5.5", false),
            (
                Chat,
                "https://openrouter.ai/api/v1",
                "google/gemini-3-pro",
                false,
            ),
            (Chat, gemini, "gemini-3-pro", true),
            (
                Chat,
                "http://localhost:3000/v1beta/openai/",
                "gemini-3-pro",
                true,
            ),
            (Chat, gemini, "models/gemini-2.5-flash", true),
            (Chat, gemini, "gemma-3-27b-it", false),
        ] {
            assert_eq!(
                needs_thinking_request(adapter, url, model),
                expected,
                "{url} {model}"
            );
        }
    }
}

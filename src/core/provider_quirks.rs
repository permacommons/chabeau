//! What sets providers apart that share a protocol.
//!
//! These are fixed rules, by protocol, base URL and model. What Chabeau finds out
//! from a provider while it runs is in `model_info`.

use crate::api::adapters::AdapterKind;
use crate::api::neutral::RoutingField;
use crate::utils::url::host_is;

fn is_openrouter(base_url: &str) -> bool {
    host_is(base_url, "openrouter.ai")
}

fn is_mistral(base_url: &str) -> bool {
    host_is(base_url, "api.mistral.ai")
}

fn is_venice(base_url: &str) -> bool {
    host_is(base_url, "api.venice.ai")
}

fn is_poe(base_url: &str) -> bool {
    host_is(base_url, "api.poe.com")
}

/// Poe drops audio without an error unless it is sent as a generic file.
pub(crate) fn needs_media_as_files(base_url: &str) -> bool {
    is_poe(base_url)
}

/// Whether the model list tells which models take PDFs. Poe takes them, but its
/// list never mentions files.
pub(crate) fn lists_pdf_support(base_url: &str) -> bool {
    !is_poe(base_url)
}

/// Whether the provider only caches prompts on request. Others do it on their
/// own or not at all, and may reject the field.
pub(crate) fn needs_cache_request(adapter: AdapterKind, base_url: &str, model: &str) -> bool {
    match adapter {
        AdapterKind::AnthropicMessages => true,
        AdapterKind::OpenaiChatCompletions | AdapterKind::OpenaiResponses => {
            is_openrouter(base_url) && model.trim_start_matches('~').starts_with("anthropic/")
        }
    }
}

/// Whether the provider's model list tells if a model needs to be asked to cache
/// prompts. Qwen models on OpenRouter do if cache writes have a price. With other
/// models, such a price doesn't mean that.
pub(crate) fn lists_cache_requests(adapter: AdapterKind, base_url: &str, model: &str) -> bool {
    adapter == AdapterKind::OpenaiChatCompletions
        && is_openrouter(base_url)
        && model.starts_with("qwen/")
}

/// The field for an ID that keeps the requests of a conversation on the same server,
/// where its prompt is cached. OpenAI's newer models don't need it, and others may
/// reject it.
pub(crate) fn routing_key_field(adapter: AdapterKind, base_url: &str) -> Option<RoutingField> {
    if adapter == AdapterKind::AnthropicMessages {
        None
    } else if is_openrouter(base_url) {
        Some(RoutingField::SessionId)
    } else if is_mistral(base_url) || is_venice(base_url) {
        Some(RoutingField::PromptCacheKey)
    } else {
        None
    }
}

/// Whether to ask for the usage of a stream. Most providers only report it on
/// request, but some don't know the field. OpenRouter and Mistral always report it.
pub(crate) fn needs_usage_request(adapter: AdapterKind, base_url: &str) -> bool {
    adapter == AdapterKind::OpenaiChatCompletions
        && !is_openrouter(base_url)
        && !is_mistral(base_url)
}

/// Whether the provider is known to accept requests for usage. A request that it
/// rejects has another problem.
pub(crate) fn documents_usage_requests(base_url: &str) -> bool {
    host_is(base_url, "api.openai.com") || is_venice(base_url)
}

/// Whether the provider takes back reasoning that is plain text. Others may not
/// accept it.
pub(crate) fn accepts_reasoning_text(base_url: &str) -> bool {
    is_openrouter(base_url) || host_is(base_url, "api.cerebras.ai")
}

/// Whether to ask for the text of the model's thinking. Other providers send it on
/// their own or not at all, and may reject the field.
///
/// Asking must not change how the model answers, so it is limited to models that
/// think anyway.
pub(crate) fn needs_thinking_request(adapter: AdapterKind, base_url: &str, model: &str) -> bool {
    match adapter {
        AdapterKind::AnthropicMessages => thinks_by_default(model),
        // OpenRouter's documentation leaves open whether asking turns reasoning on.
        AdapterKind::OpenaiResponses => !is_openrouter(base_url),
        AdapterKind::OpenaiChatCompletions => {
            sends_thought_tags(base_url) && model.contains("gemini")
        }
    }
}

/// Whether requested thinking arrives inside the answer, in `<thought>` tags.
/// The path of Gemini's compatible API also covers proxies and test servers.
pub(crate) fn sends_thought_tags(base_url: &str) -> bool {
    reqwest::Url::parse(base_url)
        .is_ok_and(|url| url.path().trim_end_matches('/').ends_with("/v1beta/openai"))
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

    #[test]
    fn optional_fields_are_only_sent_where_needed() {
        let openai = AdapterKind::OpenaiChatCompletions;
        let openrouter = "https://openrouter.ai/api/v1";
        assert!(needs_cache_request(
            AdapterKind::AnthropicMessages,
            "https://gateway.example/v1",
            "model"
        ));
        assert!(needs_cache_request(
            openai,
            openrouter,
            "anthropic/claude-opus-5.6"
        ));
        assert!(needs_cache_request(
            openai,
            openrouter,
            "~anthropic/claude-sonnet-latest"
        ));
        assert!(needs_cache_request(
            AdapterKind::OpenaiResponses,
            openrouter,
            "anthropic/claude-opus-5.6"
        ));
        assert!(!needs_cache_request(openai, openrouter, "openai/gpt-oss"));
        assert!(!needs_cache_request(
            openai,
            "https://gateway.example/v1",
            "anthropic/claude"
        ));
        assert!(needs_usage_request(
            AdapterKind::OpenaiChatCompletions,
            "https://api.openai.com/v1"
        ));
        assert!(!needs_usage_request(
            AdapterKind::OpenaiChatCompletions,
            "https://api.mistral.ai/v1"
        ));
    }
}

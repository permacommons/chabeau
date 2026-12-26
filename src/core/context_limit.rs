//! How many tokens fit into the context of a model, as reported by the model list
//! of its provider and remembered while Chabeau runs.

use std::collections::{HashMap, HashSet};
use std::sync::{LazyLock, Mutex, PoisonError};
use std::time::Duration;

use crate::api::models::fetch_models_for_provider;
use crate::api::ModelInfo;
use crate::core::input_support::{announce_lookup, ModelTarget};

const LOOKUP_TIMEOUT: Duration = Duration::from_secs(10);

/// By base URL and model.
static KNOWN: LazyLock<Mutex<HashMap<(String, String), u64>>> = LazyLock::new(Default::default);

/// Models that were looked up, which happens only once.
static ATTEMPTED: LazyLock<Mutex<HashSet<(String, String)>>> = LazyLock::new(Default::default);

/// Keeps the limits from a model list, whatever it was fetched for.
pub(crate) fn remember(base_url: &str, models: &[ModelInfo]) {
    let mut known = KNOWN.lock().unwrap_or_else(PoisonError::into_inner);
    for info in models {
        if let Some(limit) = info.context_limit() {
            known.insert((base_url.to_owned(), info.id.clone()), limit);
        }
    }
}

pub(crate) fn known(base_url: &str, model: &str) -> Option<u64> {
    let known = KNOWN.lock().unwrap_or_else(PoisonError::into_inner);
    known.get(&(base_url.to_owned(), model.to_owned())).copied()
}

/// Looks up the limit in the background, once, unless it is known.
pub(crate) fn look_up(target: ModelTarget) {
    if known(&target.base_url, &target.model).is_some() {
        return;
    }
    let mut attempted = ATTEMPTED.lock().unwrap_or_else(PoisonError::into_inner);
    if !attempted.insert((target.base_url.clone(), target.model.clone())) {
        return;
    }
    tokio::spawn(async move {
        let lookup = fetch_models_for_provider(
            &target.client,
            &target.base_url,
            &target.api_key,
            &target.auth_mode,
            None,
        );
        match tokio::time::timeout(LOOKUP_TIMEOUT, lookup).await {
            Ok(Ok(_)) => announce_lookup(),
            Ok(Err(error)) => tracing::warn!(%error, "could not look up the context limit"),
            Err(_) => tracing::warn!("looking up the context limit timed out"),
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn limits_are_read_from_each_providers_model_list() {
        for (fields, expected) in [
            (json!({"context_length": 1000}), Some(1000)),
            (
                json!({"max_input_tokens": 1000, "max_tokens": 5}),
                Some(1000),
            ),
            (json!({"context_window": 1000}), Some(1000)),
            (
                json!({"context_window": {"context_length": 1000}, "context_length": 1000}),
                Some(1000),
            ),
            (
                json!({"context_window": null, "context_length": null}),
                None,
            ),
            (json!({"max_context_length": 1000}), Some(1000)),
            (json!({"max_model_len": 1000}), Some(1000)),
            (json!({"limits": {"max_context_length": 1000}}), Some(1000)),
            (
                json!({"model_spec": {"availableContextTokens": 1000}}),
                Some(1000),
            ),
            (json!({"context_length": 0}), None),
            (json!({}), None),
        ] {
            let mut model = fields.clone();
            model["id"] = json!("m");
            let info: ModelInfo = serde_json::from_value(model).unwrap();
            assert_eq!(info.context_limit(), expected, "{fields}");
        }
    }
}

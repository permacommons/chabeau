//! Keeps images in user messages within what the current model accepts.

use std::collections::HashMap;
use std::sync::{LazyLock, Mutex, PoisonError};
use std::time::Duration;

use crate::api::models::fetch_models_for_provider;
use crate::api::{ChatMessage, Role};

const LOOKUP_TIMEOUT: Duration = Duration::from_secs(5);

/// Image limits by base URL and model. `None` means that there is no known limit.
type KnownLimits = HashMap<(String, String), Option<usize>>;

static KNOWN_LIMITS: LazyLock<Mutex<KnownLimits>> = LazyLock::new(Default::default);

/// Leaves out images that the model is known not to accept. Returns a warning if
/// that affects a message that is being answered for the first time.
pub(crate) async fn drop_unsupported_images(
    client: &reqwest::Client,
    base_url: &str,
    api_key: &str,
    auth_mode: &str,
    model: &str,
    messages: &mut [ChatMessage],
) -> Option<String> {
    if !messages.iter().any(has_user_images) {
        return None;
    }
    let key = (base_url.to_string(), model.to_string());
    let known = KNOWN_LIMITS
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .get(&key)
        .copied();
    let limit = match known {
        Some(limit) => limit,
        None => {
            let lookup = fetch_models_for_provider(client, base_url, api_key, auth_mode, None);
            match tokio::time::timeout(LOOKUP_TIMEOUT, lookup).await {
                Ok(Ok(models)) => {
                    let info = models.data.iter().find(|info| info.id == model);
                    let limit = info.and_then(|info| info.image_input_limit());
                    KNOWN_LIMITS
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .insert(key, limit);
                    limit
                }
                Ok(Err(error)) => {
                    tracing::warn!(%error, "could not look up image support");
                    None
                }
                Err(_) => None,
            }
        }
    };
    apply_limit(messages, limit?, model)
}

fn has_user_images(message: &ChatMessage) -> bool {
    message.role == Role::User && !message.images.is_empty()
}

/// Keeps the most recent images.
fn apply_limit(messages: &mut [ChatMessage], limit: usize, model: &str) -> Option<String> {
    let from_tools: usize = messages
        .iter()
        .filter(|message| message.role != Role::User)
        .map(|message| message.images.len())
        .sum();
    let answers_latest = messages
        .iter()
        .rposition(|message| message.role == Role::User)
        .filter(|index| {
            let later = &messages[index + 1..];
            later.iter().all(|message| message.role == Role::System)
        });
    let explanation = if limit == 0 {
        "this model can't view images".to_string()
    } else {
        format!("this model accepts at most {limit} per request")
    };

    let mut remaining = limit.saturating_sub(from_tools);
    let mut warning = None;
    for (index, message) in messages.iter_mut().enumerate().rev() {
        if !has_user_images(message) {
            continue;
        }
        let dropped = message.images.len().saturating_sub(remaining);
        remaining -= message.images.len() - dropped;
        if dropped == 0 {
            continue;
        }
        let labels: Vec<String> = message
            .images
            .drain(..dropped)
            .map(|image| image.label.unwrap_or_else(|| "an image".to_string()))
            .collect();
        let labels = labels.join(", ");
        message.content.push_str(&format!(
            "\n\n[System-added: {labels} left out because {explanation}.]"
        ));
        if answers_latest == Some(index) {
            warning = Some(format!("{model} didn't get {labels}: {explanation}."));
        }
    }
    warning
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::image::ImageAttachment;
    use crate::utils::test_utils::{mock_http_ok, reply_to_mock_http_get, test_png_attachment};

    fn image(number: u32) -> ImageAttachment {
        test_png_attachment(4, 4).with_label(format!("[Image #{number}]"))
    }

    fn conversation() -> Vec<ChatMessage> {
        vec![
            ChatMessage::user("first").with_images(vec![image(1)]),
            ChatMessage::assistant("ok"),
            ChatMessage::user("second").with_images(vec![image(2), image(3)]),
        ]
    }

    #[test]
    fn most_recent_images_are_kept() {
        for (limit, kept, warned) in [
            (0, [0, 0], true),
            (1, [0, 1], true),
            (2, [0, 2], false),
            (3, [1, 2], false),
        ] {
            let mut messages = conversation();
            let warning = apply_limit(&mut messages, limit, "model");
            assert_eq!(
                [messages[0].images.len(), messages[2].images.len()],
                kept,
                "limit {limit}"
            );
            assert_eq!(warning.is_some(), warned, "limit {limit}");
            assert_eq!(messages[0].content.contains("left out"), kept[0] == 0);
        }

        let mut messages = conversation();
        apply_limit(&mut messages, 1, "model");
        assert_eq!(messages[2].images[0].label.as_deref(), Some("[Image #3]"));
        assert!(messages[2].content.contains("[Image #2] left out"));
    }

    #[test]
    fn tool_rounds_do_not_repeat_the_warning() {
        let mut messages = conversation();
        messages.push(ChatMessage::tool_result(None, "result", false));
        assert_eq!(apply_limit(&mut messages, 0, "model"), None);
        assert!(messages[2].images.is_empty());
    }

    #[tokio::test]
    async fn limits_are_looked_up_once() {
        let reply = mock_http_ok(
            "application/json",
            r#"{"data":[{"id":"blind","architecture":{"input_modalities":["text"]}}]}"#,
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base_url = format!("http://{}/v1", listener.local_addr().unwrap());
        // Answers one request, then stops listening.
        let server = tokio::spawn(async move { reply_to_mock_http_get(&listener, &reply).await });
        for _ in 0..2 {
            let mut messages = conversation();
            let warning = drop_unsupported_images(
                &reqwest::Client::new(),
                &base_url,
                "key",
                "openai",
                "blind",
                &mut messages,
            )
            .await;
            assert!(warning.expect("warning").contains("can't view images"));
        }
        server.await.unwrap();
    }
}

//! Keeps attachments in user messages within what the current model accepts.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{LazyLock, Mutex, PoisonError};
use std::time::Duration;

use crate::api::adapters::AdapterKind;
use crate::api::models::fetch_models_for_provider;
use crate::api::{ChatMessage, ModelInfo, Role};
use crate::core::user_attachments::{MediaKind, UserAttachment};

const LOOKUP_TIMEOUT: Duration = Duration::from_secs(5);

/// What a model accepts. `None` means that it is not known.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct InputSupport {
    /// Most images in one request.
    images: Option<usize>,
    pdf: Option<bool>,
    audio: Option<bool>,
    video: Option<bool>,
}

impl InputSupport {
    fn from_model(info: &ModelInfo, base_url: &str) -> Self {
        Self {
            images: info.image_input_limit(),
            // Poe takes PDFs, but its model list never mentions files.
            pdf: info
                .accepts_media(MediaKind::Pdf)
                .filter(|_| !is_poe(base_url)),
            audio: info.accepts_media(MediaKind::Audio),
            video: info.accepts_media(MediaKind::Video),
        }
    }

    fn rejects(&self, kind: MediaKind) -> bool {
        let accepted = match kind {
            MediaKind::Pdf => self.pdf,
            MediaKind::Audio => self.audio,
            MediaKind::Video => self.video,
        };
        accepted == Some(false)
    }

    /// The labels of attachments that can't be sent, with the reason.
    fn rejections(&self, draft: &[UserAttachment]) -> Vec<(String, String)> {
        let images = draft
            .iter()
            .filter(|attachment| matches!(attachment, UserAttachment::Image(_)))
            .count();
        // The most recent images are kept.
        let mut excess = self.images.map_or(0, |limit| images.saturating_sub(limit));
        let mut rejected = Vec::new();
        for attachment in draft {
            let explanation = match attachment {
                UserAttachment::Image(_) if excess > 0 => {
                    excess -= 1;
                    image_explanation(self.images.unwrap_or_default())
                }
                UserAttachment::Media(file) if self.rejects(file.kind) => {
                    media_explanation(file.kind).to_string()
                }
                _ => continue,
            };
            rejected.push((attachment.label().to_string(), explanation));
        }
        rejected
    }
}

/// Poe drops audio without an error unless it is sent as a generic file.
pub(crate) fn needs_media_as_files(base_url: &str) -> bool {
    is_poe(base_url)
}

fn is_poe(base_url: &str) -> bool {
    reqwest::Url::parse(base_url).is_ok_and(|url| url.host_str() == Some("api.poe.com"))
}

/// Support by base URL and model.
type KnownSupport = HashMap<(String, String), InputSupport>;

static KNOWN_SUPPORT: LazyLock<Mutex<KnownSupport>> = LazyLock::new(Default::default);

/// Lookups that are running or have failed, which aren't repeated for a draft.
static ATTEMPTED: LazyLock<Mutex<HashSet<(String, String)>>> = LazyLock::new(Default::default);

/// Changes when a lookup ends whose result may be on screen.
static GENERATION: AtomicU64 = AtomicU64::new(0);

pub(crate) fn generation() -> u64 {
    GENERATION.load(Ordering::Acquire)
}

/// Has the screen drawn again, after a lookup in the background.
pub(crate) fn announce_lookup() {
    GENERATION.fetch_add(1, Ordering::Release);
}

/// The model that attachments are for, and how to ask its provider about it.
#[derive(Clone)]
pub(crate) struct ModelTarget {
    pub client: reqwest::Client,
    pub base_url: String,
    pub api_key: String,
    pub auth_mode: String,
    pub adapter: AdapterKind,
    pub model: String,
}

impl ModelTarget {
    fn key(&self) -> (String, String) {
        (self.base_url.clone(), self.model.clone())
    }

    fn known_support(&self) -> Option<InputSupport> {
        let known = KNOWN_SUPPORT.lock().unwrap_or_else(PoisonError::into_inner);
        known.get(&self.key()).copied()
    }

    fn limited_by_protocol(&self, mut support: InputSupport) -> InputSupport {
        if matches!(self.adapter, AdapterKind::AnthropicMessages) {
            support.audio = Some(false);
            support.video = Some(false);
        }
        support
    }

    async fn look_up(&self) -> InputSupport {
        if let Some(support) = self.known_support() {
            return self.limited_by_protocol(support);
        }
        let lookup = fetch_models_for_provider(
            &self.client,
            &self.base_url,
            &self.api_key,
            &self.auth_mode,
            None,
        );
        let support = match tokio::time::timeout(LOOKUP_TIMEOUT, lookup).await {
            Ok(Ok(models)) => {
                let info = models.data.iter().find(|info| info.id == self.model);
                let support = info
                    .map(|info| InputSupport::from_model(info, &self.base_url))
                    .unwrap_or_default();
                KNOWN_SUPPORT
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .insert(self.key(), support);
                support
            }
            Ok(Err(error)) => {
                tracing::warn!(%error, "could not look up supported attachments");
                InputSupport::default()
            }
            Err(_) => InputSupport::default(),
        };
        self.limited_by_protocol(support)
    }

    /// Looks up in the background what the model accepts, once.
    pub(crate) fn look_up_for_draft(self) {
        if self.known_support().is_some() {
            return;
        }
        let mut attempted = ATTEMPTED.lock().unwrap_or_else(PoisonError::into_inner);
        if attempted.insert(self.key()) {
            tokio::spawn(async move {
                self.look_up().await;
                announce_lookup();
            });
        }
    }

    /// Attachments of an unsent message that the model is already known not to
    /// accept, with the reason.
    pub(crate) fn known_rejections(&self, draft: &[UserAttachment]) -> Vec<(String, String)> {
        let support = self.known_support().unwrap_or_default();
        self.limited_by_protocol(support).rejections(draft)
    }

    /// Like `known_rejections`, but asks the provider if necessary.
    pub(crate) async fn rejections(&self, draft: &[UserAttachment]) -> Vec<(String, String)> {
        self.look_up().await.rejections(draft)
    }
}

/// Leaves out attachments that the model is known not to accept. Returns a warning
/// if that affects a message that is being answered for the first time.
pub(crate) async fn drop_unsupported_attachments(
    target: &ModelTarget,
    messages: &mut [ChatMessage],
) -> Option<String> {
    if !messages
        .iter()
        .any(|message| has_user_images(message) || !message.media.is_empty())
    {
        return None;
    }
    let support = target.look_up().await;
    let model = &target.model;
    let warnings = [
        support
            .images
            .and_then(|limit| apply_limit(messages, limit, model)),
        drop_media(messages, &support, model),
    ];
    let warnings: Vec<String> = warnings.into_iter().flatten().collect();
    (!warnings.is_empty()).then(|| warnings.join(" "))
}

fn media_explanation(kind: MediaKind) -> &'static str {
    match kind {
        MediaKind::Pdf => "this model can't read PDFs directly",
        MediaKind::Audio => "this model can't listen to audio",
        MediaKind::Video => "this model can't watch videos",
    }
}

fn image_explanation(limit: usize) -> String {
    if limit == 0 {
        "this model can't view images".to_string()
    } else {
        format!("this model accepts at most {limit} per request")
    }
}

/// The user message that the model is about to answer, unless it already began to.
fn message_to_answer(messages: &[ChatMessage]) -> Option<usize> {
    messages
        .iter()
        .rposition(|message| message.role == Role::User)
        .filter(|index| {
            let later = &messages[index + 1..];
            later.iter().all(|message| message.role == Role::System)
        })
}

fn leave_out(message: &mut ChatMessage, labels: &str, explanation: &str) {
    message.content.push_str(&format!(
        "\n\n[System-added: {labels} left out because {explanation}.]"
    ));
}

fn drop_media(messages: &mut [ChatMessage], support: &InputSupport, model: &str) -> Option<String> {
    let to_answer = message_to_answer(messages);
    let mut warnings = Vec::new();
    for (index, message) in messages.iter_mut().enumerate() {
        for kind in [MediaKind::Pdf, MediaKind::Audio, MediaKind::Video] {
            let explanation = media_explanation(kind);
            if !support.rejects(kind) {
                continue;
            }
            let (dropped, kept): (Vec<_>, Vec<_>) = std::mem::take(&mut message.media)
                .into_iter()
                .partition(|file| file.kind == kind);
            message.media = kept;
            if dropped.is_empty() {
                continue;
            }
            let labels: Vec<_> = dropped.iter().map(|file| file.label.as_str()).collect();
            let labels = labels.join(", ");
            leave_out(message, &labels, explanation);
            if to_answer == Some(index) {
                warnings.push(format!("{model} didn't get {labels}: {explanation}."));
            }
        }
    }
    (!warnings.is_empty()).then(|| warnings.join(" "))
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
    let to_answer = message_to_answer(messages);
    let explanation = image_explanation(limit);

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
        leave_out(message, &labels, &explanation);
        if to_answer == Some(index) {
            warning = Some(format!("{model} didn't get {labels}: {explanation}."));
        }
    }
    warning
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::image::ImageAttachment;
    use crate::core::user_attachments::MediaFile;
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

    fn media(bytes: &[u8], label: &str) -> MediaFile {
        let mut file = MediaFile::from_bytes(bytes, String::new()).expect("media");
        file.label = label.into();
        file
    }

    #[test]
    fn only_rejected_media_is_left_out() {
        let mut messages = vec![ChatMessage::user("a"), ChatMessage::user("b")];
        messages[0].media = vec![media(b"ID3", "[Audio #1]")];
        messages[1].media = vec![
            media(b"%PDF-", "[PDF #1]"),
            media(b"ID3", "[Audio #2]"),
            media(b"\0\0\x01\xBA", "[Video #1]"),
        ];
        let support = InputSupport {
            pdf: Some(true),
            audio: Some(false),
            ..Default::default()
        };
        let warning = drop_media(&mut messages, &support, "model").expect("warning");
        assert_eq!(
            warning,
            "model didn't get [Audio #2]: this model can't listen to audio."
        );
        assert!(messages[0].media.is_empty());
        assert!(messages[0].content.contains("[Audio #1] left out"));
        let kept: Vec<_> = messages[1].media.iter().map(|file| file.kind).collect();
        assert_eq!(kept, [MediaKind::Pdf, MediaKind::Video]);
        assert_eq!(drop_media(&mut messages, &support, "model"), None);
    }

    #[test]
    fn drafts_are_checked_like_requests() {
        let draft = [
            UserAttachment::Image(image(1)),
            UserAttachment::Media(media(b"%PDF-", "[PDF #1]")),
            UserAttachment::Image(image(2)),
            UserAttachment::Media(media(b"ID3", "[Audio #1]")),
        ];
        let support = InputSupport {
            images: Some(1),
            pdf: Some(false),
            ..Default::default()
        };
        let labels: Vec<_> = support
            .rejections(&draft)
            .into_iter()
            .map(|r| r.0)
            .collect();
        assert_eq!(labels, ["[Image #1]", "[PDF #1]"]);
        assert!(InputSupport::default().rejections(&draft).is_empty());
    }

    #[test]
    fn poe_models_may_accept_pdfs() {
        let info: ModelInfo = serde_json::from_value(serde_json::json!({
            "id": "model", "architecture": {"input_modalities": ["text", "image"]},
        }))
        .unwrap();
        let pdf = |url: &str| InputSupport::from_model(&info, url).pdf;
        assert_eq!(pdf("https://api.poe.com/v1"), None);
        assert_eq!(pdf("https://openrouter.ai/api/v1"), Some(false));
        assert!(needs_media_as_files("https://api.poe.com/v1"));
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
        let target = ModelTarget {
            client: reqwest::Client::new(),
            base_url,
            api_key: "key".into(),
            auth_mode: "openai".into(),
            adapter: AdapterKind::OpenaiChatCompletions,
            model: "blind".into(),
        };
        let draft = [UserAttachment::Image(image(1))];
        assert!(target.known_rejections(&draft).is_empty());
        for _ in 0..2 {
            let mut messages = conversation();
            let warning = drop_unsupported_attachments(&target, &mut messages).await;
            assert!(warning.expect("warning").contains("can't view images"));
        }
        server.await.unwrap();
        assert_eq!(target.known_rejections(&draft).len(), 1);
    }
}

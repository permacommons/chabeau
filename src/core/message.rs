use crate::api::Role;
use serde::{Deserialize, Serialize};

use crate::core::image::ImageAttachment;
use crate::core::tool_history::ToolEntry;
use crate::core::user_attachments::{append_files, MediaFile, TextFile, UserAttachment};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub enum TranscriptRole {
    User,
    Assistant,
    AppInfo,
    AppWarning,
    AppError,
    AppLog,
    ToolCall,
    ToolResult,
}

#[derive(Debug, Clone)]
pub struct Message {
    /// Summarizes the turns before this user message.
    pub checkpoint: Option<Box<super::compaction::Checkpoint>>,
    pub role: TranscriptRole,
    pub content: String,
    pub images: Vec<ImageAttachment>,
    /// Text files attached by the user.
    pub files: Vec<TextFile>,
    /// PDFs, recordings and videos attached by the user.
    pub media: Vec<MediaFile>,
    /// What a tool message stands for. `content` is only its display text.
    pub tool: Option<Box<ToolEntry>>,
}

impl TranscriptRole {
    pub fn as_str(self) -> &'static str {
        match self {
            TranscriptRole::User => "user",
            TranscriptRole::Assistant => "assistant",
            TranscriptRole::AppInfo => "app/info",
            TranscriptRole::AppWarning => "app/warning",
            TranscriptRole::AppError => "app/error",
            TranscriptRole::AppLog => "app/log",
            TranscriptRole::ToolCall => "tool/call",
            TranscriptRole::ToolResult => "tool/result",
        }
    }

    /// The role this entry has in a request, if its text is sent as such.
    pub fn to_api_role(self) -> Option<Role> {
        match self {
            TranscriptRole::User => Some(Role::User),
            TranscriptRole::Assistant => Some(Role::Assistant),
            _ => None,
        }
    }

    pub fn is_user(self) -> bool {
        self == TranscriptRole::User
    }

    pub fn is_assistant(self) -> bool {
        self == TranscriptRole::Assistant
    }

    pub fn is_tool(self) -> bool {
        matches!(self, TranscriptRole::ToolCall | TranscriptRole::ToolResult)
    }

    pub fn is_app(self) -> bool {
        matches!(
            self,
            TranscriptRole::AppInfo
                | TranscriptRole::AppWarning
                | TranscriptRole::AppError
                | TranscriptRole::AppLog
        )
    }

    pub fn app_kind(self) -> Option<AppMessageKind> {
        match self {
            TranscriptRole::AppInfo => Some(AppMessageKind::Info),
            TranscriptRole::AppWarning => Some(AppMessageKind::Warning),
            TranscriptRole::AppError => Some(AppMessageKind::Error),
            TranscriptRole::AppLog => Some(AppMessageKind::Log),
            _ => None,
        }
    }
}

impl AsRef<str> for TranscriptRole {
    fn as_ref(&self) -> &str {
        self.as_str()
    }
}

impl PartialEq<&str> for TranscriptRole {
    fn eq(&self, other: &&str) -> bool {
        self.as_str() == *other
    }
}

impl TryFrom<&str> for TranscriptRole {
    type Error = String;

    fn try_from(value: &str) -> Result<Self, Self::Error> {
        match value {
            "user" => Ok(TranscriptRole::User),
            "assistant" => Ok(TranscriptRole::Assistant),
            "app/info" => Ok(TranscriptRole::AppInfo),
            "app/warning" => Ok(TranscriptRole::AppWarning),
            "app/error" => Ok(TranscriptRole::AppError),
            "app/log" => Ok(TranscriptRole::AppLog),
            "tool/call" => Ok(TranscriptRole::ToolCall),
            "tool/result" => Ok(TranscriptRole::ToolResult),
            _ => Err(format!("invalid transcript role: {value}")),
        }
    }
}

impl TryFrom<String> for TranscriptRole {
    type Error = String;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::try_from(value.as_str())
    }
}

impl From<TranscriptRole> for String {
    fn from(value: TranscriptRole) -> Self {
        value.as_str().to_string()
    }
}

/// Severity for app-authored messages rendered in the transcript but never
/// transmitted to the remote API.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AppMessageKind {
    /// Informational message (e.g., configuration changes, feature notifications).
    Info,

    /// Warning message indicating potential issues or deprecated features.
    Warning,

    /// Error message for failures or invalid operations.
    Error,

    /// Logging output from API requests or internal operations.
    Log,
}

impl AppMessageKind {
    pub fn as_role(self) -> TranscriptRole {
        match self {
            AppMessageKind::Info => TranscriptRole::AppInfo,
            AppMessageKind::Warning => TranscriptRole::AppWarning,
            AppMessageKind::Error => TranscriptRole::AppError,
            AppMessageKind::Log => TranscriptRole::AppLog,
        }
    }
}

impl Message {
    pub fn new(role: TranscriptRole, content: impl Into<String>) -> Self {
        Self {
            role,
            content: content.into(),
            images: Vec::new(),
            files: Vec::new(),
            media: Vec::new(),
            tool: None,
            checkpoint: None,
        }
    }

    pub fn with_tool(mut self, entry: ToolEntry) -> Self {
        self.tool = Some(Box::new(entry));
        self
    }

    pub fn with_images(mut self, images: Vec<ImageAttachment>) -> Self {
        self.images = images;
        self
    }

    pub fn with_attachments(mut self, attachments: Vec<UserAttachment>) -> Self {
        self.set_attachments(attachments);
        self
    }

    /// Replaces everything that the user attached.
    pub fn set_attachments(&mut self, attachments: Vec<UserAttachment>) {
        self.images.clear();
        self.files.clear();
        self.media.clear();
        for attachment in attachments {
            match attachment {
                UserAttachment::Image(image) => self.images.push(image),
                UserAttachment::Text(file) => self.files.push(file),
                UserAttachment::Media(file) => self.media.push(file),
            }
        }
    }

    /// The files that a user message refers to by placeholder.
    pub fn attachments(&self) -> impl Iterator<Item = UserAttachment> + '_ {
        let images = self.images.iter().filter(|image| image.label.is_some());
        let images = images.cloned().map(UserAttachment::Image);
        images
            .chain(self.files.iter().cloned().map(UserAttachment::Text))
            .chain(self.media.iter().cloned().map(UserAttachment::Media))
    }

    /// The text for a model, including attached text files.
    pub fn text_with_files(&self) -> String {
        append_files(&self.content, &self.files)
    }

    pub fn has_images(&self) -> bool {
        !self.images.is_empty()
    }

    pub fn is_empty_for_history(&self) -> bool {
        self.content.trim().is_empty() && self.images.is_empty()
    }

    pub fn is_user(&self) -> bool {
        self.role.is_user()
    }

    pub fn is_assistant(&self) -> bool {
        self.role.is_assistant()
    }

    pub fn app(kind: AppMessageKind, content: impl Into<String>) -> Self {
        Self::new(kind.as_role(), content)
    }

    pub fn tool_call(content: impl Into<String>) -> Self {
        Self::new(TranscriptRole::ToolCall, content)
    }

    pub fn tool_result(content: impl Into<String>) -> Self {
        Self::new(TranscriptRole::ToolResult, content)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tool_roles_are_not_app_roles() {
        assert!(!TranscriptRole::ToolCall.is_app());
        assert!(!TranscriptRole::ToolResult.is_app());
    }

    #[test]
    fn tool_messages_set_roles() {
        let call = Message::tool_call("call");
        let result = Message::tool_result("result");
        assert_eq!(call.role, TranscriptRole::ToolCall);
        assert_eq!(result.role, TranscriptRole::ToolResult);
    }

    #[test]
    fn invalid_role_strings_are_rejected() {
        assert!(TranscriptRole::try_from("app/unknown").is_err());
    }

    #[test]
    fn image_only_assistant_message_is_not_empty_for_history() {
        let image = crate::utils::test_utils::test_png_attachment(4, 4);
        let message = Message::new(TranscriptRole::Assistant, "").with_images(vec![image]);
        assert!(message.has_images());
        assert!(!message.is_empty_for_history());
        assert!(Message::new(TranscriptRole::Assistant, " ").is_empty_for_history());
    }
}

//! Session persistence — save and restore conversation state.
//!
//! Sessions are stored as directories under the XDG data directory
//! (`~/.local/share/chabeau/sessions/<id>/` on Linux). `session.json` has the
//! conversation, including every tool call and its result, and the session
//! context (provider, model, character, persona, preset). Images, other binary
//! data and long tool results are files in `attachments/`, named after their
//! content.
//!
//! No authentication material (API keys) is stored in session files.

use crate::api::neutral::Effort;
use crate::api::ModelKind;
use crate::character::card::CharacterCard;
use crate::core::attachments::{stored_name, FileAttachment, SavedAttachments};
use crate::core::config::data::{Config, Persona, Preset};
use crate::core::image::{content_hash, decode_image_bytes, inspect_image_bytes, ImageAttachment};
use crate::core::message::{Message, TranscriptRole};
use crate::core::providers::ProviderProtocol;
use crate::core::tool_history::{
    RecallRecord, ToolCallRecord, ToolEntry, ToolFailureKind, ToolResultRecord, ToolResultStatus,
};
use crate::core::user_attachments::{MediaFile, TextFile};
use crate::utils::text::truncate_chars;
use base64::Engine as _;
use chrono::Utc;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// Raised whenever older versions of Chabeau could not read the result.
const FORMAT_VERSION: u32 = 2;
const ATTACHMENTS_DIR: &str = "attachments";
/// Longer tool results are stored as files, to keep `session.json` quick to read.
const MAX_INLINE_RESULT_BYTES: usize = 64 * 1024;
const MAX_EXCERPT_MESSAGES: usize = 6;
const MAX_EXCERPT_CHARS: usize = 1000;

/// Errors that can occur during session save/load operations.
#[derive(Debug)]
pub enum SessionError {
    /// The supplied session ID is not a safe filename component.
    InvalidId { id: String },
    /// Failed to read the session directory.
    ReadDir {
        path: PathBuf,
        source: std::io::Error,
    },
    /// Failed to read a session file.
    ReadFile {
        path: PathBuf,
        source: std::io::Error,
    },
    /// Failed to parse a session file.
    Parse {
        path: PathBuf,
        source: serde_json::Error,
    },
    /// The session was saved in a format that this version does not read.
    UnsupportedFormat { path: PathBuf, version: u32 },
    /// Failed to write a session file.
    Write {
        path: PathBuf,
        source: std::io::Error,
    },
    /// The session directory could not be created.
    CreateDir {
        path: PathBuf,
        source: std::io::Error,
    },
    /// The session file could not be deleted.
    Delete {
        path: PathBuf,
        source: std::io::Error,
    },
}

impl std::fmt::Display for SessionError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SessionError::InvalidId { id } => write!(
                f,
                "Invalid session ID '{id}': use only ASCII letters, numbers, hyphens, and underscores"
            ),
            SessionError::ReadDir { path, source } => {
                write!(
                    f,
                    "Failed to read session dir {}: {}",
                    path.display(),
                    source
                )
            }
            SessionError::ReadFile { path, source } => {
                write!(
                    f,
                    "Failed to read session file {}: {}",
                    path.display(),
                    source
                )
            }
            SessionError::Parse { path, source } => {
                write!(
                    f,
                    "Failed to parse session file {}: {}",
                    path.display(),
                    source
                )
            }
            SessionError::UnsupportedFormat { path, version } => write!(
                f,
                "This session was saved by {} version of Chabeau and can't be loaded: {}",
                if *version < FORMAT_VERSION { "an older" } else { "a newer" },
                path.display()
            ),
            SessionError::Write { path, source } => {
                write!(
                    f,
                    "Failed to write session file {}: {}",
                    path.display(),
                    source
                )
            }
            SessionError::CreateDir { path, source } => {
                write!(
                    f,
                    "Failed to create session dir {}: {}",
                    path.display(),
                    source
                )
            }
            SessionError::Delete { path, source } => {
                write!(
                    f,
                    "Failed to delete session file {}: {}",
                    path.display(),
                    source
                )
            }
        }
    }
}

impl std::error::Error for SessionError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            SessionError::InvalidId { .. } | SessionError::UnsupportedFormat { .. } => None,
            SessionError::ReadDir { source, .. }
            | SessionError::ReadFile { source, .. }
            | SessionError::Write { source, .. }
            | SessionError::CreateDir { source, .. }
            | SessionError::Delete { source, .. } => Some(source),
            SessionError::Parse { source, .. } => Some(source),
        }
    }
}

/// A summary of a saved session, returned by [`list_sessions`].
#[derive(Debug, Clone, Default)]
pub struct SessionSummary {
    pub id: String,
    pub name: String,
    pub provider: String,
    pub model: String,
    pub character: Option<String>,
    pub persona: Option<String>,
    pub preset: Option<String>,
    pub message_count: usize,
    pub modified_at: chrono::DateTime<Utc>,
    pub excerpt: SessionExcerpt,
}

/// Enough of a conversation to recognize it by. Only what the user and the model
/// wrote is included, with long messages cut short.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SessionExcerpt {
    /// The first user message, unless it is already in `latest`.
    pub opening: Option<ExcerptMessage>,
    /// The last few messages, oldest first.
    pub latest: Vec<ExcerptMessage>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExcerptMessage {
    pub role: TranscriptRole,
    /// Free of blank lines and control characters other than line breaks.
    pub text: String,
}

impl ExcerptMessage {
    fn from_stored(message: &SummaryMessage) -> Option<Self> {
        if !message.role.is_user() && !message.role.is_assistant() {
            return None;
        }
        let text = message
            .content
            .lines()
            .map(|line| {
                line.replace('\t', "    ")
                    .replace(|c: char| c.is_control(), "")
            })
            .filter(|line| !line.trim().is_empty())
            .collect::<Vec<_>>()
            .join("\n");
        let text = if !text.is_empty() {
            truncate_chars(&text, MAX_EXCERPT_CHARS)
        } else if !message.images.is_empty() {
            "[Image]".to_string()
        } else {
            return None;
        };
        Some(Self {
            role: message.role,
            text,
        })
    }
}

impl SessionExcerpt {
    fn from_stored(messages: &[SummaryMessage]) -> Self {
        let mut latest: Vec<(usize, ExcerptMessage)> = messages
            .iter()
            .enumerate()
            .rev()
            .filter_map(|(index, message)| Some((index, ExcerptMessage::from_stored(message)?)))
            .take(MAX_EXCERPT_MESSAGES)
            .collect();
        latest.reverse();
        let first_shown = latest.first().map_or(0, |(index, _)| *index);
        let opening = messages[..first_shown]
            .iter()
            .filter(|message| message.role.is_user())
            .find_map(ExcerptMessage::from_stored);
        Self {
            opening,
            latest: latest.into_iter().map(|(_, message)| message).collect(),
        }
    }
}

/// The saved sessions, as returned by [`list_sessions`].
#[derive(Debug, Default)]
pub struct SessionList {
    pub sessions: Vec<SessionSummary>,
    /// How many could not be listed because of their format.
    pub unsupported: usize,
}

/// Borrowed conversation state to persist with [`save_session`].
#[derive(Default)]
pub struct SessionSaveData<'a> {
    pub session_id: &'a str,
    pub name: &'a str,
    pub provider: &'a str,
    pub model: &'a str,
    pub model_kind: ModelKind,
    pub base_url: &'a str,
    pub provider_protocol: Option<&'a ProviderProtocol>,
    pub character: Option<CharacterCard>,
    pub persona: Option<Persona>,
    pub preset: Option<Preset>,
    pub effort: Option<Effort>,
    pub messages: &'a [Message],
    pub refine_instructions: &'a str,
    pub refine_prefix: &'a str,
    pub markdown_enabled: bool,
    pub syntax_enabled: bool,
}

/// Full session snapshot — enough to reconstruct an App's conversation state.
/// Stores full character/persona/preset data so sessions survive config changes.
#[derive(Debug, Clone)]
pub struct SessionSnapshot {
    pub id: String,
    pub name: String,
    pub provider: String,
    pub model: String,
    pub model_kind: ModelKind,
    pub base_url: String,
    pub provider_protocol: Option<ProviderProtocol>,
    pub character: Option<CharacterCard>,
    pub persona: Option<Persona>,
    pub preset: Option<Preset>,
    pub effort: Option<Effort>,
    pub messages: Vec<Message>,
    pub refine_instructions: String,
    pub refine_prefix: String,
    pub markdown_enabled: bool,
    pub syntax_enabled: bool,
    pub created_at: chrono::DateTime<Utc>,
    pub modified_at: chrono::DateTime<Utc>,
    pub saved_attachments: SavedAttachments,
}

/// On-disk representation of a session.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct StoredSession {
    format_version: u32,
    pub id: String,
    pub name: String,
    pub provider: String,
    pub model: String,
    #[serde(default)]
    pub model_kind: ModelKind,
    pub base_url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_protocol: Option<ProviderProtocol>,
    pub character: Option<CharacterCard>,
    pub persona: Option<Persona>,
    pub preset: Option<Preset>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    pub messages: Vec<StoredMessage>,
    pub refine_instructions: String,
    pub refine_prefix: String,
    pub markdown_enabled: bool,
    pub syntax_enabled: bool,
    pub created_at: chrono::DateTime<Utc>,
    pub modified_at: chrono::DateTime<Utc>,
}

/// The part of a stored session that the session list shows.
#[derive(Deserialize)]
struct StoredSummary {
    // Require the same ID field as StoredSession, but use the directory name.
    #[serde(rename = "id")]
    _id: String,
    name: String,
    provider: String,
    model: String,
    character: Option<CharacterCard>,
    persona: Option<Persona>,
    preset: Option<Preset>,
    messages: Vec<SummaryMessage>,
    modified_at: chrono::DateTime<Utc>,
}

#[derive(Deserialize)]
struct SummaryMessage {
    role: TranscriptRole,
    content: String,
    #[serde(default)]
    images: Vec<serde::de::IgnoredAny>,
}

impl StoredSummary {
    fn into_summary(self, id: String) -> SessionSummary {
        SessionSummary {
            id,
            name: self.name,
            provider: self.provider,
            model: self.model,
            character: self.character.map(|c| c.data.name),
            persona: self.persona.map(|p| p.display_name),
            preset: self.preset.map(|p| p.id),
            message_count: self.messages.len(),
            excerpt: SessionExcerpt::from_stored(&self.messages),
            modified_at: self.modified_at,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct StoredMessage {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    checkpoint: Option<Box<super::compaction::Checkpoint>>,
    role: TranscriptRole,
    content: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    images: Vec<StoredImage>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    files: Vec<StoredTextFile>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    media: Vec<StoredMedia>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    tool: Option<StoredTool>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct StoredImage {
    /// Name in the attachments directory.
    file: String,
    mime_type: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    alt: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    label: Option<String>,
}

/// A PDF, recording or video.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct StoredMedia {
    /// Name in the attachments directory.
    file: String,
    name: String,
    label: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct StoredTextFile {
    /// Name in the attachments directory.
    file: String,
    label: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum StoredTool {
    Call(ToolCallRecord),
    Result(StoredToolResult),
    Recall(RecallRecord),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct StoredToolResult {
    tool_name: String,
    server_name: Option<String>,
    server_id: Option<String>,
    status: ToolResultStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    failure_kind: Option<ToolFailureKind>,
    tool_call_id: Option<String>,
    content: StoredText,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    files: Vec<StoredFile>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum StoredText {
    Inline(String),
    /// Name in the attachments directory.
    File(String),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct StoredFile {
    file: String,
    hash: String,
    mime_type: String,
    size: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    source: Option<String>,
}

impl StoredSession {
    fn into_snapshot(self, id: &str, bundle_dir: &Path) -> SessionSnapshot {
        let mut attachments = AttachmentReader::new(bundle_dir);
        let messages = self
            .messages
            .into_iter()
            .map(|message| message.into_message(&mut attachments))
            .collect();
        SessionSnapshot {
            id: id.to_owned(),
            name: self.name,
            provider: self.provider,
            model: self.model,
            model_kind: self.model_kind,
            base_url: self.base_url,
            provider_protocol: self.provider_protocol,
            character: self.character,
            persona: self.persona,
            preset: self.preset,
            effort: self.effort.as_deref().and_then(Effort::parse),
            messages,
            refine_instructions: self.refine_instructions,
            refine_prefix: self.refine_prefix,
            markdown_enabled: self.markdown_enabled,
            syntax_enabled: self.syntax_enabled,
            created_at: self.created_at,
            modified_at: self.modified_at,
            saved_attachments: attachments.found,
        }
    }
}

impl StoredMessage {
    fn from_message(
        message: &Message,
        attachments: &mut AttachmentWriter,
    ) -> Result<Self, SessionError> {
        let mut images = Vec::with_capacity(message.images.len());
        for image in &message.images {
            let Ok(bytes) = decode_image_bytes(image) else {
                continue;
            };
            let name = stored_name(content_hash(&bytes), &image.mime_type);
            attachments.write(&name, &bytes)?;
            images.push(StoredImage {
                file: name,
                mime_type: image.mime_type.clone(),
                alt: image.alt.clone(),
                label: image.label.clone(),
            });
        }
        let mut files = Vec::with_capacity(message.files.len());
        for file in &message.files {
            let bytes = file.text.as_bytes();
            let name = format!("{:016x}.txt", content_hash(bytes));
            attachments.write(&name, bytes)?;
            files.push(StoredTextFile {
                file: name,
                label: file.label.clone(),
            });
        }
        let mut media = Vec::with_capacity(message.media.len());
        for file in &message.media {
            let bytes = base64::prelude::BASE64_STANDARD
                .decode(file.data.as_bytes())
                .unwrap_or_default();
            let stored = stored_name(content_hash(&bytes), file.mime_type);
            attachments.write(&stored, &bytes)?;
            media.push(StoredMedia {
                file: stored,
                name: file.name.clone(),
                label: file.label.clone(),
            });
        }
        let tool = match message.tool.as_deref() {
            Some(ToolEntry::Call(call)) => Some(StoredTool::Call(call.clone())),
            Some(ToolEntry::Result(result)) => Some(StoredTool::Result(
                StoredToolResult::from_record(result, attachments)?,
            )),
            Some(ToolEntry::Recall(recall)) => Some(StoredTool::Recall(recall.clone())),
            None => None,
        };
        Ok(Self {
            checkpoint: message.checkpoint.clone(),
            role: message.role,
            content: message.content.clone(),
            images,
            files,
            media,
            tool,
        })
    }

    fn into_message(self, attachments: &mut AttachmentReader) -> Message {
        let images = self
            .images
            .into_iter()
            .map(|image| image.into_attachment(attachments))
            .collect();
        let missing = "[file missing from the saved session]";
        let mut files: Vec<TextFile> = self
            .files
            .into_iter()
            .map(|file| TextFile {
                text: attachments
                    .read(&file.file)
                    .and_then(|bytes| String::from_utf8(bytes).ok())
                    .map_or_else(|| missing.into(), Into::into),
                label: file.label,
            })
            .collect();
        let mut media = Vec::new();
        for stored in self.media {
            let bytes = attachments.read(&stored.file).unwrap_or_default();
            match MediaFile::from_bytes(&bytes, stored.name) {
                Some(file) => media.push(MediaFile {
                    label: stored.label,
                    ..file
                }),
                None => files.push(TextFile {
                    label: stored.label,
                    text: missing.into(),
                }),
            }
        }
        let mut message = Message::new(self.role, self.content).with_images(images);
        if message.is_user() {
            message.checkpoint = self.checkpoint;
        }
        message.files = files;
        message.media = media;
        match self.tool {
            Some(StoredTool::Call(call)) => message.with_tool(ToolEntry::Call(call)),
            Some(StoredTool::Result(result)) => {
                message.with_tool(ToolEntry::Result(result.into_record(attachments)))
            }
            Some(StoredTool::Recall(recall)) => message.with_tool(ToolEntry::Recall(recall)),
            None => message,
        }
    }
}

impl StoredImage {
    /// An image whose file is missing keeps its place in the transcript.
    fn into_attachment(self, attachments: &mut AttachmentReader) -> ImageAttachment {
        let bytes = attachments.read(&self.file).unwrap_or_default();
        let info = inspect_image_bytes(&bytes, &self.mime_type).ok();
        let data = base64::prelude::BASE64_STANDARD.encode(bytes);
        let label = self.label;
        let image = match info {
            Some(info) => {
                ImageAttachment::from_encoded_with_info(self.mime_type, data, self.alt, info)
            }
            None => {
                ImageAttachment::new(self.mime_type, data).with_alt(self.alt.unwrap_or_default())
            }
        };
        match label {
            Some(label) => image.with_label(label),
            None => image,
        }
    }
}

impl StoredToolResult {
    fn from_record(
        record: &ToolResultRecord,
        attachments: &mut AttachmentWriter,
    ) -> Result<Self, SessionError> {
        let content = if record.content.len() > MAX_INLINE_RESULT_BYTES {
            let bytes = record.content.as_bytes();
            let name = format!("{:016x}.txt", content_hash(bytes));
            attachments.write(&name, bytes)?;
            StoredText::File(name)
        } else {
            StoredText::Inline(record.content.clone())
        };
        let mut files = Vec::with_capacity(record.files.len());
        for file in &record.files {
            let name = stored_name(file.hash, &file.mime_type);
            if let Some(bytes) = &file.bytes {
                attachments.write(&name, bytes)?;
            }
            files.push(StoredFile {
                file: name,
                hash: format!("{:016x}", file.hash),
                mime_type: file.mime_type.clone(),
                size: file.size,
                source: file.source.clone(),
            });
        }
        Ok(Self {
            tool_name: record.tool_name.clone(),
            server_name: record.server_name.clone(),
            server_id: record.server_id.clone(),
            status: record.status,
            failure_kind: record.failure_kind,
            tool_call_id: record.tool_call_id.clone(),
            content,
            files,
        })
    }

    fn into_record(self, attachments: &mut AttachmentReader) -> ToolResultRecord {
        let content = match self.content {
            StoredText::Inline(text) => text,
            StoredText::File(name) => attachments
                .read(&name)
                .and_then(|bytes| String::from_utf8(bytes).ok())
                .unwrap_or_else(|| "[result missing from the saved session]".to_string()),
        };
        ToolResultRecord {
            tool_name: self.tool_name,
            server_name: self.server_name,
            server_id: self.server_id,
            status: self.status,
            failure_kind: self.failure_kind,
            content,
            tool_call_id: self.tool_call_id,
            files: self
                .files
                .into_iter()
                .map(|file| FileAttachment {
                    hash: u64::from_str_radix(&file.hash, 16).unwrap_or_default(),
                    bytes: attachments.read(&file.file).map(Arc::from),
                    mime_type: file.mime_type,
                    source: file.source,
                    size: file.size,
                })
                .collect(),
        }
    }
}

/// Reads the attachments that a session refers to and notes which exist.
struct AttachmentReader {
    found: SavedAttachments,
}

impl AttachmentReader {
    fn new(bundle_dir: &Path) -> Self {
        Self {
            found: SavedAttachments {
                dir: bundle_dir.join(ATTACHMENTS_DIR),
                names: HashSet::new(),
            },
        }
    }

    fn read(&mut self, name: &str) -> Option<Vec<u8>> {
        // The name must not lead out of the attachments directory.
        if Path::new(name).file_name() != Some(name.as_ref()) {
            return None;
        }
        let bytes = fs::read(self.found.dir.join(name)).ok()?;
        self.found.names.insert(name.to_string());
        Some(bytes)
    }
}

/// Writes each attachment once and notes which ones the session refers to.
struct AttachmentWriter {
    written: SavedAttachments,
}

impl AttachmentWriter {
    fn new(bundle_dir: &Path) -> Self {
        Self {
            written: SavedAttachments {
                dir: bundle_dir.join(ATTACHMENTS_DIR),
                names: HashSet::new(),
            },
        }
    }

    fn write(&mut self, name: &str, bytes: &[u8]) -> Result<(), SessionError> {
        if self.written.names.contains(name) {
            return Ok(());
        }
        let dir = &self.written.dir;
        fs::create_dir_all(dir).map_err(|source| SessionError::CreateDir {
            path: dir.clone(),
            source,
        })?;
        write_atomically(&dir.join(name), bytes)?;
        self.written.names.insert(name.to_string());
        Ok(())
    }

    /// Deletes the files that only an earlier version of the session used.
    fn remove_unused(&self) {
        let Ok(entries) = fs::read_dir(&self.written.dir) else {
            return;
        };
        for entry in entries.flatten() {
            let used = entry
                .file_name()
                .to_str()
                .is_some_and(|name| self.written.names.contains(name));
            if !used {
                let _ = fs::remove_file(entry.path());
            }
        }
        if self.written.names.is_empty() {
            let _ = fs::remove_dir(&self.written.dir);
        }
    }
}

// ---------------------------------------------------------------------------
// Directory helpers
// ---------------------------------------------------------------------------

/// Returns the directory where session files are stored: `sessions/` in the
/// data directory, created if needed.
fn session_dir() -> Result<PathBuf, SessionError> {
    let dir = Config::get_data_dir()
        .ok_or_else(|| SessionError::CreateDir {
            path: PathBuf::new(),
            source: std::io::Error::other("no user home directory"),
        })?
        .join("sessions");
    fs::create_dir_all(&dir).map_err(|source| SessionError::CreateDir {
        path: dir.clone(),
        source,
    })?;
    Ok(dir)
}

/// Returns the directory for a session bundle given its ID.
fn session_bundle_dir(id: &str) -> Result<PathBuf, SessionError> {
    validate_session_id(id)?;
    Ok(session_dir()?.join(id))
}

/// Returns the creation time of an already saved session, if one is readable.
fn stored_created_at(id: &str) -> Option<chrono::DateTime<Utc>> {
    #[derive(Deserialize)]
    struct Timestamps {
        created_at: chrono::DateTime<Utc>,
    }

    let contents = fs::read_to_string(session_bundle_dir(id).ok()?.join("session.json")).ok()?;
    serde_json::from_str::<Timestamps>(&contents)
        .ok()
        .map(|timestamps| timestamps.created_at)
}

/// Validates that a session ID is exactly one portable, normal filename component.
fn validate_session_id(id: &str) -> Result<(), SessionError> {
    let has_valid_chars = !id.is_empty()
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'));
    let is_single_normal_component = {
        let mut components = Path::new(id).components();
        matches!(components.next(), Some(std::path::Component::Normal(component)) if component == id)
            && components.next().is_none()
    };

    if has_valid_chars && is_single_normal_component {
        Ok(())
    } else {
        Err(SessionError::InvalidId { id: id.to_string() })
    }
}

/// Writes a file that only the user can read, replacing any earlier version in
/// one step.
fn write_atomically(path: &Path, contents: &[u8]) -> Result<(), SessionError> {
    let write = || {
        let mut temp = tempfile::NamedTempFile::new_in(path.parent().unwrap_or(Path::new(".")))?;
        temp.write_all(contents)?;
        temp.as_file().sync_all()?;
        temp.persist(path)?;
        Ok(())
    };
    write().map_err(|source| SessionError::Write {
        path: path.to_path_buf(),
        source,
    })
}

/// Parses `session.json`, checking its format version first.
fn parse_session<T: serde::de::DeserializeOwned>(
    path: &Path,
    contents: &str,
) -> Result<T, SessionError> {
    #[derive(Deserialize)]
    struct Format {
        #[serde(default = "first_version")]
        format_version: u32,
    }
    fn first_version() -> u32 {
        1
    }

    let parse_error = |source| SessionError::Parse {
        path: path.to_path_buf(),
        source,
    };
    let format: Format = serde_json::from_str(contents).map_err(parse_error)?;
    if format.format_version != FORMAT_VERSION {
        return Err(SessionError::UnsupportedFormat {
            path: path.to_path_buf(),
            version: format.format_version,
        });
    }
    serde_json::from_str(contents).map_err(parse_error)
}

// ---------------------------------------------------------------------------
// Public API
// ---------------------------------------------------------------------------

/// Creates or updates a saved session. API keys are not included.
///
/// Returns the attachments that are now on disk.
pub fn save_session(data: SessionSaveData<'_>) -> Result<SavedAttachments, SessionError> {
    let session_id = data.session_id;
    let now = Utc::now();
    let bundle_dir = session_bundle_dir(session_id)?;
    fs::create_dir_all(&bundle_dir).map_err(|source| SessionError::CreateDir {
        path: bundle_dir.clone(),
        source,
    })?;
    let mut attachments = AttachmentWriter::new(&bundle_dir);
    let messages = data
        .messages
        .iter()
        .map(|message| StoredMessage::from_message(message, &mut attachments))
        .collect::<Result<Vec<_>, _>>()?;
    let stored = StoredSession {
        format_version: FORMAT_VERSION,
        id: session_id.to_string(),
        name: data.name.to_string(),
        provider: data.provider.to_string(),
        model: data.model.to_string(),
        model_kind: data.model_kind,
        base_url: data.base_url.to_string(),
        provider_protocol: data.provider_protocol.cloned(),
        character: data.character,
        persona: data.persona,
        preset: data.preset,
        effort: data.effort.map(|effort| effort.as_str().to_string()),
        messages,
        refine_instructions: data.refine_instructions.to_string(),
        refine_prefix: data.refine_prefix.to_string(),
        markdown_enabled: data.markdown_enabled,
        syntax_enabled: data.syntax_enabled,
        created_at: stored_created_at(session_id).unwrap_or(now),
        modified_at: now,
    };

    let path = bundle_dir.join("session.json");
    let contents = serde_json::to_string_pretty(&stored).map_err(|source| SessionError::Parse {
        path: path.clone(),
        source,
    })?;
    write_atomically(&path, contents.as_bytes())?;
    attachments.remove_unused();
    Ok(attachments.written)
}

/// Load a session snapshot from disk by ID.
pub fn load_session(id: &str) -> Result<SessionSnapshot, SessionError> {
    let bundle_dir = session_bundle_dir(id)?;
    let mut path = bundle_dir.join("session.json");
    if !path.exists() {
        // The first format was a single file. Reading it says that it is too old.
        let flat = bundle_dir.with_extension("json");
        if flat.exists() {
            path = flat;
        }
    }
    let contents = fs::read_to_string(&path).map_err(|source| SessionError::ReadFile {
        path: path.clone(),
        source,
    })?;
    let stored: StoredSession = parse_session(&path, &contents)?;
    Ok(stored.into_snapshot(id, &bundle_dir))
}

/// List all saved sessions, sorted by modified_at descending (newest first).
pub fn list_sessions() -> Result<SessionList, SessionError> {
    let dir = session_dir()?;
    let read_error = |source| SessionError::ReadDir {
        path: dir.clone(),
        source,
    };
    let mut list = SessionList::default();
    for entry in dir.read_dir().map_err(read_error)? {
        let entry = entry.map_err(read_error)?;
        let Ok(id) = entry.file_name().into_string() else {
            continue;
        };
        if id.starts_with('.') {
            continue;
        }
        let mut path = entry.path();
        // Flat JSON files are only read to count unsupported sessions.
        let flat = id.ends_with(".json");
        if !flat {
            if validate_session_id(&id).is_err() {
                continue;
            }
            path.push("session.json");
        }
        let Ok(contents) = fs::read_to_string(&path) else {
            continue;
        };
        match parse_session::<StoredSummary>(&path, &contents) {
            Ok(stored) if !flat => list.sessions.push(stored.into_summary(id)),
            Err(SessionError::UnsupportedFormat { .. }) => list.unsupported += 1,
            _ => {}
        }
    }
    list.sessions
        .sort_by_key(|session| std::cmp::Reverse(session.modified_at));
    Ok(list)
}

/// Delete a saved session by ID.
pub fn delete_session(id: &str) -> Result<(), SessionError> {
    let path = session_bundle_dir(id)?;
    fs::remove_dir_all(&path).map_err(|source| SessionError::Delete { path, source })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::message::{Message, TranscriptRole};
    use crate::core::user_attachments::UserAttachment;
    use crate::utils::test_utils::TestEnvVarGuard;

    fn with_data_dir<F, R>(dir: &Path, f: F) -> R
    where
        F: FnOnce() -> R,
    {
        let mut env_guard = TestEnvVarGuard::new();
        env_guard.set_var("CHABEAU_DATA_DIR", dir);
        f()
    }

    fn make_test_messages() -> Vec<Message> {
        vec![
            Message::new(TranscriptRole::User, "Hello, world!"),
            Message::new(TranscriptRole::Assistant, "Hi there!"),
            Message::new(TranscriptRole::User, "How are you?"),
        ]
    }

    fn save_test_session(session_id: &str, name: &str) {
        let character = Some(CharacterCard {
            spec: "chara_card_v2".to_string(),
            spec_version: "2.0".to_string(),
            data: crate::character::card::CharacterData {
                name: "test-char".to_string(),
                description: "Test character".to_string(),
                personality: "Friendly".to_string(),
                scenario: "Testing".to_string(),
                first_mes: "Hello!".to_string(),
                mes_example: String::new(),
                creator_notes: None,
                system_prompt: None,
                post_history_instructions: None,
                alternate_greetings: None,
                tags: None,
                creator: None,
                character_version: None,
            },
        });
        let persona = Some(Persona {
            id: "test-persona".to_string(),
            display_name: "Test Persona".to_string(),
            bio: None,
        });
        let preset = Some(Preset {
            id: "test-preset".to_string(),
            pre: String::new(),
            post: String::new(),
        });

        save_session(SessionSaveData {
            session_id,
            name,
            provider: "test-provider",
            model: "test-model",
            model_kind: crate::api::ModelKind::Chat,
            base_url: "https://example.com/v1",
            character,
            persona,
            preset,
            effort: Some(Effort::High),
            messages: &make_test_messages(),
            refine_instructions: "refine instructions",
            refine_prefix: "refine prefix",
            markdown_enabled: true,
            syntax_enabled: true,
            ..Default::default()
        })
        .expect("save");
    }

    #[test]
    fn checkpoint_and_original_text_survive_reload() {
        let dir = tempfile::tempdir().unwrap();
        with_data_dir(dir.path(), || {
            let mut messages = make_test_messages();
            let time = Utc::now();
            messages[2].checkpoint = Some(Box::new(crate::core::compaction::Checkpoint {
                compacted_at: Some(time),
                through_turn: 1,
                summary: "First exchange".into(),
            }));
            save_session(SessionSaveData {
                session_id: "compacted",
                messages: &messages,
                ..Default::default()
            })
            .unwrap();
            let restored = load_session("compacted").unwrap();
            assert_eq!(restored.messages[0].content, "Hello, world!");
            let checkpoint = restored.messages[2].checkpoint.as_ref().unwrap();
            assert_eq!(checkpoint.compacted_at, Some(time));
            assert_eq!(checkpoint.through_turn, 1);
            assert_eq!(checkpoint.summary, "First exchange");
        });
    }

    #[test]
    fn session_save_load_roundtrip() {
        let dir = tempfile::tempdir().expect("tempdir");
        let snapshot = with_data_dir(dir.path(), || {
            save_test_session("test-001", "Roundtrip Test");
            load_session("test-001").expect("load")
        });

        assert_eq!(snapshot.id, "test-001");
        assert_eq!(snapshot.name, "Roundtrip Test");
        assert_eq!(snapshot.provider, "test-provider");
        assert_eq!(snapshot.model, "test-model");
        assert_eq!(snapshot.base_url, "https://example.com/v1");
        assert_eq!(
            snapshot.character.as_ref().map(|c| c.data.name.as_str()),
            Some("test-char")
        );
        assert_eq!(
            snapshot.persona.as_ref().map(|p| p.id.as_str()),
            Some("test-persona")
        );
        assert_eq!(
            snapshot.preset.as_ref().map(|p| p.id.as_str()),
            Some("test-preset")
        );
        assert_eq!(snapshot.effort, Some(Effort::High));
        assert_eq!(snapshot.messages.len(), 3);
        assert_eq!(snapshot.messages[0].role, TranscriptRole::User);
        assert_eq!(snapshot.messages[0].content, "Hello, world!");
        assert_eq!(snapshot.refine_instructions, "refine instructions");
        assert_eq!(snapshot.refine_prefix, "refine prefix");
        assert!(snapshot.markdown_enabled);
        assert!(snapshot.syntax_enabled);
    }

    #[test]
    fn user_attachments_survive_a_round_trip() {
        let image = crate::utils::test_utils::test_png_attachment(4, 4).with_label("[Image #1]");
        let file = TextFile {
            label: "[File #1: a.txt]".into(),
            text: "contents\n".into(),
        };
        let mut pdf = MediaFile::from_bytes(b"%PDF-1.7", "a.pdf".into()).expect("pdf");
        pdf.label = "[PDF #1: a.pdf]".into();
        let message = Message::new(TranscriptRole::User, "[Image #1] [File #1: a.txt]")
            .with_attachments(vec![
                UserAttachment::Image(image),
                UserAttachment::Text(file),
                UserAttachment::Media(pdf),
            ]);
        let dir = tempfile::tempdir().expect("tempdir");
        let loaded = with_data_dir(dir.path(), || {
            save_session(SessionSaveData {
                session_id: "attached",
                messages: std::slice::from_ref(&message),
                ..Default::default()
            })
            .expect("save");
            load_session("attached").expect("load").messages.remove(0)
        });
        let attachments: Vec<_> = message.attachments().collect();
        assert_eq!(attachments.len(), 3);
        assert_eq!(loaded.attachments().collect::<Vec<_>>(), attachments);
    }

    #[test]
    fn session_ids_accept_portable_filename_characters() {
        for id in ["a", "Session_01", "0123456789abcdef", "saved-session_2"] {
            assert!(validate_session_id(id).is_ok(), "expected valid ID: {id}");
        }
    }

    #[test]
    fn session_ids_reject_paths_and_non_portable_characters() {
        for id in [
            "",
            ".",
            "..",
            "../outside",
            "../../outside",
            "/tmp/outside",
            r"C:\outside",
            "nested/session",
            r"nested\session",
            "session.json",
            "session name",
        ] {
            assert!(
                matches!(validate_session_id(id), Err(SessionError::InvalidId { .. })),
                "expected invalid ID: {id:?}"
            );
        }
    }

    #[test]
    fn rejected_load_and_delete_leave_outside_file_untouched() {
        let root = tempfile::tempdir().expect("tempdir");
        let session_dir = root.path().join("sessions");
        fs::create_dir(&session_dir).expect("create session dir");
        let outside = root.path().join("outside.json");
        fs::write(&outside, "outside fixture").expect("write fixture");

        with_data_dir(root.path(), || {
            for id in ["../outside", "../../outside", "/tmp/outside", r"C:\outside"] {
                assert!(matches!(
                    load_session(id),
                    Err(SessionError::InvalidId { .. })
                ));
                assert!(matches!(
                    delete_session(id),
                    Err(SessionError::InvalidId { .. })
                ));
                assert_eq!(
                    fs::read_to_string(&outside).expect("read fixture"),
                    "outside fixture"
                );
            }
        });
    }

    #[test]
    fn rejected_save_does_not_construct_a_session_path() {
        let dir = tempfile::tempdir().expect("tempdir");
        let result = with_data_dir(dir.path(), || {
            save_session(SessionSaveData {
                session_id: "../outside",
                name: "Invalid",
                provider: "provider",
                model: "model",
                model_kind: crate::api::ModelKind::Chat,
                base_url: "https://example.com/v1",
                ..Default::default()
            })
        });

        assert!(matches!(result, Err(SessionError::InvalidId { .. })));
        assert!(!dir.path().join("outside.json").exists());
    }

    #[test]
    fn session_save_with_optional_none_fields() {
        let dir = tempfile::tempdir().expect("tempdir");
        let snapshot = with_data_dir(dir.path(), || {
            save_session(SessionSaveData {
                session_id: "test-none",
                name: "No Optionals",
                provider: "prov",
                model: "mod",
                model_kind: crate::api::ModelKind::Chat,
                base_url: "https://example.com/v1",
                ..Default::default()
            })
            .expect("save");
            load_session("test-none").expect("load")
        });
        assert!(snapshot.character.is_none());
        assert!(snapshot.persona.is_none());
        assert!(snapshot.preset.is_none());
        assert!(snapshot.messages.is_empty());
        assert!(!snapshot.markdown_enabled);
        assert!(!snapshot.syntax_enabled);
    }

    #[test]
    fn session_save_creates_json_file() {
        let dir = tempfile::tempdir().expect("tempdir");
        with_data_dir(dir.path(), || {
            save_test_session("test-file", "File Test");
        });

        let path = dir.path().join("sessions/test-file").join("session.json");
        assert!(path.exists(), "session file should exist");
        let contents = fs::read_to_string(&path).expect("read file");
        assert!(contents.contains("File Test"));
    }

    #[test]
    fn session_save_overwrites_existing() {
        let dir = tempfile::tempdir().expect("tempdir");
        let snapshot = with_data_dir(dir.path(), || {
            save_test_session("test-overwrite", "Version 1");
            save_test_session("test-overwrite", "Version 2");
            load_session("test-overwrite").expect("load")
        });
        assert_eq!(snapshot.name, "Version 2");
    }

    #[test]
    fn session_resave_preserves_creation_time() {
        let dir = tempfile::tempdir().expect("tempdir");
        with_data_dir(dir.path(), || {
            save_test_session("test-created", "Version 1");
            let first = load_session("test-created").expect("load first");
            std::thread::sleep(std::time::Duration::from_millis(5));
            save_test_session("test-created", "Version 2");
            let second = load_session("test-created").expect("load second");

            assert_eq!(second.created_at, first.created_at);
            assert!(second.modified_at > first.modified_at);
        });
    }

    #[test]
    fn session_list_returns_summaries_sorted() {
        let dir = tempfile::tempdir().expect("tempdir");

        let sessions = with_data_dir(dir.path(), || {
            save_test_session("sess-a", "Session A");
            std::thread::sleep(std::time::Duration::from_millis(10));
            save_test_session("sess-b", "Session B");
            std::thread::sleep(std::time::Duration::from_millis(10));
            save_test_session("sess-c", "Session C");
            list_sessions().expect("list").sessions
        });

        assert_eq!(sessions.len(), 3);
        assert_eq!(sessions[0].id, "sess-c");
        assert_eq!(sessions[1].id, "sess-b");
        assert_eq!(sessions[2].id, "sess-a");
        assert_eq!(sessions[0].message_count, 3);
        assert_eq!(sessions[0].provider, "test-provider");
        assert_eq!(sessions[0].model, "test-model");
    }

    #[test]
    fn session_excerpt_has_opening_and_latest_chat_messages() {
        let dir = tempfile::tempdir().expect("tempdir");
        let mut messages = vec![
            Message::new(TranscriptRole::AppInfo, "Welcome"),
            Message::new(TranscriptRole::User, "First question"),
        ];
        for turn in 0..5 {
            messages.push(Message::new(
                TranscriptRole::Assistant,
                format!("Answer {turn}"),
            ));
            messages.push(Message::new(
                TranscriptRole::User,
                format!("Follow-up {turn}"),
            ));
        }
        messages.push(Message::new(
            TranscriptRole::Assistant,
            format!("a\tb\u{1b}[31m\n\n{}", "x".repeat(2000)),
        ));
        messages.push(Message::new(TranscriptRole::Assistant, ""));
        messages.push(Message::new(TranscriptRole::AppLog, "Log entry"));

        let excerpts = with_data_dir(dir.path(), || {
            for (id, messages) in [("long", &messages[..]), ("short", &messages[..3])] {
                save_session(SessionSaveData {
                    session_id: id,
                    messages,
                    ..Default::default()
                })
                .expect("save");
            }
            let sessions = list_sessions().expect("list").sessions;
            ["long", "short"].map(|id| {
                let session = sessions.iter().find(|session| session.id == id);
                session.expect("session").excerpt.clone()
            })
        });
        let [long, short] = excerpts;

        assert_eq!(long.opening.expect("opening").text, "First question");
        assert_eq!(long.latest.len(), MAX_EXCERPT_MESSAGES);
        assert_eq!(long.latest[4].text, "Follow-up 4");
        let last = &long.latest[5].text;
        assert!(last.starts_with("a    b[31m\nxxx"), "{last}");
        assert!(last.ends_with('…'));
        assert_eq!(last.chars().count(), MAX_EXCERPT_CHARS + 1);

        // A message is not shown twice.
        assert_eq!(short.opening, None);
        assert_eq!(short.latest[0].text, "First question");
    }

    #[test]
    fn copied_session_can_be_saved_and_deleted_independently() {
        let dir = tempfile::tempdir().unwrap();
        with_data_dir(dir.path(), || {
            save_test_session("original", "Original");
            let original = session_bundle_dir("original").unwrap().join("session.json");
            let copy = session_bundle_dir("copy").unwrap();
            fs::create_dir(&copy).unwrap();
            fs::copy(&original, copy.join("session.json")).unwrap();

            let mut ids: Vec<_> = list_sessions()
                .unwrap()
                .sessions
                .into_iter()
                .map(|s| s.id)
                .collect();
            ids.sort();
            assert_eq!(ids, ["copy", "original"]);

            let loaded = load_session("copy").unwrap();
            assert_eq!(loaded.id, "copy");
            save_test_session(&loaded.id, "Edited copy");
            assert_eq!(load_session("original").unwrap().name, "Original");
            let stored: StoredSession =
                serde_json::from_slice(&fs::read(copy.join("session.json")).unwrap()).unwrap();
            assert_eq!(stored.id, "copy");

            let selected = list_sessions()
                .unwrap()
                .sessions
                .into_iter()
                .find(|s| s.name == "Edited copy")
                .unwrap();
            delete_session(&selected.id).unwrap();
            assert!(!copy.exists());
            assert!(original.exists());
        });
    }

    #[test]
    fn renamed_session_uses_its_validated_directory_name() {
        let dir = tempfile::tempdir().unwrap();
        with_data_dir(dir.path(), || {
            save_test_session("before", "Chat");
            let renamed = session_bundle_dir("after").unwrap();
            fs::rename(session_bundle_dir("before").unwrap(), &renamed).unwrap();
            assert_eq!(load_session("after").unwrap().id, "after");
            fs::rename(renamed, session_dir().unwrap().join("invalid name")).unwrap();
            assert!(list_sessions().unwrap().sessions.is_empty());
        });
    }

    #[test]
    fn session_list_skips_corrupt_files() {
        let dir = tempfile::tempdir().expect("tempdir");
        let sessions = with_data_dir(dir.path(), || {
            save_test_session("valid", "Valid Session");

            fs::write(dir.path().join("sessions/corrupt.json"), "not json{{{")
                .expect("write corrupt");
            fs::write(dir.path().join("sessions/readme.txt"), "hello").expect("write txt");

            list_sessions().expect("list").sessions
        });

        assert_eq!(sessions.len(), 1);
        assert_eq!(sessions[0].id, "valid");
    }

    #[test]
    fn session_delete_removes_file() {
        let dir = tempfile::tempdir().expect("tempdir");
        with_data_dir(dir.path(), || {
            save_test_session("test-delete", "To Delete");
            let sess_path = dir.path().join("sessions/test-delete");
            assert!(sess_path.is_dir());

            delete_session("test-delete").expect("delete");
            assert!(!sess_path.exists());
        });
    }

    #[test]
    fn session_delete_nonexistent_returns_error() {
        let dir = tempfile::tempdir().expect("tempdir");
        let result = with_data_dir(dir.path(), || delete_session("nonexistent"));
        assert!(result.is_err());
    }

    #[test]
    fn load_nonexistent_returns_error() {
        let dir = tempfile::tempdir().expect("tempdir");
        let result = with_data_dir(dir.path(), || load_session("does-not-exist"));
        assert!(result.is_err());
        match result {
            Err(SessionError::ReadFile { .. }) => {}
            other => panic!("expected ReadFile error, got: {:?}", other),
        }
    }

    #[test]
    fn load_corrupt_json_returns_error() {
        let dir = tempfile::tempdir().expect("tempdir");
        let result = with_data_dir(dir.path(), || {
            let sessions = session_dir().expect("session dir");
            fs::create_dir(sessions.join("bad")).expect("session dir");
            fs::write(sessions.join("bad/session.json"), "{{{invalid json}}}")
                .expect("write corrupt");
            load_session("bad")
        });

        assert!(result.is_err());
        match result {
            Err(SessionError::Parse { .. }) => {}
            other => panic!("expected Parse error, got: {:?}", other),
        }
    }

    #[test]
    fn chabeau_data_dir_env_override() {
        let custom_dir = tempfile::tempdir().expect("tempdir");
        let sessions = with_data_dir(custom_dir.path(), || {
            save_test_session("env-test", "Env Override");
            list_sessions().expect("list").sessions
        });
        assert_eq!(sessions.len(), 1);
        assert_eq!(sessions[0].id, "env-test");
        assert!(custom_dir
            .path()
            .join("sessions/env-test/session.json")
            .is_file());
    }

    #[test]
    fn session_save_load_preserves_image_model_kind() {
        let dir = tempfile::tempdir().expect("tempdir");
        let snapshot = with_data_dir(dir.path(), || {
            save_session(SessionSaveData {
                session_id: "image-session",
                name: "Image Session",
                provider: "venice",
                model: "venice-sd35",
                model_kind: ModelKind::Image,
                base_url: "https://api.venice.ai/api/v1",
                markdown_enabled: true,
                syntax_enabled: true,
                ..Default::default()
            })
            .expect("save");
            load_session("image-session").expect("load")
        });
        assert_eq!(snapshot.model_kind, ModelKind::Image);
        assert_eq!(snapshot.model, "venice-sd35");
    }
    #[test]
    fn session_save_stores_images_as_files_and_loads_them() {
        let dir = tempfile::tempdir().expect("tempdir");
        let image = crate::utils::test_utils::test_png_attachment(64, 32).with_alt("chart");
        let messages = vec![
            Message::new(TranscriptRole::User, "draw"),
            Message::new(TranscriptRole::Assistant, "").with_images(vec![image.clone()]),
        ];

        with_data_dir(dir.path(), || {
            save_session(SessionSaveData {
                session_id: "img-bundle",
                name: "Image Bundle",
                provider: "venice",
                model: "venice-sd35",
                model_kind: ModelKind::Image,
                base_url: "https://api.venice.ai/api/v1",
                messages: &messages,
                markdown_enabled: true,
                syntax_enabled: true,
                ..Default::default()
            })
            .expect("save");

            let bundle = dir.path().join("sessions/img-bundle");
            let json = fs::read_to_string(bundle.join("session.json")).expect("json");
            assert!(
                !json.contains(image.data.as_ref()),
                "session JSON must not embed base64"
            );
            assert!(json.contains("\"file\": \""));
            assert!(json.contains("\"alt\": \"chart\""));

            let files: Vec<PathBuf> = fs::read_dir(bundle.join("attachments"))
                .expect("images dir")
                .map(|entry| entry.expect("entry").path())
                .collect();
            assert_eq!(files.len(), 1);
            assert_eq!(
                files[0].extension().and_then(|ext| ext.to_str()),
                Some("png")
            );
            let expected_bytes = decode_image_bytes(&image).expect("decode");
            assert_eq!(fs::read(&files[0]).expect("read image"), expected_bytes);

            let snapshot = load_session("img-bundle").expect("load");
            assert_eq!(snapshot.messages.len(), 2);
            assert_eq!(snapshot.messages[0].content, "draw");
            assert_eq!(snapshot.messages[1].images.len(), 1);
            assert_eq!(snapshot.messages[1].images[0].mime_type, "image/png");
            assert_eq!(snapshot.messages[1].images[0].alt.as_deref(), Some("chart"));
            assert_eq!(snapshot.messages[1].images[0].data, image.data);
        });
    }

    #[test]
    fn session_save_deduplicates_images_and_cleans_orphans() {
        let dir = tempfile::tempdir().expect("tempdir");
        let image = crate::utils::test_utils::test_png_attachment(16, 16);
        let with_images = vec![
            Message::new(TranscriptRole::Assistant, "").with_images(vec![image.clone(), image])
        ];

        with_data_dir(dir.path(), || {
            save_session(SessionSaveData {
                session_id: "dedupe",
                name: "Dedupe",
                provider: "prov",
                model: "mod",
                model_kind: ModelKind::Chat,
                base_url: "https://example.com/v1",
                messages: &with_images,
                markdown_enabled: true,
                syntax_enabled: true,
                ..Default::default()
            })
            .expect("save");
            let images_dir = dir.path().join("sessions/dedupe").join("attachments");
            assert_eq!(fs::read_dir(&images_dir).expect("images").count(), 1);

            let without_images = vec![Message::new(TranscriptRole::User, "text only")];
            save_session(SessionSaveData {
                session_id: "dedupe",
                name: "Dedupe",
                provider: "prov",
                model: "mod",
                model_kind: ModelKind::Chat,
                base_url: "https://example.com/v1",
                messages: &without_images,
                markdown_enabled: true,
                syntax_enabled: true,
                ..Default::default()
            })
            .expect("resave");
            assert!(
                !images_dir.exists(),
                "orphan image directory should be removed"
            );
            let snapshot = load_session("dedupe").expect("load");
            assert_eq!(snapshot.messages.len(), 1);
            assert!(snapshot.messages[0].images.is_empty());
        });
    }

    #[test]
    fn missing_session_image_file_keeps_placeholder_metadata() {
        let dir = tempfile::tempdir().expect("tempdir");
        let image = crate::utils::test_utils::test_png_attachment(16, 16).with_alt("missing");
        let messages = vec![Message::new(TranscriptRole::Assistant, "").with_images(vec![image])];
        with_data_dir(dir.path(), || {
            save_session(SessionSaveData {
                session_id: "missing-image",
                name: "Missing Image",
                provider: "prov",
                model: "mod",
                model_kind: ModelKind::Chat,
                base_url: "https://example.com/v1",
                messages: &messages,
                markdown_enabled: true,
                syntax_enabled: true,
                ..Default::default()
            })
            .expect("save");
            let images_dir = dir
                .path()
                .join("sessions/missing-image")
                .join("attachments");
            for entry in fs::read_dir(&images_dir).expect("images") {
                fs::remove_file(entry.expect("entry").path()).expect("remove");
            }
            let snapshot = load_session("missing-image").expect("load");
            assert_eq!(snapshot.messages[0].images.len(), 1);
            assert!(snapshot.messages[0].images[0].data.is_empty());
            assert_eq!(
                snapshot.messages[0].images[0].alt.as_deref(),
                Some("missing")
            );
        });
    }

    #[test]
    fn tool_calls_survive_saving_with_their_full_results_and_files() {
        let dir = tempfile::tempdir().expect("tempdir");
        let long = "y".repeat(MAX_INLINE_RESULT_BYTES + 1);
        let pdf = FileAttachment::new(
            "application/pdf",
            Some("file:///report.pdf".to_string()),
            b"%PDF".to_vec(),
        );
        let call = ToolCallRecord {
            id: "call-1".to_string(),
            name: "lookup".to_string(),
            arguments: r#"{"q":1}"#.to_string(),
            provider: "prov".to_string(),
        };
        let result = ToolResultRecord {
            tool_name: "lookup".to_string(),
            server_name: None,
            server_id: Some("alpha".to_string()),
            status: ToolResultStatus::Error,
            failure_kind: Some(ToolFailureKind::ToolError),
            content: long.clone(),
            tool_call_id: Some("call-1".to_string()),
            files: vec![pdf.clone()],
        };
        let messages = [
            Message::tool_call("lookup").with_tool(ToolEntry::Call(call.clone())),
            Message::tool_result("lookup (tool error)").with_tool(ToolEntry::Result(result)),
        ];
        fn data(messages: &[Message]) -> SessionSaveData<'_> {
            SessionSaveData {
                session_id: "tools",
                name: "Tools",
                messages,
                ..Default::default()
            }
        }

        with_data_dir(dir.path(), || {
            let saved = save_session(data(&messages)).expect("save");
            let path = saved.path_of(&pdf.clone().into()).expect("path");
            assert_eq!(fs::read(&path).expect("pdf"), b"%PDF");
            let json = fs::read_to_string(dir.path().join("sessions/tools/session.json"))
                .expect("session");
            assert!(!json.contains(&long));

            let loaded = load_session("tools").expect("load");
            assert_eq!(loaded.saved_attachments, saved);
            let results = crate::core::tool_history::results(&loaded.messages);
            let (_, record, arguments) = results[0];
            assert_eq!(arguments, Some(call.arguments.as_str()));
            assert_eq!(record.content, long);
            assert_eq!(record.files, std::slice::from_ref(&pdf));
            assert_eq!(record.failure_kind, Some(ToolFailureKind::ToolError));

            fs::remove_file(&path).expect("remove");
            let loaded = load_session("tools").expect("load without the file");
            assert!(loaded
                .saved_attachments
                .path_of(&pdf.clone().into())
                .is_none());
            save_session(data(&loaded.messages)).expect("save without the file");
        });
    }

    #[test]
    fn sessions_in_another_format_are_counted_and_refused() {
        let dir = tempfile::tempdir().expect("tempdir");
        with_data_dir(dir.path(), || {
            let sessions = session_dir().expect("session dir");
            fs::write(sessions.join("flat.json"), r#"{"id":"flat"}"#).expect("flat");
            for (id, json) in [
                ("old", r#"{"id":"old","tool_results":[]}"#),
                ("new", r#"{"format_version":99}"#),
            ] {
                fs::create_dir(sessions.join(id)).expect("dir");
                fs::write(sessions.join(id).join("session.json"), json).expect("session");
            }

            let list = list_sessions().expect("list");
            assert_eq!((list.sessions.len(), list.unsupported), (0, 3));
            for (id, version) in [
                ("flat", "an older"),
                ("old", "an older"),
                ("new", "a newer"),
            ] {
                let error = load_session(id).expect_err("unsupported").to_string();
                assert!(error.contains(version), "{error}");
            }
        });
    }

    #[test]
    fn attachment_names_cannot_leave_the_session() {
        let dir = tempfile::tempdir().expect("tempdir");
        fs::write(dir.path().join("secret"), "secret").expect("secret");
        let mut reader = AttachmentReader::new(dir.path());
        for name in ["../secret", "/etc/hostname", "..", "", "a/b"] {
            assert!(reader.read(name).is_none(), "{name}");
        }
    }
}

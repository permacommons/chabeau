//! Session persistence — save and restore conversation state.
//!
//! Sessions are stored as directories under the XDG data directory
//! (`~/.local/share/chabeau/sessions/<id>/session.json` plus `images/` on
//! Linux). Each session captures the full conversation transcript, tool
//! results, and session context (provider, model, character, persona, preset)
//! so the user can resume later; image attachments are stored as sibling files
//! instead of base64 in the JSON.
//!
//! No authentication material (API keys) is stored in session files.

use crate::api::{ChatMessage, ModelKind};
use crate::character::card::CharacterCard;
use crate::core::app::session::{
    McpInitState, ToolPayloadHistoryEntry, ToolPipelineState, ToolResultStatus,
};
use crate::core::config::data::{Persona, Preset};
use crate::core::image::{
    content_hash, decode_image_bytes, extension_for_mime, inspect_image_bytes,
    sanitize_tool_payload_images, ImageAttachment,
};
use crate::core::message::{Message, TranscriptRole};
use crate::core::providers::ProviderProtocol;
use base64::Engine as _;
use chrono::Utc;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::Write;
use std::path::{Component, Path, PathBuf};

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
            SessionError::InvalidId { .. } => None,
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
#[derive(Debug, Clone, Serialize, Deserialize)]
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
    pub messages: Vec<Message>,
    pub tool_results: Vec<ChatMessage>,
    pub tool_payloads: Vec<ToolPayload>,
    pub mcp_init_complete: bool,
    pub refine_instructions: String,
    pub refine_prefix: String,
    pub markdown_enabled: bool,
    pub syntax_enabled: bool,
    pub created_at: chrono::DateTime<Utc>,
    pub modified_at: chrono::DateTime<Utc>,
}

/// On-disk representation of a session. Image attachments are referenced by
/// relative path inside the session bundle rather than embedded as base64.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct StoredSession {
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
    pub messages: Vec<StoredMessage>,
    pub tool_results: Vec<ChatMessage>,
    pub tool_payloads: Vec<ToolPayload>,
    pub mcp_init_complete: bool,
    pub refine_instructions: String,
    pub refine_prefix: String,
    pub markdown_enabled: bool,
    pub syntax_enabled: bool,
    pub created_at: chrono::DateTime<Utc>,
    pub modified_at: chrono::DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct StoredMessage {
    pub role: TranscriptRole,
    pub content: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub images: Vec<StoredImageRef>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct StoredImageRef {
    #[serde(default)]
    pub file: String,
    pub mime_type: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub alt: Option<String>,
}

impl StoredSession {
    fn summary(&self) -> SessionSummary {
        SessionSummary {
            id: self.id.clone(),
            name: self.name.clone(),
            provider: self.provider.clone(),
            model: self.model.clone(),
            character: self.character.as_ref().map(|c| c.data.name.clone()),
            persona: self.persona.as_ref().map(|p| p.display_name.clone()),
            preset: self.preset.as_ref().map(|p| p.id.clone()),
            message_count: self.messages.len(),
            modified_at: self.modified_at,
        }
    }

    fn into_snapshot(self, bundle_dir: &Path) -> SessionSnapshot {
        let tool_results = self
            .tool_results
            .into_iter()
            .map(redact_tool_message_images)
            .collect();
        let tool_payloads = self
            .tool_payloads
            .into_iter()
            .map(redact_tool_payload_images)
            .collect();
        SessionSnapshot {
            id: self.id,
            name: self.name,
            provider: self.provider,
            model: self.model,
            model_kind: self.model_kind,
            base_url: self.base_url,
            provider_protocol: self.provider_protocol,
            character: self.character,
            persona: self.persona,
            preset: self.preset,
            messages: self
                .messages
                .into_iter()
                .map(|message| message.into_message(bundle_dir))
                .collect(),
            tool_results,
            tool_payloads,
            mcp_init_complete: self.mcp_init_complete,
            refine_instructions: self.refine_instructions,
            refine_prefix: self.refine_prefix,
            markdown_enabled: self.markdown_enabled,
            syntax_enabled: self.syntax_enabled,
            created_at: self.created_at,
            modified_at: self.modified_at,
        }
    }
}

impl StoredMessage {
    fn into_message(self, bundle_dir: &Path) -> Message {
        let images = self
            .images
            .into_iter()
            .filter_map(|image| image.into_attachment(bundle_dir))
            .collect();
        Message {
            role: self.role,
            content: self.content,
            images,
        }
    }
}

impl StoredImageRef {
    fn into_attachment(self, bundle_dir: &Path) -> Option<ImageAttachment> {
        if self.file.trim().is_empty() {
            return None;
        }
        let path = resolve_session_image_path(bundle_dir, &self.file)?;
        let bytes = match fs::read(path) {
            Ok(bytes) => bytes,
            Err(_) => {
                let mut attachment = ImageAttachment::new(self.mime_type, "");
                if let Some(alt) = self.alt {
                    attachment = attachment.with_alt(alt);
                }
                return Some(attachment);
            }
        };
        let info = inspect_image_bytes(&bytes, &self.mime_type).ok();
        let data = base64::prelude::BASE64_STANDARD.encode(bytes);
        let mime_type = self.mime_type;
        let alt = self.alt;
        Some(match info {
            Some(info) => ImageAttachment::from_encoded_with_info(mime_type, data, alt, info),
            None => {
                let mut attachment = ImageAttachment::new(mime_type, data);
                if let Some(alt) = alt {
                    attachment = attachment.with_alt(alt);
                }
                attachment
            }
        })
    }
}

/// Serializable wrapper for ToolPayloadHistoryEntry.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolPayload {
    pub server_id: Option<String>,
    pub tool_call_id: Option<String>,
    pub assistant_message: ChatMessage,
    pub tool_message: ChatMessage,
    pub assistant_message_index: Option<usize>,
}

impl From<&ToolPayloadHistoryEntry> for ToolPayload {
    fn from(entry: &ToolPayloadHistoryEntry) -> Self {
        Self {
            server_id: entry.server_id.clone(),
            tool_call_id: entry.tool_call_id.clone(),
            assistant_message: entry.assistant_message.clone(),
            tool_message: entry.tool_message.clone(),
            assistant_message_index: entry.assistant_message_index,
        }
    }
}

/// Serializable wrapper for ToolResultRecord.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SerializableToolResultRecord {
    pub tool_name: String,
    pub server_name: Option<String>,
    pub server_id: Option<String>,
    pub status: ToolResultStatus,
    pub content: String,
    pub summary: String,
    pub tool_call_id: Option<String>,
    pub raw_arguments: Option<String>,
    pub assistant_message_index: Option<usize>,
}

/// Serializable wrapper for McpSamplingRequest.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SerializableMcpSamplingRequest {
    pub server_id: String,
    pub messages: Vec<ChatMessage>,
}

/// Serializable wrapper for ToolCallRequest.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SerializableToolCallRequest {
    pub server_id: String,
    pub tool_name: String,
    pub raw_arguments: String,
}

/// Serializable wrapper for PendingToolCall.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SerializablePendingToolCall {
    pub id: Option<String>,
    pub name: Option<String>,
    pub arguments: String,
}

/// Serializable wrapper for ToolPipelineState.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SerializableToolPipeline {
    pub pending_tool_calls: Vec<(u32, SerializablePendingToolCall)>,
    pub pending_tool_queue: Vec<SerializableToolCallRequest>,
    pub active_tool_request: Option<SerializableToolCallRequest>,
    pub pending_sampling_queue: Vec<SerializableMcpSamplingRequest>,
    pub active_sampling_request: Option<SerializableMcpSamplingRequest>,
    pub tool_call_records: Vec<crate::api::ChatToolCall>,
    pub tool_results: Vec<ChatMessage>,
    pub tool_result_history: Vec<SerializableToolResultRecord>,
    pub tool_payload_history: Vec<ToolPayload>,
    pub continuation_messages: Option<SerializableStreamContinuation>,
}

/// Serializable wrapper for StreamContinuation.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SerializableStreamContinuation {
    pub api_messages: Vec<ChatMessage>,
    pub api_messages_base: Vec<ChatMessage>,
}

impl From<&ToolPipelineState> for SerializableToolPipeline {
    fn from(state: &ToolPipelineState) -> Self {
        Self {
            pending_tool_calls: state
                .pending_tool_calls
                .iter()
                .map(|(k, v)| {
                    (
                        *k,
                        SerializablePendingToolCall {
                            id: v.id.clone(),
                            name: v.name.clone(),
                            arguments: v.arguments.clone(),
                        },
                    )
                })
                .collect(),
            pending_tool_queue: state
                .pending_tool_queue
                .iter()
                .map(|r| SerializableToolCallRequest {
                    server_id: r.server_id.clone(),
                    tool_name: r.tool_name.clone(),
                    raw_arguments: r.raw_arguments.clone(),
                })
                .collect(),
            active_tool_request: state.active_tool_request.as_ref().map(|r| {
                SerializableToolCallRequest {
                    server_id: r.server_id.clone(),
                    tool_name: r.tool_name.clone(),
                    raw_arguments: r.raw_arguments.clone(),
                }
            }),
            pending_sampling_queue: state
                .pending_sampling_queue
                .iter()
                .map(|r| SerializableMcpSamplingRequest {
                    server_id: r.server_id.clone(),
                    messages: r.messages.clone(),
                })
                .collect(),
            active_sampling_request: state.active_sampling_request.as_ref().map(|r| {
                SerializableMcpSamplingRequest {
                    server_id: r.server_id.clone(),
                    messages: r.messages.clone(),
                }
            }),
            tool_call_records: state.tool_call_records.clone(),
            tool_results: state.tool_results.clone(),
            tool_result_history: state
                .tool_result_history
                .iter()
                .map(|r| SerializableToolResultRecord {
                    tool_name: r.tool_name.clone(),
                    server_name: r.server_name.clone(),
                    server_id: r.server_id.clone(),
                    status: r.status,
                    content: r.content.clone(),
                    summary: r.summary.clone(),
                    tool_call_id: r.tool_call_id.clone(),
                    raw_arguments: r.raw_arguments.clone(),
                    assistant_message_index: r.assistant_message_index,
                })
                .collect(),
            tool_payload_history: state
                .tool_payload_history
                .iter()
                .map(ToolPayload::from)
                .collect(),
            continuation_messages: state.continuation_messages.as_ref().map(|c| {
                SerializableStreamContinuation {
                    api_messages: c.api_messages.clone(),
                    api_messages_base: c.api_messages_base.clone(),
                }
            }),
        }
    }
}

/// Serializable wrapper for McpInitState.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SerializableMcpInitState {
    pub in_progress: bool,
    pub complete: bool,
    pub deferred_message: Option<String>,
}

impl From<&McpInitState> for SerializableMcpInitState {
    fn from(state: &McpInitState) -> Self {
        Self {
            in_progress: state.in_progress,
            complete: state.complete,
            deferred_message: state.deferred_message.clone(),
        }
    }
}

// ---------------------------------------------------------------------------
// Directory helpers
// ---------------------------------------------------------------------------

/// Returns the directory where session files are stored.
///
/// Uses `~/.local/share/chabeau/sessions/` (XDG_DATA_HOME) on Linux, or the
/// platform-equivalent data directory on other platforms.
fn session_dir() -> Result<PathBuf, SessionError> {
    let base = if let Some(override_dir) = std::env::var_os("CHABEAU_DATA_DIR") {
        PathBuf::from(override_dir)
    } else {
        let proj_dirs = directories::BaseDirs::new().ok_or_else(|| SessionError::CreateDir {
            path: PathBuf::new(),
            source: std::io::Error::other("no user home directory"),
        })?;
        proj_dirs.data_local_dir().join("chabeau").join("sessions")
    };
    let base_clone = base.clone();
    fs::create_dir_all(&base).map_err(|source| SessionError::CreateDir {
        path: base_clone,
        source,
    })?;
    Ok(base)
}

/// Returns the directory for a session bundle given its ID.
fn session_bundle_dir(id: &str) -> Result<PathBuf, SessionError> {
    validate_session_id(id)?;
    Ok(session_dir()?.join(id))
}

/// Returns the legacy flat JSON path for a session ID.
fn legacy_session_path(id: &str) -> Result<PathBuf, SessionError> {
    validate_session_id(id)?;
    Ok(session_dir()?.join(format!("{}.json", id)))
}

/// Returns the session JSON path, falling back to the legacy flat file when no
/// bundle has been written.
fn session_json_path(id: &str) -> Result<PathBuf, SessionError> {
    let bundle_json = session_bundle_dir(id)?.join("session.json");
    if bundle_json.exists() {
        Ok(bundle_json)
    } else {
        legacy_session_path(id)
    }
}

/// Returns the creation time of an already saved session, if one is readable.
fn stored_created_at(id: &str) -> Option<chrono::DateTime<Utc>> {
    #[derive(Deserialize)]
    struct Timestamps {
        created_at: chrono::DateTime<Utc>,
    }

    let contents = fs::read_to_string(session_json_path(id).ok()?).ok()?;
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

fn image_relative_path(bytes: &[u8], mime_type: &str) -> String {
    format!(
        "images/{:016x}.{}",
        content_hash(bytes),
        extension_for_mime(mime_type)
    )
}

fn resolve_session_image_path(bundle_dir: &Path, relative: &str) -> Option<PathBuf> {
    let path = Path::new(relative);
    let mut components = path.components();
    let Some(Component::Normal(first)) = components.next() else {
        return None;
    };
    let Some(Component::Normal(name)) = components.next() else {
        return None;
    };
    if first != "images" || name.is_empty() || components.next().is_some() {
        return None;
    }
    Some(bundle_dir.join("images").join(name))
}

fn write_referenced_image(
    bundle_dir: &Path,
    bytes: &[u8],
    mime_type: &str,
    referenced: &mut HashSet<String>,
) -> Result<String, SessionError> {
    let relative = image_relative_path(bytes, mime_type);
    if referenced.contains(&relative) {
        return Ok(relative);
    }
    let images_dir = bundle_dir.join("images");
    fs::create_dir_all(&images_dir).map_err(|source| SessionError::CreateDir {
        path: images_dir.clone(),
        source,
    })?;
    let file_name = relative
        .strip_prefix("images/")
        .unwrap_or(relative.as_str());
    let path = images_dir.join(file_name);
    let mut temp =
        tempfile::NamedTempFile::new_in(&images_dir).map_err(|source| SessionError::Write {
            path: path.clone(),
            source,
        })?;
    temp.write_all(bytes)
        .map_err(|source| SessionError::Write {
            path: path.clone(),
            source,
        })?;
    temp.as_file()
        .sync_all()
        .map_err(|source| SessionError::Write {
            path: path.clone(),
            source,
        })?;
    temp.persist(&path).map_err(|source| SessionError::Write {
        path: path.clone(),
        source: std::io::Error::other(source),
    })?;
    referenced.insert(relative.clone());
    Ok(relative)
}

fn write_session_images(
    bundle_dir: &Path,
    messages: &[Message],
) -> Result<(Vec<StoredMessage>, HashSet<String>), SessionError> {
    let mut referenced = HashSet::new();
    let mut stored_messages = Vec::with_capacity(messages.len());

    for message in messages {
        let mut refs = Vec::with_capacity(message.images.len());
        for attachment in &message.images {
            let Ok(bytes) = decode_image_bytes(attachment) else {
                continue;
            };
            let relative =
                write_referenced_image(bundle_dir, &bytes, &attachment.mime_type, &mut referenced)?;
            refs.push(StoredImageRef {
                file: relative,
                mime_type: attachment.mime_type.clone(),
                alt: attachment.alt.clone(),
            });
        }
        stored_messages.push(StoredMessage {
            role: message.role,
            content: message.content.clone(),
            images: refs,
        });
    }

    Ok((stored_messages, referenced))
}

const SESSION_IMAGE_REF_PREFIX: &str = "[chabeau-session-image:";

fn image_ref_marker(relative: &str) -> String {
    format!("{SESSION_IMAGE_REF_PREFIX}{relative}]")
}

fn store_payload_image(
    raw: &str,
    mime_type: &str,
    bundle_dir: &Path,
    referenced: &mut HashSet<String>,
) -> Result<Option<String>, SessionError> {
    let attachment = ImageAttachment::new(mime_type, raw.to_string());
    let Ok(bytes) = decode_image_bytes(&attachment) else {
        return Ok(None);
    };
    let relative = write_referenced_image(bundle_dir, &bytes, mime_type, referenced)?;
    Ok(Some(relative))
}

fn externalize_value_images(
    value: &mut Value,
    bundle_dir: &Path,
    referenced: &mut HashSet<String>,
) -> Result<bool, SessionError> {
    let mut changed = false;
    match value {
        Value::Object(map) => {
            let mime = map
                .get("mimeType")
                .or_else(|| map.get("mime_type"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|mime| !mime.is_empty())
                .map(str::to_string);
            let is_image_block = map
                .get("type")
                .and_then(Value::as_str)
                .is_some_and(|kind| kind.eq_ignore_ascii_case("image"));
            let image_mime = mime
                .as_deref()
                .filter(|mime| mime.to_ascii_lowercase().starts_with("image/"))
                .map(str::to_string)
                .or_else(|| is_image_block.then(|| "image/png".to_string()));
            if let Some(mime) = image_mime {
                for key in ["data", "blob"] {
                    let Some(Value::String(raw)) = map.get_mut(key) else {
                        continue;
                    };
                    if let Some(relative) = store_payload_image(raw, &mime, bundle_dir, referenced)?
                    {
                        *raw = image_ref_marker(&relative);
                        changed = true;
                    }
                }
            }
            for child in map.values_mut() {
                changed |= externalize_value_images(child, bundle_dir, referenced)?;
            }
        }
        Value::Array(items) => {
            for item in items {
                changed |= externalize_value_images(item, bundle_dir, referenced)?;
            }
        }
        _ => {}
    }
    Ok(changed)
}

fn externalize_payload_images(
    payload: &str,
    bundle_dir: &Path,
    referenced: &mut HashSet<String>,
) -> Result<String, SessionError> {
    let Ok(mut value) = serde_json::from_str::<Value>(payload) else {
        return Ok(payload.to_string());
    };
    if externalize_value_images(&mut value, bundle_dir, referenced)? {
        Ok(serde_json::to_string(&value).unwrap_or_else(|_| payload.to_string()))
    } else {
        Ok(payload.to_string())
    }
}

fn externalize_chat_message(
    message: &ChatMessage,
    bundle_dir: &Path,
    referenced: &mut HashSet<String>,
) -> Result<ChatMessage, SessionError> {
    let mut stored = message.clone();
    stored.content = externalize_payload_images(&stored.content, bundle_dir, referenced)?;
    if let Some(replay) = stored.anthropic_replay.as_mut() {
        for value in replay {
            externalize_value_images(value, bundle_dir, referenced)?;
        }
    }
    Ok(stored)
}

fn externalize_tool_payload(
    payload: &ToolPayload,
    bundle_dir: &Path,
    referenced: &mut HashSet<String>,
) -> Result<ToolPayload, SessionError> {
    Ok(ToolPayload {
        server_id: payload.server_id.clone(),
        tool_call_id: payload.tool_call_id.clone(),
        assistant_message: externalize_chat_message(
            &payload.assistant_message,
            bundle_dir,
            referenced,
        )?,
        tool_message: externalize_chat_message(&payload.tool_message, bundle_dir, referenced)?,
        assistant_message_index: payload.assistant_message_index,
    })
}

fn redact_tool_message_images(mut message: ChatMessage) -> ChatMessage {
    message.content = sanitize_tool_payload_images(&message.content);
    message
}

fn redact_tool_payload_images(mut payload: ToolPayload) -> ToolPayload {
    payload.assistant_message = redact_tool_message_images(payload.assistant_message);
    payload.tool_message = redact_tool_message_images(payload.tool_message);
    payload
}

fn cleanup_orphan_images(bundle_dir: &Path, referenced: &HashSet<String>) {
    let images_dir = bundle_dir.join("images");
    let Ok(entries) = fs::read_dir(&images_dir) else {
        return;
    };
    for entry in entries.flatten() {
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        let relative = format!("images/{name}");
        if !referenced.contains(&relative) {
            let _ = fs::remove_file(entry.path());
        }
    }
    if referenced.is_empty() {
        let _ = fs::remove_dir(&images_dir);
    }
}

fn write_stored_session(path: &Path, stored: &StoredSession) -> Result<(), SessionError> {
    let contents = serde_json::to_string_pretty(stored).map_err(|source| SessionError::Parse {
        path: path.to_path_buf(),
        source,
    })?;
    let parent = path.parent().unwrap_or(Path::new("."));
    let mut temp =
        tempfile::NamedTempFile::new_in(parent).map_err(|source| SessionError::Write {
            path: path.to_path_buf(),
            source,
        })?;
    temp.write_all(contents.as_bytes())
        .map_err(|source| SessionError::Write {
            path: path.to_path_buf(),
            source,
        })?;
    temp.as_file()
        .sync_all()
        .map_err(|source| SessionError::Write {
            path: path.to_path_buf(),
            source,
        })?;
    temp.persist(path).map_err(|source| SessionError::Write {
        path: path.to_path_buf(),
        source: std::io::Error::other(source),
    })?;
    Ok(())
}

// ---------------------------------------------------------------------------
// Public API
// ---------------------------------------------------------------------------

/// Create or update a session directory from the current App state.
///
/// Captures the conversation transcript, tool results, and session context
/// (provider, model, character, persona, preset). API keys are not included.
/// Image attachments are written as sibling files under `images/` and referenced
/// by relative path in `session.json`.
#[allow(clippy::too_many_arguments)]
pub fn save_session(
    session_id: &str,
    name: &str,
    provider: &str,
    model: &str,
    model_kind: ModelKind,
    base_url: &str,
    provider_protocol: Option<&ProviderProtocol>,
    character: Option<CharacterCard>,
    persona: Option<Persona>,
    preset: Option<Preset>,
    messages: &[Message],
    tool_results: &[ChatMessage],
    tool_payloads: &[ToolPayloadHistoryEntry],
    mcp_init: &McpInitState,
    refine_instructions: &str,
    refine_prefix: &str,
    markdown_enabled: bool,
    syntax_enabled: bool,
) -> Result<(), SessionError> {
    let now = Utc::now();
    let bundle_dir = session_bundle_dir(session_id)?;
    fs::create_dir_all(&bundle_dir).map_err(|source| SessionError::CreateDir {
        path: bundle_dir.clone(),
        source,
    })?;
    let (stored_messages, mut referenced_images) = write_session_images(&bundle_dir, messages)?;
    let stored_tool_results = tool_results
        .iter()
        .map(|message| externalize_chat_message(message, &bundle_dir, &mut referenced_images))
        .collect::<Result<Vec<_>, _>>()?;
    let stored_tool_payloads = tool_payloads
        .iter()
        .map(|entry| {
            let payload = ToolPayload::from(entry);
            externalize_tool_payload(&payload, &bundle_dir, &mut referenced_images)
        })
        .collect::<Result<Vec<_>, _>>()?;
    let stored = StoredSession {
        id: session_id.to_string(),
        name: name.to_string(),
        provider: provider.to_string(),
        model: model.to_string(),
        model_kind,
        base_url: base_url.to_string(),
        provider_protocol: provider_protocol.cloned(),
        character,
        persona,
        preset,
        messages: stored_messages,
        tool_results: stored_tool_results,
        tool_payloads: stored_tool_payloads,
        mcp_init_complete: mcp_init.complete,
        refine_instructions: refine_instructions.to_string(),
        refine_prefix: refine_prefix.to_string(),
        markdown_enabled,
        syntax_enabled,
        created_at: stored_created_at(session_id).unwrap_or(now),
        modified_at: now,
    };

    let json_path = bundle_dir.join("session.json");
    write_stored_session(&json_path, &stored)?;
    cleanup_orphan_images(&bundle_dir, &referenced_images);

    // Remove a legacy flat session file after the directory format is safely saved.
    if let Ok(legacy) = legacy_session_path(session_id) {
        if legacy.exists() {
            let _ = fs::remove_file(legacy);
        }
    }

    Ok(())
}

/// Load a session snapshot from disk by ID.
pub fn load_session(id: &str) -> Result<SessionSnapshot, SessionError> {
    let bundle_dir = session_bundle_dir(id)?;
    let path = session_json_path(id)?;
    let contents = fs::read_to_string(&path).map_err(|source| SessionError::ReadFile {
        path: path.clone(),
        source,
    })?;
    let stored: StoredSession =
        serde_json::from_str(&contents).map_err(|source| SessionError::Parse {
            path: path.clone(),
            source,
        })?;
    Ok(stored.into_snapshot(&bundle_dir))
}

/// List all saved sessions, sorted by modified_at descending (newest first).
pub fn list_sessions() -> Result<Vec<SessionSummary>, SessionError> {
    let dir = session_dir()?;
    let entries = dir.read_dir().map_err(|source| SessionError::ReadDir {
        path: dir.clone(),
        source,
    })?;

    let mut sessions: HashMap<String, (bool, SessionSummary)> = HashMap::new();
    for entry in entries {
        let entry = entry.map_err(|source| SessionError::ReadDir {
            path: dir.clone(),
            source,
        })?;
        let path = entry.path();
        let is_bundle = path.is_dir();
        let json_path = if is_bundle {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if name.starts_with('.') {
                continue;
            }
            path.join("session.json")
        } else {
            let filename = entry.file_name().to_string_lossy().trim_end().to_string();
            if !filename.ends_with(".json") {
                continue;
            }
            path
        };

        let contents = match fs::read_to_string(&json_path) {
            Ok(c) => c,
            Err(_) => continue,
        };
        let stored: StoredSession = match serde_json::from_str(&contents) {
            Ok(s) => s,
            Err(_) => continue,
        };
        let summary = stored.summary();
        let id = summary.id.clone();
        match sessions.get(&id) {
            Some((true, _)) if !is_bundle => {}
            _ => {
                sessions.insert(id, (is_bundle, summary));
            }
        }
    }

    let mut summaries: Vec<SessionSummary> =
        sessions.into_values().map(|(_, summary)| summary).collect();
    summaries.sort_by_key(|s| std::cmp::Reverse(s.modified_at));
    Ok(summaries)
}

/// Delete a session bundle or legacy flat session file by ID.
pub fn delete_session(id: &str) -> Result<(), SessionError> {
    let bundle = session_bundle_dir(id)?;
    let legacy = legacy_session_path(id)?;
    let mut removed = false;

    if bundle.exists() {
        if bundle.is_dir() {
            fs::remove_dir_all(&bundle).map_err(|source| SessionError::Delete {
                path: bundle.clone(),
                source,
            })?;
        } else {
            fs::remove_file(&bundle).map_err(|source| SessionError::Delete {
                path: bundle.clone(),
                source,
            })?;
        }
        removed = true;
    }
    if legacy.exists() {
        fs::remove_file(&legacy).map_err(|source| SessionError::Delete {
            path: legacy.clone(),
            source,
        })?;
        removed = true;
    }
    if !removed {
        return Err(match fs::remove_file(&legacy) {
            Err(source) => SessionError::Delete {
                path: legacy,
                source,
            },
            Ok(()) => SessionError::Delete {
                path: legacy,
                source: std::io::Error::new(std::io::ErrorKind::NotFound, "session not found"),
            },
        });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::message::{Message, TranscriptRole};
    use std::env;
    use std::sync::{LazyLock, Mutex};

    static TEST_ENV_MUTEX: LazyLock<Mutex<()>> = LazyLock::new(|| Mutex::new(()));

    fn with_data_dir<F, R>(dir: &Path, f: F) -> R
    where
        F: FnOnce() -> R,
    {
        let _lock = TEST_ENV_MUTEX.lock().unwrap();
        let old = env::var("CHABEAU_DATA_DIR").ok();
        env::set_var("CHABEAU_DATA_DIR", dir);
        let result = f();
        if let Some(val) = old {
            env::set_var("CHABEAU_DATA_DIR", val);
        } else {
            env::remove_var("CHABEAU_DATA_DIR");
        }
        result
    }

    fn make_test_messages() -> Vec<Message> {
        vec![
            Message::new(TranscriptRole::User, "Hello, world!"),
            Message::new(TranscriptRole::Assistant, "Hi there!"),
            Message::new(TranscriptRole::User, "How are you?"),
        ]
    }

    fn make_test_tool_results() -> Vec<ChatMessage> {
        vec![ChatMessage {
            anthropic_replay: None,
            tool_result_is_error: false,
            role: "tool".to_string(),
            content: "tool output".to_string(),
            name: None,
            tool_call_id: Some("call-1".to_string()),
            tool_calls: None,
        }]
    }

    fn make_test_tool_payloads() -> Vec<ToolPayloadHistoryEntry> {
        vec![ToolPayloadHistoryEntry {
            server_id: Some("test-server".to_string()),
            tool_call_id: Some("call-1".to_string()),
            assistant_message: ChatMessage {
                anthropic_replay: None,
                tool_result_is_error: false,
                role: "assistant".to_string(),
                content: "calling tool".to_string(),
                name: None,
                tool_call_id: None,
                tool_calls: None,
            },
            tool_message: ChatMessage {
                anthropic_replay: None,
                tool_result_is_error: false,
                role: "tool".to_string(),
                content: "tool result".to_string(),
                name: None,
                tool_call_id: Some("call-1".to_string()),
                tool_calls: None,
            },
            assistant_message_index: Some(1),
        }]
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

        save_session(
            session_id,
            name,
            "test-provider",
            "test-model",
            crate::api::ModelKind::Chat,
            "https://example.com/v1",
            None,
            character,
            persona,
            preset,
            &make_test_messages(),
            &make_test_tool_results(),
            &make_test_tool_payloads(),
            &McpInitState {
                in_progress: false,
                complete: true,
                deferred_message: None,
            },
            "refine instructions",
            "refine prefix",
            true,
            true,
        )
        .expect("save");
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
        assert_eq!(snapshot.messages.len(), 3);
        assert_eq!(snapshot.messages[0].role, TranscriptRole::User);
        assert_eq!(snapshot.messages[0].content, "Hello, world!");
        assert_eq!(snapshot.tool_results.len(), 1);
        assert_eq!(snapshot.tool_payloads.len(), 1);
        assert!(snapshot.mcp_init_complete);
        assert_eq!(snapshot.refine_instructions, "refine instructions");
        assert_eq!(snapshot.refine_prefix, "refine prefix");
        assert!(snapshot.markdown_enabled);
        assert!(snapshot.syntax_enabled);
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

        with_data_dir(&session_dir, || {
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
            save_session(
                "../outside",
                "Invalid",
                "provider",
                "model",
                crate::api::ModelKind::Chat,
                "https://example.com/v1",
                None,
                None,
                None,
                None,
                &[],
                &[],
                &[],
                &McpInitState::default(),
                "",
                "",
                false,
                false,
            )
        });

        assert!(matches!(result, Err(SessionError::InvalidId { .. })));
        assert!(!dir.path().join("../outside.json").exists());
    }

    #[test]
    fn session_save_with_optional_none_fields() {
        let dir = tempfile::tempdir().expect("tempdir");
        let snapshot = with_data_dir(dir.path(), || {
            save_session(
                "test-none",
                "No Optionals",
                "prov",
                "mod",
                crate::api::ModelKind::Chat,
                "https://example.com/v1",
                None,
                None,
                None,
                None,
                &[],
                &[],
                &[],
                &McpInitState::default(),
                "",
                "",
                false,
                false,
            )
            .expect("save");
            load_session("test-none").expect("load")
        });
        assert!(snapshot.character.is_none());
        assert!(snapshot.persona.is_none());
        assert!(snapshot.preset.is_none());
        assert!(snapshot.messages.is_empty());
        assert!(!snapshot.mcp_init_complete);
        assert!(!snapshot.markdown_enabled);
        assert!(!snapshot.syntax_enabled);
    }

    #[test]
    fn session_save_creates_json_file() {
        let dir = tempfile::tempdir().expect("tempdir");
        with_data_dir(dir.path(), || {
            save_test_session("test-file", "File Test");
        });

        let path = dir.path().join("test-file").join("session.json");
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
            list_sessions().expect("list")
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
    fn session_list_skips_corrupt_files() {
        let dir = tempfile::tempdir().expect("tempdir");
        let sessions = with_data_dir(dir.path(), || {
            save_test_session("valid", "Valid Session");

            fs::write(dir.path().join("corrupt.json"), "not json{{{").expect("write corrupt");
            fs::write(dir.path().join("readme.txt"), "hello").expect("write txt");

            list_sessions().expect("list")
        });

        assert_eq!(sessions.len(), 1);
        assert_eq!(sessions[0].id, "valid");
    }

    #[test]
    fn session_delete_removes_file() {
        let dir = tempfile::tempdir().expect("tempdir");
        with_data_dir(dir.path(), || {
            save_test_session("test-delete", "To Delete");
            let sess_path = dir.path().join("test-delete");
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
            fs::write(dir.path().join("bad.json"), "{{{invalid json}}}").expect("write corrupt");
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
            list_sessions().expect("list")
        });
        assert_eq!(sessions.len(), 1);
        assert_eq!(sessions[0].id, "env-test");
    }

    #[test]
    fn tool_payload_conversion_roundtrip() {
        let entry = ToolPayloadHistoryEntry {
            server_id: Some("srv-1".to_string()),
            tool_call_id: Some("tc-42".to_string()),
            assistant_message: ChatMessage {
                anthropic_replay: None,
                tool_result_is_error: false,
                role: "assistant".to_string(),
                content: "calling weather".to_string(),
                name: None,
                tool_call_id: None,
                tool_calls: None,
            },
            tool_message: ChatMessage {
                anthropic_replay: None,
                tool_result_is_error: false,
                role: "tool".to_string(),
                content: "sunny, 25C".to_string(),
                name: None,
                tool_call_id: Some("tc-42".to_string()),
                tool_calls: None,
            },
            assistant_message_index: Some(3),
        };

        let payload = ToolPayload::from(&entry);

        assert_eq!(payload.server_id, entry.server_id);
        assert_eq!(payload.tool_call_id, entry.tool_call_id);
        assert_eq!(
            payload.assistant_message.content,
            entry.assistant_message.content
        );
        assert_eq!(payload.tool_message.content, entry.tool_message.content);
        assert_eq!(
            payload.assistant_message_index,
            entry.assistant_message_index
        );
    }

    #[test]
    fn serializable_tool_pipeline_conversion() {
        let mut state = ToolPipelineState::default();
        state.pending_tool_calls.insert(
            1,
            crate::core::app::session::PendingToolCall {
                id: Some("id-1".to_string()),
                name: Some("weather".to_string()),
                arguments: "{}".to_string(),
            },
        );
        state
            .pending_tool_queue
            .push_back(crate::core::app::session::ToolCallRequest {
                server_id: "srv".to_string(),
                tool_name: "lookup".to_string(),
                arguments: None,
                raw_arguments: "{}".to_string(),
                tool_call_id: None,
            });
        state.set_continuation(
            vec![ChatMessage {
                anthropic_replay: None,
                tool_result_is_error: false,
                role: "user".to_string(),
                content: "hi".to_string(),
                name: None,
                tool_call_id: None,
                tool_calls: None,
            }],
            vec![],
            None,
            crate::core::app::session::SessionContext::for_test("test", "test").stream_origin(),
        );

        let serializable = SerializableToolPipeline::from(&state);

        assert_eq!(serializable.pending_tool_calls.len(), 1);
        assert_eq!(serializable.pending_tool_queue.len(), 1);
        assert!(serializable.continuation_messages.is_some());
        assert_eq!(
            serializable.continuation_messages.unwrap().api_messages[0].content,
            "hi"
        );
    }

    #[test]
    fn serializable_mcp_init_conversion() {
        let state = McpInitState {
            in_progress: true,
            complete: false,
            deferred_message: Some("wait for init".to_string()),
        };

        let serializable = SerializableMcpInitState::from(&state);

        assert!(serializable.in_progress);
        assert!(!serializable.complete);
        assert_eq!(
            serializable.deferred_message,
            Some("wait for init".to_string())
        );
    }
    #[test]
    fn session_save_load_preserves_image_model_kind() {
        let dir = tempfile::tempdir().expect("tempdir");
        let snapshot = with_data_dir(dir.path(), || {
            save_session(
                "image-session",
                "Image Session",
                "venice",
                "venice-sd35",
                ModelKind::Image,
                "https://api.venice.ai/api/v1",
                None,
                None,
                None,
                None,
                &[],
                &[],
                &[],
                &McpInitState::default(),
                "",
                "",
                true,
                true,
            )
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
            save_session(
                "img-bundle",
                "Image Bundle",
                "venice",
                "venice-sd35",
                ModelKind::Image,
                "https://api.venice.ai/api/v1",
                None,
                None,
                None,
                None,
                &messages,
                &[],
                &[],
                &McpInitState::default(),
                "",
                "",
                true,
                true,
            )
            .expect("save");

            let bundle = dir.path().join("img-bundle");
            let json = fs::read_to_string(bundle.join("session.json")).expect("json");
            assert!(
                !json.contains(&image.data),
                "session JSON must not embed base64"
            );
            assert!(json.contains("\"file\": \"images/"));
            assert!(json.contains("\"alt\": \"chart\""));

            let files: Vec<PathBuf> = fs::read_dir(bundle.join("images"))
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
            save_session(
                "dedupe",
                "Dedupe",
                "prov",
                "mod",
                ModelKind::Chat,
                "https://example.com/v1",
                None,
                None,
                None,
                None,
                &with_images,
                &[],
                &[],
                &McpInitState::default(),
                "",
                "",
                true,
                true,
            )
            .expect("save");
            let images_dir = dir.path().join("dedupe").join("images");
            assert_eq!(fs::read_dir(&images_dir).expect("images").count(), 1);

            let without_images = vec![Message::new(TranscriptRole::User, "text only")];
            save_session(
                "dedupe",
                "Dedupe",
                "prov",
                "mod",
                ModelKind::Chat,
                "https://example.com/v1",
                None,
                None,
                None,
                None,
                &without_images,
                &[],
                &[],
                &McpInitState::default(),
                "",
                "",
                true,
                true,
            )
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
    fn legacy_text_session_loads_and_migrates_on_save() {
        let dir = tempfile::tempdir().expect("tempdir");
        let legacy_path = dir.path().join("legacy-text.json");
        let timestamp = "2025-01-02T03:04:05Z";
        let legacy = serde_json::json!({
            "id": "legacy-text",
            "name": "Legacy",
            "provider": "openai",
            "model": "gpt-4",
            "base_url": "https://api.openai.com/v1",
            "character": null,
            "persona": null,
            "preset": null,
            "messages": [{"role": "user", "content": "legacy hello"}],
            "tool_results": [],
            "tool_payloads": [],
            "mcp_init_complete": false,
            "refine_instructions": "",
            "refine_prefix": "",
            "markdown_enabled": true,
            "syntax_enabled": true,
            "created_at": timestamp,
            "modified_at": timestamp
        });
        fs::write(&legacy_path, serde_json::to_vec(&legacy).unwrap()).expect("legacy");

        with_data_dir(dir.path(), || {
            let snapshot = load_session("legacy-text").expect("load legacy");
            assert_eq!(snapshot.model_kind, ModelKind::Chat);
            assert_eq!(snapshot.messages.len(), 1);
            assert_eq!(snapshot.messages[0].content, "legacy hello");
            let listed = list_sessions().expect("list");
            assert_eq!(listed.len(), 1);
            assert_eq!(listed[0].id, "legacy-text");

            let image = crate::utils::test_utils::test_png_attachment(8, 8);
            let messages = vec![
                Message::new(TranscriptRole::User, "draw"),
                Message::new(TranscriptRole::Assistant, "").with_images(vec![image]),
            ];
            save_session(
                "legacy-text",
                "Migrated",
                "openai",
                "gpt-4",
                ModelKind::Chat,
                "https://api.openai.com/v1",
                None,
                None,
                None,
                None,
                &messages,
                &[],
                &[],
                &McpInitState::default(),
                "",
                "",
                true,
                true,
            )
            .expect("migrate save");
            assert!(!legacy_path.exists(), "legacy file should be removed");
            assert!(dir.path().join("legacy-text").join("session.json").exists());
            let loaded = load_session("legacy-text").expect("load migrated");
            assert_eq!(loaded.messages.len(), 2);
            assert_eq!(loaded.messages[1].images.len(), 1);
            assert_eq!(loaded.created_at, snapshot.created_at);
            assert!(loaded.modified_at > snapshot.modified_at);
        });
    }

    #[test]
    fn session_save_externalizes_tool_payload_images() {
        let dir = tempfile::tempdir().expect("tempdir");
        let image = crate::utils::test_utils::test_png_attachment(24, 12);
        let payload = serde_json::json!({
            "content": [
                {"type": "image", "data": image.data, "mimeType": "image/png"}
            ]
        })
        .to_string();
        let tool_results = vec![ChatMessage {
            anthropic_replay: None,
            tool_result_is_error: false,
            role: "tool".to_string(),
            content: payload.clone(),
            name: None,
            tool_call_id: Some("call-1".to_string()),
            tool_calls: None,
        }];
        let tool_payloads = vec![ToolPayloadHistoryEntry {
            server_id: Some("chart-server".to_string()),
            tool_call_id: Some("call-1".to_string()),
            assistant_message: ChatMessage {
                anthropic_replay: None,
                tool_result_is_error: false,
                role: "assistant".to_string(),
                content: "{}".to_string(),
                name: None,
                tool_call_id: None,
                tool_calls: None,
            },
            tool_message: ChatMessage {
                anthropic_replay: None,
                tool_result_is_error: false,
                role: "tool".to_string(),
                content: payload.clone(),
                name: None,
                tool_call_id: Some("call-1".to_string()),
                tool_calls: None,
            },
            assistant_message_index: Some(1),
        }];

        with_data_dir(dir.path(), || {
            save_session(
                "tool-images",
                "Tool Images",
                "prov",
                "mod",
                ModelKind::Chat,
                "https://example.com/v1",
                None,
                None,
                None,
                None,
                &[],
                &tool_results,
                &tool_payloads,
                &McpInitState::default(),
                "",
                "",
                true,
                true,
            )
            .expect("save");
            let bundle = dir.path().join("tool-images");
            let json = fs::read_to_string(bundle.join("session.json")).expect("json");
            assert!(
                !json.contains(&image.data),
                "session JSON must not embed tool image base64"
            );
            assert!(json.contains("chabeau-session-image:"));
            assert_eq!(
                fs::read_dir(bundle.join("images")).expect("images").count(),
                1,
                "duplicate tool image payloads should share one file"
            );

            let snapshot = load_session("tool-images").expect("load");
            for content in [
                &snapshot.tool_results[0].content,
                &snapshot.tool_payloads[0].tool_message.content,
            ] {
                let parsed: serde_json::Value =
                    serde_json::from_str(content).expect("sanitized payload");
                assert_eq!(parsed["content"][0]["type"], "image");
                assert_eq!(parsed["content"][0]["mimeType"], "image/png");
                assert!(
                    parsed["content"][0]["data"].as_str().is_some_and(
                        |data| data.starts_with("[inline image omitted from text input:")
                    )
                );
                assert!(!content.contains(&image.data));
                assert_eq!(parsed["isError"], serde_json::Value::Null);
                assert_eq!(
                    sanitize_tool_payload_images(content),
                    content.to_string(),
                    "loaded tool payload redaction should be idempotent"
                );
            }
        });
    }

    #[test]
    fn missing_session_image_file_keeps_placeholder_metadata() {
        let dir = tempfile::tempdir().expect("tempdir");
        let image = crate::utils::test_utils::test_png_attachment(16, 16).with_alt("missing");
        let messages = vec![Message::new(TranscriptRole::Assistant, "").with_images(vec![image])];
        with_data_dir(dir.path(), || {
            save_session(
                "missing-image",
                "Missing Image",
                "prov",
                "mod",
                ModelKind::Chat,
                "https://example.com/v1",
                None,
                None,
                None,
                None,
                &messages,
                &[],
                &[],
                &McpInitState::default(),
                "",
                "",
                true,
                true,
            )
            .expect("save");
            let images_dir = dir.path().join("missing-image").join("images");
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
}
